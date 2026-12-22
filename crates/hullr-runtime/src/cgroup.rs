//! Best-effort cgroup v2 limits. Used only when `/sys/fs/cgroup` is a
//! cgroup2 mount and we may create children: as root under
//! `/sys/fs/cgroup/hullr/`, rootless beside the caller's systemd unit (or,
//! failing that, under a delegated cgroup) when the memory and cpu
//! controllers are enabled for its children. Anything else (cgroup v1, no
//! delegation) means no limits and /proc-based stats.
//!
//! Long-lived helpers leave the unit cgroup (`detach_self`, `detach_tree`).
//! systemd's leftover-process warning walks that whole tree on the next
//! start. `KillMode=process` still keeps them alive when the move fails.

use std::path::{Path, PathBuf};

const ROOT: &str = "/sys/fs/cgroup";

pub fn is_v2() -> bool {
    nix::sys::statfs::statfs(ROOT)
            .map(|s| s.filesystem_type() == nix::sys::statfs::CGROUP2_SUPER_MAGIC)
            .unwrap_or(false)
}

fn own_cgroup() -> Option<PathBuf> {
    cgroup_of(std::process::id())
}

fn cgroup_of(pid: u32) -> Option<PathBuf> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let rel = s.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(Path::new(ROOT).join(rel.trim_start_matches('/')))
}

/// Parent directory for container cgroups, if usable.
pub fn base() -> Option<PathBuf> {
    if !is_v2() {
        return None;
    }
    if crate::util::euid() == 0 {
        let b = Path::new(ROOT).join("hullr");
        std::fs::create_dir_all(&b).ok()?;
        let _ = std::fs::write(Path::new(ROOT).join("cgroup.subtree_control"), "+memory +cpu +pids");
        let _ = std::fs::write(b.join("cgroup.subtree_control"), "+memory +cpu +pids");
        return Some(b);
    }
    let own = own_cgroup()?;
    // Next to the unit, not inside it, so container processes are not
    // leftovers when the daemon starts again.
    if let Some(dir) = crate::cgroup_path::escape_root(&own, false) {
        if let Some(p) = delegated_tree(&dir) {
            return Some(p);
        }
    }
    let ctl = std::fs::read_to_string(own.join("cgroup.subtree_control")).ok()?;
    let probe = own.join("cgroup.procs");
    let writable = nix::unistd::access(&probe, nix::unistd::AccessFlags::W_OK).is_ok();
    (writable && ctl.contains("memory") && ctl.contains("cpu")).then_some(own)
}

/// `dir` when its parent delegates memory and cpu and we could enable both.
fn delegated_tree(dir: &Path) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    for controllers in ["+memory +cpu +pids", "+memory +cpu"] {
        let _ = std::fs::write(dir.join("cgroup.subtree_control"), controllers);
        let ctl = std::fs::read_to_string(dir.join("cgroup.subtree_control")).unwrap_or_default();
        if ctl.contains("memory") && ctl.contains("cpu") {
            return Some(dir.to_path_buf());
        }
    }
    None
}

pub fn path_for(id: &str) -> Option<PathBuf> {
    let p = base()?.join(format!("hullr-{}", &id[..id.len().min(12)]));
    p.exists().then_some(p)
}

/// Create the container cgroup and apply limits. Returns its path.
pub fn create(id: &str, memory: Option<u64>, cpus: Option<f64>) -> Result<PathBuf, String> {
    let b = base().ok_or("cgroup v2 delegation not available")?;
    let p = b.join(format!("hullr-{}", &id[..id.len().min(12)]));
    std::fs::create_dir_all(&p).map_err(|e| format!("create cgroup: {e}"))?;
    if let Some(m) = memory {
        std::fs::write(p.join("memory.max"), m.to_string()).map_err(|e| format!("memory.max: {e}"))?;
        let _ = std::fs::write(p.join("memory.swap.max"), "0");
    }
    if let Some(c) = cpus {
        let period = 100_000u64;
        let quota = ((c * period as f64) as u64).max(1000);
        std::fs::write(p.join("cpu.max"), format!("{quota} {period}")).map_err(|e| format!("cpu.max: {e}"))?;
    }
    Ok(p)
}

pub fn add_pid(cg: &Path, pid: u32) -> Result<(), String> {
    std::fs::write(cg.join("cgroup.procs"), pid.to_string()).map_err(|e| format!("join cgroup: {e}"))
}

/// A process that is still directly in a systemd unit cgroup.
pub struct DetachError {
    pub pid: u32,
    pub err: String,
}

/// Move this process out of a systemd unit cgroup. No-op when it is not in
/// one. Call before forking helpers so they inherit the new cgroup.
pub fn detach_self(leaf: &str) {
    if let Some(e) = detach_tree(std::process::id(), leaf).first() {
        eprintln!("hullr: warning: left in the caller's cgroup ({})", e.err);
    }
}

/// Leave the caller's unit, then join `limit` unless that cgroup is inside
/// the same unit (which would put the process back where systemd warns).
pub fn detach_then_join(leaf: &str, limit: Option<PathBuf>) {
    let own = own_cgroup();
    let errors = detach_tree(std::process::id(), leaf);
    let joined = limit.filter(|cg| {
        !own.as_ref().and_then(|o| crate::cgroup_path::leaf_unit(o)).is_some_and(|unit| cg.starts_with(unit))
    });
    if let Some(cg) = joined {
        if add_pid(&cg, std::process::id()).is_ok() {
            return;
        }
    }
    if let Some(e) = errors.first() {
        eprintln!("hullr: warning: left in the caller's cgroup ({})", e.err);
    }
}

/// Move `root_pid` and descendants that are still directly in a unit cgroup
/// into `leaf`. Processes already in a nested cgroup (container limits) are
/// left there. The root pid's children are always visited, so a helper that
/// is still in the unit is moved even after its parent has left.
pub fn detach_tree(root_pid: u32, leaf: &str) -> Vec<DetachError> {
    let mut failed = Vec::new();
    let mut stack = vec![(root_pid, true)];
    let mut seen = 0u32;
    while let Some((pid, force_children)) = stack.pop() {
        seen += 1;
        if seen > 256 {
            break;
        }
        let visit_children = match relocate(pid, leaf) {
            Relocate::Skip => false,
            Relocate::Moved => true,
            Relocate::Failed(err) => {
                failed.push(DetachError { pid, err });
                true
            }
        };
        if visit_children || force_children {
            for child in children_of(pid) {
                stack.push((child, false));
            }
        }
    }
    failed
}

enum Relocate {
    Skip,
    Moved,
    Failed(String),
}

/// Move `pid` when it sits directly in a `.service` or `.scope` cgroup.
fn relocate(pid: u32, leaf: &str) -> Relocate {
    if !is_v2() {
        return Relocate::Skip;
    }
    let Some(own) = cgroup_of(pid) else {
        return Relocate::Skip;
    };
    if !crate::cgroup_path::directly_in_unit(&own) {
        return Relocate::Skip;
    }
    let as_root = crate::util::euid() == 0;
    let Some(root) = crate::cgroup_path::escape_root(&own, as_root) else {
        return Relocate::Skip;
    };
    let dest = root.join(crate::cgroup_path::leaf_name("", leaf));
    if let Err(e) = prepare_leaf(&dest, as_root) {
        return Relocate::Failed(e);
    }
    match add_pid(&dest, pid) {
        Ok(()) => Relocate::Moved,
        Err(e) => Relocate::Failed(e),
    }
}

fn prepare_leaf(dest: &Path, as_root: bool) -> Result<(), String> {
    let parent = dest.parent().ok_or_else(|| format!("cgroup {} has no parent", dest.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    if as_root {
        let _ = std::fs::write(Path::new(ROOT).join("cgroup.subtree_control"), "+memory +cpu +pids");
        let _ = std::fs::write(parent.join("cgroup.subtree_control"), "+memory +cpu +pids");
    }
    if !dest.exists() {
        std::fs::create_dir(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    }
    Ok(())
}

fn children_of(pid: u32) -> Vec<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}

pub fn remove(id: &str) {
    if let Some(p) = path_for(id) {
        let _ = std::fs::remove_dir(p);
    }
}

/// (memory bytes, memory limit, pids, cpu usage in microseconds).
pub fn read_stats(cg: &Path) -> Option<(u64, Option<u64>, u32, u64)> {
    let read = |f: &str| std::fs::read_to_string(cg.join(f)).ok();
    let mem = read("memory.current")?.trim().parse().ok()?;
    let limit = read("memory.max").and_then(|s| s.trim().parse().ok());
    let pids = read("pids.current").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let cpu = read("cpu.stat")
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("usage_usec ").map(|v| v.trim().parse().ok()))?)
        .unwrap_or(0);
    Some((mem, limit, pids, cpu))
}
