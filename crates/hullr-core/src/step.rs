//! What a build step or container needs from the runtime.

use crate::MountKind;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A mount whose source has been resolved to a host path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedMount {
    pub kind: MountKind,
    /// Host path (bind / volume data dir). Empty for tmpfs.
    pub source: PathBuf,
    pub target: String,
    pub read_only: bool,
    #[serde(default)]
    pub extra: MountExtra,
}

/// Less common mount settings, used by build steps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountExtra {
    /// Tmpfs size in bytes.
    pub size: Option<u64>,
    /// Container uid/gid to give a bind source before mounting it.
    pub owner: Option<(u32, u32)>,
    /// Permission bits to give a bind source before mounting it.
    pub mode: Option<u32>,
    /// Throw writes to a bind away, using this scratch directory.
    pub discard: Option<PathBuf>,
}

/// One RUN step.
#[derive(Clone, Default)]
pub struct RunStep {
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
    pub user: Option<String>,
    pub mounts: Vec<ResolvedMount>,
    /// `--network=none`: loopback only. Otherwise the host's network.
    pub no_network: bool,
    /// `--security=insecure`: keep all capabilities and unmask system paths.
    pub insecure: bool,
}
