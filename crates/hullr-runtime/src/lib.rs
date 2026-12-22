//! Lean Linux container runtime: namespaces, overlayfs, a per-container
//! shim, pasta/slirp4netns networking, qemu binfmt emulation, best-effort
//! cgroup v2. No daemon: each container's detached `__shim` owns it, and
//! every method here works from the files in the container dir.
//!
//! Modules: `shim` (supervisor), `init` (namespaces + pid 1), `mounts`
//! (rootfs), `ns` (user namespaces, setns), `net`, `exec`, `sandbox`,
//! `emulation`, `cgroup` (with `cgroup_path` for where helpers sit),
//! `stats`, `state` (layout + persisted state), `user` (passwd/group), `util`.
//!
//! On non-Linux every call returns `Error::Unsupported` (macOS runs the
//! engine inside a Linux VM).

#![cfg_attr(not(target_os = "linux"), allow(unused_variables, dead_code))]

pub mod caps;
pub mod emulation;
pub mod dns;
pub mod net;
pub mod state;
pub mod user;

mod cgroup_path;
#[cfg(target_os = "linux")]
mod cgroup;
#[cfg(target_os = "linux")]
mod exec;
#[cfg(target_os = "linux")]
mod init;
#[cfg(target_os = "linux")]
mod mounts;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod netlink;
#[cfg(target_os = "linux")]
mod ns;
#[cfg(target_os = "linux")]
mod runtime;
#[cfg(target_os = "linux")]
mod sandbox;
#[cfg(target_os = "linux")]
mod shim;
#[cfg(target_os = "linux")]
mod stats;
#[cfg(target_os = "linux")]
mod util;

use hullr_core::{
    ExecSpec, LogStream, NetworkMode, Platform, PortMapping, RestartPolicy, Result, Stats,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::net::UnixStream;

/// Call first thing in `main`, before any threads or tokio. If the process
/// was re-exec'd as an internal helper (`__shim`, `__init`, `__exec`,
/// `__sandbox`), runs it and returns its exit code; otherwise `None`.
pub fn hidden_entry() -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let role = args.get(1)?.to_str()?;
        let arg = |i: usize| args.get(i).map(PathBuf::from).unwrap_or_default();
        let code = match role {
            "__shim" => shim::main(&arg(2), args.iter().skip(3).any(|a| a == "--wait-attach")),
            "__init" => init::main(&arg(2)),
            "__exec" => {
                let pid = args.get(3).and_then(|p| p.to_str()?.parse().ok()).unwrap_or(0);
                exec::main(&arg(2), pid)
            }
            "__sandbox" => sandbox::main(&arg(2)),
            "__rm" => runtime::rm_main(&arg(2)),
            _ => return None,
        };
        Some(code)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Move shims, sandbox holders and their helpers out of a systemd unit
/// cgroup. The next start of the service then does not warn about processes
/// left behind from the previous run. Best effort: a failure leaves the
/// containers running where they are.
#[cfg(target_os = "linux")]
pub fn rehome_survivors(containers: &std::path::Path, sandboxes: &std::path::Path) {
    runtime::rehome_survivors(containers, sandboxes);
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// `Paths::containers()`
    pub containers_dir: PathBuf,
    /// `Paths::sandboxes()`
    pub sandboxes_dir: PathBuf,
    /// The hullr binary to re-exec for helpers (usually current_exe()).
    pub exe: PathBuf,
}

pub use hullr_core::{DeviceMapping, ResolvedMount, RunStep};

/// Fully resolved container config (engine already merged image config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSpec {
    pub id: String,
    pub hostname: String,
    /// Flattened image rootfs, read-only lower layer.
    pub lower: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
    pub user: Option<String>,
    pub mounts: Vec<ResolvedMount>,
    pub ports: Vec<PortMapping>,
    pub network: NetworkMode,
    pub extra_hosts: Vec<(String, String)>,
    pub tty: bool,
    pub interactive: bool,
    pub platform: Platform,
    pub restart: RestartPolicy,
    pub stop_signal: Option<String>,
    pub memory_limit: Option<u64>,
    pub cpus: Option<f64>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub cap_drop: Vec<String>,
    #[serde(default)]
    pub devices: Vec<DeviceMapping>,
    #[serde(default)]
    pub shm_size: Option<u64>,
    #[serde(default)]
    pub group_add: Vec<String>,
    /// Address on the sandbox bridge (`NetworkMode::Sandbox`).
    #[serde(default)]
    pub ip: Option<String>,
    /// Further sandbox networks (each with its address) linked after the
    /// primary one.
    #[serde(default)]
    pub networks: Vec<hullr_core::NetworkAttach>,
    /// Set `PR_SET_NO_NEW_PRIVS` for the container and its execs.
    #[serde(default)]
    pub no_new_privileges: bool,
    /// Skip masking /proc and /sys paths (`systempaths=unconfined`).
    #[serde(default)]
    pub unmask_paths: bool,
    /// Peers resolve through the sandbox's DNS server (`dns` then holds its
    /// address); otherwise the engine writes them into /etc/hosts.
    #[serde(default)]
    pub embedded_dns: bool,
    /// resolv.conf nameservers; empty means derived from the host's.
    #[serde(default)]
    pub dns: Vec<String>,
    /// resolv.conf search domains; empty means the host's.
    #[serde(default)]
    pub dns_search: Vec<String>,
    /// resolv.conf options; empty means the host's.
    #[serde(default)]
    pub dns_options: Vec<String>,
    /// Only on internal networks: no pasta/slirp, so no outbound traffic.
    #[serde(default)]
    pub internal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Created,
    Running,
    Restarting,
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeState {
    pub status: Status,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub restart_count: u32,
    /// Stopped via stop/kill (restart policy must not restart it).
    pub stopped_by_user: bool,
}

/// A sandbox network as found on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxInfo {
    pub name: String,
    /// Second octet of its subnet (`10.<n>.0.0/16`).
    pub subnet: u8,
    /// Its bridge holder is alive.
    pub running: bool,
    /// Its holder serves DNS.
    #[serde(default)]
    pub dns: bool,
}

/// How to start a sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxOpts {
    /// Wanted subnet; the current one (else a free one) when unset.
    pub subnet: Option<u8>,
    /// Second octet free subnets are searched from.
    pub first: u8,
    /// Replace a running sandbox whose holder has no DNS server (only safe
    /// when no container uses it).
    pub replace_without_dns: bool,
}

impl Default for SandboxOpts {
    fn default() -> Self {
        Self { subnet: None, first: hullr_core::SANDBOX_SUBNET_FIRST, replace_without_dns: false }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub rootless: bool,
    pub overlay: bool,
    /// pasta or slirp4netns found (private networking + port publishing).
    pub user_networking: bool,
    pub cgroups: bool,
    /// Foreign platforms runnable now (binfmt registered).
    pub emulated: Vec<Platform>,
    pub warnings: Vec<String>,
}

pub struct Runtime {
    #[allow(dead_code)]
    cfg: RuntimeConfig,
    #[cfg(target_os = "linux")]
    tracker: stats::Tracker,
}

#[cfg(not(target_os = "linux"))]
fn unsupported<T>() -> Result<T> {
    Err(hullr_core::Error::Unsupported("containers run only on Linux (use the hullr VM)".into()))
}

/// Dispatch to the Linux implementation, or fail elsewhere.
macro_rules! imp {
    ($e:expr) => {{
        #[cfg(target_os = "linux")]
        {
            $e
        }
        #[cfg(not(target_os = "linux"))]
        {
            unsupported()
        }
    }};
}

impl Runtime {
    pub fn new(cfg: RuntimeConfig) -> Result<Self> {
        Ok(Self {
            cfg,
            #[cfg(target_os = "linux")]
            tracker: stats::Tracker::default(),
        })
    }
    pub fn capabilities(&self) -> Capabilities {
        #[cfg(target_os = "linux")]
        {
            runtime::capabilities(self)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Capabilities::default()
        }
    }
    /// Persist the spec and prepare the container dir.
    pub fn create(&self, spec: &RunSpec) -> Result<()> {
        imp!(runtime::create(self, spec))
    }
    /// Spawn the detached shim, which owns the container process, writes the
    /// log file, applies the restart policy, and serves attach. Returns once
    /// the process is running (or waiting for attach) or failed to start.
    pub async fn start(&self, id: &str, wait_for_attach: bool) -> Result<()> {
        imp!(runtime::start(self, id, wait_for_attach).await)
    }
    pub fn state(&self, id: &str) -> Result<RuntimeState> {
        imp!(runtime::state(self, id))
    }
    /// Resolves when the container has exited for good (no pending restart).
    pub async fn wait(&self, id: &str) -> Result<i32> {
        imp!(runtime::wait(self, id).await)
    }
    pub fn kill(&self, id: &str, signal: i32) -> Result<()> {
        imp!(runtime::kill(self, id, signal))
    }
    /// stop signal, then SIGKILL after `timeout_secs`.
    pub async fn stop(&self, id: &str, timeout_secs: u32) -> Result<()> {
        imp!(runtime::stop(self, id, timeout_secs).await)
    }
    /// Frame stream (`hullr_core::stream`) to the main process stdio.
    pub async fn attach(&self, id: &str) -> Result<UnixStream> {
        imp!(runtime::attach(self, id).await)
    }
    pub async fn exec(&self, id: &str, spec: &ExecSpec) -> Result<UnixStream> {
        imp!(runtime::exec(self, id, spec).await)
    }
    pub fn stats(&self, id: &str) -> Result<Stats> {
        imp!(runtime::stats(self, id))
    }
    /// JSON-lines `hullr_core::LogLine` file.
    pub fn log_path(&self, id: &str) -> PathBuf {
        state::Layout::new(self.cfg.containers_dir.join(id)).log()
    }
    /// Delete a stopped container (unmount + remove its dir).
    pub fn remove(&self, id: &str) -> Result<()> {
        imp!(runtime::remove(self, id))
    }
    /// Ensure a named sandbox network exists; returns its subnet's second
    /// octet (`10.<n>.0.0/16`).
    pub fn ensure_sandbox(&self, name: &str, opts: &SandboxOpts) -> Result<u8> {
        imp!(runtime::ensure_sandbox(self, name, opts))
    }
    /// Address of a sandbox's embedded DNS server, when it runs one.
    pub fn sandbox_dns(&self, name: &str) -> Result<Option<String>> {
        imp!(Ok(sandbox::dns_addr(&sandbox::dir_for(&self.cfg.sandboxes_dir, name)?)))
    }
    /// Replace the names a sandbox's DNS server answers. Takes effect at
    /// once.
    pub fn set_dns_table(&self, name: &str, table: &dns::DnsTable) -> Result<()> {
        dns::write_table(&self.sandbox_dir(name)?, table).map_err(Into::into)
    }
    /// The query counters a sandbox's DNS server last wrote.
    pub fn dns_stats(&self, name: &str) -> Result<Option<hullr_core::DnsStats>> {
        let dir = self.sandbox_dir(name)?;
        Ok(dir.join(dns::STATS).exists().then(|| dns::load_stats(&dir)))
    }
    fn sandbox_dir(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            return Err(hullr_core::Error::Invalid(format!("bad network name '{name}'")));
        }
        Ok(self.cfg.sandboxes_dir.join(name))
    }
    /// Rewrite a container's `/etc/hosts` with `entries` (name, ip). Takes
    /// effect at once in a running container.
    pub fn set_hosts(&self, id: &str, entries: &[(String, String)]) -> Result<()> {
        imp!(runtime::set_hosts(self, id, entries))
    }
    /// Replace a container's spec (used for its next start) and rewrite its
    /// resolv.conf in place.
    pub fn update_spec(&self, spec: &RunSpec) -> Result<()> {
        imp!(runtime::update_spec(self, spec))
    }
    /// The spec a container was created with (its actual network addresses).
    pub fn run_spec(&self, id: &str) -> Result<RunSpec> {
        imp!(runtime::run_spec(self, id))
    }
    /// Every sandbox network on disk, by name.
    pub fn list_sandboxes(&self) -> Result<Vec<SandboxInfo>> {
        imp!(Ok(sandbox::list(&self.cfg.sandboxes_dir)))
    }
    pub fn remove_sandbox(&self, name: &str) -> Result<()> {
        imp!(runtime::remove_sandbox(self, name))
    }
    /// Run one build step in a writable rootfs dir (no overlay), foreground,
    /// Streams output; returns exit code.
    pub async fn run_in_rootfs(
        &self,
        rootfs: &Path,
        step: RunStep,
        platform: &Platform,
        output: &(dyn Fn(LogStream, &[u8]) + Send + Sync),
    ) -> Result<i32> {
        #[cfg(not(target_os = "linux"))]
        let _ = (rootfs, step, platform, output);
        imp!(runtime::run_in_rootfs(self, rootfs, step, platform, output).await)
    }
    /// Delete a tree that may hold files owned by subordinate ids.
    pub fn remove_tree(&self, dir: &Path) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        let _ = dir;
        imp!(runtime::remove_tree(&self.cfg.exe, dir))
    }
}

/// Register qemu-user binfmt handlers (needs root). Returns enabled arches.
pub fn enable_emulation() -> Result<Vec<String>> {
    imp!(emulation::enable())
}

/// Map a signal name (`SIGTERM`, `TERM`, `15`) to its number.
pub fn parse_signal(s: &str) -> Result<i32> {
    let s = s.trim().to_ascii_uppercase();
    let s = s.strip_prefix("SIG").unwrap_or(&s);
    if let Ok(n) = s.parse() {
        return Ok(n);
    }
    Ok(match s {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "KILL" => 9,
        "USR1" => 10,
        "USR2" => 12,
        "TERM" => 15,
        "STOP" => 19,
        "CONT" => 18,
        "WINCH" => 28,
        _ => return Err(hullr_core::Error::Invalid(format!("unknown signal '{s}'"))),
    })
}
