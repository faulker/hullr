//! `hullr volume` arguments.

use clap::{Subcommand};
use super::PruneAllArgs;

#[derive(Subcommand, Debug)]
pub enum VolumeCmd {
    /// List volumes
    #[command(alias = "list")]
    Ls {
        /// dangling=BOOL, driver=, label= or name= (repeatable)
        #[arg(short, long)]
        filter: Vec<String>,
        /// Go template, `table TEMPLATE` or `json`
        #[arg(long)]
        format: Option<String>,
        /// Only print names
        #[arg(short, long)]
        quiet: bool,
    },
    /// Create a volume (with a generated name if none is given)
    Create {
        /// Only `local` exists
        #[arg(short, long, default_value = "local", value_parser = ["local"])]
        driver: String,
        /// KEY=VALUE
        #[arg(long)]
        label: Vec<String>,
        name: Option<String>,
    },
    /// Remove volumes
    #[command(alias = "remove")]
    Rm {
        #[arg(short, long)]
        force: bool,
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Show volume details (JSON)
    Inspect {
        /// Go template or `json`
        #[arg(short, long)]
        format: Option<String>,
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Remove unused anonymous volumes
    Prune(PruneAllArgs),
}
