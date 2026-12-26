use fs_core::{Error, Result};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// Cooperative cancellation and an optional monotonic deadline for bulk operations.
#[derive(Clone, Default)]
pub struct OperationControl {
    cancelled: Option<Arc<AtomicBool>>,
    deadline: Option<Instant>,
}

impl OperationControl {
    pub fn new(cancelled: Arc<AtomicBool>, deadline: Option<Instant>) -> Self {
        Self {
            cancelled: Some(cancelled),
            deadline,
        }
    }

    pub fn check(&self) -> Result<()> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn enabled(&self) -> bool {
        self.cancelled.is_some() || self.deadline.is_some()
    }
}
