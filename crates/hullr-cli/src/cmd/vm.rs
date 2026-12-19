//! `hullr vm ...` (macOS).

use super::services;
use crate::cli::{Global, VmCmd};
use anyhow::Result;
use hullr_core::paths::Paths;

/// Run a `hullr vm` subcommand.
pub async fn run(c: VmCmd, g: &Global) -> Result<i32> {
    let paths = Paths::from_env();
    match c {
        VmCmd::Start => {
            let sock = crate::connect::start_vm(&paths).await?;
            println!("VM running; API at {}", sock.display());
        }
        VmCmd::Install { force } => match crate::connect::ensure_vm_files(&paths, force).await? {
            Some(dir) => println!("VM files installed in {}", dir.display()),
            None => println!("VM files already present (use --force to download them again)"),
        },
        VmCmd::Stop => {
            hullr_vm::stop(&paths).await?;
            println!("VM stopped");
        }
        VmCmd::Restart => {
            // Same path as `hullr update`: launchd-managed VMs are kickstarted,
            // others are started directly. A stopped VM is simply started.
            let exe = std::env::current_exe()?;
            let found = services::detect(&paths, g, &exe).await;
            if found.is_empty() {
                crate::connect::start_vm(&paths).await?;
                println!("hullr VM running");
            } else {
                services::stop(&found, &paths, g).await?;
                services::start(&found, &paths, g).await?;
            }
        }
        VmCmd::Status => match hullr_vm::status(&paths) {
            hullr_vm::VmStatus::Stopped => println!("stopped"),
            hullr_vm::VmStatus::Starting => println!("starting"),
            hullr_vm::VmStatus::Running { pid } => println!("running (pid {pid})"),
        },
        VmCmd::Config { cpus, memory, disk, rosetta } => {
            let mut cfg = hullr_vm::load_config(&paths);
            let changed = cpus.is_some() || memory.is_some() || disk.is_some() || rosetta.is_some();
            if let Some(v) = cpus {
                cfg.cpus = v;
            }
            if let Some(v) = memory {
                cfg.memory_mib = v;
            }
            if let Some(v) = disk {
                cfg.disk_gib = v;
            }
            if let Some(v) = rosetta {
                cfg.rosetta = v;
            }
            if changed {
                hullr_vm::save_config(&paths, &cfg)?;
                eprintln!("Saved. Restart the VM to apply: hullr vm restart");
            }
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
    }
    Ok(0)
}
