use fs_core::{
    Node,
    offload::{
        Allocation, AllocationKind, ByteRange, Completion, CompletionResult, CompletionStatus,
        Error, Extent, MapAccess, MapRequest, MediumLayout, OperationKey, PackDecision, Session,
    },
    routing::{Capabilities, Route},
};

const BLOCK: u64 = 4096;
const MEDIUM: [u8; 16] = [3; 16];
const MOUNT: [u64; 2] = [11, 22];
const FILE: Node = Node {
    id: 2,
    generation: 1,
};
const OTHER: Node = Node {
    id: 5,
    generation: 1,
};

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

fn region(start: u64, len: u64, kind: AllocationKind) -> Allocation {
    Allocation {
        physical: ByteRange::new(start, len).unwrap(),
        kind,
    }
}

fn file(owner: Node, logical: u64, physical: u64, len: u64) -> Allocation {
    region(
        physical,
        len,
        AllocationKind::Exclusive {
            file: owner,
            logical_start: logical,
        },
    )
}

fn medium(allocations: Vec<Allocation>) -> MediumLayout {
    MediumLayout::new(MEDIUM, 128, 512, BLOCK, allocations).unwrap()
}

fn fixture(limit: usize) -> Session {
    let disk = medium(vec![
        file(FILE, BLOCK, 7 * BLOCK, BLOCK),
        region(0, BLOCK, AllocationKind::Reserved),
        file(FILE, 0, 3 * BLOCK, BLOCK),
        file(OTHER, 0, 4 * BLOCK, BLOCK),
        region(5 * BLOCK, 2 * BLOCK, AllocationKind::Shared),
        file(FILE, 2 * BLOCK, BLOCK, BLOCK),
    ]);
    let mut mount = Session::new(MOUNT, disk, limit).unwrap();
    assert_eq!(
        mount.bind_item(FILE, 3 * BLOCK, caps()),
        Ok(Route::KernelRead)
    );
    assert_eq!(mount.bind_item(OTHER, BLOCK, caps()), Ok(Route::KernelRead));
    mount
}

fn request(id: u64, offset: i64, length: u64) -> MapRequest {
    MapRequest {
        key: OperationKey {
            session: MOUNT,
            medium: MEDIUM,
            item: FILE,
            id,
        },
        access: MapAccess::Read,
        offset,
        length,
    }
}

fn complete(offset: i64, length: u64) -> Completion {
    Completion {
        offset,
        length,
        status: CompletionStatus::Success,
    }
}

#[test]
fn geometry_accepts_real_block_units_and_rejects_integer_overflow() {
    let disk = medium(vec![]);
    assert_eq!(disk.byte_len(), 128 * 512);
    assert_eq!(disk.alignment(), BLOCK);
    for (count, size, physical, expected) in [
        (0, 512, BLOCK, Error::InvalidGeometry),
        (128, 768, BLOCK, Error::InvalidGeometry),
        (128, 512, 0, Error::InvalidGeometry),
        (128, 512, 1 << 32, Error::InvalidGeometry),
        (129, 512, BLOCK, Error::Unaligned),
        (u64::MAX, 512, BLOCK, Error::ArithmeticOverflow),
        (1 << 54, 512, BLOCK, Error::ArithmeticOverflow),
    ] {
        assert_eq!(
            MediumLayout::new(MEDIUM, count, size, physical, vec![]).unwrap_err(),
            expected
        );
    }
    assert_eq!(ByteRange::new(0, 0), Err(Error::InvalidRange));
    assert_eq!(ByteRange::new(u64::MAX, 2), Err(Error::ArithmeticOverflow));
    assert_eq!(
        ByteRange::new(i64::MAX as u64 - 1, 2),
        Err(Error::ArithmeticOverflow)
    );
    assert!(ByteRange::new(i64::MAX as u64 - 1, 1).is_ok());
}

#[test]
fn layout_rejects_boundary_and_ownership_conflicts() {
    let limit = 16 * BLOCK;
    let cases = [
        (vec![file(FILE, 0, limit, BLOCK)], Error::BeyondMedium),
        (
            vec![file(FILE, 0, limit - BLOCK, 2 * BLOCK)],
            Error::BeyondMedium,
        ),
        (vec![file(FILE, 0, 512, BLOCK)], Error::Unaligned),
        (vec![file(FILE, 512, BLOCK, BLOCK)], Error::Unaligned),
        (vec![file(FILE, 0, BLOCK, 512)], Error::Unaligned),
        (
            vec![
                region(2 * BLOCK, BLOCK, AllocationKind::Reserved),
                file(FILE, 0, BLOCK, 2 * BLOCK),
            ],
            Error::PhysicalOverlap,
        ),
        (
            vec![
                region(BLOCK, BLOCK, AllocationKind::Shared),
                file(FILE, 0, BLOCK, BLOCK),
            ],
            Error::PhysicalOverlap,
        ),
        (
            vec![
                file(FILE, 0, BLOCK, 2 * BLOCK),
                file(OTHER, 0, 2 * BLOCK, BLOCK),
            ],
            Error::PhysicalOverlap,
        ),
        (
            vec![
                file(FILE, 0, BLOCK, 2 * BLOCK),
                file(FILE, BLOCK, 4 * BLOCK, BLOCK),
            ],
            Error::LogicalOverlap,
        ),
    ];
    for (allocations, expected) in cases {
        assert_eq!(
            MediumLayout::new(MEDIUM, 16, BLOCK, BLOCK, allocations).unwrap_err(),
            expected
        );
    }
    assert!(
        MediumLayout::new(
            MEDIUM,
            16,
            BLOCK,
            BLOCK,
            vec![file(FILE, 0, limit - BLOCK, BLOCK)]
        )
        .is_ok()
    );
}

#[test]
fn route_is_fixed_and_unsupported_allocations_stay_in_userspace() {
    let variants = [
        (vec![], BLOCK, caps()), // An empty or entirely shared file has no claims.
        (vec![file(FILE, BLOCK, 5 * BLOCK, BLOCK)], 2 * BLOCK, caps()),
        (
            vec![
                file(FILE, 0, 5 * BLOCK, BLOCK),
                file(FILE, 2 * BLOCK, 6 * BLOCK, BLOCK),
            ],
            3 * BLOCK,
            caps(),
        ),
        (vec![file(FILE, 0, 5 * BLOCK, BLOCK)], BLOCK - 1, caps()), // Padded EOF.
        (vec![file(OTHER, 0, 5 * BLOCK, BLOCK)], BLOCK, caps()),
        (
            vec![file(FILE, 0, 5 * BLOCK, BLOCK)],
            BLOCK,
            Capabilities {
                raw_bytes: false,
                ..caps()
            },
        ),
    ];
    for (allocations, size, allowed) in variants {
        let mut mount = Session::new(MOUNT, medium(allocations), 8).unwrap();
        assert_eq!(mount.bind_item(FILE, size, allowed), Ok(Route::UserSpace));
        assert_eq!(
            mount.map(request(1, 0, BLOCK), |_| panic!("must not pack")),
            Err(Error::UserSpaceOnly)
        );
        assert_eq!(
            mount.bind_item(FILE, size, caps()),
            Err(Error::ItemAlreadyBound)
        );
        assert_eq!(mount.route(FILE), Ok(Route::UserSpace));
    }
}

#[test]
fn fragmented_map_never_reads_reserved_shared_or_other_file_blocks() {
    let mut mount = fixture(8);
    let mut disk = vec![0xEE; 16 * BLOCK as usize];
    // Fill only the three FILE extents. Reserved/shared and OTHER stay poison.
    for (position, value) in [(3, 11), (7, 22), (1, 33)] {
        disk[position * BLOCK as usize..(position + 1) * BLOCK as usize].fill(value);
    }
    let mut actual = Vec::new();
    let progress = mount
        .map(request(0, 0, 3 * BLOCK), |extent| {
            assert_eq!(extent.logical_start(), actual.len() as u64);
            let start = extent.physical_start() as usize;
            actual.extend_from_slice(&disk[start..start + extent.length() as usize]);
            PackDecision::Accepted
        })
        .unwrap();
    assert_eq!((progress.next_offset, progress.remaining), (3 * BLOCK, 0));
    assert_eq!(actual.len(), 3 * BLOCK as usize);
    assert_eq!(
        actual,
        [
            vec![11; BLOCK as usize],
            vec![22; BLOCK as usize],
            vec![33; BLOCK as usize]
        ]
        .concat()
    );
    assert_eq!(mount.pending_operations(), 0);
    assert!(!mount.can_release_medium());
}

#[test]
fn bounds_are_checked_before_sending_any_extent() {
    let mut mount = fixture(8);
    for (offset, len, expected) in [
        (-1, BLOCK, Error::InvalidRange),
        (0, 0, Error::InvalidRange),
        (512, BLOCK, Error::Unaligned),
        (0, BLOCK + 1, Error::Unaligned),
        (2 * BLOCK as i64, 2 * BLOCK, Error::InvalidRange),
        (3 * BLOCK as i64, BLOCK, Error::InvalidRange),
        (i64::MAX, 1, Error::ArithmeticOverflow),
        (1, u64::MAX, Error::ArithmeticOverflow),
    ] {
        assert_eq!(
            mount.map(request(9, offset, len), |_| panic!("must not pack")),
            Err(expected)
        );
    }

    let mut write = request(9, 0, BLOCK);
    write.access = MapAccess::Write;
    assert_eq!(
        mount.map(write, |_| panic!("must not pack")),
        Err(Error::ReadOnly)
    );
    assert_eq!(mount.pending_operations(), 0);
    assert_eq!(mount.route(FILE), Ok(Route::KernelRead));
}

#[test]
fn large_extent_respects_sdk_limit_and_does_not_allocate_a_giant_plan() {
    let max = (u32::MAX as u64 / BLOCK) * BLOCK;
    let size = max + BLOCK;
    let disk = MediumLayout::new(
        MEDIUM,
        (size + BLOCK) / BLOCK,
        BLOCK,
        BLOCK,
        vec![file(FILE, 0, BLOCK, size)],
    )
    .unwrap();
    let mut mount = Session::new(MOUNT, disk, 1).unwrap();
    assert_eq!(mount.bind_item(FILE, size, caps()), Ok(Route::KernelRead));
    let mut extents: Vec<Extent> = Vec::new();
    mount
        .map(request(0, 0, size), |extent| {
            extents.push(extent);
            PackDecision::Accepted
        })
        .unwrap();
    assert_eq!(extents.len(), 2);
    assert_eq!(u64::from(extents[0].length()), max);
    assert_eq!(extents[1].logical_start(), max);
    assert_eq!(extents[1].physical_start(), max + BLOCK);
    assert_eq!(u64::from(extents[1].length()), BLOCK);
}

#[test]
fn repeated_id_packs_only_the_remaining_bytes_and_releases_once() {
    let mut mount = fixture(8);
    let call = request(15, 0, 3 * BLOCK);
    let mut offers = Vec::new();
    let progress = mount
        .map(call, |extent| {
            offers.push(extent.logical_start());
            if extent.logical_start() == 0 {
                PackDecision::Accepted
            } else {
                PackDecision::Full
            }
        })
        .unwrap();
    assert_eq!(offers, [0, BLOCK]);
    assert_eq!(
        (progress.next_offset, progress.remaining),
        (BLOCK, 2 * BLOCK)
    );
    assert_eq!(mount.pending_operations(), 1);

    // A full continuation packer must preserve the already-issued operation.
    assert_eq!(
        mount.map(call, |_| PackDecision::Full),
        Err(Error::PackerFull)
    );
    assert_eq!(mount.pending_operations(), 1);

    let skipped = request(15, (2 * BLOCK) as i64, BLOCK);
    assert_eq!(
        mount.map(skipped, |_| panic!("must not pack")),
        Err(Error::InvalidContinuation)
    );
    assert_eq!(
        mount.complete(call.key, complete(0, 2 * BLOCK)),
        Err(Error::InvalidCompletion)
    );
    assert_eq!(mount.pending_operations(), 1);

    let progress = mount
        .map(call, |extent| {
            assert_eq!(extent.logical_start(), BLOCK);
            PackDecision::AcceptedLast
        })
        .unwrap();
    assert_eq!(
        (progress.next_offset, progress.remaining),
        (2 * BLOCK, BLOCK)
    );
    assert_eq!(mount.pending_operations(), 1);
    let progress = mount
        .map(request(15, (2 * BLOCK) as i64, BLOCK), |_| {
            PackDecision::Accepted
        })
        .unwrap();
    assert_eq!(progress.remaining, 0);
    let result = complete(0, 3 * BLOCK);
    assert_eq!(
        mount.complete(call.key, result),
        Ok(CompletionResult::Released)
    );
    assert_eq!(
        mount.complete(call.key, result),
        Ok(CompletionResult::Duplicate)
    );
    assert_eq!(
        mount.complete(call.key, complete(0, BLOCK)),
        Err(Error::InvalidCompletion)
    );
    assert_eq!(
        mount.map(call, |_| panic!("must not repack")),
        Err(Error::AlreadyCompleted)
    );
    assert_eq!(mount.pending_operations(), 0);
    assert!(!mount.can_release_medium());
}

#[test]
fn no_room_or_lookup_does_not_consume_an_operation_slot() {
    let mut mount = fixture(1);
    let first = request(1, 0, BLOCK);
    assert_eq!(
        mount.map(first, |_| PackDecision::Full),
        Err(Error::PackerFull)
    );
    assert_eq!(mount.pending_operations(), 0);

    let lookup = request(0, 0, BLOCK);
    for _ in 0..8 {
        mount.map(lookup, |_| PackDecision::Accepted).unwrap();
    }
    assert_eq!(
        mount.complete(lookup.key, complete(0, BLOCK)),
        Ok(CompletionResult::Untracked)
    );
    assert_eq!(mount.pending_operations(), 0);

    mount.map(first, |_| PackDecision::Accepted).unwrap();
    assert_eq!(
        mount.complete(first.key, complete(0, BLOCK)),
        Ok(CompletionResult::Released)
    );
    let second = request(2, 0, BLOCK);
    assert_eq!(
        mount.map(second, |_| panic!("budget must fail closed")),
        Err(Error::TooManyOperations)
    );
    assert_eq!(
        mount.complete(first.key, complete(0, BLOCK)),
        Ok(CompletionResult::Duplicate)
    );
}

#[test]
fn errors_and_unaligned_subrange_completions_are_tracked() {
    let mut mount = fixture(8);
    let first = request(1, 0, 3 * BLOCK);
    mount.map(first, |_| PackDecision::AcceptedLast).unwrap();
    let failure = Completion {
        status: CompletionStatus::Failed(5),
        ..complete(0, 3 * BLOCK)
    };
    assert_eq!(
        mount.complete(first.key, failure),
        Ok(CompletionResult::Released)
    );
    assert_eq!(
        mount.complete(first.key, failure),
        Ok(CompletionResult::Duplicate)
    );

    let second = request(2, BLOCK as i64, BLOCK);
    mount.map(second, |_| PackDecision::Accepted).unwrap();
    assert_eq!(
        mount.complete(second.key, complete(BLOCK as i64, 0)),
        Err(Error::InvalidCompletion)
    );
    assert_eq!(
        mount.complete(second.key, complete(-1, BLOCK)),
        Err(Error::InvalidCompletion)
    );
    assert_eq!(
        mount.complete(second.key, complete(i64::MAX, 2)),
        Err(Error::ArithmeticOverflow)
    );
    assert_eq!(
        mount.complete(second.key, complete((BLOCK + 17) as i64, 100)),
        Ok(CompletionResult::Released)
    );
    assert_eq!(mount.pending_operations(), 0);
}

#[test]
fn session_item_generation_and_device_prevent_stale_notifications() {
    let mut mount = fixture(8);
    let first = request(7, 0, BLOCK);
    mount.map(first, |_| PackDecision::Accepted).unwrap();
    let other = MapRequest {
        key: OperationKey {
            item: OTHER,
            ..first.key
        },
        ..first
    };
    mount.map(other, |_| PackDecision::Accepted).unwrap();
    let done = complete(0, BLOCK);
    assert_eq!(
        mount.complete(
            OperationKey {
                session: [1, 1],
                ..first.key
            },
            done
        ),
        Err(Error::WrongSession)
    );
    assert_eq!(
        mount.complete(
            OperationKey {
                medium: [4; 16],
                ..first.key
            },
            done
        ),
        Err(Error::WrongMedium)
    );
    assert_eq!(
        mount.complete(
            OperationKey {
                item: Node {
                    generation: 2,
                    ..FILE
                },
                ..first.key
            },
            done
        ),
        Err(Error::UnknownOperation)
    );
    assert_eq!(mount.pending_operations(), 2);
    assert_eq!(
        mount.complete(first.key, done),
        Ok(CompletionResult::Released)
    );
    assert_eq!(
        mount.complete(first.key, done),
        Ok(CompletionResult::Duplicate)
    );
    assert_eq!(mount.pending_operations(), 1);
    assert_eq!(
        mount.complete(other.key, done),
        Ok(CompletionResult::Released)
    );
}

#[test]
fn media_disconnect_drains_without_reusing_cached_extents() {
    let mut mount = fixture(8);
    let first = request(1, 0, BLOCK);
    let second = request(2, 0, 3 * BLOCK);
    mount
        .map(request(0, 0, BLOCK), |_| PackDecision::Accepted)
        .unwrap();
    mount.map(first, |_| PackDecision::Accepted).unwrap();
    mount.map(second, |_| PackDecision::AcceptedLast).unwrap();
    assert_eq!(
        mount.confirm_os_quiesced(MOUNT, MEDIUM),
        Err(Error::NotDraining)
    );
    mount.begin_draining().unwrap();
    mount.begin_draining().unwrap();
    assert!(!mount.can_release_medium());
    assert_eq!(mount.pending_operations(), 2);
    assert_eq!(
        mount.map(second, |_| panic!("media is draining")),
        Err(Error::Draining)
    );
    assert_eq!(
        mount.map(request(0, 0, BLOCK), |_| panic!("media is draining")),
        Err(Error::Draining)
    );
    assert_eq!(
        mount.complete(first.key, complete(0, BLOCK)),
        Ok(CompletionResult::Released)
    );
    assert!(!mount.can_release_medium());
    assert_eq!(
        mount.confirm_os_quiesced(MOUNT, [5; 16]),
        Err(Error::WrongMedium)
    );
    assert_eq!(mount.pending_operations(), 1);
    assert_eq!(mount.confirm_os_quiesced(MOUNT, MEDIUM), Ok(1));
    assert_eq!(mount.pending_operations(), 0);
    assert!(mount.can_release_medium());
    assert_eq!(mount.confirm_os_quiesced(MOUNT, MEDIUM), Err(Error::Closed));
    assert_eq!(
        mount.complete(second.key, complete(0, BLOCK)),
        Err(Error::Closed)
    );
    assert_eq!(mount.route(FILE), Ok(Route::KernelRead));
}

#[test]
fn packer_failure_cannot_drop_a_potentially_published_pin() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut mount = fixture(8);
    let call = request(22, 0, BLOCK);
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let _ = mount.map(call, |_| panic!("adapter failed while packing"));
    }));
    assert!(failure.is_err());
    assert_eq!(mount.pending_operations(), 1);
    assert!(!mount.can_release_medium());
    mount.begin_draining().unwrap();
    assert_eq!(mount.confirm_os_quiesced(MOUNT, MEDIUM), Ok(1));
}
