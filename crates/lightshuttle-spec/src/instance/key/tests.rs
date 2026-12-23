//! Derivation of a key from a branch and a resolved worktree.

use super::super::worktree::CanonicalWorktree;
use super::{BranchRef, InstanceKey, MAX_INSTANCE_KEY_LENGTH};

fn derive(branch: BranchRef<'_>, worktree: &str) -> InstanceKey {
    InstanceKey::derive(branch, &CanonicalWorktree::assume_resolved(worktree))
}

fn assert_slug_dash_hash(key: &InstanceKey, slug: &str) {
    let text = key.as_str();
    let prefix = format!("{slug}-");
    assert!(
        text.starts_with(&prefix),
        "{text} should start with {prefix}"
    );
    let hash = &text[prefix.len()..];
    assert_eq!(hash.len(), 6, "{text} should end with six characters");
    assert!(
        hash.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "{text} should end with six lowercase hex characters"
    );
}

#[test]
fn derive_is_slug_dash_six_hex() {
    let key = derive(BranchRef::Named("feature/Login Flow"), "/w/a");
    assert_slug_dash_hash(&key, "feature-login-flow");
}

#[test]
fn derive_detached_uses_the_detached_slug() {
    let key = derive(BranchRef::Detached, "/w/a");
    assert_slug_dash_hash(&key, "detached");
}

#[test]
fn derive_outside_git_uses_the_directory_name() {
    let key = derive(
        BranchRef::NoRepository {
            directory_name: "My Shop",
        },
        "/w/a",
    );
    assert_slug_dash_hash(&key, "my-shop");
}

#[test]
fn derive_falls_back_to_worktree_when_the_slug_is_empty() {
    for branch in ["///", "-", ""] {
        let key = derive(BranchRef::Named(branch), "/w/a");
        assert_slug_dash_hash(&key, "worktree");
    }
}

#[test]
fn derive_drops_non_ascii() {
    let key = derive(BranchRef::Named("été"), "/w/a");
    assert_slug_dash_hash(&key, "t");
}

#[test]
fn derive_collapses_consecutive_separators() {
    let key = derive(BranchRef::Named("a//__--b"), "/w/a");
    assert_slug_dash_hash(&key, "a-b");
}

#[test]
fn derive_truncates_the_slug_to_fit_32() {
    let branch = "x".repeat(60);
    let key = derive(BranchRef::Named(&branch), "/w/a");
    assert!(key.as_str().len() <= MAX_INSTANCE_KEY_LENGTH);
    assert_eq!(key.as_str().len(), MAX_INSTANCE_KEY_LENGTH);
    assert_slug_dash_hash(&key, &"x".repeat(25));

    let cut_on_a_dash = format!("{}-{}", "a".repeat(24), "b".repeat(30));
    let key = derive(BranchRef::Named(&cut_on_a_dash), "/w/a");
    assert!(key.as_str().len() <= MAX_INSTANCE_KEY_LENGTH);
    assert_slug_dash_hash(&key, &"a".repeat(24));
}

#[test]
fn the_same_worktree_written_three_ways_gives_one_key() {
    let branch = BranchRef::Named("feat");
    let lowercase = derive(BranchRef::Named("feat"), r"c:\x\wt");
    let forward = derive(BranchRef::Named("feat"), "c:/x/wt");
    let verbatim = derive(branch, r"\\?\c:\x\wt");
    assert_eq!(lowercase, forward);
    assert_eq!(lowercase, verbatim);
}

#[cfg(windows)]
#[test]
fn the_same_worktree_with_different_case_gives_one_key_on_windows() {
    let upper = derive(BranchRef::Named("feat"), r"C:\x\wt");
    let lower = derive(BranchRef::Named("feat"), "c:/x/wt");
    let verbatim = derive(BranchRef::Named("feat"), r"\\?\C:\x\wt");
    assert_eq!(upper, lower);
    assert_eq!(upper, verbatim);
}

#[test]
fn two_worktrees_of_one_branch_get_two_keys() {
    let first = derive(BranchRef::Named("feat"), "/w/a");
    let second = derive(BranchRef::Named("feat"), "/w/b");
    assert_ne!(first, second);
    assert!(first.as_str().starts_with("feat-"));
    assert!(second.as_str().starts_with("feat-"));
}

#[test]
fn every_derived_key_parses() {
    let long = "x".repeat(60);
    let cut_on_a_dash = format!("{}-{}", "a".repeat(24), "b".repeat(30));
    let branches = [
        BranchRef::Named("feature/Login Flow"),
        BranchRef::Named("///"),
        BranchRef::Named("-"),
        BranchRef::Named(""),
        BranchRef::Named("été"),
        BranchRef::Named(&long),
        BranchRef::Named(&cut_on_a_dash),
        BranchRef::Detached,
        BranchRef::NoRepository {
            directory_name: "My Shop",
        },
        BranchRef::NoRepository {
            directory_name: "...",
        },
    ];
    for branch in branches {
        for worktree in ["/w/a", r"C:\x\wt", r"\\?\C:\x\wt"] {
            let key = derive(branch, worktree);
            assert_eq!(
                InstanceKey::parse(key.as_str()).as_ref(),
                Ok(&key),
                "{} should parse",
                key.as_str()
            );
        }
    }
}

#[test]
fn a_derived_key_is_stable_across_releases() {
    let key = derive(BranchRef::Named("feat"), "/w/a");
    assert_eq!(key.as_str(), "feat-761c37");
}
