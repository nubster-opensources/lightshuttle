//! The data volume of a `postgres` or `redis` resource is a named volume that
//! survives `down` and is attached again by the next `up` (#450). Every cycle
//! also leaves no dangling volume behind.
//!
//! Run with `cargo test -p lightshuttle-runtime --test managed_volume_persistence
//! -- --ignored` on a machine where `docker info` succeeds.

use lightshuttle_runtime::InstanceScope;
use std::process::{Command, Stdio};
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{DockerRuntime, ResourceRuntime, ResourceSpec, from_resource};

mod common;

use common::unique_project;

const CYCLES: usize = 3;

fn docker(arguments: &[&str]) -> (bool, String) {
    let output = Command::new("docker")
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .expect("docker is installed");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    )
}

/// Names of the volumes mounted on `container` that this tool did not name:
/// the anonymous ones the daemon creates for an image `VOLUME`.
fn anonymous_volumes_of(container: &str) -> Vec<String> {
    let (_, listed) = docker(&[
        "inspect",
        "-f",
        "{{range .Mounts}}{{.Name}}\n{{end}}",
        container,
    ]);
    listed
        .lines()
        .filter(|name| !name.is_empty() && !name.starts_with("lightshuttle."))
        .map(str::to_owned)
        .collect()
}

fn spec_of(project: &str, yaml_resource: &str) -> ResourceSpec {
    let yaml = format!("project:\n  name: {project}\nresources:\n  db:\n{yaml_resource}");
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind = manifest.resources.get("db").expect("db exists");
    from_resource(&InstanceScope::primary(project), "db", kind)
        .expect("spec resolves")
        .spec
}

async fn wait_until_ready(container: &str, probe: &[&str]) {
    for _ in 0..120 {
        let mut arguments = vec!["exec", container];
        arguments.extend_from_slice(probe);
        if docker(&arguments).0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("`{container}` never became ready");
}

struct VolumeCleanup(String);

impl Drop for VolumeCleanup {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &format!("{}_db", self.0)]);
        let _ = docker(&[
            "volume",
            "rm",
            "-f",
            &format!("lightshuttle.{}.db.data", self.0),
        ]);
    }
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn postgres_data_survives_down_and_up() {
    let project = unique_project("pgvol");
    let _cleanup = VolumeCleanup(project.clone());
    let container = format!("{project}_db");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let yaml = "    postgres:\n      version: '16'\n      password: pw\n      port: 15450\n";

    let id = runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("first up");
    wait_until_ready(
        &container,
        &["pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
    )
    .await;
    let (written, _) = docker(&[
        "exec",
        &container,
        "psql",
        "-U",
        "postgres",
        "-d",
        "db",
        "-c",
        "CREATE TABLE kept (value text); INSERT INTO kept VALUES ('survives');",
    ]);
    assert!(written, "the row must be written");
    runtime
        .stop(&id, Duration::from_secs(5))
        .await
        .expect("stop");
    runtime
        .remove(&container, &InstanceScope::primary(&project))
        .await
        .expect("down");

    runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("second up");
    wait_until_ready(
        &container,
        &["pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
    )
    .await;
    let (_, value) = docker(&[
        "exec",
        &container,
        "psql",
        "-U",
        "postgres",
        "-d",
        "db",
        "-tA",
        "-c",
        "SELECT value FROM kept;",
    ]);
    assert_eq!(value, "survives", "the data did not survive down and up");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn up_and_down_cycles_leave_no_dangling_volume() {
    let project = unique_project("pgdangling");
    let _cleanup = VolumeCleanup(project.clone());
    let container = format!("{project}_db");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let yaml = "    postgres:\n      version: '16'\n      password: pw\n      port: 15451\n";

    let mut anonymous = Vec::new();
    for _ in 0..CYCLES {
        let id = runtime.start(&spec_of(&project, yaml)).await.expect("up");
        wait_until_ready(
            &container,
            &["pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
        )
        .await;
        anonymous.extend(anonymous_volumes_of(&container));
        runtime
            .stop(&id, Duration::from_secs(5))
            .await
            .expect("stop");
        runtime
            .remove(&container, &InstanceScope::primary(&project))
            .await
            .expect("down");
    }
    for name in &anonymous {
        assert!(
            !docker(&["volume", "inspect", name]).0,
            "the anonymous volume {name} was left behind by an up/down cycle"
        );
    }
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn redis_data_survives_down_and_up() {
    let project = unique_project("redisvol");
    let _cleanup = VolumeCleanup(project.clone());
    let container = format!("{project}_db");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let yaml = "    redis:\n      version: '7'\n      port: 15452\n";

    let id = runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("first up");
    wait_until_ready(&container, &["redis-cli", "ping"]).await;
    let (written, _) = docker(&["exec", &container, "redis-cli", "SET", "kept", "survives"]);
    assert!(written);
    let (saved, _) = docker(&["exec", &container, "redis-cli", "SAVE"]);
    assert!(saved, "the dataset must be flushed to the volume");
    runtime
        .stop(&id, Duration::from_secs(5))
        .await
        .expect("stop");
    runtime
        .remove(&container, &InstanceScope::primary(&project))
        .await
        .expect("down");

    runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("second up");
    wait_until_ready(&container, &["redis-cli", "ping"]).await;
    let (_, value) = docker(&["exec", &container, "redis-cli", "GET", "kept"]);
    assert_eq!(value, "survives", "the data did not survive down and up");
}
