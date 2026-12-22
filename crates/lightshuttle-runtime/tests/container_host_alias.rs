//! A container started by this runtime must be able to reach a native
//! process running on the developer's machine, the same way it reaches a
//! sibling container by name. Docker provides that path through the
//! `host.docker.internal` alias, but only resolves it inside a container
//! when the container's configuration carries an explicit
//! `host.docker.internal:host-gateway` entry (Docker Desktop wires the
//! alias in by itself; a bare Linux engine does not).
//!
//! # What this file proves, and what it does not
//!
//! The guarantee splits in two, and so does its proof.
//!
//! That the alias is set on **every** container, unconditionally, is a
//! property of the one function that builds a container's host
//! configuration. It is proved without a daemon by the unit tests beside
//! that function, in `src/docker.rs`, and it is proved there rather than
//! here because that is where a condition on the project's composition
//! would have to be introduced to break it.
//!
//! What remains is the end of the chain: that the configuration really does
//! reach the daemon and that the daemon really does record it. Nothing but a
//! daemon can answer that, so the test below is marked `#[ignore]` and runs
//! in the Docker job of the continuous integration, like every other test in
//! this crate that needs one. A test that failed loudly instead would turn
//! every machine without Docker, and two of the three operating systems the
//! ordinary test job runs on, red for a reason that has nothing to do with
//! the change under test.
//!
//! # The path itself, end to end
//!
//! A recorded alias is not a reachable process. `host-gateway` resolves to the
//! gateway of the default bridge, while the process of a project is bound to
//! the gateway of the project network on a bare Linux engine. The last test
//! of this file therefore starts a real project, through the lifecycle
//! manager on the host runtime, whose container calls a process of the same
//! project by the `${resources.<name>.host}` and `${resources.<name>.port}`
//! references (a process has no `url`) and only turns healthy when the process
//! answers. It runs on Docker Desktop (loopback proxied) and
//! on a bare Linux engine, which is where the Docker job of the continuous
//! integration runs it. It needs `python3` (`python` on Windows) on the
//! machine, which every runner of that job ships.

mod common;

use lightshuttle_runtime::InstanceScope;
use std::net::TcpListener;
use std::process::Command;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    DockerRuntime, HostRuntime, LifecycleManager, LifecyclePlan, ResourceRuntime,
};
use lightshuttle_spec::{Argument, ContainerSpec, ImageSource, ResourceSpec};

fn unique_project(prefix: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("lsalias-{prefix}-{}-{seq}", std::process::id())
}

/// RAII guard that force-removes the container and the project network on
/// drop, so a failed assertion never leaves state behind for the next run.
struct Cleanup {
    container_name: String,
    project: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container_name])
            .output();
        let _ = Command::new("docker")
            .args(["network", "rm", &format!("lightshuttle-{}", self.project)])
            .output();
    }
}

/// The raw `HostConfig.ExtraHosts` list Docker recorded for `container_name`,
/// as reported by `docker inspect`.
fn extra_hosts_of(container_name: &str) -> String {
    let output = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{json .HostConfig.ExtraHosts}}",
            container_name,
        ])
        .output()
        .expect("docker inspect runs");
    assert!(
        output.status.success(),
        "docker inspect failed for `{container_name}`: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Whether the daemon identifies itself as Docker Desktop.
fn is_docker_desktop() -> bool {
    let output = Command::new("docker")
        .args(["info", "--format", "{{.OperatingSystem}}"])
        .output()
        .expect("docker info runs");
    String::from_utf8_lossy(&output.stdout).contains("Docker Desktop")
}

/// The IPv4 gateway of the project network, read from the daemon.
fn project_gateway_of(project: &str) -> String {
    let output = Command::new("docker")
        .args([
            "network",
            "inspect",
            &format!("lightshuttle-{project}"),
            "--format",
            "{{range .IPAM.Config}}{{.Gateway}} {{end}}",
        ])
        .output()
        .expect("docker network inspect runs");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|gateway| gateway.contains('.'))
        .unwrap_or_default()
        .to_owned()
}

/// The alias the runtime must record: the engine `host-gateway` on Docker
/// Desktop, which proxies the loopback, and the gateway of the project
/// network on a bare engine, where `host-gateway` would name the default
/// bridge instead.
fn expected_alias(project: &str) -> String {
    if is_docker_desktop() {
        "host.docker.internal:host-gateway".to_owned()
    } else {
        let gateway = project_gateway_of(project);
        assert!(
            !gateway.is_empty(),
            "the project network of `{project}` must report an IPv4 gateway"
        );
        format!("host.docker.internal:{gateway}")
    }
}

fn sleeping_container(project: &str) -> ContainerSpec {
    let mut spec = ContainerSpec::new(
        format!("{project}_app"),
        InstanceScope::primary(project),
        "app".to_owned(),
        ImageSource::Pull("alpine:3.20".to_owned()),
    );
    spec.command = Some(vec![
        Argument::literal("sh"),
        Argument::literal("-c"),
        Argument::literal("sleep 30"),
    ]);
    spec
}

/// The daemon records the alias for a container this runtime started.
///
/// This is the end-to-end half of the guarantee: the unit tests in
/// `src/docker.rs` prove the configuration is built with the alias, and this
/// one proves it survives the trip to the daemon. The project used here holds
/// nothing but this container, so a version that set the alias only for
/// projects declaring a `process` resource would fail here too.
#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_started_container_carries_the_host_gateway_alias() {
    let project = unique_project("basic");
    let spec = sleeping_container(&project);
    let container_name = spec.name.clone();
    let _cleanup = Cleanup {
        container_name: container_name.clone(),
        project: project.clone(),
    };

    let runtime = DockerRuntime::connect().expect("docker runtime connects");
    runtime
        .start(&ResourceSpec::Container(spec))
        .await
        .expect("container starts");

    let extra_hosts = extra_hosts_of(&container_name);
    let expected = expected_alias(&project);
    assert!(
        extra_hosts.contains(&expected),
        "a started container must carry the alias `{expected}` so it can \
         reach a native process; got ExtraHosts = {extra_hosts}"
    );
}

/// Generous deadline covering a cold image pull plus the first healthchecks.
const HEALTH_DEADLINE: Duration = Duration::from_secs(60);

/// Grace window for teardown.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// The interpreter that runs the stand-in server on this platform.
#[cfg(windows)]
const PYTHON: &str = "python";
#[cfg(not(windows))]
const PYTHON: &str = "python3";

/// A port the host holds nothing on right now, to declare as the fixed port
/// of the process.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("an ephemeral port is bound")
        .local_addr()
        .expect("the bound address is read")
        .port()
}

/// A project with a `server` process listening on the address the runtime
/// provides, and a `client` container that is healthy only when it gets an
/// answer from `http://${resources.server.host}:${resources.server.port}/`.
fn process_and_container_stack(project: &str, port: u16) -> String {
    let server = "import os,http.server as h;        r=type('R',(h.BaseHTTPRequestHandler,),{'do_GET':lambda s:(s.send_response(200),s.end_headers(),s.wfile.write(b'lightshuttle-ok'))});        h.HTTPServer((os.environ['LIGHTSHUTTLE_BIND_ADDRESS'],PORT_PLACEHOLDER),r).serve_forever()"
        .replace("PORT_PLACEHOLDER", &port.to_string());
    format!(
        r#"
project:
  name: {project}
resources:
  server:
    process:
      command: ["{PYTHON}", "-c", "{server}"]
      port: {port}
  client:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 90"]
      env:
        TARGET: "http://${{resources.server.host}}:${{resources.server.port}}/"
      healthcheck:
        test: ["CMD-SHELL", "wget -q -T 3 -O - \"$TARGET\" | grep -q lightshuttle-ok || exit 1"]
        interval: "1s"
        timeout: "5s"
        retries: 10
        start_period: "1s"
"#
    )
}

/// What the daemon says about the path, to read in a failure message: the
/// gateway of the project network, and the hosts file of the container.
fn path_diagnostics(project: &str) -> String {
    let run = |args: &[&str]| match Command::new("docker").args(args).output() {
        Ok(output) => format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => format!("docker did not run: {error}"),
    };
    let network = run(&[
        "network",
        "inspect",
        &format!("lightshuttle-{project}"),
        "--format",
        "{{range .IPAM.Config}}{{.Gateway}} {{end}}",
    ]);
    let hosts = run(&["exec", &format!("{project}_client"), "cat", "/etc/hosts"]);
    format!(
        "project network gateway: {network}
container /etc/hosts:
{hosts}"
    )
}

/// A container calls a process of its project, by the reference the manifest
/// documents, and gets an answer.
///
/// The proof is event-driven: the container's healthcheck fetches
/// the host and port references of the process and the container reaches `Healthy` only when the
/// process answers. On a bare Linux engine this is the case the design note
/// rests on (a process bound to the project network gateway, reached through
/// the `host-gateway` alias); a failure there is the measurement, not a flake.
#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_container_reaches_a_process_of_its_project() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }

    let project = common::unique_project("reach");
    let _guard = common::ProjectCleanup::new(project.clone());
    let state_root = tempfile::tempdir().expect("temp state root is created");

    let manifest = Manifest::parse(&process_and_container_stack(&project, free_port()))
        .expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = HostRuntime::connect(state_root.path()).expect("host runtime connects");
    let (manager, mut events) = LifecycleManager::new(plan, runtime);

    let started = manager.start_all().await;
    let outcome = match started {
        Ok(()) => common::wait_for_healthy(&mut events, "client", HEALTH_DEADLINE).await,
        Err(error) => Err(format!("the project did not start: {error:?}")),
    };
    let diagnostics = path_diagnostics(&project);

    manager.stop_all(STOP_GRACE).await.expect("stack stops");

    if let Err(reason) = outcome {
        panic!(
            "the container did not get an answer from the process: {reason}
{diagnostics}"
        );
    }
}
