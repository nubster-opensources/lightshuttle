//! Global cap on simultaneously open websockets.
//!
//! The control plane serves logs and lifecycle events over websockets. Every
//! open socket holds a task and a stream, so the number of sockets is bounded
//! by a shared pool of slots. A handler takes a slot before upgrading the
//! request and keeps it until the socket ends.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Number of websockets allowed at once when the embedder sets no limit.
pub(crate) const DEFAULT_WEBSOCKET_LIMIT: usize = 64;

/// Shared pool of websocket slots, cheap to clone.
#[derive(Clone, Debug)]
pub(crate) struct WebSocketSlots(Arc<Semaphore>);

impl WebSocketSlots {
    /// Build a pool holding `limit` slots. A `limit` of zero refuses every
    /// websocket.
    ///
    /// A `limit` above [`Semaphore::MAX_PERMITS`] is lowered to it, so passing
    /// `usize::MAX` to mean "no practical limit" never panics.
    pub(crate) fn new(limit: usize) -> Self {
        Self(Arc::new(Semaphore::new(limit.min(Semaphore::MAX_PERMITS))))
    }

    /// Take one slot, or return `None` when the pool is exhausted.
    ///
    /// The slot is released when the returned permit is dropped.
    pub(crate) fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.0).try_acquire_owned().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_beyond_the_semaphore_maximum_does_not_panic() {
        let slots = WebSocketSlots::new(usize::MAX);

        assert!(slots.try_acquire().is_some());
    }

    #[test]
    fn a_zero_limit_refuses_every_slot() {
        let slots = WebSocketSlots::new(0);

        assert!(slots.try_acquire().is_none());
    }
}
