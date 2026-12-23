//! The path of a worktree, in the one form an instance key is derived from.

use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Prefix Windows puts on verbatim paths, once its separators are unified.
const VERBATIM_PREFIX: &str = "//?/";

/// Reasons a path cannot be resolved to a worktree.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WorktreePathError {
    /// The path does not exist or cannot be read.
    #[error("cannot resolve the worktree path `{}`", path.display())]
    Unresolved {
        /// The path as it was given.
        path: PathBuf,
        /// What the filesystem answered.
        #[source]
        source: io::Error,
    },
    /// The path exists and is not a directory.
    #[error("the worktree path `{}` is not a directory", path.display())]
    NotADirectory {
        /// The path as it was given.
        path: PathBuf,
    },
}

/// The directory of a worktree with every symlink resolved.
///
/// [`CanonicalWorktree::resolve`] is the only way to build one, so a key can
/// not be derived from a path that is one of several spellings of the same
/// worktree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalWorktree(PathBuf);

impl CanonicalWorktree {
    /// Resolves `path` on the filesystem: symlinks, `.` and `..`, trailing
    /// separators, and a path relative to the current directory.
    ///
    /// # Errors
    ///
    /// Returns [`WorktreePathError`] when the path cannot be resolved or is
    /// not a directory.
    pub fn resolve(path: &Path) -> Result<Self, WorktreePathError> {
        let unresolved = |source| WorktreePathError::Unresolved {
            path: path.to_path_buf(),
            source,
        };
        let canonical = path.canonicalize().map_err(unresolved)?;
        if !canonical.metadata().map_err(unresolved)?.is_dir() {
            return Err(WorktreePathError::NotADirectory {
                path: path.to_path_buf(),
            });
        }
        Ok(Self(canonical))
    }

    /// The resolved path. On Windows it carries the `\\?\` verbatim prefix.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// The form that is hashed: separators as `/`, the verbatim prefix
    /// removed, lowercased on Windows.
    pub(super) fn normalized(&self) -> String {
        let unified = self.0.to_string_lossy().replace('\\', "/");
        let trimmed = unified.strip_prefix(VERBATIM_PREFIX).unwrap_or(&unified);
        if cfg!(windows) {
            trimmed.to_lowercase()
        } else {
            trimmed.to_string()
        }
    }

    /// Takes a path as already resolved, for the tests whose expected key
    /// must not depend on the machine.
    #[cfg(test)]
    pub(super) fn assume_resolved(path: &str) -> Self {
        Self(PathBuf::from(path))
    }
}

#[cfg(test)]
mod tests {
    use super::CanonicalWorktree;

    fn normalized(path: &str) -> String {
        CanonicalWorktree::assume_resolved(path).normalized()
    }

    #[test]
    fn normalization_unifies_separators_and_the_verbatim_prefix() {
        assert_eq!(normalized("/w/a"), "/w/a");
        assert_eq!(normalized("c:/x/wt"), "c:/x/wt");
        assert_eq!(normalized(r"c:\x\wt"), "c:/x/wt");
        assert_eq!(normalized(r"\\?\c:\x\wt"), "c:/x/wt");
    }
}
