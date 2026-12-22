//! Ports pre-allocated to the native processes of a fork.
//!
//! The declared port of a process belongs to the primary instance. A fork
//! cannot ask the operating system to choose one after the start, as it does
//! for a container, because a process picks its own port; so the port is
//! chosen before, handed to the process through `PORT`, and published to its
//! dependants.

use std::collections::BTreeSet;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::time::Duration;

use lightshuttle_spec::ProcessSpec;

use crate::error::{Result, RuntimeError};

/// Environment variable through which a fork process learns the port it must
/// listen on.
pub(crate) const PORT_VARIABLE: &str = "PORT";

/// How many ports are reserved for one start before it gives up.
pub(crate) const MAX_RESERVATION_ATTEMPTS: u32 = 3;

/// Reserves a free loopback port: binds `127.0.0.1:0`, reads the port the
/// system chose and releases it.
///
/// The port is free when this returns, and nothing holds it. Another program
/// may take it before the process does; [`start_with_reservation`] absorbs
/// that race.
pub(crate) fn reserve_loopback_port() -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// Whether `port` can be bound on the loopback right now.
pub(crate) fn is_loopback_port_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// How long one connection attempt of a probe may take.
///
/// A filtered address never answers a connection attempt; without this bound
/// a single attempt would outlive any deadline of the probe.
const CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(200);

/// Whether something accepts connections on `port`, on the loopback or on
/// `bind_address`.
///
/// Both are tried: the process is told the bind address, but a program that
/// honours `PORT` and binds `127.0.0.1` (the default of most development
/// servers) listens on the loopback even when the address handed to it is the
/// project gateway.
pub(crate) async fn is_listening(bind_address: IpAddr, port: u16) -> bool {
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let addresses = if bind_address == loopback {
        vec![loopback]
    } else {
        vec![loopback, bind_address]
    };
    for address in addresses {
        let attempt = tokio::time::timeout(
            CONNECT_ATTEMPT_TIMEOUT,
            tokio::net::TcpStream::connect((address, port)),
        )
        .await;
        if matches!(attempt, Ok(Ok(_))) {
            return true;
        }
    }
    false
}

/// Whether `spec` must be given a reserved port: it declares one, and it
/// belongs to an instance that remaps host ports.
pub(crate) fn needs_reservation(spec: &ProcessSpec) -> bool {
    spec.port.is_some() && spec.scope().remaps_host_ports()
}

/// The spec a fork process is started from: the declared port replaced by
/// `reserved`, and `PORT` set to it.
///
/// Lowering refuses a fork process whose environment already holds `PORT`, so
/// there is nothing to keep here; a `PORT` that got past it is replaced rather
/// than honoured, because the port the process listens on is the one that was
/// reserved and published.
pub(crate) fn fork_launch_spec(spec: &ProcessSpec, reserved: u16) -> ProcessSpec {
    let mut launch = spec.clone();
    launch.port = Some(reserved);
    launch.env.retain(|key, _| !is_port_variable(key));
    launch
        .env
        .insert(PORT_VARIABLE.to_owned(), reserved.to_string());
    launch
}

/// Whether `key` names the `PORT` variable. Names are case-insensitive on
/// Windows, so `port` is the same variable there.
fn is_port_variable(key: &str) -> bool {
    if cfg!(windows) {
        key.eq_ignore_ascii_case(PORT_VARIABLE)
    } else {
        key == PORT_VARIABLE
    }
}

/// How one attempt to start a process on a reserved port ended.
pub(crate) enum Attempt<T> {
    /// The process started, or failed for a reason that is not the port.
    Started(T),
    /// The process ended at once and another program holds its reserved port.
    LostRace,
}

/// Starts a process on a freshly reserved port, reserving another one when
/// another program took it first, up to [`MAX_RESERVATION_ATTEMPTS`] times.
///
/// `reserve` picks a port and `attempt` starts the process on it. A port in
/// `avoided` is never started on: it is a host port the manifest declares, so
/// the primary instance may be using it. Drawing one counts as an attempt.
/// Returns the port the start succeeded on with what `attempt` produced.
///
/// # Errors
///
/// Returns [`RuntimeError::ProcessPortReservation`] when no port can be
/// reserved, [`RuntimeError::ProcessPortUnavailable`] when every attempt lost
/// its port or drew a declared one, and the error of `attempt` otherwise.
pub(crate) async fn start_with_reservation<T, Reserve, Start, Pending>(
    resource: &str,
    avoided: &BTreeSet<u16>,
    mut reserve: Reserve,
    mut attempt: Start,
) -> Result<(u16, T)>
where
    Reserve: FnMut() -> io::Result<u16>,
    Start: FnMut(u16) -> Pending,
    Pending: Future<Output = Result<Attempt<T>>>,
{
    for _ in 0..MAX_RESERVATION_ATTEMPTS {
        let port = reserve().map_err(|source| RuntimeError::ProcessPortReservation {
            resource: resource.to_owned(),
            source,
        })?;
        if avoided.contains(&port) {
            continue;
        }
        if let Attempt::Started(started) = attempt(port).await? {
            return Ok((port, started));
        }
    }
    Err(RuntimeError::ProcessPortUnavailable {
        resource: resource.to_owned(),
        attempts: MAX_RESERVATION_ATTEMPTS,
    })
}

/// Starts a process on `port`, the one its previous run was published on, and
/// on no other.
///
/// The dependants of a restarted process hold that port, so a start that
/// could not have it fails instead of reserving another. Returns the port with
/// what `attempt` produced.
///
/// # Errors
///
/// Returns [`RuntimeError::ProcessPinnedPortUnavailable`] when another program
/// holds `port`, and the error of `attempt` otherwise.
pub(crate) async fn start_on_pinned_port<T, Start, Pending>(
    resource: &str,
    port: u16,
    attempt: Start,
) -> Result<(u16, T)>
where
    Start: FnOnce(u16) -> Pending,
    Pending: Future<Output = Result<Attempt<T>>>,
{
    match attempt(port).await? {
        Attempt::Started(started) => Ok((port, started)),
        Attempt::LostRace => Err(RuntimeError::ProcessPinnedPortUnavailable {
            resource: resource.to_owned(),
            port,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::path::PathBuf;

    use lightshuttle_spec::{InstanceKey, InstanceScope};

    use super::*;

    fn spec(scope: InstanceScope, port: Option<u16>) -> ProcessSpec {
        let mut spec = ProcessSpec::new(
            "shop_web".to_owned(),
            scope,
            "web".to_owned(),
            vec!["node".to_owned()],
        );
        spec.port = port;
        spec
    }

    fn fork() -> InstanceScope {
        let key = InstanceKey::parse("k").expect("valid key");
        InstanceScope::keyed("shop", key, PathBuf::from("/w"))
    }

    #[test]
    fn reserve_loopback_port_returns_a_bindable_port() {
        let port = reserve_loopback_port().expect("a port is reserved");

        assert_ne!(port, 0);
        assert!(is_loopback_port_free(port), "the port was released");
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("the port is bindable");
    }

    #[test]
    fn a_taken_port_is_not_free() {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port is bound");
        let port = held.local_addr().expect("address is known").port();

        assert!(!is_loopback_port_free(port));
    }

    #[test]
    fn only_a_fork_process_with_a_port_needs_a_reservation() {
        assert!(needs_reservation(&spec(fork(), Some(3000))));
        assert!(!needs_reservation(&spec(fork(), None)));
        assert!(!needs_reservation(&spec(
            InstanceScope::primary("shop"),
            Some(3000)
        )));
    }

    #[test]
    fn the_launch_spec_carries_the_reserved_port_and_port_variable() {
        let launch = fork_launch_spec(&spec(fork(), Some(3000)), 41873);

        assert_eq!(launch.port, Some(41873));
        assert_eq!(launch.env.get("PORT").map(String::as_str), Some("41873"));
    }

    #[test]
    fn the_reserved_port_always_replaces_a_port_variable() {
        let mut declared = spec(fork(), Some(3000));
        declared.env = HashMap::from([("PORT".to_owned(), "7777".to_owned())]);

        let launch = fork_launch_spec(&declared, 41873);

        assert_eq!(
            launch.env["PORT"], "41873",
            "a PORT that got past lowering never bypasses the reservation"
        );
        assert_eq!(launch.port, Some(41873));
    }

    #[test]
    fn the_declared_environment_is_otherwise_kept() {
        let mut declared = spec(fork(), Some(3000));
        declared.env = HashMap::from([("MODE".to_owned(), "dev".to_owned())]);

        let launch = fork_launch_spec(&declared, 41873);

        assert_eq!(launch.env["MODE"], "dev");
    }

    #[tokio::test]
    async fn one_lost_race_recovers() {
        let mut reservations = vec![41001_u16, 41002].into_iter();
        let mut tried = Vec::new();

        let (port, started) = start_with_reservation(
            "web",
            &BTreeSet::new(),
            || Ok(reservations.next().expect("a port is left")),
            |port| {
                tried.push(port);
                let outcome = if port == 41001 {
                    Attempt::LostRace
                } else {
                    Attempt::Started("running")
                };
                async move { Ok(outcome) }
            },
        )
        .await
        .expect("the second attempt succeeds");

        assert_eq!(port, 41002);
        assert_eq!(started, "running");
        assert_eq!(tried, vec![41001, 41002]);
    }

    #[tokio::test]
    async fn a_reserved_declared_port_is_drawn_again() {
        let mut reservations = vec![41001_u16, 41002].into_iter();
        let avoided = BTreeSet::from([41001_u16]);
        let mut tried = Vec::new();

        let (port, ()) = start_with_reservation(
            "web",
            &avoided,
            || Ok(reservations.next().expect("a port is left")),
            |port| {
                tried.push(port);
                async { Ok(Attempt::Started(())) }
            },
        )
        .await
        .expect("the second draw is free");

        assert_eq!(port, 41002);
        assert_eq!(tried, vec![41002], "the declared port was never started on");
    }

    #[tokio::test]
    async fn declared_ports_count_toward_the_attempts() {
        let mut next = 41000_u16;
        let avoided = BTreeSet::from([41001_u16, 41002, 41003]);
        let mut tried = 0_u32;

        let error = start_with_reservation::<(), _, _, _>(
            "web",
            &avoided,
            || {
                next += 1;
                Ok(next)
            },
            |_| {
                tried += 1;
                async { Ok(Attempt::Started(())) }
            },
        )
        .await
        .expect_err("every draw was a declared port");

        assert_eq!(tried, 0);
        assert!(matches!(
            error,
            RuntimeError::ProcessPortUnavailable { attempts: 3, .. }
        ));
    }

    #[tokio::test]
    async fn three_lost_races_give_up() {
        let mut next = 41000_u16;
        let mut tried = 0_u32;

        let error = start_with_reservation::<(), _, _, _>(
            "web",
            &BTreeSet::new(),
            || {
                next += 1;
                Ok(next)
            },
            |_| {
                tried += 1;
                async { Ok(Attempt::LostRace) }
            },
        )
        .await
        .expect_err("every port was taken");

        assert_eq!(tried, 3);
        match error {
            RuntimeError::ProcessPortUnavailable { resource, attempts } => {
                assert_eq!(resource, "web");
                assert_eq!(attempts, 3);
            }
            other => panic!("expected ProcessPortUnavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_error_that_is_not_a_lost_race_is_not_retried() {
        let mut tried = 0_u32;

        let error = start_with_reservation::<(), _, _, _>(
            "web",
            &BTreeSet::new(),
            || Ok(41001),
            |_| {
                tried += 1;
                async {
                    Err(RuntimeError::ProcessNotSupervised {
                        name: "web".to_owned(),
                    })
                }
            },
        )
        .await
        .expect_err("the start failed");

        assert_eq!(tried, 1);
        assert!(matches!(error, RuntimeError::ProcessNotSupervised { .. }));
    }

    #[tokio::test]
    async fn a_reservation_failure_is_reported_with_the_resource() {
        let error = start_with_reservation::<(), _, _, _>(
            "web",
            &BTreeSet::new(),
            || Err(io::Error::from(io::ErrorKind::AddrNotAvailable)),
            |_| async { Ok(Attempt::LostRace) },
        )
        .await
        .expect_err("no port could be reserved");

        assert!(matches!(
            error,
            RuntimeError::ProcessPortReservation { ref resource, .. } if resource == "web"
        ));
    }
}
