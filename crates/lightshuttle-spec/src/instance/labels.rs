//! Docker label keys set on every object managed by LightShuttle.

/// Label key carrying the effective project name.
pub const LABEL_PROJECT: &str = "lightshuttle.project";

/// Label key carrying the manifest resource name.
pub const LABEL_RESOURCE: &str = "lightshuttle.resource";

/// Label key carrying the name of the stack a forked instance derives from.
pub const LABEL_STACK: &str = "lightshuttle.stack";

/// Label key carrying the key of a forked instance.
pub const LABEL_INSTANCE: &str = "lightshuttle.instance";

/// Label key carrying the absolute path of the worktree a forked instance
/// was started from.
pub const LABEL_WORKTREE: &str = "lightshuttle.worktree";
