//! Resolution of a merged, interpolated YAML service into a [`Service`].

use crate::interpolate::{interpolate, parse_dotenv};
use crate::units::{duration_secs_ceil, parse_bytes};
use crate::{shell, BuildDef, ServicePull, Dependency, DependsCondition, NetworkDef, SecretRef, SecretSource, Service, ServiceNetwork, VolumeDef};
use hullr_core::{
    DeviceMapping,
    normalize, Error, HealthOverride, Mount, MountKind, PortMapping, Protocol, RestartPolicy, Result,
};
use indexmap::IndexMap;
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Keys we understand.
const SUPPORTED: &[&str] = &[
    "image", "build", "container_name", "command", "entrypoint", "environment", "env_file",
    "ports", "volumes", "depends_on", "healthcheck", "restart", "working_dir", "user",
    "hostname", "platform", "labels", "tty", "stdin_open", "extra_hosts", "profiles",
    "mem_limit", "cpus", "tmpfs", "cap_add", "cap_drop", "devices",
    "network_mode", "networks", "shm_size", "group_add", "security_opt",
    "dns", "dns_search", "dns_opt", "pull_policy",
];
/// Keys that are accepted and ignored without a warning (they carry no
/// meaning for hullr).
const SILENT: &[&str] = &["expose", "deploy", "init"];

pub struct Ctx<'a> {
    pub dir: &'a Path,
    pub project: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub volumes: &'a IndexMap<String, VolumeDef>,
    pub networks: &'a IndexMap<String, NetworkDef>,
    pub secrets: &'a BTreeMap<String, SecretSource>,
    pub warnings: &'a mut Vec<String>,
}

fn invalid(svc: &str, msg: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("service '{svc}': {msg}"))
}

pub fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" | "on" => Some(true),
            "false" | "no" | "0" | "off" | "" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        _ => None,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub(crate) fn string_list(svc: &str, key: &str, v: &Value) -> Result<Vec<String>> {
    match v {
        Value::Sequence(s) => s
            .iter()
            .map(|x| scalar(x).ok_or_else(|| invalid(svc, format!("'{key}' entries must be scalars"))))
            .collect(),
        other => scalar(other)
            .map(|s| vec![s])
            .ok_or_else(|| invalid(svc, format!("'{key}' must be a string or list"))),
    }
}

/// `KEY=VALUE` list or `KEY: VALUE` map into ordered pairs; a missing value
/// is `None`.
pub(crate) fn kv_pairs(svc: &str, key: &str, v: &Value) -> Result<Vec<(String, Option<String>)>> {
    match v {
        Value::Mapping(m) => m
            .iter()
            .map(|(k, v)| {
                let k = scalar(k).ok_or_else(|| invalid(svc, format!("bad key in '{key}'")))?;
                Ok((k, if v.is_null() { None } else { scalar(v) }))
            })
            .collect(),
        Value::Sequence(s) => s
            .iter()
            .map(|x| {
                let s = scalar(x).ok_or_else(|| invalid(svc, format!("bad entry in '{key}'")))?;
                Ok(match s.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (s, None),
                })
            })
            .collect(),
        _ => Err(invalid(svc, format!("'{key}' must be a list or map"))),
    }
}

/// Validate `network_mode`. `bridge`/`default` mean the project sandbox,
/// so they resolve to `None` like an absent key.
fn resolve_network_mode(svc: &str, v: Option<String>) -> Result<Option<String>> {
    match v.as_deref().map(str::trim) {
        None | Some("") | Some("bridge") | Some("default") => Ok(None),
        Some(m @ ("host" | "none")) => Ok(Some(m.to_string())),
        Some(m) if m.strip_prefix("service:").or_else(|| m.strip_prefix("container:")).is_some_and(|t| !t.is_empty()) => {
            Ok(Some(m.to_string()))
        }
        Some(m) => Err(invalid(svc, format!("unsupported network_mode '{m}' (host, none, bridge, service:NAME, container:NAME)"))),
    }
}

/// `networks:` as a list of keys or a map of key -> `{aliases: [...]}`
/// (other per-network options are ignored with a warning). Every key must
/// be declared at the top level, except `default`.
fn resolve_networks(ctx: &mut Ctx, svc: &str, v: Option<&Value>) -> Result<Vec<ServiceNetwork>> {
    let Some(v) = v else { return Ok(vec![]) };
    let mut out = Vec::new();
    match v {
        Value::Sequence(items) => {
            for it in items {
                let key = scalar(it).ok_or_else(|| invalid(svc, "'networks' entries must be strings"))?;
                out.push(ServiceNetwork { key, aliases: vec![], ipv4_address: None });
            }
        }
        Value::Mapping(m) => {
            for (k, opts) in m {
                let key = scalar(k).ok_or_else(|| invalid(svc, "'networks' keys must be strings"))?;
                let mut aliases = vec![];
                let mut ipv4_address = None;
                if let Value::Mapping(o) = opts {
                    for ok in o.keys() {
                        match ok.as_str().unwrap_or("?") {
                            "aliases" | "ipv4_address" => {}
                            other => ctx.warnings.push(format!("service '{svc}': network option '{other}' on '{key}' ignored")),
                        }
                    }
                    if let Some(a) = o.get("aliases").filter(|a| !a.is_null()) {
                        aliases = string_list(svc, "aliases", a)?;
                    }
                    ipv4_address = o.get("ipv4_address").filter(|a| !a.is_null()).and_then(scalar);
                }
                out.push(ServiceNetwork { key, aliases, ipv4_address });
            }
        }
        _ => return Err(invalid(svc, "'networks' must be a list or a mapping")),
    }
    for n in &out {
        if n.key != "default" && !ctx.networks.contains_key(&n.key) {
            return Err(invalid(svc, format!("uses undefined network '{}' (declare it under top-level 'networks')", n.key)));
        }
    }
    Ok(out)
}

/// `devices:` entries, short (`/dev/x[:/dev/y[:rwm]]`) or long
/// (`{source, target, permissions}`) syntax.
fn resolve_devices(svc: &str, v: Option<&Value>) -> Result<Vec<DeviceMapping>> {
    let Some(v) = v else { return Ok(vec![]) };
    let Value::Sequence(items) = v else {
        return Err(invalid(svc, "'devices' must be a list"));
    };
    items
        .iter()
        .map(|it| {
            if let Some(s) = scalar(it) {
                return DeviceMapping::parse(&s).map_err(|e| invalid(svc, e.to_string()));
            }
            let src = it.get("source").and_then(scalar).ok_or_else(|| invalid(svc, "device needs a 'source'"))?;
            let tgt = it.get("target").and_then(scalar).unwrap_or_else(|| src.clone());
            DeviceMapping::parse(&format!("{src}:{tgt}")).map_err(|e| invalid(svc, e.to_string()))
        })
        .collect()
}

fn command_list(svc: &str, key: &str, v: &Value) -> Result<Vec<String>> {
    match v {
        Value::String(s) => shell::split(s),
        Value::Sequence(_) => string_list(svc, key, v),
        _ => Err(invalid(svc, format!("'{key}' must be a string or list"))),
    }
}

pub fn resolve_service(ctx: &mut Ctx, name: &str, m: &Mapping) -> Result<Service> {
    for k in m.keys() {
        let k = k.as_str().unwrap_or("?");
        if !SUPPORTED.contains(&k) && !SILENT.contains(&k) && !k.starts_with("x-") {
            ctx.warnings.push(format!("service '{name}': unsupported key '{k}' ignored"));
        }
    }
    let get = |k: &str| m.get(k).filter(|v| !v.is_null());
    let text = |k: &str| -> Result<Option<String>> {
        match get(k) {
            None => Ok(None),
            Some(v) => scalar(v).map(Some).ok_or_else(|| invalid(name, format!("'{k}' must be a string"))),
        }
    };

    let image = text("image")?;
    let build = get("build").map(|v| resolve_build(ctx, name, v)).transpose()?;
    if image.is_none() && build.is_none() {
        return Err(invalid(name, "needs either 'image' or 'build'"));
    }

    let mut volumes = Vec::new();
    if let Some(v) = get("volumes") {
        let Value::Sequence(items) = v else {
            return Err(invalid(name, "'volumes' must be a list"));
        };
        for it in items {
            volumes.push(resolve_volume(ctx, name, it)?);
        }
    }
    if let Some(v) = get("tmpfs") {
        for t in string_list(name, "tmpfs", v)? {
            let target = t.split(':').next().unwrap_or("").to_string();
            volumes.push(Mount { kind: MountKind::Tmpfs, source: String::new(), target, read_only: false });
        }
    }

    let mut ports = Vec::new();
    if let Some(v) = get("ports") {
        let Value::Sequence(items) = v else {
            return Err(invalid(name, "'ports' must be a list"));
        };
        for it in items {
            for p in resolve_port(it).map_err(|e| invalid(name, e))? {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
        }
    }

    let restart = match text("restart")? {
        Some(r) => RestartPolicy::parse(&r).map_err(|e| invalid(name, e))?,
        None => RestartPolicy::No,
    };

    let mut mem_limit = match text("mem_limit")? {
        Some(s) => Some(parse_bytes(&s).map_err(|e| invalid(name, e))?),
        None => None,
    };
    let mut cpus = get("cpus").and_then(as_f64);
    if let Some(limits) = m
        .get("deploy")
        .and_then(|d| d.get("resources"))
        .and_then(|r| r.get("limits"))
    {
        if mem_limit.is_none() {
            if let Some(s) = limits.get("memory").and_then(scalar) {
                mem_limit = Some(parse_bytes(&s).map_err(|e| invalid(name, e))?);
            }
        }
        if cpus.is_none() {
            cpus = limits.get("cpus").and_then(as_f64);
        }
    }

    let security_opt = get("security_opt").map(|v| string_list(name, "security_opt", v)).transpose()?.unwrap_or_default();
    for o in hullr_core::SecurityOpts::parse(&security_opt).map_err(|e| invalid(name, e))?.ignored {
        ctx.warnings.push(format!("service '{name}': security_opt '{o}' not applied (hullr uses no seccomp/AppArmor/SELinux profiles)"));
    }
    let network_mode = resolve_network_mode(name, text("network_mode")?)?;
    let networks = resolve_networks(ctx, name, get("networks"))?;
    if network_mode.is_some() && !networks.is_empty() {
        return Err(invalid(name, "'network_mode' and 'networks' cannot both be set"));
    }
    let mut depends_on = resolve_depends(name, get("depends_on"))?;
    if let Some(m) = &network_mode {
        if m.starts_with("service:") || m.starts_with("container:") {
            if !ports.is_empty() {
                ctx.warnings.push(format!(
                    "service '{name}': 'ports' ignored with network_mode '{m}' (publish them on the service it joins)"
                ));
                ports.clear();
            }
            // Like Docker, the joined service must start first.
            if let Some(x) = m.strip_prefix("service:") {
                if !depends_on.iter().any(|d| d.service == x) {
                    depends_on.push(Dependency { service: x.to_string(), condition: DependsCondition::Started, required: true });
                }
            }
        }
    }

    let pull_policy = resolve_pull_policy(ctx, name, text("pull_policy")?, build.is_some())?;

    Ok(Service {
        name: name.to_string(),
        image,
        build,
        container_name: text("container_name")?,
        command: get("command").map(|v| command_list(name, "command", v)).transpose()?,
        entrypoint: get("entrypoint").map(|v| command_list(name, "entrypoint", v)).transpose()?,
        environment: resolve_environment(ctx, name, m)?,
        ports,
        volumes,
        depends_on,
        healthcheck: get("healthcheck").map(|v| resolve_healthcheck(name, v)).transpose()?,
        restart,
        working_dir: text("working_dir")?,
        user: text("user")?,
        hostname: text("hostname")?,
        platform: text("platform")?,
        labels: resolve_labels(name, get("labels"))?,
        tty: get("tty").and_then(as_bool).unwrap_or(false),
        stdin_open: get("stdin_open").and_then(as_bool).unwrap_or(false),
        extra_hosts: resolve_extra_hosts(name, get("extra_hosts"))?,
        profiles: get("profiles").map(|v| string_list(name, "profiles", v)).transpose()?.unwrap_or_default(),
        mem_limit,
        cpus,
        cap_add: get("cap_add").map(|v| string_list(name, "cap_add", v)).transpose()?.unwrap_or_default(),
        cap_drop: get("cap_drop").map(|v| string_list(name, "cap_drop", v)).transpose()?.unwrap_or_default(),
        devices: resolve_devices(name, get("devices"))?,
        network_mode,
        networks,
        shm_size: text("shm_size")?.map(|s| parse_bytes(&s).map_err(|e| invalid(name, e))).transpose()?,
        dns: get("dns").map(|v| string_list(name, "dns", v)).transpose()?.unwrap_or_default(),
        dns_search: get("dns_search").map(|v| string_list(name, "dns_search", v)).transpose()?.unwrap_or_default(),
        dns_opt: get("dns_opt").map(|v| string_list(name, "dns_opt", v)).transpose()?.unwrap_or_default(),
        group_add: get("group_add").map(|v| string_list(name, "group_add", v)).transpose()?.unwrap_or_default(),
        security_opt,
        pull_policy,
    })
}

/// `p` as an absolute path, relative to `dir`.
pub fn abs(dir: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        normalize(path)
    } else if let Some(rest) = p.strip_prefix("~/") {
        dirs_home().join(rest)
    } else {
        normalize(&dir.join(path))
    }
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn resolve_build(ctx: &mut Ctx, svc: &str, v: &Value) -> Result<BuildDef> {
    let (context, dockerfile, inline, args, target) = match v {
        Value::String(s) => (s.clone(), None, None, Vec::new(), None),
        Value::Mapping(m) => {
            let get = |k: &str| m.get(k).filter(|v| !v.is_null()).and_then(scalar);
            let args = match m.get("args").filter(|v| !v.is_null()) {
                Some(a) => kv_pairs(svc, "build.args", a)?,
                None => Vec::new(),
            };
            (get("context").unwrap_or_else(|| ".".into()), get("dockerfile"), get("dockerfile_inline"), args, get("target"))
        }
        _ => return Err(invalid(svc, "'build' must be a string or map")),
    };
    let (mut secrets, mut ssh, mut pull) = (Vec::new(), Vec::new(), false);
    if let Value::Mapping(m) = v {
        if let Some(p) = m.get("pull").filter(|v| !v.is_null()) {
            pull = as_bool(p).ok_or_else(|| invalid(svc, "'build.pull' must be a boolean"))?;
        }
        for k in m.keys().filter_map(Value::as_str) {
            if !BUILD_KEYS.contains(&k) && !k.starts_with("x-") {
                ctx.warnings.push(format!("service '{svc}': unsupported build key '{k}' ignored"));
            }
        }
        if let Some(Value::Sequence(items)) = m.get("secrets") {
            for it in items {
                let (source, target) = match it {
                    Value::Mapping(s) => (s.get("source").and_then(scalar), s.get("target").and_then(scalar)),
                    other => (scalar(other), None),
                };
                let source = source.ok_or_else(|| invalid(svc, "build secret needs 'source'"))?;
                let src = ctx
                    .secrets
                    .get(&source)
                    .ok_or_else(|| invalid(svc, format!("build secret '{source}' is not declared in top-level 'secrets'")))?;
                // A path target names the mount; the id is its last part.
                let id = target.as_deref().and_then(|t| t.rsplit('/').next()).unwrap_or(&source).to_string();
                secrets.push(SecretRef { id, source: src.clone() });
            }
        }
        if let Some(v) = m.get("ssh").filter(|v| !v.is_null()) {
            ssh = kv_pairs(svc, "build.ssh", v)?
                .into_iter()
                .map(|(k, v)| match v.filter(|v| !v.is_empty()) {
                    Some(p) => format!("{k}={}", abs(ctx.dir, &p).display()),
                    None => k,
                })
                .collect();
        }
    }
    if dockerfile.is_some() && inline.is_some() {
        return Err(invalid(svc, "'build' cannot set both 'dockerfile' and 'dockerfile_inline'"));
    }
    let context = abs(ctx.dir, &context);
    let dockerfile = dockerfile.map(|d| abs(&context, &d));
    let mut out = BTreeMap::new();
    for (k, v) in args {
        if let Some(v) = v.or_else(|| ctx.env.get(&k).cloned()) {
            out.insert(k, v);
        }
    }
    Ok(BuildDef { context, dockerfile, dockerfile_inline: inline, args: out, target, secrets, ssh, pull })
}

/// `pull_policy:`. Docker's time-based values (`daily`, `weekly`,
/// `every_<duration>`) become `always`: hullr checks the registry on every
/// `up` and only downloads what changed, so there is nothing to schedule.
fn resolve_pull_policy(ctx: &mut Ctx, svc: &str, v: Option<String>, has_build: bool) -> Result<ServicePull> {
    let Some(v) = v else { return Ok(ServicePull::Missing) };
    let p = match v.as_str() {
        "missing" | "if_not_present" => ServicePull::Missing,
        "always" => ServicePull::Always,
        "never" => ServicePull::Never,
        "build" => ServicePull::Build,
        "daily" | "weekly" => ServicePull::Always,
        o if o.starts_with("every_") => ServicePull::Always,
        o => return Err(invalid(svc, format!("unknown pull_policy '{o}' (always, missing, never, build)"))),
    };
    if p == ServicePull::Always && v != "always" {
        ctx.warnings.push(format!("service '{svc}': pull_policy '{v}' treated as 'always' (hullr checks for a newer image on every up)"));
    }
    if p == ServicePull::Build && !has_build {
        ctx.warnings.push(format!("service '{svc}': pull_policy 'build' needs a 'build' section; treated as 'missing'"));
        return Ok(ServicePull::Missing);
    }
    Ok(p)
}

/// `build:` keys that are understood or safe to ignore.
const BUILD_KEYS: &[&str] = &[
    "context", "dockerfile", "dockerfile_inline", "args", "target", "secrets", "ssh", "cache_from", "cache_to", "pull",
];

/// Top-level `secrets:` with a `file` or `environment` source.
pub fn resolve_secrets(dir: &Path, env: &BTreeMap<String, String>, v: Option<&Value>) -> Result<BTreeMap<String, SecretSource>> {
    let mut out = BTreeMap::new();
    let Some(Value::Mapping(m)) = v else { return Ok(out) };
    for (k, def) in m {
        let Some(name) = scalar(k) else { continue };
        let get = |k: &str| def.get(k).and_then(scalar);
        let src = match (get("file"), get("environment")) {
            (Some(f), None) => SecretSource::File(abs(dir, &f)),
            // Unset variables give an empty secret, as in Docker.
            (None, Some(e)) => SecretSource::Value(env.get(&e).cloned().unwrap_or_default()),
            // External secrets only matter when something uses them.
            (None, None) => continue,
            _ => return Err(Error::Invalid(format!("secret '{name}': give file or environment, not both"))),
        };
        out.insert(name, src);
    }
    Ok(out)
}

fn volume_name(ctx: &mut Ctx, key: &str) -> String {
    match ctx.volumes.get(key) {
        Some(def) => match (&def.name, def.external) {
            (Some(n), _) => n.clone(),
            (None, true) => key.to_string(),
            (None, false) => format!("{}_{}", ctx.project, key),
        },
        None => {
            ctx.warnings.push(format!("volume '{key}' is not declared in top-level 'volumes'"));
            format!("{}_{}", ctx.project, key)
        }
    }
}

fn resolve_volume(ctx: &mut Ctx, svc: &str, v: &Value) -> Result<Mount> {
    match v {
        Value::String(s) => {
            let mut m = Mount::parse(s, ctx.dir).map_err(|e| invalid(svc, e))?;
            if m.kind == MountKind::Volume && !m.source.is_empty() {
                m.source = volume_name(ctx, &m.source.clone());
            }
            Ok(m)
        }
        Value::Mapping(map) => {
            let get = |k: &str| map.get(k).filter(|v| !v.is_null()).and_then(scalar);
            let target = get("target").ok_or_else(|| invalid(svc, "volume needs 'target'"))?;
            let source = get("source").unwrap_or_default();
            let read_only = map.get("read_only").and_then(as_bool).unwrap_or(false);
            let kind = match get("type").as_deref() {
                Some("bind") => MountKind::Bind,
                Some("volume") => MountKind::Volume,
                Some("tmpfs") => MountKind::Tmpfs,
                Some(o) => return Err(invalid(svc, format!("unsupported volume type '{o}'"))),
                None if source.is_empty() => MountKind::Volume,
                None if source.starts_with(['/', '.', '~']) => MountKind::Bind,
                None => MountKind::Volume,
            };
            let source = match kind {
                MountKind::Bind => abs(ctx.dir, &source).to_string_lossy().into_owned(),
                MountKind::Volume if !source.is_empty() => volume_name(ctx, &source),
                MountKind::Volume => String::new(),
                MountKind::Tmpfs => String::new(),
            };
            Ok(Mount { kind, source, target, read_only })
        }
        _ => Err(invalid(svc, "volume entries must be strings or maps")),
    }
}

fn port_range(s: &str) -> std::result::Result<(u16, u16), String> {
    let p = |x: &str| x.trim().parse::<u16>().map_err(|_| format!("bad port '{x}'"));
    match s.split_once('-') {
        Some((a, b)) => {
            let (a, b) = (p(a)?, p(b)?);
            if b < a {
                return Err(format!("bad port range '{s}'"));
            }
            Ok((a, b))
        }
        None => p(s).map(|x| (x, x)),
    }
}

/// Parse one `ports:` entry (short string, number or long map) into one
/// mapping per port (ranges expand).
pub fn resolve_port(v: &Value) -> std::result::Result<Vec<PortMapping>, String> {
    match v {
        Value::Mapping(m) => {
            let get = |k: &str| m.get(k).filter(|v| !v.is_null()).and_then(scalar);
            let target = get("target").ok_or("port needs 'target'")?;
            let mut s = String::new();
            if let Some(ip) = get("host_ip") {
                s.push_str(&if ip.contains(':') { format!("[{ip}]:") } else { format!("{ip}:") });
                s.push_str(&get("published").unwrap_or_default());
                s.push(':');
            } else if let Some(p) = get("published") {
                s.push_str(&format!("{p}:"));
            }
            s.push_str(&target);
            if let Some(proto) = get("protocol") {
                s.push_str(&format!("/{proto}"));
            }
            parse_port_spec(&s)
        }
        other => parse_port_spec(&scalar(other).ok_or("ports entries must be scalars or maps")?),
    }
}

/// Parse `[ip:][host:]container[/proto]`, each port possibly a range.
pub fn parse_port_spec(s: &str) -> std::result::Result<Vec<PortMapping>, String> {
    let (rest, protocol) = match s.rsplit_once('/') {
        Some((r, "tcp")) => (r, Protocol::Tcp),
        Some((r, "udp")) => (r, Protocol::Udp),
        Some((_, o)) => return Err(format!("unsupported protocol '{o}' in port '{s}'")),
        None => (s, Protocol::Tcp),
    };
    let (ip, rest) = if let Some(r) = rest.strip_prefix('[') {
        let (ip, after) = r.split_once(']').ok_or_else(|| format!("bad port '{s}'"))?;
        (Some(ip.to_string()), after.strip_prefix(':').unwrap_or(after))
    } else {
        (None, rest)
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (ip, host, ctr) = match (ip, parts.as_slice()) {
        (ip, [c]) => (ip, "", *c),
        (ip, [h, c]) => (ip, *h, *c),
        (None, [ip, h, c]) => (Some(ip.to_string()), *h, *c),
        _ => return Err(format!("bad port '{s}'")),
    };
    let (c0, c1) = port_range(ctr)?;
    let n = (c1 - c0) as usize + 1;
    let (h0, h1) = if host.is_empty() { (c0, c1) } else { port_range(host)? };
    let hn = (h1 - h0) as usize + 1;
    if hn != n && !(hn == 1 && n == 1) {
        return Err(format!("port ranges differ in length in '{s}'"));
    }
    Ok((0..n as u16)
        .map(|i| PortMapping {
            host_ip: ip.clone(),
            host_port: h0 + i,
            container_port: c0 + i,
            protocol,
        })
        .collect())
}

fn resolve_environment(ctx: &mut Ctx, svc: &str, m: &Mapping) -> Result<Vec<String>> {
    let mut vars: IndexMap<String, String> = IndexMap::new();
    if let Some(ef) = m.get("env_file").filter(|v| !v.is_null()) {
        let entries: Vec<&Value> = match ef {
            Value::Sequence(s) => s.iter().collect(),
            one => vec![one],
        };
        for e in entries {
            let (path, required) = match e {
                Value::Mapping(mm) => (
                    mm.get("path").and_then(scalar).ok_or_else(|| invalid(svc, "env_file needs 'path'"))?,
                    mm.get("required").and_then(as_bool).unwrap_or(true),
                ),
                other => (scalar(other).ok_or_else(|| invalid(svc, "bad env_file entry"))?, true),
            };
            let full = abs(ctx.dir, &path);
            match std::fs::read_to_string(&full) {
                Ok(text) => {
                    for (k, v) in parse_dotenv(&text) {
                        let env = ctx.env;
                        let lookup = |n: &str| env.get(n).cloned();
                        vars.insert(k, interpolate(&v, &lookup).map_err(|e| invalid(svc, e))?);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => {}
                Err(e) => {
                    return Err(invalid(svc, format!("cannot read env_file {}: {e}", full.display())))
                }
            }
        }
    }
    if let Some(env) = m.get("environment").filter(|v| !v.is_null()) {
        for (k, v) in kv_pairs(svc, "environment", env)? {
            if let Some(v) = v.or_else(|| ctx.env.get(&k).cloned()) {
                vars.insert(k, v);
            }
        }
    }
    Ok(vars.into_iter().map(|(k, v)| format!("{k}={v}")).collect())
}

fn resolve_depends(svc: &str, v: Option<&Value>) -> Result<Vec<Dependency>> {
    let Some(v) = v else { return Ok(Vec::new()) };
    match v {
        Value::Sequence(s) => s
            .iter()
            .map(|x| {
                let service = scalar(x).ok_or_else(|| invalid(svc, "bad depends_on entry"))?;
                Ok(Dependency { service, condition: DependsCondition::Started, required: true })
            })
            .collect(),
        Value::Mapping(m) => m
            .iter()
            .map(|(k, v)| {
                let service = scalar(k).ok_or_else(|| invalid(svc, "bad depends_on key"))?;
                let condition = match v.get("condition").and_then(Value::as_str) {
                    None | Some("service_started") => DependsCondition::Started,
                    Some("service_healthy") => DependsCondition::Healthy,
                    Some("service_completed_successfully") => DependsCondition::CompletedSuccessfully,
                    Some(o) => return Err(invalid(svc, format!("unknown depends_on condition '{o}'"))),
                };
                let required = v.get("required").and_then(as_bool).unwrap_or(true);
                Ok(Dependency { service, condition, required })
            })
            .collect(),
        _ => Err(invalid(svc, "'depends_on' must be a list or map")),
    }
}

/// `healthcheck:`; anything not given is inherited from the image.
fn resolve_healthcheck(svc: &str, v: &Value) -> Result<HealthOverride> {
    let Value::Mapping(m) = v else {
        return Err(invalid(svc, "'healthcheck' must be a map"));
    };
    let get = |k: &str| m.get(k).filter(|v| !v.is_null());
    let secs = |k: &str| -> Result<Option<u64>> {
        let Some(v) = get(k) else { return Ok(None) };
        let s = scalar(v).ok_or_else(|| invalid(svc, format!("bad healthcheck {k}")))?;
        duration_secs_ceil(&s).map(Some).map_err(|e| invalid(svc, e))
    };
    let mut hc = HealthOverride {
        test: vec![],
        interval_secs: secs("interval")?,
        timeout_secs: secs("timeout")?,
        retries: match get("retries") {
            Some(v) => Some(
                scalar(v)
                    .and_then(|s| s.trim().parse().ok())
                    .ok_or_else(|| invalid(svc, "healthcheck retries must be a whole number"))?,
            ),
            None => None,
        },
        start_period_secs: secs("start_period")?,
        start_interval_secs: secs("start_interval")?,
    };
    if get("disable").and_then(as_bool).unwrap_or(false) {
        hc.test = vec!["NONE".into()];
        return Ok(hc);
    }
    hc.test = match get("test") {
        None => vec![],
        Some(Value::String(s)) => vec!["CMD-SHELL".into(), s.clone()],
        Some(v @ Value::Sequence(_)) => {
            let t = string_list(svc, "healthcheck.test", v)?;
            match t.first().map(String::as_str) {
                None | Some("NONE") => t,
                Some("CMD" | "CMD-SHELL") if t.len() > 1 => t,
                Some("CMD" | "CMD-SHELL") => return Err(invalid(svc, "healthcheck test has no command")),
                _ => return Err(invalid(svc, "healthcheck test must start with CMD, CMD-SHELL or NONE")),
            }
        }
        Some(_) => return Err(invalid(svc, "bad healthcheck test")),
    };
    Ok(hc)
}

fn resolve_labels(svc: &str, v: Option<&Value>) -> Result<BTreeMap<String, String>> {
    let Some(v) = v else { return Ok(BTreeMap::new()) };
    Ok(kv_pairs(svc, "labels", v)?
        .into_iter()
        .map(|(k, v)| (k, v.unwrap_or_default()))
        .collect())
}

fn resolve_extra_hosts(svc: &str, v: Option<&Value>) -> Result<Vec<(String, String)>> {
    let Some(v) = v else { return Ok(Vec::new()) };
    match v {
        Value::Mapping(m) => m
            .iter()
            .map(|(k, v)| {
                Ok((
                    scalar(k).ok_or_else(|| invalid(svc, "bad extra_hosts key"))?,
                    scalar(v).ok_or_else(|| invalid(svc, "bad extra_hosts value"))?,
                ))
            })
            .collect(),
        Value::Sequence(s) => s
            .iter()
            .map(|x| {
                let s = scalar(x).ok_or_else(|| invalid(svc, "bad extra_hosts entry"))?;
                let (h, ip) = s
                    .split_once(':')
                    .or_else(|| s.split_once('='))
                    .ok_or_else(|| invalid(svc, format!("extra_hosts entry '{s}' needs host:ip")))?;
                Ok((h.trim().to_string(), ip.trim().to_string()))
            })
            .collect(),
        _ => Err(invalid(svc, "'extra_hosts' must be a list or map")),
    }
}
