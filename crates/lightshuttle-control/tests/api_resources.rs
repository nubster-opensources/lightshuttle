//! Integration tests for `GET /api/resources` and
//! `GET /api/resources/:name` using an in-memory `LifecycleHandle`
//! stub.

mod common;

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use lightshuttle_control::ControlState;
use lightshuttle_manifest::StartMode;
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, Operation,
    OperationPermit, PublishedAddress, ResourceStatus, ResourceView, RuntimeError, StartScope,
};
use tokio::sync::broadcast;
use tower::ServiceExt;

/// In-memory lifecycle handle whose state is fully controlled by the
/// test. Cheap to clone (every field is an `Arc`).
#[derive(Clone, Default)]
struct StubHandle {
    resources: Arc<Mutex<Vec<ResourceView>>>,
    restart_conflicts: bool,
    refused_status: Option<&'static str>,
    operations: Arc<Mutex<Vec<(String, Operation)>>>,
    runtime_failure: Option<RuntimeFailure>,
}

/// Runtime failure a stub reports from `get`, built on demand because
/// `RuntimeError` is not `Clone`.
#[derive(Clone, Copy)]
enum RuntimeFailure {
    /// A registry failure carrying a host path and a reason.
    Registry,
    /// The container daemon never answered.
    Connect,
}

const SENTINEL_PATH: &str = "/sentinel/registry/path.json";
const SENTINEL_REASON: &str = "sentinel-reason-detail";

impl StubHandle {
    fn with_resources(views: Vec<ResourceView>) -> Self {
        Self {
            resources: Arc::new(Mutex::new(views)),
            restart_conflicts: false,
            refused_status: None,
            operations: Arc::new(Mutex::new(Vec::new())),
            runtime_failure: None,
        }
    }

    /// Make `get` fail with the given runtime failure, so the endpoint
    /// answers `500`.
    fn failing_with(mut self, failure: RuntimeFailure) -> Self {
        self.runtime_failure = Some(failure);
        self
    }

    /// Configure admission to refuse every operation because the resource
    /// is in `status`, so the endpoint answers `409 Conflict`.
    fn refusing_because(mut self, status: &'static str) -> Self {
        self.refused_status = Some(status);
        self
    }

    /// Operations the handle was asked to run, in order.
    fn operations(&self) -> Vec<(String, Operation)> {
        self.operations.lock().expect("stub mutex").clone()
    }

    /// Configure admission to report a restart already in flight, so the
    /// endpoint answers `409 Conflict`.
    fn conflicting(mut self) -> Self {
        self.restart_conflicts = true;
        self
    }
}

impl LifecycleHandle for StubHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(self.resources.lock().expect("stub mutex").clone())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        match self.runtime_failure {
            Some(RuntimeFailure::Registry) => {
                return Err(LifecycleHandleError::Runtime(
                    RuntimeError::ProcessRegistry {
                        path: SENTINEL_PATH.to_owned(),
                        reason: SENTINEL_REASON.to_owned(),
                    },
                ));
            }
            Some(RuntimeFailure::Connect) => {
                return Err(LifecycleHandleError::Runtime(RuntimeError::Connect(
                    bollard::errors::Error::DockerResponseServerError {
                        status_code: 500,
                        message: SENTINEL_REASON.to_owned(),
                    },
                )));
            }
            None => {}
        }
        self.resources
            .lock()
            .expect("stub mutex")
            .iter()
            .find(|v| v.name == name)
            .cloned()
            .ok_or_else(|| LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Err(LifecycleHandleError::NotSupported("restart"))
    }

    fn try_admit(
        &self,
        name: &str,
        operation: Operation,
    ) -> Result<OperationPermit, LifecycleHandleError> {
        if self.restart_conflicts {
            Err(LifecycleHandleError::OperationInProgress(name.to_owned()))
        } else if let Some(status) = self.refused_status {
            Err(LifecycleHandleError::InvalidTransition {
                resource: name.to_owned(),
                status: status.to_owned(),
            })
        } else {
            Ok(OperationPermit::unguarded(name, operation))
        }
    }

    async fn run_with_permit(&self, permit: OperationPermit) -> Result<(), LifecycleHandleError> {
        self.operations
            .lock()
            .expect("stub mutex")
            .push((permit.resource().to_owned(), permit.operation()));
        Ok(())
    }

    async fn logs(
        &self,
        name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        let (_tx, rx) = broadcast::channel(1);
        rx
    }
}

fn sample_view(name: &str, kind: &str) -> ResourceView {
    let mut view = ResourceView::new(name.to_owned(), kind.to_owned(), ResourceStatus::Running);
    view.healthy = true;
    view.image = format!("{kind}:latest");
    view.started_at = Some(SystemTime::UNIX_EPOCH);
    view
}

fn build_app(views: Vec<ResourceView>) -> axum::Router {
    let handle = StubHandle::with_resources(views);
    let state = ControlState::new("demo", handle, common::access());
    common::authorized_router(state)
}

#[tokio::test]
async fn list_returns_every_resource_as_json_array() {
    let app = build_app(vec![
        sample_view("cache", "redis"),
        sample_view("db", "postgres"),
    ]);

    let response = app
        .oneshot(
            Request::get("/api/resources")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
    let arr = json.as_array().expect("array body");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["name"], "cache");
    assert_eq!(arr[0]["kind"], "redis");
    assert_eq!(arr[0]["status"], "Running");
    assert_eq!(arr[1]["name"], "db");
}

#[tokio::test]
async fn list_returns_empty_array_when_stack_is_empty() {
    let app = build_app(Vec::new());

    let response = app
        .oneshot(
            Request::get("/api/resources")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    assert_eq!(bytes.as_ref(), b"[]");
}

#[tokio::test]
async fn get_returns_single_view_for_known_resource() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::get("/api/resources/cache")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
    assert_eq!(json["name"], "cache");
    assert_eq!(json["kind"], "redis");
    assert_eq!(json["healthy"], true);
}

#[tokio::test]
async fn get_returns_404_with_error_body_for_unknown_resource() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::get("/api/resources/nope")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
    assert_eq!(json["error"], "unknown resource");
    assert_eq!(json["resource"], "nope");
}

#[tokio::test]
async fn restart_returns_202_for_known_resource() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn restart_returns_404_for_unknown_resource() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/nope/restart")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
    assert_eq!(json["error"], "unknown resource");
    assert_eq!(json["resource"], "nope");
}

#[tokio::test]
async fn restart_returns_409_when_a_restart_is_already_in_flight() {
    let handle = StubHandle::with_resources(vec![sample_view("cache", "redis")]).conflicting();
    let state = ControlState::new("demo", handle, common::access());
    let app = common::authorized_router(state);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
    assert_eq!(json["error"], "operation already in progress");
    assert_eq!(json["resource"], "cache");
}

#[tokio::test]
async fn restart_rejects_a_cross_site_browser_request() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .header("host", "127.0.0.1:49152")
                .header("origin", "https://attacker.example")
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn restart_accepts_a_same_origin_browser_request() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .header("host", "127.0.0.1:49152")
                .header("origin", "http://127.0.0.1:49152")
                .header("sec-fetch-site", "same-origin")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn api_rejects_a_dns_rebinding_host() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::get("/api/resources")
                .header("host", "attacker.example")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// A page served by another loopback port is the realistic attacker on a
/// developer machine: a local development server, or a compromised dependency
/// running inside one. Browsers label it `same-site`, not `cross-site`, and its
/// `Origin` is a loopback authority, so it clears both earlier checks. Only the
/// strict `Origin` against `Host` comparison rejects it.
#[tokio::test]
async fn restart_rejects_a_same_site_request_from_another_local_port() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .header("host", "127.0.0.1:49152")
                .header("origin", "http://localhost:3000")
                .header("sec-fetch-site", "same-site")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// The CLI is not a browser: it sends neither `Origin` nor Fetch Metadata
/// headers. Tightening the boundary must never lock it out, so pin the
/// behaviour here rather than discovering the regression at runtime.
#[tokio::test]
async fn restart_accepts_a_non_browser_client_targeting_loopback() {
    let app = build_app(vec![sample_view("cache", "redis")]);

    let response = app
        .oneshot(
            Request::post("/api/resources/cache/restart")
                .header("host", "127.0.0.1:49152")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

// ---- #386, criterion 4: published addresses in the JSON ----------------------

fn view_with_addresses(name: &str, addresses: Vec<PublishedAddress>) -> ResourceView {
    let mut view = sample_view(name, "container");
    view.addresses = addresses;
    view
}

async fn get_json(app: axum::Router, path: &str) -> serde_json::Value {
    let response = app
        .oneshot(
            Request::get(path)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("valid JSON")
}

fn address_app() -> axum::Router {
    build_app(vec![
        view_with_addresses(
            "web",
            vec![
                PublishedAddress {
                    host: "localhost".to_owned(),
                    port: 8080,
                    url: Some("http://localhost:8080/".to_owned()),
                },
                PublishedAddress {
                    host: "localhost".to_owned(),
                    port: 9000,
                    url: None,
                },
            ],
        ),
        view_with_addresses("quiet", Vec::new()),
    ])
}

#[tokio::test]
async fn the_list_exposes_addresses_with_a_null_url_for_tcp() {
    let json = get_json(address_app(), "/api/resources").await;
    assert_eq!(
        json[0]["addresses"],
        serde_json::json!([
            {"host": "localhost", "port": 8080, "url": "http://localhost:8080/"},
            {"host": "localhost", "port": 9000, "url": null},
        ])
    );
}

#[tokio::test]
async fn a_resource_without_port_has_an_empty_address_array() {
    let json = get_json(address_app(), "/api/resources/quiet").await;
    assert_eq!(json["addresses"], serde_json::json!([]));
}

#[tokio::test]
async fn the_detail_exposes_the_same_addresses() {
    let json = get_json(address_app(), "/api/resources/web").await;
    assert_eq!(json["addresses"][0]["url"], "http://localhost:8080/");
    assert_eq!(json["addresses"][1]["url"], serde_json::Value::Null);
}

fn on_demand_view(name: &str) -> ResourceView {
    let mut view = sample_view(name, "container");
    view.status = ResourceStatus::Stopped;
    view.healthy = false;
    view.start = StartMode::Manual;
    view
}

async fn post(app: axum::Router, path: &str) -> axum::response::Response {
    app.oneshot(
        Request::post(path)
            .body(Body::empty())
            .expect("request builds"),
    )
    .await
    .expect("router responds")
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("valid JSON")
}

/// Wait until the detached task has handed the permit to the handle.
async fn operations_after_scheduling(
    handle: &StubHandle,
    expected: usize,
) -> Vec<(String, Operation)> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let operations = handle.operations();
            if operations.len() >= expected {
                return operations;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the operation is scheduled")
}

fn app_over(handle: &StubHandle) -> axum::Router {
    common::authorized_router(ControlState::new("demo", handle.clone(), common::access()))
}

#[tokio::test]
async fn start_returns_202_and_resource_reaches_running() {
    let handle = StubHandle::with_resources(vec![on_demand_view("job")]);

    let response = post(app_over(&handle), "/api/resources/job/start").await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let operations = operations_after_scheduling(&handle, 1).await;
    assert_eq!(
        operations,
        vec![(
            "job".to_owned(),
            Operation::Start(StartScope::WithDependents)
        )]
    );
}

#[tokio::test]
async fn start_cascade_false_maps_to_resource_only() {
    let handle = StubHandle::with_resources(vec![on_demand_view("job")]);

    let response = post(app_over(&handle), "/api/resources/job/start?cascade=false").await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let operations = operations_after_scheduling(&handle, 1).await;
    assert_eq!(
        operations,
        vec![("job".to_owned(), Operation::Start(StartScope::ResourceOnly))]
    );
}

#[tokio::test]
async fn stop_returns_202() {
    let handle = StubHandle::with_resources(vec![sample_view("cache", "redis")]);

    let response = post(app_over(&handle), "/api/resources/cache/stop").await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let operations = operations_after_scheduling(&handle, 1).await;
    assert_eq!(operations, vec![("cache".to_owned(), Operation::Stop)]);
}

#[tokio::test]
async fn start_unknown_resource_is_404() {
    let handle = StubHandle::with_resources(vec![on_demand_view("job")]);

    let response = post(app_over(&handle), "/api/resources/nope/start").await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let json = json_body(response).await;
    assert_eq!(json["error"], "unknown resource");
    assert_eq!(json["resource"], "nope");
}

#[tokio::test]
async fn duplicate_operation_is_409_operation_in_progress() {
    let handle = StubHandle::with_resources(vec![on_demand_view("job")]).conflicting();

    let response = post(app_over(&handle), "/api/resources/job/start").await;

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let json = json_body(response).await;
    assert_eq!(json["resource"], "job");
    assert!(
        handle.operations().is_empty(),
        "a refused start must not run"
    );
}

#[tokio::test]
async fn start_on_running_is_409_invalid_transition() {
    let handle =
        StubHandle::with_resources(vec![sample_view("cache", "redis")]).refusing_because("running");

    let response = post(app_over(&handle), "/api/resources/cache/start").await;

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let json = json_body(response).await;
    assert_eq!(json["error"], "resource is running");
    assert_eq!(json["resource"], "cache");
}

#[tokio::test]
async fn resource_list_exposes_start_field() {
    let app = build_app(vec![on_demand_view("job"), sample_view("cache", "redis")]);

    let json = get_json(app, "/api/resources").await;

    assert_eq!(json[0]["start"], "manual");
    assert_eq!(json[1]["start"], "automatic");
}

#[tokio::test]
async fn start_and_stop_refuse_cross_origin_post() {
    for path in ["/api/resources/job/start", "/api/resources/job/stop"] {
        let app = build_app(vec![on_demand_view("job")]);

        let response = app
            .oneshot(
                Request::post(path)
                    .header("host", "127.0.0.1:49152")
                    .header("origin", "https://attacker.example")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");

        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

async fn failing_get_body(failure: RuntimeFailure) -> (StatusCode, String, serde_json::Value) {
    let handle =
        StubHandle::with_resources(vec![sample_view("cache", "redis")]).failing_with(failure);
    let app = common::authorized_router(ControlState::new("demo", handle, common::access()));

    let response = app
        .oneshot(
            Request::get("/api/resources/cache")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    let text = String::from_utf8(bytes.to_vec()).expect("utf-8 body");
    let json = serde_json::from_str(&text).expect("valid JSON");
    (status, text, json)
}

#[tokio::test]
async fn runtime_failure_body_is_the_public_message() {
    let (status, text, json) = failing_get_body(RuntimeFailure::Registry).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        !text.contains(SENTINEL_PATH),
        "body leaked the path: {text}"
    );
    assert!(
        !text.contains(SENTINEL_REASON),
        "body leaked the reason: {text}"
    );
    assert_eq!(
        json["error"],
        "the runtime operation failed; see the lightshuttle up logs for details"
    );
}

#[tokio::test]
async fn runtime_connect_failure_names_the_runtime() {
    let (status, text, json) = failing_get_body(RuntimeFailure::Connect).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        !text.contains(SENTINEL_REASON),
        "body leaked the daemon message: {text}"
    );
    assert_eq!(
        json["error"],
        "the container runtime is unreachable; see the lightshuttle up logs for details"
    );
}
