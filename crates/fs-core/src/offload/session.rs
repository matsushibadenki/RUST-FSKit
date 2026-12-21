use super::{ByteRange, Error, Extent, MediumId, MediumLayout, Result, SessionId, valid_node};
use crate::{
    Node,
    routing::{Capabilities, Route},
};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OperationKey {
    pub session: SessionId,
    pub medium: MediumId,
    pub item: Node,
    /// Zero is an untracked mapping query.
    pub id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapAccess {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MapRequest {
    pub key: OperationKey,
    pub access: MapAccess,
    pub offset: i64,
    pub length: u64,
}

/// The adapter distinguishes rejection from accepting the final slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackDecision {
    Accepted,
    AcceptedLast,
    Full,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MapProgress {
    pub next_offset: u64,
    pub remaining: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionStatus {
    Success,
    Failed(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Completion {
    pub offset: i64,
    pub length: u64,
    pub status: CompletionStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionResult {
    Released,
    Duplicate,
    Untracked,
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Pending { request: ByteRange, next: u64 },
    Finished(Completion),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Active,
    Draining,
    Closed,
}

/// A single medium and mount. The adapter serializes calls and keeps the
/// underlying allocation immutable until the OS has drained cached mappings.
/// Per-operation pins and the lifetime of the medium are handled separately.
///
/// Operation keys are remembered until detach. When the supplied budget is
/// reached, new tracked operations fail closed; existing operations still
/// complete and untracked queries still work.
pub struct Session {
    id: SessionId,
    medium: MediumLayout,
    state: State,
    items: HashMap<Node, Route>,
    operations: HashMap<(Node, u64), Operation>,
    limit: usize,
    pending: usize,
}

impl Session {
    pub fn new(id: SessionId, medium: MediumLayout, max_operations: usize) -> Result<Self> {
        if id == [0; 2] {
            return Err(Error::InvalidIdentity);
        }
        Ok(Self {
            id,
            medium,
            state: State::Active,
            items: HashMap::new(),
            operations: HashMap::new(),
            limit: max_operations,
            pending: 0,
        })
    }

    /// Bind once before publishing an OS item. A failed later map does not
    /// change the route. The format's reported size is the exact logical EOF.
    pub fn bind_item(&mut self, item: Node, size: u64, caps: Capabilities) -> Result<Route> {
        self.require_active()?;
        if !valid_node(item) {
            return Err(Error::InvalidIdentity);
        }
        let route = if caps.route() == Route::KernelRead && self.medium.covers_file(item, size) {
            Route::KernelRead
        } else {
            Route::UserSpace
        };
        match self.items.entry(item) {
            Entry::Occupied(_) => Err(Error::ItemAlreadyBound),
            Entry::Vacant(entry) => {
                entry.insert(route);
                Ok(route)
            }
        }
    }

    pub fn route(&self, item: Node) -> Result<Route> {
        self.items.get(&item).copied().ok_or(Error::UnknownItem)
    }

    /// Verify the range before supplying a single extent. A continuation
    /// starts at the first unpacked byte (or repeats the original range).
    /// The adapter only returns Accepted after actually packing the extent.
    pub fn map(
        &mut self,
        request: MapRequest,
        mut pack: impl FnMut(Extent) -> PackDecision,
    ) -> Result<MapProgress> {
        self.require_active()?;
        self.verify_key(request.key)?;
        if request.access != MapAccess::Read {
            return Err(Error::ReadOnly);
        }
        if self.route(request.key.item)? != Route::KernelRead {
            return Err(Error::UserSpaceOnly);
        }
        let requested = ByteRange::new(
            u64::try_from(request.offset).map_err(|_| Error::InvalidRange)?,
            request.length,
        )?;
        let key = (request.key.item, request.key.id);
        let tracked = request.key.id != 0;

        let (original, start, end, is_new) = match self.operations.get(&key) {
            Some(Operation::Finished(_)) => return Err(Error::AlreadyCompleted),
            Some(Operation::Pending { request, next }) => {
                if *next >= request.end()
                    || (requested != *request
                        && (requested.start() != *next || requested.end() > request.end()))
                {
                    return Err(Error::InvalidContinuation);
                }
                (*request, *next, requested.end(), false)
            }
            None => (requested, requested.start(), requested.end(), tracked),
        };

        let remainder = ByteRange::new(start, end - start)?;
        let extents = self.medium.extents(request.key.item, remainder)?;
        if is_new {
            if self.operations.len() >= self.limit {
                return Err(Error::TooManyOperations);
            }
            self.operations.insert(
                key,
                Operation::Pending {
                    request: original,
                    next: start,
                },
            );
            self.pending += 1;
        }

        let mut next = start;
        for extent in extents {
            let decision = pack(extent);
            if decision == PackDecision::Full {
                break;
            }
            next += u64::from(extent.length());
            if let Some(Operation::Pending { next: cursor, .. }) = self.operations.get_mut(&key) {
                *cursor = next;
            }
            if decision == PackDecision::AcceptedLast {
                break;
            }
        }

        if next == start {
            if is_new {
                self.operations.remove(&key);
                self.pending -= 1;
            }
            return Err(Error::PackerFull);
        }
        Ok(MapProgress {
            next_offset: next,
            remaining: original.end() - next,
        })
    }

    /// One terminal notification per operation. A failure may describe the
    /// original range even if only a prefix was packed. A successful transfer
    /// must stay within the packed prefix. Neither case releases the medium.
    pub fn complete(
        &mut self,
        key: OperationKey,
        completion: Completion,
    ) -> Result<CompletionResult> {
        if self.state == State::Closed {
            return Err(Error::Closed);
        }
        self.verify_key(key)?;
        let start = u64::try_from(completion.offset).map_err(|_| Error::InvalidCompletion)?;
        let end = super::layout::checked_end(start, completion.length)?;
        if completion.status == CompletionStatus::Failed(0) {
            return Err(Error::InvalidCompletion);
        }
        if key.id == 0 {
            return Ok(CompletionResult::Untracked);
        }
        let operation = self
            .operations
            .get_mut(&(key.item, key.id))
            .ok_or(Error::UnknownOperation)?;
        match *operation {
            Operation::Finished(previous) if previous == completion => {
                Ok(CompletionResult::Duplicate)
            }
            Operation::Finished(_) => Err(Error::InvalidCompletion),
            Operation::Pending { request, next } => {
                let bound = match completion.status {
                    CompletionStatus::Success if completion.length == 0 => {
                        return Err(Error::InvalidCompletion);
                    }
                    CompletionStatus::Success => next,
                    CompletionStatus::Failed(_) => request.end(),
                };
                if start < request.start() || end > bound {
                    return Err(Error::InvalidCompletion);
                }
                *operation = Operation::Finished(completion);
                self.pending -= 1;
                Ok(CompletionResult::Released)
            }
        }
    }

    pub fn pending_operations(&self) -> usize {
        self.pending
    }

    pub fn begin_draining(&mut self) -> Result<()> {
        if self.state == State::Closed {
            return Err(Error::Closed);
        }
        self.state = State::Draining;
        Ok(())
    }

    /// Call only after the OS confirms I/O and use of cached mappings stopped.
    /// Draining/elapsed time alone is insufficient. Returns the number of
    /// remaining operation pins released at this point.
    pub fn confirm_os_quiesced(&mut self, id: SessionId, medium: MediumId) -> Result<usize> {
        self.verify_identity(id, medium)?;
        match self.state {
            State::Active => return Err(Error::NotDraining),
            State::Closed => return Err(Error::Closed),
            State::Draining => (),
        }
        let abandoned = self.pending;
        self.operations.clear();
        self.pending = 0;
        self.state = State::Closed;
        Ok(abandoned)
    }

    pub fn can_release_medium(&self) -> bool {
        self.state == State::Closed
    }

    fn require_active(&self) -> Result<()> {
        match self.state {
            State::Active => Ok(()),
            State::Draining => Err(Error::Draining),
            State::Closed => Err(Error::Closed),
        }
    }

    fn verify_key(&self, key: OperationKey) -> Result<()> {
        self.verify_identity(key.session, key.medium)?;
        if !valid_node(key.item) {
            return Err(Error::InvalidIdentity);
        }
        Ok(())
    }

    fn verify_identity(&self, session: SessionId, medium: MediumId) -> Result<()> {
        if self.id != session {
            return Err(Error::WrongSession);
        }
        if self.medium.id() != medium {
            return Err(Error::WrongMedium);
        }
        Ok(())
    }
}
