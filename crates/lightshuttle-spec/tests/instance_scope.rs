//! Behaviour of `InstanceScope`: the single source of runtime names, labels,
//! ownership and state paths for one instance of a stack.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lightshuttle_spec::{
    InstanceKey, InstanceScope, LABEL_INSTANCE, LABEL_PROJECT, LABEL_RESOURCE, LABEL_STACK,
    LABEL_WORKTREE, MANAGED_VOLUME_PREFIX,
};

fn primary() -> InstanceScope {
    InstanceScope::primary("shop")
}

fn fork() -> InstanceScope {
    fork_of("shop", "k")
}

fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("valid key");
    InstanceScope::keyed(project, key, PathBuf::from("/w"))
}

fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

#[test]
fn the_primary_names_are_the_historical_ones() {
    let scope = primary();
    assert_eq!(scope.project(), "shop");
    assert!(scope.is_primary());
    assert!(!scope.remaps_host_ports());
    assert_eq!(scope.effective_name(), "shop");
    assert_eq!(scope.container_name("api"), "shop_api");
    assert_eq!(scope.image_tag("api"), "lightshuttle/shop_api:dev");
    assert_eq!(scope.managed_volume_name("db"), "lightshuttle.shop.db.data");
    assert_eq!(scope.named_volume_name("cache"), "cache");
    assert_eq!(
        scope.state_directory(Path::new("/r")),
        PathBuf::from("/r/.lightshuttle/shop")
    );
}

#[test]
fn the_primary_labels_are_exactly_the_historical_ones() {
    let scope = primary();
    assert_eq!(scope.labels(), labels(&[(LABEL_PROJECT, "shop")]));
    assert_eq!(
        scope.resource_labels("api"),
        labels(&[(LABEL_PROJECT, "shop"), (LABEL_RESOURCE, "api")])
    );
}

#[test]
fn a_fork_names_carry_the_key() {
    let scope = fork();
    assert_eq!(scope.project(), "shop");
    assert!(!scope.is_primary());
    assert!(scope.remaps_host_ports());
    assert_eq!(scope.effective_name(), "shop.k");
    assert_eq!(scope.container_name("api"), "shop.k_api");
    assert_eq!(scope.image_tag("api"), "lightshuttle/shop.k_api:dev");
    assert_eq!(
        scope.managed_volume_name("db"),
        "lightshuttle.shop.k.db.data"
    );
    assert_eq!(
        scope.named_volume_name("cache"),
        "lightshuttle-vol.shop.k.cache"
    );
    assert_eq!(
        scope.state_directory(Path::new("/r")),
        PathBuf::from("/r/.lightshuttle/shop.k")
    );
}

#[test]
fn a_fork_labels_name_its_stack_key_and_worktree() {
    let scope = fork();
    let expected = [
        (LABEL_PROJECT, "shop.k"),
        (LABEL_STACK, "shop"),
        (LABEL_INSTANCE, "k"),
        (LABEL_WORKTREE, "/w"),
    ];
    assert_eq!(scope.labels(), labels(&expected));
    let mut with_resource = labels(&expected);
    with_resource.insert(LABEL_RESOURCE.to_string(), "api".to_string());
    assert_eq!(scope.resource_labels("api"), with_resource);
}

#[test]
fn the_primary_owns_what_a_0_6_1_release_created() {
    let scope = primary();
    assert!(scope.owns(&labels(&[(LABEL_PROJECT, "shop")])));
    assert!(scope.owns(&labels(&[(LABEL_PROJECT, "shop"), (LABEL_RESOURCE, "x")])));
}

#[test]
fn the_primary_does_not_own_a_fork() {
    let fork_labels = labels(&[
        (LABEL_PROJECT, "shop.k"),
        (LABEL_STACK, "shop"),
        (LABEL_INSTANCE, "k"),
    ]);
    assert!(!primary().owns(&fork_labels));
    assert!(fork().owns(&fork_labels));
}

#[test]
fn a_fork_does_not_own_the_primary() {
    assert!(!fork().owns(&labels(&[(LABEL_PROJECT, "shop")])));
}

#[test]
fn nobody_owns_a_foreign_or_unlabelled_object() {
    for scope in [primary(), fork()] {
        assert!(!scope.owns(&labels(&[(LABEL_PROJECT, "shop--k")])));
        assert!(!scope.owns(&HashMap::new()));
    }
}

#[test]
fn no_project_can_spell_a_fork_effective_name() {
    let fork_names =
        ["k", "feat-abc123", "a", "x-1"].map(|key| fork_of("shop", key).effective_name());
    for project in ["shop", "shop--k", "shop_k", "shop-k"] {
        let name = InstanceScope::primary(project).effective_name();
        assert!(
            !fork_names.contains(&name),
            "{name} collides with a fork of shop"
        );
    }
}

#[test]
fn a_named_volume_of_a_fork_never_starts_like_a_managed_volume() {
    for volume in ["cache", "data", "lightshuttle.x", "shop.k.db.data"] {
        assert!(
            !fork()
                .named_volume_name(volume)
                .starts_with(MANAGED_VOLUME_PREFIX),
            "{volume} must not look managed"
        );
    }
}

#[test]
fn a_scope_is_read_back_from_its_labels() {
    for scope in [primary(), fork()] {
        assert_eq!(
            InstanceScope::from_labels(&scope.resource_labels("api")),
            Some(scope)
        );
    }
}

#[test]
fn labels_that_describe_no_instance_give_no_scope() {
    assert_eq!(InstanceScope::from_labels(&HashMap::new()), None);
    for missing in [LABEL_PROJECT, LABEL_STACK, LABEL_INSTANCE, LABEL_WORKTREE] {
        let mut incomplete = fork().labels();
        incomplete.remove(missing);
        assert_eq!(
            InstanceScope::from_labels(&incomplete),
            None,
            "without {missing}"
        );
    }
    for (label, value) in [(LABEL_INSTANCE, "Not A Key"), (LABEL_PROJECT, "shop.other")] {
        let mut wrong = fork().labels();
        wrong.insert(label.to_string(), value.to_string());
        assert_eq!(
            InstanceScope::from_labels(&wrong),
            None,
            "{label} set to {value}"
        );
    }
}

#[test]
fn a_key_used_from_another_worktree_is_told_apart() {
    let key = InstanceKey::parse("k").expect("valid key");
    let elsewhere = InstanceScope::keyed("shop", key, PathBuf::from("/other"));

    assert_eq!(
        elsewhere.other_worktree(&fork().labels()),
        Some(Path::new("/w"))
    );
    assert_eq!(fork().other_worktree(&fork().labels()), None);
    // Not the same instance at all: nothing to tell apart.
    assert_eq!(elsewhere.other_worktree(&primary().labels()), None);
    assert_eq!(primary().other_worktree(&primary().labels()), None);
}
