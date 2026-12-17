//! Unit tests for `LifecyclePlan`: topological sort, cycle detection,
//! dependent lookup. No runtime required.

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{LifecycleError, LifecycleManager, LifecyclePlan};

const TWO_TIER: &str = r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
  api:
    container:
      image: alpine
      depends_on: [db]
";

#[test]
fn builds_in_topological_order() {
    let manifest = Manifest::parse(TWO_TIER).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    let order: Vec<&str> = plan.nodes().iter().map(|n| n.name.as_str()).collect();
    let db_idx = order.iter().position(|n| *n == "db").expect("db present");
    let api_idx = order.iter().position(|n| *n == "api").expect("api present");
    assert!(db_idx < api_idx, "db must come before api, got {order:?}");
}

const IMPLICIT_DEP: &str = r#"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
  web:
    container:
      image: alpine
      env:
        DATABASE_URL: "${resources.db.url}"
"#;

#[test]
fn derives_implicit_dependency_from_interpolation() {
    let manifest = Manifest::parse(IMPLICIT_DEP).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    // `web` interpolates `${resources.db.url}` with no explicit depends_on,
    // so `db` must still be started first.
    let order: Vec<&str> = plan.nodes().iter().map(|n| n.name.as_str()).collect();
    let db_idx = order.iter().position(|n| *n == "db").expect("db present");
    let web_idx = order.iter().position(|n| *n == "web").expect("web present");
    assert!(
        db_idx < web_idx,
        "db must start before web that interpolates it, got {order:?}"
    );

    // The implicit dependency must be materialised on the node itself.
    let web = plan
        .nodes()
        .iter()
        .find(|n| n.name == "web")
        .expect("web node present");
    assert!(
        web.depends_on.iter().any(|d| d == "db"),
        "web should implicitly depend on db, got {:?}",
        web.depends_on
    );

    // And the reverse edge must be visible for teardown ordering.
    assert_eq!(plan.dependents_of("db"), vec!["web"]);
}

#[test]
fn lookup_dependents_of_a_resource() {
    let manifest = Manifest::parse(TWO_TIER).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).unwrap();

    assert_eq!(plan.dependents_of("db"), vec!["api"]);
    assert!(plan.dependents_of("api").is_empty());
    assert!(plan.dependents_of("unknown").is_empty());
}

#[test]
fn detects_a_cycle() {
    let manifest = Manifest::parse(
        r"
project:
  name: app
resources:
  a:
    container:
      image: alpine
      depends_on: [b]
  b:
    container:
      image: alpine
      depends_on: [a]
",
    );
    // Manifest::parse already rejects cycles in v0; if it ever stops
    // doing so the plan builder must catch them.
    assert!(manifest.is_err(), "manifest parser should reject cycles");
}

#[tokio::test]
async fn surfaces_spec_build_errors_at_start() {
    // Manifest with an invalid port string that survives manifest
    // validation. The plan no longer lowers resources, so it builds
    // successfully; the invalid port surfaces when the resource is
    // started, after interpolation (#276).
    let manifest = Manifest::parse(
        r#"
project:
  name: app
resources:
  api:
    container:
      image: alpine
      ports: ["not-a-port"]
"#,
    )
    .expect("manifest parses (port is a string)");

    let plan =
        LifecyclePlan::from_manifest(&manifest).expect("plan builds without lowering resources");
    let (manager, _events) = LifecycleManager::new(plan, MockRuntime::new());

    let err = manager
        .start_all()
        .await
        .expect_err("start must fail on the invalid port spec");
    assert!(matches!(err, LifecycleError::Start { .. }), "got: {err:?}");
}

const CHAIN: &str = r"
project:
  name: app
resources:
  base:
    postgres:
      version: '16'
  middle:
    container:
      image: alpine
      depends_on: [base]
  top:
    container:
      image: alpine
      depends_on: [middle]
  side:
    container:
      image: alpine
      depends_on: [base]
";

#[test]
fn dependencies_closure_is_transitive_and_topological() {
    let manifest = Manifest::parse(CHAIN).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    assert_eq!(plan.dependencies_closure("top"), vec!["base", "middle"]);
    assert_eq!(plan.dependencies_closure("middle"), vec!["base"]);
    assert!(plan.dependencies_closure("base").is_empty());
}

#[test]
fn dependents_closure_is_transitive_and_topological() {
    let manifest = Manifest::parse(CHAIN).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    let closure = plan.dependents_closure("base");
    assert_eq!(closure.len(), 3, "got {closure:?}");
    let position = |name: &str| closure.iter().position(|n| *n == name).expect("present");
    assert!(position("middle") < position("top"), "got {closure:?}");
    assert!(closure.contains(&"side"), "got {closure:?}");
    assert_eq!(plan.dependents_closure("middle"), vec!["top"]);
    assert!(plan.dependents_closure("top").is_empty());
}

#[test]
fn closures_exclude_the_resource_itself() {
    let manifest = Manifest::parse(CHAIN).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    for name in ["base", "middle", "top", "side"] {
        assert!(!plan.dependencies_closure(name).contains(&name), "{name}");
        assert!(!plan.dependents_closure(name).contains(&name), "{name}");
    }
}

const ON_DEMAND: &str = r"
project:
  name: app
resources:
  p:
    container:
      image: alpine
      start: manual
  c1:
    container:
      image: alpine
      start: manual
      depends_on: [p]
  c2:
    container:
      image: alpine
      start: manual
      depends_on: [p]
  postgres:
    postgres:
      version: '16'
";

#[test]
fn plan_node_carries_start_mode() {
    use lightshuttle_manifest::StartMode;

    let manifest = Manifest::parse(ON_DEMAND).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    let mode_of = |name: &str| {
        plan.nodes()
            .iter()
            .find(|node| node.name == name)
            .expect("node exists")
            .start_mode
    };
    assert_eq!(mode_of("p"), StartMode::Manual);
    assert_eq!(mode_of("c1"), StartMode::Manual);
    assert_eq!(mode_of("postgres"), StartMode::Automatic);
}

const INDEPENDENT: &str = r"
project:
  name: app
resources:
  zebra:
    container:
      image: alpine
  alpha:
    container:
      image: alpine
  mango:
    container:
      image: alpine
";

#[test]
fn independent_resources_are_planned_in_ascending_name_order() {
    let manifest = Manifest::parse(INDEPENDENT).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    let order: Vec<&str> = plan.nodes().iter().map(|n| n.name.as_str()).collect();
    assert_eq!(order, ["alpha", "mango", "zebra"]);
}

const DEPENDENCY_AND_INDEPENDENT: &str = r"
project:
  name: app
resources:
  zeta:
    container:
      image: alpine
  api:
    container:
      image: alpine
      depends_on: [db]
  db:
    postgres:
      version: '16'
  alpha:
    container:
      image: alpine
";

#[test]
fn newly_ready_dependents_compete_by_name_with_already_ready_resources() {
    let manifest = Manifest::parse(DEPENDENCY_AND_INDEPENDENT).unwrap();
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");

    // Ready at the start: alpha, db, zeta. After `db` is planned, `api`
    // becomes ready and, being smaller than `zeta`, must come before it.
    let order: Vec<&str> = plan.nodes().iter().map(|n| n.name.as_str()).collect();
    assert_eq!(order, ["alpha", "db", "api", "zeta"]);
}

#[test]
fn a_plan_built_in_a_fork_names_every_node_in_it() {
    use lightshuttle_runtime::{InstanceKey, InstanceScope};
    use std::path::PathBuf;

    let manifest = Manifest::parse(TWO_TIER).unwrap();
    let key = InstanceKey::parse("k").expect("valid key");
    let scope = InstanceScope::keyed("app", key, PathBuf::from("/w"));
    let plan = LifecyclePlan::from_manifest_in(&manifest, scope).expect("plan builds");

    assert_eq!(plan.nodes().len(), 2);
    for node in plan.nodes() {
        assert_eq!(node.container_name(), format!("app.k_{}", node.name));
        assert_eq!(node.scope.effective_name(), "app.k");
    }

    let primary = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    for node in primary.nodes() {
        assert_eq!(node.container_name(), format!("app_{}", node.name));
        assert!(node.scope.is_primary());
    }
}
