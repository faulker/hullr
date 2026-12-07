//! On-disk layout. Everything lives under one root (`$HULLR_HOME`, default
//! `~/.hullr`, or `/var/lib/hullr` when running as root on Linux).
//!
//! The daemon's runtime files (API socket, pid file) go in a separate run
//! dir. It is the root itself, except for the default root-on-Linux layout,
//! where it is the system's runtime dir: `/run/hullr` (or `/var/run/hullr`
//! when there is no `/run`).
//!
//! ```text
//! <run>/
//!   hullr.sock            daemon API socket
//!   hullrd.pid            background daemon pid (Linux)
//! <root>/
//!   images/               owned by hullr-image
//!   containers/<id>/      owned by hullr-runtime (rootfs, state, logs, shim socket)
//!   volumes/<name>/data   named volumes
//!   sandboxes/<name>/     shared network sandboxes (bridge holder, DNS table)
//!   networks/<name>.json  network settings (`network create`, compose)
//!   network.json          network defaults
//!   build/                builder scratch + cache index
//!   build-cache/          RUN --mount=type=cache directories
//!   engine/               engine metadata (container records)
//! ```

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    /// Where the daemon's socket and pid file live.
    pub run: PathBuf,
}

impl Paths {
    /// A self-contained layout: runtime files live under `root` too.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self { run: root.clone(), root }
    }

    /// Resolve the default root from the environment.
    pub fn from_env() -> Self {
        if let Some(p) = std::env::var_os("HULLR_HOME") {
            return Self::new(p);
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: geteuid has no preconditions.
            if unsafe { libc_geteuid() } == 0 {
                return Self {
                    root: "/var/lib/hullr".into(),
                    run: system_run_dir(Path::new("/run").is_dir()),
                };
            }
        }
        Self::new(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".hullr"))
    }

    pub fn socket(&self) -> PathBuf {
        if let Some(p) = std::env::var_os("HULLR_SOCKET") {
            return p.into();
        }
        self.run.join("hullr.sock")
    }
    /// Pid file of the background daemon.
    pub fn daemon_pid(&self) -> PathBuf {
        self.run.join("hullrd.pid")
    }
    pub fn images(&self) -> PathBuf {
        self.root.join("images")
    }
    pub fn containers(&self) -> PathBuf {
        self.root.join("containers")
    }
    pub fn container(&self, id: &str) -> PathBuf {
        self.containers().join(id)
    }
    pub fn volumes(&self) -> PathBuf {
        self.root.join("volumes")
    }
    pub fn sandboxes(&self) -> PathBuf {
        self.root.join("sandboxes")
    }
    /// Settings of networks made by `network create` or compose.
    pub fn networks(&self) -> PathBuf {
        self.root.join("networks")
    }
    /// The network defaults file.
    pub fn network_defaults(&self) -> PathBuf {
        self.root.join("network.json")
    }
    pub fn build(&self) -> PathBuf {
        self.root.join("build")
    }
    /// Directories behind `RUN --mount=type=cache`.
    pub fn build_cache(&self) -> PathBuf {
        self.root.join("build-cache")
    }
    pub fn engine(&self) -> PathBuf {
        self.root.join("engine")
    }
    pub fn vm(&self) -> PathBuf {
        self.root.join("vm")
    }
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [
            self.root.clone(),
            self.run.clone(),
            self.images(),
            self.containers(),
            self.volumes(),
            self.sandboxes(),
            self.build(),
            self.engine(),
        ] {
            std::fs::create_dir_all(&d)?;
        }
        Ok(())
    }
}

/// The system runtime dir for a root daemon: `/run/hullr`, or the older
/// `/var/run/hullr` on systems without `/run`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn system_run_dir(has_run: bool) -> PathBuf {
    if has_run { "/run/hullr".into() } else { "/var/run/hullr".into() }
}

#[cfg(target_os = "linux")]
extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}

/// Create a private (0700) directory for short-lived sensitive files and
/// sockets. Prefers `/dev/shm`: it is memory, and unlike `/tmp` in the macOS
/// VM it is never a directory shared with the host.
pub fn private_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let name = format!("{prefix}-{}", &crate::new_id()[..12]);
    let make = |base: &Path| {
        let p = base.join(&name);
        std::fs::DirBuilder::new().mode(0o700).create(&p).map(|()| p)
    };
    make(Path::new("/dev/shm")).or_else(|_| make(&std::env::temp_dir()))
}

/// Write a file atomically (temp file + rename).
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("f"),
        std::process::id()
    ));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_root_keeps_runtime_files_inside() {
        let p = Paths::new("/data/hullr");
        assert_eq!(p.run, PathBuf::from("/data/hullr"));
        assert_eq!(p.daemon_pid(), PathBuf::from("/data/hullr/hullrd.pid"));
        if std::env::var_os("HULLR_SOCKET").is_none() {
            assert_eq!(p.socket(), PathBuf::from("/data/hullr/hullr.sock"));
        }
    }

    #[test]
    fn system_run_dir_prefers_run() {
        assert_eq!(system_run_dir(true), PathBuf::from("/run/hullr"));
        assert_eq!(system_run_dir(false), PathBuf::from("/var/run/hullr"));
    }

    #[test]
    fn socket_uses_the_run_dir() {
        let p = Paths { root: "/var/lib/hullr".into(), run: "/run/hullr".into() };
        if std::env::var_os("HULLR_SOCKET").is_none() {
            assert_eq!(p.socket(), PathBuf::from("/run/hullr/hullr.sock"));
        }
        assert_eq!(p.daemon_pid(), PathBuf::from("/run/hullr/hullrd.pid"));
    }
}
