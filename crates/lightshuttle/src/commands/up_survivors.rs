//! The safety net of `up`: nothing of the project outlives the supervisor.

use std::time::Duration;

use anyhow::{Context, Result};
use lightshuttle_runtime::HostRuntime;
use tracing::warn;

/// Stops whatever the project registry still designates, once the stack is
/// down, so that no process of the project outlives the supervisor.
///
/// After a clean teardown the registry holds nothing and this does nothing.
/// A process found here escaped the teardown: each one is named in a warning
/// so the leak is seen instead of hidden by the cleanup. Returns the resources
/// that were still running and have been stopped.
///
/// # Errors
///
/// Fails when the registry cannot be read or a live group cannot be stopped.
pub(super) async fn reclaim_survivors(
    runtime: &HostRuntime,
    project: &str,
    grace: Duration,
) -> Result<Vec<String>> {
    let survivors: Vec<String> = runtime
        .processes()
        .recorded_processes(project)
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
    runtime
        .processes()
        .reclaim_project(project, grace)
        .await
        .context("failed to stop the processes that outlived the stack")?;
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
            "survivor".to_owned(),
            "worker".to_owned(),
            long_running_command(),
        );
        let id: ResourceId = runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("process starts");

        let reclaimed = reclaim_survivors(&runtime, "survivor", Duration::from_secs(2))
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
                .recorded_processes("survivor")
                .expect("registry is readable")
                .is_empty(),
            "the registry must be empty once the survivor is stopped"
        );
    }

    #[tokio::test]
    async fn a_clean_registry_reclaims_nothing() {
        let root = tempfile::tempdir().expect("temp state root is created");
        let runtime = HostRuntime::connect(root.path()).expect("runtime connects");

        let reclaimed = reclaim_survivors(&runtime, "clean", Duration::from_secs(2))
            .await
            .expect("nothing to reclaim is not a failure");

        assert!(reclaimed.is_empty());
    }
}
