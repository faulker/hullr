//! `hullr daemon ...`: optional background service.
//!
//! The daemon is a convenience, not a requirement: containers are owned by
//! their shims and outlive both the CLI and the daemon. What the daemon adds
//! is a shared API socket (TUI/GUI/remote), healthchecks, cleanup of `--rm`
//! containers and restoring restart policies at boot.

use crate::cli::{DaemonCmd, Global, ServiceTarget};
use crate::connect::exe;
use anyhow::{bail, Context, Result};
use hullr_core::paths::Paths;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "macos"))]
use std::time::Duration;

pub(super) fn socket(g: &Global, p: &Paths) -> PathBuf {
    g.socket.clone().unwrap_or_else(|| p.socket())
}

pub async fn run(c: DaemonCmd, g: &Global) -> Result<i32> {
    let paths = Paths::from_env();
    match c {
        DaemonCmd::Run { listen } => run_foreground(&paths, g, listen).await,
        DaemonCmd::Start => start(&paths, g).await,
        DaemonCmd::Stop => stop(&paths, g).await,
        DaemonCmd::Status => {
            let up = hullr_api::Client::new(socket(g, &paths)).ping().await;
            println!("{}", if up { "running" } else { "not running" });
            Ok(if up { 0 } else { 3 })
        }
        DaemonCmd::Install { target, unit, force } => {
            // launchd starts the VM on its own, so its boot files must be here first.
            #[cfg(target_os = "macos")]
            crate::connect::ensure_vm_files(&paths, false).await?;
            install(&Service::new(target, unit.run_as, unit.group)?, force)
        }
        DaemonCmd::Print { target, unit } => print(&Service::new(target, unit.run_as, unit.group)?),
        DaemonCmd::Uninstall { target } => uninstall(&Service::new(target, None, None)?),
    }
}

#[cfg(target_os = "macos")]
async fn run_foreground(_paths: &Paths, _g: &Global, _listen: Vec<String>) -> Result<i32> {
    bail!("on macOS the daemon runs inside the hullr VM; use `hullr daemon start` or `hullr vm start`")
}

#[cfg(not(target_os = "macos"))]
async fn run_foreground(paths: &Paths, g: &Global, listen: Vec<String>) -> Result<i32> {
    use std::sync::Arc;
    let listen: Vec<hullr_api::Listen> = if listen.is_empty() {
        vec![hullr_api::Listen::Unix(socket(g, paths))]
    } else {
        listen.iter().map(|l| l.parse()).collect::<hullr_core::Result<_>>()?
    };
    let engine = hullr_engine::Engine::open(paths.clone(), exe(), "daemon")?;
    // Helpers started by the previous daemon are still in this cgroup.
    // Move them now so the next start does not warn about leftovers.
    hullr_runtime::rehome_survivors(&paths.containers(), &paths.sandboxes());
    hullr_core::paths::write_atomic(&paths.daemon_pid(), std::process::id().to_string().as_bytes())?;
    // In the background: restores retry with backoff and must not hold up the socket.
    {
        let engine = engine.clone();
        tokio::spawn(async move { engine.restore_restart_policies().await });
    }
    tokio::spawn(hullr_engine::health_loop(engine.clone()));
    let api: Arc<dyn hullr_core::Api> = engine;
    let mut tasks = Vec::new();
    for l in listen {
        eprintln!("hullr daemon listening on {l:?}");
        let api = api.clone();
        tasks.push(tokio::spawn(async move { hullr_api::serve(api, l).await }));
    }
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result = tokio::select! {
        _ = term.recv() => Ok(0),
        _ = tokio::signal::ctrl_c() => Ok(0),
        r = futures::future::select_all(tasks) => match r.0 {
            Ok(Err(e)) => Err(anyhow::Error::from(e)),
            Ok(Ok(())) => Ok(0),
            Err(e) => Err(anyhow::anyhow!("listener task failed: {e}")),
        },
    };
    let _ = std::fs::remove_file(socket(g, paths));
    let _ = std::fs::remove_file(paths.daemon_pid());
    eprintln!("hullr daemon stopped (containers keep running)");
    result
}

#[cfg(target_os = "macos")]
pub(super) async fn start(paths: &Paths, _g: &Global) -> Result<i32> {
    let sock = crate::connect::start_vm(paths).await?;
    println!("hullr VM running; API at {}", sock.display());
    Ok(0)
}

#[cfg(not(target_os = "macos"))]
pub(super) async fn start(paths: &Paths, g: &Global) -> Result<i32> {
    use std::os::unix::process::CommandExt;
    let sock = socket(g, paths);
    let client = hullr_api::Client::new(&sock);
    if client.ping().await {
        println!("already running");
        return Ok(0);
    }
    paths.ensure()?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths.root.join("daemon.log"))?;
    let mut cmd = std::process::Command::new(exe());
    cmd.args(["daemon", "run"]);
    if let Some(s) = &g.socket {
        cmd.arg("--socket").arg(s);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // SAFETY: setsid in the child before exec detaches it from our session.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("spawning the daemon")?;
    for _ in 0..50 {
        if client.ping().await {
            println!("hullr daemon started");
            return Ok(0);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("the daemon did not come up; see {}", paths.root.join("daemon.log").display())
}

#[cfg(target_os = "macos")]
pub(super) async fn stop(paths: &Paths, _g: &Global) -> Result<i32> {
    hullr_vm::stop(paths).await?;
    println!("hullr VM stopped");
    Ok(0)
}

#[cfg(not(target_os = "macos"))]
pub(super) async fn stop(paths: &Paths, g: &Global) -> Result<i32> {
    let Ok(pid) = std::fs::read_to_string(paths.daemon_pid()) else {
        println!("not running");
        return Ok(0);
    };
    let pid: i32 = pid.trim().parse().context("bad pid file")?;
    // SAFETY: signalling a pid we recorded; ESRCH just means it is gone.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let client = hullr_api::Client::new(socket(g, paths));
    for _ in 0..50 {
        if !client.ping().await {
            println!("hullr daemon stopped");
            return Ok(0);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("daemon (pid {pid}) did not stop")
}

const PLIST: &str = "dev.hullr.vm.plist";

/// A resolved `daemon install|print|uninstall` target.
#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    /// Unit name without `.service`.
    pub name: String,
    /// True for a system unit in /etc/systemd/system.
    pub system: bool,
    /// `User=` for a system unit; `None` runs it as root (or as you for a user unit).
    pub run_as: Option<String>,
    /// `Group=` for a system unit. The daemon creates its socket (mode 0660)
    /// with this group, so the group's members can use it.
    pub group: Option<String>,
}

impl Service {
    /// Resolve the CLI flags: `--run-as` and `--group` imply `--system`
    /// (user units can't set `Group=`), and the systemd-only flags are
    /// rejected on macOS.
    pub fn new(t: ServiceTarget, run_as: Option<String>, group: Option<String>) -> Result<Self> {
        if let Some(u) = &run_as {
            if u.trim().is_empty() {
                bail!("--run-as needs a user name");
            }
        }
        if let Some(g) = &group {
            if g.trim().is_empty() {
                bail!("--group needs a group name");
            }
        }
        if cfg!(target_os = "macos") && (t.system || run_as.is_some() || group.is_some() || t.name != "hullr") {
            bail!("--system, --run-as, --group and --name are for systemd on Linux; on macOS the VM runs as a launchd agent for you");
        }
        if t.name.is_empty() || t.name.contains('/') {
            bail!("--name must be a plain service name");
        }
        let system = t.system || run_as.is_some() || group.is_some();
        Ok(Self { name: t.name, system, run_as, group })
    }

    /// Check that `--run-as` and `--group` name accounts that exist here.
    fn check_accounts(&self) -> Result<()> {
        if let Some(u) = &self.run_as {
            user_home(u)?;
        }
        if let Some(g) = &self.group {
            group_exists(g)?;
        }
        Ok(())
    }

    pub(super) fn unit(&self) -> String {
        format!("{}.service", self.name)
    }

    /// Path of the unit file (or the launchd plist on macOS).
    pub fn path(&self) -> Result<PathBuf> {
        if cfg!(target_os = "macos") {
            return Ok(dirs::home_dir().context("no home dir")?.join("Library/LaunchAgents").join(PLIST));
        }
        let dir = if self.system {
            PathBuf::from("/etc/systemd/system")
        } else {
            dirs::config_dir().context("no config dir")?.join("systemd/user")
        };
        Ok(dir.join(self.unit()))
    }

    /// Run `systemctl [--user] <args>`.
    pub(super) fn systemctl(&self, args: &[&str]) -> Result<()> {
        let mut a: Vec<&str> = if self.system { vec![] } else { vec!["--user"] };
        a.extend(args);
        sh("systemctl", &a)
    }

    /// The file `install` writes for this service.
    pub fn render(&self, exe: &Path) -> String {
        if cfg!(target_os = "macos") {
            launchd_plist(exe)
        } else {
            systemd_unit(exe, self.system, self.run_as.as_deref(), self.group.as_deref())
        }
    }
}

/// Render the systemd unit. `KillMode=process` is the backstop for container
/// shims, sandbox holders and their network helpers: they move out of this
/// unit's cgroup, and if that move fails they are still not killed when the
/// daemon restarts or stops. A system unit runs as root unless `run_as`
/// names a user, whose own data root (`~/.hullr`) it then uses. `group`
/// becomes the process group, and so the API socket's group.
pub fn systemd_unit(exe: &Path, system: bool, run_as: Option<&str>, group: Option<&str>) -> String {
    let mut out = String::from(
        "[Unit]\nDescription=hullr container daemon\nWants=network-online.target\nAfter=network-online.target\n\n\
         [Service]\nType=simple\n",
    );
    if let Some(u) = run_as {
        out.push_str(&format!("User={}\n", quote(u)));
    }
    if let Some(g) = group {
        out.push_str(&format!("Group={}\n", quote(g)));
    }
    out.push_str(&format!("ExecStart={} daemon run\n", quote(&exe.to_string_lossy())));
    out.push_str("Restart=on-failure\nKillMode=process\n\n[Install]\n");
    out.push_str(if system { "WantedBy=multi-user.target\n" } else { "WantedBy=default.target\n" });
    out
}

/// Escape a unit file value: `%` and `$` are doubled so systemd doesn't
/// expand them, and values with spaces, quotes or backslashes are quoted.
pub(super) fn quote(s: &str) -> String {
    let escaped = s.replace('%', "%%").replace('$', "$$");
    if escaped.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\') {
        format!("\"{}\"", escaped.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        escaped
    }
}

pub fn launchd_plist(exe: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.hullr.vm</string>
  <key>ProgramArguments</key><array><string>{}</string><string>__vm</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Background</string>
</dict>
</plist>
"#,
        exe.display()
    )
}

/// Home directory of a local user, or an error if there's no such user.
pub fn user_home(user: &str) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(user).context("bad user name")?;
    // SAFETY: getpwnam returns null or a pointer to static storage that we
    // copy out of before any other passwd call.
    let pw = unsafe { libc::getpwnam(c.as_ptr()) };
    if pw.is_null() {
        bail!("there's no user named {user} on this machine");
    }
    // SAFETY: pw is non-null and pw_dir is a NUL-terminated string.
    let dir = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) };
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// Fail unless a local group named `group` exists.
pub fn group_exists(group: &str) -> Result<()> {
    let c = std::ffi::CString::new(group).context("bad group name")?;
    // SAFETY: getgrnam returns null or a pointer to static storage; only
    // its nullness is read.
    if unsafe { libc::getgrnam(c.as_ptr()) }.is_null() {
        bail!("there's no group named {group} on this machine (create it with `groupadd {group}`)");
    }
    Ok(())
}

pub(super) fn sh(cmd: &str, args: &[&str]) -> Result<()> {
    let st = std::process::Command::new(cmd).args(args).status().with_context(|| format!("running {cmd}"))?;
    if !st.success() {
        bail!("`{cmd} {}` failed", args.join(" "));
    }
    Ok(())
}

/// Unload a launchd plist if it is loaded. Best effort and silent: launchctl
/// prints "Unload failed: 5: Input/output error" when it was not loaded.
fn launchctl_unload_quiet(plist: &Path) {
    let _ = std::process::Command::new("launchctl")
        .arg("unload")
        .arg(plist)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Turn a permission error on a system unit into a "use sudo" message.
fn permission_hint(e: std::io::Error, s: &Service, path: &Path) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::PermissionDenied && s.system {
        anyhow::anyhow!("no permission to change {}; run with sudo", path.display())
    } else {
        anyhow::Error::new(e).context(format!("changing {}", path.display()))
    }
}

/// `daemon print`: show the unit (or plist) without installing anything.
fn print(s: &Service) -> Result<i32> {
    s.check_accounts()?;
    print!("{}", s.render(&std::fs::canonicalize(exe())?));
    Ok(0)
}

/// `daemon install`: write the unit, then enable and start it.
fn install(s: &Service, force: bool) -> Result<i32> {
    let exe = std::fs::canonicalize(exe())?;
    s.check_accounts()?;
    let home = s.run_as.as_deref().map(user_home).transpose()?;
    let p = s.path()?;
    let replaced = p.exists();
    if replaced && !force {
        bail!("{} already exists; rerun with --force to replace it", p.display());
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| permission_hint(e, s, dir))?;
    }
    std::fs::write(&p, s.render(&exe)).map_err(|e| permission_hint(e, s, &p))?;
    if cfg!(target_os = "macos") {
        launchctl_unload_quiet(&p);
        sh("launchctl", &["load", "-w", &p.to_string_lossy()])?;
        println!("Installed launchd agent {} (the hullr VM starts at login)", p.display());
        return Ok(0);
    }
    s.systemctl(&["daemon-reload"])?;
    s.systemctl(&["enable", "--now", &s.unit()])?;
    if replaced {
        // `enable --now` leaves a running daemon on the old unit.
        s.systemctl(&["restart", &s.unit()])?;
    }
    println!("Installed and started {}", p.display());
    let sock = match (&s.run_as, home) {
        (Some(u), Some(h)) => {
            println!("It runs as {u}, rootless, with its own images and containers.");
            h.join(".hullr/hullr.sock")
        }
        // A root system unit sees the same layout as this (sudo) process.
        _ => Paths::from_env().socket(),
    };
    println!("API socket: {} (use --socket or HULLR_SOCKET from another account)", sock.display());
    if let Some(g) = &s.group {
        println!("The socket belongs to group {g}: members can use it (add one with `usermod -aG {g} <user>`, then log in again).");
        println!("Membership is root-equivalent on this host, like the docker group.");
    }
    println!("Logs: journalctl {}-u {} -f", if s.system { "" } else { "--user " }, s.name);
    if !s.system {
        println!("Tip: `loginctl enable-linger $USER` keeps it running when you are logged out.");
    }
    Ok(0)
}

/// `daemon uninstall`: stop and disable the service and delete its unit.
fn uninstall(s: &Service) -> Result<i32> {
    let p = s.path()?;
    if !p.exists() {
        bail!("{} doesn't exist; nothing to uninstall", p.display());
    }
    if cfg!(target_os = "macos") {
        launchctl_unload_quiet(&p);
        std::fs::remove_file(&p).map_err(|e| permission_hint(e, s, &p))?;
        println!("Removed {}", p.display());
        return Ok(0);
    }
    // Already stopped or disabled is fine; keep going.
    if let Err(e) = s.systemctl(&["disable", "--now", &s.unit()]) {
        eprintln!("Warning: {e}");
    }
    std::fs::remove_file(&p).map_err(|e| permission_hint(e, s, &p))?;
    s.systemctl(&["daemon-reload"])?;
    println!("Removed {}", p.display());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(system: bool, name: &str) -> ServiceTarget {
        ServiceTarget { system, name: name.into() }
    }

    #[test]
    fn unit_keeps_shims_alive() {
        let u = systemd_unit(Path::new("/usr/bin/hullr"), false, None, None);
        assert!(u.contains("ExecStart=/usr/bin/hullr daemon run\n"));
        assert!(u.contains("KillMode=process"));
        assert!(u.contains("WantedBy=default.target\n"));
        assert!(!u.contains("User="));
        assert!(launchd_plist(Path::new("/x/hullr")).contains("<string>__vm</string>"));
    }

    #[test]
    fn system_unit_runs_as_user() {
        let u = systemd_unit(Path::new("/opt/my hullr/hullr"), true, Some("ci"), None);
        assert!(u.contains("User=ci\n"));
        assert!(u.contains("ExecStart=\"/opt/my hullr/hullr\" daemon run\n"));
        assert!(u.contains("WantedBy=multi-user.target\n"));
    }

    #[test]
    fn system_unit_without_run_as_is_root() {
        let u = systemd_unit(Path::new("/usr/bin/hullr"), true, None, None);
        assert!(!u.contains("User="));
        assert!(!u.contains("Group="));
        assert!(u.contains("WantedBy=multi-user.target\n"));
    }

    #[test]
    fn system_unit_sets_the_socket_group() {
        let u = systemd_unit(Path::new("/usr/bin/hullr"), true, None, Some("hullr users"));
        assert!(u.contains("Group=\"hullr users\"\n"));
        assert!(!u.contains("User="));
        let u = systemd_unit(Path::new("/usr/bin/hullr"), true, Some("ci"), Some("docker"));
        let (user, group) = (u.find("User=ci\n").unwrap(), u.find("Group=docker\n").unwrap());
        assert!(user < group && group < u.find("ExecStart=").unwrap(), "both in [Service]");
    }

    #[test]
    fn group_must_name_something_that_exists() {
        let err = Service::new(target(false, "hullr"), None, Some("".into())).unwrap_err();
        assert!(err.to_string().contains("--group"));
        let err = group_exists("no-such-hullr-group").unwrap_err();
        assert!(err.to_string().contains("no group named"));
        // Every unix system has a group for gid 0 ("root" or "wheel").
        assert!(group_exists("root").is_ok() || group_exists("wheel").is_ok());
    }

    #[test]
    fn quote_escapes_specifiers_and_quotes() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote("100%"), "100%%");
        assert_eq!(quote("$HOME"), "$$HOME");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn run_as_must_name_someone() {
        let err = Service::new(target(false, "hullr"), Some(" ".into()), None).unwrap_err();
        assert!(err.to_string().contains("--run-as"));
    }

    #[test]
    fn user_home_finds_root_and_rejects_strangers() {
        assert!(user_home("root").unwrap().is_absolute());
        let err = user_home("no-such-hullr-user").unwrap_err();
        assert!(err.to_string().contains("no user named"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn run_as_implies_system_and_names_the_unit() {
        let s = Service::new(target(false, "hullr-ci"), Some("ci".into()), None).unwrap();
        assert!(s.system);
        assert_eq!(s.path().unwrap(), PathBuf::from("/etc/systemd/system/hullr-ci.service"));
        assert!(s.render(Path::new("/usr/bin/hullr")).contains("User=ci\n"));
        let user = Service::new(target(false, "hullr"), None, None).unwrap();
        assert!(!user.system);
        assert!(user.path().unwrap().ends_with("systemd/user/hullr.service"));
        assert!(Service::new(target(false, "a/b"), None, None).is_err());
        let g = Service::new(target(false, "hullr"), None, Some("docker".into())).unwrap();
        assert!(g.system, "--group implies --system");
        assert!(g.render(Path::new("/usr/bin/hullr")).contains("Group=docker\n"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_rejects_systemd_flags() {
        assert!(Service::new(target(false, "hullr"), Some("ci".into()), None).is_err());
        assert!(Service::new(target(true, "hullr"), None, None).is_err());
        assert!(Service::new(target(false, "other"), None, None).is_err());
        assert!(Service::new(target(false, "hullr"), None, Some("staff".into())).is_err());
        let s = Service::new(target(false, "hullr"), None, None).unwrap();
        assert!(s.path().unwrap().ends_with("Library/LaunchAgents/dev.hullr.vm.plist"));
    }
}
