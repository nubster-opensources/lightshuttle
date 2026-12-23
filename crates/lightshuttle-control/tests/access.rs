//! The control plane refuses every request that lacks the access token.

mod common;

use std::net::{Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::TOKEN;
use http_body_util::BodyExt;
use lightshuttle_control::{AccessToken, ControlAccess, ControlServer, ControlState, bind};
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, ResourceView,
    ShutdownListener, ShutdownSignal,
};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite;
use tower::ServiceExt;

/// Handle that must not be reached without the token: it knows no resource.
#[derive(Clone)]
struct EmptyHandle;

impl LifecycleHandle for EmptyHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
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
        broadcast::channel(1).1
    }
}

fn server() -> ControlServer<EmptyHandle> {
    ControlServer::new(ControlState::new("demo", EmptyHandle, common::access()))
}

async fn send(request: axum::http::request::Builder) -> Response {
    server()
        .into_router()
        .oneshot(request.body(Body::empty()).expect("request builds"))
        .await
        .expect("router responds")
}

fn header_of(response: &Response, name: header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

async fn body_of(response: Response) -> String {
    let bytes = response.into_body().collect().await.expect("body");
    String::from_utf8(bytes.to_bytes().to_vec()).expect("utf-8 body")
}

/// Cookie pair the server hands over in exchange for the token.
async fn session_cookie() -> String {
    let response = send(Request::get(format!("/?token={TOKEN}"))).await;
    header_of(&response, header::SET_COOKIE)
        .split(';')
        .next()
        .expect("a cookie pair")
        .to_owned()
}

#[tokio::test]
async fn every_route_refuses_a_request_without_token() {
    for path in [
        "/",
        "/resources/db",
        "/healthz",
        "/metrics",
        "/api/resources",
        "/api/resources/db",
        "/ws/events",
        "/ws/logs/db",
        "/_assets/style.css",
        "/_partials/resources",
        "/unknown",
    ] {
        let response = send(Request::get(path)).await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "GET {path}");
        assert_eq!(header_of(&response, header::WWW_AUTHENTICATE), "Bearer");
    }
    for path in [
        "/api/resources/db/start",
        "/api/resources/db/stop",
        "/api/resources/db/restart",
        "/api/shutdown",
    ] {
        let response = send(Request::post(path)).await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "POST {path}");
    }
}

#[tokio::test]
async fn the_bearer_token_opens_the_api_and_a_wrong_one_does_not() {
    let wrong = AccessToken::generate();
    for (value, expected) in [
        (format!("Bearer {TOKEN}"), StatusCode::OK),
        (format!("bearer {TOKEN}"), StatusCode::OK),
        (
            format!("Bearer {}", wrong.expose()),
            StatusCode::UNAUTHORIZED,
        ),
        (format!("Bearer {}", &TOKEN[1..]), StatusCode::UNAUTHORIZED),
        (format!("Basic {TOKEN}"), StatusCode::UNAUTHORIZED),
        (TOKEN.to_owned(), StatusCode::UNAUTHORIZED),
        ("Bearer ".to_owned(), StatusCode::UNAUTHORIZED),
    ] {
        let response =
            send(Request::get("/api/resources").header(header::AUTHORIZATION, &value)).await;

        assert_eq!(response.status(), expected, "{value}");
    }
}

#[tokio::test]
async fn the_token_in_the_url_is_exchanged_for_a_cookie() {
    let response = send(Request::get(format!("/resources/db?token={TOKEN}"))).await;

    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(header_of(&response, header::LOCATION), "/resources/db");
    assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
    let cookie = header_of(&response, header::SET_COOKIE);
    for attribute in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(
            cookie.contains(attribute),
            "{attribute} is missing: {cookie}"
        );
    }
}

#[tokio::test]
async fn the_cookie_opens_the_dashboard_among_other_cookies() {
    let cookie = session_cookie().await;

    let response =
        send(Request::get("/").header(header::COOKIE, format!("theme=dark; {cookie}"))).await;

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_cookie_of_another_instance_is_ignored() {
    let cookie = session_cookie().await;
    let other = ControlAccess::new(
        AccessToken::parse(TOKEN).expect("test token"),
        "demo.login-3fa9c1",
    );
    let router = ControlServer::new(ControlState::new("demo", EmptyHandle, other)).into_router();

    let response = router
        .oneshot(
            Request::get("/")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_wrong_token_in_the_url_gives_no_cookie() {
    let wrong = AccessToken::generate();

    let response = send(Request::get(format!("/?token={}", wrong.expose()))).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn the_token_in_the_url_does_not_authorize_an_action() {
    let response = send(Request::post(format!(
        "/api/resources/db/restart?token={TOKEN}"
    )))
    .await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_token_does_not_lift_the_origin_check() {
    let response = send(
        Request::get(format!("/?token={TOKEN}"))
            .header(header::HOST, "evil.example")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}")),
    )
    .await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn a_browser_is_told_where_to_find_the_address_and_a_client_gets_json() {
    let page = send(Request::get("/").header(header::ACCEPT, "text/html,*/*;q=0.8")).await;
    let page = body_of(page).await;
    assert!(page.contains("lightshuttle up"), "{page}");

    let api = body_of(send(Request::get("/api/resources")).await).await;
    let json: serde_json::Value = serde_json::from_str(&api).expect("valid JSON");
    assert_eq!(json["error"], "missing or invalid access token");
}

#[tokio::test]
async fn shutdown_reaches_the_embedder_and_is_refused_without_one() {
    let (requester, mut listener) = ShutdownListener::channel();
    let accepting = ControlState::new("demo", EmptyHandle, common::access());
    let refusing = accepting.clone();
    let post = |state| {
        common::authorized_router(state).oneshot(
            Request::post("/api/shutdown")
                .body(Body::empty())
                .expect("request builds"),
        )
    };

    let accepted = post(accepting.with_shutdown(requester))
        .await
        .expect("router responds");
    let refused = post(refusing).await.expect("router responds");

    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert_eq!(listener.next().await, ShutdownSignal::Requested);
    assert_eq!(refused.status(), StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn a_websocket_handshake_needs_the_token() {
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let address = listener.local_addr().expect("local address");
    tokio::spawn(server().serve(listener, std::future::pending::<()>()));
    let url = format!("ws://{address}/ws/events");

    match tokio_tungstenite::connect_async(&url).await {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status().as_u16(), 401),
        other => panic!("expected an HTTP refusal, got {other:?}"),
    }
    tokio_tungstenite::connect_async(common::authorized_handshake(&url))
        .await
        .expect("the token opens the websocket");
}
