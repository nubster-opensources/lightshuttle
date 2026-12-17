//! `ResourceRuntime::remove` never deletes a container another instance owns.
//!
//! The runtime talks to a scripted daemon double: a loopback HTTP server that
//! answers the two requests `remove` makes (inspect by name, delete by id)
//! from an in-memory table of containers, ids and labels. Nothing here needs
//! Docker, and the table shows what is still there after each call.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lightshuttle_runtime::{DockerRuntime, InstanceScope, ResourceRuntime, RuntimeError};
use lightshuttle_spec::{InstanceKey, LABEL_PROJECT};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
struct Entry {
    id: String,
    labels: HashMap<String, String>,
}

#[derive(Default)]
struct State {
    containers: HashMap<String, Entry>,
    /// Replaces the container of this name right after it has been inspected.
    swap_after_inspect: Option<(String, Entry)>,
}

type Containers = Arc<Mutex<State>>;

/// A daemon double holding named containers with labels.
struct FakeDaemon {
    containers: Containers,
    runtime: DockerRuntime,
}

impl FakeDaemon {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the loopback listener binds");
        let address = listener.local_addr().expect("the listener has an address");
        let containers: Containers = Arc::default();
        let served = Arc::clone(&containers);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&served)));
            }
        });
        let client = bollard::Docker::connect_with_http(
            &format!("http://{address}"),
            5,
            bollard::API_DEFAULT_VERSION,
        )
        .expect("the client targets the double");
        Self {
            containers,
            runtime: DockerRuntime::from_client(client),
        }
    }

    fn add(&self, name: &str, labels: &[(&str, &str)]) {
        let labels = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        self.containers
            .lock()
            .expect("the table is not poisoned")
            .containers
            .insert(
                name.to_owned(),
                Entry {
                    id: format!("id-of-{name}"),
                    labels,
                },
            );
    }

    /// Adds a container the daemon reports without any id.
    fn add_without_id(&self, name: &str, labels: &[(&str, &str)]) {
        self.add(name, labels);
        self.containers
            .lock()
            .expect("the table is not poisoned")
            .containers
            .entry(name.to_owned())
            .and_modify(|entry| entry.id.clear());
    }

    /// Once `name` has been inspected, another instance removes it and
    /// recreates it (new id) with `project` as its owner.
    fn recreate_after_inspect(&self, name: &str, project: &str) {
        let labels = HashMap::from([(LABEL_PROJECT.to_owned(), project.to_owned())]);
        self.containers
            .lock()
            .expect("the table is not poisoned")
            .swap_after_inspect = Some((
            name.to_owned(),
            Entry {
                id: format!("recreated-{name}"),
                labels,
            },
        ));
    }

    fn holds(&self, name: &str) -> bool {
        self.containers
            .lock()
            .expect("the table is not poisoned")
            .containers
            .contains_key(name)
    }
}

/// Serves HTTP/1.1 requests on one connection until the client hangs up.
async fn serve(mut stream: TcpStream, containers: Containers) {
    let mut pending = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let Some(head_end) = find_head_end(&pending) else {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(read) => {
                    pending.extend_from_slice(&chunk[..read]);
                    continue;
                }
            }
        };
        let head = String::from_utf8_lossy(&pending[..head_end]).into_owned();
        pending.drain(..head_end + 4);
        let request_line = head.lines().next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let target = parts.next().unwrap_or_default();
        let path = target.split('?').next().unwrap_or_default();
        let name = path
            .split("/containers/")
            .nth(1)
            .map(|rest| rest.trim_end_matches("/json"))
            .unwrap_or_default()
            .to_owned();

        let (status, body) = {
            let mut state = containers.lock().expect("the table is not poisoned");
            let found = state
                .containers
                .iter()
                .find(|(table_name, entry)| **table_name == name || entry.id == name)
                .map(|(table_name, entry)| (table_name.clone(), entry.clone()));
            match (method, found) {
                ("GET", Some((table_name, entry))) => {
                    let body = inspect_body(&table_name, &entry);
                    if let Some((swapped, replacement)) = state.swap_after_inspect.take() {
                        state.containers.insert(swapped, replacement);
                    }
                    (200, body)
                }
                ("DELETE", Some((table_name, _))) => {
                    state.containers.remove(&table_name);
                    (204, String::new())
                }
                _ => (404, r#"{"message":"No such container"}"#.to_owned()),
            }
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn inspect_body(name: &str, entry: &Entry) -> String {
    let mut body = serde_json::json!({
        "Name": format!("/{name}"),
        "Config": { "Labels": entry.labels },
    });
    if !entry.id.is_empty() {
        body["Id"] = serde_json::Value::String(entry.id.clone());
    }
    body.to_string()
}

fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("the key is valid");
    InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
}

#[tokio::test]
async fn remove_refuses_a_container_of_another_instance() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop_db", &[(LABEL_PROJECT, "shop")]);

    let error = daemon
        .runtime
        .remove("shop_db", &fork_of("shop", "k"))
        .await
        .expect_err("a fork must not remove a container of the primary");

    assert!(
        matches!(
            &error,
            RuntimeError::NotOwned { name, owner } if name == "shop_db" && owner == "shop"
        ),
        "got {error:?}"
    );
    assert!(daemon.holds("shop_db"), "the container must be left alone");
}

#[tokio::test]
async fn remove_refuses_a_fork_container_from_the_primary() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop.k_db", &[(LABEL_PROJECT, "shop.k")]);

    let error = daemon
        .runtime
        .remove("shop.k_db", &InstanceScope::primary("shop"))
        .await
        .expect_err("the primary must not remove a container of a fork");

    assert!(
        matches!(&error, RuntimeError::NotOwned { owner, .. } if owner == "shop.k"),
        "got {error:?}"
    );
    assert!(daemon.holds("shop.k_db"));
}

/// `a_b` with resource `c` and `a` with resource `b_c` both name their
/// container `a_b_c`; the label is what tells them apart.
#[tokio::test]
async fn remove_refuses_the_underscore_collision() {
    let daemon = FakeDaemon::start().await;
    let owner = InstanceScope::primary("a_b");
    let intruder = InstanceScope::primary("a");
    assert_eq!(owner.container_name("c"), intruder.container_name("b_c"));
    daemon.add("a_b_c", &[(LABEL_PROJECT, "a_b")]);

    let error = daemon
        .runtime
        .remove("a_b_c", &intruder)
        .await
        .expect_err("the colliding project must be refused");

    assert!(
        matches!(&error, RuntimeError::NotOwned { owner, .. } if owner == "a_b"),
        "got {error:?}"
    );
    assert!(daemon.holds("a_b_c"));
}

#[tokio::test]
async fn remove_refuses_a_container_without_an_owner() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop_db", &[]);

    let result = daemon
        .runtime
        .remove("shop_db", &InstanceScope::primary("shop"))
        .await;

    assert!(
        matches!(result, Err(RuntimeError::NotOwned { .. })),
        "got {result:?}"
    );
    assert!(daemon.holds("shop_db"));
}

#[tokio::test]
async fn remove_of_an_absent_container_is_ok() {
    let daemon = FakeDaemon::start().await;

    daemon
        .runtime
        .remove("shop_db", &InstanceScope::primary("shop"))
        .await
        .expect("removing what is not there is a no-op");
}

#[tokio::test]
async fn remove_of_an_owned_container_removes_it() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop_db", &[(LABEL_PROJECT, "shop")]);
    daemon.add("shop.k_db", &[(LABEL_PROJECT, "shop.k")]);

    daemon
        .runtime
        .remove("shop_db", &InstanceScope::primary("shop"))
        .await
        .expect("the primary removes its own container");
    daemon
        .runtime
        .remove("shop.k_db", &fork_of("shop", "k"))
        .await
        .expect("a fork removes its own container");

    assert!(!daemon.holds("shop_db"));
    assert!(!daemon.holds("shop.k_db"));
}

#[tokio::test]
async fn the_refusal_names_the_container_and_its_owner() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop_db", &[(LABEL_PROJECT, "shop")]);

    let error = daemon
        .runtime
        .remove("shop_db", &fork_of("shop", "k"))
        .await
        .expect_err("refused");

    assert_eq!(
        error.to_string(),
        "container `shop_db` belongs to `shop`; stop that instance or pick another key with `--instance`"
    );
}

#[tokio::test]
async fn remove_deletes_the_inspected_container_not_a_recreated_one() {
    let daemon = FakeDaemon::start().await;
    daemon.add("shop_db", &[(LABEL_PROJECT, "shop")]);
    daemon.recreate_after_inspect("shop_db", "other");

    daemon
        .runtime
        .remove("shop_db", &InstanceScope::primary("shop"))
        .await
        .expect("the inspected container is gone: the delete by its id finds nothing");

    assert!(
        daemon.holds("shop_db"),
        "the container recreated by another instance must survive"
    );
}

#[tokio::test]
async fn remove_fails_closed_when_the_inspected_container_has_no_id() {
    let daemon = FakeDaemon::start().await;
    daemon.add_without_id("shop_db", &[(LABEL_PROJECT, "shop")]);

    let error = daemon
        .runtime
        .remove("shop_db", &InstanceScope::primary("shop"))
        .await
        .expect_err("no id means nothing safe to delete by");

    assert!(
        matches!(error, RuntimeError::Remove { ref name, .. } if name == "shop_db"),
        "got {error:?}"
    );
    assert!(
        daemon.holds("shop_db"),
        "the container must not be deleted by its name"
    );
}
