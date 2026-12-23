//! Instance isolation: the names that tell one running instance of a stack
//! apart from another.

mod key;
mod labels;
mod scope;
mod worktree;

pub use key::{BranchRef, InstanceKey, InstanceKeyError, MAX_INSTANCE_KEY_LENGTH};

pub use labels::{LABEL_INSTANCE, LABEL_PROJECT, LABEL_RESOURCE, LABEL_STACK, LABEL_WORKTREE};

pub use scope::{Instance, InstanceScope};

pub use worktree::{CanonicalWorktree, WorktreePathError};
