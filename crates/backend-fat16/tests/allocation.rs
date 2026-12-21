use backend_fat16::{Error, Image, parse};
use fs_core::{
    Node,
    offload::{
        Completion, CompletionResult, CompletionStatus, MapAccess, MapRequest, OperationKey,
        PackDecision, Session,
    },
    routing::{Capabilities, Route},
};
use std::io::Cursor;

const SECTOR: usize = 512;
const FAT_START: usize = 5 * SECTOR;
const FAT_SIZE: usize = 17 * SECTOR;
const ROOT_START: usize = FAT_START + 2 * FAT_SIZE;
const DATA_START: usize = ROOT_START + SECTOR;
const SIZE: usize = DATA_START + 4096 * SECTOR;
const MEDIUM: [u8; 16] = [13; 16];
const MOUNT: [u64; 2] = [17, 19];

fn boot_image() -> Vec<u8> {
    let mut disk = vec![0; SIZE];
    disk[..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
    put16(&mut disk, 11, SECTOR as u16);
    disk[13] = 1;
    put16(&mut disk, 14, (FAT_START / SECTOR) as u16);
    disk[16] = 2;
    put16(&mut disk, 17, 16);
    put16(&mut disk, 19, (SIZE / SECTOR) as u16);
    disk[21] = 0xf8;
    put16(&mut disk, 22, (FAT_SIZE / SECTOR) as u16);
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    disk[DATA_START..].fill(0xdd);
    set_fat(&mut disk, 0, 0xfff8);
    set_fat(&mut disk, 1, 0xffff);
    disk
}

fn put16(disk: &mut [u8], offset: usize, value: u16) {
    disk[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn set_fat(disk: &mut [u8], cluster: u16, next: u16) {
    let offset = FAT_START + usize::from(cluster) * 2;
    for copy in [offset, offset + FAT_SIZE] {
        put16(disk, copy, next);
    }
}

fn address(cluster: u16) -> usize {
    DATA_START + usize::from(cluster - 2) * SECTOR
}

fn add_file(disk: &mut [u8], slot: usize, size: usize, chain: &[u16]) {
    let entry = ROOT_START + slot * 32;
    disk[entry..entry + 11].copy_from_slice(b"DATA0   BIN");
    disk[entry + 4] = b'0' + slot as u8;
    disk[entry + 11] = 0x20;
    put16(disk, entry + 26, chain.first().copied().unwrap_or(0));
    disk[entry + 28..entry + 32].copy_from_slice(&(size as u32).to_le_bytes());
    for (index, &cluster) in chain.iter().enumerate() {
        set_fat(
            disk,
            cluster,
            chain.get(index + 1).copied().unwrap_or(0xffff),
        );
        let start = address(cluster);
        disk[start..start + SECTOR].fill(cluster as u8);
    }
}

fn image(bytes: &[u8], physical: u64) -> Result<Image, Error> {
    parse(&mut Cursor::new(bytes), MEDIUM, SECTOR as u64, physical)
}

fn caps() -> Capabilities {
    Capabilities {
        handlers_supported: true,
        block_device: true,
        exclusive: true,
        read_only: true,
        verified_immutable_allocation: true,
        raw_bytes: true,
        passed_acceptance: true,
    }
}

fn key(item: Node) -> OperationKey {
    OperationKey {
        session: MOUNT,
        medium: MEDIUM,
        item,
        id: 7,
    }
}

#[test]
fn fragmented_file_maps_exact_image_bytes_through_completion() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, 4 * SECTOR, &[11, 12, 2, 3]);
    add_file(&mut disk, 1, SECTOR, &[4]);
    let Image { layout, files } = image(&disk, 512).unwrap();
    let mut session = Session::new(MOUNT, layout, 8).unwrap();
    for file in &files {
        assert_eq!(
            session.bind_item(file.node, file.size, caps()),
            Ok(Route::KernelRead)
        );
    }
    let file = &files[0];
    let request = MapRequest {
        key: key(file.node),
        access: MapAccess::Read,
        offset: 0,
        length: file.size,
    };

    assert_eq!(
        session.map(
            MapRequest {
                length: file.size + SECTOR as u64,
                ..request
            },
            |_| panic!("an out-of-bounds request reached the packer"),
        ),
        Err(fs_core::offload::Error::InvalidRange)
    );
    let mut recovered = Vec::new();
    for (logical, physical) in [(0, address(11)), (2 * SECTOR, address(2))] {
        let progress = session
            .map(request, |extent| {
                assert_eq!(extent.logical_start(), logical as u64);
                assert_eq!(extent.physical_start(), physical as u64);
                assert_eq!(extent.length(), 2 * SECTOR as u32);
                recovered.extend_from_slice(&disk[physical..physical + 2 * SECTOR]);
                PackDecision::AcceptedLast
            })
            .unwrap();
        assert_eq!(progress.next_offset, (logical + 2 * SECTOR) as u64);
        assert_eq!(progress.remaining, file.size - progress.next_offset);
    }
    let expected: Vec<u8> = [11, 12, 2, 3]
        .into_iter()
        .flat_map(|value| [value; SECTOR])
        .collect();
    assert_eq!(recovered, expected);

    let completion = Completion {
        offset: 0,
        length: file.size,
        status: CompletionStatus::Success,
    };
    assert_eq!(
        session.complete(request.key, completion),
        Ok(CompletionResult::Released)
    );
    assert_eq!(
        session.complete(request.key, completion),
        Ok(CompletionResult::Duplicate)
    );
    session.begin_draining().unwrap();
    assert!(!session.can_release_medium());
    assert_eq!(session.confirm_os_quiesced(MOUNT, MEDIUM), Ok(0));
    assert!(session.can_release_medium());
}

#[test]
fn only_whole_aligned_files_are_eligible_on_a_4k_resource() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, 4096, &(2..10).collect::<Vec<_>>());
    let fragmented: Vec<u16> = (10..18).chain(19..27).collect();
    add_file(&mut disk, 1, 8192, &fragmented);
    add_file(&mut disk, 2, 4095, &(34..42).collect::<Vec<_>>());
    add_file(&mut disk, 3, 0, &[]);
    let Image { layout, files } = image(&disk, 4096).unwrap();
    let mut session = Session::new(MOUNT, layout, 4).unwrap();
    for (file, expected) in files.into_iter().zip([
        Route::KernelRead,
        Route::UserSpace,
        Route::UserSpace,
        Route::UserSpace,
    ]) {
        assert_eq!(
            session.bind_item(file.node, file.size, caps()),
            Ok(expected)
        );
    }
}

#[test]
fn partial_eof_cannot_be_claimed_by_lying_about_the_file_size() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, SECTOR - 1, &[2]);
    let Image { layout, files } = image(&disk, 512).unwrap();
    let mut session = Session::new(MOUNT, layout, 4).unwrap();
    assert_eq!(
        session.bind_item(files[0].node, SECTOR as u64, caps()),
        Ok(Route::UserSpace)
    );
}

#[test]
fn invalid_geometry_cannot_publish_a_layout() {
    let mut disk = boot_image();
    assert!(matches!(
        image(&disk[..SIZE - SECTOR], 512),
        Err(Error::InvalidGeometry)
    ));
    assert!(matches!(image(&disk, 768), Err(Error::InvalidGeometry)));
    put16(&mut disk, 19, 1000);
    assert!(matches!(image(&disk, 512), Err(Error::UnsupportedFatType)));
    put16(&mut disk, 19, (SIZE / SECTOR) as u16);
    put16(&mut disk, 22, 16);
    assert!(matches!(image(&disk, 512), Err(Error::InvalidFat)));
    disk[511] = 0;
    assert!(matches!(image(&disk, 512), Err(Error::InvalidGeometry)));
}

#[test]
fn diverging_or_dirty_fat_copies_cannot_publish_a_layout() {
    let mut disk = boot_image();
    put16(&mut disk, FAT_START + FAT_SIZE + 4, 0xffff);
    assert!(matches!(image(&disk, 512), Err(Error::FatCopiesDiffer)));
    set_fat(&mut disk, 2, 0);
    set_fat(&mut disk, 1, 0x7fff);
    assert!(matches!(image(&disk, 512), Err(Error::InvalidFat)));
}

#[test]
fn invalid_fat_chains_fail_for_every_ineligible_link() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, 2 * SECTOR, &[2, 3]);
    for next in [0, 1, 4098, 0xfff0, 0xfff7, 0xfff8] {
        set_fat(&mut disk, 2, next);
        assert!(
            matches!(image(&disk, 512), Err(Error::InvalidChain)),
            "{next:#x}"
        );
    }
    set_fat(&mut disk, 2, 2);
    assert!(matches!(image(&disk, 512), Err(Error::ReusedCluster)));
    set_fat(&mut disk, 2, 3);
    set_fat(&mut disk, 3, 4);
    set_fat(&mut disk, 4, 0xffff);
    assert!(matches!(image(&disk, 512), Err(Error::InvalidChain)));
}

#[test]
fn cross_links_and_orphaned_allocations_are_rejected() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, SECTOR, &[2]);
    add_file(&mut disk, 1, SECTOR - 1, &[2]);
    assert!(matches!(image(&disk, 512), Err(Error::ReusedCluster)));
    disk[ROOT_START + 32] = 0xe5;
    set_fat(&mut disk, 6, 2);
    assert!(matches!(image(&disk, 512), Err(Error::UnownedCluster)));
    set_fat(&mut disk, 6, 0xfff7);
    assert_eq!(image(&disk, 512).unwrap().files.len(), 1);
}

#[test]
fn unsupported_directories_and_invalid_metadata_owners_are_rejected() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, SECTOR, &[2]);
    disk[ROOT_START + 11] = 0x10;
    assert!(matches!(
        image(&disk, 512),
        Err(Error::DirectoryUnsupported)
    ));
    for attributes in [0x08, 0x0f, 0x80] {
        disk[ROOT_START + 11] = attributes;
        assert!(matches!(image(&disk, 512), Err(Error::InvalidDirectory)));
    }
    disk[ROOT_START + 11] = 0x20;
    put16(&mut disk, ROOT_START + 20, 1);
    assert!(matches!(image(&disk, 512), Err(Error::InvalidDirectory)));
}

#[test]
fn an_active_slot_after_the_end_marker_cannot_hide_an_owner() {
    let mut disk = boot_image();
    add_file(&mut disk, 0, SECTOR, &[2]);
    add_file(&mut disk, 2, SECTOR, &[2]);
    assert!(matches!(image(&disk, 512), Err(Error::InvalidDirectory)));
}

#[test]
#[ignore = "requires mkfs.fat and mcopy"]
fn external_formatter_agrees_with_mtools_file_reads() {
    use std::{
        fs::{self, File},
        io::{Read, Seek, SeekFrom},
        path::Path,
        process::Command,
    };

    fn run(directory: &Path, program: &str, args: &[&str]) {
        let output = Command::new(program)
            .current_dir(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let disk_path = directory.join("fat16.img");
    File::create(&disk_path)
        .unwrap()
        .set_len(32 * 1024 * 1024)
        .unwrap();
    run(
        directory,
        "mkfs.fat",
        &["-F", "16", "-s", "4", "-n", "EVALUATION", "fat16.img"],
    );
    let expected: Vec<u8> = (0..6144).map(|index| (index * 19 % 251) as u8).collect();
    fs::write(directory.join("mapped.bin"), &expected).unwrap();
    fs::write(directory.join("tail.bin"), [0xa5; 4095]).unwrap();
    run(
        directory,
        "mcopy",
        &["-i", "fat16.img", "mapped.bin", "tail.bin", "::"],
    );
    run(
        directory,
        "mcopy",
        &["-i", "fat16.img", "::MAPPED.BIN", "reference.bin"],
    );

    let mut disk = File::open(disk_path).unwrap();
    let Image { layout, files } = parse(&mut disk, MEDIUM, 512, 512).unwrap();
    let mut session = Session::new(MOUNT, layout, 4).unwrap();
    assert_eq!(files.len(), 2);
    let mapped = files
        .iter()
        .find(|file| file.short_name == *b"MAPPED  BIN")
        .unwrap();
    let tail = files
        .iter()
        .find(|file| file.short_name == *b"TAIL    BIN")
        .unwrap();
    assert_eq!(
        session.bind_item(mapped.node, mapped.size, caps()),
        Ok(Route::KernelRead)
    );
    assert_eq!(
        session.bind_item(tail.node, tail.size, caps()),
        Ok(Route::UserSpace)
    );
    let mut recovered = vec![0; mapped.size as usize];
    let progress = session
        .map(
            MapRequest {
                key: key(mapped.node),
                access: MapAccess::Read,
                offset: 0,
                length: mapped.size,
            },
            |extent| {
                let start = extent.logical_start() as usize;
                let end = start + extent.length() as usize;
                disk.seek(SeekFrom::Start(extent.physical_start())).unwrap();
                disk.read_exact(&mut recovered[start..end]).unwrap();
                PackDecision::Accepted
            },
        )
        .unwrap();
    assert_eq!(progress.remaining, 0);
    assert_eq!(
        recovered,
        fs::read(directory.join("reference.bin")).unwrap()
    );
    assert_eq!(recovered, expected);
}
