//! `hullr network` arguments.

use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub enum NetworkCmd {
    /// List networks (compose projects' and external ones)
    #[command(alias = "list")]
    Ls {
        /// name=, driver=bridge or scope=local (repeatable)
        #[arg(short, long)]
        filter: Vec<String>,
        /// Go template, `table TEMPLATE` or `json`
        #[arg(long)]
        format: Option<String>,
        /// Accepted for Docker compatibility (nothing is truncated)
        #[arg(long)]
        no_trunc: bool,
        /// Only print names
        #[arg(short, long)]
        quiet: bool,
    },
    /// Show network details: subnet and attached containers (JSON)
    Inspect {
        /// Go template or `json`
        #[arg(short, long)]
        format: Option<String>,
        /// Accepted for Docker compatibility (the output is always complete)
        #[arg(short, long)]
        verbose: bool,
        #[arg(required = true)]
        names: Vec<String>,
    },
}
