//! Background services that run hullr, so `hullr update` can stop them
//! before swapping files and start them again afterwards.
//!
//! Linux: systemd units installed by `hullr daemon install`, or a daemon from
//! `hullr daemon start`. Stopping either leaves containers running (their
//! shims are separate processes). macOS: the VM; stopping it stops every
//! container inside, and ones with a restart policy come back when the
//! guest's daemon starts.

use super::daemon::{self, quote, Service};
use crate::cli::Global;
use crate::connect::exe;
use anyhow::{bail, Result};
use hullr_core::paths::Paths;
use hullr_core::Api;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The launchd label from `daemon::launchd_plist`.
const LAUNCHD_LABEL: &str = "dev.hullr.vm";

/// A service running this hullr.
#[derive(Debug, Clone, PartialEq)]
pub enum Running {
    /// A systemd unit whose `ExecStart` is this binary (Linux).
    Unit(Service),
    /// A daemon started with `hullr daemon start` (Linux).
    Daemon,
    /// The VM (macOS); `launchd` when the launch agent manages it.
    Vm { launchd: bool },
}

/// Names (without `.service`) of the units in `dir` that run `exe` as the
/// daemon, matching the `ExecStart=` line `daemon install` writes.
pub fn units_in(dir: &Path, exe: &Path) -> Vec<String> {
    let want = format!("ExecStart={} daemon run", quote(&exe.to_string_lossy()));
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.strip_suffix(".service")?.to_string();
            let text = std::fs::read_to_string(&path).ok()?;
            text.lines().any(|l| l.trim() == want).then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// Whether systemd reports the unit as active.
fn is_active(s: &Service) -> bool {
    let mut cmd = Command::new("systemctl");
    if !s.system {
        cmd.arg("--user");
    }
    cmd.args(["is-active", "--quiet", &s.unit()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false)
}

/// Find the services currently running `exe`.
pub async fn detect(paths: &Paths, g: &Global, exe: &Path) -> Vec<Running> {
    if cfg!(target_os = "macos") {
        if hullr_vm::status(paths) == hullr_vm::VmStatus::Stopped {
            return vec![];
        }
        let agent = Service { name: "hullr".into(), system: false, run_as: None, group: None };
        let launchd = agent.path().map(|p| p.exists()).unwrap_or(false);
        return vec![Running::Vm { launchd }];
    }
    let mut dirs = vec![(PathBuf::from("/etc/systemd/system"), true)];
    if let Some(c) = dirs::config_dir() {
        dirs.push((c.join("systemd/user"), false));
    }
    let mut found = Vec::new();
    for (dir, system) in dirs {
        for name in units_in(&dir, exe) {
            let s = Service { name, system, run_as: None, group: None };
            if is_active(&s) {
                found.push(Running::Unit(s));
            }
        }
    }
    // A unit's daemon writes the same pid file, so only look when none ran.
    if found.is_empty()
        && paths.daemon_pid().exists()
        && hullr_api::Client::new(daemon::socket(g, paths)).ping().await
    {
        found.push(Running::Daemon);
    }
    found
}

/// Fail early when a system unit needs restarting and we are not root.
pub fn check_permission(found: &[Running]) -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    for r in found {
        if let Running::Unit(s) = r {
            if s.system && !root {
                bail!("{} is a system service; run `sudo hullr update`", s.unit());
            }
        }
    }
    Ok(())
}

/// Names of the running containers, for the macOS warning. `None` when
/// they can't be listed.
pub async fn running_containers(g: &Global, paths: &Paths) -> Option<Vec<String>> {
    let client = hullr_api::Client::new(daemon::socket(g, paths));
    let list = client.list_containers(false).await.ok()?;
    Some(list.into_iter().map(|c| c.name).collect())
}

/// What will happen to each service, for the user to read before saying yes.
/// `containers` is only used for the VM.
pub fn describe(found: &[Running], containers: Option<&[String]>) -> Vec<String> {
    const VM: &str = "The hullr VM will be stopped and started again after the update.";
    found
        .iter()
        .map(|r| match r {
            Running::Unit(s) => format!(
                "The {} service {} will be stopped and started again after the update. Containers keep running.",
                if s.system { "system" } else { "user" },
                s.unit()
            ),
            Running::Daemon => {
                "The hullr daemon will be stopped and started again after the update. Containers keep running.".into()
            }
            Running::Vm { .. } => match containers {
                Some([]) => format!("{VM} No containers are running."),
                Some(names) => format!(
                    "{VM} These running containers will stop: {}. Ones with a restart policy start again with the VM.",
                    names.join(", ")
                ),
                None => format!("{VM} Running containers will stop; ones with a restart policy start again with the VM."),
            },
        })
        .collect()
}

/// Stop every service in `found`.
pub async fn stop(found: &[Running], paths: &Paths, g: &Global) -> Result<()> {
    for r in found {
        match r {
            Running::Unit(s) => {
                s.systemctl(&["stop", &s.unit()])?;
                println!("Stopped {}", s.unit());
            }
            Running::Daemon => {
                daemon::stop(paths, g).await?;
            }
            Running::Vm { .. } => {
                hullr_vm::stop(paths).await?;
                println!("hullr VM stopped");
            }
        }
    }
    Ok(())
}

/// Start every service in `found` again (now on the installed binary).
pub async fn start(found: &[Running], paths: &Paths, g: &Global) -> Result<()> {
    for r in found {
        match r {
            Running::Unit(s) => {
                s.systemctl(&["start", &s.unit()])?;
                println!("Started {}", s.unit());
            }
            Running::Daemon => {
                daemon::start(paths, g).await?;
            }
            Running::Vm { launchd: true } => {
                // -k also replaces a VM launchd may have respawned meanwhile.
                // SAFETY: getuid has no preconditions.
                let uid = unsafe { libc::getuid() };
                daemon::sh("launchctl", &["kickstart", "-k", &format!("gui/{uid}/{LAUNCHD_LABEL}")])?;
                wait_up(&daemon::socket(g, paths), Duration::from_secs(60)).await?;
                println!("hullr VM running");
            }
            Running::Vm { launchd: false } => {
                hullr_vm::ensure_running(paths, &exe()).await?;
                println!("hullr VM running");
            }
        }
    }
    Ok(())
}

/// Wait for the API socket to answer.
async fn wait_up(sock: &Path, limit: Duration) -> Result<()> {
    let client = hullr_api::Client::new(sock);
    let deadline = tokio::time::Instant::now() + limit;
    while tokio::time::Instant::now() < deadline {
        if client.ping().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("the hullr VM did not come back within {}s; check `hullr vm status`", limit.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, exe: &str) {
        let unit = daemon::systemd_unit(Path::new(exe), false, None, None);
        std::fs::write(dir.join(name), unit).unwrap();
    }

    #[test]
    fn finds_units_running_this_binary() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "hullr.service", "/usr/local/bin/hullr");
        write(dir.path(), "spaced.service", "/opt/my hullr/bin/hullr");
        write(dir.path(), "other.service", "/usr/bin/hullr");
        write(dir.path(), "hullr.service.bak", "/usr/local/bin/hullr");
        std::fs::write(dir.path().join("nginx.service"), "[Service]\nExecStart=/usr/sbin/nginx\n").unwrap();
        assert_eq!(units_in(dir.path(), Path::new("/usr/local/bin/hullr")), vec!["hullr"]);
        assert_eq!(units_in(dir.path(), Path::new("/opt/my hullr/bin/hullr")), vec!["spaced"]);
        assert!(units_in(dir.path(), Path::new("/nowhere/hullr")).is_empty());
        assert!(units_in(Path::new("/no/such/dir"), Path::new("/usr/bin/hullr")).is_empty());
    }

    #[test]
    fn describes_what_will_happen() {
        let unit = Running::Unit(Service { name: "hullr".into(), system: true, run_as: None, group: None });
        let lines = describe(&[unit, Running::Daemon], None);
        assert!(lines[0].contains("system service hullr.service") && lines[0].contains("keep running"));
        assert!(lines[1].contains("hullr daemon") && lines[1].contains("keep running"));

        let vm = [Running::Vm { launchd: false }];
        assert!(describe(&vm, Some(&[])).join("").contains("No containers are running"));
        let names = ["web".to_string(), "db".to_string()];
        let s = describe(&vm, Some(&names)).join("");
        assert!(s.contains("will stop: web, db") && s.contains("restart policy"), "{s}");
        assert!(describe(&vm, None).join("").contains("Running containers will stop"));
    }

    #[test]
    fn system_units_need_root() {
        let system = Running::Unit(Service { name: "hullr".into(), system: true, run_as: None, group: None });
        let user = Running::Unit(Service { name: "hullr".into(), system: false, run_as: None, group: None });
        assert!(check_permission(&[user, Running::Daemon, Running::Vm { launchd: true }]).is_ok());
        // SAFETY: geteuid has no preconditions.
        let root = unsafe { libc::geteuid() } == 0;
        let r = check_permission(&[system]);
        assert_eq!(r.is_ok(), root);
        if let Err(e) = r {
            assert!(e.to_string().contains("sudo hullr update"));
        }
    }
}
