//! `lightshuttle up`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lightshuttle_control::{
    AccessToken, ControlAccess, ControlServer, ControlState, Metrics, bind, observe_event_duration,
};
use lightshuttle_otel::{CollectorConfig, TracerGuard, augment_manifest, is_enabled};
use lightshuttle_runtime::{
    HostRuntime, InstanceScope, LifecycleError, LifecycleEvent, LifecycleManager, LifecyclePlan,
    ManagerHandle, ShutdownListener, SupervisorLock,
};
use owo_colors::OwoColorize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::up_addresses::announce_when_ready;
use super::up_secret_store::generated_secret_store;
use super::up_survivors::reclaim_survivors;
use super::{ExitOutcome, load_env, load_manifest};
use crate::cli::UpArgs;
use crate::{control_token, control_url};

/// Telemetry handle held for the lifetime of `up`. The `Otel` variant
/// owns a [`TracerGuard`] whose drop flushes pending spans.
enum Telemetry {
    Otel(#[allow(dead_code)] TracerGuard),
    Plain,
}

/// Where a supervisor writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Terminal {
    /// To the terminal of `lightshuttle up`.
    Attached,
    /// To a log, for the launcher of `up --detach` to relay.
    Detached,
}

/// Prints the address that opens the dashboard, access token included.
pub(super) fn print_dashboard_address(url: &str, token: &AccessToken) {
    println!(
        "{} {}",
        "LightShuttle dashboard ready at".green().bold(),
        format!("{url}?token={}", token.expose()).cyan().bold()
    );
}

/// Boot the stack, supervise it, and stop it cleanly on signal.
pub(crate) async fn run(file: &Path, args: UpArgs, terminal: Terminal) -> Result<ExitOutcome> {
    let UpArgs {
        grace,
        control_port: control_port_override,
        no_otel,
        env_file,
    } = args;
    // Before anything is created: a signal received from here on is observed
    // and tears down what exists, instead of ending the process as it is.
    let mut shutdown_listener =
        ShutdownListener::install().context("failed to install the signal handlers")?;

    let mut manifest = load_manifest(file)?;
    let collector = CollectorConfig::defaults();
    let otel_on = !no_otel && is_enabled(&manifest);

    // Initialise telemetry first so every subsequent log and span is
    // captured. With OTel on, the tracer guard owns the subscriber and
    // flushes on drop; otherwise a plain fmt subscriber is installed.
    let _telemetry = if otel_on {
        let endpoint = format!("http://127.0.0.1:{}", collector.otlp_grpc_port);
        match lightshuttle_otel::init_orchestrator_tracer(&endpoint, "lightshuttle") {
            Ok(guard) => Telemetry::Otel(guard),
            Err(err) => {
                crate::init_plain_logging();
                warn!(error = %err, "OTel tracer init failed; continuing without self-tracing");
                Telemetry::Plain
            }
        }
    } else {
        crate::init_plain_logging();
        Telemetry::Plain
    };

    if otel_on {
        augment_manifest(&mut manifest, &collector);
        info!("OTel collector enabled; env injected into container resources");
    } else {
        info!(no_otel, "OTel collector disabled");
    }

    let env_map = load_env(env_file)?;

    let plan = LifecyclePlan::from_manifest(&manifest)?;
    // The whole machine, not just the daemon: this is the one runtime through
    // which containers and native processes coexist under a single plan. It does
    // not contact the daemon here, so a project made only of `process` resources
    // starts without one running at all.
    let base_dir = super::manifest_base_dir(file);
    let runtime = HostRuntime::connect(&base_dir)?;
    // One supervisor per project: a second `up` stops here, before it writes
    // anything. Held until the end of `run`, released by `Drop` on every path.
    let scope = InstanceScope::primary(&manifest.project.name);
    let mut supervisor_lock = SupervisorLock::acquire(&base_dir, &scope)?;
    reclaim_leftovers(&runtime, &manifest.project.name, grace).await?;
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = manager
        .with_env(env_map)
        .with_generated_secret_store(generated_secret_store(&base_dir, &manifest.project.name));
    manager.check_required_env()?;
    let manager = Arc::new(manager);

    // Drive the lifecycle event broadcast into the metrics histogram:
    // measure how long each resource takes from started to healthy.
    spawn_metrics_pump(&manager);

    let port = control_port_override
        .or_else(|| manifest.dashboard.as_ref().and_then(|d| d.port))
        .unwrap_or(0);
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .context("failed to bind control plane socket")?;
    let local_addr = listener
        .local_addr()
        .context("failed to read control plane local addr")?;
    let url = format!("http://{local_addr}/");

    let instance_directory = scope.state_directory(&base_dir);
    let token = publish_control_plane(&instance_directory, &url)?;
    if let Err(publish_err) = supervisor_lock.publish_control_url(&url) {
        warn!(error = %publish_err, "failed to record the dashboard address in the supervisor lock");
    }

    // A log outlives the run: the launcher prints the token instead.
    if terminal == Terminal::Attached {
        print_dashboard_address(&url, &token);
    }

    let project = manifest.project.name.clone();
    let handle = ManagerHandle::new(Arc::clone(&manager));
    let announcement = announce_start(&manager, &mut supervisor_lock);
    let metrics = Arc::new(Metrics::install().context("failed to install the metrics recorder")?);
    let access = ControlAccess::new(token.clone(), &scope.effective_name());
    let server = ControlServer::new(
        ControlState::with_metrics(project.clone(), handle, access, metrics)
            .with_shutdown(shutdown_listener.requester()),
    );
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    info!(project = %project, "stack starting");
    let stack_result = tokio::select! {
        result = run_stack_then_reclaim(&manager, &mut shutdown_listener, &project, grace) => result,
        never = announcement => match never {},
    };

    release_control_plane(
        shutdown_tx,
        server_task,
        &instance_directory,
        &url,
        &token,
        supervisor_lock,
    )
    .await;

    stack_result?;
    Ok(ExitOutcome::Success)
}

/// Runs the stack until a shutdown request, tears it down, then stops whatever
/// of the project outlived it.
///
/// The safety net hears the same second request as the teardown: one that
/// already ended the grace of the stack ends the grace of the net too.
async fn run_stack_then_reclaim(
    manager: &LifecycleManager<HostRuntime>,
    shutdown_listener: &mut ShutdownListener,
    project: &str,
    grace: Duration,
) -> Result<(), LifecycleError> {
    let (stack_result, is_hurried) = manager
        .run_until_signal_borrowing(shutdown_listener, grace)
        .await;
    info!(project = %project, "stack stopped");
    let hurry = async {
        if !is_hurried {
            shutdown_listener.next().await;
        }
    };
    if let Err(reclaim_err) = reclaim_survivors(manager.runtime(), project, grace, hurry).await {
        warn!(error = %reclaim_err, "failed to stop a process that outlived the stack");
    }
    stack_result
}

/// Draws the access token of this run and publishes it with the address of the
/// control plane, for the client commands.
///
/// The token goes first: a client that finds the address finds the token.
fn publish_control_plane(instance_directory: &Path, url: &str) -> Result<AccessToken> {
    let token = AccessToken::generate();
    control_token::write(instance_directory, &token).with_context(|| {
        format!(
            "failed to write {}",
            control_token::path_in(instance_directory).display()
        )
    })?;
    control_url::write(instance_directory, url).with_context(|| {
        format!(
            "failed to write {}",
            control_url::path_in(instance_directory).display()
        )
    })?;
    Ok(token)
}

/// Stops the control plane and gives back what `up` published: the discovery
/// file, the token and the supervisor lock. Failures are logged, never returned: the
/// stack is already down and its own result is what `up` reports.
async fn release_control_plane(
    shutdown_tx: oneshot::Sender<()>,
    server_task: tokio::task::JoinHandle<()>,
    instance_directory: &Path,
    url: &str,
    token: &AccessToken,
    supervisor_lock: SupervisorLock,
) {
    let _ = shutdown_tx.send(());
    if let Err(join_err) = server_task.await {
        warn!(error = %join_err, "control plane task did not join cleanly");
    }
    let url_path = control_url::path_in(instance_directory);
    if let Err(remove_err) = control_url::remove_if_written_by(instance_directory, url) {
        warn!(
            error = %remove_err,
            path = %url_path.display(),
            "failed to remove discovery file",
        );
    }
    let token_path = control_token::path_in(instance_directory);
    if let Err(remove_err) = control_token::remove_if_written_by(instance_directory, token) {
        warn!(
            error = %remove_err,
            path = %token_path.display(),
            "failed to remove the control plane token",
        );
    }
    if let Err(release_err) = supervisor_lock.release() {
        warn!(error = %release_err, "failed to release the supervisor lock");
    }
}

/// Reclaims what a dead supervisor left, before anything starts.
///
/// Called with the supervisor lock held, so no live supervisor owns the
/// project and every recorded process that is still running is a survivor of
/// a dead one. Failing here refuses to start next to a survivor that may hold
/// a port.
async fn reclaim_leftovers(runtime: &HostRuntime, project: &str, grace: Duration) -> Result<()> {
    let skipped = runtime
        .processes()
        .reclaim_instance(&InstanceScope::primary(project), grace)
        .await
        .context("failed to reclaim the processes of a previous supervisor")?;
    for resource in skipped {
        warn!(
            project,
            resource = %resource,
            "process record was stale and was left alone"
        );
        println!(
            "skipped: `{resource}` was recorded for project `{project}` but its process is gone"
        );
    }
    Ok(())
}

/// Waits for the stack to report it is started, prints where the resources can
/// be reached, then records the start in the lock. Never ends, so that it can
/// run next to the stack.
///
/// The addresses go first: the launcher of a detached supervisor returns when
/// it reads the lock, and shows what was printed before.
///
/// The subscription is taken by the call itself, before the stack starts, so
/// that `StackStarted` cannot be emitted before anyone listens.
fn announce_start<'a, R>(
    manager: &Arc<LifecycleManager<R>>,
    supervisor_lock: &'a mut SupervisorLock,
) -> impl Future<Output = Infallible> + use<'a, R>
where
    R: lightshuttle_runtime::ResourceRuntime + 'static,
{
    let events = manager.subscribe_events();
    let handle = ManagerHandle::new(Arc::clone(manager));
    async move {
        if announce_when_ready(events, &handle, &mut std::io::stdout()).await
            && let Err(publish_err) = supervisor_lock.publish_started()
        {
            warn!(error = %publish_err, "failed to record the start in the supervisor lock");
        }
        std::future::pending().await
    }
}

/// Spawn a task that consumes the lifecycle event broadcast and
/// observes the started-to-healthy duration of every resource into the
/// Prometheus histogram.
fn spawn_metrics_pump<R>(manager: &Arc<LifecycleManager<R>>)
where
    R: lightshuttle_runtime::ResourceRuntime + 'static,
{
    let mut events = manager.subscribe_events();
    tokio::spawn(async move {
        let mut pending: HashMap<String, Instant> = HashMap::new();
        loop {
            match events.recv().await {
                Ok(LifecycleEvent::ResourceStarted { name, .. }) => {
                    pending.insert(name, Instant::now());
                }
                Ok(LifecycleEvent::ResourceHealthy { name }) => {
                    if let Some(started) = pending.remove(&name) {
                        observe_event_duration(started.elapsed().as_secs_f64());
                    }
                }
                Ok(LifecycleEvent::ResourceFailed { name, .. }) => {
                    // Drop the pending entry so a crash-looping resource
                    // does not leak a map entry on every restart.
                    pending.remove(&name);
                }
                Err(RecvError::Closed) => break,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
            }
        }
    });
}
