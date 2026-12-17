//! `lightshuttle ps`.

use std::path::Path;

use anyhow::Result;
use lightshuttle_runtime::{
    ContainerStatus, HostRuntime, InstanceScope, ManagedContainer, ResourceId,
};
use tracing::warn;

use super::{ExitOutcome, load_manifest};
use crate::output::format_ps;

/// Print the table of managed resources and their status.
///
/// Both natures are listed. A project that mixes containers and native
/// processes and showed only half of them would answer beside the question:
/// a developer reading a table without their worker concludes it is not
/// running, when it is.
pub(crate) async fn run(file: &Path) -> Result<ExitOutcome> {
    let manifest = load_manifest(file)?;
    let project = &manifest.project.name;

    let runtime = HostRuntime::connect(&super::manifest_base_dir(file))?;

    let rows = collect_rows(&runtime, project).await?;

    print!("{}", format_ps(&rows));
    Ok(ExitOutcome::Success)
}

/// Gathers the rows of the table: the project's containers, then its native
/// processes.
pub(crate) async fn collect_rows(
    runtime: &HostRuntime,
    project: &str,
) -> Result<Vec<ManagedContainer>> {
    // A project made only of `process` resources runs with no daemon at all,
    // so an unreachable one is not necessarily a failure here. It is said
    // rather than hidden, and the processes are listed regardless.
    let listing = match runtime.docker() {
        Ok(docker) => docker.list_managed(&InstanceScope::primary(project)).await,
        Err(error) => Err(error),
    };
    let mut rows = match listing {
        Ok(rows) => rows,
        Err(error) if error.is_daemon_unreachable() => {
            warn!(%error, "no container daemon reachable; listing native processes only");
            println!("note: no container daemon reachable, listing native processes only");
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };

    rows.extend(
        runtime
            .processes()
            .recorded_processes(&InstanceScope::primary(project))?
            .into_iter()
            .map(|recorded| ManagedContainer {
                // The process number, which is the identity the operating
                // system answers to and the one a developer would use to look
                // the process up themselves.
                id: ResourceId::new(recorded.pid.to_string()),
                resource: recorded.resource,
                status: if recorded.is_live {
                    ContainerStatus::Running
                } else {
                    // The record outlived its process. Reported as stopped
                    // rather than dropped from the table: an entry that
                    // vanished silently would look like a resource that was
                    // never declared.
                    ContainerStatus::Stopped { exit_code: None }
                },
                instance: None,
            }),
    );
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use lightshuttle_runtime::InstanceScope;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use lightshuttle_runtime::ProcessSpec;
    use lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon;

    use super::collect_rows;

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

    /// With no container daemon, the live processes are still listed.
    #[tokio::test]
    async fn processes_are_listed_when_the_daemon_is_unreachable() {
        let tmp = tempfile::tempdir().expect("temp state root is created");
        let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");
        let spec = ProcessSpec::new(
            "pslist_worker".to_owned(),
            InstanceScope::primary("pslist"),
            "worker".to_owned(),
            long_running_command(),
        );
        let id = runtime
            .processes()
            .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
            .expect("the process starts");

        let rows = collect_rows(&runtime, "pslist").await;
        runtime
            .processes()
            .stop(&id, Duration::from_millis(200))
            .await
            .expect("the process stops");

        let rows = rows.expect("an unreachable daemon is not an error for `ps`");
        assert_eq!(rows.len(), 1, "the one live process is listed: {rows:?}");
        assert_eq!(rows[0].resource, "worker");
    }
}
