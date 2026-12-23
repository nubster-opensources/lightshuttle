//! `lightshuttle restart`.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use lightshuttle_control::AccessToken;
use lightshuttle_runtime::InstanceScope;
use owo_colors::OwoColorize;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::Deserialize;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};
use tracing::warn;

use super::{ExitOutcome, load_manifest};
use crate::{control_token, control_url};

/// Reasonable upper bound for a restart cycle on a developer machine.
/// Past this point, we surface a runtime error rather than block the
/// CLI forever waiting on an event that may never come.
const FOLLOW_TIMEOUT: Duration = Duration::from_secs(90);

/// Upper bound for the events websocket handshake itself, kept separate
/// from the terminal-event wait so a slow connect fails fast.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Connected `/ws/events` websocket stream over a (possibly TLS-wrapped)
/// loopback TCP connection.
type EventSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Minimum subset of a `LifecycleEvent` JSON frame the CLI needs.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LifecycleEvent {
    ResourceHealthy {
        name: String,
    },
    ResourceFailed {
        name: String,
        #[serde(default)]
        error: String,
    },
    #[serde(other)]
    Other,
}

/// Entry point for `lightshuttle restart`.
///
/// The control plane is the one of the primary instance of the manifest at
/// `file`, whatever the current directory is.
pub(crate) async fn run(file: &Path, resource: &str, detach: bool) -> Result<ExitOutcome> {
    let manifest = load_manifest(file)?;
    let instance_directory = InstanceScope::primary(&manifest.project.name)
        .state_directory(&super::manifest_base_dir(file));
    let base = control_url::read(&instance_directory).with_context(|| {
        format!(
            "could not read {}; is `lightshuttle up` running for project `{}`?",
            control_url::path_in(&instance_directory).display(),
            manifest.project.name
        )
    })?;
    let token = control_token::read(&instance_directory).with_context(|| {
        format!(
            "could not read {}",
            control_token::path_in(&instance_directory).display()
        )
    })?;
    let control_plane = ControlPlane::new(base, &token)?;
    restart_and_follow(&control_plane, resource, detach, FOLLOW_TIMEOUT).await
}

/// The control plane of one instance, with what it takes to be let in.
struct ControlPlane {
    base: String,
    authorization: HeaderValue,
    client: reqwest::Client,
}

impl ControlPlane {
    fn new(base: String, token: &AccessToken) -> Result<Self> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
            .context("the control plane token is not a valid header")?;
        authorization.set_sensitive(true);
        let client = build_client(&authorization)?;
        Ok(Self {
            base,
            authorization,
            client,
        })
    }
}

/// The token was read from the state directory, so a refusal means it changed
/// since, or that something else answers on the port.
fn token_refused() -> anyhow::Error {
    anyhow::anyhow!(
        "the control plane refused the access token; if `lightshuttle up` has just restarted, \
         run the command again"
    )
}

/// Build the HTTP client used to reach the control plane.
///
/// Redirects are disabled on purpose: the control plane is loopback only,
/// and a redirect would be the only way to leave it.
fn build_client(authorization: &HeaderValue) -> Result<reqwest::Client> {
    let headers = HeaderMap::from_iter([(AUTHORIZATION, authorization.clone())]);
    reqwest::Client::builder()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("failed to build the HTTP client")
}

/// Drive a restart to its observable outcome.
///
/// In foreground mode the events websocket is opened *before* the restart
/// POST is sent. The control plane registers the broadcast receiver while
/// upgrading the socket, before it returns `101`, so a socket connected here
/// is guaranteed to observe every event the restart emits afterwards: the
/// terminal event can no longer land in a window with no subscriber (#277).
///
/// In `--detach` mode no socket is opened and the call returns as soon as the
/// restart is admitted.
async fn restart_and_follow(
    control_plane: &ControlPlane,
    resource: &str,
    detach: bool,
    timeout: Duration,
) -> Result<ExitOutcome> {
    if detach {
        let (status, conflict) = post_restart(control_plane, resource).await?;
        admit_or_bail(status, conflict.as_deref(), resource)?;
        return Ok(ExitOutcome::Success);
    }

    // Subscribe before triggering.
    let mut socket = connect_events(control_plane).await?;
    let (status, conflict) = post_restart(control_plane, resource).await?;
    admit_or_bail(status, conflict.as_deref(), resource)?;
    wait_terminal(&mut socket, resource, timeout).await
}

/// Send the restart POST and return the raw HTTP status, with the reason the
/// control plane gave when it answered `409 Conflict`.
async fn post_restart(
    control_plane: &ControlPlane,
    resource: &str,
) -> Result<(reqwest::StatusCode, Option<String>)> {
    let url = join_url(
        &control_plane.base,
        &format!("api/resources/{resource}/restart"),
    );
    let response = control_plane
        .client
        .post(&url)
        .send()
        .await
        .context("failed to reach the control plane")?;
    let status = response.status();
    let conflict = if status == reqwest::StatusCode::CONFLICT {
        response
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
    } else {
        None
    };
    Ok((status, conflict))
}

/// Interpret the restart admission status: announce a scheduled restart on
/// `202`, or map every rejection to a user-facing error.
///
/// A conflict is either another operation holding the resource or a status
/// that refuses a restart, such as a resource that is stopped; the reason the
/// control plane gave tells them apart.
fn admit_or_bail(
    status: reqwest::StatusCode,
    conflict: Option<&str>,
    resource: &str,
) -> Result<()> {
    match status {
        reqwest::StatusCode::ACCEPTED => {
            println!(
                "{} {}",
                "restart accepted for".green().bold(),
                resource.cyan().bold()
            );
            Ok(())
        }
        reqwest::StatusCode::UNAUTHORIZED => Err(token_refused()),
        reqwest::StatusCode::NOT_FOUND => bail!("unknown resource `{resource}`"),
        reqwest::StatusCode::CONFLICT => match conflict {
            Some(reason) if reason != "operation already in progress" => {
                bail!("cannot restart `{resource}`: {reason}")
            }
            _ => bail!("an operation on `{resource}` is already in progress"),
        },
        other => bail!("unexpected control plane response: {other}"),
    }
}

/// Open the `/ws/events` websocket, bounded by [`CONNECT_TIMEOUT`].
async fn connect_events(control_plane: &ControlPlane) -> Result<EventSocket> {
    let mut handshake = (to_ws_url(&control_plane.base) + "ws/events")
        .into_client_request()
        .context("the control plane address is not valid")?;
    handshake
        .headers_mut()
        .insert(AUTHORIZATION, control_plane.authorization.clone());
    let connected =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(handshake))
            .await
            .context("timed out connecting to the events websocket")?;
    match connected {
        Ok((socket, _response)) => Ok(socket),
        Err(tungstenite::Error::Http(response))
            if response.status() == reqwest::StatusCode::UNAUTHORIZED =>
        {
            Err(token_refused())
        }
        Err(error) => Err(error).context("failed to connect to the events websocket"),
    }
}

/// Block until a terminal event for `resource` arrives or `timeout` fires.
async fn wait_terminal(
    socket: &mut EventSocket,
    resource: &str,
    timeout: Duration,
) -> Result<ExitOutcome> {
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("timed out waiting for `{resource}` to become healthy after restart");
        }

        let Some(msg) = tokio::time::timeout(remaining, socket.next())
            .await
            .context("timed out reading from the events websocket")?
        else {
            bail!("events websocket closed before `{resource}` reported a terminal status");
        };

        let frame = msg.context("events websocket frame error")?;
        let text = match frame {
            Message::Text(t) => t,
            Message::Close(_) => {
                bail!("events websocket closed before `{resource}` reported a terminal status");
            }
            _ => continue,
        };

        let raw: &str = text.as_str();
        let event: LifecycleEvent = match serde_json::from_str(raw) {
            Ok(e) => e,
            Err(err) => {
                warn!(error = %err, raw = %raw, "ignoring malformed event frame");
                continue;
            }
        };

        match event {
            LifecycleEvent::ResourceHealthy { name } if name == resource => {
                println!(
                    "{} {}",
                    "resource healthy:".green().bold(),
                    resource.cyan().bold()
                );
                return Ok(ExitOutcome::Success);
            }
            LifecycleEvent::ResourceFailed { name, error } if name == resource => {
                eprintln!(
                    "{} {}: {}",
                    "resource failed:".red().bold(),
                    resource.cyan().bold(),
                    error
                );
                return Ok(ExitOutcome::LifecycleFailed);
            }
            _ => {}
        }
    }
}

/// Join `base` (which always ends with `/`) and a relative `path`
/// without doubling up the separator.
fn join_url(base: &str, path: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

/// Convert an `http(s)://...` URL to its `ws(s)://...` equivalent.
fn to_ws_url(base: &str) -> String {
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_owned()
    }
}

#[cfg(test)]
mod follow_tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use lightshuttle_control::{AccessToken, ControlAccess, ControlServer, ControlState, bind};
    use lightshuttle_runtime::{
        LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, Operation,
        OperationPermit, ResourceStatus, ResourceView,
    };
    use tokio::sync::broadcast;

    use super::{ControlPlane, ExitOutcome, restart_and_follow};

    /// A control-plane handle whose restart broadcasts the terminal event
    /// the instant the operation runs. A CLI that subscribed only after the
    /// POST returned would already have missed it: this is the fast restart
    /// that reproduces issue #277.
    #[derive(Clone)]
    struct EagerRestartHandle {
        events: Arc<broadcast::Sender<LifecycleEvent>>,
        conflict: bool,
        emit: bool,
    }

    impl EagerRestartHandle {
        fn new() -> Self {
            let (events, _rx) = broadcast::channel(16);
            Self {
                events: Arc::new(events),
                conflict: false,
                emit: true,
            }
        }

        /// Admission reports a restart already in flight, so the endpoint
        /// answers `409 Conflict`.
        fn conflicting() -> Self {
            Self {
                conflict: true,
                ..Self::new()
            }
        }

        /// The restart never broadcasts a terminal event: used to prove a
        /// detached restart returns without waiting on the event stream.
        fn silent() -> Self {
            Self {
                emit: false,
                ..Self::new()
            }
        }
    }

    impl LifecycleHandle for EagerRestartHandle {
        async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
            Ok(vec![view("cache")])
        }

        async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
            if name == "cache" {
                Ok(view("cache"))
            } else {
                Err(LifecycleHandleError::UnknownResource(name.to_owned()))
            }
        }

        async fn restart(&self, name: &str) -> Result<(), LifecycleHandleError> {
            if self.emit {
                let _ = self.events.send(LifecycleEvent::ResourceHealthy {
                    name: name.to_owned(),
                });
            }
            Ok(())
        }

        fn try_admit(
            &self,
            name: &str,
            operation: Operation,
        ) -> Result<OperationPermit, LifecycleHandleError> {
            if self.conflict {
                Err(LifecycleHandleError::OperationInProgress(name.to_owned()))
            } else {
                Ok(OperationPermit::unguarded(name, operation))
            }
        }

        async fn logs(
            &self,
            name: &str,
            _follow: bool,
        ) -> Result<LogChunkStream, LifecycleHandleError> {
            Err(LifecycleHandleError::UnknownResource(name.to_owned()))
        }

        fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
            self.events.subscribe()
        }
    }

    fn view(name: &str) -> ResourceView {
        let mut view =
            ResourceView::new(name.to_owned(), "redis".to_owned(), ResourceStatus::Running);
        view.healthy = true;
        view.image = "redis:latest".to_owned();
        view.started_at = Some(SystemTime::UNIX_EPOCH);
        view
    }

    async fn spawn_server(handle: EagerRestartHandle) -> ControlPlane {
        let token = AccessToken::generate();
        let base = serve(handle, &token).await;
        ControlPlane::new(base, &token).expect("control plane client builds")
    }

    /// Serve `handle` behind `token` and return the address.
    async fn serve(handle: EagerRestartHandle, token: &AccessToken) -> String {
        let addr = "127.0.0.1:0"
            .parse::<std::net::SocketAddr>()
            .expect("loopback address parses");
        let listener = bind(addr).await.expect("bind loopback listener");
        let bound = listener.local_addr().expect("read bound address");
        let server = ControlServer::new(ControlState::new(
            "demo",
            handle,
            ControlAccess::new(token.clone(), "demo"),
        ));
        tokio::spawn(async move {
            server
                .serve(listener, std::future::pending::<()>())
                .await
                .ok();
        });
        format!("http://{bound}/")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_restart_observes_a_very_fast_terminal_event() {
        let control_plane = spawn_server(EagerRestartHandle::new()).await;

        let outcome = restart_and_follow(&control_plane, "cache", false, Duration::from_secs(5))
            .await
            .expect("a foreground restart must observe its terminal event");

        assert!(
            matches!(outcome, ExitOutcome::Success),
            "expected Success, got {outcome:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_restart_surfaces_409_as_operation_in_progress() {
        let control_plane = spawn_server(EagerRestartHandle::conflicting()).await;

        let error = restart_and_follow(&control_plane, "cache", false, Duration::from_secs(5))
            .await
            .expect_err("a conflicting restart must be surfaced as an error");

        assert!(
            error
                .to_string()
                .contains("an operation on `cache` is already in progress"),
            "expected an operation-in-progress message, got: {error}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_token_is_named_with_and_without_detach() {
        let base = serve(EagerRestartHandle::new(), &AccessToken::generate()).await;
        let control_plane =
            ControlPlane::new(base, &AccessToken::generate()).expect("control plane client builds");

        for detach in [false, true] {
            let error = restart_and_follow(&control_plane, "cache", detach, Duration::from_secs(5))
                .await
                .expect_err("a stale token must be refused");

            assert!(
                error.to_string().contains("refused the access token"),
                "detach {detach}: {error}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detach_returns_immediately_without_a_terminal_event() {
        // The handle never broadcasts. A detached restart must still return
        // at once: if it waited on the event stream it would hang until the
        // (deliberately short) timeout and fail.
        let control_plane = spawn_server(EagerRestartHandle::silent()).await;

        let outcome = restart_and_follow(&control_plane, "cache", true, Duration::from_secs(2))
            .await
            .expect("a detached restart returns without following events");

        assert!(
            matches!(outcome, ExitOutcome::Success),
            "expected Success, got {outcome:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{join_url, to_ws_url};

    #[test]
    fn join_url_preserves_trailing_slash() {
        assert_eq!(
            join_url("http://127.0.0.1:1234/", "api/x"),
            "http://127.0.0.1:1234/api/x"
        );
        assert_eq!(
            join_url("http://127.0.0.1:1234", "api/x"),
            "http://127.0.0.1:1234/api/x"
        );
    }

    #[test]
    fn to_ws_url_swaps_scheme() {
        assert_eq!(to_ws_url("http://x/"), "ws://x/");
        assert_eq!(to_ws_url("https://x/"), "wss://x/");
    }
}
