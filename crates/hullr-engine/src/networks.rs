//! Sandbox networks: per-network addresses, name resolution and the
//! network view front ends show.
//!
//! Records are the source of truth. A container's address on each network
//! is picked at create (unique among the records on that network) and kept
//! in its record. Peers (every container sharing one of its networks, by
//! name and aliases) resolve through each network's embedded DNS server:
//! whenever a member is created, started or removed the engine rewrites
//! that network's DNS table (`sandboxes/<net>/dns.json`), per member, so
//! containers from different compose projects on one external network
//! resolve each other. Containers created without embedded DNS (turned off
//! in the defaults, or made by an older hullr) get their peers written
//! into `/etc/hosts` instead.
//!
//! DNS settings resolve most specific first: the container's own, then its
//! network's ([`NetworkConfig`]), then the defaults ([`NetworkDefaults`]),
//! then the host's resolv.conf.

use crate::records::Record;
use crate::Engine;
use hullr_core::{
    labels, ContainerSpec, DnsRecord, DnsRecordKind, Error, NetworkConfig, NetworkDefaults, NetworkMode, Result,
};
use hullr_runtime::dns::{DnsClient, DnsTable};

/// All records, with any missing network address filled in from what the
/// container really uses: its runtime spec, else the address the shim
/// derives from its id. Containers made by older builds (or by
/// `run --network sandbox:X` before addresses were recorded) lack one, and
/// would otherwise be left out of peers' /etc/hosts. Filled records are
/// saved so later address picks avoid them.
pub fn load(engine: &Engine) -> Result<Vec<Record>> {
    let mut recs = crate::records::list(&engine.paths)?;
    let mut sandboxes: Option<Vec<hullr_runtime::SandboxInfo>> = None;
    for r in &mut recs {
        let missing: Vec<String> =
            r.spec.sandbox_networks().into_iter().filter(|(_, ip)| ip.is_none()).map(|(n, _)| n).collect();
        if missing.is_empty() {
            continue;
        }
        let run = match engine.runtime.run_spec(&r.id) {
            Ok(s) => Some(s),
            Err(Error::NotFound(_)) | Err(Error::Unsupported(_)) => None,
            Err(e) => return Err(e),
        };
        if sandboxes.is_none() {
            sandboxes = Some(match engine.runtime.list_sandboxes() {
                Ok(s) => s,
                Err(Error::Unsupported(_)) => vec![],
                Err(e) => return Err(e),
            });
        }
        let actual = |net: &str| run.as_ref().and_then(|s| run_ip(s, net));
        let changed = fill(&mut r.spec, &r.id, missing, &actual, sandboxes.as_deref().unwrap_or_default());
        if changed {
            crate::records::save(&engine.paths, r)?;
        }
    }
    Ok(recs)
}

/// Fill the `missing` network addresses of container `id`: `actual` (from
/// its runtime spec), else the address the shim derives on that sandbox's
/// subnet. Returns whether anything was set.
fn fill(
    spec: &mut ContainerSpec,
    id: &str,
    missing: Vec<String>,
    actual: &dyn Fn(&str) -> Option<String>,
    sbs: &[hullr_runtime::SandboxInfo],
) -> bool {
    let mut changed = false;
    for net in missing {
        let ip = actual(&net)
            .or_else(|| sbs.iter().find(|s| s.name == net).map(|s| hullr_core::sandbox_ip(s.subnet, id, 0)));
        if let Some(ip) = ip {
            set_ip(spec, &net, ip);
            changed = true;
        }
    }
    changed
}

/// The address a runtime spec gives the container on `net`, if any.
fn run_ip(s: &hullr_runtime::RunSpec, net: &str) -> Option<String> {
    match &s.network {
        NetworkMode::Sandbox(p) if p == net => s.ip.clone(),
        _ => s.networks.iter().find(|a| a.name == net).and_then(|a| a.ip.clone()),
    }
}

/// Ensure every sandbox `spec` joins exists and give each attachment an
/// address on that sandbox's subnet, unique among `existing` records.
/// `key` (the container name) seeds the address so it stays stable across
/// recreates. Call under the create lock.
pub fn assign(engine: &Engine, spec: &mut ContainerSpec, key: &str, existing: &[Record]) -> Result<()> {
    for (net, want) in spec.sandbox_networks() {
        let subnet = ensure(engine, &net, existing)?;
        let ip = pick_ip(subnet, key, want, &used_ips(&net, existing))
            .map_err(|ip| Error::Conflict(format!("address {ip} is already in use on network '{net}'")))?;
        set_ip(spec, &net, ip);
    }
    Ok(())
}

/// True when `ip` is an address on `10.<subnet>.0.0/16`.
fn ip_on_subnet(ip: &str, subnet: u8) -> bool {
    ip.parse::<std::net::Ipv4Addr>().ok().is_some_and(|a| {
        let o = a.octets();
        o[0] == 10 && o[1] == subnet
    })
}

/// A requested address if it is on `subnet` and free (else `Err(it)`),
/// or the first free candidate for `key`. An address from another
/// subnet (an old 10.89 lease on a 10.93 network) is treated as unset.
fn pick_ip(subnet: u8, key: &str, want: Option<String>, used: &[String]) -> std::result::Result<String, String> {
    match want {
        Some(ip) if ip_on_subnet(&ip, subnet) && used.contains(&ip) => Err(ip),
        Some(ip) if ip_on_subnet(&ip, subnet) => Ok(ip),
        _ => Ok((0..).map(|i| hullr_core::sandbox_ip(subnet, key, i)).find(|ip| !used.contains(ip)).unwrap_or_default()),
    }
}

/// If any saved address is outside its sandbox subnet, allocate a new
/// one, persist the record, and rewrite the runtime spec. Call under
/// the create lock. DNS/peers are refreshed by the caller.
pub fn heal_addresses(engine: &Engine, id: &str) -> Result<()> {
    let recs = load(engine)?;
    let Some(mut r) = recs.iter().find(|o| o.id == id).cloned() else {
        return Err(Error::NotFound(format!("container {id}")));
    };
    let before = r.spec.sandbox_networks();
    let others: Vec<Record> = recs.iter().filter(|o| o.id != id).cloned().collect();
    assign(engine, &mut r.spec, &r.name.clone(), &others)?;
    if r.spec.sandbox_networks() == before {
        return Ok(());
    }
    crate::records::save(&engine.paths, &r)?;
    let recs = load(engine)?;
    crate::netconfig::update_runtime(engine, &r, &recs)
}

fn used_ips(net: &str, recs: &[Record]) -> Vec<String> {
    recs.iter()
        .flat_map(|r| r.spec.sandbox_networks())
        .filter(|(n, _)| n == net)
        .filter_map(|(_, ip)| ip)
        .collect()
}

fn set_ip(spec: &mut ContainerSpec, net: &str, ip: String) {
    if matches!(&spec.network, NetworkMode::Sandbox(p) if p == net) {
        spec.ip = Some(ip);
    } else if let Some(a) = spec.networks.iter_mut().find(|a| a.name == net) {
        a.ip = Some(ip);
    }
}

/// The record whose network namespace `r` lives in: itself, or the one
/// it joins with `NetworkMode::Container` (by id or name).
fn netns_owner<'a>(r: &'a Record, all: &'a [Record]) -> &'a Record {
    let mut cur = r;
    for _ in 0..all.len() {
        let NetworkMode::Container(x) = &cur.spec.network else { break };
        match all.iter().find(|o| &o.id == x || &o.name == x) {
            Some(o) if o.id != cur.id => cur = o,
            _ => break,
        }
    }
    cur
}

/// Sandbox networks `r` is effectively on (its owner's, when joined).
pub fn networks_of(r: &Record, all: &[Record]) -> Vec<String> {
    netns_owner(r, all).spec.sandbox_networks().into_iter().map(|(n, _)| n).collect()
}

/// Start the sandbox of `net` if needed, with its settings; returns its
/// subnet. A running sandbox without DNS (from an older hullr) is replaced
/// when no record in `recs` uses it.
pub fn ensure(engine: &Engine, net: &str, recs: &[Record]) -> Result<u8> {
    let cfg = crate::netconfig::get(&engine.paths, net)?;
    let defaults = crate::netconfig::defaults(&engine.paths)?;
    let used = recs.iter().any(|r| r.spec.sandbox_networks().iter().any(|(n, _)| n == net));
    let opts = hullr_runtime::SandboxOpts {
        subnet: cfg.and_then(|c| c.subnet),
        first: defaults.subnet_start,
        replace_without_dns: defaults.embedded_dns && !used,
    };
    engine.runtime.ensure_sandbox(net, &opts)
}

/// `/etc/hosts` entries for `r` without embedded DNS: its own
/// `extra_hosts`, then its [`peers`].
pub fn hosts(r: &Record, all: &[Record]) -> Vec<(String, String)> {
    let mut out = r.spec.extra_hosts.clone();
    for (n, ip) in peers(r, all) {
        if !out.iter().any(|(h, _)| *h == n) {
            out.push((n, ip));
        }
    }
    out
}

/// Every name `r` resolves on the networks it shares, with its address.
/// Its own compose project wins name clashes, then the earlier (primary
/// first) network.
pub fn peers(r: &Record, all: &[Record]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let nets = networks_of(r, all);
    let project = r.label(labels::PROJECT);
    let mut members: Vec<(bool, usize, &Record, String)> = Vec::new();
    for o in all {
        for (n, ip) in o.spec.sandbox_networks() {
            let (Some(rank), Some(ip)) = (nets.iter().position(|x| *x == n), ip) else { continue };
            members.push((o.label(labels::PROJECT) != project, rank, o, ip));
        }
    }
    members.sort_by(|a, b| (a.0, a.1, &a.2.name).cmp(&(b.0, b.1, &b.2.name)));
    for (_, rank, o, ip) in members {
        // The member itself, then containers sharing its netns.
        let joined = all.iter().filter(|j| j.id != o.id && netns_owner(j, all).id == o.id);
        for c in std::iter::once(o).chain(joined) {
            for name in std::iter::once(&c.name).chain(&c.spec.aliases_on(&nets[rank])) {
                if !out.iter().any(|(h, _)| h == name) {
                    out.push((name.clone(), ip.clone()));
                }
            }
        }
    }
    out
}

/// Bring name resolution up to date for every container on any of `nets`:
/// rewrite each network's DNS table, and the `/etc/hosts` of members that
/// do not use embedded DNS.
pub fn refresh(engine: &Engine, nets: &[String]) -> Result<()> {
    if nets.is_empty() {
        return Ok(());
    }
    let all = load(engine)?;
    let defaults = crate::netconfig::defaults(&engine.paths)?;
    for r in &all {
        if !networks_of(r, &all).iter().any(|n| nets.contains(n)) {
            continue;
        }
        let embedded = match engine.runtime.run_spec(&r.id) {
            Ok(s) => s.embedded_dns,
            Err(Error::NotFound(_)) | Err(Error::Unsupported(_)) => continue,
            Err(e) => return Err(e),
        };
        let entries = if embedded { r.spec.extra_hosts.clone() } else { hosts(r, &all) };
        match engine.runtime.set_hosts(&r.id, &entries) {
            Ok(()) | Err(Error::NotFound(_)) | Err(Error::Unsupported(_)) => {}
            Err(e) => return Err(e),
        }
    }
    for net in nets {
        let cfg = crate::netconfig::get(&engine.paths, net)?.unwrap_or_default();
        engine.runtime.set_dns_table(net, &table(net, &all, &cfg, &defaults))?;
    }
    Ok(())
}

/// The DNS table of `net`: for every member address, the names that member
/// resolves and its own upstream servers.
pub fn table(net: &str, all: &[Record], cfg: &NetworkConfig, defaults: &NetworkDefaults) -> DnsTable {
    let mut t = DnsTable {
        internal: cfg.internal,
        upstreams: first_set(&[&cfg.dns_upstreams, &defaults.dns_upstreams]),
        search: first_set(&[&cfg.dns_search, &defaults.dns_search]),
        ..Default::default()
    };
    for o in all {
        let Some(ip) = o.spec.sandbox_networks().into_iter().find(|(n, _)| n == net).and_then(|(_, ip)| ip) else {
            continue;
        };
        t.clients.insert(ip, DnsClient { names: peers(o, all), upstreams: o.spec.dns.clone() });
    }
    t
}

/// The first non-empty list, else an empty one.
fn first_set(lists: &[&Vec<String>]) -> Vec<String> {
    lists.iter().find(|l| !l.is_empty()).map(|l| l.to_vec()).unwrap_or_default()
}

/// The names `net`'s DNS server answers, network-wide (each member's name
/// and aliases, then containers sharing a member's netns), sorted by name.
/// A name two members claim is listed for both.
pub fn records_of(net: &str, all: &[Record]) -> Vec<DnsRecord> {
    let mut out = Vec::new();
    for o in all {
        let Some(ip) = o.spec.sandbox_networks().into_iter().find(|(n, _)| n == net).and_then(|(_, ip)| ip) else {
            continue;
        };
        let rec = |name: &str, c: &Record, kind| DnsRecord { name: name.into(), ip: ip.clone(), container: c.name.clone(), kind };
        out.push(rec(&o.name, o, DnsRecordKind::Name));
        out.extend(o.spec.aliases_on(net).iter().map(|a| rec(a, o, DnsRecordKind::Alias)));
        for j in all.iter().filter(|j| j.id != o.id && netns_owner(j, all).id == o.id) {
            out.extend(std::iter::once(&j.name).chain(&j.spec.aliases).map(|n| rec(n, j, DnsRecordKind::Joined)));
        }
    }
    out.sort_by(|a, b| (&a.name, &a.container).cmp(&(&b.name, &b.container)));
    out.dedup();
    out
}

/// How a new container resolves names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DnsPlan {
    pub embedded: bool,
    /// resolv.conf nameservers (empty: from the host's).
    pub nameservers: Vec<String>,
    pub search: Vec<String>,
    pub options: Vec<String>,
    /// Every network it is on is internal.
    pub internal: bool,
}

/// What a container's primary sandbox network offers.
pub struct PrimaryNet<'a> {
    pub cfg: &'a NetworkConfig,
    /// Its DNS server address, when one runs.
    pub dns: Option<String>,
}

/// Resolve `spec`'s DNS settings: its own, then its primary network's
/// (`primary`, None when it is not on a sandbox), then `defaults`.
/// `internal` says whether all its networks are internal.
pub fn dns_plan(spec: &ContainerSpec, primary: Option<PrimaryNet>, defaults: &NetworkDefaults, internal: bool) -> DnsPlan {
    let none = Vec::new();
    let (net_up, net_search) = primary.as_ref().map(|p| (&p.cfg.dns_upstreams, &p.cfg.dns_search)).unwrap_or((&none, &none));
    let gateway = primary.as_ref().and_then(|p| p.dns.clone()).filter(|_| defaults.embedded_dns);
    let nameservers = match &gateway {
        Some(gw) => vec![gw.clone()],
        None => first_set(&[&spec.dns, net_up, &defaults.dns_upstreams]),
    };
    DnsPlan {
        embedded: gateway.is_some(),
        nameservers,
        search: first_set(&[&spec.dns_search, net_search, &defaults.dns_search]),
        options: first_set(&[&spec.dns_options, &defaults.dns_options]),
        internal,
    }
}

/// [`dns_plan`] for `spec` from the settings on disk. `existing` finds the
/// owner of a joined (`NetworkMode::Container`) container's netns.
pub fn plan_for(engine: &Engine, spec: &ContainerSpec, existing: &[Record]) -> Result<DnsPlan> {
    let defaults = crate::netconfig::defaults(&engine.paths)?;
    let owner_spec = match &spec.network {
        NetworkMode::Container(x) => existing.iter().find(|o| &o.id == x || &o.name == x).map(|o| &netns_owner(o, existing).spec),
        _ => Some(spec),
    };
    let nets = owner_spec.map(|s| s.sandbox_networks()).unwrap_or_default();
    let mut cfgs = Vec::new();
    for (n, _) in &nets {
        cfgs.push(crate::netconfig::get(&engine.paths, n)?.unwrap_or_else(|| NetworkConfig { name: n.clone(), ..Default::default() }));
    }
    let internal = !cfgs.is_empty() && cfgs.iter().all(|c| c.internal);
    let primary = match cfgs.first() {
        Some(cfg) => {
            let dns = match engine.runtime.sandbox_dns(&cfg.name) {
                Ok(d) => d,
                Err(Error::Unsupported(_)) => None,
                Err(e) => return Err(e),
            };
            Some(PrimaryNet { cfg, dns })
        }
        None => None,
    };
    Ok(dns_plan(spec, primary, &defaults, internal))
}

/// Every network: the sandboxes on disk, the configured ones and any that
/// records name, each with the containers attached directly (not those
/// joining a member's netns), its DNS records and settings. Sorted by name.
pub fn list(engine: &Engine) -> Result<Vec<hullr_core::NetworkInfo>> {
    let sandboxes = match engine.runtime.list_sandboxes() {
        Ok(s) => s,
        // No local runtime (macOS host): there is nothing on disk to show.
        Err(Error::Unsupported(_)) => vec![],
        Err(e) => return Err(e),
    };
    let recs = load(engine)?;
    let running: Vec<bool> = recs.iter().map(|r| engine.is_running(&r.id)).collect();
    let cfgs = crate::netconfig::list(&engine.paths)?;
    let defaults = crate::netconfig::defaults(&engine.paths)?;
    let mut out = collect(sandboxes, &recs, &running, &cfgs, &defaults);
    for n in &mut out {
        n.stats = engine.runtime.dns_stats(&n.name).unwrap_or(None);
    }
    Ok(out)
}

fn collect(
    sandboxes: Vec<hullr_runtime::SandboxInfo>,
    recs: &[Record],
    running: &[bool],
    cfgs: &[NetworkConfig],
    defaults: &NetworkDefaults,
) -> Vec<hullr_core::NetworkInfo> {
    let mut out: Vec<hullr_core::NetworkInfo> = sandboxes
        .into_iter()
        .map(|s| hullr_core::NetworkInfo {
            name: s.name,
            subnet: format!("10.{}.0.0/{}", s.subnet, hullr_core::SANDBOX_PREFIX),
            gateway: hullr_core::sandbox_gateway(s.subnet),
            running: s.running,
            dns: s.dns,
            ..Default::default()
        })
        .collect();
    let slot = |out: &mut Vec<hullr_core::NetworkInfo>, net: &str| match out.iter().position(|n| n.name == net) {
        Some(i) => i,
        None => {
            out.push(hullr_core::NetworkInfo { name: net.to_string(), ..Default::default() });
            out.len() - 1
        }
    };
    for c in cfgs {
        slot(&mut out, &c.name);
    }
    for (r, up) in recs.iter().zip(running) {
        for (net, ip) in r.spec.sandbox_networks() {
            let i = slot(&mut out, &net);
            out[i].containers.push(hullr_core::NetworkMember {
                id: r.id.clone(),
                name: r.name.clone(),
                ip,
                running: *up,
                hostname: r.spec.hostname.clone().unwrap_or_else(|| r.id.chars().take(12).collect()),
                aliases: r.spec.aliases_on(&net),
                dns: r.spec.dns.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    for n in &mut out {
        n.containers.sort_by(|a, b| a.name.cmp(&b.name));
        let cfg = cfgs.iter().find(|c| c.name == n.name);
        let empty = NetworkConfig::default();
        let c = cfg.unwrap_or(&empty);
        n.configured = cfg.is_some();
        n.internal = c.internal;
        n.labels = c.labels.clone();
        n.upstreams = first_set(&[&c.dns_upstreams, &defaults.dns_upstreams]);
        n.search = first_set(&[&c.dns_search, &defaults.dns_search]);
        if n.subnet.is_empty() {
            if let Some(sub) = c.subnet {
                n.subnet = format!("10.{sub}.0.0/{}", hullr_core::SANDBOX_PREFIX);
                n.gateway = hullr_core::sandbox_gateway(sub);
            }
        }
        n.records = records_of(&n.name, recs);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hullr_core::{NetworkAttach, Platform};

    fn rec(id: &str, project: &str, network: NetworkMode, ip: Option<&str>, aliases: &[&str]) -> Record {
        let mut spec = ContainerSpec { network, ip: ip.map(Into::into), ..Default::default() };
        spec.aliases = aliases.iter().map(|s| s.to_string()).collect();
        spec.labels.insert(labels::PROJECT.into(), project.into());
        Record {
            id: id.into(),
            name: format!("{project}-{id}-1"),
            image: "x".into(),
            image_id: "x".into(),
            command: vec![],
            created: 0,
            platform: Platform::parse("linux/amd64").unwrap(),
            spec,
            healthcheck: None,
            health: None,
            volumes: vec![],
        }
    }

    fn sandbox(n: &str) -> NetworkMode {
        NetworkMode::Sandbox(n.into())
    }

    #[test]
    fn pick_ip_avoids_used_and_rejects_taken_request() {
        let first = hullr_core::sandbox_ip(90, "a", 0);
        let used = std::slice::from_ref(&first);
        let ip = pick_ip(90, "a", None, used).unwrap();
        assert_ne!(ip, first);
        assert!(ip.starts_with("10.90."));
        assert_eq!(pick_ip(90, "a", Some("10.90.0.9".into()), &[]).unwrap(), "10.90.0.9");
        assert_eq!(pick_ip(90, "a", Some(first.clone()), used), Err(first.clone()));
    }

    #[test]
    fn stale_address_from_another_subnet_is_replaced() {
        let old = "10.89.113.215".to_string();
        let ip = pick_ip(93, "karakeep-meilisearch-1", Some(old.clone()), &[]).unwrap();
        assert_ne!(ip, old);
        assert!(ip.starts_with("10.93."), "{ip}");
        assert!(ip_on_subnet(&ip, 93));
        assert!(!ip_on_subnet(&old, 93));
        // A live address on this subnet is kept.
        assert_eq!(pick_ip(93, "x", Some("10.93.1.8".into()), &[]).unwrap(), "10.93.1.8");
    }

    #[test]
    fn stale_address_refresh_updates_peers_and_dns() {
        let mut meili = rec("meili", "karakeep", sandbox("karakeep"), Some("10.89.113.215"), &["meilisearch"]);
        meili.name = "karakeep-meilisearch-1".into();
        let web = rec("web", "karakeep", sandbox("karakeep"), Some("10.93.0.4"), &["web"]);
        let ip = pick_ip(93, &meili.name, meili.spec.ip.clone(), &[]).unwrap();
        assert!(ip.starts_with("10.93."), "{ip}");
        meili.spec.ip = Some(ip.clone());
        let all = vec![meili.clone(), web.clone()];
        let h = hosts(&web, &all);
        assert_eq!(h.iter().find(|(n, _)| n == "meilisearch").map(|(_, a)| a.as_str()), Some(ip.as_str()));
        assert!(!h.iter().any(|(_, a)| a == "10.89.113.215"), "stale address still in peers: {h:?}");
        let t = table(
            "karakeep",
            &all,
            &NetworkConfig { name: "karakeep".into(), ..Default::default() },
            &NetworkDefaults::default(),
        );
        assert!(t.clients.contains_key(&ip), "DNS table missing {ip}");
        assert!(!t.clients.contains_key("10.89.113.215"));
        assert_eq!(t.lookup("10.93.0.4", "meilisearch").unwrap().to_string(), ip);
    }

    #[test]
    fn set_ip_targets_primary_or_extra() {
        let mut s = ContainerSpec { network: sandbox("a"), ..Default::default() };
        s.networks = vec![NetworkAttach { name: "b".into(), ..Default::default() }];
        set_ip(&mut s, "a", "10.89.0.2".into());
        set_ip(&mut s, "b", "10.90.0.2".into());
        assert_eq!(s.ip.as_deref(), Some("10.89.0.2"));
        assert_eq!(s.networks[0].ip.as_deref(), Some("10.90.0.2"));
    }

    #[test]
    fn hosts_span_projects_on_shared_network() {
        let mut web = rec("web", "a", sandbox("a"), Some("10.89.0.2"), &["web"]);
        web.spec.networks = vec![NetworkAttach { name: "shared".into(), ip: Some("10.90.0.2".into()), aliases: vec![] }];
        let db = rec("db", "a", sandbox("a"), Some("10.89.0.3"), &["db"]);
        let proxy = rec("proxy", "b", sandbox("shared"), Some("10.90.0.4"), &["proxy"]);
        let other = rec("other", "b", sandbox("b"), Some("10.91.0.5"), &["other"]);
        let all = vec![web.clone(), db.clone(), proxy.clone(), other];

        let h = hosts(&web, &all);
        let get = |h: &[(String, String)], n: &str| h.iter().find(|(x, _)| x == n).map(|(_, ip)| ip.clone());
        assert_eq!(get(&h, "db").as_deref(), Some("10.89.0.3"));
        assert_eq!(get(&h, "proxy").as_deref(), Some("10.90.0.4"));
        assert_eq!(get(&h, "web").as_deref(), Some("10.89.0.2"), "primary network address first");
        assert_eq!(get(&h, "other"), None, "not on a shared network");

        let h = hosts(&proxy, &all);
        assert_eq!(get(&h, "web").as_deref(), Some("10.90.0.2"));
        assert_eq!(get(&h, "a-web-1").as_deref(), Some("10.90.0.2"));
        assert_eq!(get(&h, "db"), None, "db is only on project a's network");
    }

    #[test]
    fn own_project_wins_name_clash() {
        let a_db = rec("db", "a", sandbox("shared"), Some("10.90.0.2"), &["db"]);
        let b_db = rec("db2", "b", sandbox("shared"), Some("10.90.0.3"), &["db"]);
        let b_app = rec("app", "b", sandbox("shared"), Some("10.90.0.4"), &["app"]);
        let all = vec![a_db, b_db, b_app.clone()];
        let h = hosts(&b_app, &all);
        assert_eq!(h.iter().find(|(n, _)| n == "db").unwrap().1, "10.90.0.3");
    }

    #[test]
    fn joined_containers_resolve_to_owner_and_see_its_peers() {
        let owner = rec("vpn", "a", sandbox("a"), Some("10.89.0.2"), &["vpn"]);
        let joiner = rec("app", "a", NetworkMode::Container("vpn".into()), None, &["app"]);
        let db = rec("db", "a", sandbox("a"), Some("10.89.0.3"), &["db"]);
        let all = vec![owner, joiner.clone(), db.clone()];
        assert_eq!(networks_of(&joiner, &all), vec!["a".to_string()]);
        let h = hosts(&db, &all);
        assert_eq!(h.iter().find(|(n, _)| n == "app").unwrap().1, "10.89.0.2");
        assert!(hosts(&joiner, &all).iter().any(|(n, ip)| n == "db" && ip == "10.89.0.3"));
    }

    #[test]
    fn collect_merges_sandboxes_and_members() {
        let sb = |name: &str, subnet: u8, running: bool| hullr_runtime::SandboxInfo { name: name.into(), subnet, running, dns: running };
        let mut web = rec("web", "a", sandbox("a"), Some("10.89.0.2"), &[]);
        web.spec.networks = vec![NetworkAttach { name: "shared".into(), ip: Some("10.90.0.2".into()), aliases: vec![] }];
        let ghost = rec("g", "b", sandbox("gone"), Some("10.91.0.2"), &[]);
        let host = rec("h", "b", NetworkMode::Host, None, &[]);
        web.spec.networks[0].aliases = vec!["api".into()];
        web.spec.dns = vec!["9.9.9.9".into()];
        let cfgs = vec![
            NetworkConfig { name: "shared".into(), internal: true, dns_search: vec!["corp".into()], ..Default::default() },
            NetworkConfig { name: "planned".into(), subnet: Some(120), ..Default::default() },
        ];
        let defaults = NetworkDefaults { dns_upstreams: vec!["1.1.1.1".into()], ..Default::default() };
        let out = collect(vec![sb("shared", 90, true), sb("a", 89, false)], &[web, ghost, host], &[true, false, true], &cfgs, &defaults);

        assert_eq!(out.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["a", "gone", "planned", "shared"]);
        assert_eq!((out[0].subnet.as_str(), out[0].running, out[0].gateway.as_str()), ("10.89.0.0/16", false, "10.89.0.1"));
        assert!(!out[0].configured && !out[0].dns);
        assert_eq!(out[1].subnet, "", "named by a record only");
        assert_eq!((out[2].subnet.as_str(), out[2].gateway.as_str(), out[2].configured), ("10.120.0.0/16", "10.120.0.1", true));
        let shared = &out[3];
        assert!(shared.running && shared.dns && shared.internal);
        assert_eq!((shared.upstreams.clone(), shared.search.clone()), (vec!["1.1.1.1".to_string()], vec!["corp".to_string()]));
        assert_eq!(shared.containers.len(), 1);
        assert_eq!(
            shared.containers[0],
            hullr_core::NetworkMember {
                id: "web".into(),
                name: "a-web-1".into(),
                ip: Some("10.90.0.2".into()),
                running: true,
                hostname: "web".into(),
                aliases: vec!["api".into()],
                dns: vec!["9.9.9.9".into()],
            }
        );
        let names: Vec<(&str, DnsRecordKind)> = shared.records.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(names, [("a-web-1", DnsRecordKind::Name), ("api", DnsRecordKind::Alias)]);
        assert!(out[0].records.iter().all(|r| r.name != "api"), "alias is for shared only");
    }

    #[test]
    fn records_list_joined_containers_under_the_owner_address() {
        let owner = rec("vpn", "a", sandbox("a"), Some("10.89.0.2"), &["vpn"]);
        let joiner = rec("app", "a", NetworkMode::Container("vpn".into()), None, &["app"]);
        let r = records_of("a", &[owner, joiner]);
        let got: Vec<(&str, &str, DnsRecordKind)> = r.iter().map(|r| (r.name.as_str(), r.ip.as_str(), r.kind)).collect();
        assert_eq!(
            got,
            [
                ("a-app-1", "10.89.0.2", DnsRecordKind::Joined),
                ("a-vpn-1", "10.89.0.2", DnsRecordKind::Name),
                ("app", "10.89.0.2", DnsRecordKind::Joined),
                ("vpn", "10.89.0.2", DnsRecordKind::Alias),
            ]
        );
    }

    #[test]
    fn table_holds_each_members_view_and_upstreams() {
        let a_db = rec("db", "a", sandbox("shared"), Some("10.90.0.2"), &["db"]);
        let b_db = rec("db2", "b", sandbox("shared"), Some("10.90.0.3"), &["db"]);
        let mut b_app = rec("app", "b", sandbox("shared"), Some("10.90.0.4"), &["app"]);
        b_app.spec.dns = vec!["9.9.9.9".into()];
        b_app.spec.extra_hosts = vec![("ext".into(), "1.2.3.4".into())];
        let all = vec![a_db, b_db, b_app];
        let cfg = NetworkConfig { name: "shared".into(), dns_search: vec!["corp".into()], ..Default::default() };
        let defaults = NetworkDefaults { dns_upstreams: vec!["1.1.1.1".into()], ..Default::default() };
        let t = table("shared", &all, &cfg, &defaults);
        assert_eq!((t.upstreams.clone(), t.search.clone(), t.internal), (vec!["1.1.1.1".to_string()], vec!["corp".to_string()], false));
        assert_eq!(t.clients.len(), 3);
        assert_eq!(t.lookup("10.90.0.4", "db").unwrap().to_string(), "10.90.0.3", "own project wins");
        assert_eq!(t.lookup("10.90.0.2", "db").unwrap().to_string(), "10.90.0.2");
        assert_eq!(t.lookup("10.90.0.4", "ext"), None, "extra hosts stay in /etc/hosts");
        assert_eq!(t.clients["10.90.0.4"].upstreams, ["9.9.9.9"]);
        let internal = NetworkConfig { internal: true, ..cfg };
        assert!(table("shared", &all, &internal, &defaults).internal);
    }

    #[test]
    fn dns_plan_precedence() {
        let defaults = NetworkDefaults {
            dns_upstreams: vec!["1.1.1.1".into()],
            dns_search: vec!["def".into()],
            dns_options: vec!["ndots:2".into()],
            ..Default::default()
        };
        let cfg = NetworkConfig { name: "n".into(), dns_upstreams: vec!["8.8.8.8".into()], dns_search: vec!["net".into()], ..Default::default() };
        let mut spec = ContainerSpec { network: sandbox("n"), ..Default::default() };
        let with_dns = || Some(PrimaryNet { cfg: &cfg, dns: Some("10.89.0.1".into()) });
        let p = dns_plan(&spec, with_dns(), &defaults, false);
        assert_eq!(p, DnsPlan {
            embedded: true,
            nameservers: vec!["10.89.0.1".into()],
            search: vec!["net".into()],
            options: vec!["ndots:2".into()],
            internal: false,
        });
        // Its own settings win; upstreams stay in the DNS table.
        spec.dns = vec!["9.9.9.9".into()];
        spec.dns_search = vec!["own".into()];
        let p = dns_plan(&spec, with_dns(), &defaults, true);
        assert_eq!((p.nameservers, p.search, p.internal), (vec!["10.89.0.1".to_string()], vec!["own".to_string()], true));
        // No DNS server (old sandbox or turned off): upstreams by precedence.
        let p = dns_plan(&spec, Some(PrimaryNet { cfg: &cfg, dns: None }), &defaults, false);
        assert_eq!((p.embedded, p.nameservers), (false, vec!["9.9.9.9".to_string()]));
        spec.dns.clear();
        let p = dns_plan(&spec, Some(PrimaryNet { cfg: &cfg, dns: None }), &defaults, false);
        assert_eq!(p.nameservers, ["8.8.8.8"]);
        let off = NetworkDefaults { embedded_dns: false, ..defaults.clone() };
        assert!(!dns_plan(&spec, with_dns(), &off, false).embedded);
        let private = ContainerSpec::default();
        let p = dns_plan(&private, None, &defaults, false);
        assert_eq!((p.embedded, p.nameservers, p.search), (false, vec!["1.1.1.1".to_string()], vec!["def".to_string()]));
        assert_eq!(dns_plan(&private, None, &NetworkDefaults::default(), false), DnsPlan::default());
    }

    /// Two compose projects on one external network, end to end from YAML.
    #[test]
    fn compose_alias_reaches_other_project() {
        let load = |yaml: &str| {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("compose.yaml"), yaml).unwrap();
            let o = hullr_core::ComposeOptions { project_dir: d.path().into(), ..Default::default() };
            (hullr_compose::load(&o).unwrap(), d)
        };
        let (db, _d1) = load(
            "name: db\nservices:\n  postgres:\n    image: x\n    networks:\n      shared_net:\n        aliases:\n          - psql\nnetworks:\n  shared_net:\n    external: true\n    name: shared-net\n",
        );
        let (app, _d2) = load(
            "name: app\nservices:\n  web:\n    image: x\n    networks: [default, shared_net]\nnetworks:\n  shared_net:\n    external: true\n    name: shared-net\n",
        );
        let to_rec = |p: &hullr_compose::Project, svc: &str, id: &str, ips: &[&str]| {
            let mut spec = p.container_spec(svc).unwrap();
            spec.ip = Some(ips[0].into());
            for (a, ip) in spec.networks.iter_mut().zip(&ips[1..]) {
                a.ip = Some(ip.to_string());
            }
            let mut r = rec(id, &p.name, NetworkMode::Private, None, &[]);
            r.name = spec.name.clone().unwrap();
            r.spec = spec;
            r
        };
        let pg = to_rec(&db, "postgres", "pg", &["10.90.0.2"]);
        let web = to_rec(&app, "web", "web", &["10.89.0.2", "10.90.0.3"]);
        let all = vec![pg.clone(), web.clone()];
        assert!(hosts(&web, &all).contains(&("psql".into(), "10.90.0.2".into())));
    }

    #[test]
    fn fill_uses_runtime_address_then_shim_default() {
        let mut spec = ContainerSpec { network: sandbox("shared"), ..Default::default() };
        spec.networks = vec![NetworkAttach { name: "other".into(), ..Default::default() }];
        let actual = |n: &str| (n == "shared").then(|| "10.90.0.7".to_string());
        let sbs = vec![hullr_runtime::SandboxInfo { name: "other".into(), subnet: 91, running: true, dns: true }];
        assert!(fill(&mut spec, "c1", vec!["shared".into(), "other".into()], &actual, &sbs));
        assert_eq!(spec.ip.as_deref(), Some("10.90.0.7"), "the address it really has");
        assert_eq!(spec.networks[0].ip, Some(hullr_core::sandbox_ip(91, "c1", 0)), "what the shim derives");
        let mut bare = ContainerSpec { network: sandbox("gone"), ..Default::default() };
        assert!(!fill(&mut bare, "c1", vec!["gone".into()], &|_| None, &[]));
        assert!(bare.ip.is_none());
    }

    #[test]
    fn extra_hosts_come_first() {
        let mut a = rec("a", "p", sandbox("n"), Some("10.89.0.2"), &["db"]);
        a.spec.extra_hosts = vec![("db".into(), "1.2.3.4".into())];
        let all = vec![a.clone()];
        assert_eq!(hosts(&a, &all)[0], ("db".into(), "1.2.3.4".into()));
        assert_eq!(hosts(&a, &all).iter().filter(|(n, _)| n == "db").count(), 1);
    }
}
