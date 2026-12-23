//! Access token of the local control plane, as a file.
//!
//! `lightshuttle up` draws a token at each start and writes it next to
//! `control.url`, readable by its owner only. A client command such as
//! `restart` reads it from there.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use lightshuttle_control::AccessToken;

const FILE_NAME: &str = "token";

/// Name of the file being written, before it takes its final name. One is
/// enough: only the holder of the supervisor lock writes.
const TEMPORARY_FILE_NAME: &str = "token.tmp";

/// Path to the token of the instance whose state directory is
/// `instance_directory`.
pub(crate) fn path_in(instance_directory: &Path) -> PathBuf {
    instance_directory.join(FILE_NAME)
}

/// Writes `token` to `<instance_directory>/token`, replacing the one of an
/// earlier supervisor.
///
/// The directory must exist, as for `control.url`. The file is restricted to
/// its owner before it holds the secret, and appears under its final name
/// complete.
pub(crate) fn write(instance_directory: &Path, token: &AccessToken) -> io::Result<()> {
    let temporary = instance_directory.join(TEMPORARY_FILE_NAME);
    remove_if_present(&temporary)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    #[cfg(windows)]
    if let Err(error) = windows_access::restrict_to_current_user(&temporary) {
        // A volume without access control lists, such as exFAT, cannot
        // restrict anything: refusing to start would make it unusable.
        tracing::warn!(
            error = %error,
            path = %temporary.display(),
            "could not restrict the control plane token to its owner; other accounts may read it"
        );
    }
    writeln!(file, "{}", token.expose())?;
    drop(file);
    fs::rename(&temporary, path_in(instance_directory))
}

/// Reads the token recorded in `<instance_directory>/token`.
pub(crate) fn read(instance_directory: &Path) -> io::Result<AccessToken> {
    let text = fs::read_to_string(path_in(instance_directory))?;
    AccessToken::parse(text.trim())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Removes the token file only when it still holds `token`: after another
/// supervisor rewrote it, it belongs to the other.
pub(crate) fn remove_if_written_by(
    instance_directory: &Path,
    token: &AccessToken,
) -> io::Result<()> {
    match read(instance_directory) {
        Ok(recorded) if recorded == *token => remove_if_present(&path_in(instance_directory)),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Owner-only access on Windows, through the tools the system ships: calling
/// the security API directly needs `unsafe`, which this workspace denies.
#[cfg(windows)]
mod windows_access {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// Drops every rule of `path` and grants the current user alone.
    ///
    /// Dropping the inherited rules is not enough: Windows can also give a new
    /// file explicit ones. The reset turns those into inherited rules, which
    /// the second call removes.
    pub(super) fn restrict_to_current_user(path: &Path) -> io::Result<()> {
        let user = current_user_sid()?;
        run(Command::new(system_tool("icacls.exe"))
            .arg(path)
            .arg("/reset"))?;
        run(Command::new(system_tool("icacls.exe"))
            .arg(path)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("*{user}:F")))?;
        Ok(())
    }

    /// Security identifier of the current user, which unlike the account name
    /// is neither translated nor ambiguous.
    fn current_user_sid() -> io::Result<String> {
        let output =
            run(Command::new(system_tool("whoami.exe")).args(["/user", "/fo", "csv", "/nh"]))?;
        let line = String::from_utf8_lossy(&output.stdout);
        line.trim()
            .rsplit(',')
            .next()
            .map(|field| field.trim_matches('"').to_owned())
            .filter(|sid| sid.starts_with("S-1-"))
            .ok_or_else(|| io::Error::other("whoami did not report a security identifier"))
    }

    /// Full path of a system tool, so that `PATH` cannot substitute another.
    fn system_tool(name: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join("System32").join(name)
    }

    fn run(command: &mut Command) -> io::Result<Output> {
        let output = command.output()?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(io::Error::other(format!(
                "{} failed with {}",
                command.get_program().to_string_lossy(),
                output.status
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn the_token_reads_back() {
        let dir = tempdir().expect("tempdir");
        let token = AccessToken::generate();

        write(dir.path(), &token).expect("write");

        assert_eq!(read(dir.path()).expect("read"), token);
        assert!(!dir.path().join(TEMPORARY_FILE_NAME).exists());
    }

    #[test]
    fn a_new_start_replaces_the_token_and_an_interrupted_write() {
        let dir = tempdir().expect("tempdir");
        write(dir.path(), &AccessToken::generate()).expect("first write");
        fs::write(dir.path().join(TEMPORARY_FILE_NAME), "partial").expect("leftover");
        let token = AccessToken::generate();

        write(dir.path(), &token).expect("second write");

        assert_eq!(read(dir.path()).expect("read"), token);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_even_over_a_shared_one() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let path = path_in(dir.path());
        fs::write(&path, "old").expect("old file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("shared mode");

        write(dir.path(), &AccessToken::generate()).expect("write");

        let mode = fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(windows)]
    #[test]
    fn the_file_grants_a_single_account() {
        let dir = tempdir().expect("tempdir");
        write(dir.path(), &AccessToken::generate()).expect("write");

        let output = std::process::Command::new("icacls")
            .arg(path_in(dir.path()))
            .output()
            .expect("icacls runs");

        let listing = String::from_utf8_lossy(&output.stdout);
        assert_eq!(listing.matches(":(").count(), 1, "{listing}");
        assert!(listing.contains(":(F)"), "{listing}");
    }

    #[test]
    fn a_malformed_file_is_refused_without_echoing_it() {
        let dir = tempdir().expect("tempdir");
        fs::write(path_in(dir.path()), "not-a-token").expect("write");

        let error = read(dir.path()).expect_err("malformed token");

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!error.to_string().contains("not-a-token"));
    }

    #[test]
    fn removal_spares_the_token_of_another_supervisor() {
        let dir = tempdir().expect("tempdir");
        let mine = AccessToken::generate();
        let other = AccessToken::generate();
        write(dir.path(), &other).expect("write");

        remove_if_written_by(dir.path(), &mine).expect("spared");
        assert_eq!(read(dir.path()).expect("read"), other);

        remove_if_written_by(dir.path(), &other).expect("removed");
        assert!(!path_in(dir.path()).exists());
        remove_if_written_by(dir.path(), &other).expect("already gone");
    }
}
