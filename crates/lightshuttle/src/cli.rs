//! CLI argument parser definitions.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use lightshuttle_manifest::canonical::parse_duration;

use crate::commands::alias::shell::Shell;

/// Top-level CLI.
#[derive(Debug, Parser)]
#[command(
    name = "lightshuttle",
    version,
    about = "Lightweight dev orchestrator for polyglot teams"
)]
pub struct Cli {
    /// Path to the manifest. Overrides the upward discovery.
    #[arg(long, short = 'f', global = true)]
    pub(crate) file: Option<PathBuf>,

    /// Subcommand to run.
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// All recognised subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Boot the stack and supervise it until interrupted, or in the background
    /// with `--detach`.
    #[command(after_long_help = "Examples:
  # Boot the stack defined by the nearest manifest
  lightshuttle up

  # Start it in the background and get the prompt back
  lightshuttle up --detach

  # Use an explicit manifest and a custom control plane port
  lightshuttle -f stack.yaml up --control-port 8080

  # Run without the bundled OpenTelemetry collector
  lightshuttle up --no-otel")]
    Up {
        /// Return once the stack has started, and keep it running in the
        /// background. Its output goes to
        /// `.lightshuttle/<project>/supervisor.log`, next to the manifest.
        /// Stop it with `lightshuttle down`.
        #[arg(long, short = 'd')]
        detach: bool,

        /// What a foreground and a background run have in common.
        #[command(flatten)]
        args: UpArgs,
    },

    /// Supervisor of a stack started by `up --detach`.
    #[command(name = "__supervise", hide = true)]
    Supervise {
        /// What the launcher was given.
        #[command(flatten)]
        args: UpArgs,
    },

    /// Stop every container and native process managed by this project.
    ///
    /// A running `lightshuttle up` of the project is asked to stop first, and
    /// ends. What a dead one left behind is cleaned up without it.
    ///
    /// Containers are removed and the project network is deleted; native
    /// `process` resources are stopped too. Named volumes are preserved unless
    /// `--volumes` is given, which deletes the data volumes created for the
    /// project's managed resources.
    #[command(after_long_help = "Examples:
  # Stop the whole project, allowing 30s for graceful shutdown
  lightshuttle down --grace 30s

  # Also delete the data of postgres and redis resources
  lightshuttle down --volumes")]
    Down {
        /// SIGTERM-to-SIGKILL grace window per container or process.
        #[arg(long, default_value = "10s", value_parser = parse_duration)]
        grace: Duration,

        /// Also delete the data volumes of managed resources.
        #[arg(long, short = 'v')]
        volumes: bool,
    },

    /// List managed resources and their status.
    #[command(after_long_help = "Examples:
  # List managed resources and their status
  lightshuttle ps")]
    Ps,

    /// Stream logs of a single resource.
    ///
    /// Refused for a `process` resource: its output is held in memory by the
    /// `lightshuttle up` that started it, so read it on that dashboard.
    #[command(after_long_help = "Examples:
  # Show the recent logs of the `api` resource
  lightshuttle logs api

  # Follow the log stream until interrupted
  lightshuttle logs api --follow")]
    Logs {
        /// Resource name as declared in the manifest.
        resource: String,
        /// Follow the log stream until interrupted.
        #[arg(long, short = 'f')]
        follow: bool,
    },

    /// Parse and validate the manifest without starting anything.
    #[command(after_long_help = "Examples:
  # Validate the manifest
  lightshuttle validate

  # Fail on warnings, for continuous integration
  lightshuttle validate --strict")]
    Validate {
        /// Upgrade warnings to errors. Use in continuous integration.
        #[arg(long)]
        strict: bool,
    },

    /// Dump the resolved manifest to stdout as YAML.
    #[command(after_long_help = "Examples:
  # Print the resolved manifest as YAML
  lightshuttle manifest")]
    Manifest,

    /// Restart a single managed resource through the running control
    /// plane. Requires `lightshuttle up` to be active for the same
    /// manifest: its address is read from
    /// `.lightshuttle/<project>/control.url`, next to the manifest.
    #[command(after_long_help = "Examples:
  # Restart the `api` resource and wait for it to become healthy again
  lightshuttle restart api

  # Request the restart and return immediately
  lightshuttle restart api --detach")]
    Restart {
        /// Resource name as declared in the manifest.
        resource: String,

        /// Return immediately after the control plane accepted the
        /// restart request, without waiting for the resource to become
        /// healthy again.
        #[arg(long)]
        detach: bool,
    },

    /// Manage the optional `lsh` shell alias.
    #[command(after_long_help = "Examples:
  # Install the `lsh` alias into your shell's startup file
  lightshuttle alias install

  # Preview what install would do, without writing anything
  lightshuttle alias check

  # Remove the alias
  lightshuttle alias uninstall")]
    Alias {
        /// Action to perform.
        #[command(subcommand)]
        action: AliasAction,
    },

    /// Generate deployment artifacts from the manifest.
    ///
    /// Refused when the manifest declares a `process` resource: a native
    /// process cannot be exported, and every such resource is named at once.
    #[command(after_long_help = "Examples:
  # Generate a docker-compose.yml under ./export/compose
  lightshuttle export compose

  # Generate Kubernetes manifests into a chosen directory, overwriting it
  lightshuttle export kubernetes --output ./k8s --force")]
    Export {
        /// Target format to generate.
        target: ExportTarget,

        /// Output directory. Defaults to `./export/<target>`.
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,

        /// Overwrite a non-empty output directory.
        #[arg(long)]
        force: bool,
    },

    /// Inspect `${env.*}` variable references in the manifest.
    #[command(after_long_help = "Examples:
  # Report which ${env.*} variables are set, defaulted, or missing
  lightshuttle secrets check

  # Check against a specific .env file
  lightshuttle secrets check --env-file .env.prod")]
    Secrets {
        /// Action to perform.
        #[command(subcommand)]
        action: SecretsAction,
    },
}

/// Options of `up`, passed on as they are to a detached supervisor.
#[derive(Debug, Args)]
pub(crate) struct UpArgs {
    /// SIGTERM-to-SIGKILL grace window per resource at shutdown.
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    pub(crate) grace: Duration,

    /// Override the local control plane port. Defaults to
    /// `dashboard.port` from the manifest, or a random free port
    /// picked by the OS.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    pub(crate) control_port: Option<u16>,

    /// Skip the bundled OpenTelemetry collector and the
    /// per-resource `OTEL_*` env injection, even if
    /// `observability.otel.enabled` is `true` (or absent) in the
    /// manifest.
    #[arg(long)]
    pub(crate) no_otel: bool,

    /// Path to a .env file supplying secret values referenced as
    /// `${env.VAR}` in the manifest. An explicit path that does not
    /// exist is an error. The default `.env` is silently skipped
    /// when absent.
    #[arg(long)]
    pub(crate) env_file: Option<PathBuf>,
}

impl UpArgs {
    /// The command line that parses back to these options.
    pub(crate) fn to_command_line(&self) -> Vec<OsString> {
        let mut line = vec![
            "--grace".into(),
            format!("{}ns", self.grace.as_nanos()).into(),
        ];
        if let Some(port) = self.control_port {
            line.extend(["--control-port".into(), port.to_string().into()]);
        }
        if self.no_otel {
            line.push("--no-otel".into());
        }
        if let Some(path) = &self.env_file {
            line.extend(["--env-file".into(), path.into()]);
        }
        line
    }
}

/// Deployment targets the `export` command can generate.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum ExportTarget {
    /// A `docker-compose.yml` file.
    Compose,
    /// Plain Kubernetes manifests, one file per resource.
    Kubernetes,
    /// A Helm chart.
    Helm,
}

/// Actions for the `secrets` subcommand.
#[derive(Debug, Subcommand)]
pub(crate) enum SecretsAction {
    /// Report which `${env.*}` variables are set, defaulted, or missing.
    Check {
        /// Path to a .env file to check against. Defaults to `.env` when
        /// present in the working directory; silently skipped when absent.
        #[arg(long)]
        env_file: Option<PathBuf>,
    },
}

/// Actions for the `alias` subcommand.
#[derive(Debug, Subcommand)]
pub(crate) enum AliasAction {
    /// Add the `lsh` alias to your shell's startup file.
    Install {
        /// Override shell auto-detection.
        #[arg(long)]
        shell: Option<Shell>,

        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },

    /// Report what `install` would do, without writing anything.
    Check {
        /// Override shell auto-detection.
        #[arg(long)]
        shell: Option<Shell>,
    },

    /// Remove the `lsh` alias from your shell's startup file.
    Uninstall {
        /// Override shell auto-detection.
        #[arg(long)]
        shell: Option<Shell>,

        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: impl IntoIterator<Item = OsString>) -> Command {
        Cli::try_parse_from(line).expect("the line parses").command
    }

    #[test]
    fn a_detached_supervisor_gets_the_options_of_up() {
        for options in [
            vec![],
            vec![
                "--grace",
                "1.5s",
                "--control-port",
                "7878",
                "--no-otel",
                "--env-file",
                "my secrets.env",
            ],
        ] {
            let up = ["lightshuttle", "up"].into_iter().chain(options);
            let Command::Up { args, .. } = parse(up.map(OsString::from)) else {
                panic!("up is parsed as another command");
            };

            let line = ["lightshuttle".into(), "__supervise".into()]
                .into_iter()
                .chain(args.to_command_line());
            let Command::Supervise { args: passed_on } = parse(line) else {
                panic!("__supervise is parsed as another command");
            };

            assert_eq!(format!("{args:?}"), format!("{passed_on:?}"));
        }
    }
}
