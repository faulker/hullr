//! info, version, events, disk usage, prune, volumes, networks, build
//! cache, emulation.

use super::containers::join_labels;
use crate::cli::{BuilderCmd, EmulationCmd, EventsArgs, FormatArg, Global, InspectArgs, NetworkCmd, PruneArgs, SystemCmd, VolumeCmd};
use crate::output::filter::{self, Filters};
use crate::output::time::{self, rfc3339};
use crate::output::{self, ago};
use anyhow::{bail, Result};
use futures::StreamExt;
use hullr_core::*;
use serde_json::{json, Value};

/// Options for a prune command, from its `--filter` values.
fn prune_filters(list: &[String], base: PruneOptions) -> Result<PruneOptions> {
    let mut o = base;
    for f in list {
        match f.split_once('=') {
            Some(("until", v)) => o.until = Some(time::parse(v)? / 1000),
            Some(("label", v)) => o.labels.push(filter::label(v)),
            Some(("label!", v)) => o.not_labels.push(filter::label(v)),
            _ => bail!("bad filter '{f}' (want until=TIME, label=KEY[=VALUE] or label!=KEY[=VALUE])"),
        }
    }
    Ok(o)
}

/// Confirm, prune and report.
pub async fn prune(api: &dyn Api, a: &PruneArgs, what: &str, opts: PruneOptions) -> Result<i32> {
    let opts = prune_filters(&a.filter, opts)?;
    if !a.force && !output::confirm(&format!("This removes {what}. Continue?")) {
        return Ok(1);
    }
    let r = api.prune_scoped(opts).await?;
    for (kind, ids) in [("Containers", &r.containers), ("Images", &r.images), ("Volumes", &r.volumes)] {
        if !ids.is_empty() {
            println!("Deleted {kind}:\n{}\n", ids.join("\n"));
        }
    }
    println!("Total reclaimed space: {}", human_bytes(r.bytes_reclaimed));
    Ok(0)
}

pub async fn builder(api: &dyn Api, c: BuilderCmd) -> Result<i32> {
    match c {
        BuilderCmd::Build(b) => super::images::build(api, b).await,
        BuilderCmd::Du => {
            println!("Total: {}", human_bytes(api.disk_usage().await?.build_cache));
            Ok(0)
        }
        BuilderCmd::Prune { all: _, force } => {
            let a = PruneArgs { force, ..Default::default() };
            prune(api, &a, "the build cache", PruneOptions { build_cache: true, ..Default::default() }).await
        }
    }
}

/// `system df`
async fn df(api: &dyn Api, format: Option<&str>, verbose: bool) -> Result<i32> {
    let u = api.disk_usage().await?;
    if verbose {
        for (kind, items) in [("Images", &u.images), ("Containers", &u.containers), ("Volumes", &u.volumes)] {
            let rows: Vec<Value> = items
                .iter()
                .map(|i| json!({ "Name": i.name, "ID": output::truncate(i.id.trim_start_matches("sha256:"), 12), "Size": human_bytes(i.size), "Active": i.active }))
                .collect();
            println!("{kind}:");
            let headers = [("Name", "NAME"), ("ID", "ID"), ("Size", "SIZE"), ("Active", "IN USE")];
            output::rows(format, "table {{.Name}}\t{{.ID}}\t{{.Size}}\t{{.Active}}", &headers, &rows)?;
            println!();
        }
        println!("Build cache: {}", human_bytes(u.build_cache));
        return Ok(0);
    }
    let sum = |l: &[UsageItem], idle: bool| l.iter().filter(|i| !idle || !i.active).map(|i| i.size).sum::<u64>();
    let row = |kind: &str, l: &[UsageItem]| {
        let (size, free) = (sum(l, false), sum(l, true));
        json!({
            "Type": kind,
            "TotalCount": l.len(),
            "Active": l.iter().filter(|i| i.active).count(),
            "Size": human_bytes(size),
            "Reclaimable": format!("{} ({}%)", human_bytes(free), free * 100 / size.max(1)),
        })
    };
    let rows = [
        row("Images", &u.images),
        row("Containers", &u.containers),
        row("Local Volumes", &u.volumes),
        json!({ "Type": "Build Cache", "TotalCount": "", "Active": "", "Size": human_bytes(u.build_cache), "Reclaimable": human_bytes(u.build_cache) }),
    ];
    let headers = [("Type", "TYPE"), ("TotalCount", "TOTAL"), ("Active", "ACTIVE"), ("Size", "SIZE"), ("Reclaimable", "RECLAIMABLE")];
    output::rows(format, "table {{.Type}}\t{{.TotalCount}}\t{{.Active}}\t{{.Size}}\t{{.Reclaimable}}", &headers, &rows)?;
    Ok(0)
}

/// Docker's (type, action) for an event.
fn event_parts(k: api::EventKind) -> (&'static str, &'static str) {
    use api::EventKind::*;
    match k {
        ContainerCreated => ("container", "create"),
        ContainerStarted => ("container", "start"),
        ContainerDied => ("container", "die"),
        ContainerRemoved => ("container", "destroy"),
        ImagePulled => ("image", "pull"),
        ImageBuilt => ("image", "build"),
        ImageRemoved => ("image", "delete"),
        VolumeCreated => ("volume", "create"),
        VolumeRemoved => ("volume", "destroy"),
    }
}

/// Whether an event passes every `--filter`.
fn event_matches(e: &api::Event, f: &Filters) -> bool {
    let (kind, action) = event_parts(e.kind);
    let object = |k: &str| f.any(k, |v| kind == k && (e.name == v || e.id.trim_start_matches("sha256:").starts_with(v)));
    f.any("type", |v| v == kind) && f.any("event", |v| v == action) && object("container") && object("image") && object("volume")
}

pub async fn events(api: &dyn Api, a: EventsArgs) -> Result<i32> {
    let f = Filters::parse(&a.filter, &["container", "event", "image", "type", "volume"])?;
    // Reject a bad template now, not at the first event.
    if let Some(t) = a.format.as_deref().filter(|t| *t != "json") {
        output::format::Template::parse(t)?;
    }
    let secs = |s: &Option<String>| s.as_deref().map(time::parse).transpose().map(|t| t.map(|ms| ms / 1000));
    let (since, until) = (secs(&a.since)?, secs(&a.until)?);
    let mut s = match (since, until) {
        (None, None) => api.events().await?,
        (since, until) => api.events_since(since.unwrap_or_else(now_unix), until).await?,
    };
    loop {
        let e = tokio::select! {
            e = s.next() => match e { Some(e) => e?, None => return Ok(0) },
            _ = tokio::signal::ctrl_c() => return Ok(0),
        };
        if !event_matches(&e, &f) {
            continue;
        }
        let (kind, action) = event_parts(e.kind);
        match a.format.as_deref() {
            None => println!("{} {kind} {action} {} (name={})", rfc3339(e.ts * 1000), e.id, e.name),
            Some(t) => {
                let v = json!({
                    "Type": kind, "Action": action, "Status": action, "ID": e.id, "id": e.id, "time": e.ts,
                    "Actor": { "ID": e.id, "Attributes": { "name": e.name } },
                });
                println!("{}", output::format::object(t, &v)?);
            }
        }
    }
}

pub async fn version(api: &dyn Api, a: FormatArg) -> Result<i32> {
    let i = api.info().await?;
    let client = env!("CARGO_PKG_VERSION");
    let v = json!({
        "Client": { "Version": client, "ApiVersion": API_VERSION, "Os": std::env::consts::OS, "Arch": Platform::host().architecture },
        "Server": { "Version": i.version, "Os": i.os, "Arch": i.host_platform.architecture, "Mode": i.mode },
    });
    match a.format.as_deref() {
        Some(t) => println!("{}", output::format::object(t, &v)?),
        None => println!("Client: {client} ({})\nEngine: {} ({}, {})", std::env::consts::OS, i.version, i.host_platform, i.mode),
    }
    Ok(0)
}

pub async fn run(api: &dyn Api, s: SystemCmd) -> Result<i32> {
    match s {
        SystemCmd::Info(a) => info(api, a).await,
        SystemCmd::Df { format, verbose } => df(api, format.as_deref(), verbose).await,
        SystemCmd::Events(a) => events(api, a).await,
        SystemCmd::Prune { args, volumes } => {
            let what = format!(
                "all stopped containers, {} images{} and the build cache",
                if args.all { "all unused" } else { "dangling" },
                if volumes { ", unused anonymous volumes" } else { "" }
            );
            let opts = PruneOptions {
                containers: true,
                images: true,
                all_images: args.all,
                volumes,
                build_cache: true,
                ..Default::default()
            };
            prune(api, &args.prune, &what, opts).await
        }
        SystemCmd::Emulation(EmulationCmd::Status) => {
            let i = api.info().await?;
            println!("Native: {}", i.host_platform);
            if i.emulated_platforms.is_empty() {
                println!("Emulated: none");
                #[cfg(target_os = "linux")]
                println!("Enable with: sudo hullr system emulation enable (needs qemu-user-static installed)");
            } else {
                println!("Emulated: {}", i.emulated_platforms.join(", "));
            }
            Ok(0)
        }
        SystemCmd::Emulation(EmulationCmd::Enable) => unreachable!("handled before connecting"),
    }
}

pub async fn info(api: &dyn Api, a: FormatArg) -> Result<i32> {
    let i = api.info().await?;
    if let Some(t) = a.format.as_deref() {
        let v = json!({
            "ServerVersion": i.version, "OSType": i.os, "Architecture": i.host_platform.architecture, "Mode": i.mode,
            "DockerRootDir": i.data_root, "Rootless": i.rootless, "EmulatedPlatforms": i.emulated_platforms,
            "Containers": i.containers, "ContainersRunning": i.running, "Images": i.images, "Warnings": i.warnings,
        });
        println!("{}", output::format::object(t, &v)?);
        return Ok(0);
    }
    let b = output::bold;
    println!("{} {}", b("hullr"), i.version);
    println!("  Mode:        {}", i.mode);
    println!("  OS:          {} ({})", i.os, i.host_platform);
    println!("  Data root:   {}", i.data_root.display());
    println!("  Rootless:    {}", if i.rootless { "yes" } else { "no" });
    println!(
        "  Emulation:   {}",
        if i.emulated_platforms.is_empty() { "none".to_string() } else { i.emulated_platforms.join(", ") }
    );
    println!("  Containers:  {} ({} running)", i.containers, i.running);
    println!("  Images:      {}", i.images);
    for w in &i.warnings {
        output::warn(w);
    }
    Ok(0)
}

pub async fn volume(api: &dyn Api, v: VolumeCmd) -> Result<i32> {
    match v {
        VolumeCmd::Ls { filter, format, quiet } => {
            let f = Filters::parse(&filter, &["dangling", "driver", "label", "name"])?;
            let mut list = api.list_volumes().await?;
            list.retain(|v| f.any("name", |n| v.name.contains(n)) && f.any("driver", |d| d == "local") && f.labels(&v.labels));
            if !f.get("dangling").is_empty() {
                let used: Vec<String> = api.disk_usage().await?.volumes.into_iter().filter(|u| u.active).map(|u| u.name).collect();
                let mut kept = vec![];
                for v in list {
                    if f.flag("dangling", !used.contains(&v.name))? {
                        kept.push(v);
                    }
                }
                list = kept;
            }
            if quiet {
                list.iter().for_each(|v| println!("{}", v.name));
                return Ok(0);
            }
            let rows: Vec<Value> = list
                .iter()
                .map(|v| {
                    json!({
                        "Name": v.name, "Driver": "local", "Scope": "local", "Mountpoint": v.path,
                        "Labels": join_labels(&v.labels), "Created": ago(v.created),
                    })
                })
                .collect();
            let headers = [
                ("Name", "VOLUME NAME"), ("Driver", "DRIVER"), ("Scope", "SCOPE"),
                ("Mountpoint", "MOUNTPOINT"), ("Labels", "LABELS"), ("Created", "CREATED"),
            ];
            output::rows(format.as_deref(), "table {{.Driver}}\t{{.Name}}\t{{.Created}}", &headers, &rows)?;
            Ok(0)
        }
        VolumeCmd::Create { driver: _, label, name } => {
            let labels: std::collections::BTreeMap<String, String> =
                label.iter().map(|l| filter::label(l)).map(|(k, v)| (k, v.unwrap_or_default())).collect();
            let name = match name {
                Some(n) => n,
                None => random_name()?,
            };
            let v = if labels.is_empty() { api.create_volume(&name).await? } else { api.create_volume_labeled(&name, labels).await? };
            println!("{}", v.name);
            Ok(0)
        }
        VolumeCmd::Rm { force, names } => super::containers::each(&names, |n| api.remove_volume(n, force)).await,
        VolumeCmd::Inspect { format, names } => {
            let a = InspectArgs { format, size: false, kind: Some("volume".into()), targets: names };
            super::inspect::run(api, a).await
        }
        VolumeCmd::Prune(a) => {
            let what = if a.all { "all unused volumes" } else { "unused anonymous volumes" };
            prune(api, &a.prune, what, PruneOptions { volumes: true, all_volumes: a.all, ..Default::default() }).await
        }
    }
}

/// `hullr network ls` / `inspect`.
pub async fn network(api: &dyn Api, n: NetworkCmd) -> Result<i32> {
    match n {
        NetworkCmd::Ls { filter, format, no_trunc: _, quiet } => {
            let f = Filters::parse(&filter, &["driver", "name", "scope"])?;
            let mut list = api.list_networks().await?;
            list.retain(|n| f.any("name", |x| n.name.contains(x)) && f.any("driver", |d| d == "bridge") && f.any("scope", |s| s == "local"));
            if quiet {
                list.iter().for_each(|n| println!("{}", n.name));
                return Ok(0);
            }
            let rows: Vec<Value> = list.iter().map(network_row).collect();
            let headers = [
                ("Name", "NAME"), ("Driver", "DRIVER"), ("Scope", "SCOPE"), ("Subnet", "SUBNET"),
                ("Status", "STATUS"), ("Containers", "CONTAINERS"),
            ];
            output::rows(format.as_deref(), "table {{.Name}}\t{{.Driver}}\t{{.Subnet}}\t{{.Status}}\t{{.Containers}}", &headers, &rows)?;
            Ok(0)
        }
        NetworkCmd::Inspect { format, verbose: _, names } => {
            let a = InspectArgs { format, size: false, kind: Some("network".into()), targets: names };
            super::inspect::run(api, a).await
        }
    }
}

/// One `network ls` row.
fn network_row(n: &NetworkInfo) -> Value {
    let status = match (n.running, n.subnet.is_empty()) {
        (true, _) => "running",
        (false, true) => "missing",
        (false, false) => "stopped",
    };
    let up = n.containers.iter().filter(|c| c.running).count();
    json!({
        "Name": n.name, "Driver": "bridge", "Scope": "local", "Subnet": n.subnet, "Status": status,
        "Containers": format!("{} ({up} running)", n.containers.len()),
    })
}

/// A 64-digit hex name for an anonymous volume.
fn random_name() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

pub async fn emulation_enable(_g: &Global) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        let arches = hullr_runtime::enable_emulation()?;
        if arches.is_empty() {
            output::warn("no qemu-*-static binaries found. Install qemu-user-static (e.g. `apt install qemu-user-static`) and retry.");
            return Ok(1);
        }
        println!("Emulation enabled for: {}", arches.join(", "));
        println!("Try: hullr run --rm --platform linux/arm64 alpine uname -m");
        Ok(0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        println!("On macOS the hullr VM handles emulation itself (Rosetta for amd64, qemu for others).");
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_rows_show_status_and_counts() {
        let m = |running| NetworkMember { running, ..Default::default() };
        let n = NetworkInfo { name: "a".into(), subnet: "10.89.0.0/16".into(), running: true, containers: vec![m(true), m(false)] };
        let r = network_row(&n);
        assert_eq!((r["Status"].as_str(), r["Containers"].as_str()), (Some("running"), Some("2 (1 running)")));
        assert_eq!(network_row(&NetworkInfo { running: false, ..n.clone() })["Status"], "stopped");
        assert_eq!(network_row(&NetworkInfo { name: "g".into(), ..Default::default() })["Status"], "missing");
    }

    #[test]
    fn prune_filter_values() {
        let o = prune_filters(&["until=1700000000".into(), "label=a=1".into(), "label!=keep".into()], PruneOptions::default()).unwrap();
        let l = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        assert!(o.matches(1, &l(&[("a", "1")])));
        assert!(!o.matches(1_700_000_000, &l(&[("a", "1")])));
        assert!(!o.matches(1, &l(&[("a", "2")])) && !o.matches(1, &l(&[("a", "1"), ("keep", "")])));
        assert!(prune_filters(&["name=x".into()], PruneOptions::default()).is_err());
    }

    #[test]
    fn event_filters() {
        let e = api::Event { ts: 1, kind: api::EventKind::ContainerDied, id: "abc1".into(), name: "web".into() };
        let m = |list: &[&str]| {
            let list: Vec<String> = list.iter().map(|s| s.to_string()).collect();
            event_matches(&e, &Filters::parse(&list, &["container", "event", "image", "type"]).unwrap())
        };
        assert!(m(&[]) && m(&["event=die", "type=container"]) && m(&["container=web"]) && m(&["container=abc"]));
        assert!(!m(&["event=start"]) && !m(&["image=web"]));
    }

    #[test]
    fn random_names_are_anonymous() {
        let (a, b) = (random_name().unwrap(), random_name().unwrap());
        assert!(a != b && a.len() == 64);
    }
}
