//! The project network is never created over, nor removed from under, an
//! instance that does not own it.
//!
//! The runtime talks to a scripted daemon double: a loopback HTTP server that
//! answers the network requests (inspect, create, remove) from an in-memory
//! table of networks and their labels. Nothing here needs Docker.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lightshuttle_runtime::{DockerRuntime, InstanceScope, ResourceRuntime};
use lightshuttle_spec::{InstanceKey, LABEL_PROJECT};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Default)]
struct State {
    networks: HashMap<String, HashMap<String, String>>,
    /// What a concurrent start creates, between the inspect that found no
    /// network and the create that finds it taken.
    created_by_a_concurrent_start: Option<(String, HashMap<String, String>)>,
    removals: Vec<String>,
    /// Labels of every network not in the table, whatever its name: a fork
    /// derives a network name this double does not need to know.
    any_network: Option<HashMap<String, String>>,
}

type Shared = Arc<Mutex<State>>;

struct FakeDaemon {
    state: Shared,
    runtime: DockerRuntime,
}

impl FakeDaemon {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the loopback listener binds");
        let address = listener.local_addr().expect("the listener has an address");
        let state: Shared = Arc::default();
        let served = Arc::clone(&state);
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
            state,
            runtime: DockerRuntime::from_client(client),
        }
    }

    fn add(&self, name: &str, project: Option<&str>) {
        self.state
            .lock()
            .expect("the table is not poisoned")
            .networks
            .insert(name.to_owned(), labels_of(project));
    }

    fn every_network_belongs_to(&self, project: &str) {
        self.state
            .lock()
            .expect("the table is not poisoned")
            .any_network = Some(labels_of(Some(project)));
    }

    fn create_concurrently(&self, name: &str, project: Option<&str>) {
        self.state
            .lock()
            .expect("the table is not poisoned")
            .created_by_a_concurrent_start = Some((name.to_owned(), labels_of(project)));
    }

    fn holds(&self, name: &str) -> bool {
        self.state
            .lock()
            .expect("the table is not poisoned")
            .networks
            .contains_key(name)
    }

    fn removals(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("the table is not poisoned")
            .removals
            .clone()
    }
}

fn labels_of(project: Option<&str>) -> HashMap<String, String> {
    project
        .map(|project| HashMap::from([(LABEL_PROJECT.to_owned(), project.to_owned())]))
        .unwrap_or_default()
}

async fn serve(mut stream: TcpStream, state: Shared) {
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
        let length = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while pending.len() < head_end + 4 + length {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(read) => pending.extend_from_slice(&chunk[..read]),
            }
        }
        pending.drain(..head_end + 4 + length);
        let request_line = head.lines().next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let target = parts.next().unwrap_or_default();
        let path = target.split('?').next().unwrap_or_default();
        let name = path
            .split("/networks/")
            .nth(1)
            .unwrap_or_default()
            .to_owned();

        let (status, body) = {
            let mut state = state.lock().expect("the table is not poisoned");
            match (method, name.as_str()) {
                ("POST", "create") => {
                    if let Some((taken, labels)) = state.created_by_a_concurrent_start.take() {
                        state.networks.insert(taken, labels);
                        (409, r#"{"message":"network already exists"}"#.to_owned())
                    } else {
                        (201, r#"{"Id":"created","Warning":""}"#.to_owned())
                    }
                }
                ("GET", name) => match state.networks.get(name).or(state.any_network.as_ref()) {
                    Some(labels) => (
                        200,
                        serde_json::json!({ "Name": name, "Labels": labels }).to_string(),
                    ),
                    None => (404, r#"{"message":"No such network"}"#.to_owned()),
                },
                ("DELETE", name) => {
                    state.removals.push(name.to_owned());
                    match state.networks.remove(name) {
                        Some(_) => (204, String::new()),
                        None if state.any_network.is_some() => (204, String::new()),
                        None => (404, r#"{"message":"No such network"}"#.to_owned()),
                    }
                }
                _ => (404, r#"{"message":"unexpected request"}"#.to_owned()),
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

fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("the key is valid");
    InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
}

#[tokio::test]
async fn teardown_refuses_a_network_of_another_instance() {
    let daemon = FakeDaemon::start().await;
    daemon.every_network_belongs_to("shop");

    let error = daemon
        .runtime
        .teardown_instance_network(&fork_of("shop", "k"))
        .await
        .expect_err("a fork never removes a network the primary owns");

    assert!(
        error.to_string().contains("belongs to project `shop`"),
        "{error}"
    );
    assert!(daemon.removals().is_empty(), "no removal was even sent");
}

#[tokio::test]
async fn teardown_refuses_a_network_nobody_labelled() {
    let daemon = FakeDaemon::start().await;
    daemon.add("lightshuttle-shop", None);

    daemon
        .runtime
        .teardown_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect_err("a network of unknown ownership is left alone");

    assert!(daemon.holds("lightshuttle-shop"));
    assert!(daemon.removals().is_empty());
}

#[tokio::test]
async fn teardown_removes_the_network_it_owns() {
    let daemon = FakeDaemon::start().await;
    daemon.every_network_belongs_to("shop.k");

    daemon
        .runtime
        .teardown_instance_network(&fork_of("shop", "k"))
        .await
        .expect("the fork removes its own network");

    assert_eq!(daemon.removals().len(), 1, "the owned network was removed");
}

#[tokio::test]
async fn teardown_of_an_absent_network_is_ok() {
    let daemon = FakeDaemon::start().await;

    daemon
        .runtime
        .teardown_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect("nothing to remove");
}

#[tokio::test]
async fn a_lost_creation_race_to_a_foreign_network_is_refused() {
    let daemon = FakeDaemon::start().await;
    daemon.create_concurrently("lightshuttle-shop", Some("another"));

    let error = daemon
        .runtime
        .ensure_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect_err("the network that won the race is not ours");

    assert!(error.to_string().contains("another"), "{error}");
}

#[tokio::test]
async fn a_lost_creation_race_to_an_unlabelled_network_is_refused() {
    let daemon = FakeDaemon::start().await;
    daemon.create_concurrently("lightshuttle-shop", None);

    daemon
        .runtime
        .ensure_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect_err("a network of unknown ownership is not shared");
}

#[tokio::test]
async fn a_lost_creation_race_to_our_own_network_is_fine() {
    let daemon = FakeDaemon::start().await;
    daemon.create_concurrently("lightshuttle-shop", Some("shop"));

    daemon
        .runtime
        .ensure_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect("a concurrent start of the same instance created it");
}

#[tokio::test]
async fn a_created_network_is_accepted() {
    let daemon = FakeDaemon::start().await;

    daemon
        .runtime
        .ensure_instance_network(&InstanceScope::primary("shop"))
        .await
        .expect("the network is created");
}
