//! A password the runtime generates must be the one the database was started
//! with, and the one every consumer of that run reads (#395).
//!
//! The generated password used to be drawn each time the resource was lowered:
//! once for the database container, then again for each dependent rendering
//! the database outputs. The dependent was handed a password the database had
//! never seen. These tests drive the real [`LifecycleManager`] and compare the
//! environment of the database with the environment of its dependent, without
//! ever printing the secret.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{LifecycleManager, LifecyclePlan, Operation, StartScope};

const STACK: &str = r#"
project:
  name: acme
resources:
  db:
    postgres:
      version: "16"
  api:
    container:
      image: alpine
      depends_on: [db]
      env:
        DB_PASSWORD: "${resources.db.password}"
        DB_URL: "${resources.db.url}"
"#;

/// The environment of the last start of `resource`.
fn last_environment(runtime: &MockRuntime, resource: &str) -> HashMap<String, String> {
    runtime
        .started_specs()
        .into_iter()
        .rev()
        .find(|spec| spec.resource == resource)
        .unwrap_or_else(|| panic!("`{resource}` was never started"))
        .env
        .clone()
}

fn value(environment: &HashMap<String, String>, key: &str) -> String {
    environment
        .get(key)
        .unwrap_or_else(|| panic!("`{key}` is missing from the environment"))
        .clone()
}

async fn booted() -> (Arc<LifecycleManager<MockRuntime>>, MockRuntime) {
    let manifest = Manifest::parse(STACK).expect("the manifest under test must parse");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("the plan must build");
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("the stack must start");
    tokio::time::sleep(Duration::from_millis(100)).await;
    (Arc::new(manager), observer)
}

#[tokio::test]
async fn dependent_reads_the_password_the_database_was_started_with() {
    let (_manager, runtime) = booted().await;
    let database_password = value(&last_environment(&runtime, "db"), "POSTGRES_PASSWORD");
    let api = last_environment(&runtime, "api");

    assert!(
        value(&api, "DB_PASSWORD") == database_password,
        "the interpolated password differs from the database one"
    );
    assert!(
        value(&api, "LSH_DB_PASSWORD") == database_password,
        "the LSH_DB_PASSWORD variable differs from the database password"
    );
    assert!(
        value(&api, "DB_URL").contains(&database_password),
        "the url does not carry the database password"
    );
}

#[tokio::test]
async fn restarted_dependent_reads_the_password_of_the_new_run() {
    let (manager, runtime) = booted().await;

    let permit = manager
        .try_begin("db", Operation::Stop)
        .expect("the stop is admitted");
    manager
        .run_locked(&permit)
        .await
        .expect("the stop succeeds");
    drop(permit);

    let permit = manager
        .try_begin("db", Operation::Start(StartScope::WithDependents))
        .expect("the start is admitted");
    manager
        .run_locked(&permit)
        .await
        .expect("the start succeeds");
    drop(permit);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let database_password = value(&last_environment(&runtime, "db"), "POSTGRES_PASSWORD");
    let api = last_environment(&runtime, "api");

    assert!(
        value(&api, "DB_PASSWORD") == database_password,
        "the restarted dependent password differs from the new database one"
    );
    assert!(
        value(&api, "LSH_DB_PASSWORD") == database_password,
        "the restarted LSH_DB_PASSWORD differs from the new database password"
    );
}
