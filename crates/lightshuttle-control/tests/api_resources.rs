//! Integration tests for `GET /api/resources` and
//! `GET /api/resources/:name` using an in-memory `LifecycleHandle`
//! stub.

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use lightshuttle_control::{ControlServer, ControlState};
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, Operation,
    OperationPermit, PublishedAddress, ResourceStatus, ResourceView,
};
use tokio::sync::broadcast;
use tower::ServiceExt;

/// In-memory lifecycle handle whose state is fully controlled by the
/// test. Cheap to clone (every field is an `Arc`).
#[derive(Clone, Default)]
struct StubHandle {
    resources: Arc<Mutex<Vec<ResourceView>>>,
    restart_conflicts: bool,
}

impl StubHandle {
    fn with_resources(views: Vec<ResourceView>) -> Self {
        Self {
            resources: Arc::new(Mutex::new(views)),
            restart_conflicts: false,
        }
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
    let state = ControlState::new("demo", handle);
    ControlServer::new(state).into_router()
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
    let state = ControlState::new("demo", handle);
    let app = ControlServer::new(state).into_router();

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
    assert_eq!(json["error"], "restart already in progress");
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
