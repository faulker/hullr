//! `hullr network`: ls, inspect, create, rm, prune, connect, disconnect,
//! leases, dns and defaults.

use super::containers::each;
use super::inspect::network_dns;
use crate::cli::{InspectArgs, NetworkCmd};
use crate::output::filter::Filters;
use crate::output::{self};
use anyhow::{anyhow, bail, Result};
use hullr_core::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};

/// Names Docker reserves for its built-in networks.
const RESERVED: [&str; 4] = ["bridge", "host", "none", "default"];

/// Run one `network` subcommand.
pub async fn run(api: &dyn Api, n: NetworkCmd) -> Result<i32> {
    match n {
        NetworkCmd::Ls { filter, format, no_trunc: _, quiet } => ls(api, &filter, format.as_deref(), quiet).await,
        NetworkCmd::Inspect { format, verbose: _, names } => {
            let a = InspectArgs { format, size: false, kind: Some("network".into()), targets: names };
            super::inspect::run(api, a).await
        }
        NetworkCmd::Create { driver, subnet, dns, dns_search, internal, label, name } => {
            let cfg = network_config(&name, driver.as_deref(), subnet.as_deref(), &dns, &dns_search, internal, &label)?;
            if let Ok(n) = api.inspect_network(&name).await {
                if n.configured || !n.subnet.is_empty() {
                    bail!("network with name {name} already exists");
                }
            }
            api.create_network(cfg).await?;
            println!("{name}");
            Ok(0)
        }
        NetworkCmd::Rm { force, names } => each(&names, |n| api.remove_network(n, force)).await,
        NetworkCmd::Prune { force } => {
            if !force && !output::confirm("This removes all networks no container is attached to. Continue?") {
                return Ok(1);
            }
            let removed = api.prune_networks().await?;
            if !removed.is_empty() {
                println!("Deleted Networks:");
                removed.iter().for_each(|n| println!("{n}"));
            }
            Ok(0)
        }
        NetworkCmd::Connect { alias, ip, network, container } => {
            if let Some(ip) = &ip {
                ip.parse::<Ipv4Addr>().map_err(|_| anyhow!("bad --ip '{ip}'"))?;
            }
            api.connect_network(NetworkConnect { network, container: container.clone(), aliases: alias, ip }).await?;
            note_if_running(api, &container).await;
            Ok(0)
        }
        NetworkCmd::Disconnect { force: _, network, container } => {
            api.disconnect_network(&network, &container).await?;
            note_if_running(api, &container).await;
            Ok(0)
        }
        NetworkCmd::Leases { format, name } => {
            let n = api.inspect_network(&name).await?;
            let rows = lease_rows(&n);
            let headers = [
                ("Container", "CONTAINER"), ("IP", "IP"), ("Hostname", "HOSTNAME"), ("Aliases", "ALIASES"),
                ("DNS", "DNS"), ("Status", "STATUS"),
            ];
            output::rows(format.as_deref(), "table {{.Container}}\t{{.IP}}\t{{.Hostname}}\t{{.Aliases}}\t{{.DNS}}\t{{.Status}}", &headers, &rows)?;
            Ok(0)
        }
        NetworkCmd::Dns { format, name } => dns(api, &name, format.as_deref()).await,
        NetworkCmd::Defaults { dns, dns_search, dns_option, embedded_dns, subnet_start, reset } => {
            let change = DefaultsChange { dns, dns_search, dns_option, embedded_dns, subnet_start, reset };
            let cur = api.network_defaults().await?;
            let shown = if change.is_empty() {
                cur
            } else {
                api.set_network_defaults(change.apply(cur)?).await?
            };
            print!("{}", defaults_text(&shown));
            Ok(0)
        }
    }
}

/// `network ls`.
async fn ls(api: &dyn Api, filter: &[String], format: Option<&str>, quiet: bool) -> Result<i32> {
    let f = Filters::parse(filter, &["driver", "name", "scope"])?;
    let mut list = api.list_networks().await?;
    list.retain(|n| f.any("name", |x| n.name.contains(x)) && f.any("driver", |d| d == "bridge") && f.any("scope", |s| s == "local"));
    if quiet {
        list.iter().for_each(|n| println!("{}", n.name));
        return Ok(0);
    }
    let rows: Vec<Value> = list.iter().map(network_row).collect();
    let headers = [
        ("Name", "NAME"), ("Driver", "DRIVER"), ("Scope", "SCOPE"), ("Subnet", "SUBNET"), ("Gateway", "GATEWAY"),
        ("DNS", "DNS"), ("Status", "STATUS"), ("Containers", "CONTAINERS"),
    ];
    output::rows(format, "table {{.Name}}\t{{.Driver}}\t{{.Subnet}}\t{{.Gateway}}\t{{.DNS}}\t{{.Status}}\t{{.Containers}}", &headers, &rows)?;
    Ok(0)
}

/// `network dns`: a status block and the records table, or one JSON object.
async fn dns(api: &dyn Api, name: &str, format: Option<&str>) -> Result<i32> {
    let n = api.inspect_network(name).await?;
    let rows = dns_record_rows(&n);
    let headers = [("Name", "NAME"), ("IP", "IP"), ("Container", "CONTAINER"), ("Kind", "KIND")];
    match format {
        Some("json") => println!("{}", serde_json::to_string_pretty(&network_dns(&n))?),
        Some(f) => output::rows(Some(f), "", &headers, &rows)?,
        None => {
            print!("{}", dns_status_text(&n));
            println!();
            output::rows(None, "table {{.Name}}\t{{.IP}}\t{{.Container}}\t{{.Kind}}", &headers, &rows)?;
        }
    }
    Ok(0)
}

/// Tell the user a connect/disconnect on a running container waits for its next start.
async fn note_if_running(api: &dyn Api, container: &str) {
    if let Ok(c) = api.inspect_container(container).await {
        if c.state == ContainerState::Running {
            eprintln!("Note: {} is running; the change applies when it next starts.", c.name);
        }
    }
}

/// Validate `network create` arguments into a [`NetworkConfig`].
fn network_config(name: &str, driver: Option<&str>, subnet: Option<&str>, dns: &[String], search: &[String], internal: bool, labels: &[String]) -> Result<NetworkConfig> {
    if name.is_empty() || name.contains(['/', ':', ' ']) {
        bail!("bad network name '{name}'");
    }
    if RESERVED.contains(&name) {
        bail!("{name} is a reserved network name");
    }
    if let Some(d) = driver.filter(|d| *d != "bridge") {
        bail!("unsupported network driver '{d}' (only bridge)");
    }
    check_ips(dns, "--dns")?;
    let labels = labels
        .iter()
        .map(|l| {
            let (k, v) = l.split_once('=').unwrap_or((l, ""));
            (k.to_string(), v.to_string())
        })
        .collect::<BTreeMap<_, _>>();
    Ok(NetworkConfig {
        name: name.to_string(),
        subnet: subnet.map(parse_sandbox_subnet).transpose()?,
        internal,
        dns_upstreams: dns.to_vec(),
        dns_search: search.to_vec(),
        labels,
    })
}

/// Every value must be an IP address.
fn check_ips(list: &[String], flag: &str) -> Result<()> {
    for d in list {
        d.parse::<IpAddr>().map_err(|_| anyhow!("bad {flag} '{d}' (want an IP address)"))?;
    }
    Ok(())
}

/// The flags of `network defaults`.
struct DefaultsChange {
    dns: Vec<String>,
    dns_search: Vec<String>,
    dns_option: Vec<String>,
    embedded_dns: Option<bool>,
    subnet_start: Option<u8>,
    reset: bool,
}

impl DefaultsChange {
    /// No flag given: just show the current defaults.
    fn is_empty(&self) -> bool {
        !self.reset
            && self.dns.is_empty()
            && self.dns_search.is_empty()
            && self.dns_option.is_empty()
            && self.embedded_dns.is_none()
            && self.subnet_start.is_none()
    }

    /// Merge into `cur` (the built-in defaults with `--reset`); a given list replaces the old one.
    fn apply(self, cur: NetworkDefaults) -> Result<NetworkDefaults> {
        check_ips(&self.dns, "--dns")?;
        let mut d = if self.reset { NetworkDefaults::default() } else { cur };
        if !self.dns.is_empty() {
            d.dns_upstreams = self.dns;
        }
        if !self.dns_search.is_empty() {
            d.dns_search = self.dns_search;
        }
        if !self.dns_option.is_empty() {
            d.dns_options = self.dns_option;
        }
        if let Some(e) = self.embedded_dns {
            d.embedded_dns = e;
        }
        if let Some(s) = self.subnet_start {
            d.subnet_start = s;
        }
        Ok(d)
    }
}

/// The defaults as `key: value` lines.
fn defaults_text(d: &NetworkDefaults) -> String {
    let list = |v: &[String], empty: &str| if v.is_empty() { empty.to_string() } else { v.join(", ") };
    format!(
        "dns:          {}\ndns-search:   {}\ndns-option:   {}\nembedded-dns: {}\nsubnet-start: {}\n",
        list(&d.dns_upstreams, "host resolvers"),
        list(&d.dns_search, "host's"),
        list(&d.dns_options, "host's"),
        d.embedded_dns,
        d.subnet_start,
    )
}

/// The `network dns` status block.
fn dns_status_text(n: &NetworkInfo) -> String {
    let list = |v: &[String], empty: &str| if v.is_empty() { empty.to_string() } else { v.join(", ") };
    let queries = match n.stats {
        Some(s) => format!("{} answered, {} forwarded, {} failed", s.answered, s.forwarded, s.failed),
        None => "none yet".to_string(),
    };
    let server = if n.gateway.is_empty() { "-" } else { n.gateway.as_str() };
    format!(
        "Server:    {server} ({})\nInternal:  {}\nUpstreams: {}\nSearch:    {}\nQueries:   {queries}\n",
        if n.dns { "running" } else { "not running" },
        n.internal,
        list(&n.upstreams, "host resolvers"),
        list(&n.search, "-"),
    )
}

/// One `network ls` row.
fn network_row(n: &NetworkInfo) -> Value {
    let status = match (n.running, n.subnet.is_empty()) {
        (true, _) => "running",
        (false, true) => "missing",
        (false, false) => "stopped",
    };
    let dns = match (n.dns, n.running, n.subnet.is_empty()) {
        (true, _, _) => "running",
        (false, false, false) => "stopped",
        _ => "off",
    };
    let up = n.containers.iter().filter(|c| c.running).count();
    json!({
        "Name": n.name, "Driver": "bridge", "Scope": "local", "Subnet": n.subnet, "Gateway": n.gateway,
        "DNS": dns, "Status": status, "Containers": format!("{} ({up} running)", n.containers.len()),
    })
}

/// One `network leases` row per member.
fn lease_rows(n: &NetworkInfo) -> Vec<Value> {
    n.containers
        .iter()
        .map(|c| {
            json!({
                "Container": c.name, "IP": c.ip.clone().unwrap_or_default(), "Hostname": c.hostname,
                "Aliases": c.aliases.join(","), "DNS": c.dns.join(","),
                "Status": if c.running { "running" } else { "stopped" },
            })
        })
        .collect()
}

/// One `network dns` row per record.
fn dns_record_rows(n: &NetworkInfo) -> Vec<Value> {
    n.records
        .iter()
        .map(|r| json!({ "Name": r.name, "IP": r.ip, "Container": r.container, "Kind": r.kind.as_str() }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, running: bool) -> NetworkMember {
        NetworkMember {
            id: format!("id-{name}"),
            name: name.into(),
            ip: Some("10.89.0.2".into()),
            running,
            hostname: "h".into(),
            aliases: vec!["web".into(), "www".into()],
            dns: vec!["1.1.1.1".into()],
        }
    }

    #[test]
    fn network_rows_show_status_and_counts() {
        let m = |running| NetworkMember { running, ..Default::default() };
        let n = NetworkInfo { name: "a".into(), subnet: "10.89.0.0/16".into(), running: true, containers: vec![m(true), m(false)], ..Default::default() };
        let r = network_row(&n);
        assert_eq!((r["Status"].as_str(), r["Containers"].as_str()), (Some("running"), Some("2 (1 running)")));
        assert_eq!(network_row(&NetworkInfo { running: false, ..n.clone() })["Status"], "stopped");
        assert_eq!(network_row(&NetworkInfo { name: "g".into(), ..Default::default() })["Status"], "missing");
    }

    #[test]
    fn network_rows_show_gateway_and_dns_state() {
        let n = NetworkInfo { name: "a".into(), subnet: "10.89.0.0/16".into(), gateway: "10.89.0.1".into(), running: true, dns: true, ..Default::default() };
        let r = network_row(&n);
        assert_eq!((r["Gateway"].as_str(), r["DNS"].as_str()), (Some("10.89.0.1"), Some("running")));
        assert_eq!(network_row(&NetworkInfo { dns: false, ..n.clone() })["DNS"], "off");
        assert_eq!(network_row(&NetworkInfo { dns: false, running: false, ..n.clone() })["DNS"], "stopped");
        assert_eq!(network_row(&NetworkInfo { name: "g".into(), ..Default::default() })["DNS"], "off");
    }

    #[test]
    fn lease_rows_list_names_and_status() {
        let n = NetworkInfo { containers: vec![member("a", true), member("b", false)], ..Default::default() };
        let rows = lease_rows(&n);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Container"], "a");
        assert_eq!(rows[0]["IP"], "10.89.0.2");
        assert_eq!(rows[0]["Aliases"], "web,www");
        assert_eq!(rows[0]["DNS"], "1.1.1.1");
        assert_eq!((rows[0]["Status"].as_str(), rows[1]["Status"].as_str()), (Some("running"), Some("stopped")));
    }

    #[test]
    fn dns_rows_and_status_block() {
        let n = NetworkInfo {
            gateway: "10.89.0.1".into(),
            dns: true,
            search: vec!["lan".into()],
            records: vec![DnsRecord { name: "web".into(), ip: "10.89.0.2".into(), container: "p-web-1".into(), kind: DnsRecordKind::Alias }],
            stats: Some(DnsStats { answered: 3, forwarded: 2, failed: 1 }),
            ..Default::default()
        };
        let rows = dns_record_rows(&n);
        assert_eq!((rows[0]["Name"].as_str(), rows[0]["Kind"].as_str()), (Some("web"), Some("alias")));
        let t = dns_status_text(&n);
        assert!(t.contains("10.89.0.1 (running)") && t.contains("host resolvers") && t.contains("3 answered, 2 forwarded, 1 failed"), "{t}");
        assert!(dns_status_text(&NetworkInfo::default()).contains("none yet"));
        let j = network_dns(&n);
        assert_eq!((j["Server"].as_str(), j["Records"][0]["IP"].as_str(), j["Stats"]["Failed"].as_u64()), (Some("10.89.0.1"), Some("10.89.0.2"), Some(1)));
    }

    #[test]
    fn defaults_merge_replaces_only_given_fields() {
        let cur = NetworkDefaults { dns_upstreams: vec!["9.9.9.9".into()], dns_search: vec!["old".into()], embedded_dns: false, subnet_start: 50, ..Default::default() };
        let none = DefaultsChange { dns: vec![], dns_search: vec![], dns_option: vec![], embedded_dns: None, subnet_start: None, reset: false };
        assert!(none.is_empty());
        let c = DefaultsChange { dns: vec!["1.1.1.1".into()], embedded_dns: Some(true), ..none_change() };
        assert!(!c.is_empty());
        let d = c.apply(cur.clone()).unwrap();
        assert_eq!(d.dns_upstreams, ["1.1.1.1"]);
        assert_eq!((d.dns_search, d.embedded_dns, d.subnet_start), (vec!["old".to_string()], true, 50));
        let d = DefaultsChange { reset: true, subnet_start: Some(7), ..none_change() }.apply(cur.clone()).unwrap();
        assert_eq!((d.dns_upstreams.is_empty(), d.dns_search.is_empty(), d.embedded_dns, d.subnet_start), (true, true, true, 7));
        assert_eq!(DefaultsChange { reset: true, ..none_change() }.apply(cur.clone()).unwrap(), NetworkDefaults::default());
        assert!(DefaultsChange { dns: vec!["nope".into()], ..none_change() }.apply(cur).is_err());
    }

    fn none_change() -> DefaultsChange {
        DefaultsChange { dns: vec![], dns_search: vec![], dns_option: vec![], embedded_dns: None, subnet_start: None, reset: false }
    }

    #[test]
    fn defaults_text_names_the_fallbacks() {
        let t = defaults_text(&NetworkDefaults::default());
        assert!(t.contains("host resolvers") && t.contains("embedded-dns: true"), "{t}");
    }

    #[test]
    fn create_arguments_are_validated() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let c = network_config("back", Some("bridge"), Some("10.77.0.0/16"), &s(&["1.1.1.1"]), &s(&["lan"]), true, &s(&["a=1", "b"])).unwrap();
        assert_eq!((c.subnet, c.internal), (Some(77), true));
        assert_eq!((c.dns_upstreams, c.dns_search), (s(&["1.1.1.1"]), s(&["lan"])));
        assert_eq!((c.labels["a"].as_str(), c.labels["b"].as_str()), ("1", ""));
        assert_eq!(network_config("n", None, None, &[], &[], false, &[]).unwrap().subnet, None);
        for bad in [
            network_config("n", Some("overlay"), None, &[], &[], false, &[]),
            network_config("n", None, Some("192.168.0.0/16"), &[], &[], false, &[]),
            network_config("n", None, Some("10.77.0.0/24"), &[], &[], false, &[]),
            network_config("n", None, Some("10.0.0.0/16"), &[], &[], false, &[]),
            network_config("n", None, None, &s(&["dns.example"]), &[], false, &[]),
            network_config("bridge", None, None, &[], &[], false, &[]),
            network_config("", None, None, &[], &[], false, &[]),
        ] {
            assert!(bad.is_err());
        }
    }
}
