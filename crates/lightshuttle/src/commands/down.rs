//! `lightshuttle down`.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use lightshuttle_runtime::{
    FileGeneratedSecretStore, HostRuntime, InstanceInventory, InstanceScope, SweepFailure,
    SweepPassOutcome, SweepPolicy, SweepReport, resources_of_managed_volumes,
    sweep_instance_observed,
};
use tracing::{info, warn};

use super::down_supervisor::{stop_supervisor, teardown_patience};
use super::{ExitOutcome, load_manifest};

/// Printed when no container daemon answers: the containers of the project, if
/// any, could not be looked at, which is not the same as there being none.
const NO_DAEMON_NOTE: &str = "note: no container daemon reachable, containers of this project were not checked (check DOCKER_HOST if it should be running)";

/// Stop and remove every container that carries the project's label, then
/// tear down the project network.
///
/// A live supervisor is asked to stop first (see [`stop_supervisor`]). The rest
/// does not depend on a running `up`; it queries Docker directly by label so it
/// works after a hard kill of the manager. The teardown sweeps the project
/// (see [`sweep_instance_observed`]) rather than listing once: an `up` that is still
/// starting the stack can create a container right after the first listing,
/// and a single pass would leave it, and the network it is attached to,
/// behind. Containers are removed (not merely stopped) so they release their
/// network endpoints. Named volumes are preserved unless
/// `should_discard_volumes` is set, in which case the data volumes this tool
/// created for the project are deleted once every container is gone, together
/// with the generated passwords of the resources whose volume was deleted.
pub(crate) async fn run(
    file: &Path,
    grace: Duration,
    should_discard_volumes: bool,
) -> Result<ExitOutcome> {
    let manifest = load_manifest(file)?;
    let project = &manifest.project.name;

    let base_dir = super::manifest_base_dir(file);
    let runtime = HostRuntime::connect(&base_dir)?;
    stop_supervisor(
        &base_dir,
        &InstanceScope::primary(project),
        teardown_patience(manifest.resources.len(), grace),
    )
    .await?;
    let outcome = run_with(&runtime, project, grace).await?;
    if should_discard_volumes && matches!(outcome, ExitOutcome::Success) {
        discard_volumes(&runtime, &base_dir, project).await?;
    }
    Ok(outcome)
}

/// Deletes the managed data volumes of `project` and, when a daemon answered,
/// the passwords generated for them. Only volume names are printed.
async fn discard_volumes(runtime: &HostRuntime, base_dir: &Path, project: &str) -> Result<()> {
    let scope = InstanceScope::primary(project);
    let outcome = runtime.discard_managed_volumes(&scope).await;
    let removed = outcome.removed;
    for volume in &removed {
        info!(volume = volume.name.as_str(), "removed volume");
        println!("removed volume {}", volume.name);
    }
    // Only the passwords of resources whose volume was just removed go: a
    // resource keeping its data in a volume this command did not delete keeps
    // its password, or the next `up` would draw one the data directory rejects.
    // Without a daemon nothing was removed, so nothing is erased.
    let erased = resources_of_managed_volumes(&scope, &removed);
    if !erased.is_empty() {
        FileGeneratedSecretStore::for_instance(base_dir, &scope).erase_resources(&erased)?;
    }
    match outcome.failure {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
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
    let scope = InstanceScope::primary(project);
    let is_container_sweep_clean = match runtime.list_managed(&scope).await {
        Err(error) if error.is_daemon_unreachable() => {
            warn!(project, %error, "no container daemon reachable; skipping containers");
            println!("{NO_DAEMON_NOTE}");
            true
        }
        _ => {
            let report = sweep_instance_observed(
                runtime,
                &scope,
                SweepPolicy::with_grace(grace),
                |outcome| render_pass(project, outcome),
            )
            .await;
            render_summary(project, &report);
            report.is_clean()
        }
    };

    // Containers are found by asking the daemon what it holds. Nothing plays
    // that role for a native process: under Unix a process group outlives the
    // death of its leader, so a supervisor that was killed leaves a server
    // still holding its port. The registry written beside the manifest is what
    // lets this `down`, run from any terminal, reclaim them.
    let skipped = runtime.processes().reclaim_instance(&scope, grace).await?;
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

/// Prints and logs one sweep pass the moment it ends, so a long sweep shows
/// progress and an interrupted `down` leaves what it already did on screen.
///
/// The output is plain lines, one per pass, flushed by the line-buffered
/// standard output: it carries no cursor movement, spinner or colour, so it
/// reads the same on a terminal and when redirected to a file.
fn render_pass(project: &str, outcome: &SweepPassOutcome<'_>) {
    for resource in outcome.stopped_resources {
        info!(resource, "stopped");
    }
    for resource in outcome.removed_resources {
        info!(resource, "removed");
    }
    if let Some(line) = format_pass_line(outcome) {
        println!("{line}");
    }
    for failure in outcome.failures {
        render_failure(project, outcome.pass, failure);
    }
}

/// The line announcing what a pass did, or `None` for a pass that found
/// nothing to stop or remove (an empty listing, a retried listing).
fn format_pass_line(outcome: &SweepPassOutcome<'_>) -> Option<String> {
    let mut actions = Vec::new();
    if !outcome.stopped_resources.is_empty() {
        actions.push(format!("stopped {}", outcome.stopped_resources.join(", ")));
    }
    let removed_only: Vec<&str> = outcome
        .removed_resources
        .iter()
        .filter(|resource| !outcome.stopped_resources.contains(resource))
        .map(String::as_str)
        .collect();
    if !removed_only.is_empty() {
        actions.push(format!("removed {}", removed_only.join(", ")));
    }
    if actions.is_empty() {
        None
    } else {
        Some(format!("pass {}: {}", outcome.pass, actions.join("; ")))
    }
}

/// Prints the closing line of a sweep: what it did over how many passes, or
/// that there was nothing to do.
fn render_summary(project: &str, report: &SweepReport) {
    if report.stopped_resources.is_empty()
        && report.removed_resources.is_empty()
        && report.is_clean()
    {
        info!(project, "no managed containers to stop");
    }
    println!("{}", format_summary(project, report));
}

/// The closing line of a sweep, kept free of terminal control so it is the
/// same on a terminal and in a file.
fn format_summary(project: &str, report: &SweepReport) -> String {
    if report.stopped_resources.is_empty()
        && report.removed_resources.is_empty()
        && report.is_clean()
    {
        return format!("nothing to stop for project `{project}`");
    }
    let passes = report.passes;
    let pass_word = if passes == 1 { "pass" } else { "passes" };
    let mut line = format!(
        "swept project `{project}`: {} stopped, {} removed in {passes} {pass_word}",
        report.stopped_resources.len(),
        report.removed_resources.len(),
    );
    let failures = report.failures.len();
    if failures > 0 {
        let failure_word = if failures == 1 { "failure" } else { "failures" };
        line.push_str(", ");
        line.push_str(&failures.to_string());
        line.push(' ');
        line.push_str(failure_word);
    }
    line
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
    use lightshuttle_runtime::InstanceScope;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use lightshuttle_manifest::{PostgresConfig, ResourceKind};
    use lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon;
    use lightshuttle_runtime::{FileGeneratedSecretStore, GeneratedSecretStore, ProcessSpec};

    use lightshuttle_runtime::{SweepFailure, SweepPassOutcome, SweepReport};

    use super::{
        ExitOutcome, NO_DAEMON_NOTE, discard_volumes, format_pass_line, format_summary, run_with,
    };

    /// Without a daemon no volume is removed, so no generated password is
    /// erased: the next `up` still opens the data.
    #[tokio::test]
    async fn discarding_volumes_without_a_daemon_keeps_the_generated_passwords() {
        let tmp = tempfile::tempdir().expect("temp state root is created");
        let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");
        let secrets = FileGeneratedSecretStore::for_project(tmp.path(), "keepsecrets");
        let mut kind = ResourceKind::Postgres(PostgresConfig::default());
        secrets
            .pin("keepsecrets", "db", &mut kind, true)
            .expect("a password is persisted");

        discard_volumes(&runtime, tmp.path(), "keepsecrets")
            .await
            .expect("no daemon is not an error");

        assert!(
            secrets.path().exists(),
            "the password of data that was not deleted must stay"
        );
    }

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
            InstanceScope::primary("downonly"),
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
            InstanceScope::primary("downmixed"),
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

    fn names(resources: &[&str]) -> Vec<String> {
        resources.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_pass_line_names_the_pass_and_what_it_stopped() {
        let stopped = names(&["lightshuttle_otel", "app"]);
        let outcome = SweepPassOutcome::new(1, &stopped, &stopped, &[]);

        assert_eq!(
            format_pass_line(&outcome).as_deref(),
            Some("pass 1: stopped lightshuttle_otel, app")
        );
    }

    #[test]
    fn a_pass_line_names_a_container_removed_without_a_clean_stop() {
        let stopped = names(&["db"]);
        let removed = names(&["db", "app"]);
        let outcome = SweepPassOutcome::new(2, &stopped, &removed, &[]);

        assert_eq!(
            format_pass_line(&outcome).as_deref(),
            Some("pass 2: stopped db; removed app")
        );
    }

    #[test]
    fn a_pass_that_did_nothing_has_no_line() {
        let outcome = SweepPassOutcome::new(3, &[], &[], &[]);

        assert_eq!(format_pass_line(&outcome), None);
    }

    #[test]
    fn the_summary_counts_work_and_passes() {
        let mut report = SweepReport::default();
        report.stopped_resources = names(&["otel", "app"]);
        report.removed_resources = names(&["otel", "app"]);
        report.passes = 3;

        assert_eq!(
            format_summary("demo", &report),
            "swept project `demo`: 2 stopped, 2 removed in 3 passes"
        );
    }

    #[test]
    fn the_summary_uses_the_singular_for_one_pass() {
        let mut report = SweepReport::default();
        report.stopped_resources = names(&["app"]);
        report.removed_resources = names(&["app"]);
        report.passes = 1;

        assert_eq!(
            format_summary("demo", &report),
            "swept project `demo`: 1 stopped, 1 removed in 1 pass"
        );
    }

    #[test]
    fn the_summary_says_nothing_was_left_to_stop() {
        let mut report = SweepReport::default();
        report.passes = 1;

        assert_eq!(
            format_summary("demo", &report),
            "nothing to stop for project `demo`"
        );
    }

    #[test]
    fn the_summary_counts_failures() {
        let mut report = SweepReport::default();
        report.removed_resources = names(&["app"]);
        report.failures = vec![SweepFailure::ContainersRemaining {
            resources: names(&["db"]),
        }];
        report.passes = 5;

        assert_eq!(
            format_summary("demo", &report),
            "swept project `demo`: 0 stopped, 1 removed in 5 passes, 1 failure"
        );
    }

    #[test]
    fn rendered_lines_hold_no_terminal_control() {
        let stopped = names(&["app"]);
        let outcome = SweepPassOutcome::new(1, &stopped, &stopped, &[]);
        let mut report = SweepReport::default();
        report.stopped_resources = stopped.clone();
        report.removed_resources = stopped.clone();
        report.passes = 1;

        for line in [
            format_pass_line(&outcome).expect("the pass did something"),
            format_summary("demo", &report),
        ] {
            assert!(
                !line.chars().any(char::is_control),
                "no escape, carriage return or other control in {line:?}"
            );
        }
    }
}
