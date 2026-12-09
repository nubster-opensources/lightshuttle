//! Lock helpers shared by the runtime.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks `mutex`, taking the guard back when a previous holder panicked.
///
/// The runtime only keeps plain values behind its mutexes, so the data a
/// panicking holder leaves behind is still consistent and safe to read.
pub(crate) fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};

    use super::lock_ignoring_poison;

    #[test]
    fn lock_ignoring_poison_returns_the_value_left_by_a_panicking_holder() {
        let mutex = Arc::new(Mutex::new(Vec::<u32>::new()));
        let poisoner = Arc::clone(&mutex);
        let join_result = std::thread::spawn(move || {
            let mut guard = poisoner.lock().unwrap();
            guard.push(7);
            panic!("poison the mutex on purpose");
        })
        .join();
        assert!(join_result.is_err());
        assert!(mutex.is_poisoned());

        let outcome = catch_unwind(AssertUnwindSafe(|| lock_ignoring_poison(&mutex).clone()));

        assert_eq!(
            outcome.ok(),
            Some(vec![7]),
            "a poisoned lock must hand its value back instead of panicking"
        );
    }
}
