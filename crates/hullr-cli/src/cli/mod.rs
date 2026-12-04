//! Command line definition. Flags follow Docker's so muscle memory works.

mod compose;
mod container;
mod image;
mod network;
mod system;
mod volume;

pub use compose::*;
pub use container::*;
pub use image::*;
pub use network::*;
pub use system::*;
pub use volume::*;

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "hullr",
    version,
    about = "Lean, friendly containers for macOS and Linux",
    long_about = "hullr runs OCI containers (Docker Hub, GHCR, any registry), builds Dockerfiles and runs compose files.\n\
                  It works with or without its daemon: commands talk to the daemon when one is running, otherwise they do the work themselves.",
    after_help = "Try: hullr run --rm -it alpine sh   |   hullr compose up -d   |   hullr tui"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args, Debug, Clone)]
pub struct Global {
    /// Daemon socket to use instead of the default.
    #[arg(long, global = true, env = "HULLR_SOCKET")]
    pub socket: Option<PathBuf>,
    /// Never use the daemon; do the work in this process (Linux only).
    #[arg(long, global = true)]
    pub no_daemon: bool,
    /// Disable colored output.
    #[arg(long, global = true, env = "NO_COLOR")]
    pub no_color: bool,
}

/// Listing options shared by every command that prints rows.
#[derive(Args, Debug, Clone, Default)]
pub struct ListArgs {
    /// Keep rows matching KEY=VALUE (repeatable)
    #[arg(short, long)]
    pub filter: Vec<String>,
    /// Go template, `table TEMPLATE` or `json`
    #[arg(long)]
    pub format: Option<String>,
    /// Do not shorten values
    #[arg(long)]
    pub no_trunc: bool,
    /// Only print ids
    #[arg(short, long)]
    pub quiet: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create and start a container
    Run(RunArgs),
    /// Create a container without starting it
    Create(RunArgs),
    /// Start stopped containers
    Start(StartArgs),
    /// Stop running containers
    Stop(StopArgs),
    /// Restart containers
    Restart(StopArgs),
    /// Send a signal to running containers
    Kill(KillArgs),
    /// Remove containers
    Rm(RmArgs),
    /// Give a container another name
    Rename(RenameArgs),
    /// List containers
    #[command(alias = "ls")]
    Ps(PsArgs),
    /// Show container output
    Logs(LogsArgs),
    /// Run a command in a running container
    Exec(ExecArgs),
    /// Attach to a running container's main process
    Attach(AttachArgs),
    /// Show published ports
    Port(PortArgs),
    /// Show low-level details of containers, images or volumes (JSON)
    Inspect(InspectArgs),
    /// Live resource usage
    Stats(StatsArgs),
    /// Wait for containers to exit and print their exit codes
    Wait(WaitArgs),
    /// Download an image
    Pull(PullArgs),
    /// Upload an image to its registry
    Push(PushArgs),
    /// List images
    Images(ImagesArgs),
    /// Remove images
    Rmi(RmiArgs),
    /// Give an image another name
    Tag(TagArgs),
    /// Build an image from a Dockerfile
    Build(BuildArgs),
    /// Save credentials for a registry
    Login(LoginArgs),
    /// Forget a registry's credentials
    Logout {
        /// Defaults to Docker Hub
        registry: Option<String>,
    },
    /// Search Docker Hub
    Search(SearchArgs),
    /// Manage containers
    #[command(subcommand)]
    Container(ContainerCmd),
    /// Manage images
    #[command(subcommand)]
    Image(ImageCmd),
    /// Manage volumes
    #[command(subcommand)]
    Volume(VolumeCmd),
    /// Inspect networks
    #[command(subcommand)]
    Network(NetworkCmd),
    /// Build images and manage the build cache
    #[command(subcommand, alias = "buildx")]
    Builder(BuilderCmd),
    /// Multi-container apps from compose files
    Compose(ComposeArgs),
    /// System information and cleanup
    #[command(subcommand)]
    System(SystemCmd),
    /// Same as `system info`
    Info(FormatArg),
    /// Same as `system events`
    Events(EventsArgs),
    /// Show client and engine versions
    Version(FormatArg),
    /// Run or manage the background daemon
    #[command(subcommand)]
    Daemon(DaemonCmd),
    /// Manage the Linux VM (macOS)
    #[command(subcommand)]
    Vm(VmCmd),
    /// Full-screen terminal dashboard
    Tui,
    /// Desktop app
    Gui,
    /// Check GitHub for a newer hullr and install it
    Update(UpdateArgs),
}

#[derive(Args, Debug, Clone, Default)]
pub struct UpdateArgs {
    /// Only report whether an update is available
    #[arg(long)]
    pub check: bool,
    /// Install without asking
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct FormatArg {
    /// Go template or `json`
    #[arg(short, long)]
    pub format: Option<String>,
}

#[cfg(test)]
mod parity_tests;
