//! The key that identifies a fork of a stack.

use std::fmt;
use std::path::Path;

use lightshuttle_manifest::canonical::stable_hash_32;
use thiserror::Error;

/// Longest instance key accepted, in characters.
pub const MAX_INSTANCE_KEY_LENGTH: usize = 32;

/// Regular expression every instance key matches, quoted in error messages.
const KEY_PATTERN: &str = "^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$";

/// Characters of the `-<hash>` suffix: one dash and six hex digits.
const HASH_SUFFIX_LENGTH: usize = 7;

/// Slug used when a branch name has no character worth keeping.
const FALLBACK_SLUG: &str = "worktree";

/// Slug used when HEAD is detached.
const DETACHED_SLUG: &str = "detached";

/// Prefix Windows puts on verbatim paths.
const VERBATIM_PREFIX: &str = "//?/";

/// Where the slug of a derived key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchRef<'a> {
    /// A checked-out branch, by name.
    Named(&'a str),
    /// A detached HEAD.
    Detached,
    /// No Git repository: the name of the manifest's directory stands in.
    NoRepository {
        /// Name of the directory holding the manifest.
        directory_name: &'a str,
    },
}

/// Reasons a string is not a valid instance key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InstanceKeyError {
    /// The key is the empty string.
    #[error(
        "instance key must not be empty (expected {KEY_PATTERN}, at most {MAX_INSTANCE_KEY_LENGTH} characters)"
    )]
    Empty,
    /// The key exceeds [`MAX_INSTANCE_KEY_LENGTH`] characters.
    #[error(
        "instance key `{key}` is longer than {MAX_INSTANCE_KEY_LENGTH} characters (expected {KEY_PATTERN})"
    )]
    TooLong {
        /// The rejected key.
        key: String,
    },
    /// The key does not match the DNS label pattern.
    #[error(
        "instance key `{key}` does not match {KEY_PATTERN} (at most {MAX_INSTANCE_KEY_LENGTH} characters)"
    )]
    InvalidCharacters {
        /// The rejected key.
        key: String,
    },
}

/// Identifies a fork of a stack: a lowercase DNS label of at most
/// [`MAX_INSTANCE_KEY_LENGTH`] characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstanceKey(String);

impl InstanceKey {
    /// Validates a key given explicitly, for example with `--instance`.
    ///
    /// # Errors
    ///
    /// Returns [`InstanceKeyError`] when the value is empty, longer than
    /// [`MAX_INSTANCE_KEY_LENGTH`], or not a lowercase DNS label.
    pub fn parse(value: &str) -> Result<Self, InstanceKeyError> {
        if value.is_empty() {
            return Err(InstanceKeyError::Empty);
        }
        if value.chars().count() > MAX_INSTANCE_KEY_LENGTH {
            return Err(InstanceKeyError::TooLong {
                key: value.to_string(),
            });
        }
        if !is_dns_label(value) {
            return Err(InstanceKeyError::InvalidCharacters {
                key: value.to_string(),
            });
        }
        Ok(Self(value.to_string()))
    }

    /// Derives the key of a worktree: `<slug>-<hash6>`.
    ///
    /// The slug comes from `branch`; the hash covers the normalized
    /// `worktree` path, so two worktrees of one branch get two keys and one
    /// worktree always gets the same key. The result always satisfies
    /// [`InstanceKey::parse`].
    #[must_use]
    pub fn derive(branch: BranchRef<'_>, worktree: &Path) -> Self {
        let raw_slug = match branch {
            BranchRef::Named(name) => slugify(name),
            BranchRef::Detached => DETACHED_SLUG.to_string(),
            BranchRef::NoRepository { directory_name } => slugify(directory_name),
        };
        let slug = if raw_slug.is_empty() {
            FALLBACK_SLUG
        } else {
            raw_slug.as_str()
        };
        let slug = truncate_slug(slug);
        let normalized = normalize_worktree_path(worktree);
        let hash = stable_hash_32(normalized.as_bytes()) & 0x00FF_FFFF;
        Self(format!("{slug}-{hash:06x}"))
    }

    /// The key as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InstanceKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Rewrites a worktree path into the form that is hashed: separators as
/// `/`, the `\\?\` verbatim prefix removed, lowercased on Windows.
///
/// Pure: the filesystem is never consulted, so the caller passes the path
/// that `git rev-parse --show-toplevel` reports.
#[must_use]
pub fn normalize_worktree_path(path: &Path) -> String {
    let unified = path.to_string_lossy().replace('\\', "/");
    let trimmed = unified.strip_prefix(VERBATIM_PREFIX).unwrap_or(&unified);
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn is_dns_label(value: &str) -> bool {
    let bytes = value.as_bytes();
    let is_edge = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let is_inner = |byte: &u8| is_edge(byte) || *byte == b'-';
    match bytes {
        [] => false,
        [only] => is_edge(only),
        [first, inner @ .., last] => is_edge(first) && inner.iter().all(is_inner) && is_edge(last),
    }
}

/// Lowercase ASCII letters and digits are kept, every other run of
/// characters becomes one dash, edge dashes are dropped.
fn slugify(value: &str) -> String {
    let mut slug = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
        } else if character.is_ascii_uppercase() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

fn truncate_slug(slug: &str) -> &str {
    let limit = MAX_INSTANCE_KEY_LENGTH - HASH_SUFFIX_LENGTH;
    let cut = slug.get(..limit).unwrap_or(slug);
    cut.trim_end_matches('-')
}
