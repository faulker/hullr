//! Where long-lived helpers sit in the cgroup tree.
//!
//! systemd scans a service's whole cgroup on start and warns about every
//! process still in it (`Found left-over process ... while starting unit`).
//! Container shims, sandbox holders and their network helpers have to outlive
//! the daemon, so they move out of the unit cgroup instead of being killed
//! with it. Pure path decisions live here; the Linux code that writes
//! `cgroup.procs` is in `cgroup`.

use std::path::{Component, Path, PathBuf};

const ROOT: &str = "/sys/fs/cgroup";

/// `name` is a systemd unit directory (`hullr.service`, `session-3.scope`).
pub fn is_unit_name(name: &str) -> bool {
    name.ends_with(".service") || name.ends_with(".scope")
}

/// `cgroup` is a unit directory or nested inside one.
pub fn in_unit(cgroup: &Path) -> bool {
    leaf_unit(cgroup).is_some()
}

/// Innermost `.service` or `.scope` directory in `cgroup`.
///
/// `.../user@1000.service/app.slice/hullr.service` yields `hullr.service`,
/// not the user manager. A sibling such as `app.slice/hullr/shim-abc` is not
/// under that directory, so it is outside the unit systemd scans.
pub fn leaf_unit(cgroup: &Path) -> Option<PathBuf> {
    let mut acc = PathBuf::new();
    let mut unit = None;
    for c in cgroup.components() {
        acc.push(c);
        if let Component::Normal(s) = c {
            if s.to_str().is_some_and(is_unit_name) {
                unit = Some(acc.clone());
            }
        }
    }
    unit
}

/// The cgroup's own directory is a unit, not a child we created under it.
pub fn directly_in_unit(cgroup: &Path) -> bool {
    cgroup.file_name().and_then(|n| n.to_str()).is_some_and(is_unit_name)
}

/// A single safe cgroup directory name. `prefix` is kept; `raw` is trimmed
/// to letters, digits and `._-`.
pub fn leaf_name(prefix: &str, raw: &str) -> String {
    let mut s = String::from(prefix);
    for c in raw.chars() {
        if s.len() >= prefix.len() + 32 {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
            s.push(c);
        }
    }
    if s.len() == prefix.len() {
        s.push('x');
    }
    s
}

fn unit_parent(cgroup: &Path) -> Option<PathBuf> {
    leaf_unit(cgroup)?.parent().map(|p| p.to_path_buf())
}

/// Directory outside `cgroup`'s unit where hullr may create leaves.
/// Root uses `/sys/fs/cgroup/hullr` (the same tree as container limits).
/// Anyone else gets a `hullr` directory next to the unit, so a user service
/// under `app.slice/hullr.service` leaves for `app.slice/hullr/`.
/// `None` when `cgroup` is not inside a unit.
pub fn escape_root(cgroup: &Path, as_root: bool) -> Option<PathBuf> {
    if !in_unit(cgroup) {
        return None;
    }
    if as_root {
        return Some(Path::new(ROOT).join("hullr"));
    }
    Some(unit_parent(cgroup)?.join("hullr"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_service_escapes_to_the_hullr_tree() {
        let own = Path::new("/sys/fs/cgroup/system.slice/hullr.service");
        assert!(directly_in_unit(own));
        assert_eq!(escape_root(own, true).unwrap(), PathBuf::from("/sys/fs/cgroup/hullr"));
        let nested = Path::new("/sys/fs/cgroup/system.slice/hullr.service/hullr-abc");
        assert!(!directly_in_unit(nested));
        assert_eq!(escape_root(nested, true).unwrap(), PathBuf::from("/sys/fs/cgroup/hullr"));
    }

    #[test]
    fn user_service_escapes_next_to_the_unit_not_the_user_manager() {
        let own = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/hullr.service");
        let root = escape_root(own, false).unwrap();
        assert_eq!(root, PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/hullr"));
        let unit = leaf_unit(own).unwrap();
        assert!(unit.ends_with("hullr.service"));
        let outside = root.join("hullr-abc");
        let inside = unit.join("hullr-abc");
        assert!(!outside.starts_with(&unit));
        assert!(inside.starts_with(&unit));
    }

    #[test]
    fn session_scope_and_paths_outside_a_unit() {
        let scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/session.slice/session-3.scope");
        assert!(directly_in_unit(scope));
        assert_eq!(
            escape_root(scope, false).unwrap(),
            PathBuf::from("/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/session.slice/hullr")
        );
        assert!(escape_root(Path::new("/sys/fs/cgroup/hullr/hullr-abc"), false).is_none());
        assert!(escape_root(Path::new("/sys/fs/cgroup/system.slice"), true).is_none());
    }

    #[test]
    fn leaf_names_stay_a_single_component() {
        assert_eq!(leaf_name("shim-", "abc123"), "shim-abc123");
        assert_eq!(leaf_name("sb-", "a/b c"), "sb-abc");
        assert_eq!(leaf_name("exec-", ""), "exec-x");
        assert_eq!(leaf_name("shim-", &"a".repeat(80)).len(), "shim-".len() + 32);
    }
}
