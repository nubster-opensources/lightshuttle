//! The data volume of a `postgres` or `redis` resource is a named volume that
//! survives `down` and is attached again by the next `up` (#450). Every cycle
//! also leaves no dangling volume behind.
//!
//! Run with `cargo test -p lightshuttle-runtime --test managed_volume_persistence
//! -- --ignored` on a machine where `docker info` succeeds.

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

fn dangling_volume_count() -> usize {
    let (_, listed) = docker(&["volume", "ls", "-q", "-f", "dangling=true"]);
    listed.lines().filter(|line| !line.is_empty()).count()
}

fn spec_of(project: &str, yaml_resource: &str) -> ResourceSpec {
    let yaml = format!("project:\n  name: {project}\nresources:\n  db:\n{yaml_resource}");
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind = manifest.resources.get("db").expect("db exists");
    from_resource(project, "db", kind)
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
            &format!("lightshuttle_{}_db_data", self.0),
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
    wait_until_ready(&container, &["pg_isready", "-U", "postgres"]).await;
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
    runtime.remove(&container).await.expect("down");

    runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("second up");
    wait_until_ready(&container, &["pg_isready", "-U", "postgres"]).await;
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

    let before = dangling_volume_count();
    for _ in 0..CYCLES {
        let id = runtime.start(&spec_of(&project, yaml)).await.expect("up");
        wait_until_ready(&container, &["pg_isready", "-U", "postgres"]).await;
        runtime
            .stop(&id, Duration::from_secs(5))
            .await
            .expect("stop");
        runtime.remove(&container).await.expect("down");
    }
    assert_eq!(
        dangling_volume_count(),
        before,
        "a dangling volume was left behind by an up/down cycle"
    );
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
    runtime.remove(&container).await.expect("down");

    runtime
        .start(&spec_of(&project, yaml))
        .await
        .expect("second up");
    wait_until_ready(&container, &["redis-cli", "ping"]).await;
    let (_, value) = docker(&["exec", &container, "redis-cli", "GET", "kept"]);
    assert_eq!(value, "survives", "the data did not survive down and up");
}
