//! Build context archive sent to the daemon.

use std::path::{Path, PathBuf};

use crate::error::Result;

/// Builds the uncompressed tar archive sent to the daemon as build context.
///
/// Honours `.dockerignore`, except that the resolved `dockerfile` and the
/// `.dockerignore` itself are always archived, as `docker build` does.
///
/// # Errors
///
/// [`crate::RuntimeError::InvalidSpec`] when `dockerfile` escapes the context
/// or is absent from it, or when the context cannot be read.
#[allow(dead_code)] // Skeleton: wired into `build_image` in the Green phase.
pub(crate) fn build_tar_archive(context: &Path, dockerfile: &str) -> Result<Vec<u8>> {
    let _ = (context, dockerfile);
    Ok(Vec::new())
}

/// Normalises `dockerfile` to a path relative to the context.
///
/// # Errors
///
/// [`crate::RuntimeError::InvalidSpec`] when the path is absolute or climbs
/// out of the context.
#[allow(dead_code)] // Skeleton: used by `build_tar_archive` in the Green phase.
pub(crate) fn resolve_dockerfile_path(dockerfile: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(dockerfile))
}

#[cfg(test)]
mod tests {
    use super::build_tar_archive;
    use crate::error::RuntimeError;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    fn archived_paths(bytes: &[u8]) -> HashSet<PathBuf> {
        let mut archive = tar::Archive::new(bytes);
        archive
            .entries()
            .expect("tar archive is readable")
            .map(|entry| {
                entry
                    .expect("tar entry is readable")
                    .path()
                    .expect("entry path is readable")
                    .into_owned()
            })
            .collect()
    }

    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent created");
        }
        std::fs::write(path, contents).expect("file written");
    }

    #[test]
    fn dockerfile_listed_in_dockerignore_is_still_archived() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "Dockerfile", "FROM scratch\n");
        write(context.path(), ".dockerignore", "Dockerfile\n");

        let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");

        assert!(archived_paths(&archive).contains(Path::new("Dockerfile")));
    }

    #[test]
    fn dockerignore_listing_itself_is_still_archived() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "Dockerfile", "FROM scratch\n");
        write(context.path(), ".dockerignore", ".dockerignore\n");

        let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");

        assert!(archived_paths(&archive).contains(Path::new(".dockerignore")));
    }

    #[test]
    fn custom_dockerfile_name_and_subpath_are_archived_when_ignored() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "docker/Dockerfile.prod", "FROM scratch\n");
        write(context.path(), ".dockerignore", "docker/\n");

        let archive =
            build_tar_archive(context.path(), "docker/Dockerfile.prod").expect("archive builds");

        assert!(archived_paths(&archive).contains(Path::new("docker/Dockerfile.prod")));
    }

    #[test]
    fn other_ignored_files_stay_excluded() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "Dockerfile", "FROM scratch\n");
        write(context.path(), "noisy.tmp", "junk");
        write(context.path(), ".dockerignore", "*.tmp\nDockerfile\n");

        let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
        let paths = archived_paths(&archive);

        assert!(paths.contains(Path::new("Dockerfile")));
        assert!(!paths.contains(Path::new("noisy.tmp")));
    }

    #[test]
    fn missing_dockerfile_fails_naming_the_file() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "other.txt", "x");

        let error = build_tar_archive(context.path(), "Dockerfile.missing")
            .expect_err("a missing Dockerfile must be reported");

        let RuntimeError::InvalidSpec(message) = error else {
            panic!("expected InvalidSpec, got {error:?}");
        };
        assert!(message.contains("Dockerfile.missing"), "got: {message}");
        assert!(
            message.contains(&context.path().display().to_string()),
            "the message should name the context, got: {message}"
        );
    }

    #[test]
    fn dockerfile_escaping_the_context_is_rejected() {
        let context = tempfile::tempdir().expect("temp dir created");
        write(context.path(), "Dockerfile", "FROM scratch\n");
        let absolute = context.path().join("Dockerfile").display().to_string();

        for escaping in ["../Dockerfile", absolute.as_str()] {
            let error = build_tar_archive(context.path(), escaping)
                .expect_err("an escaping Dockerfile path must be rejected");
            assert!(
                matches!(error, RuntimeError::InvalidSpec(_)),
                "expected InvalidSpec for `{escaping}`, got {error:?}"
            );
        }
    }
}
