//! Container command arguments, shared by `hullr X` and `hullr container X`.

use clap::{Args, Subcommand};
use super::{Command, ListArgs};
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct WaitArgs {
    #[arg(required = true)]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct StartArgs {
    /// Attach to output (and stdin with -i)
    #[arg(short, long)]
    pub attach: bool,
    #[arg(short, long)]
    pub interactive: bool,
    #[arg(required = true)]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct StopArgs {
    /// Signal to send instead of the image's stop signal
    #[arg(short, long)]
    pub signal: Option<String>,
    /// Seconds to wait before killing (-1 waits forever)
    #[arg(short, long, alias = "time", default_value_t = 10, allow_negative_numbers = true)]
    pub timeout: i64,
    #[arg(required = true)]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct KillArgs {
    #[arg(short, long, default_value = "KILL")]
    pub signal: String,
    #[arg(required = true)]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct RmArgs {
    /// Kill running containers first
    #[arg(short, long)]
    pub force: bool,
    /// Also remove their anonymous volumes
    #[arg(short, long)]
    pub volumes: bool,
    #[arg(required = true)]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct RenameArgs {
    pub container: String,
    pub name: String,
}

#[derive(Args, Debug, Default)]
pub struct PsArgs {
    /// Include stopped containers
    #[arg(short, long)]
    pub all: bool,
    /// Only the N newest (any state)
    #[arg(short = 'n', long)]
    pub last: Option<usize>,
    /// Only the newest (any state)
    #[arg(short, long)]
    pub latest: bool,
    /// Show sizes
    #[arg(short, long)]
    pub size: bool,
    #[command(flatten)]
    pub list: ListArgs,
}

#[derive(Args, Debug)]
pub struct LogsArgs {
    #[arg(short, long)]
    pub follow: bool,
    /// Number of lines from the end, or `all`
    #[arg(short = 'n', long)]
    pub tail: Option<String>,
    #[arg(short, long)]
    pub timestamps: bool,
    /// Only output since a time (2026-01-31T10:00:00Z, unix seconds) or duration (10m)
    #[arg(long)]
    pub since: Option<String>,
    /// Only output before a time or duration
    #[arg(long)]
    pub until: Option<String>,
    pub container: String,
}

#[derive(Args, Debug)]
pub struct ExecArgs {
    /// Run in the background
    #[arg(short, long, conflicts_with_all = ["interactive", "tty"])]
    pub detach: bool,
    #[arg(short, long)]
    pub interactive: bool,
    #[arg(short, long)]
    pub tty: bool,
    #[arg(short, long = "env")]
    pub env: Vec<String>,
    #[arg(long)]
    pub env_file: Vec<PathBuf>,
    #[arg(short, long)]
    pub workdir: Option<String>,
    #[arg(short, long)]
    pub user: Option<String>,
    pub container: String,
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct AttachArgs {
    pub container: String,
}

#[derive(Args, Debug)]
pub struct PortArgs {
    pub container: String,
    /// PORT[/PROTO]
    pub port: Option<String>,
}

#[derive(Args, Debug)]
pub struct InspectArgs {
    /// Go template or `json`
    #[arg(short, long)]
    pub format: Option<String>,
    /// Include container sizes
    #[arg(short, long)]
    pub size: bool,
    /// Only look for this kind: container, image, volume or network
    #[arg(long = "type", value_parser = ["container", "image", "volume", "network"])]
    pub kind: Option<String>,
    #[arg(required = true)]
    pub targets: Vec<String>,
}

#[derive(Args, Debug)]
pub struct StatsArgs {
    /// Include stopped containers
    #[arg(short, long)]
    pub all: bool,
    /// Go template, `table TEMPLATE` or `json`
    #[arg(long)]
    pub format: Option<String>,
    #[arg(long)]
    pub no_stream: bool,
    /// Do not shorten values
    #[arg(long)]
    pub no_trunc: bool,
    pub containers: Vec<String>,
}

/// Options of the `prune` commands.
#[derive(Args, Debug, Clone, Default)]
pub struct PruneArgs {
    /// until=TIME, label=KEY[=VALUE] or label!=KEY[=VALUE]
    #[arg(long)]
    pub filter: Vec<String>,
    /// Do not ask for confirmation
    #[arg(short, long)]
    pub force: bool,
}

/// `prune` commands that can be widened.
#[derive(Args, Debug, Clone, Default)]
pub struct PruneAllArgs {
    /// Remove everything unused, not just dangling or anonymous objects
    #[arg(short, long)]
    pub all: bool,
    #[command(flatten)]
    pub prune: PruneArgs,
}

#[derive(Subcommand, Debug)]
pub enum ContainerCmd {
    Run(RunArgs),
    Create(RunArgs),
    Start(StartArgs),
    Stop(StopArgs),
    Restart(StopArgs),
    Kill(KillArgs),
    Rm(RmArgs),
    Rename(RenameArgs),
    #[command(alias = "list", alias = "ps")]
    Ls(PsArgs),
    Logs(LogsArgs),
    Exec(ExecArgs),
    Attach(AttachArgs),
    Port(PortArgs),
    Inspect(InspectArgs),
    Stats(StatsArgs),
    Wait(WaitArgs),
    /// Remove all stopped containers
    Prune(PruneArgs),
}

impl ContainerCmd {
    /// The top-level command this is another spelling of. `Prune` has none.
    pub fn top_level(self) -> Result<Command, PruneArgs> {
        Ok(match self {
            Self::Run(a) => Command::Run(a),
            Self::Create(a) => Command::Create(a),
            Self::Start(a) => Command::Start(a),
            Self::Stop(a) => Command::Stop(a),
            Self::Restart(a) => Command::Restart(a),
            Self::Kill(a) => Command::Kill(a),
            Self::Rm(a) => Command::Rm(a),
            Self::Rename(a) => Command::Rename(a),
            Self::Ls(a) => Command::Ps(a),
            Self::Logs(a) => Command::Logs(a),
            Self::Exec(a) => Command::Exec(a),
            Self::Attach(a) => Command::Attach(a),
            Self::Port(a) => Command::Port(a),
            Self::Inspect(a) => Command::Inspect(InspectArgs { kind: Some("container".into()), ..a }),
            Self::Stats(a) => Command::Stats(a),
            Self::Wait(a) => Command::Wait(a),
            Self::Prune(a) => return Err(a),
        })
    }
}

#[derive(Args, Debug, Clone, Default)]
pub struct RunArgs {
    /// Run in the background and print the id
    #[arg(short, long)]
    pub detach: bool,
    /// Keep stdin open
    #[arg(short, long)]
    pub interactive: bool,
    /// Allocate a terminal
    #[arg(short, long)]
    pub tty: bool,
    /// Remove the container when it exits
    #[arg(long)]
    pub rm: bool,
    #[arg(long)]
    pub name: Option<String>,
    /// KEY=VALUE (or KEY to pass through)
    #[arg(short, long = "env")]
    pub env: Vec<String>,
    #[arg(long)]
    pub env_file: Vec<PathBuf>,
    /// HOST:CONTAINER[/udp]
    #[arg(short, long = "publish")]
    pub publish: Vec<String>,
    /// SRC:DST[:ro]
    #[arg(short, long = "volume")]
    pub volume: Vec<String>,
    /// Mount a tmpfs at this path
    #[arg(long)]
    pub tmpfs: Vec<String>,
    #[arg(short, long)]
    pub workdir: Option<String>,
    #[arg(short, long)]
    pub user: Option<String>,
    #[arg(long)]
    pub entrypoint: Option<String>,
    /// e.g. linux/arm64 (runs under emulation if foreign)
    #[arg(long)]
    pub platform: Option<String>,
    /// private (default), host, none, container:NAME or a network name; repeat to join more networks (the first is primary)
    #[arg(long, alias = "net")]
    pub network: Vec<String>,
    /// Extra name peers resolve to this container (repeatable)
    #[arg(long)]
    pub network_alias: Vec<String>,
    /// Address on the primary network
    #[arg(long)]
    pub ip: Option<String>,
    /// Upstream DNS server (repeatable)
    #[arg(long)]
    pub dns: Vec<String>,
    /// resolv.conf search domain (repeatable)
    #[arg(long)]
    pub dns_search: Vec<String>,
    /// resolv.conf option (repeatable)
    #[arg(long)]
    pub dns_option: Vec<String>,
    /// no, always, unless-stopped, on-failure[:N]
    #[arg(long, default_value = "no")]
    pub restart: String,
    #[arg(long)]
    pub hostname: Option<String>,
    /// HOST:IP
    #[arg(long)]
    pub add_host: Vec<String>,
    /// KEY=VALUE
    #[arg(short, long = "label")]
    pub label: Vec<String>,
    /// missing, always, never
    #[arg(long, default_value = "missing")]
    pub pull: String,
    /// Memory limit, e.g. 512m
    #[arg(short, long)]
    pub memory: Option<String>,
    #[arg(long)]
    pub cpus: Option<f64>,
    /// Add a Linux capability, e.g. NET_ADMIN (or ALL)
    #[arg(long)]
    pub cap_add: Vec<String>,
    /// Drop a Linux capability (or ALL)
    #[arg(long)]
    pub cap_drop: Vec<String>,
    /// Expose a host device, e.g. /dev/net/tun[:/dev/net/tun]
    #[arg(long)]
    pub device: Vec<String>,
    /// Size of /dev/shm, e.g. 1g (default 64m)
    #[arg(long)]
    pub shm_size: Option<String>,
    /// Extra supplementary group (name or gid)
    #[arg(long)]
    pub group_add: Vec<String>,
    /// Command that checks health (run by the shell)
    #[arg(long)]
    pub health_cmd: Option<String>,
    /// Time between checks, e.g. 30s
    #[arg(long)]
    pub health_interval: Option<String>,
    /// Time one check may take
    #[arg(long)]
    pub health_timeout: Option<String>,
    /// Failures in a row before unhealthy
    #[arg(long)]
    pub health_retries: Option<u32>,
    /// Startup time during which failures do not count
    #[arg(long)]
    pub health_start_period: Option<String>,
    /// Time between checks during the start period
    #[arg(long)]
    pub health_start_interval: Option<String>,
    /// Turn off the image's healthcheck
    #[arg(long, conflicts_with_all = ["health_cmd", "health_interval", "health_timeout", "health_retries", "health_start_period", "health_start_interval"])]
    pub no_healthcheck: bool,
    pub image: String,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}
