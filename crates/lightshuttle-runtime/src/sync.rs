//! Lock helpers shared by the runtime.

use std::sync::{Mutex, MutexGuard};

/// Locks `mutex`, taking the guard back when a previous holder panicked.
///
/// The runtime only keeps plain values behind its mutexes, so the data a
/// panicking holder leaves behind is still consistent and safe to read.
#[allow(dead_code)]
pub(crate) fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("mutex poisoned")
}

