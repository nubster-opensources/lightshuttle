//! Process-unique `BuildKit` session identifiers.
//!
//! The daemon keys sessions globally, so two `lightshuttle up` processes that
//! share a daemon must never produce the same identifier.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Returns the next session identifier for this process.
///
/// The prefix (process id and start time) is computed once; a counter keeps
/// identifiers distinct within the process.
pub(crate) fn next_build_session_id() -> String {
    static STARTED_AT_NANOS: OnceLock<u128> = OnceLock::new();
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let started_at_nanos = *STARTED_AT_NANOS.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    });
    build_session_id(
        std::process::id(),
        started_at_nanos,
        SEQUENCE.fetch_add(1, Ordering::Relaxed),
    )
}

/// Formats a session identifier from its three components.
///
/// Pure so that it can be exercised across simulated processes.
pub(crate) fn build_session_id(process_id: u32, started_at_nanos: u128, sequence: u64) -> String {
    format!("lightshuttle-build-{process_id}-{started_at_nanos:x}-{sequence}")
}

#[cfg(test)]
mod tests {
    use super::build_session_id;

    #[test]
    fn session_ids_differ_across_simulated_processes() {
        let first = build_session_id(100, 1_000_000, 0);
        let second = build_session_id(200, 1_000_000, 0);
        let third = build_session_id(100, 2_000_000, 0);
        assert!(!first.is_empty(), "an identifier must not be empty");
        assert_ne!(first, second, "different process ids must differ");
        assert_ne!(first, third, "different start times must differ");
    }

    #[test]
    fn session_ids_differ_within_a_process() {
        let first = build_session_id(100, 1_000_000, 0);
        let second = build_session_id(100, 1_000_000, 1);
        assert!(!first.is_empty(), "an identifier must not be empty");
        assert_ne!(first, second, "different sequences must differ");
    }

    #[test]
    fn session_id_contains_no_secret_and_is_a_valid_token() {
        let identifier = build_session_id(4242, 0x1234_abcd_u128, 7);
        assert!(
            identifier.starts_with("lightshuttle-build-"),
            "unexpected prefix: {identifier}"
        );
        assert!(
            identifier
                .chars()
                .all(|character| character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '-'),
            "identifier must match [a-z0-9-]: {identifier}"
        );
    }
}
