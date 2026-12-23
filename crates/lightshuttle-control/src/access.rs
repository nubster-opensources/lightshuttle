//! Access token of the control plane, and the middleware that requires it.
//!
//! Every request needs the token of the instance, either as
//! `Authorization: Bearer <token>` or as the session cookie a browser gets in
//! exchange for `?token=<token>`. No route is exempt.

use std::fmt;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::header::{
    ACCEPT, AUTHORIZATION, CACHE_CONTROL, COOKIE, LOCATION, SET_COOKIE, WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use lightshuttle_manifest::canonical::stable_hash_32;
use rand::RngExt;
use subtle::ConstantTimeEq;

use crate::error::ApiErrorBody;

/// Random bytes behind a token.
const TOKEN_BYTES: usize = 32;

/// Characters of a token: [`TOKEN_BYTES`] in base64url without padding.
const TOKEN_LENGTH: usize = 43;

/// Query parameter that carries the token on the first visit of a browser.
const TOKEN_PARAMETER: &str = "token";

/// Secret that opens the control plane of one instance.
///
/// Its text is 43 base64url characters, safe in a header and in a URL. `Debug`
/// never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(String);

/// The text is not an access token. It is not echoed, since it may be one with
/// a typing mistake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a control plane access token")]
pub struct InvalidAccessToken;

impl AccessToken {
    /// Draws a new token from the cryptographic generator of the thread.
    #[must_use]
    pub fn generate() -> Self {
        let bytes: [u8; TOKEN_BYTES] = rand::rng().random();
        Self(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Reads back a token written by [`Self::expose`].
    ///
    /// # Errors
    ///
    /// Returns [`InvalidAccessToken`] when `text` does not have the shape of a
    /// token.
    pub fn parse(text: &str) -> Result<Self, InvalidAccessToken> {
        let is_token = text.len() == TOKEN_LENGTH
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if is_token {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidAccessToken)
        }
    }

    /// The secret text, to store it or to send it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether `candidate` is this token, in a time that does not depend on
    /// where they differ.
    fn matches(&self, candidate: &str) -> bool {
        self.0.as_bytes().ct_eq(candidate.as_bytes()).into()
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AccessToken(redacted)")
    }
}

/// What a control plane requires from its callers.
#[derive(Clone, Debug)]
pub struct ControlAccess {
    token: AccessToken,
    cookie_name: Arc<str>,
}

impl ControlAccess {
    /// Requires `token` for the instance named `instance`, its effective name.
    ///
    /// Browsers scope cookies by host and not by port, so every instance on
    /// `127.0.0.1` shares one cookie jar. The cookie name carries a hash of
    /// `instance`: opening a second dashboard does not log the first one out.
    #[must_use]
    pub fn new(token: AccessToken, instance: &str) -> Self {
        let hash = stable_hash_32(instance.as_bytes());
        Self {
            token,
            cookie_name: format!("lightshuttle_{hash:08x}").into(),
        }
    }

    /// Whether the request carries the token in a header.
    fn is_granted(&self, headers: &HeaderMap) -> bool {
        self.has_bearer(headers) || self.has_cookie(headers)
    }

    fn has_bearer(&self, headers: &HeaderMap) -> bool {
        headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer") && self.token.matches(token.trim())
            })
    }

    fn has_cookie(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(name, value)| name == &*self.cookie_name && self.token.matches(value))
    }

    /// Whether the query of `uri` carries the token.
    fn has_query_token(&self, uri: &Uri) -> bool {
        query_pairs(uri).any(|pair| {
            pair.split_once('=')
                .is_some_and(|(name, value)| name == TOKEN_PARAMETER && self.token.matches(value))
        })
    }

    /// Hands the cookie over and sends the browser to the same address without
    /// the token, so that it does not stay in the address bar.
    fn exchange_for_cookie(&self, uri: &Uri) -> Response {
        let cookie = format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/",
            self.cookie_name,
            self.token.expose()
        );
        (
            StatusCode::SEE_OTHER,
            [
                (SET_COOKIE, cookie),
                (LOCATION, location_without_token(uri)),
                (CACHE_CONTROL, "no-store".to_owned()),
            ],
        )
            .into_response()
    }
}

/// Refuses every request that does not carry the token of the instance.
pub(crate) async fn require_token(
    State(access): State<ControlAccess>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::GET && access.has_query_token(request.uri()) {
        return access.exchange_for_cookie(request.uri());
    }
    if access.is_granted(request.headers()) {
        return next.run(request).await;
    }
    unauthorized(request.headers())
}

/// `401`, as text for a page opened in a browser and as JSON for the rest.
fn unauthorized(headers: &HeaderMap) -> Response {
    let wants_page = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/html"));
    let challenge = [(WWW_AUTHENTICATE, "Bearer")];
    if wants_page {
        let text = "This dashboard needs its access token: open the address that the running \
                    `lightshuttle up` printed. The token changes at each start.\n";
        return (StatusCode::UNAUTHORIZED, challenge, text).into_response();
    }
    let body = ApiErrorBody {
        error: "missing or invalid access token".to_owned(),
        resource: None,
    };
    (StatusCode::UNAUTHORIZED, challenge, Json(body)).into_response()
}

fn query_pairs(uri: &Uri) -> impl Iterator<Item = &str> {
    uri.query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
}

/// Path and query of `uri` minus the token.
///
/// A browser reads a location starting with two slashes, or a slash and a
/// backslash, as another host: the path is reduced to a single leading slash.
fn location_without_token(uri: &Uri) -> String {
    let path = uri.path().trim_start_matches(['/', '\\']);
    let query = query_pairs(uri)
        .filter(|pair| pair.split('=').next() != Some(TOKEN_PARAMETER))
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        format!("/{path}")
    } else {
        format!("/{path}?{query}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(uri: &str) -> String {
        location_without_token(&uri.parse().expect("uri parses"))
    }

    #[test]
    fn a_generated_token_reads_back_and_differs_each_time() {
        let token = AccessToken::generate();

        assert_eq!(AccessToken::parse(token.expose()), Ok(token.clone()));
        assert_ne!(token, AccessToken::generate());
    }

    #[test]
    fn a_text_that_is_not_a_token_is_refused() {
        let valid = AccessToken::generate().expose().to_owned();
        for text in [
            "",
            "short",
            &valid[1..],
            &format!("{valid}A"),
            &format!("{}\n", &valid[1..]),
            &format!("{};", &valid[1..]),
        ] {
            assert_eq!(
                AccessToken::parse(text),
                Err(InvalidAccessToken),
                "{text:?}"
            );
        }
    }

    #[test]
    fn debug_does_not_print_the_token() {
        let token = AccessToken::generate();
        let access = ControlAccess::new(token.clone(), "demo");

        assert!(!format!("{token:?} {access:?}").contains(token.expose()));
    }

    #[test]
    fn the_cookie_name_is_stable_and_specific_to_the_instance() {
        let name = |instance: &str| {
            ControlAccess::new(AccessToken::generate(), instance)
                .cookie_name
                .to_string()
        };

        assert_eq!(name("shop"), name("shop"));
        assert_ne!(name("shop"), name("shop.login-3fa9c1"));
    }

    #[test]
    fn the_location_drops_the_token_and_keeps_the_rest() {
        assert_eq!(location("/?token=abc"), "/");
        assert_eq!(location("/resources/db?token=abc"), "/resources/db");
        assert_eq!(location("/a?x=1&token=abc&y=2"), "/a?x=1&y=2");
    }

    #[test]
    fn the_location_never_leaves_the_control_plane() {
        assert_eq!(location("//evil.example/?token=abc"), "/evil.example/");
        assert_eq!(location("/\\evil.example?token=abc"), "/evil.example");
    }
}
