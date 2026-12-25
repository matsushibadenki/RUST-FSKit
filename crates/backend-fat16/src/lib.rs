//! Read-only FAT16 allocation parser for evaluating the direct-read path.
//!
//! Input begins at the volume boot sector. This parser evaluates flat volumes
//! and neither mounts a filesystem nor reads file payloads. The caller must
//! keep the same source immutable from parsing until cached maps are drained.

use fs_core::{
    Node,
    offload::{self, Allocation, AllocationKind, ByteRange, MediumId, MediumLayout},
};
use std::{
    collections::HashSet,
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
};

const FIRST_CLUSTER: u16 = 2;
const RESERVED_CLUSTER: u16 = 0xfff0;
const BAD_CLUSTER: u16 = 0xfff7;
const END_OF_CHAIN: u16 = 0xfff8;
const DIR_ENTRY_SIZE: usize = 32;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Unrecognized,
    InvalidGeometry,
    UnsupportedFatType,
    InvalidFat,
    FatCopiesDiffer,
    InvalidDirectory,
    DirectoryUnsupported,
    InvalidChain,
    ReusedCluster,
    UnownedCluster,
    Layout(offload::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<offload::Error> for Error {
    fn from(error: offload::Error) -> Self {
        Self::Layout(error)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct File {
    /// Stable within this immutable image. The ID is derived from the root slot.
    pub node: Node,
    pub size: u64,
    /// The original 11-byte short name field. No code-page decoding is applied.
    pub short_name: [u8; 11],
    runs: Vec<FileRun>,
}

#[derive(Debug, Eq, PartialEq)]
struct FileRun {
    logical_start: u64,
    physical_start: u64,
    length: u64,
}

impl File {
    /// Read regular file data, including a partial final cluster. The source
    /// must be the same immutable resource used when parsing the image.
    pub fn read(
        &self,
        offset: u64,
        buffer: &mut [u8],
        mut read_at: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        let length = self.size.saturating_sub(offset).min(buffer.len() as u64);
        if length == 0 {
            return Ok(0);
        }
        let end = offset + length;
        let mut cursor = offset;
        let first = self
            .runs
            .partition_point(|run| run.logical_start + run.length <= offset);
        for run in &self.runs[first..] {
            let count = (run.logical_start + run.length).min(end) - cursor;
            let start = (cursor - offset) as usize;
            let physical = run.physical_start + (cursor - run.logical_start);
            read_at(physical, &mut buffer[start..start + count as usize])?;
            cursor += count;
            if cursor == end {
                return Ok(length as usize);
            }
        }
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

#[derive(Debug)]
pub struct Image {
    pub layout: MediumLayout,
    pub files: Vec<File>,
}

struct Geometry {
    fat_start: u64,
    fat_size: u64,
    fat_copies: u64,
    root_start: u64,
    root_size: usize,
    data_start: u64,
    cluster_size: u64,
    fat_entries: usize,
    media_descriptor: u8,
}

impl Geometry {
    fn from_boot(boot: &[u8; 512], source_size: u64) -> Result<Self, Error> {
        // The 55 AA trailer is also used by partition tables and other formats.
        // FAT's boot jump and BPB structure are required; its OEM/type labels
        // alone do not identify the format.
        if boot[510..] != [0x55, 0xaa] || !matches!(boot[..3], [0xeb, _, 0x90] | [0xe9, _, _]) {
            return Err(Error::Unrecognized);
        }
        let sector = u64::from(word(boot, 11));
        let cluster_sectors = u64::from(boot[13]);
        let reserved_sectors = u64::from(word(boot, 14));
        let fat_copies = u64::from(boot[16]);
        let root_size = usize::from(word(boot, 17)) * DIR_ENTRY_SIZE;
        let short_total = u64::from(word(boot, 19));
        let long_total = u64::from(dword(boot, 32));
        let fat_sectors = u64::from(word(boot, 22));
        let media_descriptor = boot[21];
        if boot[11..64].iter().all(|&value| value == 0) || root_size == 0 || fat_sectors == 0 {
            return Err(Error::UnsupportedFatType);
        }
        if !matches!(sector, 512 | 1024 | 2048 | 4096)
            || !cluster_sectors.is_power_of_two()
            || sector * cluster_sectors > 32 * 1024
            || reserved_sectors == 0
            || !matches!(fat_copies, 1 | 2)
            || !matches!(media_descriptor, 0xf0 | 0xf8..=0xff)
            || (short_total != 0 && long_total != 0)
        {
            return Err(Error::InvalidGeometry);
        }
        // All BPB fields above are at most 32 bits and the sector is bounded.
        let total_sectors = short_total.max(long_total);
        let fat_start = reserved_sectors * sector;
        let fat_size = fat_sectors * sector;
        let root_start = fat_start + fat_size * fat_copies;
        let data_start = root_start + (root_size as u64).div_ceil(sector) * sector;
        let volume_size = total_sectors * sector;
        if volume_size > source_size || data_start >= volume_size {
            return Err(Error::InvalidGeometry);
        }
        let cluster_size = sector * cluster_sectors;
        let clusters = (volume_size - data_start) / cluster_size;
        if !(4085..65525).contains(&clusters) {
            return Err(Error::UnsupportedFatType);
        }
        let fat_entries = clusters as usize + usize::from(FIRST_CLUSTER);
        if fat_entries as u64 * 2 > fat_size {
            return Err(Error::InvalidFat);
        }
        Ok(Self {
            fat_start,
            fat_size,
            fat_copies,
            root_start,
            root_size,
            data_start,
            cluster_size,
            fat_entries,
            media_descriptor,
        })
    }

    fn read_fat(
        &self,
        read_at: &mut impl FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> Result<Vec<u16>, Error> {
        let mut bytes = vec![0; self.fat_entries * 2];
        read_at(self.fat_start, &mut bytes)?;
        if self.fat_copies == 2 {
            let mut mirror = vec![0; bytes.len()];
            read_at(self.fat_start + self.fat_size, &mut mirror)?;
            if bytes != mirror {
                return Err(Error::FatCopiesDiffer);
            }
        }
        if word(&bytes, 0) != (0xff00 | u16::from(self.media_descriptor))
            || word(&bytes, 2) < END_OF_CHAIN
        {
            return Err(Error::InvalidFat);
        }
        let (entries, _) = bytes.as_chunks::<2>();
        Ok(entries.iter().copied().map(u16::from_le_bytes).collect())
    }
}

/// Parse all allocation owners before publishing a layout. Supply the logical
/// and physical block sizes of the resource that would service the maps.
/// The resource starts at the FAT volume, for example a disk partition image.
pub fn parse(
    source: &mut (impl Read + Seek),
    medium: MediumId,
    block_size: u64,
    physical_block_size: u64,
) -> Result<Image, Error> {
    let source_size = source.seek(SeekFrom::End(0))?;
    parse_at(
        source_size,
        medium,
        block_size,
        physical_block_size,
        |offset, bytes| {
            source.seek(SeekFrom::Start(offset))?;
            source.read_exact(bytes)
        },
    )
}

/// The block resource supplies its verified capacity and positional reads.
pub fn parse_at(
    source_size: u64,
    medium: MediumId,
    block_size: u64,
    physical_block_size: u64,
    mut read_at: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> Result<Image, Error> {
    let alignment = block_size.max(physical_block_size);
    if !block_size.is_power_of_two()
        || !physical_block_size.is_power_of_two()
        || alignment > u32::MAX as u64
        || source_size > i64::MAX as u64
        || !source_size.is_multiple_of(alignment)
    {
        return Err(Error::InvalidGeometry);
    }
    let mut boot = [0; 512];
    read_at(0, &mut boot)?;
    let geometry = Geometry::from_boot(&boot, source_size)?;
    let fat = geometry.read_fat(&mut read_at)?;
    let mut root = vec![0; geometry.root_size];
    read_at(geometry.root_start, &mut root)?;

    let reserved_end = geometry.data_start.next_multiple_of(alignment);
    let mut allocations = vec![Allocation {
        physical: ByteRange::new(0, reserved_end)?,
        kind: AllocationKind::Reserved,
    }];
    let mut files = Vec::new();
    let mut names = HashSet::new();
    let mut claimed = vec![false; fat.len()];
    let (entries, _) = root.as_chunks::<DIR_ENTRY_SIZE>();
    let mut saw_end = false;
    for (slot, entry) in entries.iter().enumerate() {
        match entry[0] {
            0 => {
                saw_end = true;
                continue;
            }
            0xe5 => continue,
            _ if saw_end => return Err(Error::InvalidDirectory),
            _ => (),
        }
        let attributes = entry[11];
        let cluster = word(entry, 26);
        if attributes == 0x0f {
            if cluster != 0 {
                return Err(Error::InvalidDirectory);
            }
            continue;
        }
        if attributes & 0xc0 != 0 || word(entry, 20) != 0 {
            return Err(Error::InvalidDirectory);
        }
        if attributes & 0x10 != 0 {
            return Err(Error::DirectoryUnsupported);
        }
        let size = u64::from(dword(entry, 28));
        if attributes & 0x08 != 0 {
            if cluster != 0 || size != 0 {
                return Err(Error::InvalidDirectory);
            }
            continue;
        }
        let short_name = entry[..11].try_into().unwrap();
        if !names.insert(short_name) {
            return Err(Error::InvalidDirectory);
        }
        let clusters = size.div_ceil(geometry.cluster_size);
        let chain = claim_chain(&fat, &mut claimed, cluster, clusters)?;
        let mut logical_start = 0;
        let runs: Vec<_> = chain
            .into_iter()
            .map(|run| {
                let length = u64::from(run.end - run.start) * geometry.cluster_size;
                let mapped = FileRun {
                    logical_start,
                    physical_start: geometry.data_start
                        + u64::from(run.start - FIRST_CLUSTER) * geometry.cluster_size,
                    length,
                };
                logical_start += length;
                mapped
            })
            .collect();
        let file = File {
            node: Node {
                id: slot as u64 + 2,
                generation: 1,
            },
            size,
            short_name,
            runs,
        };
        if size == logical_start
            && file.runs.iter().all(|run| {
                run.physical_start.is_multiple_of(alignment) && run.length.is_multiple_of(alignment)
            })
        {
            for run in &file.runs {
                allocations.push(Allocation {
                    physical: ByteRange::new(run.physical_start, run.length)?,
                    kind: AllocationKind::Exclusive {
                        file: file.node,
                        logical_start: run.logical_start,
                    },
                });
            }
        }
        files.push(file);
    }
    if fat
        .iter()
        .zip(&claimed)
        .skip(usize::from(FIRST_CLUSTER))
        .any(|(&entry, &owned)| !owned && !matches!(entry, 0 | BAD_CLUSTER))
    {
        return Err(Error::UnownedCluster);
    }

    let layout = MediumLayout::new(
        medium,
        source_size / block_size,
        block_size,
        physical_block_size,
        allocations,
    )?;
    Ok(Image { layout, files })
}

/// Visit each claimed cluster exactly once and merge consecutive disk clusters
/// in the order of the file's logical bytes.
fn claim_chain(
    fat: &[u16],
    claimed: &mut [bool],
    mut cluster: u16,
    count: u64,
) -> Result<Vec<Range<u16>>, Error> {
    if (count == 0 && cluster != 0) || count > (fat.len() - 2) as u64 {
        return Err(Error::InvalidChain);
    }
    let mut runs: Vec<Range<u16>> = Vec::new();
    for _ in 0..count {
        let index = usize::from(cluster);
        if !(FIRST_CLUSTER..RESERVED_CLUSTER).contains(&cluster) || index >= fat.len() {
            return Err(Error::InvalidChain);
        }
        if std::mem::replace(&mut claimed[index], true) {
            return Err(Error::ReusedCluster);
        }
        match runs.last_mut() {
            Some(run) if run.end == cluster => run.end += 1,
            _ => runs.push(cluster..cluster + 1),
        }
        cluster = fat[index];
    }
    if count != 0 && cluster < END_OF_CHAIN {
        return Err(Error::InvalidChain);
    }
    Ok(runs)
}

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn dword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
