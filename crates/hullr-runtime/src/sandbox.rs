//! Named network sandboxes (compose projects use one per project).
//!
//! `__sandbox <dir>` starts detached and forks a holder process H that
//! enters a user namespace (rootless only) and a new network namespace,
//! creates the bridge `hullr0` there with the address `10.<n>.0.1`, writes
//! `holder.pid` and then serves the network's DNS on that address forever
//! (see [`crate::dns`]; upstream queries leave through sockets S opened in
//! the host's network namespace before forking). The parent S just reaps H
//! and exits once it is gone.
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
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Bridge name inside every sandbox holder's netns.
pub const BRIDGE: &str = "hullr0";
/// Written by a holder that set up the bridge (absent for old sandboxes).
const BRIDGE_MARKER: &str = "bridge";
/// Second octet of the sandbox subnet (absent for old sandboxes: 89).
const SUBNET_FILE: &str = "subnet";

pub fn holder_pid(dir: &Path) -> Option<u32> {
    sandbox_pid(dir, "holder.pid")
}

/// The pid in `dir/<file>` if it is a live `__sandbox` process for this
/// sandbox. Pid files survive a reboot, and their pids may by then belong
/// to unrelated processes.
/// Live supervisor and holder pids for this sandbox, cmdline-checked.
pub(crate) fn live_pids(dir: &Path) -> Vec<u32> {
    ["sandbox.pid", "holder.pid"].into_iter().filter_map(|f| sandbox_pid(dir, f)).collect()
}

fn sandbox_pid(dir: &Path, file: &str) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(dir.join(file)).ok()?.trim().parse().ok()?;
    if !crate::state::is_pid_alive(pid) {
        return None;
    }
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    is_sandbox_cmdline(&cmd, dir).then_some(pid)
}

/// Whether a NUL-separated `/proc/<pid>/cmdline` is `... __sandbox <dir>`
/// (the holder is forked without exec, so it shares the cmdline). Only the
/// last path component is compared, so a differently spelled root still
/// matches.
fn is_sandbox_cmdline(cmd: &[u8], dir: &Path) -> bool {
    let args: Vec<&[u8]> = cmd.split(|b| *b == 0).filter(|a| !a.is_empty()).collect();
    let Some(name) = dir.file_name() else { return false };
    let Some(i) = args.iter().position(|a| *a == b"__sandbox") else { return false };
    args.get(i + 1).is_some_and(|d| Path::new(std::ffi::OsStr::from_bytes(d)).file_name() == Some(name))
}

/// The subnet's second octet of the sandbox at `dir`.
pub fn subnet(dir: &Path) -> u8 {
    std::fs::read_to_string(dir.join(SUBNET_FILE))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(hullr_core::SANDBOX_SUBNET_FIRST)
}

/// Subnets the other sandboxes under `sandboxes` use.
fn used_subnets(sandboxes: &Path, own: &Path) -> Result<Vec<u8>> {
    Ok(std::fs::read_dir(sandboxes)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p != own)
        .map(|p| subnet(&p))
        .collect())
}

/// Lowest subnet from `first` that no other sandbox under `sandboxes` uses.
fn free_subnet(sandboxes: &Path, own: &Path, first: u8) -> Result<u8> {
    let used = used_subnets(sandboxes, own)?;
    (first.max(1)..=254)
        .chain(1..first.max(1))
        .find(|n| !used.contains(n))
        .ok_or_else(|| rt_err("no free sandbox subnet (too many networks)"))
}

/// The subnet for the sandbox at `dir`: `want` if no other sandbox has it,
/// else the one it already has, else a free one from `first`.
fn pick_subnet(sandboxes: &Path, dir: &Path, want: Option<u8>, first: u8) -> Result<u8> {
    match want {
        Some(n) if used_subnets(sandboxes, dir)?.contains(&n) => {
            Err(hullr_core::Error::Conflict(format!("subnet 10.{n}.0.0/16 is used by another network")))
        }
        Some(n) => Ok(n),
        None if dir.join(SUBNET_FILE).exists() => Ok(subnet(dir)),
        None => free_subnet(sandboxes, dir, first),
    }
}

/// The DNS server address of the sandbox at `dir`, when its holder runs one.
pub fn dns_addr(dir: &Path) -> Option<String> {
    holder_pid(dir)?;
    let a = std::fs::read_to_string(dir.join(crate::dns::MARKER)).ok()?;
    Some(a.trim().to_string()).filter(|a| !a.is_empty())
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
    // Before the holder is forked, so it is not left in the daemon's cgroup.
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    crate::cgroup::detach_self(&crate::cgroup_path::leaf_name("sb-", &name));
    let report = |m: &str| {
        if let Some(f) = &start {
            write_all_fd(f.as_raw_fd(), format!("{m}\n").as_bytes());
        }
    };
    // Upstream DNS sockets, made while still in the host's network
    // namespace: the holder keeps using them after it leaves.
    let pool = crate::dns::upstream_pool();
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
        let res = (|| -> Result<Option<std::net::UdpSocket>> {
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
            let gw: std::net::Ipv4Addr = hullr_core::sandbox_gateway(subnet(dir)).parse().map_err(|_| rt_err("bad gateway"))?;
            crate::netlink::addr_add_v4(BRIDGE, gw, hullr_core::SANDBOX_PREFIX)?;
            crate::netlink::link_set(BRIDGE, None, true)?;
            hullr_core::paths::write_atomic(&dir.join(BRIDGE_MARKER), b"1")?;
            hullr_core::paths::write_atomic(&dir.join("holder.pid"), std::process::id().to_string().as_bytes())?;
            // A sandbox without DNS still works: members then get their
            // peers in /etc/hosts instead.
            let _ = std::fs::remove_file(dir.join(crate::dns::MARKER));
            let bound = std::net::UdpSocket::bind((gw, 53)).map_err(|e| e.to_string());
            let listen = match (pool.as_ref().map_err(|e| e.to_string()), bound) {
                (Ok(_), Ok(l)) => {
                    hullr_core::paths::write_atomic(&dir.join(crate::dns::MARKER), gw.to_string().as_bytes())?;
                    Some(l)
                }
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("hullr: warning: no embedded DNS for this network: {e}");
                    None
                }
            };
            Ok(listen)
        })();
        let (msg, listen) = match res {
            Ok(l) => ("OK\n".to_string(), l),
            Err(e) => (format!("ERR {}\n", crate::init::strip(e)), None),
        };
        write_all_fd(ready_w.as_raw_fd(), msg.as_bytes());
        drop(ready_w);
        if msg != "OK\n" {
            // SAFETY: exit the failed holder without unwinding.
            unsafe { libc::_exit(1) };
        }
        if let (Some(l), Ok((u4, u6))) = (listen, pool) {
            if let Err(e) = crate::dns::serve(dir, l, u4, u6) {
                eprintln!("hullr: embedded DNS stopped: {e}");
                let _ = std::fs::remove_file(dir.join(crate::dns::MARKER));
            }
        }
        loop {
            // SAFETY: pause just sleeps until a signal arrives.
            unsafe { libc::pause() };
        }
    }
    drop(pool);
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
/// is replaced, and so is one without DNS when `opts.replace_without_dns`
/// (no member uses it). Creation is serialized so subnets stay unique.
pub fn ensure(exe: &Path, dir: &Path, opts: &crate::SandboxOpts) -> Result<u8> {
    let sandboxes = dir.parent().ok_or_else(|| rt_err("sandbox dir has no parent"))?;
    std::fs::create_dir_all(sandboxes)?;
    let _lock = lock(&sandboxes.join(".lock"))?;
    std::fs::create_dir_all(dir)?;
    if holder_pid(dir).is_some() && sup_alive(dir) {
        let stale_dns = opts.replace_without_dns && !dir.join(crate::dns::MARKER).exists();
        if dir.join(BRIDGE_MARKER).exists() && !stale_dns {
            let have = subnet(dir);
            return match opts.subnet {
                Some(n) if n != have => Err(hullr_core::Error::Conflict(format!(
                    "network already runs on 10.{have}.0.0/16; remove it to change its subnet"
                ))),
                _ => Ok(have),
            };
        }
        // Keep its subnet (and table) across the replacement.
        let keep = std::fs::read(dir.join(SUBNET_FILE)).ok();
        let table = std::fs::read(dir.join(crate::dns::TABLE)).ok();
        remove(dir)?;
        std::fs::create_dir_all(dir)?;
        if let Some(k) = keep {
            hullr_core::paths::write_atomic(&dir.join(SUBNET_FILE), &k)?;
        }
        if let Some(t) = table {
            hullr_core::paths::write_atomic(&dir.join(crate::dns::TABLE), &t)?;
        }
    }
    let n = pick_subnet(sandboxes, dir, opts.subnet, opts.first)?;
    hullr_core::paths::write_atomic(&dir.join(SUBNET_FILE), n.to_string().as_bytes())?;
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
    sandbox_pid(dir, "sandbox.pid").is_some()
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
            Some(crate::SandboxInfo { name, subnet: subnet(&p), running: holder_pid(&p).is_some(), dns: dns_addr(&p).is_some() })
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
    fn sandbox_cmdline_must_name_this_sandbox() {
        let dir = Path::new("/var/lib/hullr/sandboxes/proj");
        assert!(is_sandbox_cmdline(b"/usr/bin/hullr\0__sandbox\0/var/lib/hullr/sandboxes/proj\0", dir));
        assert!(is_sandbox_cmdline(b"hullr\0__sandbox\0/other/root/sandboxes/proj", dir));
        // A pid reused after a reboot by something else, or another sandbox.
        assert!(!is_sandbox_cmdline(b"/usr/sbin/sshd\0-D\0", dir));
        assert!(!is_sandbox_cmdline(b"hullr\0__sandbox\0/var/lib/hullr/sandboxes/other\0", dir));
        assert!(!is_sandbox_cmdline(b"hullr\0__shim\0/var/lib/hullr/sandboxes/proj\0", dir));
        // A missing pid file, or one naming a dead pid, is no holder.
        let td = tempfile::tempdir().unwrap();
        assert_eq!(holder_pid(td.path()), None);
        std::fs::write(td.path().join("holder.pid"), "4194303").unwrap();
        assert_eq!(holder_pid(td.path()), None);
    }

    #[test]
    fn subnets_are_unique_and_default_to_the_first() {
        let td = tempfile::tempdir().unwrap();
        let (a, b, c) = (td.path().join("a"), td.path().join("b"), td.path().join("c"));
        std::fs::create_dir_all(&a).unwrap();
        // An old sandbox without a subnet file holds the first subnet.
        assert_eq!(subnet(&a), hullr_core::SANDBOX_SUBNET_FIRST);
        std::fs::create_dir_all(&b).unwrap();
        let nb = free_subnet(td.path(), &b, hullr_core::SANDBOX_SUBNET_FIRST).unwrap();
        assert_eq!(nb, hullr_core::SANDBOX_SUBNET_FIRST + 1);
        std::fs::write(b.join(SUBNET_FILE), nb.to_string()).unwrap();
        assert_eq!(subnet(&b), nb);
        std::fs::create_dir_all(&c).unwrap();
        let first = hullr_core::SANDBOX_SUBNET_FIRST;
        assert_eq!(free_subnet(td.path(), &c, first).unwrap(), first + 2);
        // Its own (stale) entry does not count against it.
        assert_eq!(free_subnet(td.path(), &b, first).unwrap(), nb);
        // A custom start, wrapping around below it once 254 is taken.
        assert_eq!(free_subnet(td.path(), &c, 200).unwrap(), 200);
        std::fs::create_dir_all(td.path().join("d")).unwrap();
        std::fs::write(td.path().join("d").join(SUBNET_FILE), "254").unwrap();
        assert_eq!(free_subnet(td.path(), &c, 254).unwrap(), 1);
        std::fs::remove_dir_all(td.path().join("d")).unwrap();
        // A wanted subnet must be free; otherwise the current one is kept.
        assert!(matches!(pick_subnet(td.path(), &c, Some(nb), first), Err(hullr_core::Error::Conflict(_))));
        assert_eq!(pick_subnet(td.path(), &c, Some(120), first).unwrap(), 120);
        assert_eq!(pick_subnet(td.path(), &b, None, 200).unwrap(), nb);
        assert_eq!(dns_addr(&b), None, "no holder");
        let l = list(td.path());
        assert_eq!(l.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(l[1].subnet, nb);
        assert!(l.iter().all(|s| !s.running), "no holders");
    }
}
