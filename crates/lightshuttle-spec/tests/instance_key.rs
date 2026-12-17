//! Behaviour of `InstanceKey`: parsing, derivation from a worktree, and
//! the normalization that makes one worktree yield one key.

use std::path::Path;

use lightshuttle_spec::{
    BranchRef, InstanceKey, InstanceKeyError, MAX_INSTANCE_KEY_LENGTH, normalize_worktree_path,
};

fn derive(branch: BranchRef<'_>, worktree: &str) -> InstanceKey {
    InstanceKey::derive(branch, Path::new(worktree))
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
fn parse_accepts_a_dns_label() {
    let key = InstanceKey::parse("feat-x-a1b2c3").expect("valid key");
    assert_eq!(key.as_str(), "feat-x-a1b2c3");
    assert_eq!(key.to_string(), "feat-x-a1b2c3");
}

#[test]
fn parse_accepts_a_single_character_and_the_maximum_length() {
    assert!(InstanceKey::parse("a").is_ok());
    assert!(InstanceKey::parse(&"a".repeat(MAX_INSTANCE_KEY_LENGTH)).is_ok());
}

#[test]
fn parse_refuses_empty() {
    assert_eq!(InstanceKey::parse(""), Err(InstanceKeyError::Empty));
}

#[test]
fn parse_refuses_33_characters() {
    let value = "a".repeat(33);
    assert_eq!(
        InstanceKey::parse(&value),
        Err(InstanceKeyError::TooLong { key: value })
    );
}

#[test]
fn parse_refuses_uppercase_dot_underscore_and_edge_dashes() {
    for value in ["Feat", "a.b", "a_b", "-a", "a-"] {
        assert_eq!(
            InstanceKey::parse(value),
            Err(InstanceKeyError::InvalidCharacters {
                key: value.to_string()
            }),
            "{value} should be refused"
        );
    }
}

#[test]
fn errors_cite_the_pattern_and_the_maximum_length() {
    let message = InstanceKey::parse("A").expect_err("invalid").to_string();
    assert!(
        message.contains("^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$"),
        "{message}"
    );
    let message = InstanceKey::parse(&"a".repeat(40))
        .expect_err("too long")
        .to_string();
    assert!(message.contains("32"), "{message}");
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
fn normalization_unifies_separators_and_the_verbatim_prefix() {
    assert_eq!(normalize_worktree_path(Path::new("/w/a")), "/w/a");
    let expected = normalize_worktree_path(Path::new("c:/x/wt"));
    assert_eq!(normalize_worktree_path(Path::new(r"\\?\c:\x\wt")), expected);
    assert_eq!(normalize_worktree_path(Path::new(r"c:\x\wt")), expected);
    assert!(!expected.contains('\\'));
    assert!(!expected.starts_with("//?/"));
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
    let key = InstanceKey::derive(BranchRef::Named("feat"), Path::new("/w/a"));
    assert_eq!(key.as_str(), "feat-761c37");
}
