//! The state files of an instance sit under `.lightshuttle/<effective name>/`.
//!
//! The primary instance keeps the exact paths of 0.6.1: a project upgraded in
//! place must find its registry, lock and generated passwords where they were.
//! A fork gets a directory of its own, so it never reads or overwrites them.

use std::path::{Path, PathBuf};

use lightshuttle_runtime::{
    FileGeneratedSecretStore, InstanceKey, InstanceScope, ProcessRegistry, SupervisorLock,
};

fn fork_of(project: &str, key: &str) -> InstanceScope {
    let key = InstanceKey::parse(key).expect("the key is valid");
    InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
}

fn state_file(root: &Path, directory: &str, file: &str) -> PathBuf {
    root.join(".lightshuttle").join(directory).join(file)
}

#[test]
fn state_paths_of_the_primary_are_unchanged() {
    let root = tempfile::tempdir().expect("temp root");
    let scope = InstanceScope::primary("shop");

    assert_eq!(
        ProcessRegistry::for_instance(root.path(), &scope).path(),
        state_file(root.path(), "shop", "processes.json")
    );
    assert_eq!(
        FileGeneratedSecretStore::for_instance(root.path(), &scope).path(),
        state_file(root.path(), "shop", "generated-secrets.json")
    );
    let lock = SupervisorLock::acquire(root.path(), &scope).expect("the lock is free");
    assert!(
        state_file(root.path(), "shop", "up.lock").exists(),
        "the lock file sits where 0.6.1 put it"
    );
    drop(lock);
}

#[test]
fn state_paths_of_a_fork_are_under_the_effective_name() {
    let root = tempfile::tempdir().expect("temp root");
    let scope = fork_of("shop", "k");

    assert_eq!(
        ProcessRegistry::for_instance(root.path(), &scope).path(),
        state_file(root.path(), "shop.k", "processes.json")
    );
    assert_eq!(
        FileGeneratedSecretStore::for_instance(root.path(), &scope).path(),
        state_file(root.path(), "shop.k", "generated-secrets.json")
    );
    let lock = SupervisorLock::acquire(root.path(), &scope).expect("the lock is free");
    assert!(state_file(root.path(), "shop.k", "up.lock").exists());
    drop(lock);
}

#[test]
fn a_fork_lock_does_not_block_the_primary() {
    let root = tempfile::tempdir().expect("temp root");

    let fork_lock =
        SupervisorLock::acquire(root.path(), &fork_of("shop", "k")).expect("the fork lock is free");
    let primary_lock = SupervisorLock::acquire(root.path(), &InstanceScope::primary("shop"))
        .expect("the primary is not held by its fork");

    drop((fork_lock, primary_lock));
}
