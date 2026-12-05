//! Integration tests that require a running Docker daemon.
//!
//! Run with `cargo test --test integration_docker -- --ignored` on a
//! machine where `docker info` succeeds. These tests are excluded from
//! the standard CI run.

use std::collections::HashMap;
use std::io::Write;
use std::time::Duration;

use lightshuttle_runtime::{
    Argument, ContainerSpec, ContainerStatus, DockerRuntime, ImageSource, ResourceRuntime,
};
use lightshuttle_spec::ResourceSpec;

mod common;

use common::NamedContainerCleanup;

/// Serializes the tests that build an image.
///
/// Two builds running at once through the same daemon can fail with `only one
/// connection allowed` while resolving the `BuildKit` frontend, a failure that
/// depends on scheduling and says nothing about the code under test. Holding
/// this lock for the whole test keeps the builds one at a time.
static BUILD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn small_image_spec(name: &str) -> ContainerSpec {
    let mut spec = ContainerSpec::new(
        name.to_owned(),
        "lightshuttle_it".to_owned(),
        name.to_owned(),
        ImageSource::Pull("alpine:3.20".to_owned()),
    );
    spec.command = Some(vec![
        Argument::literal("sh"),
        Argument::literal("-c"),
        Argument::literal("sleep 5"),
    ]);
    spec
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn start_inspect_stop_alpine() {
    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_start_inspect_stop");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = ResourceSpec::Container(small_image_spec("lightshuttle_it_start_inspect_stop"));

    let id = runtime.start(&spec).await.expect("container starts");

    let status = runtime.inspect(&id).await.expect("inspect succeeds");
    assert!(matches!(
        status,
        ContainerStatus::Running | ContainerStatus::Starting | ContainerStatus::Healthy
    ));

    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("stop succeeds");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn builds_and_runs_a_dockerfile_resource() {
    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");

    // Minimal Dockerfile: small image, instant exit.
    let dockerfile_path = context.path().join("Dockerfile");
    let mut dockerfile = std::fs::File::create(&dockerfile_path).expect("Dockerfile created");
    writeln!(dockerfile, "FROM alpine:3.20").expect("write line");
    writeln!(dockerfile, "CMD [\"sh\", \"-c\", \"sleep 5\"]").expect("write line");
    drop(dockerfile);

    // Verify that .dockerignore filtering does not break the build:
    // include one ignored file plus an entry in .dockerignore.
    std::fs::write(context.path().join("noisy.tmp"), b"junk").expect("noisy file written");
    std::fs::write(context.path().join(".dockerignore"), b"*.tmp\n").expect("ignore written");

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_build_run");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = ResourceSpec::Container(ContainerSpec::new(
        "lightshuttle_it_build_run".to_owned(),
        "lightshuttle_it".to_owned(),
        "build_run".to_owned(),
        ImageSource::Build {
            context: context.path().to_string_lossy().into_owned(),
            dockerfile: "Dockerfile".to_owned(),
            build_args: HashMap::new(),
            target: None,
            tag: "lightshuttle/it_build_run:dev".to_owned(),
        },
    ));

    let id = runtime
        .start(&spec)
        .await
        .expect("dockerfile resource builds and starts");

    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn project_network_lifecycle_is_idempotent() {
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");

    runtime
        .ensure_project_network("it-net-test")
        .await
        .expect("network created on first call");

    runtime
        .ensure_project_network("it-net-test")
        .await
        .expect("ensure is idempotent");

    runtime
        .teardown_project_network("it-net-test")
        .await
        .expect("network removed");

    runtime
        .teardown_project_network("it-net-test")
        .await
        .expect("teardown is idempotent");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn builds_buildkit_only_dockerfile() {
    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");

    let dockerfile_path = context.path().join("Dockerfile");
    let mut dockerfile = std::fs::File::create(&dockerfile_path).expect("Dockerfile created");
    writeln!(dockerfile, "# syntax=docker/dockerfile:1").expect("write line");
    writeln!(dockerfile, "FROM alpine:3.20").expect("write line");
    writeln!(
        dockerfile,
        "RUN --mount=type=cache,target=/var/cache/apk echo cached"
    )
    .expect("write line");
    writeln!(dockerfile, "CMD [\"sh\", \"-c\", \"sleep 5\"]").expect("write line");
    drop(dockerfile);

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_buildkit");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = ResourceSpec::Container(ContainerSpec::new(
        "lightshuttle_it_buildkit".to_owned(),
        "lightshuttle_it".to_owned(),
        "buildkit".to_owned(),
        ImageSource::Build {
            context: context.path().to_string_lossy().into_owned(),
            dockerfile: "Dockerfile".to_owned(),
            build_args: HashMap::new(),
            target: None,
            tag: "lightshuttle/it_buildkit:dev".to_owned(),
        },
    ));

    let id = runtime
        .start(&spec)
        .await
        .expect("BuildKit-only Dockerfile builds and starts");

    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn builds_a_dockerfile_that_copies_symlinks() {
    // Only this test needs symlink creation, so the import stays local
    // rather than at module scope, which would warn as unused on Windows.
    use std::os::unix::fs::symlink;

    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");
    std::fs::write(context.path().join("real.txt"), b"real").expect("real.txt written");
    std::fs::create_dir(context.path().join("realdir")).expect("realdir created");
    std::fs::write(context.path().join("realdir").join("a.txt"), b"a").expect("a.txt written");
    symlink("real.txt", context.path().join("file_link")).expect("file_link created");
    symlink("realdir", context.path().join("dir_link")).expect("dir_link created");

    let dockerfile_path = context.path().join("Dockerfile");
    let mut dockerfile = std::fs::File::create(&dockerfile_path).expect("Dockerfile created");
    writeln!(dockerfile, "FROM alpine:3.20").expect("write line");
    writeln!(dockerfile, "COPY file_link /out").expect("write line");
    writeln!(dockerfile, "COPY dir_link /dir").expect("write line");
    writeln!(
        dockerfile,
        "RUN test \"$(cat /out)\" = real && test -f /dir/a.txt"
    )
    .expect("write line");
    writeln!(dockerfile, "CMD [\"sh\", \"-c\", \"sleep 5\"]").expect("write line");
    drop(dockerfile);

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_build_symlinks");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = ResourceSpec::Container(ContainerSpec::new(
        "lightshuttle_it_build_symlinks".to_owned(),
        "lightshuttle_it".to_owned(),
        "build_symlinks".to_owned(),
        ImageSource::Build {
            context: context.path().to_string_lossy().into_owned(),
            dockerfile: "Dockerfile".to_owned(),
            build_args: HashMap::new(),
            target: None,
            tag: "lightshuttle/it_build_symlinks:dev".to_owned(),
        },
    ));

    let id = runtime
        .start(&spec)
        .await
        .expect("dockerfile with symlinked COPY sources builds and starts");

    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn docker_wait_exit_reports_code() {
    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_wait_exit");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let mut container = small_image_spec("lightshuttle_it_wait_exit");
    container.command = Some(vec![
        Argument::literal("sh"),
        Argument::literal("-c"),
        Argument::literal("exit 3"),
    ]);
    let spec = ResourceSpec::Container(container);

    let id = runtime.start(&spec).await.expect("container starts");
    let code = tokio::time::timeout(Duration::from_secs(30), runtime.wait_exit(&id))
        .await
        .expect("the container ends")
        .expect("the exit is reported");

    assert_eq!(code, Some(3));
    runtime.remove("lightshuttle_it_wait_exit").await.ok();
}
