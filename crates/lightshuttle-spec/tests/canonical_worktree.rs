//! One worktree yields one key, whichever way its path is written.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use lightshuttle_spec::{BranchRef, CanonicalWorktree, InstanceKey, WorktreePathError};
use tempfile::TempDir;

fn key_of(path: &Path) -> InstanceKey {
    let worktree = CanonicalWorktree::resolve(path).expect("worktree resolves");
    InstanceKey::derive(BranchRef::Named("feat"), &worktree)
}

fn worktree_in(root: &TempDir) -> PathBuf {
    let path = root.path().join("Worktree");
    fs::create_dir(&path).expect("worktree is created");
    path
}

#[cfg(unix)]
#[test]
fn a_worktree_reached_through_a_symlink_keeps_its_key() {
    let root = TempDir::new().expect("temporary directory");
    let worktree = worktree_in(&root);
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&worktree, &link).expect("symlink is created");

    assert_eq!(key_of(&link), key_of(&worktree));
    assert_eq!(key_of(&link.join("")), key_of(&worktree));
}

#[cfg(unix)]
#[test]
fn a_worktree_below_a_symlinked_directory_keeps_its_key() {
    let root = TempDir::new().expect("temporary directory");
    let real = root.path().join("real");
    fs::create_dir_all(real.join("wt")).expect("worktree is created");
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink is created");

    assert_eq!(key_of(&link.join("wt")), key_of(&real.join("wt")));
}

#[test]
fn a_trailing_separator_does_not_change_the_key() {
    let root = TempDir::new().expect("temporary directory");
    let worktree = worktree_in(&root);
    let trailing = worktree.join("");
    assert_ne!(trailing.as_os_str(), worktree.as_os_str());

    assert_eq!(key_of(&trailing), key_of(&worktree));
}

#[test]
fn a_parent_component_does_not_change_the_key() {
    let root = TempDir::new().expect("temporary directory");
    let worktree = worktree_in(&root);
    fs::create_dir(worktree.join("sub")).expect("subdirectory is created");

    assert_eq!(key_of(&worktree.join("sub").join("..")), key_of(&worktree));
}

#[cfg(windows)]
#[test]
fn case_and_the_verbatim_prefix_do_not_change_the_key_on_windows() {
    let root = TempDir::new().expect("temporary directory");
    let worktree = worktree_in(&root);
    let verbatim = worktree.canonicalize().expect("worktree resolves");
    assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
    let uppercase = PathBuf::from(worktree.to_string_lossy().to_uppercase());

    assert_eq!(key_of(&verbatim), key_of(&worktree));
    assert_eq!(key_of(&uppercase), key_of(&worktree));
}

#[test]
fn two_worktrees_keep_two_keys() {
    let root = TempDir::new().expect("temporary directory");
    let first = worktree_in(&root);
    let second = root.path().join("other");
    fs::create_dir(&second).expect("worktree is created");

    assert_ne!(key_of(&first), key_of(&second));
}

#[test]
fn a_missing_path_is_refused_by_name() {
    let root = TempDir::new().expect("temporary directory");
    let missing = root.path().join("missing");

    let error = CanonicalWorktree::resolve(&missing).expect_err("path is missing");
    assert!(matches!(error, WorktreePathError::Unresolved { .. }));
    assert!(
        error.to_string().contains(&missing.display().to_string()),
        "{error}"
    );
    assert!(error.source().is_some());
}

#[test]
fn a_file_is_refused() {
    let root = TempDir::new().expect("temporary directory");
    let file = root.path().join("file");
    fs::write(&file, "").expect("file is written");

    let error = CanonicalWorktree::resolve(&file).expect_err("path is a file");
    assert!(matches!(error, WorktreePathError::NotADirectory { .. }));
}
