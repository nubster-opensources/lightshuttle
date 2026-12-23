//! The block `lightshuttle up` prints once every resource is ready: where
//! each published address can be reached.

use std::fmt::Write as _;
use std::io::Write;

use lightshuttle_runtime::{LifecycleEvent, LifecycleHandle, ResourceView};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;

/// Renders the `Resources ready:` table, or `None` when no resource has an
/// address.
///
/// One line per address, the name column padded to the longest name, then
/// the link, or `host:port` when there is none. A resource publishing
/// several ports repeats its name; one publishing none does not appear.
pub(super) fn render_ready_addresses(views: &[ResourceView]) -> Option<String> {
    let width = views
        .iter()
        .filter(|view| !view.addresses.is_empty())
        .map(|view| view.name.chars().count())
        .max()?;

    let mut rendered = String::from("Resources ready:\n");
    for view in views {
        for address in &view.addresses {
            let target = address
                .url
                .clone()
                .unwrap_or_else(|| format!("{}:{}", address.host, address.port));
            let _ = writeln!(rendered, "  {:<width$}  {target}", view.name);
        }
    }
    Some(rendered)
}

/// Waits for the first [`LifecycleEvent::StackStarted`], writes the
/// addresses table once, then returns. Whether the stack started.
///
/// The caller subscribes to the events before the stack starts, so the event
/// cannot be missed. The task ends without writing anything when the event
/// channel closes first.
pub(super) async fn announce_when_ready<H, W>(
    mut events: broadcast::Receiver<LifecycleEvent>,
    handle: &H,
    out: &mut W,
) -> bool
where
    H: LifecycleHandle,
    W: Write + Send,
{
    loop {
        match events.recv().await {
            Ok(LifecycleEvent::StackStarted) => break,
            Err(RecvError::Closed) => return false,
            Ok(_) | Err(RecvError::Lagged(_)) => {}
        }
    }

    let views = match handle.list().await {
        Ok(views) => views,
        Err(error) => {
            warn!(%error, "could not list the resources to announce their addresses");
            return true;
        }
    };
    if let Some(table) = render_ready_addresses(&views)
        && let Err(error) = out.write_all(table.as_bytes()).and_then(|()| out.flush())
    {
        warn!(%error, "could not write the addresses of the resources");
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lightshuttle_manifest::Manifest;
    use lightshuttle_runtime::testkit::MockRuntime;
    use lightshuttle_runtime::{
        LifecycleManager, LifecyclePlan, ManagerHandle, PublishedAddress, ResourceStatus,
    };

    use super::*;

    fn view(name: &str, addresses: Vec<PublishedAddress>) -> ResourceView {
        let mut view = ResourceView::new(
            name.to_owned(),
            "container".to_owned(),
            ResourceStatus::Running,
        );
        view.addresses = addresses;
        view
    }

    fn address(host: &str, port: u16, url: Option<&str>) -> PublishedAddress {
        PublishedAddress {
            host: host.to_owned(),
            port,
            url: url.map(str::to_owned),
        }
    }

    #[test]
    fn a_table_has_one_aligned_line_per_address_and_repeats_the_name() {
        let views = vec![
            view(
                "web",
                vec![
                    address("localhost", 8080, Some("http://localhost:8080/")),
                    address("localhost", 8443, Some("https://localhost:8443/")),
                ],
            ),
            view("idle", Vec::new()),
            view("db", vec![address("localhost", 5432, None)]),
        ];

        let rendered = render_ready_addresses(&views).expect("a block is rendered");

        assert_eq!(
            rendered,
            "Resources ready:\n  web  http://localhost:8080/\n  web  https://localhost:8443/\n  db   localhost:5432\n"
        );
    }

    #[test]
    fn the_name_column_follows_the_longest_name_that_has_an_address() {
        let views = vec![
            view(
                "api",
                vec![address("localhost", 1, Some("http://localhost:1/"))],
            ),
            view("a-name-without-port-is-ignored", Vec::new()),
            view("worker", vec![address("10.0.0.2", 2, None)]),
        ];

        let rendered = render_ready_addresses(&views).expect("a block is rendered");

        assert_eq!(
            rendered,
            "Resources ready:\n  api     http://localhost:1/\n  worker  10.0.0.2:2\n"
        );
    }

    #[test]
    fn no_address_means_no_block() {
        assert_eq!(render_ready_addresses(&[]), None);
        assert_eq!(render_ready_addresses(&[view("idle", Vec::new())]), None);
    }

    fn handle_of(yaml: &str) -> ManagerHandle<MockRuntime> {
        let manifest = Manifest::parse(yaml).expect("manifest parses");
        let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
        let (manager, _events) = LifecycleManager::new(plan, MockRuntime::new());
        ManagerHandle::new(Arc::new(manager))
    }

    const STACK: &str = "project:\n  name: app\nresources:\n  web:\n    container:\n      image: alpine\n      ports: ['8080:80']\n";

    #[tokio::test]
    async fn the_table_is_written_once_on_stack_started() {
        let handle = handle_of(STACK);
        let events = handle.subscribe_events();
        handle.manager().start_all().await.expect("start_all");
        let (sender, receiver) = broadcast::channel(8);
        drop(events);
        sender.send(LifecycleEvent::StackStarted).expect("send");
        sender.send(LifecycleEvent::StackStarted).expect("send");
        let mut out: Vec<u8> = Vec::new();

        announce_when_ready(receiver, &handle, &mut out).await;

        let text = String::from_utf8(out).expect("utf-8");
        assert_eq!(text.matches("Resources ready:").count(), 1, "got {text}");
        assert!(text.contains("http://localhost:8080/"), "got {text}");
    }

    #[tokio::test]
    async fn nothing_is_written_before_the_stack_is_started() {
        let handle = handle_of(STACK);
        let (sender, receiver) = broadcast::channel(8);
        sender
            .send(LifecycleEvent::ResourceHealthy {
                name: "web".to_owned(),
            })
            .expect("send");
        drop(sender);
        let mut out: Vec<u8> = Vec::new();

        announce_when_ready(receiver, &handle, &mut out).await;

        assert!(out.is_empty(), "got {:?}", String::from_utf8_lossy(&out));
    }

    #[tokio::test]
    async fn a_stack_without_address_writes_nothing() {
        let handle = handle_of(
            "project:\n  name: app\nresources:\n  web:\n    container:\n      image: alpine\n",
        );
        handle.manager().start_all().await.expect("start_all");
        let (sender, receiver) = broadcast::channel(8);
        sender.send(LifecycleEvent::StackStarted).expect("send");
        let mut out: Vec<u8> = Vec::new();

        announce_when_ready(receiver, &handle, &mut out).await;

        assert!(out.is_empty());
    }
}
