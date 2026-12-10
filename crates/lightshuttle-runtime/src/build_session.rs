//! Process-unique `BuildKit` session identifiers.
//!
//! The daemon keys sessions globally, so two `lightshuttle up` processes that
//! share a daemon must never produce the same identifier.

/// Returns the next session identifier for this process.
///
/// The prefix (process id and start time) is computed once; a counter keeps
/// identifiers distinct within the process.
#[allow(dead_code)] // Skeleton: wired into `build_image` in the Green phase.
pub(crate) fn next_build_session_id() -> String {
    String::new()
}

/// Formats a session identifier from its three components.
///
/// Pure so that it can be exercised across simulated processes.
#[allow(dead_code)] // Skeleton: used by `next_build_session_id` in the Green phase.
pub(crate) fn build_session_id(process_id: u32, started_at_nanos: u128, sequence: u64) -> String {
    let _ = (process_id, started_at_nanos, sequence);
    String::new()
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
