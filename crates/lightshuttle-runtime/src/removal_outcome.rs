//! Decides whether a daemon refusal to remove a container means the container
//! is already gone, or on its way out, rather than a failure.

/// Whether the daemon refusal `error` means the container no longer needs
/// removing.
///
/// A 404 says the container does not exist. A 409 says another removal of the
/// same container is already in progress, which is what a `down` racing the
/// supervisor teardown meets. Both end with the container gone, so both
/// count as removed. Every other status, and every transport error, is a real
/// failure.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "skeleton: wired into `DockerRuntime::remove` in the Green phase"
    )
)]
pub(crate) fn is_already_removed(_error: &bollard::errors::Error) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::is_already_removed;
    use bollard::errors::Error;

    fn refusal(status_code: u16) -> Error {
        Error::DockerResponseServerError {
            status_code,
            message: "refused".to_owned(),
        }
    }

    #[test]
    fn a_missing_container_counts_as_removed() {
        assert!(is_already_removed(&refusal(404)));
    }

    #[test]
    fn a_removal_already_in_progress_counts_as_removed() {
        assert!(is_already_removed(&refusal(409)));
    }

    #[test]
    fn any_other_daemon_status_is_a_real_failure() {
        for status in [500, 403, 400, 401, 304] {
            assert!(
                !is_already_removed(&refusal(status)),
                "status {status} must stay a failure"
            );
        }
    }

    #[test]
    fn a_transport_error_is_never_a_removal() {
        assert!(!is_already_removed(&Error::RequestTimeoutError));
        let io = Error::IOError {
            err: std::io::Error::other("connection reset"),
        };
        assert!(!is_already_removed(&io));
    }
}
