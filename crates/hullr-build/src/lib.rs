//! Dockerfile parser and image builder.
//!
//! * [`dockerfile`]: the parser (`parse`) and model.
//! * [`build`]: executes a Dockerfile against a [`BuildHost`], producing
//!   layers by diffing filesystem snapshots, with a content-addressed
//!   step cache.

use hullr_core::{api::ProgressFn, BuildOptions, Error, LogStream, Platform, Result, RunStep, SshForward};
use hullr_image::{ImageStore, StoredImage};
use std::path::{Path, PathBuf};

mod archive;
mod backend;
mod builder;
mod chmod;
mod copy;
pub mod dockerfile;
mod fsutil;
pub mod ignore;
pub mod lex;
mod remote;
mod run_mounts;
pub mod snapshot;

#[cfg(test)]
mod build_tests;

pub use run_mounts::{prune_caches, tree_size};

/// An agent socket on the host, closed when dropped.
pub struct SshAgent {
    pub path: PathBuf,
    pub guard: Box<dyn std::any::Any + Send + Sync>,
}

/// What the builder needs from the engine.
#[async_trait::async_trait]
pub trait BuildHost: Send + Sync {
    fn store(&self) -> &ImageStore;
    /// Resolve (pulling if missing or `pull_always`) a FROM image.
    /// Find or pull a base image. `None` means no platform was asked for:
    /// prefer the host's, but accept a single-platform foreign image.
    async fn base_image(
        &self,
        reference: &str,
        platform: Option<&Platform>,
        pull_always: bool,
        progress: ProgressFn,
    ) -> Result<StoredImage>;
    /// Run a RUN step inside the writable `rootfs` dir. Returns exit code.
    async fn run(
        &self,
        rootfs: &Path,
        step: RunStep,
        platform: &Platform,
        output: &(dyn for<'b> Fn(LogStream, &'b [u8]) + Send + Sync),
    ) -> Result<i32>;

    /// Where `RUN --mount=type=cache` directories live.
    fn cache_dir(&self) -> PathBuf;

    /// Open a socket that reaches the client's ssh agent `id`.
    fn ssh_agent(&self, _fwd: &SshForward, _id: &str) -> Result<SshAgent> {
        Err(Error::Unsupported("ssh forwarding".into()))
    }

    /// Map a host uid/gid seen in the build rootfs to the id recorded in the
    /// layer. The default assumes a rootless setup where container root is
    /// the invoking user (so the user's own ids become 0) and an identity
    /// mapping when running as root. Override for other id mappings.
    fn id_to_container(&self, uid: u32, gid: u32) -> (u32, u32) {
        default_id_map(uid, gid)
    }
}

/// See [`BuildHost::id_to_container`].
pub fn default_id_map(uid: u32, gid: u32) -> (u32, u32) {
    // SAFETY: geteuid/getegid have no preconditions and cannot fail.
    let (eu, eg) = unsafe { (libc::geteuid(), libc::getegid()) };
    if eu == 0 {
        (uid, gid)
    } else {
        (if uid == eu { 0 } else { uid }, if gid == eg { 0 } else { gid })
    }
}

/// Build per `opts`, using `work_dir` (`Paths::build()`) for scratch space.
pub async fn build(opts: &BuildOptions, host: &dyn BuildHost, work_dir: &Path, progress: ProgressFn) -> Result<StoredImage> {
    builder::run_build(opts, &backend::HostBackend(host), work_dir, progress).await
}
