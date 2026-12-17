//! The safety net of `up`: nothing of the project outlives the supervisor.

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result};
use lightshuttle_runtime::{HostRuntime, InstanceScope};
use tracing::warn;

/// Stops whatever the project registry still designates, once the stack is
/// down, so that no process of the project outlives the supervisor.
///
/// After a clean teardown the registry holds nothing and this does nothing.
/// A process found here escaped the teardown: each one is named in a warning
/// so the leak is seen instead of hidden by the cleanup. Returns the resources
/// that were still running and have been stopped.
///
/// `hurry` resolving skips the remaining grace: whatever is still running is
/// stopped with none, as the teardown of the stack does on a second request.
///
/// # Errors
///
/// Fails when the registry cannot be read or a live group cannot be stopped.
pub(super) async fn reclaim_survivors<F: Future<Output = ()>>(
    runtime: &HostRuntime,
    project: &str,
    grace: Duration,
    hurry: F,
) -> Result<Vec<String>> {
    let survivors: Vec<String> = runtime
        .processes()
        .recorded_processes(&InstanceScope::primary(project))
        .context("failed to read the process registry of the project")?
        .into_iter()
        .filter(|process| process.is_live)
        .map(|process| process.resource)
        .collect();
    if survivors.is_empty() {
        return Ok(survivors);
    }
    for resource in &survivors {
        warn!(
            project,
            resource = %resource,
            "a process outlived the stack and is being stopped"
        );
    }
    let processes = runtime.processes();
    let scope = InstanceScope::primary(project);
    let mut hurry = std::pin::pin!(hurry);
    // Biased: a request already received wins over starting the polite stop.
    // The polite stop interrupted by the request leaves its group signalled
    // and still recorded, so the hurried pass reaches it by its number.
    let outcome = tokio::select! {
        biased;
        () = &mut hurry => processes.reclaim_instance(&scope, Duration::ZERO).await,
        outcome = processes.reclaim_instance(&scope, grace) => outcome,
    };
    outcome.context("failed to stop the processes that outlived the stack")?;
    Ok(survivors)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use lightshuttle_runtime::{ContainerStatus, ProcessSpec, ResourceId};

    use super::*;

    #[cfg(windows)]
    fn long_running_command() -> Vec<String> {
        ["cmd", "/C", "ping -n 301 127.0.0.1 >nul"]
            .map(str::to_owned)
            .to_vec()
    }

    #[cfg(unix)]
    fn long_running_command() -> Vec<String> {
        ["sh", "-c", "exec sleep 300"].map(str::to_owned).to_vec()
    }

    #[tokio::test]
    async fn a_process_left_running_after_the_stack_is_named_and_stopped() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = HostRuntime::connect(root.path()).expect("runtime connects");
        let spec = ProcessSpec::new(
            "survivor_worker".to_owned(),
            InstanceScope::primary("survivor"),
            "worker".to_owned(),
            long_running_command(),
        );
        let id: ResourceId = runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("process starts");

        let reclaimed = reclaim_survivors(
            &runtime,
            "survivor",
            Duration::from_secs(2),
            std::future::pending(),
        )
        .await
        .expect("the survivor is reclaimed");

        assert_eq!(reclaimed, vec!["worker".to_owned()]);
        let status = runtime.processes().inspect(&id).await;
        assert!(
            !matches!(
                status,
                Ok(ContainerStatus::Running | ContainerStatus::Healthy)
            ),
            "the survivor must not be running, got {status:?}"
        );
        assert!(
            runtime
                .processes()
                .recorded_processes(&InstanceScope::primary("survivor"))
                .expect("registry is readable")
                .is_empty(),
            "the registry must be empty once the survivor is stopped"
        );
    }

    #[tokio::test]
    async fn a_clean_registry_reclaims_nothing() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = HostRuntime::connect(root.path()).expect("runtime connects");

        let reclaimed = reclaim_survivors(
            &runtime,
            "clean",
            Duration::from_secs(2),
            std::future::pending(),
        )
        .await
        .expect("nothing to reclaim is not a failure");

        assert!(reclaimed.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hurry_request_stops_a_survivor_that_ignores_the_polite_stop() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = HostRuntime::connect(root.path()).expect("runtime connects");
        let spec = ProcessSpec::new(
            "stubborn_worker".to_owned(),
            InstanceScope::primary("stubborn"),
            "worker".to_owned(),
            ["sh", "-c", "trap '' TERM; while true; do sleep 1; done"]
                .map(str::to_owned)
                .to_vec(),
        );
        runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("process starts");
        let hurry = tokio::time::sleep(Duration::from_millis(500));

        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            reclaim_survivors(&runtime, "stubborn", Duration::from_secs(30), hurry),
        )
        .await;

        assert!(
            outcome.is_ok(),
            "a hurry request must end the safety net well before the 30 s grace"
        );
        assert!(
            runtime
                .processes()
                .recorded_processes(&InstanceScope::primary("stubborn"))
                .expect("registry is readable")
                .is_empty(),
            "the registry must be empty once the survivor is killed"
        );
    }

    #[tokio::test]
    async fn an_already_hurried_safety_net_stops_a_survivor_without_grace() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = HostRuntime::connect(root.path()).expect("runtime connects");
        let spec = ProcessSpec::new(
            "hurried_worker".to_owned(),
            InstanceScope::primary("hurried"),
            "worker".to_owned(),
            long_running_command(),
        );
        runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("process starts");

        let reclaimed = tokio::time::timeout(
            Duration::from_secs(10),
            reclaim_survivors(
                &runtime,
                "hurried",
                Duration::from_secs(30),
                std::future::ready(()),
            ),
        )
        .await
        .expect("an already hurried safety net does not wait for the grace")
        .expect("the survivor is reclaimed");

        assert_eq!(reclaimed, vec!["worker".to_owned()]);
    }
}
