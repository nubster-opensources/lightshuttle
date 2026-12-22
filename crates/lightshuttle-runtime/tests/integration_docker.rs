//! Integration tests that require a running Docker daemon.
//!
//! Run with `cargo test --test integration_docker -- --ignored` on a
//! machine where `docker info` succeeds. These tests are excluded from
//! the standard CI run.

use lightshuttle_runtime::InstanceScope;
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
        InstanceScope::primary("lightshuttle_it"),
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
        InstanceScope::primary("lightshuttle_it"),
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
    let network_scope = InstanceScope::primary("it-net-test");

    runtime
        .ensure_instance_network(&network_scope)
        .await
        .expect("network created on first call");

    runtime
        .ensure_instance_network(&network_scope)
        .await
        .expect("ensure is idempotent");

    runtime
        .teardown_instance_network(&network_scope)
        .await
        .expect("network removed");

    runtime
        .teardown_instance_network(&network_scope)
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
        InstanceScope::primary("lightshuttle_it"),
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
        InstanceScope::primary("lightshuttle_it"),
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
    runtime
        .remove(
            "lightshuttle_it_wait_exit",
            &InstanceScope::primary("lightshuttle_it"),
        )
        .await
        .ok();
}

fn build_resource(name: &str, context: &std::path::Path, dockerfile: &str) -> ResourceSpec {
    ResourceSpec::Container(ContainerSpec::new(
        format!("lightshuttle_it_{name}"),
        InstanceScope::primary("lightshuttle_it"),
        name.to_owned(),
        ImageSource::Build {
            context: context.to_string_lossy().into_owned(),
            dockerfile: dockerfile.to_owned(),
            build_args: HashMap::new(),
            target: None,
            tag: format!("lightshuttle/it_{name}:dev"),
        },
    ))
}

fn write_sleeping_dockerfile(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent created");
    }
    std::fs::write(
        path,
        "FROM alpine:3.20\nCMD [\"sh\", \"-c\", \"sleep 5\"]\n",
    )
    .expect("Dockerfile written");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn builds_when_dockerignore_excludes_the_dockerfile() {
    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");
    write_sleeping_dockerfile(&context.path().join("Dockerfile"));
    std::fs::write(
        context.path().join(".dockerignore"),
        b"Dockerfile\n.dockerignore\n",
    )
    .expect("ignore written");

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_ignored_dockerfile");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = build_resource("ignored_dockerfile", context.path(), "Dockerfile");

    let id = runtime
        .start(&spec)
        .await
        .expect("build succeeds although the ignore file lists the Dockerfile");
    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn builds_a_custom_dockerfile_name_listed_in_dockerignore() {
    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");
    write_sleeping_dockerfile(&context.path().join("docker/Dockerfile.prod"));
    std::fs::write(context.path().join(".dockerignore"), b"docker/\n").expect("ignore written");

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_custom_dockerfile");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = build_resource(
        "custom_dockerfile",
        context.path(),
        "docker/Dockerfile.prod",
    );

    let id = runtime
        .start(&spec)
        .await
        .expect("build succeeds with an ignored custom Dockerfile");
    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn concurrent_builds_use_distinct_sessions() {
    let first_context = tempfile::tempdir().expect("temp dir created");
    let second_context = tempfile::tempdir().expect("temp dir created");
    write_sleeping_dockerfile(&first_context.path().join("Dockerfile"));
    write_sleeping_dockerfile(&second_context.path().join("Dockerfile"));

    let _first_cleanup = NamedContainerCleanup::new("lightshuttle_it_session_one");
    let _second_cleanup = NamedContainerCleanup::new("lightshuttle_it_session_two");
    let first_runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let second_runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let first_spec = build_resource("session_one", first_context.path(), "Dockerfile");
    let second_spec = build_resource("session_two", second_context.path(), "Dockerfile");

    let (first, second) = tokio::join!(
        first_runtime.start(&first_spec),
        second_runtime.start(&second_spec)
    );

    let first_id = first.expect("first concurrent build succeeds");
    let second_id = second.expect("second concurrent build succeeds");
    first_runtime
        .stop(&first_id, Duration::from_secs(2))
        .await
        .expect("first container stops");
    second_runtime
        .stop(&second_id, Duration::from_secs(2))
        .await
        .expect("second container stops");
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn starts_a_locally_built_unpublished_image() {
    let _build_turn = BUILD_LOCK.lock().await;
    let context = tempfile::tempdir().expect("temp dir created");
    write_sleeping_dockerfile(&context.path().join("Dockerfile"));
    let tag = "lightshuttle/it_local:dev";
    let status = std::process::Command::new("docker")
        .args(["build", "-t", tag])
        .arg(context.path())
        .status()
        .expect("docker CLI runs");
    assert!(status.success(), "local docker build must succeed");

    let _cleanup = NamedContainerCleanup::new("lightshuttle_it_local_image");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let spec = ResourceSpec::Container(ContainerSpec::new(
        "lightshuttle_it_local_image".to_owned(),
        InstanceScope::primary("lightshuttle_it"),
        "local_image".to_owned(),
        ImageSource::Pull(tag.to_owned()),
    ));

    let id = runtime
        .start(&spec)
        .await
        .expect("an unpublished local image starts without a pull");
    runtime
        .stop(&id, Duration::from_secs(2))
        .await
        .expect("container stops cleanly");
}
