//! Network settings and the operations that change them.
//!
//! Settings live in files, so several hullr processes can share them:
//! `<root>/networks/<name>.json` holds one network's [`NetworkConfig`]
//! (from `network create` or a compose file) and `<root>/network.json` the
//! [`NetworkDefaults`] every network starts from. A network nobody
//! configured is still usable: naming it on a container makes it with the
//! defaults.

use crate::records::{self, Record};
use crate::{lock::FileLock, networks, Engine};
use hullr_core::paths::Paths;
use hullr_core::{Error, NetworkConfig, NetworkConnect, NetworkDefaults, NetworkInfo, NetworkMode, Result};
use std::path::PathBuf;

/// Reject names that are not usable as a network (and a file name).
pub fn check_name(name: &str) -> Result<()> {
    let ok = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    if !ok {
        return Err(Error::Invalid(format!("invalid network name '{name}' (letters, digits, '_', '.', '-')")));
    }
    Ok(())
}

/// Reject DNS server entries the embedded server could not use.
pub fn check_servers(list: &[String]) -> Result<()> {
    match list.iter().find(|s| hullr_runtime::dns::parse_server(s).is_none()) {
        Some(bad) => Err(Error::Invalid(format!("invalid DNS server '{bad}' (an IP address, optionally with :port)"))),
        None => Ok(()),
    }
}

fn file(paths: &Paths, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(paths.networks().join(format!("{name}.json")))
}

/// The settings of network `name`, if it has any.
pub fn get(paths: &Paths, name: &str) -> Result<Option<NetworkConfig>> {
    let Ok(f) = file(paths, name) else { return Ok(None) };
    match std::fs::read(&f) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Every configured network, by name.
pub fn list(paths: &Paths) -> Result<Vec<NetworkConfig>> {
    let rd = match std::fs::read_dir(paths.networks()) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "json") {
            out.push(serde_json::from_slice::<NetworkConfig>(&std::fs::read(&p)?)?);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Store a network's settings.
pub fn save(paths: &Paths, cfg: &NetworkConfig) -> Result<()> {
    if let Some(n) = cfg.subnet {
        if !(1..=254).contains(&n) {
            return Err(Error::Invalid(format!("subnet 10.{n}.0.0/16 is out of range")));
        }
    }
    check_servers(&cfg.dns_upstreams)?;
    let f = file(paths, &cfg.name)?;
    std::fs::create_dir_all(paths.networks())?;
    hullr_core::paths::write_atomic(&f, &serde_json::to_vec_pretty(cfg)?)?;
    Ok(())
}

/// Forget a network's settings (none is fine).
pub fn delete(paths: &Paths, name: &str) -> Result<()> {
    match std::fs::remove_file(file(paths, name)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The network defaults (built-in ones when never set).
pub fn defaults(paths: &Paths) -> Result<NetworkDefaults> {
    match std::fs::read(paths.network_defaults()) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NetworkDefaults::default()),
        Err(e) => Err(e.into()),
    }
}

fn create_lock(engine: &Engine) -> Result<FileLock> {
    FileLock::acquire(&engine.paths.engine().join("create.lock"))
}

/// Records attached directly to `net`.
fn members<'a>(net: &str, recs: &'a [Record]) -> Vec<&'a Record> {
    recs.iter().filter(|r| r.spec.sandbox_networks().iter().any(|(n, _)| n == net)).collect()
}

/// A sandbox call that is a no-op where there is no local runtime.
fn local<T: Default>(r: Result<T>) -> Result<T> {
    match r {
        Err(Error::Unsupported(_)) => Ok(T::default()),
        r => r,
    }
}

/// `network inspect` of one network.
pub fn inspect(engine: &Engine, name: &str) -> Result<NetworkInfo> {
    networks::list(engine)?
        .into_iter()
        .find(|n| n.name == name)
        .ok_or_else(|| Error::NotFound(format!("no such network: {name}")))
}

/// Store `cfg` and start the network (bridge and DNS server).
pub fn create(engine: &Engine, cfg: NetworkConfig) -> Result<NetworkInfo> {
    {
        let _l = create_lock(engine)?;
        save(&engine.paths, &cfg)?;
        let recs = records::list(&engine.paths)?;
        if let Err(e) = local(networks::ensure(engine, &cfg.name, &recs).map(|_| ())) {
            // A subnet clash must not leave settings that can never start.
            if matches!(e, Error::Conflict(_)) && members(&cfg.name, &recs).is_empty() {
                let _ = delete(&engine.paths, &cfg.name);
            }
            return Err(e);
        }
        local(networks::refresh(engine, std::slice::from_ref(&cfg.name)))?;
    }
    inspect(engine, &cfg.name)
}

/// Remove a network. Members block it; with `force` stopped members are
/// detached first (running ones still block).
pub fn remove(engine: &Engine, name: &str, force: bool) -> Result<()> {
    check_name(name)?;
    let _l = create_lock(engine)?;
    let recs = networks::load(engine)?;
    let attached = members(name, &recs);
    let known = get(&engine.paths, name)?.is_some()
        || !attached.is_empty()
        || local(engine.runtime.list_sandboxes())?.iter().any(|s| s.name == name);
    if !known {
        return Err(Error::NotFound(format!("no such network: {name}")));
    }
    let names = |rs: &[&Record]| rs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
    let running: Vec<&Record> = attached.iter().copied().filter(|r| engine.is_running(&r.id)).collect();
    if !running.is_empty() || (!attached.is_empty() && !force) {
        let busy = if running.is_empty() { &attached } else { &running };
        return Err(Error::Conflict(format!(
            "network {name} has containers attached ({}); remove or disconnect them first{}",
            names(busy),
            if running.is_empty() { " (or use --force)" } else { "" }
        )));
    }
    let mut touched = Vec::new();
    for r in attached {
        let mut r = r.clone();
        detach(&mut r.spec, name);
        update_runtime(engine, &r, &recs)?;
        records::save(&engine.paths, &r)?;
        touched.extend(networks::networks_of(&r, &recs));
    }
    delete(&engine.paths, name)?;
    local(engine.runtime.remove_sandbox(name))?;
    touched.retain(|n| n != name);
    networks::refresh(engine, &touched)
}

/// Remove every network without members; returns their names.
pub fn prune(engine: &Engine) -> Result<Vec<String>> {
    let idle: Vec<String> = networks::list(engine)?.into_iter().filter(|n| n.containers.is_empty()).map(|n| n.name).collect();
    let mut out = Vec::new();
    for n in idle {
        match remove(engine, &n, false) {
            Ok(()) => out.push(n),
            // Gained a member meanwhile, or already gone.
            Err(Error::Conflict(_)) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Take `net` out of `spec`: a primary network is replaced by the next
/// extra one (its aliases kept), or by private networking.
fn detach(spec: &mut hullr_core::ContainerSpec, net: &str) {
    if matches!(&spec.network, NetworkMode::Sandbox(p) if p == net) {
        if spec.networks.is_empty() {
            spec.network = NetworkMode::Private;
            spec.ip = None;
        } else {
            let next = spec.networks.remove(0);
            spec.network = NetworkMode::Sandbox(next.name);
            spec.ip = next.ip;
            for a in next.aliases {
                if !spec.aliases.contains(&a) {
                    spec.aliases.push(a);
                }
            }
        }
    } else {
        spec.networks.retain(|a| a.name != net);
    }
}

/// Rewrite a container's runtime spec (networks and DNS) from its record,
/// so its next start uses them.
pub(crate) fn update_runtime(engine: &Engine, r: &Record, recs: &[Record]) -> Result<()> {
    let mut run = match engine.runtime.run_spec(&r.id) {
        Ok(s) => s,
        Err(Error::NotFound(_)) | Err(Error::Unsupported(_)) => return Ok(()),
        Err(e) => return Err(e),
    };
    run.network = r.spec.network.clone();
    run.ip = r.spec.ip.clone();
    run.networks = r.spec.networks.clone();
    let plan = networks::plan_for(engine, &r.spec, recs)?;
    run.embedded_dns = plan.embedded;
    run.dns = plan.nameservers;
    run.dns_search = plan.search;
    run.dns_options = plan.options;
    run.internal = plan.internal;
    engine.runtime.update_spec(&run)
}

/// Attach a container to a network. It gets its link at its next start;
/// names resolve at once.
pub fn connect(engine: &Engine, req: NetworkConnect) -> Result<()> {
    check_name(&req.network)?;
    let _l = create_lock(engine)?;
    let recs = networks::load(engine)?;
    let mut r = engine.find_record(&req.container)?;
    if r.spec.sandbox_networks().iter().any(|(n, _)| *n == req.network) {
        return Err(Error::Conflict(format!("container {} is already on network {}", r.name, req.network)));
    }
    match &r.spec.network {
        NetworkMode::Sandbox(_) => r.spec.networks.push(hullr_core::NetworkAttach {
            name: req.network.clone(),
            ip: req.ip.clone(),
            aliases: req.aliases.clone(),
        }),
        NetworkMode::Private | NetworkMode::None => {
            r.spec.network = NetworkMode::Sandbox(req.network.clone());
            r.spec.ip = req.ip.clone();
            for a in &req.aliases {
                if !r.spec.aliases.contains(a) {
                    r.spec.aliases.push(a.clone());
                }
            }
        }
        NetworkMode::Host | NetworkMode::Container(_) => {
            return Err(Error::Invalid(format!("container {} uses another network namespace", r.name)));
        }
    }
    let others: Vec<Record> = recs.iter().filter(|o| o.id != r.id).cloned().collect();
    networks::assign(engine, &mut r.spec, &r.name.clone(), &others)?;
    update_runtime(engine, &r, &recs)?;
    records::save(&engine.paths, &r)?;
    let all = records::list(&engine.paths)?;
    networks::refresh(engine, &networks::networks_of(&r, &all))
}

/// Detach a container from a network (applied at its next start).
pub fn disconnect(engine: &Engine, network: &str, container: &str) -> Result<()> {
    let _l = create_lock(engine)?;
    let recs = networks::load(engine)?;
    let mut r = engine.find_record(container)?;
    let before = networks::networks_of(&r, &recs);
    if !r.spec.sandbox_networks().iter().any(|(n, _)| n == network) {
        return Err(Error::NotFound(format!("container {} is not on network {network}", r.name)));
    }
    detach(&mut r.spec, network);
    update_runtime(engine, &r, &recs)?;
    records::save(&engine.paths, &r)?;
    networks::refresh(engine, &before)
}

/// Store new defaults and push them into every network's DNS table.
pub fn set_defaults(engine: &Engine, d: NetworkDefaults) -> Result<NetworkDefaults> {
    if !(1..=254).contains(&d.subnet_start) {
        return Err(Error::Invalid(format!("subnet start {} is out of range (1-254)", d.subnet_start)));
    }
    check_servers(&d.dns_upstreams)?;
    let _l = create_lock(engine)?;
    hullr_core::paths::write_atomic(&engine.paths.network_defaults(), &serde_json::to_vec_pretty(&d)?)?;
    let nets: Vec<String> = local(engine.runtime.list_sandboxes())?.into_iter().map(|s| s.name).collect();
    networks::refresh(engine, &nets)?;
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hullr_core::ContainerSpec;

    #[test]
    fn names_and_servers_are_checked() {
        assert!(check_name("my-net_1.x").is_ok());
        for bad in ["", "-x", "a/b", ".x", "a b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(check_servers(&["1.1.1.1".into(), "[::1]:53".into()]).is_ok());
        assert!(check_servers(&["dns.google".into()]).is_err());
    }

    #[test]
    fn settings_round_trip_on_disk() {
        let td = tempfile::tempdir().unwrap();
        let p = Paths::new(td.path());
        assert_eq!(defaults(&p).unwrap(), NetworkDefaults::default());
        assert!(list(&p).unwrap().is_empty());
        let cfg = NetworkConfig { name: "b".into(), subnet: Some(120), internal: true, ..Default::default() };
        save(&p, &cfg).unwrap();
        save(&p, &NetworkConfig { name: "a".into(), ..Default::default() }).unwrap();
        assert_eq!(get(&p, "b").unwrap(), Some(cfg));
        assert_eq!(list(&p).unwrap().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(save(&p, &NetworkConfig { name: "c".into(), subnet: Some(0), ..Default::default() }).is_err());
        assert!(save(&p, &NetworkConfig { name: "c".into(), dns_upstreams: vec!["x".into()], ..Default::default() }).is_err());
        delete(&p, "b").unwrap();
        delete(&p, "b").unwrap();
        assert_eq!(get(&p, "b").unwrap(), None);
        // Older files without the newer keys still load.
        std::fs::write(p.network_defaults(), "{}").unwrap();
        assert_eq!(defaults(&p).unwrap(), NetworkDefaults::default());
    }

    #[test]
    fn detach_promotes_the_next_network() {
        let mut s = ContainerSpec { network: NetworkMode::Sandbox("a".into()), ip: Some("10.89.0.2".into()), ..Default::default() };
        s.networks = vec![hullr_core::NetworkAttach { name: "b".into(), ip: Some("10.90.0.2".into()), aliases: vec!["api".into()] }];
        let mut extra = s.clone();
        detach(&mut extra, "b");
        assert!(extra.networks.is_empty());
        assert_eq!(extra.network, NetworkMode::Sandbox("a".into()));
        detach(&mut s, "a");
        assert_eq!((s.network.clone(), s.ip.as_deref(), s.aliases.clone()), (NetworkMode::Sandbox("b".into()), Some("10.90.0.2"), vec!["api".to_string()]));
        detach(&mut s, "b");
        assert_eq!((s.network, s.ip), (NetworkMode::Private, None));
    }
}
