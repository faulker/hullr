//! `hullr update`: check GitHub for a newer release and install it.

use crate::cli::UpdateArgs;
use crate::output;
use anyhow::{bail, Result};
use std::io::IsTerminal;

/// Check for a newer release; ask before installing unless `--yes`.
pub async fn run(a: UpdateArgs) -> Result<i32> {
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
    if !a.yes {
        if !std::io::stdin().is_terminal() {
            bail!("not asking without a terminal; run `hullr update --yes` to install");
        }
        if !output::confirm(&format!("Update to {}?", rel.version)) {
            println!("Not updated");
            return Ok(0);
        }
    }
    let note = |m: String| eprintln!("{}", output::dim(&m));
    let v = hullr_update::install(&rel, &note).await?;
    println!("{} hullr {v}. {}", output::green("Updated to"), hullr_update::restart_hint());
    Ok(0)
}
