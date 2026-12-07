//! Translation between Docker Engine API JSON and `hullr_core` types.
//! Pure functions, so every mapping is unit tested without a socket.

use hullr_core::api::{Event, EventKind};
use hullr_core::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Go's zero time, which Docker prints for unset timestamps.
pub const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// RFC 3339 UTC with nanoseconds, like Docker's timestamps.
pub fn rfc3339(secs: i64, nanos: u32) -> String {
    let z = secs.div_euclid(86400) + 719468;
    let rem = secs.rem_euclid(86400);
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{nanos:09}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `rfc3339` of optional unix seconds, Go's zero time when unset.
fn time_or_zero(secs: Option<i64>) -> String {
    secs.map(|s| rfc3339(s, 0)).unwrap_or_else(|| ZERO_TIME.to_string())
}

/// RFC 3339 of unix milliseconds (log timestamps).
pub fn rfc3339_ms(ms: i64) -> String {
    rfc3339(ms.div_euclid(1000), (ms.rem_euclid(1000) as u32) * 1_000_000)
}

/// Docker time query values: unix seconds, possibly fractional.
pub fn parse_unix(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok()
}

/// `docker.io/library/nginx:latest` -> `nginx:latest`, as Docker shows it.
pub fn familiar(reference: &str) -> String {
    let r = reference.strip_prefix("docker.io/").unwrap_or(reference);
    r.strip_prefix("library/").unwrap_or(r).to_string()
}

/// HTTP status for an engine error.
pub fn status_for(e: &Error) -> u16 {
    match e {
        Error::NotFound(_) => 404,
        Error::Conflict(_) => 409,
        Error::Invalid(_) => 400,
        Error::Unsupported(_) => 501,
        _ => 500,
    }
}

/// Docker's error body.
pub fn error_body(e: &Error) -> Value {
    json!({ "message": e.to_string() })
}

/// `HostConfig.Devices` entries for inspect output.
fn devices_json(devs: &[DeviceMapping]) -> Vec<Value> {
    devs.iter()
        .map(|d| json!({ "PathOnHost": d.host, "PathInContainer": d.container, "CgroupPermissions": "rwm" }))
        .collect()
}

fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    match v? {
        Value::Array(a) => Some(a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
        // Docker accepts a plain string for Cmd/Entrypoint and runs it via a shell form.
        Value::String(s) => Some(vec![s.clone()]),
        _ => None,
    }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from)
}

fn labels_of(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(|l| l.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
        .unwrap_or_default()
}

/// `"80/tcp"` -> (80, Tcp).
fn port_key(k: &str) -> Result<(u16, Protocol)> {
    let (p, proto) = k.split_once('/').unwrap_or((k, "tcp"));
    let proto = match proto {
        "udp" => Protocol::Udp,
        "tcp" | "" => Protocol::Tcp,
        other => return Err(Error::Invalid(format!("unsupported port protocol '{other}'"))),
    };
    let port = p.parse().map_err(|_| Error::Invalid(format!("bad port '{k}'")))?;
    Ok((port, proto))
}

/// Docker nanosecond durations to whole seconds (`0` means unset).
fn ns_to_secs(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| x.as_u64()).filter(|n| *n > 0).map(|n| n.div_ceil(1_000_000_000))
}

/// The body of `POST /containers/create` as a `ContainerSpec`.
pub fn spec_from_create(body: &Value, name: Option<String>, platform: Option<&str>) -> Result<ContainerSpec> {
    let image = str_of(body, "Image").ok_or_else(|| Error::Invalid("Config.Image is required".into()))?;
    let hc = body.get("HostConfig").cloned().unwrap_or(Value::Null);
    let mut spec = ContainerSpec {
        name: name.filter(|n| !n.is_empty()).map(|n| n.trim_start_matches('/').to_string()),
        image,
        platform: platform.filter(|p| !p.is_empty()).map(Platform::parse).transpose()?,
        entrypoint: strings(body.get("Entrypoint")).filter(|e| !e.is_empty()),
        cmd: strings(body.get("Cmd")).filter(|c| !c.is_empty()),
        env: strings(body.get("Env")).unwrap_or_default(),
        working_dir: str_of(body, "WorkingDir"),
        user: str_of(body, "User"),
        hostname: str_of(body, "Hostname"),
        labels: labels_of(body.get("Labels")),
        tty: body.get("Tty").and_then(|v| v.as_bool()).unwrap_or(false),
        interactive: body.get("OpenStdin").and_then(|v| v.as_bool()).unwrap_or(false),
        auto_remove: hc.get("AutoRemove").and_then(|v| v.as_bool()).unwrap_or(false),
        ..Default::default()
    };

    if let Some(b) = hc.get("PortBindings").and_then(|v| v.as_object()) {
        for (k, binds) in b {
            let (container_port, protocol) = port_key(k)?;
            for bind in binds.as_array().into_iter().flatten() {
                let host_ip = str_of(bind, "HostIp").filter(|ip| ip != "0.0.0.0" && ip != "::");
                // An empty HostPort means "any port" in Docker; hullr publishes the same port.
                let host_port = match bind.get("HostPort").and_then(|v| v.as_str()).unwrap_or("") {
                    "" => container_port,
                    p => p.parse().map_err(|_| Error::Invalid(format!("bad HostPort '{p}'")))?,
                };
                spec.ports.push(PortMapping { host_ip, host_port, container_port, protocol });
            }
        }
    }

    for b in strings(hc.get("Binds")).unwrap_or_default() {
        spec.mounts.push(Mount::parse(&b, std::path::Path::new("/"))?);
    }
    for m in hc.get("Mounts").and_then(|v| v.as_array()).into_iter().flatten() {
        let kind = match m.get("Type").and_then(|v| v.as_str()).unwrap_or("volume") {
            "bind" => MountKind::Bind,
            "volume" => MountKind::Volume,
            "tmpfs" => MountKind::Tmpfs,
            other => return Err(Error::Unsupported(format!("mount type '{other}'"))),
        };
        let target = str_of(m, "Target").ok_or_else(|| Error::Invalid("mount needs a Target".into()))?;
        spec.mounts.push(Mount {
            kind,
            source: str_of(m, "Source").unwrap_or_default(),
            target,
            read_only: m.get("ReadOnly").and_then(|v| v.as_bool()).unwrap_or(false),
        });
    }
    // Docker creates anonymous volumes for `Volumes` entries the binds don't cover.
    if let Some(vols) = body.get("Volumes").and_then(|v| v.as_object()) {
        for target in vols.keys() {
            if !spec.mounts.iter().any(|m| &m.target == target) {
                spec.mounts.push(Mount { kind: MountKind::Volume, source: String::new(), target: target.clone(), read_only: false });
            }
        }
    }

    spec.network = match hc.get("NetworkMode").and_then(|v| v.as_str()).unwrap_or("") {
        "host" => NetworkMode::Host,
        "none" => NetworkMode::None,
        m if m.starts_with("container:") => NetworkMode::Container(m["container:".len()..].to_string()),
        // "default" and "bridge" get hullr's private network, any other name is a user-defined one.
        "" | "default" | "bridge" => NetworkMode::Private,
        name => NetworkMode::Sandbox(name.to_string()),
    };
    spec.dns = strings(hc.get("Dns")).unwrap_or_default();
    spec.dns_search = strings(hc.get("DnsSearch")).unwrap_or_default();
    spec.dns_options = strings(hc.get("DnsOptions")).unwrap_or_default();
    apply_endpoints(&mut spec, body.get("NetworkingConfig"))?;

    for h in strings(hc.get("ExtraHosts")).unwrap_or_default() {
        let (host, ip) = h.split_once(':').ok_or_else(|| Error::Invalid(format!("bad extra host '{h}'")))?;
        spec.extra_hosts.push((host.to_string(), ip.to_string()));
    }

    if let Some(rp) = hc.get("RestartPolicy") {
        let name = rp.get("Name").and_then(|v| v.as_str()).unwrap_or("");
        spec.restart = match name {
            "on-failure" => RestartPolicy::OnFailure(rp.get("MaximumRetryCount").and_then(|v| v.as_u64()).unwrap_or(0) as u32),
            other => RestartPolicy::parse(other)?,
        };
    }
    spec.memory_limit = hc.get("Memory").and_then(|v| v.as_u64()).filter(|m| *m > 0);
    spec.cpus = hc.get("NanoCpus").and_then(|v| v.as_u64()).filter(|n| *n > 0).map(|n| n as f64 / 1e9);
    spec.cap_add = strings(hc.get("CapAdd")).unwrap_or_default();
    spec.cap_drop = strings(hc.get("CapDrop")).unwrap_or_default();
    spec.shm_size = hc.get("ShmSize").and_then(|v| v.as_u64()).filter(|n| *n > 0);
    spec.group_add = strings(hc.get("GroupAdd")).unwrap_or_default();
    spec.security_opt = strings(hc.get("SecurityOpt")).unwrap_or_default();
    if let Some(Value::Array(devs)) = hc.get("Devices") {
        for d in devs {
            let host = d.get("PathOnHost").and_then(|v| v.as_str()).unwrap_or_default();
            let ctr = d.get("PathInContainer").and_then(|v| v.as_str()).filter(|c| !c.is_empty()).unwrap_or(host);
            spec.devices.push(DeviceMapping::parse(&format!("{host}:{ctr}"))?);
        }
    }

    if let Some(h) = body.get("Healthcheck").filter(|h| h.is_object()) {
        spec.healthcheck = Some(HealthOverride {
            test: strings(h.get("Test")).unwrap_or_default(),
            interval_secs: ns_to_secs(h.get("Interval")),
            timeout_secs: ns_to_secs(h.get("Timeout")),
            retries: h.get("Retries").and_then(|v| v.as_u64()).filter(|r| *r > 0).map(|r| r as u32),
            start_period_secs: ns_to_secs(h.get("StartPeriod")),
            start_interval_secs: ns_to_secs(h.get("StartInterval")),
        });
    }
    Ok(spec)
}

/// The body of `POST /containers/{id}/exec` as an `ExecSpec`.
pub fn exec_from_create(body: &Value) -> Result<ExecSpec> {
    let cmd = strings(body.get("Cmd")).unwrap_or_default();
    if cmd.is_empty() {
        return Err(Error::Invalid("exec needs a Cmd".into()));
    }
    Ok(ExecSpec {
        cmd,
        env: strings(body.get("Env")).unwrap_or_default(),
        working_dir: str_of(body, "WorkingDir"),
        user: str_of(body, "User"),
        tty: body.get("Tty").and_then(|v| v.as_bool()).unwrap_or(false),
        interactive: body.get("AttachStdin").and_then(|v| v.as_bool()).unwrap_or(false),
        kill_on_disconnect: false,
    })
}

fn proto_str(p: Protocol) -> &'static str {
    match p {
        Protocol::Tcp => "tcp",
        Protocol::Udp => "udp",
    }
}

fn network_mode(n: &NetworkMode) -> String {
    match n {
        NetworkMode::Private => "bridge".into(),
        NetworkMode::Host => "host".into(),
        NetworkMode::None => "none".into(),
        NetworkMode::Sandbox(s) => s.clone(),
        NetworkMode::Container(c) => format!("container:{c}"),
    }
}

fn mounts_json(spec: &ContainerSpec) -> Vec<Value> {
    spec.mounts
        .iter()
        .map(|m| {
            let kind = match m.kind {
                MountKind::Bind => "bind",
                MountKind::Volume => "volume",
                MountKind::Tmpfs => "tmpfs",
            };
            let mut v = json!({
                "Type": kind,
                "Source": m.source,
                "Destination": m.target,
                "Mode": if m.read_only { "ro" } else { "" },
                "RW": !m.read_only,
                "Propagation": "",
            });
            if m.kind == MountKind::Volume {
                v["Name"] = json!(m.source);
                v["Driver"] = json!("local");
            }
            v
        })
        .collect()
}

/// One entry of `GET /containers/json`.
pub fn container_summary(c: &ContainerInfo, now: i64) -> Value {
    let ports: Vec<Value> = c
        .spec
        .ports
        .iter()
        .map(|p| {
            json!({
                "IP": p.host_ip.as_deref().unwrap_or("0.0.0.0"),
                "PrivatePort": p.container_port,
                "PublicPort": p.host_port,
                "Type": proto_str(p.protocol),
            })
        })
        .collect();
    json!({
        "Id": c.id,
        "Names": [format!("/{}", c.name)],
        "Image": c.image,
        "ImageID": c.image_id,
        "Command": c.command.join(" "),
        "Created": c.created,
        "Ports": ports,
        "Labels": c.spec.labels,
        "State": c.state.to_string(),
        "Status": c.status_text(now),
        "HostConfig": { "NetworkMode": network_mode(&c.spec.network) },
        "NetworkSettings": { "Networks": {} },
        "Mounts": mounts_json(&c.spec),
    })
}

/// `{"80/tcp": [{"HostIp": "", "HostPort": "8080"}]}`.
fn port_bindings(spec: &ContainerSpec) -> Map<String, Value> {
    let mut m = Map::new();
    for p in &spec.ports {
        let key = format!("{}/{}", p.container_port, proto_str(p.protocol));
        let entry = m.entry(key).or_insert_with(|| json!([]));
        if let Some(a) = entry.as_array_mut() {
            a.push(json!({ "HostIp": p.host_ip.as_deref().unwrap_or(""), "HostPort": p.host_port.to_string() }));
        }
    }
    m
}

fn restart_json(r: &RestartPolicy) -> Value {
    let (name, max) = match r {
        RestartPolicy::No => ("no", 0),
        RestartPolicy::Always => ("always", 0),
        RestartPolicy::UnlessStopped => ("unless-stopped", 0),
        RestartPolicy::OnFailure(n) => ("on-failure", *n),
    };
    json!({ "Name": name, "MaximumRetryCount": max })
}

/// Applies `NetworkingConfig.EndpointsConfig`: the entry for the primary
/// sandbox network sets the address and aliases, every other entry becomes
/// an extra `NetworkAttach`. Ignored unless the mode is a user-defined network.
fn apply_endpoints(spec: &mut ContainerSpec, cfg: Option<&Value>) -> Result<()> {
    let NetworkMode::Sandbox(primary) = spec.network.clone() else { return Ok(()) };
    let Some(eps) = cfg.and_then(|c| c.get("EndpointsConfig")).and_then(|e| e.as_object()) else { return Ok(()) };
    for (name, ep) in eps {
        let ip = ep.get("IPAMConfig").and_then(|i| str_of(i, "IPv4Address"));
        let aliases = strings(ep.get("Aliases")).unwrap_or_default();
        if *name == primary {
            spec.ip = ip;
            spec.aliases = aliases;
        } else {
            spec.networks.push(NetworkAttach { name: name.clone(), ip, aliases });
        }
    }
    Ok(())
}

/// The body of `POST /networks/create` as a `NetworkConfig`.
pub fn network_from_create(body: &Value) -> Result<NetworkConfig> {
    let name = str_of(body, "Name").ok_or_else(|| Error::Invalid("network Name is required".into()))?;
    if matches!(str_of(body, "Driver").as_deref(), Some(d) if d != "bridge") {
        return Err(Error::Unsupported("only the bridge network driver is supported".into()));
    }
    let subnet = body
        .pointer("/IPAM/Config/0/Subnet")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(parse_sandbox_subnet)
        .transpose()?;
    Ok(NetworkConfig {
        name,
        subnet,
        internal: body.get("Internal").and_then(|v| v.as_bool()).unwrap_or(false),
        labels: labels_of(body.get("Labels")),
        ..Default::default()
    })
}

/// The body of `POST /networks/{id}/connect` as a `NetworkConnect`.
pub fn network_connect(network: &str, body: &Value) -> Result<NetworkConnect> {
    let container = str_of(body, "Container").ok_or_else(|| Error::Invalid("Container is required".into()))?;
    let ep = body.get("EndpointConfig").unwrap_or(&Value::Null);
    Ok(NetworkConnect {
        network: network.to_string(),
        container,
        aliases: strings(ep.get("Aliases")).unwrap_or_default(),
        ip: ep.get("IPAMConfig").and_then(|i| str_of(i, "IPv4Address")),
    })
}

/// The bridge address for a member address (`10.n.x.y` is `10.n.0.1`).
fn gateway_of(ip: &str) -> String {
    match ip.split('.').collect::<Vec<_>>()[..] {
        [a, b, _, _] => format!("{a}.{b}.0.1"),
        _ => String::new(),
    }
}

/// `NetworkSettings.Networks` plus the top-level address and gateway of the
/// primary network, from the spec (the engine assigns addresses at create).
fn network_settings(s: &ContainerSpec, ports: Map<String, Value>) -> Value {
    let mut nets = Map::new();
    let mut primary = (String::new(), String::new());
    let extra = s.networks.iter().map(|n| (n.name.clone(), n.ip.clone(), n.aliases.clone()));
    let first = match &s.network {
        NetworkMode::Sandbox(n) => Some((n.clone(), s.ip.clone(), s.aliases.clone())),
        _ => None,
    };
    for (i, (name, ip, aliases)) in first.into_iter().chain(extra).enumerate() {
        let ip = ip.unwrap_or_default();
        let gw = gateway_of(&ip);
        if i == 0 {
            primary = (ip.clone(), gw.clone());
        }
        nets.insert(
            name.clone(),
            json!({
                "NetworkID": name, "EndpointID": "", "Gateway": gw, "IPAddress": ip, "IPPrefixLen": 16,
                "IPv6Gateway": "", "GlobalIPv6Address": "", "GlobalIPv6PrefixLen": 0, "MacAddress": "",
                "Aliases": aliases, "IPAMConfig": null, "Links": null, "DriverOpts": null,
            }),
        );
    }
    json!({
        "Ports": ports,
        "Networks": nets,
        "IPAddress": primary.0,
        "Gateway": primary.1,
        "IPPrefixLen": if primary.0.is_empty() { 0 } else { 16 },
    })
}

/// A network for `GET /networks` and `GET /networks/{id}`; the id is the name.
pub fn network(n: &NetworkInfo) -> Value {
    let ipam: Vec<Value> = if n.subnet.is_empty() { vec![] } else { vec![json!({ "Subnet": n.subnet, "Gateway": n.gateway })] };
    let containers: Map<String, Value> = n
        .containers
        .iter()
        .map(|m| {
            let ip = m.ip.as_deref().map(|ip| format!("{ip}/16")).unwrap_or_default();
            (m.id.clone(), json!({ "Name": m.name, "EndpointID": "", "MacAddress": "", "IPv4Address": ip, "IPv6Address": "" }))
        })
        .collect();
    json!({
        "Name": n.name, "Id": n.name, "Created": ZERO_TIME, "Scope": "local", "Driver": "bridge",
        "EnableIPv6": false, "Internal": n.internal, "Attachable": true, "Ingress": false,
        "IPAM": { "Driver": "default", "Config": ipam }, "Containers": containers, "Options": {}, "Labels": n.labels,
    })
}

/// The built-in `bridge`, `host` and `none` networks.
pub fn builtin_network(name: &str) -> Value {
    let driver = if name == "none" { "null" } else { name };
    json!({
        "Name": name, "Id": name, "Created": ZERO_TIME, "Scope": "local", "Driver": driver,
        "EnableIPv6": false, "Internal": false, "Attachable": false, "Ingress": false,
        "IPAM": { "Driver": "default", "Config": [] }, "Containers": {}, "Options": {}, "Labels": {},
    })
}

/// True for the networks Docker always has.
pub fn is_builtin_network(name: &str) -> bool {
    matches!(name, "bridge" | "host" | "none")
}

/// `GET /containers/{id}/json`.
pub fn container_inspect(c: &ContainerInfo) -> Value {
    let s = &c.spec;
    let health = c.health.map(|h| {
        let status = match h {
            Health::Starting => "starting",
            Health::Healthy => "healthy",
            Health::Unhealthy => "unhealthy",
        };
        json!({ "Status": status, "FailingStreak": 0, "Log": [] })
    });
    let mut state = json!({
        "Status": c.state.to_string(),
        "Running": c.state == ContainerState::Running,
        "Paused": c.state == ContainerState::Paused,
        "Restarting": c.state == ContainerState::Restarting,
        "OOMKilled": false,
        "Dead": c.state == ContainerState::Dead,
        "Pid": c.pid.unwrap_or(0),
        "ExitCode": c.exit_code.unwrap_or(0),
        "Error": "",
        "StartedAt": time_or_zero(c.started_at),
        "FinishedAt": time_or_zero(c.finished_at),
    });
    if let Some(h) = health {
        state["Health"] = h;
    }
    let exposed: Map<String, Value> =
        s.ports.iter().map(|p| (format!("{}/{}", p.container_port, proto_str(p.protocol)), json!({}))).collect();
    let bindings = port_bindings(s);
    json!({
        "Id": c.id,
        "Created": rfc3339(c.created, 0),
        "Path": c.command.first().cloned().unwrap_or_default(),
        "Args": c.command.iter().skip(1).collect::<Vec<_>>(),
        "State": state,
        "Image": c.image_id,
        "Name": format!("/{}", c.name),
        "RestartCount": 0,
        "Driver": "hullr",
        "Platform": c.platform.os,
        "Config": {
            "Hostname": s.hostname.clone().unwrap_or_else(|| c.id.chars().take(12).collect()),
            "User": s.user.clone().unwrap_or_default(),
            "Env": s.env,
            "Cmd": s.cmd,
            "Entrypoint": s.entrypoint,
            "Image": c.image,
            "WorkingDir": s.working_dir.clone().unwrap_or_default(),
            "Labels": s.labels,
            "Tty": s.tty,
            "OpenStdin": s.interactive,
            "AttachStdin": s.interactive,
            "AttachStdout": true,
            "AttachStderr": true,
            "ExposedPorts": exposed,
        },
        "HostConfig": {
            "NetworkMode": network_mode(&s.network),
            "PortBindings": bindings.clone(),
            "Binds": s.mounts.iter().filter(|m| m.kind == MountKind::Bind)
                .map(|m| format!("{}:{}{}", m.source, m.target, if m.read_only { ":ro" } else { "" }))
                .collect::<Vec<_>>(),
            "AutoRemove": s.auto_remove,
            "RestartPolicy": restart_json(&s.restart),
            "Memory": s.memory_limit.unwrap_or(0),
            "NanoCpus": s.cpus.map(|c| (c * 1e9) as u64).unwrap_or(0),
            "ExtraHosts": s.extra_hosts.iter().map(|(h, ip)| format!("{h}:{ip}")).collect::<Vec<_>>(),
            "CapAdd": s.cap_add,
            "CapDrop": s.cap_drop,
            "Devices": devices_json(&s.devices),
            "ShmSize": s.shm_size.unwrap_or(64 << 20),
            "GroupAdd": s.group_add,
            "SecurityOpt": s.security_opt,
            "Dns": s.dns,
            "DnsSearch": s.dns_search,
            "DnsOptions": s.dns_options,
        },
        "Mounts": mounts_json(s),
        "NetworkSettings": network_settings(s, bindings),
    })
}

/// Repo tags in Docker's familiar form; `<none>:<none>` when untagged.
fn repo_tags(i: &ImageInfo) -> Vec<String> {
    i.repo_tags.iter().map(|t| familiar(t)).collect()
}

/// One entry of `GET /images/json`.
pub fn image_summary(i: &ImageInfo) -> Value {
    json!({
        "Id": i.id,
        "ParentId": "",
        "RepoTags": repo_tags(i),
        "RepoDigests": [],
        "Created": i.created,
        "Size": i.size,
        "VirtualSize": i.size,
        "SharedSize": -1,
        "Labels": i.config.labels,
        "Containers": -1,
    })
}

/// `GET /images/{name}/json`.
pub fn image_inspect(i: &ImageInfo) -> Value {
    let c = &i.config;
    let set = |v: &[String]| -> Map<String, Value> { v.iter().map(|k| (k.clone(), json!({}))).collect() };
    let health = c.healthcheck.as_ref().map(|h| {
        json!({
            "Test": h.test,
            "Interval": h.interval_secs * 1_000_000_000,
            "Timeout": h.timeout_secs * 1_000_000_000,
            "Retries": h.retries,
            "StartPeriod": h.start_period_secs * 1_000_000_000,
        })
    });
    json!({
        "Id": i.id,
        "RepoTags": repo_tags(i),
        "RepoDigests": [],
        "Parent": "",
        "Comment": "",
        "Created": rfc3339(i.created, 0),
        "Author": "",
        "Architecture": i.platform.architecture,
        "Os": i.platform.os,
        "Variant": i.platform.variant,
        "Size": i.size,
        "VirtualSize": i.size,
        "Config": {
            "User": c.user.clone().unwrap_or_default(),
            "Env": c.env,
            "Entrypoint": c.entrypoint,
            "Cmd": c.cmd,
            "WorkingDir": c.working_dir.clone().unwrap_or_default(),
            "ExposedPorts": set(&c.exposed_ports),
            "Volumes": set(&c.volumes),
            "Labels": c.labels,
            "StopSignal": c.stop_signal,
            "Healthcheck": health,
            "Shell": c.shell,
            "OnBuild": c.on_build,
        },
        "RootFS": { "Type": "layers", "Layers": [] },
        "Metadata": { "LastTagTime": ZERO_TIME },
    })
}

pub fn volume(v: &VolumeInfo) -> Value {
    json!({
        "Name": v.name,
        "Driver": "local",
        "Mountpoint": v.path,
        "CreatedAt": rfc3339(v.created, 0),
        "Labels": v.labels,
        "Scope": "local",
        "Options": {},
    })
}

/// Go architecture names, which Docker reports.
fn go_arch(a: &str) -> &str {
    match a {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Total memory in bytes (Linux; 0 elsewhere).
fn mem_total() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
        })
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

fn kernel_version() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "hullr".into())
}

/// `GET /info`.
pub fn info(i: &SystemInfo) -> Value {
    json!({
        "ID": "hullr",
        "Containers": i.containers,
        "ContainersRunning": i.running,
        "ContainersPaused": 0,
        "ContainersStopped": i.containers.saturating_sub(i.running),
        "Images": i.images,
        "Driver": "hullr",
        "DockerRootDir": i.data_root,
        "OperatingSystem": format!("hullr ({})", i.mode),
        "OSType": i.host_platform.os,
        "Architecture": go_arch(&i.host_platform.architecture),
        "KernelVersion": kernel_version(),
        "NCPU": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        "MemTotal": mem_total(),
        "Name": hostname(),
        "ServerVersion": i.version,
        "Runtimes": { "hullr": { "path": "hullr" } },
        "DefaultRuntime": "hullr",
        "SecurityOptions": if i.rootless { vec!["name=rootless"] } else { vec![] },
        "Warnings": i.warnings,
        "Plugins": { "Volume": ["local"], "Network": ["bridge", "host", "null"], "Log": ["json-file"] },
        "LoggingDriver": "json-file",
        "CgroupDriver": "none",
        "Swarm": { "LocalNodeState": "inactive" },
    })
}

/// `GET /version`.
pub fn version(i: &SystemInfo) -> Value {
    let api = super::http::API_VERSION;
    let min = super::http::MIN_API_VERSION;
    json!({
        "Platform": { "Name": "hullr" },
        "Components": [{
            "Name": "Engine",
            "Version": i.version,
            "Details": { "ApiVersion": api, "MinAPIVersion": min, "Os": i.host_platform.os, "Arch": go_arch(&i.host_platform.architecture) },
        }],
        "Version": i.version,
        "ApiVersion": api,
        "MinAPIVersion": min,
        "GitCommit": "",
        "GoVersion": "",
        "Os": i.host_platform.os,
        "Arch": go_arch(&i.host_platform.architecture),
        "KernelVersion": kernel_version(),
        "BuildTime": "",
    })
}

/// Docker's `(Type, Action)` for an event kind.
pub fn event_type_action(k: EventKind) -> (&'static str, &'static str) {
    match k {
        EventKind::ContainerCreated => ("container", "create"),
        EventKind::ContainerStarted => ("container", "start"),
        EventKind::ContainerDied => ("container", "die"),
        EventKind::ContainerRemoved => ("container", "destroy"),
        EventKind::ImagePulled => ("image", "pull"),
        EventKind::ImageBuilt => ("image", "tag"),
        EventKind::ImageRemoved => ("image", "delete"),
        EventKind::VolumeCreated => ("volume", "create"),
        EventKind::VolumeRemoved => ("volume", "destroy"),
    }
}

/// One line of `GET /events`.
pub fn event(e: &Event) -> Value {
    let (ty, action) = event_type_action(e.kind);
    json!({
        "Type": ty,
        "Action": action,
        "Actor": { "ID": e.id, "Attributes": { "name": e.name } },
        "scope": "local",
        "status": action,
        "id": e.id,
        "from": e.name,
        "time": e.ts,
        "timeNano": e.ts.saturating_mul(1_000_000_000),
    })
}

/// One sample of `GET /containers/{id}/stats`. Docker clients compute CPU %
/// from `cpu_stats - precpu_stats`; the numbers are chosen so that formula
/// yields hullr's `cpu_percent`.
pub fn stats(c: &ContainerInfo, s: &Stats, now: i64) -> Value {
    let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let system = 1_000_000_000u64;
    let total = (s.cpu_percent / 100.0 / ncpu * system as f64).max(0.0) as u64;
    json!({
        "read": rfc3339(now, 0),
        "preread": ZERO_TIME,
        "id": c.id,
        "name": format!("/{}", c.name),
        "pids_stats": { "current": s.pids },
        "cpu_stats": {
            "cpu_usage": { "total_usage": total, "usage_in_kernelmode": 0, "usage_in_usermode": total },
            "system_cpu_usage": system,
            "online_cpus": ncpu as u64,
            "throttling_data": { "periods": 0, "throttled_periods": 0, "throttled_time": 0 },
        },
        "precpu_stats": {
            "cpu_usage": { "total_usage": 0, "usage_in_kernelmode": 0, "usage_in_usermode": 0 },
            "system_cpu_usage": 0,
            "online_cpus": ncpu as u64,
            "throttling_data": { "periods": 0, "throttled_periods": 0, "throttled_time": 0 },
        },
        "memory_stats": { "usage": s.memory_bytes, "limit": s.memory_limit.unwrap_or_else(mem_total), "stats": {} },
        "networks": { "eth0": { "rx_bytes": s.net_rx_bytes, "tx_bytes": s.net_tx_bytes, "rx_packets": 0, "tx_packets": 0, "rx_errors": 0, "tx_errors": 0, "rx_dropped": 0, "tx_dropped": 0 } },
        "blkio_stats": {},
        "storage_stats": {},
    })
}

/// Parse Docker's `filters` query: `{"label":["a=b"]}`, or the legacy
/// `{"label":{"a=b":true}}` form.
pub fn parse_filters(raw: Option<&str>) -> Result<BTreeMap<String, Vec<String>>> {
    let Some(raw) = raw.filter(|r| !r.trim().is_empty()) else { return Ok(BTreeMap::new()) };
    let v: Value = serde_json::from_str(raw).map_err(|e| Error::Invalid(format!("bad filters: {e}")))?;
    let obj = v.as_object().ok_or_else(|| Error::Invalid("filters must be an object".into()))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let vals = match v {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            Value::Object(o) => o.iter().filter(|(_, on)| on.as_bool().unwrap_or(true)).map(|(k, _)| k.clone()).collect(),
            Value::String(s) => vec![s.clone()],
            _ => vec![],
        };
        out.insert(k.clone(), vals);
    }
    Ok(out)
}

/// `key` or `key=value` label filters against a label map.
pub fn labels_match(filters: &[String], labels: &BTreeMap<String, String>) -> bool {
    filters.iter().all(|f| match f.split_once('=') {
        Some((k, v)) => labels.get(k).is_some_and(|x| x == v),
        None => labels.contains_key(f.as_str()),
    })
}

/// Apply `GET /containers/json` filters (label, name, id, status, ancestor).
pub fn container_matches(c: &ContainerInfo, f: &BTreeMap<String, Vec<String>>) -> bool {
    let any = |key: &str, pred: &dyn Fn(&str) -> bool| f.get(key).is_none_or(|vs| vs.is_empty() || vs.iter().any(|v| pred(v)));
    labels_match(f.get("label").map(|v| v.as_slice()).unwrap_or(&[]), &c.spec.labels)
        && any("name", &|n| c.name.contains(n.trim_start_matches('/')))
        && any("id", &|i| c.id.starts_with(i))
        && any("status", &|s| c.state.to_string() == s)
        && any("ancestor", &|a| c.image == a || familiar(&c.image) == familiar(a) || c.image_id.starts_with(a))
}

/// Apply `GET /images/json` filters (label, reference, dangling).
pub fn image_matches(i: &ImageInfo, f: &BTreeMap<String, Vec<String>>) -> bool {
    let refs_ok = f.get("reference").is_none_or(|rs| {
        rs.is_empty()
            || rs.iter().any(|r| {
                i.repo_tags.iter().any(|t| {
                    let fam = familiar(t);
                    let repo = fam.rsplit_once(':').map(|(r, _)| r).unwrap_or(&fam);
                    fam == *r || repo == r || t == r
                })
            })
    });
    let dangling_ok = f.get("dangling").is_none_or(|d| match d.first().map(String::as_str) {
        Some("true") | Some("1") => i.repo_tags.is_empty(),
        Some("false") | Some("0") => !i.repo_tags.is_empty(),
        _ => true,
    });
    refs_ok && dangling_ok && labels_match(f.get("label").map(|v| v.as_slice()).unwrap_or(&[]), &i.config.labels)
}

/// Label filters as `PruneOptions` pairs.
fn label_pairs(vals: Option<&Vec<String>>) -> Vec<(String, Option<String>)> {
    vals.into_iter()
        .flatten()
        .map(|l| match l.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (l.clone(), None),
        })
        .collect()
}

/// Prune filters (`until`, `label`, `label!`) applied onto `opts`.
pub fn prune_filters(raw: Option<&str>, mut opts: PruneOptions) -> Result<PruneOptions> {
    let f = parse_filters(raw)?;
    if let Some(u) = f.get("until").and_then(|v| v.first()) {
        opts.until = Some(parse_unix(u).ok_or_else(|| Error::Invalid(format!("unsupported until '{u}' (use unix seconds)")))? as i64);
    }
    opts.labels = label_pairs(f.get("label"));
    opts.not_labels = label_pairs(f.get("label!"));
    if f.get("dangling").and_then(|d| d.first()).is_some_and(|d| d == "false" || d == "0") {
        opts.all_images = true;
    }
    if f.get("all").and_then(|d| d.first()).is_some_and(|d| d == "true" || d == "1") {
        opts.all_volumes = true;
    }
    Ok(opts)
}

/// `docker login`'s server address as a hullr registry name.
pub fn registry_name(server: &str) -> String {
    let s = server.trim_start_matches("https://").trim_start_matches("http://");
    let host = s.split('/').next().unwrap_or("");
    match host {
        "" | "index.docker.io" | "registry-1.docker.io" => "docker.io".into(),
        h => h.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info_fixture() -> ContainerInfo {
        ContainerInfo {
            id: "abcdef0123456789".into(),
            name: "web".into(),
            image: "docker.io/library/nginx:latest".into(),
            image_id: "sha256:1".into(),
            command: vec!["nginx".into(), "-g".into()],
            created: 0,
            state: ContainerState::Running,
            exit_code: None,
            pid: Some(42),
            started_at: Some(0),
            finished_at: None,
            health: Some(Health::Healthy),
            platform: Platform::new("linux", "amd64", None),
            spec: ContainerSpec {
                image: "nginx".into(),
                ports: vec![PortMapping { host_ip: None, host_port: 8080, container_port: 80, protocol: Protocol::Tcp }],
                labels: [("app".to_string(), "x".to_string())].into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn times() {
        assert_eq!(rfc3339(0, 0), "1970-01-01T00:00:00.000000000Z");
        assert_eq!(rfc3339(1_700_000_000, 5), "2023-11-14T22:13:20.000000005Z");
        assert_eq!(rfc3339_ms(1_500), "1970-01-01T00:00:01.500000000Z");
    }

    #[test]
    fn familiar_names() {
        assert_eq!(familiar("docker.io/library/nginx:latest"), "nginx:latest");
        assert_eq!(familiar("docker.io/grafana/grafana:1"), "grafana/grafana:1");
        assert_eq!(familiar("ghcr.io/a/b:c"), "ghcr.io/a/b:c");
    }

    #[test]
    fn statuses() {
        assert_eq!(status_for(&Error::NotFound("x".into())), 404);
        assert_eq!(status_for(&Error::Conflict("x".into())), 409);
        assert_eq!(status_for(&Error::Invalid("x".into())), 400);
        assert_eq!(status_for(&Error::Unsupported("x".into())), 501);
        assert_eq!(status_for(&Error::Runtime("x".into())), 500);
    }

    #[test]
    fn create_user_network() {
        let body = json!({
            "Image": "alpine",
            "HostConfig": { "NetworkMode": "front", "Dns": ["1.1.1.1"], "DnsSearch": ["lan"], "DnsOptions": ["ndots:2"] },
            "NetworkingConfig": { "EndpointsConfig": {
                "front": { "Aliases": ["web"], "IPAMConfig": { "IPv4Address": "10.5.0.9" } },
                "back": { "Aliases": ["api"] }
            } }
        });
        let s = spec_from_create(&body, None, None).unwrap();
        assert_eq!(s.network, NetworkMode::Sandbox("front".into()));
        assert_eq!((s.dns, s.dns_search, s.dns_options), (vec!["1.1.1.1".into()], vec!["lan".into()], vec!["ndots:2".into()]));
        assert_eq!(s.ip.as_deref(), Some("10.5.0.9"));
        assert_eq!(s.aliases, vec!["web"]);
        assert_eq!(s.networks, vec![NetworkAttach { name: "back".into(), ip: None, aliases: vec!["api".into()] }]);
        for m in ["", "default", "bridge"] {
            let b = json!({ "Image": "a", "HostConfig": { "NetworkMode": m } });
            assert_eq!(spec_from_create(&b, None, None).unwrap().network, NetworkMode::Private);
        }
    }

    #[test]
    fn inspect_network_settings() {
        let s = ContainerSpec {
            network: NetworkMode::Sandbox("front".into()),
            ip: Some("10.5.0.9".into()),
            aliases: vec!["web".into()],
            networks: vec![NetworkAttach { name: "back".into(), ip: Some("10.6.0.2".into()), aliases: vec![] }],
            ..Default::default()
        };
        let v = network_settings(&s, Map::new());
        assert_eq!(v["IPAddress"], "10.5.0.9");
        assert_eq!(v["Gateway"], "10.5.0.1");
        assert_eq!(v["Networks"]["front"]["IPPrefixLen"], 16);
        assert_eq!(v["Networks"]["front"]["Aliases"][0], "web");
        assert_eq!(v["Networks"]["back"]["Gateway"], "10.6.0.1");
        let bridge = network_settings(&ContainerSpec::default(), Map::new());
        assert_eq!(bridge["IPAddress"], "");
    }

    #[test]
    fn network_bodies() {
        let c = network_from_create(&json!({
            "Name": "n", "Driver": "bridge", "Internal": true, "Labels": {"a": "b"},
            "IPAM": { "Config": [{ "Subnet": "10.7.0.0/16" }] }
        }))
        .unwrap();
        assert_eq!((c.name.as_str(), c.subnet, c.internal), ("n", Some(7), true));
        assert_eq!(c.labels["a"], "b");
        assert!(network_from_create(&json!({ "Name": "n", "Driver": "overlay" })).is_err());
        assert!(network_from_create(&json!({ "Name": "n", "IPAM": { "Config": [{ "Subnet": "192.168.0.0/24" }] } })).is_err());
        assert!(network_from_create(&json!({})).is_err());
        let k = network_connect("n", &json!({ "Container": "c", "EndpointConfig": { "Aliases": ["x"], "IPAMConfig": { "IPv4Address": "10.7.0.4" } } })).unwrap();
        assert_eq!((k.network.as_str(), k.container.as_str(), k.aliases, k.ip.as_deref()), ("n", "c", vec!["x".to_string()], Some("10.7.0.4")));
        assert!(network_connect("n", &json!({})).is_err());
    }

    #[test]
    fn network_json_shape() {
        let n = NetworkInfo {
            name: "n".into(),
            subnet: "10.7.0.0/16".into(),
            gateway: "10.7.0.1".into(),
            internal: true,
            containers: vec![NetworkMember { id: "abc".into(), name: "web".into(), ip: Some("10.7.0.2".into()), ..Default::default() }],
            ..Default::default()
        };
        let v = network(&n);
        assert_eq!(v["Id"], "n");
        assert_eq!(v["Internal"], true);
        assert_eq!(v["IPAM"]["Config"][0]["Gateway"], "10.7.0.1");
        assert_eq!(v["Containers"]["abc"]["IPv4Address"], "10.7.0.2/16");
        assert_eq!(builtin_network("none")["Driver"], "null");
    }

    #[test]
    fn create_body() {
        let body = json!({
            "Image": "alpine",
            "Cmd": ["sh", "-c", "echo hi"],
            "Env": ["A=1"],
            "Tty": true,
            "OpenStdin": true,
            "Labels": {"k": "v"},
            "Volumes": {"/anon": {}},
            "Healthcheck": {"Test": ["CMD", "true"], "Interval": 2_000_000_000u64},
            "HostConfig": {
                "PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}], "53/udp": [{"HostPort": ""}]},
                "Binds": ["/host:/ctr:ro", "vol:/data"],
                "Mounts": [{"Type": "tmpfs", "Target": "/tmp"}],
                "NetworkMode": "host",
                "AutoRemove": true,
                "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 3},
                "Memory": 1048576,
                "NanoCpus": 1500000000u64,
                "ExtraHosts": ["db:10.0.0.1"],
                "CapAdd": ["NET_ADMIN"],
                "CapDrop": ["MKNOD"],
                "ShmSize": 268435456u64,
                "GroupAdd": ["docker"],
                "SecurityOpt": ["no-new-privileges:true"],
                "Devices": [{"PathOnHost": "/dev/net/tun", "PathInContainer": "", "CgroupPermissions": "rwm"}],
            }
        });
        let s = spec_from_create(&body, Some("/web".into()), Some("linux/arm64")).unwrap();
        assert_eq!(s.name.as_deref(), Some("web"));
        assert_eq!(s.image, "alpine");
        assert_eq!(s.cmd.as_ref().unwrap().len(), 3);
        assert!(s.tty && s.interactive && s.auto_remove);
        assert_eq!(s.platform.unwrap().architecture, "arm64");
        assert_eq!(s.ports.len(), 2);
        let udp = s.ports.iter().find(|p| p.protocol == Protocol::Udp).unwrap();
        assert_eq!((udp.host_port, udp.container_port), (53, 53));
        assert_eq!(s.mounts.len(), 4);
        assert!(s.mounts[0].read_only && s.mounts[0].kind == MountKind::Bind);
        assert_eq!(s.mounts[1].kind, MountKind::Volume);
        assert_eq!(s.mounts[2].kind, MountKind::Tmpfs);
        assert_eq!(s.mounts[3].target, "/anon");
        assert_eq!(s.network, NetworkMode::Host);
        assert_eq!(s.restart, RestartPolicy::OnFailure(3));
        assert_eq!(s.memory_limit, Some(1048576));
        assert_eq!(s.cpus, Some(1.5));
        assert_eq!(s.extra_hosts, vec![("db".to_string(), "10.0.0.1".to_string())]);
        assert_eq!((s.cap_add.as_slice(), s.cap_drop.as_slice()), (&["NET_ADMIN".to_string()][..], &["MKNOD".to_string()][..]));
        assert_eq!((s.shm_size, s.group_add.as_slice()), (Some(256 << 20), &["docker".to_string()][..]));
        assert_eq!(s.security_opt, ["no-new-privileges:true"]);
        assert_eq!(s.devices, [DeviceMapping { host: "/dev/net/tun".into(), container: "/dev/net/tun".into() }]);
        assert_eq!(s.healthcheck.unwrap().interval_secs, Some(2));
        assert!(spec_from_create(&json!({}), None, None).is_err());
    }

    #[test]
    fn exec_body() {
        let e = exec_from_create(&json!({"Cmd": ["ls"], "Tty": true, "AttachStdin": true, "User": "root"})).unwrap();
        assert_eq!(e.cmd, vec!["ls"]);
        assert!(e.tty && e.interactive);
        assert_eq!(e.user.as_deref(), Some("root"));
        assert!(exec_from_create(&json!({})).is_err());
    }

    #[test]
    fn container_shapes() {
        let c = info_fixture();
        let s = container_summary(&c, 10);
        assert_eq!(s["Names"][0], "/web");
        assert_eq!(s["State"], "running");
        assert_eq!(s["Ports"][0]["PublicPort"], 8080);
        let i = container_inspect(&c);
        assert_eq!(i["State"]["Running"], true);
        assert_eq!(i["State"]["Health"]["Status"], "healthy");
        assert_eq!(i["NetworkSettings"]["Ports"]["80/tcp"][0]["HostPort"], "8080");
        assert_eq!(i["Path"], "nginx");
        assert_eq!(i["State"]["FinishedAt"], ZERO_TIME);
    }

    #[test]
    fn filters() {
        let c = info_fixture();
        let f = parse_filters(Some(r#"{"label":["app=x"],"status":["running"]}"#)).unwrap();
        assert!(container_matches(&c, &f));
        let f = parse_filters(Some(r#"{"label":{"app=y":true}}"#)).unwrap();
        assert!(!container_matches(&c, &f));
        let f = parse_filters(Some(r#"{"ancestor":["nginx:latest"],"name":["we"]}"#)).unwrap();
        assert!(container_matches(&c, &f));
        assert!(parse_filters(Some("nope")).is_err());
        assert!(parse_filters(None).unwrap().is_empty());
    }

    #[test]
    fn image_filters() {
        let i = ImageInfo {
            id: "sha256:1".into(),
            repo_tags: vec!["docker.io/library/alpine:3".into()],
            size: 1,
            created: 0,
            platform: Platform::new("linux", "amd64", None),
            config: Default::default(),
        };
        assert!(image_matches(&i, &parse_filters(Some(r#"{"reference":["alpine"]}"#)).unwrap()));
        assert!(image_matches(&i, &parse_filters(Some(r#"{"reference":["alpine:3"]}"#)).unwrap()));
        assert!(!image_matches(&i, &parse_filters(Some(r#"{"dangling":["true"]}"#)).unwrap()));
        assert_eq!(image_summary(&i)["RepoTags"][0], "alpine:3");
    }

    #[test]
    fn prune() {
        let o = prune_filters(Some(r#"{"until":["100"],"label":["a=b","c"],"label!":["keep"]}"#), PruneOptions::default()).unwrap();
        assert_eq!(o.until, Some(100));
        assert_eq!(o.labels, vec![("a".into(), Some("b".into())), ("c".into(), None)]);
        assert_eq!(o.not_labels, vec![("keep".into(), None)]);
        assert!(prune_filters(Some(r#"{"until":["10m"]}"#), PruneOptions::default()).is_err());
    }

    #[test]
    fn registries() {
        assert_eq!(registry_name("https://index.docker.io/v1/"), "docker.io");
        assert_eq!(registry_name(""), "docker.io");
        assert_eq!(registry_name("ghcr.io"), "ghcr.io");
    }

    #[test]
    fn event_shape() {
        let e = Event { ts: 5, kind: EventKind::ContainerStarted, id: "abc".into(), name: "web".into() };
        let v = event(&e);
        assert_eq!((v["Type"].as_str(), v["Action"].as_str()), (Some("container"), Some("start")));
        assert_eq!(v["timeNano"], 5_000_000_000i64);
    }

    #[test]
    fn stats_cpu_formula() {
        let s = Stats { cpu_percent: 50.0, memory_bytes: 10, ..Default::default() };
        let v = stats(&info_fixture(), &s, 0);
        let cpu = v["cpu_stats"]["cpu_usage"]["total_usage"].as_f64().unwrap();
        let sys = v["cpu_stats"]["system_cpu_usage"].as_f64().unwrap();
        let n = v["cpu_stats"]["online_cpus"].as_f64().unwrap();
        assert!((cpu / sys * n * 100.0 - 50.0).abs() < 0.01);
    }
}
