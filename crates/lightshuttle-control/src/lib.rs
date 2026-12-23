#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::expect_used, clippy::unwrap_used))]
//! Local HTTP control plane and dashboard for LightShuttle.
//!
//! This crate is the developer-facing control surface that runs alongside the
//! LightShuttle orchestrator. It depends on [`lightshuttle_runtime`] for the
//! [`lightshuttle_runtime::LifecycleHandle`] trait and the resource view types,
//! and adds an HTTP layer on top: a REST API, WebSocket streams for logs and
//! lifecycle events, Prometheus metrics, and an SSR dashboard built with Askama
//! and HTMX.
//!
//! # Crate layout
//!
//! | Public item | Role |
//! |---|---|
//! | [`ControlState`] | Shared axum state (project name + lifecycle handle + access + metrics) |
//! | [`AccessToken`] / [`ControlAccess`] | Secret every request must carry, and the check of it |
//! | [`ControlServer`] | HTTP server wrapping an axum router |
//! | [`bind`] | Async helper to open a `TcpListener` before building the server |
//! | [`Metrics`] | Prometheus recorder and scrape renderer |
//! | [`observe_event_duration`] | Record a lifecycle-event duration histogram sample |
//! | [`ApiError`] / [`ApiErrorBody`] | HTTP error type returned by every REST handler |
//!
//! # Security note
//!
//! The control plane is designed for **local development only**. Every request
//! must carry the [`AccessToken`] of the instance, and the caller is expected to
//! bind the server to the loopback address (`127.0.0.1`): the token travels in
//! clear text. Never expose this server on a non-loopback interface or in a
//! production environment.
//!
//! # Quick start
//!
//! ```rust,no_run
//! use std::net::SocketAddr;
//! use lightshuttle_control::{
//!     AccessToken, ControlAccess, ControlServer, ControlState, Metrics, bind,
//! };
//! # use lightshuttle_runtime::{
//! #     LifecycleEvent, LifecycleHandle, LifecycleHandleError,
//! #     LogChunkStream, ResourceView,
//! # };
//! # use tokio::sync::broadcast;
//! # #[derive(Clone)]
//! # struct MyHandle;
//! # impl LifecycleHandle for MyHandle {
//! #     async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> { Ok(vec![]) }
//! #     async fn get(&self, _: &str) -> Result<ResourceView, LifecycleHandleError> {
//! #         Err(LifecycleHandleError::NotSupported("get"))
//! #     }
//! #     async fn restart(&self, _: &str) -> Result<(), LifecycleHandleError> {
//! #         Err(LifecycleHandleError::NotSupported("restart"))
//! #     }
//! #     async fn logs(&self, _: &str, _: bool) -> Result<LogChunkStream, LifecycleHandleError> {
//! #         Err(LifecycleHandleError::NotSupported("logs"))
//! #     }
//! #     fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
//! #         broadcast::channel(1).1
//! #     }
//! # }
//!
//! #[tokio::main]
//! async fn main() -> std::io::Result<()> {
//!     // Bind to loopback only: the token travels in clear text.
//!     let addr: SocketAddr = "127.0.0.1:9090".parse().unwrap();
//!     let listener = bind(addr).await?;
//!
//!     let metrics = std::sync::Arc::new(Metrics::install().expect("recorder installs once"));
//!     let token = AccessToken::generate();
//!     println!("http://{addr}/?token={}", token.expose());
//!     let access = ControlAccess::new(token, "my-project");
//!     let state = ControlState::with_metrics("my-project", MyHandle, access, metrics);
//!     let server = ControlServer::new(state);
//!
//!     server.serve(listener, async { /* await shutdown signal */ }).await
//! }
//! ```

pub use crate::access::{AccessToken, ControlAccess, InvalidAccessToken};
pub use crate::error::{ApiError, ApiErrorBody};
pub use crate::metrics::{Metrics, MetricsInstallError, observe_event_duration};
pub use crate::openapi::openapi;
pub use crate::server::{ControlServer, bind};
pub use crate::state::ControlState;

mod access;
mod error;
mod metrics;
mod openapi;
mod routes;
mod runtime_message;
mod server;
mod state;
mod websocket_slots;
