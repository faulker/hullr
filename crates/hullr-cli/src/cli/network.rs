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
    /// Create a network with its own DNS server
    Create {
        /// Only `bridge` exists; accepted for Docker compatibility
        #[arg(short, long)]
        driver: Option<String>,
        /// 10.N.0.0/16 (picked automatically when unset)
        #[arg(long)]
        subnet: Option<String>,
        /// Upstream DNS server for the network (repeatable)
        #[arg(long)]
        dns: Vec<String>,
        /// resolv.conf search domain for members (repeatable)
        #[arg(long)]
        dns_search: Vec<String>,
        /// No outbound traffic and no upstream DNS
        #[arg(long)]
        internal: bool,
        /// KEY=VALUE (repeatable)
        #[arg(long)]
        label: Vec<String>,
        name: String,
    },
    /// Remove networks
    #[command(alias = "remove")]
    Rm {
        /// Remove even while containers are attached
        #[arg(short, long)]
        force: bool,
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Remove networks no container is attached to
    Prune {
        /// Do not ask for confirmation
        #[arg(short, long)]
        force: bool,
    },
    /// Attach a container to a network (applies at its next start)
    Connect {
        /// Extra name peers resolve to the container (repeatable)
        #[arg(long)]
        alias: Vec<String>,
        /// Address on the network
        #[arg(long)]
        ip: Option<String>,
        network: String,
        container: String,
    },
    /// Detach a container from a network (applies at its next start)
    Disconnect {
        /// Accepted for Docker compatibility
        #[arg(short, long)]
        force: bool,
        network: String,
        container: String,
    },
    /// Show the addresses and names of a network's containers
    Leases {
        /// Go template, `table TEMPLATE` or `json`
        #[arg(long)]
        format: Option<String>,
        name: String,
    },
    /// Show a network's DNS server: settings, counters and records
    Dns {
        /// Go template for the records, or `json` for everything
        #[arg(long)]
        format: Option<String>,
        name: String,
    },
    /// Show or change the settings new networks start from
    Defaults {
        /// Upstream DNS server (repeatable); replaces the current list
        #[arg(long)]
        dns: Vec<String>,
        /// resolv.conf search domain (repeatable); replaces the current list
        #[arg(long)]
        dns_search: Vec<String>,
        /// resolv.conf option (repeatable); replaces the current list
        #[arg(long)]
        dns_option: Vec<String>,
        /// Resolve peers by the embedded DNS server (false: /etc/hosts)
        #[arg(long, value_name = "true|false")]
        embedded_dns: Option<bool>,
        /// Second octet of the first automatic subnet (1 to 254)
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=254))]
        subnet_start: Option<u8>,
        /// Start from the built-in defaults
        #[arg(long)]
        reset: bool,
    },
}
