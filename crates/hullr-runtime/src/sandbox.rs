//! Named network sandboxes (compose projects use one per project).
//!
//! `__sandbox <dir>` starts detached and forks a holder process H that
//! enters a user namespace (rootless only) and a new network namespace,
//! creates the bridge `hullr0` there, writes `holder.pid` and then sleeps
//! forever. The parent S just reaps H and exits once it is gone.
//!
//! Containers in `NetworkMode::Sandbox` get their own network namespace
//! (inside H's user namespace when rootless) with a veth pair whose other
//! end is enslaved to H's bridge, so members reach each other by address
//! but never share ports. Outbound traffic and published ports go through
//! each container's own pasta/slirp4netns.
//!
//! Every sandbox owns a subnet (`10.<n>.0.0/16`, recorded in `subnet`) so a
//! container can join several sandboxes with one link per bridge. Rootless,
//! all holders share one user namespace: a container can only enter
//! network namespaces owned by the user namespace it lives in.

use crate::util::{read_line, rt_err, write_all_fd};
use hullr_core::Result;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Bridge name inside every sandbox holder's netns.
pub const BRIDGE: &str = "hullr0";
/// Written by a holder that set up the bridge (absent for old sandboxes).
const BRIDGE_MARKER: &str = "bridge";
/// Second octet of the sandbox subnet (absent for old sandboxes: 89).
const SUBNET_FILE: &str = "subnet";

pub fn holder_pid(dir: &Path) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(dir.join("holder.pid")).ok()?.trim().parse().ok()?;
    crate::state::is_pid_alive(pid).then_some(pid)
}

/// The subnet's second octet of the sandbox at `dir`.
pub fn subnet(dir: &Path) -> u8 {
    std::fs::read_to_string(dir.join(SUBNET_FILE))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(hullr_core::SANDBOX_SUBNET_FIRST)
}

/// Lowest subnet no other sandbox under `sandboxes` uses.
fn free_subnet(sandboxes: &Path, own: &Path) -> Result<u8> {
    let used: Vec<u8> = std::fs::read_dir(sandboxes)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p != own)
        .map(|p| subnet(&p))
        .collect();
    (hullr_core::SANDBOX_SUBNET_FIRST..=254)
        .find(|n| !used.contains(n))
        .ok_or_else(|| rt_err("no free sandbox subnet (too many networks)"))
}

/// A live holder of another sandbox, whose user namespace a new holder
/// joins (rootless).
fn other_holder(sandboxes: &Path, own: &Path) -> Option<u32> {
    std::fs::read_dir(sandboxes).ok()?.flatten().map(|e| e.path()).filter(|p| p != own).find_map(|p| holder_pid(&p))
}

pub fn main(dir: &Path) -> i32 {
    let start = crate::util::take_handoff_fd();
    crate::util::daemonize();
    crate::util::redirect_stdio(Some(&dir.join("sandbox.log")));
    let report = |m: &str| {
        if let Some(f) = &start {
            write_all_fd(f.as_raw_fd(), format!("{m}\n").as_bytes());
        }
    };
    let (ready_r, ready_w) = match nix::unistd::pipe() {
        Ok(p) => p,
        Err(e) => {
            report(&format!("ERR pipe: {e}"));
            return 1;
        }
    };
    // SAFETY: single-threaded (fresh re-exec), so forking is safe.
    let h = unsafe { libc::fork() };
    if h == 0 {
        drop(ready_r);
        let res = (|| -> Result<()> {
            if crate::util::euid() != 0 {
                let peer = dir.parent().and_then(|p| other_holder(p, dir));
                let joined = match peer {
                    Some(pid) => crate::ns::join_userns_of(pid).is_ok(),
                    None => false,
                };
                if !joined {
                    crate::ns::enter_userns(&crate::ns::IdMapping::detect())?;
                }
                crate::ns::become_root();
            }
            nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWNET).map_err(|e| rt_err(format!("unshare net: {e}")))?;
            crate::net::loopback_up().map_err(|e| rt_err(format!("lo up: {e}")))?;
            crate::netlink::bridge_add(BRIDGE)?;
            crate::netlink::link_set(BRIDGE, None, true)?;
            hullr_core::paths::write_atomic(&dir.join(BRIDGE_MARKER), b"1")?;
            hullr_core::paths::write_atomic(&dir.join("holder.pid"), std::process::id().to_string().as_bytes())?;
            Ok(())
        })();
        let msg = match res {
            Ok(()) => "OK\n".to_string(),
            Err(e) => format!("ERR {}\n", crate::init::strip(e)),
        };
        write_all_fd(ready_w.as_raw_fd(), msg.as_bytes());
        drop(ready_w);
        if msg != "OK\n" {
            // SAFETY: exit the failed holder without unwinding.
            unsafe { libc::_exit(1) };
        }
        loop {
            // SAFETY: pause just sleeps until a signal arrives.
            unsafe { libc::pause() };
        }
    }
    drop(ready_w);
    let line = read_line(ready_r.as_raw_fd()).unwrap_or_else(|| "ERR holder died".into());
    if line != "OK" {
        report(&line);
        return 1;
    }
    let _ = std::fs::write(dir.join("sandbox.pid"), std::process::id().to_string());
    report("OK");
    // Reap the holder when it dies (we are its parent), then exit.
    let mut st = 0;
    // SAFETY: blocking waitpid on our own child.
    unsafe { libc::waitpid(h, &mut st, 0) };
    0
}

/// Create the sandbox (its bridge holder) if it is not running and return
/// its subnet. A sandbox left by an older hullr (shared netns, no bridge)
/// is replaced. Creation is serialized so subnets stay unique.
pub fn ensure(exe: &Path, dir: &Path) -> Result<u8> {
    let sandboxes = dir.parent().ok_or_else(|| rt_err("sandbox dir has no parent"))?;
    std::fs::create_dir_all(sandboxes)?;
    let _lock = lock(&sandboxes.join(".lock"))?;
    std::fs::create_dir_all(dir)?;
    if holder_pid(dir).is_some() && sup_alive(dir) {
        if dir.join(BRIDGE_MARKER).exists() {
            return Ok(subnet(dir));
        }
        remove(dir)?;
        std::fs::create_dir_all(dir)?;
    }
    if !dir.join(SUBNET_FILE).exists() {
        let n = free_subnet(sandboxes, dir)?;
        hullr_core::paths::write_atomic(&dir.join(SUBNET_FILE), n.to_string().as_bytes())?;
    }
    let _ = std::fs::remove_file(dir.join("holder.pid"));
    let line = crate::util::spawn_detached(exe, &["__sandbox".as_ref(), dir.as_os_str()], &[], Duration::from_secs(15))?;
    match line.as_str() {
        "OK" => Ok(subnet(dir)),
        l => Err(rt_err(format!("start sandbox: {}", l.strip_prefix("ERR ").unwrap_or(l)))),
    }
}

/// Exclusive flock on `path`, released when the file is dropped.
fn lock(path: &Path) -> Result<std::fs::File> {
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    // SAFETY: valid open fd; blocks until the lock is ours.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(f)
}

fn sup_alive(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("sandbox.pid"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map(crate::state::is_pid_alive)
        .unwrap_or(false)
}

pub fn remove(dir: &Path) -> Result<()> {
    if let Some(h) = holder_pid(dir) {
        // SAFETY: signalling a pid we recorded.
        unsafe { libc::kill(h as i32, libc::SIGKILL) };
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while sup_alive(dir) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = nix::mount::umount2(&dir.join("netns"), nix::mount::MntFlags::MNT_DETACH);
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Every sandbox under `sandboxes`, sorted by name.
pub fn list(sandboxes: &Path) -> Vec<crate::SandboxInfo> {
    let Ok(rd) = std::fs::read_dir(sandboxes) else { return vec![] };
    let mut out: Vec<crate::SandboxInfo> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            Some(crate::SandboxInfo { name, subnet: subnet(&p), running: holder_pid(&p).is_some() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn dir_for(sandboxes: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(hullr_core::Error::Invalid(format!("bad sandbox name '{name}'")));
    }
    Ok(sandboxes.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets_are_unique_and_default_to_the_first() {
        let td = tempfile::tempdir().unwrap();
        let (a, b, c) = (td.path().join("a"), td.path().join("b"), td.path().join("c"));
        std::fs::create_dir_all(&a).unwrap();
        // An old sandbox without a subnet file holds the first subnet.
        assert_eq!(subnet(&a), hullr_core::SANDBOX_SUBNET_FIRST);
        std::fs::create_dir_all(&b).unwrap();
        let nb = free_subnet(td.path(), &b).unwrap();
        assert_eq!(nb, hullr_core::SANDBOX_SUBNET_FIRST + 1);
        std::fs::write(b.join(SUBNET_FILE), nb.to_string()).unwrap();
        assert_eq!(subnet(&b), nb);
        std::fs::create_dir_all(&c).unwrap();
        assert_eq!(free_subnet(td.path(), &c).unwrap(), hullr_core::SANDBOX_SUBNET_FIRST + 2);
        // Its own (stale) entry does not count against it.
        assert_eq!(free_subnet(td.path(), &b).unwrap(), nb);
        let l = list(td.path());
        assert_eq!(l.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(l[1].subnet, nb);
        assert!(l.iter().all(|s| !s.running), "no holders");
    }
}
