//! `inspect`: objects as JSON in Docker's shape, limited to what hullr knows.

use crate::cli::InspectArgs;
use crate::output::{self, time::rfc3339};
use anyhow::Result;
use hullr_core::*;
use serde_json::{json, Map, Value};

/// A time Docker-style; unset times are Go's zero time.
fn when(secs: Option<i64>) -> Value {
    secs.map(|s| rfc3339(s * 1000)).unwrap_or_else(|| "0001-01-01T00:00:00Z".into()).into()
}

/// `{"80/tcp": [{"HostIp": .., "HostPort": ..}]}`
fn ports(list: &[PortMapping]) -> Value {
    let mut m = Map::new();
    for p in list {
        let key = format!("{}/{}", p.container_port, if p.protocol == Protocol::Udp { "udp" } else { "tcp" });
        let binding = json!({ "HostIp": p.host_ip.clone().unwrap_or_else(|| "0.0.0.0".into()), "HostPort": p.host_port.to_string() });
        if let Some(a) = m.entry(key).or_insert_with(|| json!([])).as_array_mut() {
            a.push(binding);
        }
    }
    m.into()
}

/// Docker's name for a network mode.
pub fn network_name(n: &NetworkMode) -> String {
    match n {
        NetworkMode::Private => "bridge".into(),
        NetworkMode::Host => "host".into(),
        NetworkMode::None => "none".into(),
        NetworkMode::Sandbox(s) => s.clone(),
        NetworkMode::Container(id) => format!("container:{id}"),
    }
}

pub fn health_name(h: Health) -> &'static str {
    match h {
        Health::Starting => "starting",
        Health::Healthy => "healthy",
        Health::Unhealthy => "unhealthy",
    }
}

pub fn container(c: &ContainerInfo, size: Option<u64>) -> Value {
    let s = &c.spec;
    let (policy, retries) = match s.restart {
        RestartPolicy::No => ("no", 0),
        RestartPolicy::Always => ("always", 0),
        RestartPolicy::UnlessStopped => ("unless-stopped", 0),
        RestartPolicy::OnFailure(n) => ("on-failure", n),
    };
    let mounts: Vec<Value> = s
        .mounts
        .iter()
        .map(|m| {
            let kind = match m.kind {
                MountKind::Bind => "bind",
                MountKind::Volume => "volume",
                MountKind::Tmpfs => "tmpfs",
            };
            let mut v = json!({ "Type": kind, "Source": m.source, "Destination": m.target, "RW": !m.read_only });
            if m.kind == MountKind::Volume {
                v["Name"] = m.source.clone().into();
            }
            v
        })
        .collect();
    let mut v = json!({
        "Id": c.id,
        "Created": when(Some(c.created)),
        "Path": c.command.first(),
        "Args": c.command.get(1..).unwrap_or_default(),
        "State": {
            "Status": c.state.to_string(),
            "Running": matches!(c.state, ContainerState::Running | ContainerState::Paused | ContainerState::Restarting),
            "Paused": c.state == ContainerState::Paused,
            "Restarting": c.state == ContainerState::Restarting,
            "Dead": c.state == ContainerState::Dead,
            "Pid": c.pid.unwrap_or(0),
            "ExitCode": c.exit_code.unwrap_or(0),
            "StartedAt": when(c.started_at),
            "FinishedAt": when(c.finished_at),
        },
        "Image": c.image_id,
        "Name": format!("/{}", c.name),
        "Platform": c.platform.to_string(),
        "Mounts": mounts,
        "Config": {
            "Hostname": s.hostname.clone().unwrap_or_else(|| c.short_id().to_string()),
            "User": s.user.clone().unwrap_or_default(),
            "Tty": s.tty,
            "OpenStdin": s.interactive,
            "Env": s.env,
            "Cmd": s.cmd,
            "Entrypoint": s.entrypoint,
            "Image": c.image,
            "WorkingDir": s.working_dir.clone().unwrap_or_default(),
            "Labels": s.labels,
        },
        "HostConfig": {
            "NetworkMode": network_name(&s.network),
            "PortBindings": ports(&s.ports),
            "RestartPolicy": { "Name": policy, "MaximumRetryCount": retries },
            "AutoRemove": s.auto_remove,
            "Memory": s.memory_limit.unwrap_or(0),
            "NanoCpus": s.cpus.map(|n| (n * 1e9) as u64).unwrap_or(0),
            "ExtraHosts": s.extra_hosts.iter().map(|(h, ip)| format!("{h}:{ip}")).collect::<Vec<_>>(),
            "CapAdd": s.cap_add,
            "CapDrop": s.cap_drop,
            "Devices": s.devices.iter().map(|d| format!("{}:{}", d.host, d.container)).collect::<Vec<_>>(),
            "ShmSize": s.shm_size.unwrap_or(64 << 20),
            "GroupAdd": s.group_add,
            "SecurityOpt": s.security_opt,
        },
        "NetworkSettings": { "Ports": ports(&s.ports) },
    });
    if let Some(h) = c.health {
        v["State"]["Health"] = json!({ "Status": health_name(h) });
    }
    if let Some(n) = size {
        v["SizeRw"] = n.into();
    }
    v
}

pub fn image(i: &ImageInfo) -> Value {
    let keys = |l: &[String]| Value::from(l.iter().map(|k| (k.clone(), json!({}))).collect::<Map<_, _>>());
    let c = &i.config;
    json!({
        "Id": i.id,
        "RepoTags": i.repo_tags.iter().map(|t| short(t)).collect::<Vec<_>>(),
        "Created": when(Some(i.created)),
        "Size": i.size,
        "Os": i.platform.os,
        "Architecture": i.platform.architecture,
        "Variant": i.platform.variant,
        "Config": {
            "User": c.user.clone().unwrap_or_default(),
            "ExposedPorts": keys(&c.exposed_ports),
            "Env": c.env,
            "Cmd": c.cmd,
            "Entrypoint": c.entrypoint,
            "Volumes": keys(&c.volumes),
            "WorkingDir": c.working_dir.clone().unwrap_or_default(),
            "Labels": c.labels,
            "StopSignal": c.stop_signal,
            "OnBuild": c.on_build,
        },
    })
}

/// An image reference as Docker shows it.
pub fn short(reference: &str) -> String {
    ImageRef::parse(reference).map(|r| r.short()).unwrap_or_else(|_| reference.to_string())
}

pub fn volume(v: &VolumeInfo) -> Value {
    json!({
        "Name": v.name,
        "Driver": "local",
        "Mountpoint": v.path,
        "CreatedAt": when(Some(v.created)),
        "Labels": v.labels,
        "Scope": "local",
    })
}

/// Docker-shaped `network inspect` object (plus hullr's `Running`).
/// The DNS part of a network: server, settings, counters and records.
pub fn network_dns(n: &NetworkInfo) -> Value {
    let records: Vec<Value> = n
        .records
        .iter()
        .map(|r| json!({ "Name": r.name, "IP": r.ip, "Container": r.container, "Kind": r.kind.as_str() }))
        .collect();
    let stats = n.stats.map(|s| json!({ "Answered": s.answered, "Forwarded": s.forwarded, "Failed": s.failed }));
    json!({
        "Server": n.gateway,
        "Running": n.dns,
        "Internal": n.internal,
        "Upstreams": n.upstreams,
        "Search": n.search,
        "Stats": stats,
        "Records": records,
    })
}

/// `network inspect`: Docker's shape plus the DNS server and per-member names.
pub fn network(n: &NetworkInfo) -> Value {
    let containers: serde_json::Map<String, Value> = n
        .containers
        .iter()
        .map(|c| {
            let addr = c.ip.as_ref().map(|ip| format!("{ip}/{}", hullr_core::SANDBOX_PREFIX)).unwrap_or_default();
            let v = json!({
                "Name": c.name, "IPv4Address": addr, "Running": c.running,
                "Hostname": c.hostname, "Aliases": c.aliases, "DNS": c.dns,
            });
            (c.id.clone(), v)
        })
        .collect();
    let config: Vec<Value> = if n.subnet.is_empty() {
        vec![]
    } else {
        let mut c = json!({ "Subnet": n.subnet });
        if !n.gateway.is_empty() {
            c["Gateway"] = n.gateway.clone().into();
        }
        vec![c]
    };
    json!({
        "Name": n.name,
        "Driver": "bridge",
        "Scope": "local",
        "IPAM": { "Driver": "default", "Config": config },
        "Internal": n.internal,
        "Labels": n.labels,
        "Running": n.running,
        "Configured": n.configured,
        "DNS": network_dns(n),
        "Containers": containers,
    })
}

/// Find one target; a miss in one kind falls through to the next, any other
/// error is reported.
async fn find(api: &dyn Api, a: &InspectArgs, t: &str) -> Result<Value> {
    let want = |k: &str| a.kind.as_deref().is_none_or(|x| x == k);
    let missing = |e: &Error| matches!(e, Error::NotFound(_));
    if want("container") {
        match api.inspect_container(t).await {
            Ok(c) => {
                let size = match a.size {
                    true => api.disk_usage().await?.containers.iter().find(|u| u.id == c.id).map(|u| u.size),
                    false => None,
                };
                return Ok(container(&c, size));
            }
            Err(e) if !missing(&e) => return Err(e.into()),
            Err(_) => {}
        }
    }
    if want("image") {
        match api.inspect_image(t).await {
            Ok(i) => return Ok(image(&i)),
            // A name that cannot be an image may still be a volume.
            Err(e) if !missing(&e) && !matches!(e, Error::Invalid(_)) => return Err(e.into()),
            Err(_) => {}
        }
    }
    if want("volume") {
        if let Some(v) = api.list_volumes().await?.iter().find(|v| v.name == t) {
            return Ok(volume(v));
        }
    }
    if want("network") {
        match api.inspect_network(t).await {
            Ok(n) => return Ok(network(&n)),
            // Older engines without networks just do not match.
            Err(e) if !missing(&e) && !matches!(e, Error::Unsupported(_)) => return Err(e.into()),
            Err(_) => {}
        }
    }
    anyhow::bail!("no such {}: {t}", a.kind.as_deref().unwrap_or("object"))
}

pub async fn run(api: &dyn Api, a: InspectArgs) -> Result<i32> {
    let mut found = vec![];
    let mut code = 0;
    for t in &a.targets {
        match find(api, &a, t).await {
            Ok(v) => found.push(v),
            Err(e) => {
                output::error(&format!("{e:#}"));
                code = 1;
            }
        }
    }
    output::objects(a.format.as_deref(), &found)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_object() {
        let n = NetworkInfo {
            name: "shared-net".into(),
            subnet: "10.90.0.0/16".into(),
            running: true,
            containers: vec![NetworkMember {
                id: "abc".into(),
                name: "app-web-1".into(),
                ip: Some("10.90.0.2".into()),
                running: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let v = network(&n);
        assert_eq!(v["Name"], "shared-net");
        assert_eq!(v["IPAM"]["Config"][0]["Subnet"], "10.90.0.0/16");
        assert_eq!(v["Containers"]["abc"]["IPv4Address"], "10.90.0.2/16");
        assert_eq!(output::format::object("{{.Name}} {{.Driver}} {{.Running}}", &v).unwrap(), "shared-net bridge true");
        let missing = network(&NetworkInfo { name: "x".into(), ..Default::default() });
        assert_eq!(missing["IPAM"]["Config"], json!([]));
    }

    #[test]
    fn docker_paths() {
        let c = ContainerInfo {
            id: "abc".into(),
            name: "web".into(),
            image: "nginx".into(),
            image_id: "sha256:1".into(),
            command: vec!["sh".into(), "-c".into()],
            created: 0,
            state: ContainerState::Running,
            exit_code: None,
            pid: Some(7),
            started_at: Some(1),
            finished_at: None,
            health: Some(Health::Healthy),
            platform: Platform::host(),
            spec: ContainerSpec { ports: vec![PortMapping::parse("8080:80").unwrap()], ..Default::default() },
        };
        let t = "{{.Name}} {{.State.Status}} {{.State.Health.Status}} {{.State.Pid}} {{.Args}} {{(index (index .NetworkSettings.Ports \"80/tcp\") 0).HostPort}}";
        assert_eq!(output::format::object(t, &container(&c, None)).unwrap(), "/web running healthy 7 [-c] 8080");
        assert_eq!(container(&c, Some(5))["SizeRw"], 5);
    }
}
