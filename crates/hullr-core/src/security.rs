//! Docker `--security-opt` / compose `security_opt` values.
//!
//! hullr applies no seccomp, AppArmor or SELinux policy, so `unconfined` /
//! `disable` values already hold and custom profiles cannot be honored.

use crate::{Error, Result};

/// What hullr does with a container's security options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityOpts {
    /// Set `PR_SET_NO_NEW_PRIVS` before exec (`no-new-privileges`).
    pub no_new_privileges: bool,
    /// Leave /proc and /sys paths unmasked (`systempaths=unconfined`).
    pub unmask_paths: bool,
    /// Options that are valid but cannot be applied (custom profiles).
    pub ignored: Vec<String>,
}

impl SecurityOpts {
    /// Parse options like `no-new-privileges:true`, `seccomp=unconfined`.
    /// Both `=` and the legacy `:` separator are accepted. Unknown keys and
    /// malformed values are errors, as in Docker.
    pub fn parse(opts: &[String]) -> Result<Self> {
        let mut out = Self::default();
        for o in opts {
            let (key, val) = match o.split_once(['=', ':']) {
                Some((k, v)) => (k, Some(v)),
                None => (o.as_str(), None),
            };
            let bad = || Error::Invalid(format!("invalid security option '{o}'"));
            match (key, val) {
                ("no-new-privileges", None) => out.no_new_privileges = true,
                ("no-new-privileges", Some(v)) => {
                    out.no_new_privileges = v.parse().map_err(|_| bad())?;
                }
                ("systempaths", Some("unconfined")) => out.unmask_paths = true,
                ("seccomp" | "apparmor", Some("unconfined")) | ("label", Some("disable")) => {}
                ("seccomp" | "apparmor" | "label", Some(v)) if !v.is_empty() => out.ignored.push(o.clone()),
                _ => return Err(bad()),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::SecurityOpts;

    fn parse(opts: &[&str]) -> crate::Result<SecurityOpts> {
        SecurityOpts::parse(&opts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn no_new_privileges_forms() {
        assert!(parse(&["no-new-privileges"]).unwrap().no_new_privileges);
        assert!(parse(&["no-new-privileges:true"]).unwrap().no_new_privileges);
        assert!(parse(&["no-new-privileges=true"]).unwrap().no_new_privileges);
        assert!(!parse(&["no-new-privileges:false"]).unwrap().no_new_privileges);
        assert!(parse(&["no-new-privileges:yes"]).is_err());
    }

    #[test]
    fn unconfined_is_a_no_op_and_profiles_are_ignored() {
        let s = parse(&["seccomp=unconfined", "apparmor:unconfined", "label=disable", "systempaths=unconfined"]).unwrap();
        assert!(s.unmask_paths && !s.no_new_privileges && s.ignored.is_empty());
        let s = parse(&["seccomp=/p.json", "apparmor=docker-default", "label=type:svirt_t"]).unwrap();
        assert_eq!(s.ignored, ["seccomp=/p.json", "apparmor=docker-default", "label=type:svirt_t"]);
    }

    #[test]
    fn rejects_unknown_and_malformed() {
        for o in ["bogus", "bogus=1", "seccomp", "seccomp=", "systempaths=strict"] {
            assert!(parse(&[o]).is_err(), "{o}");
        }
    }
}
