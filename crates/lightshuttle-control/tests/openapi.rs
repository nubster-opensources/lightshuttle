//! The generated `OpenAPI` document must mirror the router and the wire types.

use std::collections::BTreeSet;
use std::time::SystemTime;

use lightshuttle_control::openapi;
use lightshuttle_runtime::{ResourceStatus, ResourceView};
use serde_json::Value;

/// Every path the control plane serves as an API, in `OpenAPI` syntax.
const EXPECTED_PATHS: [&str; 10] = [
    "/healthz",
    "/metrics",
    "/api/resources",
    "/api/resources/{name}",
    "/api/resources/{name}/restart",
    "/api/resources/{name}/start",
    "/api/resources/{name}/stop",
    "/api/shutdown",
    "/ws/logs/{name}",
    "/ws/events",
];

fn document() -> Value {
    serde_json::to_value(openapi()).expect("the OpenAPI document serialises to JSON")
}

fn operation<'a>(document: &'a Value, path: &str, method: &str) -> Option<&'a Value> {
    document.get("paths")?.get(path)?.get(method)
}

#[test]
fn document_lists_exactly_the_router_paths() {
    let document = document();
    let actual: BTreeSet<String> = document
        .get("paths")
        .and_then(Value::as_object)
        .map(|paths| paths.keys().cloned().collect())
        .unwrap_or_default();
    let expected: BTreeSet<String> = EXPECTED_PATHS
        .iter()
        .map(|path| (*path).to_owned())
        .collect();

    assert_eq!(
        actual, expected,
        "the OpenAPI paths must match the router, no more and no fewer"
    );
}

#[test]
fn document_declares_the_http_method_of_every_path() {
    let document = document();
    let expected_methods = [
        ("/healthz", "get"),
        ("/metrics", "get"),
        ("/api/resources", "get"),
        ("/api/resources/{name}", "get"),
        ("/api/resources/{name}/restart", "post"),
        ("/api/resources/{name}/start", "post"),
        ("/api/resources/{name}/stop", "post"),
        ("/api/shutdown", "post"),
        ("/ws/logs/{name}", "get"),
        ("/ws/events", "get"),
    ];

    for (path, method) in expected_methods {
        assert!(
            operation(&document, path, method).is_some(),
            "{path} must declare a {method} operation"
        );
    }
}

#[test]
fn named_resource_operations_declare_not_found() {
    let document = document();
    let operations = [
        ("/api/resources/{name}", "get"),
        ("/api/resources/{name}/restart", "post"),
        ("/api/resources/{name}/start", "post"),
        ("/api/resources/{name}/stop", "post"),
    ];

    for (path, method) in operations {
        let declares_not_found = operation(&document, path, method)
            .and_then(|operation| operation.get("responses"))
            .and_then(|responses| responses.get("404"))
            .is_some();
        assert!(
            declares_not_found,
            "{method} {path} must declare a 404 response"
        );
    }
}

#[test]
fn every_operation_requires_the_access_token() {
    let document = document();

    assert_eq!(
        document.pointer("/components/securitySchemes/access_token/scheme"),
        Some(&Value::from("bearer"))
    );
    assert!(
        document.pointer("/security/0/access_token").is_some(),
        "the scheme must apply to the whole document"
    );
    let operations = document["paths"]
        .as_object()
        .expect("paths")
        .iter()
        .flat_map(|(path, methods)| {
            methods
                .as_object()
                .expect("methods")
                .values()
                .map(move |operation| (path, operation))
        });
    for (path, operation) in operations {
        assert!(
            operation.pointer("/responses/401").is_some(),
            "{path} must declare a 401 response"
        );
    }
}

#[test]
fn lifecycle_operations_declare_conflict() {
    let document = document();
    let operations = [
        "/api/resources/{name}/restart",
        "/api/resources/{name}/start",
        "/api/resources/{name}/stop",
    ];

    for path in operations {
        let declares_conflict = operation(&document, path, "post")
            .and_then(|operation| operation.get("responses"))
            .and_then(|responses| responses.get("409"))
            .is_some();
        assert!(
            declares_conflict,
            "post {path} must declare a 409 response: admission refuses an overlapping \
             operation or a status that does not allow it"
        );
    }
}

#[test]
fn resource_view_schema_lists_every_serialised_field() {
    let mut view = ResourceView::new(
        "database".to_owned(),
        "postgres".to_owned(),
        ResourceStatus::Running,
    );
    view.started_at = Some(SystemTime::UNIX_EPOCH);
    view.last_error = Some("boom".to_owned());
    view.exit_code = Some(1);
    let serialised = serde_json::to_value(&view).expect("a resource view serialises to JSON");
    let serialised_keys: BTreeSet<String> = serialised
        .as_object()
        .expect("a resource view serialises to a JSON object")
        .keys()
        .cloned()
        .collect();

    let document = document();
    let schema_keys: BTreeSet<String> = document
        .pointer("/components/schemas/ResourceView/properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default();

    let missing: Vec<&String> = serialised_keys.difference(&schema_keys).collect();
    assert!(
        missing.is_empty(),
        "the ResourceView schema is missing serialised fields: {missing:?}"
    );
}

#[test]
fn resource_view_schema_omits_skipped_fields() {
    let document = document();
    let properties = document
        .pointer("/components/schemas/ResourceView/properties")
        .and_then(Value::as_object);

    assert!(
        properties.is_some(),
        "the ResourceView schema must exist in the document components"
    );
    assert!(
        properties.is_some_and(|properties| !properties.contains_key("has_startable_dependents")),
        "has_startable_dependents is serde(skip) and must not appear in the schema"
    );
}
