//! Access token shared by the integration tests.
#![allow(dead_code, reason = "each test binary uses a part of it")]

use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::header::AUTHORIZATION;
use lightshuttle_control::{AccessToken, ControlAccess, ControlServer, ControlState};
use lightshuttle_runtime::LifecycleHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// Token of every control plane the tests start.
pub(crate) const TOKEN: &str = "abcdefghijklmnopqrstuvwxyz-ABCDEFGHIJKLMN_0";

/// Access opened by [`TOKEN`], for the instance the tests call `demo`.
pub(crate) fn access() -> ControlAccess {
    ControlAccess::new(AccessToken::parse(TOKEN).expect("test token"), "demo")
}

fn bearer() -> HeaderValue {
    HeaderValue::from_str(&format!("Bearer {TOKEN}")).expect("header value")
}

/// Router over `state` that receives every request with the token, for the
/// tests that are not about access.
pub(crate) fn authorized_router<H>(state: ControlState<H>) -> axum::Router
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    ControlServer::new(state)
        .into_router()
        .layer(axum::middleware::map_request(
            |mut request: Request| async move {
                request.headers_mut().insert(AUTHORIZATION, bearer());
                request
            },
        ))
}

/// Websocket handshake on `url` carrying the token.
pub(crate) fn authorized_handshake(url: &str) -> axum::http::Request<()> {
    let mut request = url.into_client_request().expect("websocket url");
    request.headers_mut().insert(AUTHORIZATION, bearer());
    request
}
