//! SSR dashboard pages rendered with Askama.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use lightshuttle_manifest::StartMode;
use lightshuttle_runtime::{LifecycleHandle, PublishedAddress, ResourceStatus, ResourceView};

use crate::state::ControlState;

/// View model passed to every dashboard template.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one button or badge the templates show, derived from the status"
)]
struct ResourceCard {
    name: String,
    kind: String,
    status: &'static str,
    status_class: &'static str,
    healthy: bool,
    image: String,
    last_error: Option<String>,
    /// Exit code of the last run that ended on its own; `None` while it runs
    /// or when it ended on a signal.
    exit_code: Option<i32>,
    addresses: Vec<AddressCard>,
    is_manual: bool,
    can_start: bool,
    can_start_only_this: bool,
    can_stop: bool,
    can_restart: bool,
}

/// One published address, as the templates show it.
struct AddressCard {
    /// `host:port`, shown as the link text or as plain text to copy.
    label: String,
    /// Link target. Absent for a `tcp` address, which is not a link.
    url: Option<String>,
}

impl From<PublishedAddress> for AddressCard {
    fn from(address: PublishedAddress) -> Self {
        Self {
            label: format!("{}:{}", address.host, address.port),
            url: address.url,
        }
    }
}

impl From<ResourceView> for ResourceCard {
    fn from(view: ResourceView) -> Self {
        let (status, status_class) = render_status(view.status);
        let can_start = matches!(
            view.status,
            ResourceStatus::Stopped | ResourceStatus::Failed
        );
        let can_start_only_this =
            view.status == ResourceStatus::Stopped && view.has_startable_dependents;
        let can_stop = matches!(
            view.status,
            ResourceStatus::Running | ResourceStatus::Failed
        );
        let can_restart = view.status == ResourceStatus::Running;
        Self {
            is_manual: view.start == StartMode::Manual,
            can_start,
            can_start_only_this,
            can_stop,
            can_restart,
            name: view.name,
            kind: view.kind,
            status,
            status_class,
            healthy: view.healthy,
            image: view.image,
            last_error: view.last_error,
            exit_code: view.exit_code,
            addresses: view.addresses.into_iter().map(AddressCard::from).collect(),
        }
    }
}

fn render_status(status: ResourceStatus) -> (&'static str, &'static str) {
    match status {
        ResourceStatus::Pending => ("pending", "pending"),
        ResourceStatus::Starting => ("starting", "starting"),
        ResourceStatus::Running => ("running", "running"),
        ResourceStatus::Failed => ("failed", "failed"),
        ResourceStatus::Stopped => ("stopped", "stopped"),
    }
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate<'a> {
    project: &'a str,
    resources: &'a [ResourceCard],
}

#[derive(Template)]
#[template(path = "_status_table.html")]
struct StatusTableTemplate<'a> {
    resources: &'a [ResourceCard],
}

#[derive(Template)]
#[template(path = "_resource_state.html")]
struct ResourceStateTemplate<'a> {
    resource: &'a ResourceCard,
}

#[derive(Template)]
#[template(path = "resource.html")]
struct ResourceTemplate<'a> {
    project: &'a str,
    resource: &'a ResourceCard,
}

/// `GET /`: index page listing every managed resource.
pub(crate) async fn index<H>(State(state): State<ControlState<H>>) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let cards = collect_cards(&state).await;
    let template = IndexTemplate {
        project: &state.project,
        resources: &cards,
    };
    render(&template)
}

/// `GET /_partials/resources`: HTMX partial reused by polling.
pub(crate) async fn status_table<H>(State(state): State<ControlState<H>>) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let cards = collect_cards(&state).await;
    let template = StatusTableTemplate { resources: &cards };
    render(&template)
}

/// `GET /_partials/resources/{name}`: HTMX partial holding the status, the
/// metadata and the buttons of one resource, swapped by polling on the detail
/// page.
pub(crate) async fn resource_state<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    match state.handle.get(&name).await {
        Ok(view) => {
            let card = ResourceCard::from(view);
            render(&ResourceStateTemplate { resource: &card })
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            format!("resource `{name}` not found"),
        )
            .into_response(),
    }
}

/// `GET /resources/{name}`: detail page for a single resource.
pub(crate) async fn resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    match state.handle.get(&name).await {
        Ok(view) => {
            let card = ResourceCard::from(view);
            let template = ResourceTemplate {
                project: &state.project,
                resource: &card,
            };
            render(&template)
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            format!("resource `{name}` not found"),
        )
            .into_response(),
    }
}

async fn collect_cards<H>(state: &ControlState<H>) -> Vec<ResourceCard>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    match state.handle.list().await {
        Ok(views) => views.into_iter().map(ResourceCard::from).collect(),
        Err(err) => {
            tracing::error!(error = %err, "failed to list resources for dashboard");
            Vec::new()
        }
    }
}

fn render<T: Template>(template: &T) -> Response {
    match template.render() {
        Ok(body) => Html(body).into_response(),
        Err(err) => {
            tracing::error!(error = %err, "template render failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "dashboard template render failed",
            )
                .into_response()
        }
    }
}
