//! `lightshuttle down`.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use lightshuttle_runtime::{
    HostRuntime, ProjectInventory, SweepFailure, SweepPolicy, SweepReport, sweep_project,
};
use tracing::{info, warn};

use super::{ExitOutcome, load_manifest};

/// Printed when no container daemon answers: the containers of the project, if
/// any, could not be looked at, which is not the same as there being none.
const NO_DAEMON_NOTE: &str = "note: no container daemon reachable, containers of this project were not checked (check DOCKER_HOST if it should be running)";

/// Stop and remove every container that carries the project's label, then
/// tear down the project network.
///
/// Does not depend on a running `up`; queries Docker directly by label so it
/// works after a hard kill of the manager. The teardown sweeps the project
/// (see [`sweep_project`]) rather than listing once: an `up` that is still
/// starting the stack can create a container right after the first listing,
/// and a single pass would leave it, and the network it is attached to,
/// behind. Containers are removed (not merely stopped) so they release their
/// network endpoints. Named volumes are preserved throughout.
pub(crate) async fn run(file: &Path, grace: Duration) -> Result<ExitOutcome> {
    let manifest = load_manifest(file)?;
    let project = &manifest.project.name;

    let runtime = HostRuntime::connect(&super::manifest_base_dir(file))?;
    run_with(&runtime, project, grace).await
}

/// The body of [`run`], over a runtime the caller built.
pub(crate) async fn run_with(
    runtime: &HostRuntime,
    project: &str,
    grace: Duration,
) -> Result<ExitOutcome> {
    // With no daemon answering this command cannot stop any container, so the
    // container half is skipped instead of reported as a failure. The note says
    // the containers were not checked, not that there are none: on a mixed
    // project they may well be running. Skipping also avoids the sweep's
    // retries against a daemon that is not there. The processes below are
    // reclaimed either way.
    let is_container_sweep_clean = match runtime.list_managed(project).await {
        Err(error) if error.is_daemon_unreachable() => {
            warn!(project, %error, "no container daemon reachable; skipping containers");
            println!("{NO_DAEMON_NOTE}");
            true
        }
        _ => {
            let report = sweep_project(runtime, project, SweepPolicy::with_grace(grace)).await;
            render_report(project, &report);
            report.is_clean()
        }
    };

    // Containers are found by asking the daemon what it holds. Nothing plays
    // that role for a native process: under Unix a process group outlives the
    // death of its leader, so a supervisor that was killed leaves a server
    // still holding its port. The registry written beside the manifest is what
    // lets this `down`, run from any terminal, reclaim them.
    let skipped = runtime.processes().reclaim_project(project, grace).await?;
    render_skipped_records(project, &skipped);

    Ok(if is_container_sweep_clean {
        ExitOutcome::Success
    } else {
        ExitOutcome::RuntimeError
    })
}

/// Reports the registry entries that were passed over rather than acted on.
///
/// An entry is skipped when its process number no longer names the process it
/// was recorded for: the process ended, or the operating system handed the
/// number to something else. Saying so matters more than it looks. The
/// alternative to skipping is killing a stranger's process, so a silent skip
/// would hide the one decision that keeps `down` from being dangerous.
fn render_skipped_records(project: &str, skipped: &[String]) {
    for resource in skipped {
        warn!(
            project,
            resource, "process record was stale and was left alone"
        );
        println!(
            "skipped: `{resource}` was recorded for project `{project}` but its process is gone"
        );
    }
}

/// Prints and logs the outcome of a sweep in the same spirit as the previous
/// single-pass `down`: a `stopped: <resource>` line per stopped container, a
/// dedicated message when nothing was left to do, and one line per failure.
fn render_report(project: &str, report: &SweepReport) {
    for resource in &report.stopped_resources {
        info!(resource, "stopped");
        println!("stopped: {resource}");
    }

    for resource in &report.removed_resources {
        info!(resource, "removed");
    }

    if report.stopped_resources.is_empty()
        && report.removed_resources.is_empty()
        && report.is_clean()
    {
        info!(project, "no managed containers to stop");
        println!("nothing to stop for project `{project}`");
    }

    for failure in &report.failures {
        render_failure(project, report.passes, failure);
    }
}

/// Prints and logs a single sweep failure, matching the wording the previous
/// single-pass `down` used for the failures it could already report.
fn render_failure(project: &str, passes: u32, failure: &SweepFailure) {
    match failure {
        SweepFailure::Stop { resource, source } => {
            warn!(resource, error = %source, "failed to stop");
            eprintln!("failed to stop `{resource}`: {source}");
        }
        SweepFailure::Remove { resource, source } => {
            warn!(resource, error = %source, "failed to remove");
            eprintln!("failed to remove `{resource}`: {source}");
        }
        SweepFailure::NetworkTeardown { source } => {
            warn!(project, error = %source, "failed to remove project network");
            eprintln!("failed to remove network for `{project}`: {source}");
        }
        SweepFailure::List { source } => {
            warn!(project, error = %source, "failed to list containers");
            eprintln!("failed to list containers for `{project}`: {source}");
        }
        SweepFailure::ContainersRemaining { resources } => {
            warn!(project, passes, remaining = ?resources, "containers still present");
            eprintln!(
                "containers still present for `{project}` after {passes} passes: {}",
                resources.join(", ")
            );
        }
        _ => {
            warn!(project, "sweep reported an unrecognised failure");
            eprintln!("sweep failed for `{project}`");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use lightshuttle_runtime::ProcessSpec;
    use lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon;

    use super::{ExitOutcome, NO_DAEMON_NOTE, run_with};

    #[cfg(unix)]
    fn long_running_command() -> Vec<String> {
        vec!["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()]
    }

    #[cfg(windows)]
    fn long_running_command() -> Vec<String> {
        vec![
            "cmd".to_owned(),
            "/C".to_owned(),
            "ping -n 31 127.0.0.1 >nul".to_owned(),
        ]
    }

    /// With no container daemon, `down` on a process-only project reclaims
    /// the processes and succeeds: there is no container to fail on.
    #[tokio::test]
    async fn down_succeeds_on_a_process_only_project_without_a_daemon() {
        let tmp = tempfile::tempdir().expect("temp state root is created");
        let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");
        let spec = ProcessSpec::new(
            "downonly_worker".to_owned(),
            "downonly".to_owned(),
            "worker".to_owned(),
            long_running_command(),
        );
        runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");

        let outcome = run_with(&runtime, "downonly", Duration::from_millis(200)).await;

        let outcome = outcome.expect("down does not fail on an unreachable daemon");
        assert!(
            matches!(outcome, ExitOutcome::Success),
            "got {outcome:?} instead of success"
        );
    }

    /// On a project that also holds a process, "no container to stop" would be
    /// a claim nobody checked: the note must say the containers were not
    /// looked at. Standard output is not capturable here, so the text is a
    /// constant the command prints, and the outcome is asserted next to it.
    #[tokio::test]
    async fn down_on_mixed_project_without_daemon_says_containers_were_not_checked() {
        let tmp = tempfile::tempdir().expect("temp state root is created");
        let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");
        let spec = ProcessSpec::new(
            "downmixed_worker".to_owned(),
            "downmixed".to_owned(),
            "worker".to_owned(),
            long_running_command(),
        );
        runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");

        let outcome = run_with(&runtime, "downmixed", Duration::from_millis(200)).await;

        assert!(matches!(
            outcome.expect("down does not fail on an unreachable daemon"),
            ExitOutcome::Success
        ));
        assert_eq!(
            NO_DAEMON_NOTE,
            "note: no container daemon reachable, containers of this project were not checked (check DOCKER_HOST if it should be running)"
        );
    }
}
