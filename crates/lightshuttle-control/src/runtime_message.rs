//! Messages about runtime failures that are safe to hand to an API client.
//!
//! The text of a [`RuntimeError`] can carry host paths, image references and
//! daemon output. The API answers with a fixed message per kind of failure and
//! leaves the full detail, causes included, to the server log.

use std::fmt;

use lightshuttle_runtime::RuntimeError;

/// Fixed, interpolation-free message for a runtime failure.
///
/// The returned text names the kind of failure only. It ends with a pointer to
/// the server log, where the full detail lives.
pub(crate) fn public_message(err: &RuntimeError) -> &'static str {
    match err {
        RuntimeError::Connect(_) => {
            "the container runtime is unreachable; see the lightshuttle up logs for details"
        }
        RuntimeError::ImagePull { .. } | RuntimeError::Build(_) | RuntimeError::BuildFailed(_) => {
            "an image could not be pulled or built; see the lightshuttle up logs for details"
        }
        RuntimeError::Start(_)
        | RuntimeError::ProcessStart { .. }
        | RuntimeError::ProcessPortReservation { .. }
        | RuntimeError::ProcessPortUnavailable { .. }
        | RuntimeError::ProcessNotListening { .. }
        | RuntimeError::ExecutableNotFound { .. }
        | RuntimeError::InvalidSpec(_) => {
            "the resource could not be started; see the lightshuttle up logs for details"
        }
        RuntimeError::Stop { .. }
        | RuntimeError::Remove { .. }
        | RuntimeError::ProcessStop { .. } => {
            "the resource could not be stopped; see the lightshuttle up logs for details"
        }
        RuntimeError::NotFound(_)
        | RuntimeError::ProcessNotSupervised { .. }
        | RuntimeError::ProcessExited { .. }
        | RuntimeError::ProcessExitedOnReservedPort { .. } => {
            "the resource is not running; see the lightshuttle up logs for details"
        }
        RuntimeError::Timeout { .. } => {
            "a runtime operation timed out; see the lightshuttle up logs for details"
        }
        RuntimeError::LogStream(_) => {
            "the log stream failed; see the lightshuttle up logs for details"
        }
        _ => "the runtime operation failed; see the lightshuttle up logs for details",
    }
}

/// Display adapter printing an error followed by every cause, joined by `: `.
pub(crate) struct ErrorChain<'a>(pub &'a dyn std::error::Error);

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)?;
        let mut cause = self.0.source();
        while let Some(source) = cause {
            write!(formatter, ": {source}")?;
            cause = source.source();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUFFIX: &str = "; see the lightshuttle up logs for details";

    fn bollard_error() -> bollard::errors::Error {
        bollard::errors::Error::DockerResponseServerError {
            status_code: 500,
            message: "daemon detail".to_owned(),
        }
    }

    fn expect(err: &RuntimeError, message: &str) {
        assert_eq!(public_message(err), format!("{message}{SUFFIX}"));
    }

    #[test]
    fn error_chain_prints_every_cause() {
        let err = RuntimeError::Connect(bollard_error());
        let printed = ErrorChain(&err).to_string();
        assert_eq!(
            printed,
            "failed to connect to the container runtime: \
             Docker responded with status code 500: daemon detail"
        );
    }

    #[test]
    fn connect_is_reported_as_unreachable() {
        expect(
            &RuntimeError::Connect(bollard_error()),
            "the container runtime is unreachable",
        );
    }

    #[test]
    fn image_failures_are_reported_as_pull_or_build() {
        let message = "an image could not be pulled or built";
        expect(
            &RuntimeError::ImagePull {
                image: "registry.example/app".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(&RuntimeError::Build(bollard_error()), message);
        expect(&RuntimeError::BuildFailed("step 3".to_owned()), message);
    }

    #[test]
    fn start_failures_are_reported_as_not_started() {
        let message = "the resource could not be started";
        expect(&RuntimeError::Start(bollard_error()), message);
        expect(
            &RuntimeError::ProcessStart {
                resource: "api".to_owned(),
                program: "server".to_owned(),
                source: std::io::Error::other("denied"),
            },
            message,
        );
        expect(
            &RuntimeError::ExecutableNotFound {
                program: "server".to_owned(),
            },
            message,
        );
        expect(&RuntimeError::InvalidSpec("bad".to_owned()), message);
    }

    #[test]
    fn stop_failures_are_reported_as_not_stopped() {
        let message = "the resource could not be stopped";
        expect(
            &RuntimeError::Stop {
                id: "abc".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(
            &RuntimeError::Remove {
                name: "api".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(
            &RuntimeError::ProcessStop {
                pid: 42,
                reason: "denied".to_owned(),
            },
            message,
        );
    }

    #[test]
    fn missing_resources_are_reported_as_not_running() {
        let message = "the resource is not running";
        expect(&RuntimeError::NotFound("abc".to_owned()), message);
        expect(
            &RuntimeError::ProcessNotSupervised {
                name: "api".to_owned(),
            },
            message,
        );
        expect(
            &RuntimeError::ProcessExited {
                resource: "api".to_owned(),
                exit_code: Some(1),
            },
            message,
        );
    }

    #[test]
    fn timeout_is_reported_as_timed_out() {
        expect(
            &RuntimeError::Timeout {
                operation: "stop",
                after: std::time::Duration::from_secs(5),
            },
            "a runtime operation timed out",
        );
    }

    #[test]
    fn log_stream_failure_is_reported_as_such() {
        expect(
            &RuntimeError::LogStream(bollard_error()),
            "the log stream failed",
        );
    }

    #[test]
    fn remaining_failures_are_reported_as_a_generic_failure() {
        let message = "the runtime operation failed";
        expect(
            &RuntimeError::Inspect {
                id: "abc".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(
            &RuntimeError::NetworkCreate {
                name: "net".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(
            &RuntimeError::NetworkRemove {
                name: "net".to_owned(),
                source: bollard_error(),
            },
            message,
        );
        expect(
            &RuntimeError::ProcessRegistry {
                path: "/secret/path".to_owned(),
                reason: "secret reason".to_owned(),
            },
            message,
        );
    }
}
