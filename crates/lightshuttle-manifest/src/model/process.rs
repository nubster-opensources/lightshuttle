//! Native process resource configuration (a command run on the host).
//!
//! A `process` resource declares a command LightShuttle executes directly on
//! the developer's machine, as a first-class member of the dependency plan.
//! It exists for the parts of a stack that are not containerised: a compiler
//! in watch mode, a language server, a worker being debugged.
//!
//! The command is never handed to a shell. See [`ProcessConfig::command`].

use std::fmt;

use indexmap::IndexMap;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::port_scheme::{PortScheme, deserialize_scheme_field};
use super::start_mode::StartMode;

/// Port a `process` listens on, with an optional scheme.
///
/// Two forms are accepted: a bare integer, or an object
/// `{ port: 5000, scheme: tcp }` that also states how the address is
/// presented. A reference such as `${resources.name.port}` always renders the
/// number, whatever the form.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum ProcessPort {
    /// Just the port number, from 1 to 65535.
    Number(#[schemars(range(min = 1))] u16),

    /// The port number and the scheme of its address.
    Detailed {
        /// The port number, from 1 to 65535.
        #[schemars(range(min = 1))]
        port: u16,
        /// Scheme under which the address is presented.
        scheme: PortScheme,
    },
}

impl ProcessPort {
    /// The port number, whichever form declared it.
    #[must_use]
    pub fn number(&self) -> u16 {
        match self {
            Self::Number(port) | Self::Detailed { port, .. } => *port,
        }
    }
}

/// Object form of a [`ProcessPort`], read on its own so that a bad field keeps
/// its message and path.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailedProcessPort {
    port: u16,
    #[serde(deserialize_with = "deserialize_scheme_field")]
    scheme: PortScheme,
}

/// Visitor dispatching on the type of the value, to avoid the generic error of
/// an untagged enum.
struct ProcessPortVisitor;

/// Convert a decoded port number, refusing `0` and anything above 65535.
fn checked_port<E: de::Error>(value: u64) -> Result<u16, E> {
    match u16::try_from(value) {
        Ok(0) => Err(E::custom("port `0` cannot be listened on; use 1 to 65535")),
        Ok(port) => Ok(port),
        Err(_) => Err(E::custom(format!("port `{value}` is out of range"))),
    }
}

impl<'de> Visitor<'de> for ProcessPortVisitor {
    type Value = ProcessPort;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a port number or an object `{ port, scheme }`")
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        checked_port(value).map(ProcessPort::Number)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        u64::try_from(value)
            .map_err(|_| E::custom(format!("port `{value}` is out of range")))
            .and_then(checked_port)
            .map(ProcessPort::Number)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let detailed = DetailedProcessPort::deserialize(MapAccessDeserializer::new(map))?;
        let port = checked_port(u64::from(detailed.port))?;
        Ok(ProcessPort::Detailed {
            port,
            scheme: detailed.scheme,
        })
    }
}

impl<'de> Deserialize<'de> for ProcessPort {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ProcessPortVisitor)
    }
}

/// Configuration of a `process` resource executed natively on the host.
///
/// Corresponds to the `process:` key in a resource entry. The runtime
/// resolves the executable, starts it in its own process group, injects the
/// declared environment on top of what it provides itself, and supervises it
/// for as long as the stack is up.
///
/// A `process` is a long-running service. Any exit, whatever the status code,
/// is a failure: a dependent does not wait for its antecedent to finish, it
/// waits for it to stand up.
///
/// A manifest holding a `process` resource cannot be exported:
/// `lightshuttle export` refuses it and names every `process` resource at
/// once, because a native process has no container image to deploy.
#[non_exhaustive]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProcessConfig {
    /// Program to run, followed by its arguments.
    ///
    /// Always a list, never a single string, and never interpreted by a
    /// shell: a manifest must read the same way on every machine, and a
    /// shell would make quoting and word splitting depend on the host.
    ///
    /// The first element names the program. The runtime resolves it against
    /// `PATH`, honouring `PATHEXT` on Windows so that `npm` finds `npm.cmd`
    /// without the manifest having to say so.
    ///
    /// An empty list is rejected by [`crate::Manifest::validate`].
    pub command: Vec<String>,

    /// Working directory the process starts in.
    ///
    /// A relative path is resolved against the manifest directory, not
    /// against the directory the command was invoked from, so the same
    /// manifest behaves identically wherever it is run from.
    ///
    /// Taken literally, never interpolated: a value containing `${` is
    /// refused by [`crate::Manifest::validate`], because the `..` check on a
    /// host path runs before interpolation and would not see a resolved value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,

    /// Environment variables injected into the process on top of those the
    /// runtime provides itself.
    ///
    /// Values are interpolated: `${env.NAME}` and
    /// `${resources.name.property}` expressions are resolved before the
    /// process starts. A value resolved from another resource is rendered
    /// from the point of view of a host process, which is not the value a
    /// container would receive for the same reference.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,

    /// Port the process is expected to listen on.
    ///
    /// Optional, because a companion that listens on nothing is a legitimate
    /// resource. Omitting it costs one thing only: another resource cannot
    /// reference this one through `${resources.<name>.host}` or
    /// `${resources.<name>.port}`, and such a reference is refused by
    /// [`crate::Manifest::validate`] rather than guessed at runtime.
    ///
    /// The port is also shown as an address on the dashboard and by
    /// `lightshuttle up`, on the address the process listens on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<ProcessPort>,

    /// Names of other resources this process must wait for before starting.
    /// Validated by [`crate::Manifest::validate`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,

    /// When `lightshuttle up` starts this resource: `automatic` (the
    /// default) or `manual`, in which case the resource is registered but
    /// left stopped until started on request.
    #[serde(default, skip_serializing_if = "StartMode::is_automatic")]
    pub start: StartMode,
}

impl ProcessConfig {
    /// Builds a [`ProcessConfig`] running `command`, with no working
    /// directory, environment, port or dependencies.
    ///
    /// Callers set the remaining fields as needed.
    #[must_use]
    pub fn new(command: Vec<String>) -> Self {
        Self {
            command,
            working_dir: None,
            env: IndexMap::new(),
            port: None,
            depends_on: Vec::new(),
            start: StartMode::default(),
        }
    }
}
