//! `hullr update`: check GitHub for a newer release and install it. Running
//! services (daemon, systemd unit, macOS VM) are stopped first and started
//! again afterwards so they run the new version.

use super::services;
use crate::cli::{Global, UpdateArgs};
use crate::output;
use anyhow::{bail, Context, Result};
use hullr_core::paths::Paths;
use std::io::IsTerminal;

/// Check for a newer release; say what will restart and ask unless `--yes`.
pub async fn run(a: UpdateArgs, g: &Global) -> Result<i32> {
    eprintln!("{}", output::dim("Checking https://github.com/faulker/hullr for releases..."));
    let Some(rel) = hullr_update::check().await? else {
        println!("hullr {} is up to date", hullr_update::CURRENT);
        return Ok(0);
    };
    println!(
        "{} hullr {} is available (you have {})",
        output::green("New:"),
        output::bold(&rel.version.to_string()),
        hullr_update::CURRENT
    );
    println!("{}", output::dim(&rel.url));
    if a.check {
        return Ok(0);
    }

    let paths = Paths::from_env();
    let exe = std::env::current_exe().context("cannot find the running hullr binary")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let found = services::detect(&paths, g, &exe).await;
    services::check_permission(&found)?;
    let containers = if found.iter().any(|r| matches!(r, services::Running::Vm { .. })) {
        services::running_containers(g, &paths).await
    } else {
        None
    };
    for line in services::describe(&found, containers.as_deref()) {
        println!("{}", output::yellow(&line));
    }

    if !a.yes {
        if !std::io::stdin().is_terminal() {
            bail!("not asking without a terminal; run `hullr update --yes` to install");
        }
        if !output::confirm(&format!("Update to {}?", rel.version)) {
            println!("Not updated");
            return Ok(0);
        }
    }

    services::stop(&found, &paths, g).await?;
    let note = |m: String| eprintln!("{}", output::dim(&m));
    let installed = hullr_update::install(&rel, &note).await;
    // Start services again even when the install failed: the old files are
    // still in place then, and the user should not be left without them.
    let started = services::start(&found, &paths, g).await;
    match (installed, started) {
        (Ok(v), Ok(())) => {
            println!("{} hullr {v}. {}", output::green("Updated to"), hullr_update::restart_hint());
            Ok(0)
        }
        (Ok(v), Err(e)) => bail!("installed hullr {v}, but restarting services failed: {e:#}"),
        (Err(e), Ok(())) => Err(e.context("update failed; services were restarted on the old version")),
        (Err(e), Err(s)) => bail!("update failed: {e:#}; restarting services also failed: {s:#}"),
    }
}
