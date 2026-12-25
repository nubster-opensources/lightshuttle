//! Error types returned by container runtime operations.
//!
//! All fallible runtime methods return [`Result<T>`], which is a type alias
//! for `std::result::Result<T, RuntimeError>`.

use std::time::Duration;

/// Shorthand alias for `std::result::Result<T, `[`RuntimeError`]`>`.
///
/// Used throughout this crate so callers never have to spell out the full
/// error type on every return position.
pub type Result<T> = std::result::Result<T, RuntimeError>;

/// How a process that was expected to stay up ended, for an error message.
fn describe_unexpected_end(exit_code: Option<i32>) -> String {
    match exit_code {
        Some(code) => format!("exited with status {code} instead of staying up"),
        None => "was ended by a signal instead of staying up".to_owned(),
    }
}

/// Errors raised by a [`crate::ResourceRuntime`] implementation.
///
/// The enum is `#[non_exhaustive]`: it now covers native processes as well as
/// containers, so new variants will keep arriving, and callers must carry a
/// wildcard arm rather than be broken by each one.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// The runtime could not establish a connection to the underlying
    /// container daemon (Docker socket, Podman API, ...).
    #[error("failed to connect to the container runtime")]
    Connect(#[source] bollard::errors::Error),

    /// Pulling an image from the registry failed.
    #[error("failed to pull image `{image}`")]
    ImagePull {
        /// The image reference that the runtime tried to pull.
        image: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// The runtime refused to start the container.
    #[error("failed to start container")]
    Start(#[source] bollard::errors::Error),

    /// The runtime refused to stop a container.
    #[error("failed to stop container `{id}`")]
    Stop {
        /// Identifier of the container that could not be stopped.
        id: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// A container carries the requested name but belongs to another
    /// instance, so it was left untouched.
    #[error(
        "container `{name}` belongs to `{owner}`; stop that instance or pick another key with `--instance`"
    )]
    NotOwned {
        /// Name of the container that was refused.
        name: String,
        /// Effective name of the instance that owns it, read from its label.
        owner: String,
    },

    /// The key of a fork is already used by a fork started from another
    /// directory, so none of its objects were touched.
    #[error(
        "instance `{instance}` was already started from `{}`; pick another key with `--instance`",
        directory.display()
    )]
    InstanceKeyTaken {
        /// Effective name both forks would have.
        instance: String,
        /// Directory the existing fork was started from, read from its label.
        directory: std::path::PathBuf,
    },

    /// The runtime refused to remove a container.
    #[error("failed to remove container `{name}`")]
    Remove {
        /// Name of the container that could not be removed.
        name: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// A volume carrying a managed name is labelled for another project or
    /// resource, so mounting it would share data between two resources.
    #[error("volume `{name}` belongs to resource `{resource}` of project `{project}`")]
    ManagedVolumeOwnedByAnother {
        /// Name of the volume.
        name: String,
        /// Project its labels name.
        project: String,
        /// Resource its labels name.
        resource: String,
    },

    /// A volume carrying a managed name exists without the labels naming its
    /// project and resource, so nothing says it holds this resource's data.
    #[error(
        "volume `{name}` already exists without the labels of a managed volume; \
         remove it or rename it before starting the resource"
    )]
    ManagedVolumeNotLabelled {
        /// Name of the volume.
        name: String,
    },
    /// The runtime refused to remove a managed data volume.
    #[error("failed to remove volume `{name}`")]
    RemoveVolume {
        /// Name of the volume that could not be removed.
        name: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// The runtime could not inspect a container.
    #[error("failed to inspect container `{id}`")]
    Inspect {
        /// Identifier of the container that could not be inspected.
        id: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// A fork published no host port for a container port it declares, so a
    /// dependant has no real address to reach it on.
    #[error("`{resource}` published no host port for container port {container_port}")]
    MissingPublishedPort {
        /// Resource that was started.
        resource: String,
        /// Container port for which no host port was found.
        container_port: u16,
    },

    /// A fork was given a host port that the manifest declares for a resource.
    ///
    /// The declared ports belong to the primary instance, which may be using
    /// the port or start on it later. The resource is stopped rather than left
    /// running on it.
    #[error(
        "`{resource}` was given host port {port}, which the manifest declares for a resource of the primary instance; it was stopped"
    )]
    DeclaredPortTaken {
        /// Resource that was given the port.
        resource: String,
        /// The host port that is declared in the manifest.
        port: u16,
    },

    /// The container does not exist on the daemon.
    #[error("container `{0}` not found")]
    NotFound(String),

    /// A blocking operation exceeded its allotted time budget.
    #[error("operation `{operation}` timed out after {after:?}")]
    Timeout {
        /// Short name of the operation that timed out.
        operation: &'static str,
        /// Configured timeout.
        after: Duration,
    },

    /// Streaming logs from a container failed mid-flight.
    #[error("log stream error")]
    LogStream(#[source] bollard::errors::Error),

    /// Creating the per-project Docker bridge network failed.
    #[error("failed to create network `{name}`")]
    NetworkCreate {
        /// Name of the network that could not be created.
        name: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// Removing the per-project Docker bridge network failed.
    #[error("failed to remove network `{name}`")]
    NetworkRemove {
        /// Name of the network that could not be removed.
        name: String,
        /// Underlying error from the container daemon.
        #[source]
        source: bollard::errors::Error,
    },

    /// Building an image from a Dockerfile failed.
    #[error("failed to build image from Dockerfile")]
    Build(#[source] bollard::errors::Error),

    /// The `BuildKit` builder reported a failure in its progress stream.
    #[error("image build failed: {0}")]
    BuildFailed(String),

    /// The provided [`crate::ContainerSpec`] is structurally invalid.
    #[error("invalid container spec: {0}")]
    InvalidSpec(String),

    /// The program named by a `process` resource could not be found.
    ///
    /// Reported with the program as written in the manifest, never the
    /// expanded search path: the manifest is what the developer can fix.
    #[error("no executable named `{program}` was found on PATH")]
    ExecutableNotFound {
        /// Program as the manifest names it.
        program: String,
    },

    /// A `process` resource could not be started.
    #[error("failed to start process `{resource}` running `{program}`")]
    ProcessStart {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Program that could not be started.
        program: String,
        /// Underlying operating system error.
        #[source]
        source: std::io::Error,
    },

    /// A supervised process ended while it was expected to stay up.
    ///
    /// `exit_code` is `None` when the process was ended by a signal.
    #[error("process `{resource}` {}", describe_unexpected_end(*exit_code))]
    ProcessExited {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Exit status, or `None` when a signal ended the process.
        exit_code: Option<i32>,
    },

    /// A process of a fork ended while it was expected to stay up, on a port
    /// that was reserved for it.
    ///
    /// The usual cause is a program that ignores `PORT` and fails to bind the
    /// port it hard-codes, which another instance holds. Distinct from
    /// [`Self::ProcessExited`] so that the primary instance keeps its message.
    #[error(
        "process `{resource}` {}; it was given PORT={port}, read the port from the PORT environment variable",
        describe_unexpected_end(*exit_code)
    )]
    ProcessExitedOnReservedPort {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Exit status, or `None` when a signal ended the process.
        exit_code: Option<i32>,
        /// Port reserved for the process.
        port: u16,
    },

    /// No free loopback port could be reserved for a process of a fork.
    #[error("failed to reserve a port for process `{resource}`")]
    ProcessPortReservation {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Underlying operating system error.
        #[source]
        source: std::io::Error,
    },

    /// Every port reserved for a process of a fork was taken by another
    /// program before the process could listen on it.
    #[error("no free port could be given to process `{resource}` after {attempts} attempts")]
    ProcessPortUnavailable {
        /// Resource name as declared in the manifest.
        resource: String,
        /// How many ports were reserved and lost.
        attempts: u32,
    },

    /// The port a process of a fork was published on before its restart was
    /// taken by another program.
    ///
    /// The dependants of the process still hold that port, so a different one
    /// is never substituted: the restart fails and the dependants are stopped.
    #[error(
        "port {port}, reserved for process `{resource}` before its restart, is held by another program"
    )]
    ProcessPinnedPortUnavailable {
        /// Resource name as declared in the manifest.
        resource: String,
        /// The port the previous run was published on.
        port: u16,
    },

    /// A process of a fork is running but does not listen on the port that was
    /// reserved for it.
    ///
    /// The usual cause is a program that listens on a hard-coded port instead
    /// of the one in `PORT`.
    #[error(
        "process `{resource}` did not listen on PORT={port}; read the port from the PORT environment variable"
    )]
    ProcessNotListening {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Port reserved for the process.
        port: u16,
    },

    /// A process group could not be signalled, or did not end.
    #[error("failed to stop the process group led by {pid}: {reason}")]
    ProcessStop {
        /// Process number of the group leader.
        pid: u32,
        /// What went wrong, as the platform reported it.
        reason: String,
    },

    /// An operation named a `process` this runtime does not supervise.
    ///
    /// Distinct from [`Self::NotFound`], which names a container the daemon
    /// does not hold: this one means the identifier does not belong to this
    /// supervisor at all, which is what a `logs` or `inspect` on a process
    /// started by a different `up` looks like.
    #[error("process `{name}` is not supervised by this runtime")]
    ProcessNotSupervised {
        /// Identifier the caller passed.
        name: String,
    },

    /// The on-disk process registry of a project could not be read or written.
    #[error("failed to access the process registry at `{path}`")]
    ProcessRegistry {
        /// Path of the registry file.
        path: String,
        /// Underlying error.
        reason: String,
    },

    /// The file remembering generated passwords could not be read or written
    /// safely. The message never carries a secret.
    #[error("failed to access the generated secrets at `{path}`")]
    GeneratedSecrets {
        /// Path of the generated secrets file.
        path: String,
        /// What went wrong, without any secret value.
        reason: String,
    },
}

impl RuntimeError {
    /// Whether this error means the container daemon never answered.
    ///
    /// This is the single place that decides it, so that the operations which
    /// tolerate a missing daemon (removal by name, the bind address of a
    /// process, `ps`, `down`) cannot drift apart on what "missing" means.
    ///
    /// The decision rests on the [`bollard::errors::Error`] carried by the
    /// variant, variant by variant:
    ///
    /// - `SocketNotFoundError`: the socket or named pipe does not exist.
    ///   Unreachable.
    /// - `IOError`: the transport failed at the operating system level
    ///   (connection refused, reset, broken pipe). Unreachable.
    /// - `HyperLegacyError`: the HTTP client could not connect or send.
    ///   Unreachable.
    /// - `RequestTimeoutError`: the request received no answer in time.
    ///   Unreachable.
    /// - `DockerResponseServerError`: the daemon answered, with a refusal.
    ///   Never unreachable, whatever the status code.
    /// - `HyperResponseError`: not retained. It also covers a response that
    ///   arrived but could not be parsed, which is a daemon that answered.
    /// - Decoding errors (`JsonDataError`, `JsonSerdeError`, `StrParseError`),
    ///   URI errors, and every other variant: not retained. The daemon
    ///   answered, or the request was never sent.
    ///
    /// A variant of this enum that carries no daemon error ([`Self::Timeout`],
    /// [`Self::NotFound`] and the process variants) is never unreachable: those
    /// describe a bounded wait of ours or a native process, not the daemon.
    #[must_use]
    pub fn is_daemon_unreachable(&self) -> bool {
        use bollard::errors::Error;

        let (Self::Connect(source)
        | Self::Start(source)
        | Self::LogStream(source)
        | Self::Build(source)
        | Self::ImagePull { source, .. }
        | Self::Stop { source, .. }
        | Self::Remove { source, .. }
        | Self::RemoveVolume { source, .. }
        | Self::Inspect { source, .. }
        | Self::NetworkCreate { source, .. }
        | Self::NetworkRemove { source, .. }) = self
        else {
            return false;
        };

        matches!(
            source,
            Error::SocketNotFoundError(_)
                | Error::IOError { .. }
                | Error::HyperLegacyError { .. }
                | Error::RequestTimeoutError
        )
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeError;
    use bollard::errors::Error;

    fn answered() -> Error {
        Error::DockerResponseServerError {
            status_code: 500,
            message: "boom".to_owned(),
        }
    }

    #[test]
    fn a_missing_socket_means_the_daemon_is_unreachable() {
        let error = RuntimeError::Connect(Error::SocketNotFoundError("/x.sock".to_owned()));
        assert!(error.is_daemon_unreachable());
    }

    #[test]
    fn a_timeout_or_io_error_from_the_daemon_client_means_unreachable() {
        let timeout = RuntimeError::Remove {
            name: "c".to_owned(),
            source: Error::RequestTimeoutError,
        };
        let io = RuntimeError::NetworkCreate {
            name: "n".to_owned(),
            source: Error::IOError {
                err: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
            },
        };
        assert!(timeout.is_daemon_unreachable());
        assert!(io.is_daemon_unreachable());
    }

    #[test]
    fn a_daemon_that_answered_is_never_unreachable() {
        let refused = RuntimeError::Remove {
            name: "c".to_owned(),
            source: answered(),
        };
        let connect = RuntimeError::Connect(answered());
        assert!(!refused.is_daemon_unreachable());
        assert!(!connect.is_daemon_unreachable());
    }

    #[test]
    fn a_decoding_error_is_not_unreachable() {
        let error = RuntimeError::Inspect {
            id: "c".to_owned(),
            source: Error::JsonDataError {
                message: "bad".to_owned(),
                column: 1,
            },
        };
        assert!(!error.is_daemon_unreachable());
    }

    #[test]
    fn errors_that_do_not_come_from_the_daemon_are_not_unreachable() {
        assert!(!RuntimeError::NotFound("c".to_owned()).is_daemon_unreachable());
        assert!(!RuntimeError::InvalidSpec("x".to_owned()).is_daemon_unreachable());
    }
}
