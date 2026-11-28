//! Sandbox networks: per-network addresses and `/etc/hosts` peers.
//!
//! Records are the source of truth. A container's address on each network
//! is picked at create (unique among the records on that network) and kept
//! in its record. Its `/etc/hosts` lists every container sharing one of its
//! networks (name and aliases), and is rewritten for all of them whenever a
//! member is created or removed, so containers from different compose
//! projects on one external network resolve each other.

use crate::records::Record;
use crate::Engine;
use hullr_core::{labels, ContainerSpec, Error, NetworkMode, Result};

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
        let subnet = engine.runtime.ensure_sandbox(&net)?;
        let ip = pick_ip(subnet, key, want, &used_ips(&net, existing))
            .map_err(|ip| Error::Conflict(format!("address {ip} is already in use on network '{net}'")))?;
        set_ip(spec, &net, ip);
    }
    Ok(())
}

/// A requested address if free (else `Err(it)`), or the first free
/// candidate for `key`.
fn pick_ip(subnet: u8, key: &str, want: Option<String>, used: &[String]) -> std::result::Result<String, String> {
    match want {
        Some(ip) if used.contains(&ip) => Err(ip),
        Some(ip) => Ok(ip),
        None => Ok((0..).map(|i| hullr_core::sandbox_ip(subnet, key, i)).find(|ip| !used.contains(ip)).unwrap_or_default()),
    }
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

/// `/etc/hosts` entries for `r`: its own `extra_hosts`, then every name on
/// the networks it shares. Its own compose project wins name clashes, then
/// the earlier (primary first) network.
pub fn hosts(r: &Record, all: &[Record]) -> Vec<(String, String)> {
    let mut out = r.spec.extra_hosts.clone();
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
    for (_, _, o, ip) in members {
        // The member itself, then containers sharing its netns.
        let joined = all.iter().filter(|j| j.id != o.id && netns_owner(j, all).id == o.id);
        for c in std::iter::once(o).chain(joined) {
            for name in std::iter::once(&c.name).chain(&c.spec.aliases) {
                if !out.iter().any(|(h, _)| h == name) {
                    out.push((name.clone(), ip.clone()));
                }
            }
        }
    }
    out
}

/// Rewrite `/etc/hosts` of every container on any of `nets` (members and
/// containers joined to them) from the current records.
pub fn refresh(engine: &Engine, nets: &[String]) -> Result<()> {
    if nets.is_empty() {
        return Ok(());
    }
    let all = load(engine)?;
    for r in &all {
        if !networks_of(r, &all).iter().any(|n| nets.contains(n)) {
            continue;
        }
        match engine.runtime.set_hosts(&r.id, &hosts(r, &all)) {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Every network: the sandboxes on disk plus any that records name, each
/// with the containers attached directly (not those joining a member's
/// netns). Sorted by name.
pub fn list(engine: &Engine) -> Result<Vec<hullr_core::NetworkInfo>> {
    let sandboxes = match engine.runtime.list_sandboxes() {
        Ok(s) => s,
        // No local runtime (macOS host): there is nothing on disk to show.
        Err(Error::Unsupported(_)) => vec![],
        Err(e) => return Err(e),
    };
    let recs = load(engine)?;
    let running: Vec<bool> = recs.iter().map(|r| engine.is_running(&r.id)).collect();
    Ok(collect(sandboxes, &recs, &running))
}

/// Merge sandboxes and record attachments (`running[i]` is for `recs[i]`).
fn collect(sandboxes: Vec<hullr_runtime::SandboxInfo>, recs: &[Record], running: &[bool]) -> Vec<hullr_core::NetworkInfo> {
    let mut out: Vec<hullr_core::NetworkInfo> = sandboxes
        .into_iter()
        .map(|s| hullr_core::NetworkInfo {
            name: s.name,
            subnet: format!("10.{}.0.0/{}", s.subnet, hullr_core::SANDBOX_PREFIX),
            running: s.running,
            containers: vec![],
        })
        .collect();
    for (r, up) in recs.iter().zip(running) {
        for (net, ip) in r.spec.sandbox_networks() {
            let i = match out.iter().position(|n| n.name == net) {
                Some(i) => i,
                None => {
                    out.push(hullr_core::NetworkInfo { name: net, ..Default::default() });
                    out.len() - 1
                }
            };
            out[i].containers.push(hullr_core::NetworkMember { id: r.id.clone(), name: r.name.clone(), ip, running: *up });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    for n in &mut out {
        n.containers.sort_by(|a, b| a.name.cmp(&b.name));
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
    fn set_ip_targets_primary_or_extra() {
        let mut s = ContainerSpec { network: sandbox("a"), ..Default::default() };
        s.networks = vec![NetworkAttach { name: "b".into(), ip: None }];
        set_ip(&mut s, "a", "10.89.0.2".into());
        set_ip(&mut s, "b", "10.90.0.2".into());
        assert_eq!(s.ip.as_deref(), Some("10.89.0.2"));
        assert_eq!(s.networks[0].ip.as_deref(), Some("10.90.0.2"));
    }

    #[test]
    fn hosts_span_projects_on_shared_network() {
        let mut web = rec("web", "a", sandbox("a"), Some("10.89.0.2"), &["web"]);
        web.spec.networks = vec![NetworkAttach { name: "shared".into(), ip: Some("10.90.0.2".into()) }];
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
        let sb = |name: &str, subnet: u8, running: bool| hullr_runtime::SandboxInfo { name: name.into(), subnet, running };
        let mut web = rec("web", "a", sandbox("a"), Some("10.89.0.2"), &[]);
        web.spec.networks = vec![NetworkAttach { name: "shared".into(), ip: Some("10.90.0.2".into()) }];
        let ghost = rec("g", "b", sandbox("gone"), Some("10.91.0.2"), &[]);
        let host = rec("h", "b", NetworkMode::Host, None, &[]);
        let out = collect(vec![sb("shared", 90, true), sb("a", 89, false)], &[web, ghost, host], &[true, false, true]);

        assert_eq!(out.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["a", "gone", "shared"]);
        assert_eq!((out[0].subnet.as_str(), out[0].running), ("10.89.0.0/16", false));
        assert_eq!(out[1].subnet, "", "named by a record only");
        let shared = &out[2];
        assert!(shared.running);
        assert_eq!(shared.containers.len(), 1);
        assert_eq!(
            shared.containers[0],
            hullr_core::NetworkMember { id: "web".into(), name: "a-web-1".into(), ip: Some("10.90.0.2".into()), running: true }
        );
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
        spec.networks = vec![NetworkAttach { name: "other".into(), ip: None }];
        let actual = |n: &str| (n == "shared").then(|| "10.90.0.7".to_string());
        let sbs = vec![hullr_runtime::SandboxInfo { name: "other".into(), subnet: 91, running: true }];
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
