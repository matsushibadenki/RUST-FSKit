//! Read-only extent validation and tracking for a future block-device adapter.
//!
//! A format parser must supply an authoritative allocation map while it holds
//! exclusive access to an immutable medium. The reference SQLite backend
//! supplies no such map. These types do not read a device or call FSKit.
mod layout;
mod session;

pub use layout::{Allocation, AllocationKind, ByteRange, Extent, MediumLayout};
pub use session::{
    Completion, CompletionResult, CompletionStatus, MapAccess, MapProgress, MapRequest,
    OperationKey, PackDecision, Session,
};

use crate::Node;

pub type MediumId = [u8; 16];
pub type SessionId = [u64; 2];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidGeometry,
    InvalidIdentity,
    InvalidRange,
    ArithmeticOverflow,
    Unaligned,
    BeyondMedium,
    PhysicalOverlap,
    LogicalOverlap,
    UnknownItem,
    ItemAlreadyBound,
    UserSpaceOnly,
    WrongSession,
    WrongMedium,
    ReadOnly,
    Draining,
    NotDraining,
    Closed,
    TooManyOperations,
    PackerFull,
    InvalidContinuation,
    AlreadyCompleted,
    UnknownOperation,
    InvalidCompletion,
}

pub type Result<T> = std::result::Result<T, Error>;

fn valid_node(node: Node) -> bool {
    node.id != 0 && node.generation != 0
}
