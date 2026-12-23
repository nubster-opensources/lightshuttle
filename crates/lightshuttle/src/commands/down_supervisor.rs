//! The first half of `down`: asking the supervisor of the project to stop.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use lightshuttle_runtime::{InstanceScope, SupervisorIdentity, SupervisorLock};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::control_client::ControlPlane;

/// Pause between two looks at the supervisor.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Upper bound on one request to the control plane.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// What a teardown takes on top of the grace of each resource.
const TEARDOWN_MARGIN: Duration = Duration::from_secs(30);

/// Asks the live supervisor of `scope`, if any, to tear its stack down, and
/// waits for it to be gone.
///
/// It goes first because it knows the stack: it stops the resources in order,
/// and nothing is left to start one again behind the sweep that follows.
///
/// The supervisor applies its own grace. Past `patience`, a second request
/// makes it skip what remains, as a second Ctrl-C does. One that still does not
/// end is left to a warning, and the caller sweeps next to it.
pub(super) async fn stop_supervisor(
    base_dir: &Path,
    scope: &InstanceScope,
    patience: Duration,
) -> Result<()> {
    let Some(supervisor) = live_supervisor(base_dir, scope)? else {
        return Ok(());
    };
    let project = scope.effective_name();
    let pid = supervisor.pid;
    println!("stopping the supervisor of project `{project}` (pid {pid})");
    for allowed in [patience, TEARDOWN_MARGIN] {
        if request_until_gone(base_dir, scope, &supervisor, allowed).await? {
            println!("supervisor stopped");
            return Ok(());
        }
    }
    warn!(project, pid, "the supervisor did not stop");
    eprintln!("the supervisor of project `{project}` (pid {pid}) did not stop; cleaning up anyway");
    Ok(())
}

/// How long a teardown of `resources` resources may take with `grace` each.
pub(super) fn teardown_patience(resources: usize, grace: Duration) -> Duration {
    let resources = u32::try_from(resources).unwrap_or(u32::MAX);
    grace
        .saturating_mul(resources)
        .saturating_add(TEARDOWN_MARGIN)
}

/// Delivers one request, retrying until it is taken, then waits for
/// `supervisor` to be gone. `false` when it is still there after `allowed`.
///
/// The retry covers a supervisor that has just started and has not published
/// its control plane yet.
async fn request_until_gone(
    base_dir: &Path,
    scope: &InstanceScope,
    supervisor: &SupervisorIdentity,
    allowed: Duration,
) -> Result<bool> {
    let deadline = Instant::now() + allowed;
    let mut is_requested = false;
    while live_supervisor(base_dir, scope)?.is_some_and(|live| live.is_same_supervisor(supervisor))
    {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        if !is_requested {
            is_requested = request(base_dir, scope, supervisor).await;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(true)
}

/// One request, through the control plane, else by a signal where there is
/// one. Whether it was taken.
async fn request(base_dir: &Path, scope: &InstanceScope, supervisor: &SupervisorIdentity) -> bool {
    match request_through_control_plane(&scope.state_directory(base_dir)).await {
        Ok(()) => true,
        Err(error) => {
            debug!(error = %format!("{error:#}"), "control plane unavailable, trying a signal");
            supervisor.terminate()
        }
    }
}

async fn request_through_control_plane(instance_directory: &Path) -> Result<()> {
    ControlPlane::published_in(instance_directory)?
        .post("api/shutdown")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

fn live_supervisor(base_dir: &Path, scope: &InstanceScope) -> Result<Option<SupervisorIdentity>> {
    Ok(SupervisorLock::inspect(base_dir, scope)?
        .filter(|status| status.is_live)
        .map(|status| status.identity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_supervisor_there_is_nothing_to_ask() {
        let root = tempfile::tempdir().expect("tempdir");

        stop_supervisor(
            root.path(),
            &InstanceScope::primary("nobody"),
            Duration::ZERO,
        )
        .await
        .expect("no supervisor is not an error");

        assert!(
            !root.path().join(".lightshuttle").exists(),
            "looking must not write"
        );
    }

    #[test]
    fn patience_grows_with_the_stack_and_never_overflows() {
        let grace = Duration::from_secs(10);

        assert_eq!(teardown_patience(0, grace), TEARDOWN_MARGIN);
        assert_eq!(
            teardown_patience(3, grace),
            Duration::from_secs(30) + TEARDOWN_MARGIN
        );
        assert_eq!(teardown_patience(usize::MAX, Duration::MAX), Duration::MAX);
    }
}
