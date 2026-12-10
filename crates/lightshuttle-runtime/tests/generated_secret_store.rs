//! The passwords the runtime generates are remembered per `(project, resource)`,
//! in memory for a run and in a private file when the data survives the run
//! (#447). No assertion message ever carries a secret.

use std::fs;
use std::path::Path;

use lightshuttle_manifest::{PostgresConfig, ResourceKind};
use lightshuttle_runtime::{
    FileGeneratedSecretStore, GeneratedPassword, GeneratedSecretStore, InMemoryGeneratedSecretStore,
};

const KNOWN_SECRET: &str = "known-secret-value-0123456789";

fn postgres() -> ResourceKind {
    ResourceKind::Postgres(PostgresConfig::default())
}

fn password_of(kind: &ResourceKind) -> Option<String> {
    match kind {
        ResourceKind::Postgres(config) => config.password.clone(),
        _ => None,
    }
}

/// Pin a fresh postgres kind and return the password it ended up with.
fn pinned(
    store: &dyn GeneratedSecretStore,
    project: &str,
    resource: &str,
    is_data_persistent: bool,
) -> Option<String> {
    let mut kind = postgres();
    store
        .pin(project, resource, &mut kind, is_data_persistent)
        .ok()?;
    password_of(&kind)
}

fn secrets_file(root: &Path, project: &str) -> std::path::PathBuf {
    root.join(".lightshuttle")
        .join(project)
        .join("generated-secrets.json")
}

#[test]
fn in_memory_store_returns_the_same_value_twice() {
    let store = InMemoryGeneratedSecretStore::new();

    let first = pinned(&store, "acme", "db", false);
    let second = pinned(&store, "acme", "db", false);

    assert!(first.is_some(), "a password must be pinned");
    assert!(first == second, "the second ask drew another password");
}

#[test]
fn in_memory_store_keys_by_project_and_resource() {
    let store = InMemoryGeneratedSecretStore::new();

    let acme = pinned(&store, "acme", "db", false);
    let other_project = pinned(&store, "other", "db", false);
    let other_resource = pinned(&store, "acme", "cache", false);

    assert!(acme.is_some() && other_project.is_some() && other_resource.is_some());
    assert!(acme != other_project, "two projects share a password");
    assert!(acme != other_resource, "two resources share a password");
}

#[test]
fn file_store_reuses_the_password_across_two_instances() {
    let root = tempfile::tempdir().expect("temporary directory");

    let first = pinned(
        &FileGeneratedSecretStore::for_project(root.path(), "acme"),
        "acme",
        "db",
        true,
    );
    let second = pinned(
        &FileGeneratedSecretStore::for_project(root.path(), "acme"),
        "acme",
        "db",
        true,
    );

    assert!(first.is_some(), "a password must be pinned");
    assert!(first == second, "a second instance drew another password");
}

#[test]
fn file_store_path_is_under_the_project_state_folder() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");

    assert!(store.path() == secrets_file(root.path(), "acme"));
}

#[test]
fn file_store_does_not_write_when_data_is_not_persistent() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");

    let password = pinned(&store, "acme", "db", false);

    assert!(password.is_some(), "a password must still be pinned");
    assert!(
        !secrets_file(root.path(), "acme").exists(),
        "an ephemeral database left a secret at rest"
    );
}

#[test]
fn file_store_keeps_other_resources_when_updating() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let first_a = pinned(&store, "acme", "a", true);
    let first_b = pinned(&store, "acme", "b", true);

    let reopened = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let second_a = pinned(&reopened, "acme", "a", true);
    let second_b = pinned(&reopened, "acme", "b", true);

    assert!(first_a.is_some() && first_b.is_some());
    assert!(first_a == second_a, "writing `b` lost `a`");
    assert!(first_b == second_b, "`b` was not remembered");
    assert!(first_a != first_b, "two resources share a password");
}

#[test]
fn file_store_write_is_atomic_and_leaves_no_temporary_file() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");

    let password = pinned(&store, "acme", "db", true);

    assert!(password.is_some(), "a password must be pinned");
    let names: Vec<String> = fs::read_dir(root.path().join(".lightshuttle").join("acme"))
        .expect("the project state folder must exist")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        names == vec!["generated-secrets.json".to_owned()],
        "unexpected files left behind: {names:?}"
    );
}

fn write_raw(root: &Path, content: &str) {
    let file = secrets_file(root, "acme");
    fs::create_dir_all(file.parent().expect("parent")).expect("state folder");
    fs::write(file, content).expect("write the file under test");
}

#[test]
fn corrupt_file_is_a_clear_error_without_the_content() {
    let root = tempfile::tempdir().expect("temporary directory");
    let truncated = format!(r#"{{"version":1,"secrets":{{"db":"{KNOWN_SECRET}""#);
    write_raw(root.path(), &truncated);
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let mut kind = postgres();

    let outcome = store.pin("acme", "db", &mut kind, true);

    let error = outcome.expect_err("a corrupt file must be refused");
    assert!(!error.to_string().contains(KNOWN_SECRET));
    assert!(!format!("{error:?}").contains(KNOWN_SECRET));
    assert!(
        password_of(&kind).is_none(),
        "a corrupt file was silently replaced by a new password"
    );
    let on_disk = fs::read_to_string(secrets_file(root.path(), "acme")).expect("file");
    assert!(on_disk == truncated, "the corrupt file was overwritten");
}

#[cfg(unix)]
#[test]
fn unix_file_is_created_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");

    let password = pinned(&store, "acme", "db", true);

    assert!(password.is_some(), "a password must be pinned");
    let file_mode = fs::metadata(secrets_file(root.path(), "acme"))
        .expect("file")
        .permissions()
        .mode()
        & 0o777;
    let folder_mode = fs::metadata(root.path().join(".lightshuttle").join("acme"))
        .expect("folder")
        .permissions()
        .mode()
        & 0o777;
    assert!(file_mode == 0o600, "file mode is {file_mode:o}");
    assert!(folder_mode == 0o700, "folder mode is {folder_mode:o}");
}

#[cfg(unix)]
#[test]
fn unix_group_readable_file_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    assert!(pinned(&store, "acme", "db", true).is_some());
    let file = secrets_file(root.path(), "acme");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("chmod");

    let reopened = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let mut kind = postgres();
    let outcome = reopened.pin("acme", "db", &mut kind, true);

    assert!(
        outcome.is_err(),
        "a group-readable secret file was accepted"
    );
    assert!(password_of(&kind).is_none());
}

#[test]
fn debug_output_never_contains_the_password() {
    let password = GeneratedPassword::new(KNOWN_SECRET.to_owned());
    assert!(!format!("{password:?}").contains(KNOWN_SECRET));

    let root = tempfile::tempdir().expect("temporary directory");
    let file_store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let drawn = pinned(&file_store, "acme", "db", true).expect("a password");
    assert!(!format!("{file_store:?}").contains(&drawn));

    let memory_store = InMemoryGeneratedSecretStore::new();
    let drawn = pinned(&memory_store, "acme", "db", false).expect("a password");
    assert!(!format!("{memory_store:?}").contains(&drawn));
}

#[test]
fn error_messages_never_contain_the_password() {
    let root = tempfile::tempdir().expect("temporary directory");
    write_raw(
        root.path(),
        &format!(r#"{{"version":99,"secrets":{{"db":"{KNOWN_SECRET}"}}}}"#),
    );
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let mut kind = postgres();

    let outcome = store.pin("acme", "db", &mut kind, true);

    let error = outcome.expect_err("an unknown file version must be refused");
    assert!(!error.to_string().contains(KNOWN_SECRET));
    assert!(!format!("{error:?}").contains(KNOWN_SECRET));
}

#[test]
fn erase_resources_forgets_only_the_named_resources() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let _ = pinned(&store, "acme", "db", true).expect("a password");
    let kept = pinned(&store, "acme", "audit", true).expect("a password");

    store.erase_resources(&["db"]).expect("erase succeeds");

    let reopened = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let still_kept = pinned(&reopened, "acme", "audit", true);
    assert!(
        still_kept.as_deref() == Some(kept.as_str()),
        "the kept password changed"
    );
    let stored = fs::read_to_string(secrets_file(root.path(), "acme")).expect("file stays");
    assert!(
        !stored.contains("\"db\""),
        "the erased resource is still stored"
    );
}

#[test]
fn erase_resources_removes_the_file_when_nothing_is_left() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    let _ = pinned(&store, "acme", "db", true).expect("a password");

    store.erase_resources(&["db"]).expect("erase succeeds");

    assert!(!secrets_file(root.path(), "acme").exists());
}

#[test]
fn erase_resources_ignores_an_absent_file_and_unknown_names() {
    let root = tempfile::tempdir().expect("temporary directory");
    let store = FileGeneratedSecretStore::for_project(root.path(), "acme");
    store
        .erase_resources(&["db"])
        .expect("no file is not an error");

    let _ = pinned(&store, "acme", "db", true).expect("a password");
    store
        .erase_resources(&["ghost"])
        .expect("unknown name is not an error");

    assert!(secrets_file(root.path(), "acme").exists());
}
