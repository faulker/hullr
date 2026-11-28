//! Choosing how to reach the engine: daemon socket, the macOS VM, or an
//! in-process engine (Linux, no daemon needed).

use crate::cli::Global;
use anyhow::{Context, Result};
use hullr_core::paths::Paths;
use hullr_core::Api;
use std::sync::Arc;

pub fn exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| "hullr".into())
}

pub async fn connect(g: &Global) -> Result<Arc<dyn Api>> {
    let paths = Paths::from_env();
    let sock = g.socket.clone().unwrap_or_else(|| paths.socket());
    if !g.no_daemon {
        let c = hullr_api::Client::new(&sock);
        if c.ping().await {
            check_version(&c).await;
            return Ok(Arc::new(c));
        }
    }
    local(paths, g).await
}

/// An older engine silently drops options it does not know.
async fn check_version(c: &hullr_api::Client) {
    let engine = c.api_version().await;
    if engine != hullr_core::API_VERSION {
        let fix = if cfg!(target_os = "macos") { "hullr vm stop" } else { "hullr daemon stop" };
        crate::output::warn(&format!(
            "the running engine is a different build (API {engine}, this is {}); some options may not work. Restart it with `{fix}`.",
            hullr_core::API_VERSION
        ));
    }
}

#[cfg(target_os = "macos")]
async fn local(paths: Paths, _g: &Global) -> Result<Arc<dyn Api>> {
    // No Linux kernel here: containers live in the hullr VM, started on demand.
    let sock = hullr_vm::ensure_running(&paths, &exe())
        .await
        .context("starting the hullr VM (see `hullr vm status`)")?;
    let c = hullr_api::Client::new(sock);
    check_version(&c).await;
    Ok(Arc::new(c))
}

#[cfg(not(target_os = "macos"))]
async fn local(paths: Paths, _g: &Global) -> Result<Arc<dyn Api>> {
    let engine = hullr_engine::Engine::open(paths, exe(), "in-process").context("opening the hullr data root")?;
    Ok(engine)
}
