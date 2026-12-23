//! Authenticated HTTP access to the control plane of a running instance.

use std::path::Path;

use anyhow::{Context, Result};
use lightshuttle_control::AccessToken;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

use crate::{control_token, control_url};

/// The control plane of one instance, with what it takes to be let in.
pub(crate) struct ControlPlane {
    base: String,
    authorization: HeaderValue,
    client: reqwest::Client,
}

impl ControlPlane {
    /// The control plane published in `instance_directory`.
    pub(crate) fn published_in(instance_directory: &Path) -> Result<Self> {
        let base = control_url::read(instance_directory).with_context(|| {
            format!(
                "could not read {}",
                control_url::path_in(instance_directory).display()
            )
        })?;
        let token = control_token::read(instance_directory).with_context(|| {
            format!(
                "could not read {}",
                control_token::path_in(instance_directory).display()
            )
        })?;
        Self::new(base, &token)
    }

    /// The control plane at `base`, opened by `token`.
    ///
    /// Redirects are disabled on purpose: the control plane is loopback only,
    /// and a redirect would be the only way to leave it.
    pub(crate) fn new(base: String, token: &AccessToken) -> Result<Self> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
            .context("the control plane token is not a valid header")?;
        authorization.set_sensitive(true);
        let headers = HeaderMap::from_iter([(AUTHORIZATION, authorization.clone())]);
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("failed to build the HTTP client")?;
        Ok(Self {
            base,
            authorization,
            client,
        })
    }

    /// Address of the control plane, as published.
    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// Value of the `Authorization` header, for a websocket handshake.
    pub(crate) fn authorization(&self) -> HeaderValue {
        self.authorization.clone()
    }

    /// A POST to `path`, relative to the root of the control plane.
    pub(crate) fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(join_url(&self.base, path))
    }
}

/// Join `base` and a relative `path` without doubling up the separator.
fn join_url(base: &str, path: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::join_url;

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
}
