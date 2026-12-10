//! Build context archive sent to the daemon.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use ignore::WalkBuilder;

use crate::error::{Result, RuntimeError};

/// Name of the ignore file the daemon always receives.
const DOCKERIGNORE_NAME: &str = ".dockerignore";

/// Builds the uncompressed tar archive sent to the daemon as build context.
///
/// Honours `.dockerignore`, except that the resolved `dockerfile` and the
/// `.dockerignore` itself are always archived, as `docker build` does.
///
/// Symbolic links are archived as links with their target unchanged, never
/// followed, exactly as `docker build` sends them. A target outside the
/// context, absolute or missing is kept as written: the daemon resolves links
/// within the context root, so it cannot reach host files through one.
///
/// # Errors
///
/// [`RuntimeError::InvalidSpec`] when `dockerfile` escapes the context or is
/// absent from it, or when the context cannot be read.
pub(crate) fn build_tar_archive(context: &Path, dockerfile: &str) -> Result<Vec<u8>> {
    let dockerfile_path = resolve_dockerfile_path(dockerfile)?;
    let is_dockerfile_present = std::fs::symlink_metadata(context.join(&dockerfile_path))
        .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink());
    if !is_dockerfile_present {
        return Err(RuntimeError::InvalidSpec(format!(
            "Dockerfile `{dockerfile}` not found in build context `{}`",
            context.display()
        )));
    }

    archive_context(
        context,
        &[dockerfile_path, PathBuf::from(DOCKERIGNORE_NAME)],
    )
    .map_err(|source| RuntimeError::InvalidSpec(format!("failed to build tar archive: {source}")))
}

/// Normalises `dockerfile` to a path relative to the context.
///
/// # Errors
///
/// [`RuntimeError::InvalidSpec`] when the path is absolute or climbs
/// out of the context.
pub(crate) fn resolve_dockerfile_path(dockerfile: &str) -> Result<PathBuf> {
    let escapes = || {
        RuntimeError::InvalidSpec(format!(
            "Dockerfile `{dockerfile}` must be a relative path inside the build context"
        ))
    };

    let mut resolved = PathBuf::new();
    let mut depth = 0_usize;
    for component in Path::new(dockerfile).components() {
        match component {
            Component::Normal(part) => {
                resolved.push(part);
                depth += 1;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                depth = depth.checked_sub(1).ok_or_else(escapes)?;
                resolved.pop();
            }
            Component::RootDir | Component::Prefix(_) => return Err(escapes()),
        }
    }
    if depth == 0 {
        return Err(escapes());
    }
    Ok(resolved)
}

/// Walks `context` honouring `.dockerignore`, then archives each of
/// `required` that the walk skipped.
fn archive_context(context: &Path, required: &[PathBuf]) -> std::io::Result<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut buf);
        builder.follow_symlinks(false);

        let walker = WalkBuilder::new(context)
            .add_custom_ignore_filename(DOCKERIGNORE_NAME)
            .git_ignore(false)
            .git_exclude(false)
            .git_global(false)
            .hidden(false)
            .build();

        let mut archived: HashSet<PathBuf> = HashSet::new();
        for entry in walker {
            let entry = entry.map_err(|e| std::io::Error::other(format!("walk error: {e}")))?;
            let path = entry.path();
            let relative = match path.strip_prefix(context) {
                Ok(p) if !p.as_os_str().is_empty() => p,
                _ => continue,
            };
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                builder.append_dir(relative, path)?;
            } else if file_type.is_file() || file_type.is_symlink() {
                append_leaf(&mut builder, path, relative)?;
                archived.insert(relative.to_path_buf());
            }
        }

        for relative in required {
            if archived.contains(relative) {
                continue;
            }
            let path = context.join(relative);
            if std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink())
            {
                append_leaf(&mut builder, &path, relative)?;
                archived.insert(relative.clone());
            }
        }
        builder.finish()?;
    }
    Ok(buf)
}

/// Appends a regular file or a symbolic link under its context-relative name.
fn append_leaf(
    builder: &mut tar::Builder<&mut Vec<u8>>,
    path: &Path,
    relative: &Path,
) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_symlink() {
        builder.append_path_with_name(path, relative)
    } else {
        let mut file = std::fs::File::open(path)?;
        builder.append_file(relative, &mut file)
    }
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

    /// `build_tar_archive` walks the context with `follow_links(false)`, so a
    /// symlink entry must be read back from the produced tar rather than
    /// resolved from the source tree: only the archive proves what a build
    /// actually sends to the daemon.
    ///
    /// Symlink creation is a Unix filesystem call; the whole module is
    /// skipped on Windows rather than left to fail there.
    #[cfg(unix)]
    mod symlink_archive {
        use super::super::build_tar_archive;
        use std::borrow::Cow;
        use std::collections::HashMap;
        use std::io::Read;
        use std::os::unix::fs::symlink;
        use std::path::{Path, PathBuf};

        /// A single entry read back from a tar archive: its type, its link
        /// target when it is a symlink, and its raw content bytes.
        struct ArchivedEntry {
            entry_type: tar::EntryType,
            link_name: Option<PathBuf>,
            contents: Vec<u8>,
        }

        /// Parses every entry out of a tar archive built by
        /// `build_tar_archive`, keyed by its path within the archive.
        fn read_archive(bytes: &[u8]) -> HashMap<PathBuf, ArchivedEntry> {
            let mut archive = tar::Archive::new(bytes);
            let mut entries = HashMap::new();
            for entry in archive.entries().expect("tar archive is readable") {
                let mut entry = entry.expect("tar entry is readable");
                let entry_type = entry.header().entry_type();
                let link_name = entry
                    .link_name()
                    .expect("link name is readable")
                    .map(Cow::into_owned);
                let path = entry.path().expect("entry path is readable").into_owned();
                let mut contents = Vec::new();
                entry
                    .read_to_end(&mut contents)
                    .expect("entry contents are readable");
                entries.insert(
                    path,
                    ArchivedEntry {
                        entry_type,
                        link_name,
                        contents,
                    },
                );
            }
            entries
        }

        #[test]
        fn file_symlink_is_archived_as_a_link_to_its_target() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            std::fs::write(context.path().join("real.txt"), b"real").expect("target written");
            symlink("real.txt", context.path().join("file_link")).expect("symlink created");

            let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("file_link"))
                .expect("file_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("real.txt")));

            let target = entries
                .get(Path::new("real.txt"))
                .expect("real.txt is archived");
            assert_eq!(target.entry_type, tar::EntryType::Regular);
        }

        #[test]
        fn directory_symlink_is_archived_as_a_link_and_not_descended() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            std::fs::create_dir(context.path().join("realdir")).expect("realdir created");
            std::fs::write(context.path().join("realdir").join("a.txt"), b"a")
                .expect("a.txt written");
            symlink("realdir", context.path().join("dir_link")).expect("symlink created");

            let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("dir_link"))
                .expect("dir_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("realdir")));

            assert!(
                entries
                    .keys()
                    .all(|path| !path.to_string_lossy().starts_with("dir_link/")),
                "no entry should descend into the linked directory"
            );
        }

        #[test]
        fn symlink_leaving_the_context_is_archived_verbatim() {
            let parent = tempfile::tempdir().expect("temp dir created");
            let context_path = parent.path().join("ctx");
            std::fs::create_dir(&context_path).expect("context dir created");
            std::fs::write(context_path.join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");

            let marker = b"outside-context-marker";
            std::fs::write(parent.path().join("outside.txt"), marker)
                .expect("outside file written");
            symlink("../outside.txt", context_path.join("up_link")).expect("symlink created");

            let archive = build_tar_archive(&context_path, "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("up_link"))
                .expect("up_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("../outside.txt")));

            for entry in entries.values() {
                assert!(
                    !entry
                        .contents
                        .windows(marker.len())
                        .any(|window| window == marker),
                    "outside.txt content must never enter the archive"
                );
            }
        }

        #[test]
        fn absolute_symlink_is_archived_verbatim() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            let target = "/etc/os-release";
            symlink(target, context.path().join("abs_link")).expect("symlink created");

            let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("abs_link"))
                .expect("abs_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new(target)));
        }

        #[test]
        fn broken_symlink_is_archived_verbatim() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            symlink("missing.txt", context.path().join("broken_link")).expect("symlink created");

            let archive = build_tar_archive(context.path(), "Dockerfile")
                .expect("archive builds without error");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("broken_link"))
                .expect("broken_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("missing.txt")));
        }

        #[test]
        fn dockerignore_excludes_a_symlink_path() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            std::fs::write(context.path().join("real.txt"), b"real").expect("target written");
            symlink("real.txt", context.path().join("file_link")).expect("symlink created");
            std::fs::write(context.path().join(".dockerignore"), b"file_link\n")
                .expect("dockerignore written");

            let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            assert!(
                !entries.contains_key(Path::new("file_link")),
                "an ignored symlink must not be archived"
            );
            assert!(
                entries.contains_key(Path::new("real.txt")),
                "the ignore pattern must not remove the linked file itself"
            );
        }

        #[test]
        fn long_symlink_target_is_archived() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("Dockerfile"), b"FROM scratch\n")
                .expect("Dockerfile written");
            let target = "a".repeat(150);
            symlink(&target, context.path().join("long_link")).expect("symlink created");

            let archive = build_tar_archive(context.path(), "Dockerfile").expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("long_link"))
                .expect("long_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new(target.as_str())));
        }
    }
}
