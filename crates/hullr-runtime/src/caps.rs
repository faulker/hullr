//! Capability names and the effective set a container gets
//! (Docker's defaults, plus `cap_add`, minus `cap_drop`).

use hullr_core::{Error, Result};

/// Highest capability number we know by name (CAP_CHECKPOINT_RESTORE).
const LAST_CAP: u32 = 40;

/// Linux capability names, indexed by number.
const NAMES: [&str; LAST_CAP as usize + 1] = [
    "CHOWN", "DAC_OVERRIDE", "DAC_READ_SEARCH", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID",
    "SETPCAP", "LINUX_IMMUTABLE", "NET_BIND_SERVICE", "NET_BROADCAST", "NET_ADMIN", "NET_RAW",
    "IPC_LOCK", "IPC_OWNER", "SYS_MODULE", "SYS_RAWIO", "SYS_CHROOT", "SYS_PTRACE", "SYS_PACCT",
    "SYS_ADMIN", "SYS_BOOT", "SYS_NICE", "SYS_RESOURCE", "SYS_TIME", "SYS_TTY_CONFIG", "MKNOD",
    "LEASE", "AUDIT_WRITE", "AUDIT_CONTROL", "SETFCAP", "MAC_OVERRIDE", "MAC_ADMIN", "SYSLOG",
    "WAKE_ALARM", "BLOCK_SUSPEND", "AUDIT_READ", "PERFMON", "BPF", "CHECKPOINT_RESTORE",
];

/// Docker's default capability set (by number).
pub const DEFAULT: &[u32] = &[0, 1, 3, 4, 5, 6, 7, 8, 10, 13, 18, 27, 29, 31];

/// Capability number for a name like `NET_ADMIN`, `cap_net_admin` or
/// `CAP_NET_ADMIN`. `ALL` is handled by the caller.
fn number(name: &str) -> Result<u32> {
    let up = name.trim().to_ascii_uppercase();
    let bare = up.strip_prefix("CAP_").unwrap_or(&up);
    NAMES
        .iter()
        .position(|n| *n == bare)
        .map(|i| i as u32)
        .ok_or_else(|| Error::Invalid(format!("unknown capability '{name}'")))
}

fn is_all(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("ALL")
}

/// The capabilities a container keeps, sorted. Like Docker, `cap_drop`
/// is applied first (so `cap_drop: [ALL]` plus `cap_add: [X]` keeps only X).
pub fn effective(add: &[String], drop: &[String]) -> Result<Vec<u32>> {
    let mut set: Vec<u32> = if drop.iter().any(|d| is_all(d)) { vec![] } else { DEFAULT.to_vec() };
    for d in drop.iter().filter(|d| !is_all(d)) {
        let n = number(d)?;
        set.retain(|c| *c != n);
    }
    if add.iter().any(|a| is_all(a)) {
        return Ok((0..=LAST_CAP).collect());
    }
    for a in add {
        let n = number(a)?;
        if !set.contains(&n) {
            set.push(n);
        }
    }
    set.sort_unstable();
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn defaults_without_changes() {
        assert_eq!(effective(&[], &[]).unwrap(), DEFAULT);
        assert!(!DEFAULT.contains(&12));
    }

    #[test]
    fn add_net_admin_in_any_spelling() {
        for name in ["NET_ADMIN", "net_admin", "CAP_NET_ADMIN"] {
            assert!(effective(&s(&[name]), &[]).unwrap().contains(&12), "{name}");
        }
    }

    #[test]
    fn drop_then_add() {
        assert_eq!(effective(&s(&["NET_ADMIN"]), &s(&["ALL"])).unwrap(), vec![12]);
        let set = effective(&[], &s(&["CHOWN", "MKNOD"])).unwrap();
        assert!(!set.contains(&0) && !set.contains(&27) && set.contains(&1));
    }

    #[test]
    fn add_all() {
        assert_eq!(effective(&s(&["all"]), &[]).unwrap().len(), LAST_CAP as usize + 1);
    }

    #[test]
    fn unknown_name_is_an_error() {
        assert!(effective(&s(&["NET_WIZARD"]), &[]).is_err());
        assert!(effective(&[], &s(&["NOPE"])).is_err());
    }
}
