//! Instance isolation: the names that tell one running instance of a stack
//! apart from another.

mod labels;

pub use labels::{LABEL_INSTANCE, LABEL_PROJECT, LABEL_RESOURCE, LABEL_STACK, LABEL_WORKTREE};
