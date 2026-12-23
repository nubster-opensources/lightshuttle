//! Integration tests for the SSR dashboard and the embedded assets.

mod common;

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use lightshuttle_control::ControlState;
use lightshuttle_manifest::StartMode;
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, PublishedAddress,
    ResourceStatus, ResourceView,
};
use tokio::sync::broadcast;
use tower::ServiceExt;

#[derive(Clone, Default)]
struct StubHandle {
    resources: Arc<Mutex<Vec<ResourceView>>>,
}

impl StubHandle {
    fn with_resources(views: Vec<ResourceView>) -> Self {
        Self {
            resources: Arc::new(Mutex::new(views)),
        }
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

fn sample(name: &str, kind: &str, status: ResourceStatus, healthy: bool) -> ResourceView {
    let mut view = ResourceView::new(name.to_owned(), kind.to_owned(), status);
    view.healthy = healthy;
    view.image = format!("{kind}:latest");
    view.started_at = Some(SystemTime::UNIX_EPOCH);
    view
}

fn build_app(views: Vec<ResourceView>) -> axum::Router {
    let handle = StubHandle::with_resources(views);
    let state = ControlState::new("demo", handle, common::access());
    common::authorized_router(state)
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf-8 body")
}

#[tokio::test]
async fn index_renders_a_row_per_resource_and_links_to_assets() {
    let app = build_app(vec![
        sample("cache", "redis", ResourceStatus::Running, true),
        sample("db", "postgres", ResourceStatus::Failed, false),
    ]);

    let response = app
        .oneshot(
            Request::get("/")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;

    // Layout boilerplate and asset links.
    assert!(body.contains("<title>Resources"));
    assert!(body.contains("/_assets/style.css"));
    assert!(body.contains("/_assets/htmx.min.js"));

    // HTMX polling on the partial.
    assert!(body.contains("hx-get=\"/_partials/resources\""));
    assert!(body.contains("hx-trigger=\"every 2s\""));

    // Each resource gets a row and the buttons its status allows: a running
    // resource is restarted, a failed one is started again.
    assert!(body.contains("cache"));
    assert!(body.contains("db"));
    assert!(body.contains("status-running"));
    assert!(body.contains("status-failed"));
    assert!(body.contains("hx-post=\"/api/resources/cache/restart\""));
    assert!(body.contains("hx-post=\"/api/resources/db/start\""));
}

#[tokio::test]
async fn partial_resources_returns_the_table_only() {
    let app = build_app(vec![sample(
        "cache",
        "redis",
        ResourceStatus::Running,
        true,
    )]);

    let response = app
        .oneshot(
            Request::get("/_partials/resources")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;

    // Partial = no layout, just the table swap target.
    assert!(!body.contains("<html"));
    assert!(body.contains("resource-table"));
    assert!(body.contains("cache"));
}

#[tokio::test]
async fn resource_detail_renders_metadata_and_log_pane() {
    let app = build_app(vec![sample(
        "cache",
        "redis",
        ResourceStatus::Running,
        true,
    )]);

    let response = app
        .oneshot(
            Request::get("/resources/cache")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;

    assert!(body.contains("<title>cache"));
    assert!(body.contains("log-pane"));
    assert!(body.contains("data-resource=\"cache\""));
    assert!(body.contains("redis:latest"));
}

#[tokio::test]
async fn resource_detail_returns_404_for_unknown() {
    let app = build_app(vec![sample(
        "cache",
        "redis",
        ResourceStatus::Running,
        true,
    )]);

    let response = app
        .oneshot(
            Request::get("/resources/nope")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn assets_serve_embedded_css_and_htmx_with_cache_headers() {
    let app = build_app(Vec::new());

    let css = app
        .clone()
        .oneshot(
            Request::get("/_assets/style.css")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(css.status(), StatusCode::OK);
    assert_eq!(
        css.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/css; charset=utf-8"
    );
    assert!(css.headers().get(header::CACHE_CONTROL).is_some());

    let js = app
        .oneshot(
            Request::get("/_assets/htmx.min.js")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(js.status(), StatusCode::OK);
    assert_eq!(
        js.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/javascript; charset=utf-8"
    );

    let bytes = js
        .into_body()
        .collect()
        .await
        .expect("body collected")
        .to_bytes();
    // HTMX 2.x bundles always reference the lib name in their body.
    assert!(bytes.len() > 10_000);
}

#[tokio::test]
async fn responses_carry_baseline_security_headers() {
    let app = build_app(vec![sample(
        "cache",
        "redis",
        ResourceStatus::Running,
        true,
    )]);

    let response = app
        .oneshot(
            Request::get("/")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    let headers = response.headers();
    assert_eq!(
        headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert_eq!(headers.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(csp.contains("default-src 'self'"), "got CSP: {csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "got CSP: {csp}");
}

// ---- #386, criterion 3: published addresses ----------------------------------

fn with_addresses(mut view: ResourceView, addresses: Vec<PublishedAddress>) -> ResourceView {
    view.addresses = addresses;
    view
}

fn published(host: &str, port: u16, url: Option<&str>) -> PublishedAddress {
    PublishedAddress {
        host: host.to_owned(),
        port,
        url: url.map(str::to_owned),
    }
}

async fn get_body(app: axum::Router, path: &str) -> String {
    let response = app
        .oneshot(
            Request::get(path)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::OK);
    body_text(response).await
}

fn web_app() -> axum::Router {
    build_app(vec![
        with_addresses(
            sample("web", "container", ResourceStatus::Running, true),
            vec![published("localhost", 8080, Some("http://localhost:8080/"))],
        ),
        with_addresses(
            sample("db", "postgres", ResourceStatus::Running, true),
            vec![published("localhost", 5432, None)],
        ),
        sample("idle", "container", ResourceStatus::Pending, false),
    ])
}

#[tokio::test]
async fn an_http_address_is_a_link_that_opens_in_a_new_tab_without_opener() {
    for path in ["/", "/_partials/resources"] {
        let body = get_body(web_app(), path).await;
        assert!(
            body.contains("href=\"http://localhost:8080/\""),
            "{path}: no link, got {body}"
        );
        assert!(body.contains("target=\"_blank\""), "{path}");
        assert!(body.contains("rel=\"noopener noreferrer\""), "{path}");
        assert!(body.contains(">localhost:8080</a>"), "{path}");
    }
}

#[tokio::test]
async fn the_detail_page_links_the_address_too() {
    let body = get_body(web_app(), "/resources/web").await;
    assert!(
        body.contains("href=\"http://localhost:8080/\""),
        "got {body}"
    );
    assert!(body.contains("target=\"_blank\""));
    assert!(body.contains("rel=\"noopener noreferrer\""));
    assert!(body.contains(">localhost:8080</a>"));
}

#[tokio::test]
async fn an_address_without_url_is_copyable_text_and_not_a_link() {
    for path in ["/", "/resources/db"] {
        let body = get_body(web_app(), path).await;
        assert!(body.contains("localhost:5432"), "{path}: address missing");
        assert!(
            !body.contains(">localhost:5432</a>"),
            "{path}: a database address must not be a link"
        );
        assert!(!body.contains("5432/\""), "{path}: no href for 5432");
    }
}

#[tokio::test]
async fn a_resource_without_address_renders_no_link() {
    let app = build_app(vec![sample(
        "idle",
        "container",
        ResourceStatus::Pending,
        false,
    )]);
    let body = get_body(app, "/").await;
    assert!(!body.contains("target=\"_blank\""));
}

#[tokio::test]
async fn an_address_text_is_escaped() {
    let app = build_app(vec![with_addresses(
        sample("odd", "container", ResourceStatus::Running, true),
        vec![published("<script>alert(1)</script>", 80, None)],
    )]);
    for path in ["/", "/resources/odd"] {
        let body = get_body(app.clone(), path).await;
        assert!(!body.contains("<script>alert(1)"), "{path}: unescaped host");
        assert!(
            body.contains("&lt;script&gt;") || body.contains("&#60;script&#62;"),
            "{path}: host not shown escaped"
        );
    }
}

/// A single `job` resource, so every assertion below concerns that row and
/// that page only.
fn job_app(status: ResourceStatus, start: StartMode, startable_dependents: bool) -> axum::Router {
    let mut view = sample("job", "container", status, false);
    view.start = start;
    view.has_startable_dependents = startable_dependents;
    build_app(vec![view])
}

/// The two places the buttons live: the table of the index and the detail
/// page.
const PAGES: [&str; 2] = ["/_partials/resources", "/resources/job"];

const START: &str = "hx-post=\"/api/resources/job/start\"";
const START_ONLY_THIS: &str = "hx-post=\"/api/resources/job/start?cascade=false\"";
const STOP: &str = "hx-post=\"/api/resources/job/stop\"";
const RESTART: &str = "hx-post=\"/api/resources/job/restart\"";

#[tokio::test]
async fn stopped_resource_shows_start() {
    for page in PAGES {
        let app = job_app(ResourceStatus::Stopped, StartMode::Manual, false);

        let body = get_body(app, page).await;

        assert!(body.contains(START), "{page}: no Start button in\n{body}");
        assert!(
            !body.contains(STOP),
            "{page}: a stopped resource has nothing to stop"
        );
        assert!(
            !body.contains(RESTART),
            "{page}: a stopped resource is not restarted"
        );
    }
}

#[tokio::test]
async fn stopped_parent_with_dependents_shows_start_only_this() {
    for page in PAGES {
        let app = job_app(ResourceStatus::Stopped, StartMode::Manual, true);

        let body = get_body(app, page).await;

        assert!(body.contains(START), "{page}");
        assert!(body.contains(START_ONLY_THIS), "{page}: no Start only this");
    }
}

#[tokio::test]
async fn stopped_leaf_hides_start_only_this() {
    for page in PAGES {
        let app = job_app(ResourceStatus::Stopped, StartMode::Manual, false);

        let body = get_body(app, page).await;

        assert!(!body.contains(START_ONLY_THIS), "{page}");
    }
}

#[tokio::test]
async fn running_resource_shows_stop_and_restart() {
    for page in PAGES {
        let app = job_app(ResourceStatus::Running, StartMode::Automatic, true);

        let body = get_body(app, page).await;

        assert!(body.contains(STOP), "{page}: no Stop button");
        assert!(body.contains(RESTART), "{page}: no Restart button");
        assert!(
            !body.contains(START),
            "{page}: a running resource is not started"
        );
        assert!(!body.contains(START_ONLY_THIS), "{page}");
    }
}

#[tokio::test]
async fn failed_resource_shows_start_and_stop() {
    for page in PAGES {
        let app = job_app(ResourceStatus::Failed, StartMode::Manual, false);

        let body = get_body(app, page).await;

        assert!(body.contains(START), "{page}: no Start button");
        assert!(body.contains(STOP), "{page}: no Stop button to clean up");
        assert!(!body.contains(RESTART), "{page}");
    }
}

#[tokio::test]
async fn starting_resource_shows_no_operation() {
    for status in [ResourceStatus::Starting, ResourceStatus::Pending] {
        for page in PAGES {
            let app = job_app(status, StartMode::Manual, true);

            let body = get_body(app, page).await;

            for button in [START, START_ONLY_THIS, STOP, RESTART] {
                assert!(
                    !body.contains(button),
                    "{page} while {status:?}: unexpected {button}"
                );
            }
        }
    }
}

#[tokio::test]
async fn manual_badge_is_rendered() {
    for page in PAGES {
        let manual = job_app(ResourceStatus::Stopped, StartMode::Manual, false);
        let automatic = job_app(ResourceStatus::Running, StartMode::Automatic, false);

        let with_badge = get_body(manual, page).await;
        let without_badge = get_body(automatic, page).await;

        assert!(
            with_badge.contains("badge-manual"),
            "{page}: no manual badge in\n{with_badge}"
        );
        assert!(!without_badge.contains("badge-manual"), "{page}");
    }
}

#[tokio::test]
async fn resource_state_partial_serves_status_and_buttons_without_layout() {
    let app = job_app(ResourceStatus::Stopped, StartMode::Manual, false);

    let body = get_body(app, "/_partials/resources/job").await;

    assert!(!body.contains("<html"), "{body}");
    assert!(!body.contains("log-pane"), "{body}");
    assert!(body.contains("data-status=\"stopped\""), "{body}");
    assert!(body.contains("status-stopped"), "{body}");
    assert!(body.contains(START), "{body}");
    assert!(!body.contains(RESTART), "{body}");
}

#[tokio::test]
async fn resource_state_partial_follows_the_status() {
    let app = job_app(ResourceStatus::Running, StartMode::Manual, false);

    let body = get_body(app, "/_partials/resources/job").await;

    assert!(body.contains("data-status=\"running\""), "{body}");
    assert!(body.contains(STOP), "{body}");
    assert!(body.contains(RESTART), "{body}");
    assert!(!body.contains(START), "{body}");
}

#[tokio::test]
async fn resource_state_partial_returns_404_for_unknown() {
    let app = job_app(ResourceStatus::Stopped, StartMode::Manual, false);

    let response = app
        .oneshot(
            Request::get("/_partials/resources/nope")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn detail_page_swaps_the_state_instead_of_reloading() {
    let app = job_app(ResourceStatus::Running, StartMode::Manual, false);

    let body = get_body(app.clone(), "/resources/job").await;

    assert!(
        body.contains("hx-get=\"/_partials/resources/job\""),
        "{body}"
    );
    assert!(body.contains("hx-trigger=\"every 2s\""), "{body}");
    assert!(body.contains("src=\"/_assets/resource.js\""), "{body}");

    // The log stream script lives in an asset since the CSP forbids inline
    // scripts: the swap handling is asserted where the script is served.
    let script = get_body(app, "/_assets/resource.js").await;

    assert!(script.contains("htmx:afterSwap"), "{script}");
    assert!(!script.contains("location.reload"), "{script}");
    assert!(!script.contains("reload()"), "{script}");
    let broken_literal = format!("(\"{}", '\u{a}');
    assert!(
        !script.contains(&broken_literal),
        "a string literal of the script must not break across lines: {script}"
    );
}

fn ended_job_app(status: ResourceStatus, exit_code: Option<i32>) -> axum::Router {
    let mut view = sample("job", "container", status, false);
    view.start = StartMode::Manual;
    view.exit_code = exit_code;
    build_app(vec![view])
}

#[tokio::test]
async fn resource_state_shows_the_exit_code_of_a_finished_resource() {
    for (status, code) in [(ResourceStatus::Stopped, 0), (ResourceStatus::Failed, 3)] {
        let body = get_body(
            ended_job_app(status, Some(code)),
            "/_partials/resources/job",
        )
        .await;

        assert!(body.contains("<dt>Exit code</dt>"), "{body}");
        assert!(body.contains(&format!("<dd>{code}</dd>")), "{body}");
    }
}

#[tokio::test]
async fn resource_state_hides_the_exit_code_when_there_is_none() {
    let body = get_body(
        ended_job_app(ResourceStatus::Running, None),
        "/_partials/resources/job",
    )
    .await;

    assert!(!body.contains("Exit code"), "{body}");
}

// ---- #212: no inline script, so the CSP can drop `unsafe-inline` ------------------

#[tokio::test]
async fn csp_forbids_inline_scripts() {
    let app = build_app(Vec::new());

    let response = app
        .oneshot(
            Request::get("/")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    let csp = response
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(!csp.contains("unsafe-inline"), "got CSP: {csp}");
    assert!(csp.contains("script-src 'self'"), "got CSP: {csp}");
}

#[tokio::test]
async fn resource_page_has_no_inline_script() {
    let app = build_app(vec![sample(
        "cache",
        "redis",
        ResourceStatus::Running,
        true,
    )]);

    let response = app
        .oneshot(
            Request::get("/resources/cache")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;

    let mut rest = body.as_str();
    while let Some(start) = rest.find("<script") {
        let after = &rest[start..];
        let tag_end = after.find('>').expect("script tag is closed");
        let tag = &after[..tag_end];
        assert!(tag.contains("src="), "inline script found: {tag}>");
        rest = &after[tag_end..];
    }
}

#[tokio::test]
async fn resource_js_asset_is_served() {
    let app = build_app(Vec::new());

    let response = app
        .oneshot(
            Request::get("/_assets/resource.js")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/javascript; charset=utf-8"
    );
    assert!(response.headers().get(header::CACHE_CONTROL).is_some());
    let body = body_text(response).await;
    assert!(
        body.contains("/ws/logs/"),
        "script should open the log socket"
    );
}
