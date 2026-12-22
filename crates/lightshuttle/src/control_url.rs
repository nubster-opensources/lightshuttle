//! Discovery file for the local control plane.
//!
//! `lightshuttle up` writes `control.url` in the state directory of the
//! instance it supervises, next to its lock, so that a client command such as
//! `restart` can locate the running orchestrator without re-passing the port.
//! The directory hangs off the manifest, never off the current directory: a
//! command finds the instance its manifest started wherever it is run from.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "control.url";

/// Path to the discovery file of the instance whose state directory is
/// `instance_directory`.
pub(crate) fn path_in(instance_directory: &Path) -> PathBuf {
    instance_directory.join(FILE_NAME)
}

/// Write the resolved URL to `<instance_directory>/control.url`.
///
/// The directory must exist: the supervisor lock, taken before the control
/// plane binds, creates it. Overwrites any previous file at the same location.
pub(crate) fn write(instance_directory: &Path, url: &str) -> io::Result<PathBuf> {
    let path = path_in(instance_directory);
    let mut contents = String::with_capacity(url.len() + 1);
    contents.push_str(url);
    contents.push('\n');
    fs::write(&path, contents)?;
    Ok(path)
}

/// Read the URL recorded in `<instance_directory>/control.url`.
///
/// Trims trailing whitespace (typically the newline added by `write`)
/// and surfaces an error when the file is missing, empty, or does not
/// point at a loopback address. The loopback check stops a forged
/// discovery file from redirecting client requests to an arbitrary
/// host.
pub(crate) fn read(instance_directory: &Path) -> io::Result<String> {
    let path = path_in(instance_directory);
    let raw = fs::read_to_string(&path)?;
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is empty", path.display()),
        ));
    }
    if !is_loopback_url(&trimmed) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} points at a non-loopback address: {trimmed}",
                path.display()
            ),
        ));
    }
    Ok(trimmed)
}

/// Whether `raw` is an `http` URL targeting the IPv4 or IPv6 loopback
/// with no embedded credentials.
///
/// The URL is parsed with the same crate `reqwest` uses, then the host
/// is checked structurally. String prefix matching is unsafe here: a
/// value like `http://127.0.0.1:80@evil.example/` would pass a prefix
/// check while resolving to `evil.example`.
fn is_loopback_url(raw: &str) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        _ => false,
    }
}

/// Removes the discovery file only when it still holds `url`, the address
/// this supervisor wrote. Returns whether the file was removed.
///
/// A supervisor that exits after another one rewrote the file leaves it
/// alone: the file then belongs to the other.
pub(crate) fn remove_if_written_by(instance_directory: &Path, url: &str) -> io::Result<bool> {
    let path = path_in(instance_directory);
    let recorded = match fs::read_to_string(&path) {
        Ok(recorded) => recorded,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if recorded.trim() != url {
        return Ok(false);
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn write_records_the_url_followed_by_a_newline() {
        let dir = tempdir().expect("tempdir");
        let url = "http://127.0.0.1:54321/";

        let written = write(dir.path(), url).expect("write");

        assert!(written.exists());
        assert_eq!(
            fs::read_to_string(&written).expect("read"),
            format!("{url}\n")
        );
    }

    #[test]
    fn read_returns_the_recorded_url_without_trailing_newline() {
        let dir = tempdir().expect("tempdir");
        let url = "http://127.0.0.1:54321/";
        write(dir.path(), url).expect("write");

        let recovered = read(dir.path()).expect("read");
        assert_eq!(recovered, url);
    }

    #[test]
    fn read_errors_when_file_missing() {
        let dir = tempdir().expect("tempdir");
        let err = read(dir.path()).expect_err("missing file is an error");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn read_rejects_a_non_loopback_url() {
        let dir = tempdir().expect("tempdir");
        write(dir.path(), "http://evil.example.com:80/").expect("write");

        let err = read(dir.path()).expect_err("non-loopback url is rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_accepts_ipv6_loopback() {
        let dir = tempdir().expect("tempdir");
        let url = "http://[::1]:54321/";
        write(dir.path(), url).expect("write");

        assert_eq!(read(dir.path()).expect("read"), url);
    }

    #[test]
    fn loopback_check_resists_userinfo_smuggling() {
        // The host is actually `evil.example`; the loopback string is in
        // the userinfo. A prefix check would wrongly accept this.
        assert!(!is_loopback_url("http://127.0.0.1:80@evil.example/"));
        assert!(!is_loopback_url("http://127.0.0.1:@evil.example/"));
        // Credentials on a real loopback host are rejected too.
        assert!(!is_loopback_url("http://user:pass@127.0.0.1:8080/"));
        // Non-http schemes are rejected.
        assert!(!is_loopback_url("https://127.0.0.1:8080/"));
        assert!(!is_loopback_url("file:///etc/passwd"));
        // Genuine loopback URLs still pass.
        assert!(is_loopback_url("http://127.0.0.1:8080/"));
        assert!(is_loopback_url("http://[::1]:8080/"));
    }

    #[test]
    fn remove_if_written_by_removes_own_url() {
        let dir = tempdir().expect("tempdir");
        let url = "http://127.0.0.1:54321/";
        let written = write(dir.path(), url).expect("write");

        let removed = remove_if_written_by(dir.path(), url).expect("remove");

        assert!(removed);
        assert!(!written.exists());
    }

    #[test]
    fn remove_if_written_by_keeps_a_foreign_url() {
        let dir = tempdir().expect("tempdir");
        let written = write(dir.path(), "http://127.0.0.1:2222/").expect("write");

        let removed = remove_if_written_by(dir.path(), "http://127.0.0.1:1111/").expect("remove");

        assert!(!removed);
        assert_eq!(
            fs::read_to_string(&written).expect("read"),
            "http://127.0.0.1:2222/\n"
        );
    }

    #[test]
    fn remove_if_written_by_is_a_noop_when_missing() {
        let dir = tempdir().expect("tempdir");

        let removed = remove_if_written_by(dir.path(), "http://127.0.0.1:1111/").expect("no error");

        assert!(!removed);
    }
}
