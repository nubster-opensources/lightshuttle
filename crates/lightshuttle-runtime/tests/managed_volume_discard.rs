//! `discard_managed_volumes` removes the managed data volumes of one project
//! and nothing else (#450).
//!
//! Run with `cargo test -p lightshuttle-runtime --test managed_volume_discard
//! -- --ignored` on a machine where `docker info` succeeds.

use lightshuttle_runtime::InstanceScope;
use std::process::{Command, Stdio};

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{DockerRuntime, HostRuntime, ResourceRuntime, from_resource};

mod common;

use common::unique_project;

fn docker(arguments: &[&str]) -> bool {
    Command::new("docker")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn volume_exists(name: &str) -> bool {
    docker(&["volume", "inspect", name])
}

/// Starts a postgres resource, which creates its managed volume, then
/// removes the container so only the volume is left.
async fn leave_a_managed_volume(runtime: &DockerRuntime, project: &str, port: u16) {
    let yaml = format!(
        "project:\n  name: {project}\nresources:\n  db:\n    postgres:\n      version: '16'\n      password: pw\n      port: {port}\n"
    );
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind = manifest.resources.get("db").expect("db exists");
    let spec = from_resource(&InstanceScope::primary(project), "db", kind)
        .expect("spec resolves")
        .spec;
    runtime.start(&spec).await.expect("up");
    runtime
        .remove(&format!("{project}_db"), &InstanceScope::primary(project))
        .await
        .expect("down");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn discard_removes_the_managed_volume_and_spares_every_other() {
    let project = unique_project("discard");
    let other = unique_project("discardother");
    let user_volume = format!("pgdata_{project}");
    let managed = format!("lightshuttle.{project}.db.data");
    let other_managed = format!("lightshuttle.{other}.db.data");

    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    assert!(docker(&["volume", "create", &user_volume]));
    leave_a_managed_volume(&runtime, &project, 15460).await;
    leave_a_managed_volume(&runtime, &other, 15461).await;
    assert!(volume_exists(&managed), "the managed volume must exist");

    let host = HostRuntime::connect(std::path::Path::new(".")).expect("host runtime");
    let outcome = host
        .discard_managed_volumes(&InstanceScope::primary(&project))
        .await;
    assert!(outcome.failure.is_none(), "got {:?}", outcome.failure);
    let removed = outcome.removed;

    let is_managed_gone = !volume_exists(&managed);
    let survived_user = volume_exists(&user_volume);
    let survived_other = volume_exists(&other_managed);
    let _ = docker(&["volume", "rm", "-f", &user_volume, &other_managed, &managed]);

    let removed: Vec<String> = removed.into_iter().map(|volume| volume.name).collect();
    assert_eq!(removed, vec![managed.clone()]);
    assert!(survived_user, "a user-named volume was deleted");
    assert!(survived_other, "a volume of another project was deleted");
    assert!(is_managed_gone, "the managed volume is still there");
}
