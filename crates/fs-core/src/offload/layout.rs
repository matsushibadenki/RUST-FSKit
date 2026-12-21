use super::{Error, MediumId, Result, valid_node};
use crate::Node;
use std::collections::HashMap;

/// A nonempty, half-open byte range representable by FSKit's signed offsets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    pub fn new(start: u64, length: u64) -> Result<Self> {
        let end = checked_end(start, length)?;
        if length == 0 {
            return Err(Error::InvalidRange);
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }

    pub fn length(self) -> u64 {
        self.end - self.start
    }

    fn aligned(self, alignment: u64) -> bool {
        self.start.is_multiple_of(alignment) && self.end.is_multiple_of(alignment)
    }
}

pub(super) fn checked_end(start: u64, length: u64) -> Result<u64> {
    start
        .checked_add(length)
        .filter(|end| *end <= i64::MAX as u64)
        .ok_or(Error::ArithmeticOverflow)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllocationKind {
    /// The format parser established the exact owner and its file offset.
    Exclusive {
        file: Node,
        logical_start: u64,
    },
    /// For example a superblock, a partition header or a journal.
    Reserved,
    Shared,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Allocation {
    pub physical: ByteRange,
    pub kind: AllocationKind,
}

/// A validated direct-read extent. Only a checked layout can construct one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Extent {
    logical_start: u64,
    physical_start: u64,
    length: u32,
}

impl Extent {
    pub fn logical_start(self) -> u64 {
        self.logical_start
    }

    pub fn physical_start(self) -> u64 {
        self.physical_start
    }

    /// Length in bytes. Always nonzero and at most the SDK packer limit.
    pub fn length(self) -> u32 {
        self.length
    }
}

#[derive(Debug)]
pub(super) struct FileExtent {
    logical: ByteRange,
    physical_start: u64,
}

/// Resource-relative geometry and a frozen allocation map established by the
/// format parser. Unclaimed regions cannot be mapped. Shared regions appear
/// as a single inaccessible claim, never as overlapping exclusive claims.
#[derive(Debug)]
pub struct MediumLayout {
    id: MediumId,
    byte_len: u64,
    alignment: u64,
    files: HashMap<Node, Vec<FileExtent>>,
}

impl MediumLayout {
    pub fn new(
        id: MediumId,
        block_count: u64,
        block_size: u64,
        physical_block_size: u64,
        mut allocations: Vec<Allocation>,
    ) -> Result<Self> {
        let alignment = block_size.max(physical_block_size);
        if id == [0; 16] {
            return Err(Error::InvalidIdentity);
        }
        if block_count == 0
            || !block_size.is_power_of_two()
            || !physical_block_size.is_power_of_two()
            || alignment > u32::MAX as u64
        {
            return Err(Error::InvalidGeometry);
        }
        let byte_len = block_count
            .checked_mul(block_size)
            .filter(|length| *length <= i64::MAX as u64)
            .ok_or(Error::ArithmeticOverflow)?;
        if !byte_len.is_multiple_of(alignment) {
            return Err(Error::Unaligned);
        }

        allocations.sort_unstable_by_key(|entry| entry.physical.start());
        let mut previous_end = 0;
        let mut files: HashMap<Node, Vec<FileExtent>> = HashMap::new();
        for entry in allocations {
            let range = entry.physical;
            if range.end() > byte_len {
                return Err(Error::BeyondMedium);
            }
            if !range.aligned(alignment) {
                return Err(Error::Unaligned);
            }
            if range.start() < previous_end {
                return Err(Error::PhysicalOverlap);
            }
            previous_end = range.end();

            if let AllocationKind::Exclusive {
                file,
                logical_start,
            } = entry.kind
            {
                if !valid_node(file) {
                    return Err(Error::InvalidIdentity);
                }
                let logical = ByteRange::new(logical_start, range.length())?;
                if !logical.aligned(alignment) {
                    return Err(Error::Unaligned);
                }
                files.entry(file).or_default().push(FileExtent {
                    logical,
                    physical_start: range.start(),
                });
            }
        }

        for extents in files.values_mut() {
            extents.sort_unstable_by_key(|extent| extent.logical.start());
            if extents
                .windows(2)
                .any(|pair| pair[1].logical.start() < pair[0].logical.end())
            {
                return Err(Error::LogicalOverlap);
            }
        }
        Ok(Self {
            id,
            byte_len,
            alignment,
            files,
        })
    }

    pub fn id(&self) -> MediumId {
        self.id
    }

    pub fn byte_len(&self) -> u64 {
        self.byte_len
    }

    pub fn alignment(&self) -> u64 {
        self.alignment
    }

    /// A direct-read file has exact, exclusive coverage from byte zero to EOF.
    /// Sparse files, unclaimed/shared blocks and padded tails cannot pass.
    pub(super) fn covers_file(&self, item: Node, size: u64) -> bool {
        let Some(extents) = self.files.get(&item) else {
            return false;
        };
        let mut end = 0;
        for extent in extents {
            if extent.logical.start() != end {
                return false;
            }
            end = extent.logical.end();
        }
        end == size
    }

    pub(super) fn extents(&self, item: Node, range: ByteRange) -> Result<Extents<'_>> {
        if !range.aligned(self.alignment) {
            return Err(Error::Unaligned);
        }
        let extents = self.files.get(&item).ok_or(Error::UserSpaceOnly)?;
        // Session admission established exact coverage for this item.
        let index = extents.partition_point(|extent| extent.logical.end() <= range.start());
        if index == extents.len() || range.end() > extents.last().unwrap().logical.end() {
            return Err(Error::InvalidRange);
        }
        let max = (u32::MAX as u64 / self.alignment) * self.alignment;
        Ok(Extents {
            extents: &extents[index..],
            cursor: range.start(),
            end: range.end(),
            max,
        })
    }
}

pub(super) struct Extents<'a> {
    extents: &'a [FileExtent],
    cursor: u64,
    end: u64,
    max: u64,
}

impl Iterator for Extents<'_> {
    type Item = Extent;

    fn next(&mut self) -> Option<Extent> {
        if self.cursor == self.end {
            return None;
        }
        let entry = self.extents.first()?;
        let logical_start = self.cursor;
        let length = (entry.logical.end().min(self.end) - logical_start).min(self.max);
        let physical_start = entry.physical_start + (logical_start - entry.logical.start());
        self.cursor += length;
        if self.cursor == entry.logical.end() {
            self.extents = &self.extents[1..];
        }
        Some(Extent {
            logical_start,
            physical_start,
            length: length as u32,
        })
    }
}
