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

/// Make sure this version's VM kernel and initrd can be found, downloading
/// them from the matching GitHub release when they cannot. With `force` the
/// download happens even if a copy is already cached. Returns where the
/// downloaded files went, or `None` when nothing was downloaded.
pub async fn ensure_vm_files(paths: &Paths, force: bool) -> Result<Option<std::path::PathBuf>> {
    if !cfg!(target_os = "macos") {
        anyhow::bail!("the hullr VM is only needed on macOS; on Linux containers run natively");
    }
    let files = hullr_vm::VmFiles::new(paths);
    let cfg = hullr_vm::load_config(paths);
    if !force && hullr_vm::boot_files_present(&files, &cfg, &exe()) {
        return Ok(None);
    }
    let dest = files.boot_cache(hullr_vm::BOOT_VERSION);
    if force {
        let _ = std::fs::remove_dir_all(&dest);
    }
    eprintln!(
        "Downloading the hullr VM (kernel + initrd, about 60 MB) for v{}",
        hullr_vm::BOOT_VERSION
    );
    hullr_update::fetch_vm_files(hullr_vm::BOOT_VERSION, &dest, &|m| eprintln!("{m}"))
        .await
        .context("downloading the hullr VM files")?;
    Ok(Some(dest))
}

/// Start the hullr VM if it is not running, fetching its boot files first
/// when they are missing. Returns the API socket path.
pub async fn start_vm(paths: &Paths) -> Result<std::path::PathBuf> {
    // On Linux ensure_running itself reports that no VM is needed.
    if cfg!(target_os = "macos") {
        ensure_vm_files(paths, false).await?;
    }
    Ok(hullr_vm::ensure_running(paths, &exe()).await?)
}

#[cfg(target_os = "macos")]
async fn local(paths: Paths, _g: &Global) -> Result<Arc<dyn Api>> {
    // No Linux kernel here: containers live in the hullr VM, started on demand.
    let sock = start_vm(&paths)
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
