//! `lightshuttle up --detach`: the launcher side.
//!
//! The current binary is started again as `__supervise`, which runs the same
//! code as a foreground `up` with its output in `supervisor.log`. The launcher
//! relays that log until the stack has started or failed, then returns.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use lightshuttle_runtime::{
    InstanceScope, ShutdownListener, SupervisorIdentity, SupervisorLock, SupervisorLockError,
    ensure_project_state_directory,
};
use owo_colors::OwoColorize;
use tracing::debug;

use super::down_supervisor::{stop_supervisor, teardown_patience};
use super::{ExitOutcome, load_manifest};
use crate::cli::UpArgs;
use crate::control_token;

const LOG_FILE_NAME: &str = "supervisor.log";

/// Pause between two looks at the supervisor.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Starts the supervisor of the primary instance of `file` in the background.
pub(crate) async fn run(file: &Path, args: &UpArgs) -> Result<ExitOutcome> {
    let mut interruption =
        ShutdownListener::install().context("failed to install the signal handlers")?;
    let manifest = load_manifest(file)?;
    let base_dir = super::manifest_base_dir(file);
    let scope = InstanceScope::primary(&manifest.project.name);
    // The supervisor checks again when it takes the lock. Looking here keeps
    // the log of a live supervisor from being emptied.
    refuse_if_supervised(&base_dir, &scope)?;

    let instance_directory = scope.state_directory(&base_dir);
    ensure_project_state_directory(&instance_directory)
        .with_context(|| format!("failed to create {}", instance_directory.display()))?;
    let log_path = instance_directory.join(LOG_FILE_NAME);
    let log = create_log(&log_path)
        .with_context(|| format!("failed to create {}", log_path.display()))?;
    release_inherited_output()?;
    let mut launch = Launch {
        child: spawn_supervisor(file, args, &log)?,
        relay: LogRelay::open(&log_path)?,
        base_dir,
        scope,
        is_dashboard_announced: false,
    };

    let outcome = tokio::select! {
        outcome = launch.wait_until_started() => outcome?,
        _ = interruption.next() => {
            let patience = teardown_patience(manifest.resources.len(), args.grace);
            launch.abort(patience).await?;
            bail!("interrupted; the stack was stopped");
        }
    };
    match outcome {
        Startup::Started => {
            println!(
                "{} Stop it with `lightshuttle down`. Log: {}",
                "Stack running in the background.".green().bold(),
                log_path.display()
            );
            Ok(ExitOutcome::Success)
        }
        Startup::Ended(status) => bail!(
            "the stack did not start: the supervisor ended with {status}. Log: {}",
            log_path.display()
        ),
    }
}

/// How the launch of a supervisor turned out.
enum Startup {
    Started,
    Ended(ExitStatus),
}

/// A supervisor being started, and what the launcher shows of it.
struct Launch {
    child: Child,
    relay: LogRelay,
    base_dir: PathBuf,
    scope: InstanceScope,
    is_dashboard_announced: bool,
}

impl Launch {
    /// Relays the log until the stack has started or the supervisor has ended.
    ///
    /// There is no time limit: pulling an image can take long, and the
    /// supervisor bounds what needs to be.
    async fn wait_until_started(&mut self) -> Result<Startup> {
        loop {
            // Looked at before the log is copied, so that everything written up
            // to that point is shown.
            let ended = self.child.try_wait().context("lost the supervisor")?;
            let supervisor = self.own_supervisor()?;
            if let Some(url) = supervisor
                .as_ref()
                .and_then(|own| own.control_url.as_deref())
            {
                self.announce_dashboard(url);
            }
            self.relay.copy()?;
            if let Some(status) = ended {
                return Ok(Startup::Ended(status));
            }
            if supervisor.is_some_and(|own| own.is_started) {
                return Ok(Startup::Started);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Stops the supervisor after an interruption, whatever it was doing.
    async fn abort(&mut self, patience: Duration) -> Result<()> {
        while self.child.try_wait()?.is_none() {
            // Nothing to stop until it holds the lock, and a lock held by
            // another supervisor is not ours to end.
            if self.own_supervisor()?.is_some() {
                stop_supervisor(&self.base_dir, &self.scope, patience).await?;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        self.relay.copy()?;
        Ok(())
    }

    /// What the lock says of the supervisor this launch started, once it holds
    /// it.
    fn own_supervisor(&self) -> Result<Option<SupervisorIdentity>> {
        Ok(SupervisorLock::inspect(&self.base_dir, &self.scope)?
            .map(|status| status.identity)
            .filter(|identity| identity.pid == self.child.id()))
    }

    /// Prints the address of the dashboard, once. The supervisor leaves it to
    /// the launcher, so that its log does not hold the access token.
    ///
    /// A supervisor that fails at once has already removed its token: there is
    /// no dashboard to open then, and its failure is what gets reported.
    fn announce_dashboard(&mut self, url: &str) {
        if self.is_dashboard_announced {
            return;
        }
        match control_token::read(&self.scope.state_directory(&self.base_dir)) {
            Ok(token) => {
                super::up::print_dashboard_address(url, &token);
                self.is_dashboard_announced = true;
            }
            Err(error) => debug!(error = %format!("{error:#}"), "no control plane token to read"),
        }
    }
}

/// Copies what is appended to the log to the standard output.
struct LogRelay(File);

impl LogRelay {
    fn open(path: &Path) -> Result<Self> {
        File::open(path)
            .map(Self)
            .with_context(|| format!("failed to read {}", path.display()))
    }

    fn copy(&mut self) -> Result<()> {
        let mut appended = Vec::new();
        self.0
            .read_to_end(&mut appended)
            .context("failed to read the supervisor log")?;
        let mut out = io::stdout();
        out.write_all(&appended)
            .and_then(|()| out.flush())
            .context("failed to write the supervisor log")
    }
}

fn refuse_if_supervised(base_dir: &Path, scope: &InstanceScope) -> Result<()> {
    match SupervisorLock::inspect(base_dir, scope)? {
        Some(status) if status.is_live => Err(SupervisorLockError::AlreadyRunning {
            project: scope.effective_name(),
            pid: status.identity.pid,
            control_url: status.identity.control_url,
        }
        .into()),
        _ => Ok(()),
    }
}

/// Empties or creates the log, readable by its owner only on Unix. Opened to
/// append, so that the two outputs of the supervisor never overwrite one
/// another.
fn create_log(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let log = options.open(path)?;
    // Through the path: Windows refuses to truncate a handle opened to append.
    OpenOptions::new().write(true).open(path)?.set_len(0)?;
    Ok(log)
}

fn spawn_supervisor(file: &Path, args: &UpArgs, log: &File) -> Result<Child> {
    let mut command =
        Command::new(std::env::current_exe().context("failed to locate the lightshuttle binary")?);
    command
        .arg("--file")
        .arg(std::path::absolute(file)?)
        .arg("__supervise")
        .args(args.to_command_line())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    spawn_detached(&mut command).context("failed to start the supervisor")
}

/// The child leaves the session of the terminal itself, see
/// [`leave_the_terminal`].
#[cfg(unix)]
fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    command.spawn()
}

/// Starts `command` out of reach of the terminal: no shared console, its own
/// process group, and outside the job that wraps the terminal when that job
/// allows it.
///
/// The console is hidden rather than absent. The native processes of the stack
/// inherit it; without one, each would open a window of its own.
#[cfg(windows)]
fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const DETACHED: u32 = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;

    match command
        .creation_flags(DETACHED | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            eprintln!(
                "warning: this terminal keeps its programs in a job; the stack will stop with it"
            );
            command.creation_flags(DETACHED).spawn()
        }
        outcome => outcome,
    }
}

/// Puts this process, the supervisor, in a session of its own, so that closing
/// the terminal does not hang it up and Ctrl-C there does not reach it.
#[cfg(unix)]
pub(crate) fn leave_the_terminal() -> Result<()> {
    nix::unistd::setsid()
        .map(drop)
        .context("`__supervise` is internal; run `lightshuttle up --detach`")
}

/// Already done by the way the launcher starts this process.
#[cfg(windows)]
#[allow(clippy::unnecessary_wraps, reason = "same signature as on Unix")]
pub(crate) fn leave_the_terminal() -> Result<()> {
    Ok(())
}

/// Descriptors are closed on `exec` on Unix, so the supervisor never holds the
/// output of the launcher.
#[cfg(unix)]
#[allow(clippy::unnecessary_wraps, reason = "same signature as on Windows")]
fn release_inherited_output() -> Result<()> {
    Ok(())
}

/// Replaces the standard handles of the launcher by copies a child does not
/// inherit.
///
/// Windows hands every inheritable handle to a child, whatever its own
/// standard handles are. A program that reads the output of `up --detach`
/// through a pipe would otherwise wait for its end until the stack stops.
#[cfg(windows)]
fn release_inherited_output() -> Result<()> {
    use filedescriptor::{FileDescriptor, StdioDescriptor};
    use std::os::windows::io::AsRawHandle;

    let mut originals = vec![
        FileDescriptor::redirect_stdio(&io::stdin(), StdioDescriptor::Stdin)?,
        FileDescriptor::redirect_stdio(&io::stdout(), StdioDescriptor::Stdout)?,
        FileDescriptor::redirect_stdio(&io::stderr(), StdioDescriptor::Stderr)?,
    ];
    // Two outputs sent to the same place share one handle, closed once.
    while let Some(original) = originals.pop() {
        let is_shared = originals
            .iter()
            .any(|other| other.as_raw_handle() == original.as_raw_handle());
        if is_shared {
            std::mem::forget(original);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_log_starts_empty_and_appends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(LOG_FILE_NAME);
        std::fs::write(&path, "previous run").expect("old log");

        let mut log = create_log(&path).expect("log");
        let mut other = log.try_clone().expect("clone");
        log.write_all(b"out ").expect("write");
        other.write_all(b"err").expect("write");

        assert_eq!(std::fs::read_to_string(&path).expect("read"), "out err");
    }
}
