//! `hullr compose` arguments.

use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Values for `--pull`, as in Docker.
const PULL_VALUES: [&str; 3] = ["always", "missing", "never"];

#[derive(Args, Debug)]
pub struct ComposeArgs {
    /// Compose file(s)
    #[arg(short, long = "file")]
    pub file: Vec<PathBuf>,
    #[arg(short, long = "project-name")]
    pub project_name: Option<String>,
    #[arg(long)]
    pub project_directory: Option<PathBuf>,
    #[command(subcommand)]
    pub command: ComposeCmd,
}

#[derive(Subcommand, Debug)]
pub enum ComposeCmd {
    /// Create and start services
    Up {
        /// Start services in the background and return
        #[arg(short, long)]
        detach: bool,
        /// Build images before starting
        #[arg(long)]
        build: bool,
        /// Recreate containers even if their configuration is unchanged
        #[arg(long)]
        force_recreate: bool,
        /// Don't start dependencies of the named services
        #[arg(long)]
        no_deps: bool,
        /// Pull images before starting: always, missing or never (default: each service's pull_policy)
        #[arg(long, value_parser = PULL_VALUES)]
        pull: Option<String>,
        services: Vec<String>,
    },
    /// Stop and remove services
    Down {
        /// Also remove named volumes
        #[arg(short, long)]
        volumes: bool,
    },
    /// List service containers
    Ps,
    /// Show service output
    Logs {
        #[arg(short, long)]
        follow: bool,
        #[arg(short = 'n', long)]
        tail: Option<usize>,
        services: Vec<String>,
    },
    /// Build service images
    Build {
        /// Always re-pull the base images
        #[arg(long)]
        pull: bool,
        services: Vec<String>,
    },
    /// Pull service images
    Pull {
        /// Skip services that have a build section
        #[arg(long)]
        ignore_buildable: bool,
        services: Vec<String>,
    },
    /// Stop services without removing them
    Stop { services: Vec<String> },
    /// Start stopped services
    Start { services: Vec<String> },
    /// Restart services
    Restart { services: Vec<String> },
    /// Run a one-off command on a service
    Run(ComposeRunArgs),
    /// List projects
    Ls,
    /// Validate and print the merged compose model
    Config {
        /// Output format: yaml or json
        #[arg(long, default_value = "yaml", value_parser = ["yaml", "json"])]
        format: String,
        /// Only validate, print nothing
        #[arg(short, long)]
        quiet: bool,
        /// Print the service names, one per line
        #[arg(long)]
        services: bool,
        /// Print the volume names, one per line
        #[arg(long)]
        volumes: bool,
        /// Write the output to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

/// `hullr compose run` flags.
#[derive(Args, Debug)]
pub struct ComposeRunArgs {
    /// Run in the background and print the container id
    #[arg(short, long)]
    pub detach: bool,
    /// Remove the container when it exits
    #[arg(long)]
    pub rm: bool,
    /// Don't start linked services
    #[arg(long)]
    pub no_deps: bool,
    /// Build the service image before running
    #[arg(long)]
    pub build: bool,
    /// Pull the image before running: always, missing or never (default: the service's pull_policy)
    #[arg(long, value_parser = PULL_VALUES)]
    pub pull: Option<String>,
    /// Container name (default `<project>-<service>-run-<id>`)
    #[arg(long)]
    pub name: Option<String>,
    /// Override the image entrypoint
    #[arg(long)]
    pub entrypoint: Option<String>,
    /// Set environment variables (KEY=VALUE)
    #[arg(short, long = "env")]
    pub env: Vec<String>,
    /// Run as this user
    #[arg(short, long)]
    pub user: Option<String>,
    /// Working directory inside the container
    #[arg(short, long)]
    pub workdir: Option<String>,
    /// Publish the service's ports (off by default, like Docker)
    #[arg(short = 'P', long)]
    pub service_ports: bool,
    /// Don't allocate a TTY
    #[arg(short = 'T', long)]
    pub no_tty: bool,
    pub service: String,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}
