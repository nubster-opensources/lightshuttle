//! The per-project state directory, kept out of version control.

use std::io::Write;
use std::path::Path;

/// Name of the per-project state directory.
const STATE_DIRECTORY_NAME: &str = ".lightshuttle";

/// Name of the file that keeps the state directory out of version control.
const IGNORE_FILE_NAME: &str = ".gitignore";

/// Content of the ignore file: the directory holds generated passwords.
const IGNORE_FILE_CONTENT: &str = "*\n";

/// Creates the project state directory if needed and makes sure it holds a
/// `.gitignore` that keeps it out of version control. Never overwrites an
/// existing `.gitignore`. On Unix the directory is created owner-only.
///
/// # Errors
///
/// Returns the I/O error when the directory or the file cannot be written.
pub fn ensure_state_directory(path: &Path) -> std::io::Result<()> {
    create_private_directory(path)?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.join(IGNORE_FILE_NAME))
    {
        Ok(mut file) => file.write_all(IGNORE_FILE_CONTENT.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Creates `<root>/.lightshuttle/<project>` and, when it lives under a
/// `.lightshuttle` directory, makes that directory ignored by version control.
///
/// # Errors
///
/// Returns the I/O error when a directory or the file cannot be written.
pub(crate) fn ensure_project_state_directory(project_directory: &Path) -> std::io::Result<()> {
    if let Some(state) = project_directory.parent()
        && state
            .file_name()
            .is_some_and(|name| name == STATE_DIRECTORY_NAME)
    {
        ensure_state_directory(state)?;
    }
    create_private_directory(project_directory)
}

/// Creates `path` and its missing parents, owner-only on Unix.
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::{ensure_project_state_directory, ensure_state_directory};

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

    #[test]
    fn a_project_directory_is_ignored_through_its_state_directory() {
        let root = tempfile::tempdir().expect("temp root");
        let project = root.path().join(".lightshuttle").join("shop");

        ensure_project_state_directory(&project).expect("project directory is created");

        assert!(project.is_dir());
        let content = std::fs::read_to_string(root.path().join(".lightshuttle/.gitignore"))
            .expect("gitignore exists");
        assert_eq!(content, "*\n");
    }
}
