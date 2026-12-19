//! System, daemon and VM command arguments.

use clap::{Args, Subcommand};
use super::{FormatArg, PruneAllArgs};

#[derive(Args, Debug)]
pub struct EventsArgs {
    /// container=, event=, image=, type= or volume= (repeatable)
    #[arg(short, long)]
    pub filter: Vec<String>,
    /// Go template or `json`
    #[arg(long)]
    pub format: Option<String>,
    /// Include events since a time or duration
    #[arg(long)]
    pub since: Option<String>,
    /// Stop at a time or duration
    #[arg(long)]
    pub until: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum SystemCmd {
    /// Show details about the engine
    Info(FormatArg),
    /// Show disk usage
    Df {
        /// Go template, `table TEMPLATE` or `json`
        #[arg(long)]
        format: Option<String>,
        /// List every object
        #[arg(short, long)]
        verbose: bool,
    },
    /// Stream events
    Events(EventsArgs),
    /// Remove stopped containers, dangling images and the build cache
    Prune {
        #[command(flatten)]
        args: PruneAllArgs,
        /// Also remove unused anonymous volumes
        #[arg(long)]
        volumes: bool,
    },
    /// Running images for other CPU architectures
    #[command(subcommand)]
    Emulation(EmulationCmd),
}

#[derive(Subcommand, Debug)]
pub enum EmulationCmd {
    /// Register qemu-user binfmt handlers (Linux, needs root)
    Enable,
    /// Show which foreign platforms can run
    Status,
}

#[derive(Subcommand, Debug)]
pub enum DaemonCmd {
    /// Run the daemon in the foreground
    Run {
        /// unix:/path or vsock:PORT (repeatable)
        #[arg(long)]
        listen: Vec<String>,
    },
    /// Start the daemon in the background
    Start,
    /// Stop the background daemon (containers keep running)
    Stop,
    /// Is the daemon running?
    Status,
    /// Install as a service (systemd on Linux, launchd on macOS)
    Install {
        #[command(flatten)]
        target: ServiceTarget,
        #[command(flatten)]
        unit: ServiceUnit,
        /// Replace an existing unit file
        #[arg(long)]
        force: bool,
    },
    /// Print the unit (or plist) `install` would write, without changing anything
    Print {
        #[command(flatten)]
        target: ServiceTarget,
        #[command(flatten)]
        unit: ServiceUnit,
    },
    /// Stop the service and remove its unit file
    Uninstall {
        #[command(flatten)]
        target: ServiceTarget,
    },
}

/// Which service `daemon install|print|uninstall` act on.
#[derive(Args, Debug)]
pub struct ServiceTarget {
    /// System-wide service instead of per-user (Linux, needs root)
    #[arg(long)]
    pub system: bool,
    /// Service name; the unit is `<NAME>.service` (Linux)
    #[arg(long, default_value = "hullr")]
    pub name: String,
}

/// What the installed service runs as.
#[derive(Args, Debug)]
pub struct ServiceUnit {
    /// User the system service runs as (Linux; implies --system; default: root)
    #[arg(long, value_name = "USER")]
    pub run_as: Option<String>,
    /// Group that owns the API socket; its members can use the daemon (Linux; implies --system)
    #[arg(long, value_name = "GROUP")]
    pub group: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum VmCmd {
    Start,
    Stop,
    /// Stop the VM and start it again (picks up updated VM files and settings)
    Restart,
    Status,
    /// Download this version's VM kernel and initrd (done automatically on first start)
    Install {
        /// Download again even if a copy is already present
        #[arg(long)]
        force: bool,
    },
    /// Show or change VM settings (applies on next start)
    Config {
        #[arg(long)]
        cpus: Option<u32>,
        /// MiB
        #[arg(long)]
        memory: Option<u64>,
        /// GiB
        #[arg(long)]
        disk: Option<u64>,
        #[arg(long)]
        rosetta: Option<bool>,
    },
}
