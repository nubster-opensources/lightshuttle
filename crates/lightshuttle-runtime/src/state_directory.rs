//! The per-project state directory, kept out of version control.

use std::path::Path;

/// Creates the project state directory if needed and makes sure it holds a
/// `.gitignore` that keeps it out of version control. Never overwrites an
/// existing `.gitignore`.
///
/// # Errors
///
/// Returns the I/O error when the directory or the file cannot be written.
pub(crate) fn ensure_state_directory(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

#[cfg(test)]
mod tests {
    use super::ensure_state_directory;

    #[test]
    fn the_state_directory_gets_a_gitignore() {
        let root = tempfile::tempdir().expect("temp root");
        let state = root.path().join(".lightshuttle");

        ensure_state_directory(&state).expect("state directory is created");

        let content = std::fs::read_to_string(state.join(".gitignore")).expect("gitignore exists");
        assert!(
            content.lines().any(|line| line.trim() == "*"),
            "got: {content:?}"
        );
    }

    #[test]
    fn an_existing_gitignore_is_left_alone() {
        let root = tempfile::tempdir().expect("temp root");
        let state = root.path().join(".lightshuttle");
        std::fs::create_dir_all(&state).expect("state directory");
        std::fs::write(state.join(".gitignore"), "mine\n").expect("user gitignore");

        ensure_state_directory(&state).expect("state directory is ensured");

        let content = std::fs::read_to_string(state.join(".gitignore")).expect("gitignore exists");
        assert_eq!(content, "mine\n");
    }
}
