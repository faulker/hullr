//! run, ps, logs, exec, attach, stats and friends.

use super::inspect::{health_name, network_name};
use crate::cli::{ExecArgs, LogsArgs, PortArgs, PsArgs, RunArgs, StatsArgs};
use crate::output::filter::Filters;
use crate::output::time::{self, rfc3339};
use crate::output::{self, ago, truncate};
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use hullr_core::*;
use serde_json::{json, Value};
use std::future::Future;
use std::io::Write;

/// Run `f` for each container, printing each name like Docker; exit 1 if
/// any failed.
pub async fn each<'a, F, Fut>(ids: &'a [String], f: F) -> Result<i32>
where
    F: Fn(&'a str) -> Fut,
    Fut: Future<Output = hullr_core::Result<()>>,
{
    let mut code = 0;
    for id in ids {
        match f(id).await {
            Ok(()) => println!("{id}"),
            Err(e) => {
                output::error(&format!("{id}: {e}"));
                code = 1;
            }
        }
    }
    Ok(code)
}

pub fn parse_memory(s: &str) -> Result<u64> {
    let s = s.trim().to_ascii_lowercase();
    let s = s.trim_end_matches('b');
    let (num, mul) = match s.chars().last() {
        Some('k') => (&s[..s.len() - 1], 1u64 << 10),
        Some('m') => (&s[..s.len() - 1], 1 << 20),
        Some('g') => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    let n: f64 = num.parse().map_err(|_| anyhow!("bad memory size '{s}'"))?;
    Ok((n * mul as f64) as u64)
}

fn read_env_file(p: &std::path::Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(p).with_context(|| format!("reading env file {}", p.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

/// The `--health-*` flags; None when none were given.
fn health_from_args(a: &RunArgs) -> Result<Option<HealthOverride>> {
    if a.no_healthcheck {
        return Ok(Some(HealthOverride { test: vec!["NONE".into()], ..Default::default() }));
    }
    let secs = |v: &Option<String>| v.as_deref().map(hullr_compose::units::duration_secs_ceil).transpose();
    let h = HealthOverride {
        test: a.health_cmd.iter().flat_map(|c| ["CMD-SHELL".to_string(), c.clone()]).collect(),
        interval_secs: secs(&a.health_interval)?,
        timeout_secs: secs(&a.health_timeout)?,
        retries: a.health_retries,
        start_period_secs: secs(&a.health_start_period)?,
        start_interval_secs: secs(&a.health_start_interval)?,
    };
    Ok((h != HealthOverride::default()).then_some(h))
}

/// One `--network` value; anything but the reserved words names a sandbox network.
fn parse_network_mode(s: &str) -> Result<NetworkMode> {
    Ok(match s {
        "private" | "bridge" | "default" => NetworkMode::Private,
        "host" => NetworkMode::Host,
        "none" => NetworkMode::None,
        _ if s.starts_with("container:") => NetworkMode::Container(s[10..].to_string()),
        _ if s.starts_with("sandbox:") => NetworkMode::Sandbox(s[8..].to_string()),
        "" => bail!("empty --network"),
        _ => NetworkMode::Sandbox(s.to_string()),
    })
}

/// The primary network (first `--network`) and the extra ones (the rest,
/// which must be sandbox networks too).
fn parse_networks(list: &[String]) -> Result<(NetworkMode, Vec<NetworkAttach>)> {
    let Some((first, rest)) = list.split_first() else { return Ok((NetworkMode::Private, vec![])) };
    let primary = parse_network_mode(first)?;
    let mut extra = Vec::new();
    for r in rest {
        match parse_network_mode(r)? {
            NetworkMode::Sandbox(name) if matches!(primary, NetworkMode::Sandbox(_)) => {
                extra.push(NetworkAttach { name, ip: None, aliases: vec![] })
            }
            _ => bail!("--network '{r}': extra networks need the first one to be a named network, and be named networks themselves"),
        }
    }
    Ok((primary, extra))
}

/// Reject `--ip`, `--network-alias` and `--dns*` values that cannot work.
fn check_net_flags(a: &RunArgs, network: &NetworkMode) -> Result<()> {
    let named = matches!(network, NetworkMode::Sandbox(_));
    if a.ip.is_some() && !named {
        bail!("--ip needs --network NAME (a named network)");
    }
    if !a.network_alias.is_empty() && !named {
        bail!("--network-alias needs --network NAME (a named network)");
    }
    if let Some(ip) = &a.ip {
        ip.parse::<std::net::Ipv4Addr>().map_err(|_| anyhow!("bad --ip '{ip}'"))?;
    }
    for d in &a.dns {
        d.parse::<std::net::IpAddr>().map_err(|_| anyhow!("bad --dns '{d}' (want an IP address)"))?;
    }
    Ok(())
}

pub fn spec_from_args(a: &RunArgs) -> Result<ContainerSpec> {
    let cwd = std::env::current_dir()?;
    let mut env = Vec::new();
    for f in &a.env_file {
        env.extend(read_env_file(f)?);
    }
    env.extend(a.env.iter().cloned());
    let mut mounts = a
        .volume
        .iter()
        .map(|v| Mount::parse(v, &cwd))
        .collect::<hullr_core::Result<Vec<_>>>()?;
    for t in &a.tmpfs {
        mounts.push(Mount { kind: MountKind::Tmpfs, source: String::new(), target: t.clone(), read_only: false });
    }
    let (network, networks) = parse_networks(&a.network)?;
    check_net_flags(a, &network)?;
    let mut labels = std::collections::BTreeMap::new();
    for l in &a.label {
        let (k, v) = l.split_once('=').unwrap_or((l, ""));
        labels.insert(k.to_string(), v.to_string());
    }
    let extra_hosts = a
        .add_host
        .iter()
        .map(|h| {
            h.split_once(':')
                .map(|(n, ip)| (n.to_string(), ip.to_string()))
                .ok_or_else(|| anyhow!("bad --add-host '{h}' (want HOST:IP)"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ContainerSpec {
        name: a.name.clone(),
        image: a.image.clone(),
        platform: a.platform.as_deref().map(Platform::parse).transpose()?,
        entrypoint: a.entrypoint.as_ref().map(|e| if e.is_empty() { vec![] } else { vec![e.clone()] }),
        cmd: if a.command.is_empty() { None } else { Some(a.command.clone()) },
        env,
        working_dir: a.workdir.clone(),
        user: a.user.clone(),
        hostname: a.hostname.clone(),
        ports: a.publish.iter().map(|p| PortMapping::parse(p)).collect::<hullr_core::Result<_>>()?,
        mounts,
        network,
        extra_hosts,
        labels,
        tty: a.tty,
        interactive: a.interactive,
        auto_remove: a.rm,
        restart: RestartPolicy::parse(&a.restart)?,
        healthcheck: health_from_args(a)?,
        pull: match a.pull.as_str() {
            "missing" => PullPolicy::Missing,
            "always" => PullPolicy::Always,
            "never" => PullPolicy::Never,
            o => bail!("bad --pull '{o}' (missing, always, never)"),
        },
        memory_limit: a.memory.as_deref().map(parse_memory).transpose()?,
        cpus: a.cpus,
        cap_add: a.cap_add.clone(),
        cap_drop: a.cap_drop.clone(),
        devices: a.device.iter().map(|d| DeviceMapping::parse(d)).collect::<hullr_core::Result<_>>()?,
        shm_size: a.shm_size.as_deref().map(parse_memory).transpose()?,
        group_add: a.group_add.clone(),
        security_opt: vec![],
        ip: a.ip.clone(),
        networks,
        aliases: a.network_alias.clone(),
        dns: a.dns.clone(),
        dns_search: a.dns_search.clone(),
        dns_options: a.dns_option.clone(),
    })
}

pub async fn run(api: &dyn Api, a: RunArgs, create_only: bool) -> Result<i32> {
    if a.rm && a.restart != "no" {
        bail!("--rm and --restart cannot be combined");
    }
    let spec = spec_from_args(&a)?;
    if let Some(p) = &spec.platform {
        if !p.is_native() {
            eprintln!("{}", output::dim(&format!("Running {p} under emulation")));
        }
    }
    let id = api.create_container(spec, output::progress_printer()).await?;
    if create_only {
        println!("{id}");
        return Ok(0);
    }
    if a.detach {
        if let Err(e) = api.start_container(&id, false).await {
            cleanup_failed(api, &id, a.rm).await;
            return Err(e.into());
        }
        println!("{id}");
        return Ok(0);
    }
    if let Err(e) = api.start_container(&id, true).await {
        cleanup_failed(api, &id, a.rm).await;
        return Err(e.into());
    }
    let code = attach_and_wait(api, &id, a.tty, a.interactive).await?;
    if a.rm && code != hullr_tui::term::DETACHED {
        let _ = api.wait_container(&id).await;
        let _ = api.remove_container(&id, true).await;
    }
    Ok(normalize_exit(code))
}

pub(crate) async fn cleanup_failed(api: &dyn Api, id: &str, rm: bool) {
    if rm {
        let _ = api.remove_container(id, true).await;
    }
}

pub(crate) fn normalize_exit(code: i32) -> i32 {
    if code == hullr_tui::term::DETACHED {
        0
    } else {
        code
    }
}

/// Attach the terminal; forward Ctrl-C as SIGINT when there is no tty.
pub(crate) async fn attach_and_wait(api: &dyn Api, id: &str, tty: bool, interactive: bool) -> Result<i32> {
    let stream = api.attach(id).await?;
    let code = if tty {
        hullr_tui::term::pump_with(stream, true, interactive).await?
    } else {
        let pump = hullr_tui::term::pump_with(stream, false, interactive);
        tokio::pin!(pump);
        loop {
            tokio::select! {
                r = &mut pump => break r?,
                _ = tokio::signal::ctrl_c() => {
                    let _ = api.kill_container(id, "INT").await;
                }
            }
        }
    };
    if code == hullr_tui::term::DETACHED {
        eprintln!("\nDetached from {}. It keeps running; reattach with `hullr attach {}`.", &id[..12.min(id.len())], &id[..12.min(id.len())]);
    }
    Ok(code)
}

pub async fn start(api: &dyn Api, ids: &[String], attach: bool, interactive: bool) -> Result<i32> {
    if attach || interactive {
        let [id] = ids else { bail!("you can only attach to one container at a time") };
        let info = api.inspect_container(id).await?;
        api.start_container(&info.id, true).await?;
        let code = attach_and_wait(api, &info.id, info.spec.tty, interactive).await?;
        return Ok(normalize_exit(code));
    }
    each(ids, |id| api.start_container(id, false)).await
}

pub async fn attach(api: &dyn Api, id: &str) -> Result<i32> {
    let info = api.inspect_container(id).await?;
    if info.state != ContainerState::Running {
        bail!("container {} is not running", info.name);
    }
    let code = attach_and_wait(api, &info.id, info.spec.tty, info.spec.interactive).await?;
    Ok(normalize_exit(code))
}

const PS_TABLE: &str = "table {{.ID}}\t{{.Image}}\t{{.Command}}\t{{.RunningFor}}\t{{.Status}}\t{{.Ports}}\t{{.Names}}";
const PS_HEADERS: &[(&str, &str)] = &[
    ("ID", "CONTAINER ID"),
    ("Image", "IMAGE"),
    ("Command", "COMMAND"),
    ("CreatedAt", "CREATED AT"),
    ("RunningFor", "CREATED"),
    ("Status", "STATUS"),
    ("State", "STATE"),
    ("Health", "HEALTH"),
    ("Ports", "PORTS"),
    ("Names", "NAMES"),
    ("Labels", "LABELS"),
    ("Mounts", "MOUNTS"),
    ("Networks", "NETWORKS"),
    ("Platform", "PLATFORM"),
    ("Size", "SIZE"),
];

/// Labels as `k=v,k=v`.
pub fn join_labels(l: &std::collections::BTreeMap<String, String>) -> String {
    l.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",")
}

fn ps_row(c: &ContainerInfo, no_trunc: bool, size: Option<u64>) -> Value {
    let cut = |s: &str, n| if no_trunc { s.to_string() } else { truncate(s, n) };
    let list = |v: Vec<String>, sep: &str| v.join(sep);
    json!({
        "ID": if no_trunc { &c.id } else { c.short_id() },
        "Image": cut(&c.image, 30),
        "Command": format!("\"{}\"", cut(&c.command.join(" "), 22)),
        "CreatedAt": rfc3339(c.created * 1000),
        "RunningFor": ago(c.created),
        "Status": c.status_text(now_unix()),
        "State": c.state.to_string(),
        "Health": c.health.map(health_name).unwrap_or(""),
        "Ports": list(c.spec.ports.iter().map(|p| p.to_string()).collect(), ", "),
        "Names": c.name,
        "Labels": join_labels(&c.spec.labels),
        "Mounts": list(c.spec.mounts.iter().map(|m| if m.source.is_empty() { m.target.clone() } else { m.source.clone() }).collect(), ","),
        "Networks": network_name(&c.spec.network),
        "Platform": c.platform.to_string(),
        "Size": size.map(human_bytes).unwrap_or_default(),
    })
}

/// Whether a container passes every `ps --filter`.
fn ps_matches(c: &ContainerInfo, f: &Filters, newer: Option<i64>, older: Option<i64>) -> bool {
    let image = |v: &str| {
        let short = |s: &str| ImageRef::parse(s).map(|r| r.short()).unwrap_or_else(|_| s.to_string());
        short(&c.image) == short(v) || c.image_id.trim_start_matches("sha256:").starts_with(v.trim_start_matches("sha256:"))
    };
    let port = |v: &str| {
        let (n, proto) = v.split_once('/').unwrap_or((v, "tcp"));
        let udp = proto == "udp";
        c.spec.ports.iter().any(|p| (p.protocol == Protocol::Udp) == udp && (p.host_port.to_string() == n || p.container_port.to_string() == n))
    };
    let health = c.health.map(health_name).unwrap_or("none");
    f.any("id", |v| c.id.starts_with(v))
        && f.any("name", |v| c.name.contains(v.trim_start_matches(['^', '/']).trim_end_matches('$')) && (!(v.starts_with('^') && v.ends_with('$')) || c.name == v.trim_matches(['^', '$', '/'])))
        && f.labels(&c.spec.labels)
        && f.any("status", |v| c.state.to_string() == v)
        && f.any("ancestor", image)
        && f.any("exited", |v| c.state == ContainerState::Exited && c.exit_code.unwrap_or(0).to_string() == v)
        && f.any("health", |v| health == v)
        && f.any("volume", |v| c.spec.mounts.iter().any(|m| m.source == v || m.target == v))
        && f.any("network", |v| network_name(&c.spec.network) == v)
        && f.any("publish", port)
        && newer.is_none_or(|t| c.created > t)
        && older.is_none_or(|t| c.created < t)
}

pub async fn ps(api: &dyn Api, a: PsArgs) -> Result<i32> {
    let f = Filters::parse(
        &a.list.filter,
        &["id", "name", "label", "status", "ancestor", "exited", "health", "volume", "network", "publish", "before", "since"],
    )?;
    let last = if a.latest { Some(1) } else { a.last };
    // Filtering on a state implies looking at stopped containers too.
    let all = a.all || last.is_some() || !f.get("status").is_empty() || !f.get("exited").is_empty();
    let mut bounds = [None, None];
    for (slot, key) in bounds.iter_mut().zip(["since", "before"]) {
        if let Some(id) = f.get(key).last() {
            *slot = Some(api.inspect_container(id).await?.created);
        }
    }
    let mut list = api.list_containers(all).await?;
    list.retain(|c| ps_matches(c, &f, bounds[0], bounds[1]));
    if let Some(n) = last {
        list.truncate(n);
    }
    if a.list.quiet {
        for c in &list {
            println!("{}", if a.list.no_trunc { &c.id } else { c.short_id() });
        }
        return Ok(0);
    }
    if list.is_empty() && a.list.format.is_none() && a.list.filter.is_empty() {
        if all {
            eprintln!("No containers. Start one with: hullr run -d nginx");
        } else {
            eprintln!("No running containers. Use `hullr ps -a` to include stopped ones.");
        }
        return Ok(0);
    }
    let sizes = if a.size { api.disk_usage().await?.containers } else { vec![] };
    let size = |id: &str| sizes.iter().find(|u| u.id == id).map(|u| u.size);
    let rows: Vec<Value> = list.iter().map(|c| ps_row(c, a.list.no_trunc, size(&c.id))).collect();
    let default = if a.size { format!("{PS_TABLE}\t{{{{.Size}}}}") } else { PS_TABLE.to_string() };
    output::rows(a.list.format.as_deref(), &default, PS_HEADERS, &rows)?;
    Ok(0)
}

/// `port CONTAINER [PORT[/PROTO]]`
pub async fn port(api: &dyn Api, a: PortArgs) -> Result<i32> {
    let c = api.inspect_container(&a.container).await?;
    let key = |p: &PortMapping| format!("{}/{}", p.container_port, if p.protocol == Protocol::Udp { "udp" } else { "tcp" });
    let want = a.port.map(|p| if p.contains('/') { p } else { format!("{p}/tcp") });
    let mut found = false;
    for p in c.spec.ports.iter().filter(|p| want.as_ref().is_none_or(|w| *w == key(p))) {
        found = true;
        let host = format!("{}:{}", p.host_ip.as_deref().unwrap_or("0.0.0.0"), p.host_port);
        match want {
            Some(_) => println!("{host}"),
            None => println!("{} -> {host}", key(p)),
        }
    }
    match (want, found) {
        (Some(w), false) => bail!("no public port '{w}' published for {}", c.name),
        _ => Ok(0),
    }
}

/// Stop with an optional signal; a negative timeout waits forever.
pub async fn stop(api: &dyn Api, id: &str, signal: Option<&str>, timeout: i64) -> hullr_core::Result<()> {
    if signal.is_none() && timeout >= 0 {
        return api.stop_container(id, timeout.min(u32::MAX as i64) as u32).await;
    }
    let Some(signal) = signal else {
        // The engine has no "forever"; this is 136 years.
        return api.stop_container(id, u32::MAX).await;
    };
    api.kill_container(id, signal).await?;
    if timeout < 0 {
        api.wait_container(id).await?;
    } else {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(timeout as u64), api.wait_container(id)).await;
    }
    // Kills it if it is still up, or was brought back by its restart policy.
    api.stop_container(id, 0).await
}

pub async fn restart(api: &dyn Api, id: &str, signal: Option<&str>, timeout: i64) -> hullr_core::Result<()> {
    if signal.is_none() && timeout >= 0 {
        return api.restart_container(id, timeout.min(u32::MAX as i64) as u32).await;
    }
    stop(api, id, signal, timeout).await?;
    api.start_container(id, false).await
}

pub async fn logs(api: &dyn Api, a: LogsArgs) -> Result<i32> {
    let tail = match a.tail.as_deref() {
        None | Some("all") => None,
        Some(n) => Some(n.parse().with_context(|| format!("bad --tail '{n}'"))?),
    };
    let opts = LogOptions {
        follow: a.follow,
        tail,
        timestamps: a.timestamps,
        since: a.since.as_deref().map(time::parse).transpose()?,
        until: a.until.as_deref().map(time::parse).transpose()?,
    };
    let mut s = api.logs(&a.container, opts).await?;
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    loop {
        tokio::select! {
            item = s.next() => {
                let Some(item) = item else { break };
                let l = item?;
                let line = if a.timestamps { format!("{} {}", rfc3339(l.ts), l.line) } else { l.line };
                match l.stream {
                    LogStream::Stdout => { let _ = writeln!(out, "{line}"); }
                    LogStream::Stderr => { let _ = writeln!(err, "{line}"); }
                }
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok(0)
}

pub async fn exec(api: &dyn Api, a: ExecArgs) -> Result<i32> {
    let mut env = Vec::new();
    for f in &a.env_file {
        env.extend(read_env_file(f)?);
    }
    env.extend(a.env);
    let spec = ExecSpec {
        cmd: a.command,
        env,
        working_dir: a.workdir,
        user: a.user,
        tty: a.tty,
        interactive: a.interactive,
        kill_on_disconnect: false,
    };
    let stream = api.exec(&a.container, spec).await?;
    if a.detach {
        // The process outlives this connection.
        return Ok(0);
    }
    let code = hullr_tui::term::pump_with(stream, a.tty, a.interactive).await?;
    Ok(normalize_exit(code))
}

const STATS_TABLE: &str = "table {{.ID}}\t{{.Name}}\t{{.CPUPerc}}\t{{.MemUsage}}\t{{.MemPerc}}\t{{.NetIO}}\t{{.PIDs}}";
const STATS_HEADERS: &[(&str, &str)] = &[
    ("ID", "CONTAINER ID"),
    ("Container", "CONTAINER"),
    ("Name", "NAME"),
    ("CPUPerc", "CPU %"),
    ("MemUsage", "MEM USAGE / LIMIT"),
    ("MemPerc", "MEM %"),
    ("NetIO", "NET I/O"),
    ("PIDs", "PIDS"),
];

fn stats_row(c: &ContainerInfo, s: &Stats, no_trunc: bool) -> Value {
    let (mem, perc) = match s.memory_limit {
        Some(l) => (
            format!("{} / {}", human_bytes(s.memory_bytes), human_bytes(l)),
            format!("{:.2}%", s.memory_bytes as f64 * 100.0 / l.max(1) as f64),
        ),
        None => (human_bytes(s.memory_bytes), "--".into()),
    };
    let id = if no_trunc { &c.id } else { c.short_id() };
    json!({
        "ID": id,
        "Container": id,
        "Name": c.name,
        "CPUPerc": format!("{:.2}%", s.cpu_percent),
        "MemUsage": mem,
        "MemPerc": perc,
        "NetIO": format!("{} / {}", human_bytes(s.net_rx_bytes), human_bytes(s.net_tx_bytes)),
        "PIDs": s.pids.to_string(),
    })
}

pub async fn stats(api: &dyn Api, a: StatsArgs) -> Result<i32> {
    let tty = std::io::IsTerminal::is_terminal(&std::io::stdout());
    loop {
        let list: Vec<ContainerInfo> = if a.containers.is_empty() {
            api.list_containers(a.all).await?
        } else {
            let mut v = Vec::new();
            for id in &a.containers {
                v.push(api.inspect_container(id).await?);
            }
            v
        };
        let mut rows = Vec::new();
        for c in &list {
            rows.push(stats_row(c, &api.stats(&c.id).await.unwrap_or_default(), a.no_trunc));
        }
        if tty && !a.no_stream {
            print!("\x1b[2J\x1b[H");
        }
        output::rows(a.format.as_deref(), STATS_TABLE, STATS_HEADERS, &rows)?;
        if a.no_stream {
            return Ok(0);
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
            _ = tokio::signal::ctrl_c() => return Ok(0),
        }
    }
}

pub async fn wait(api: &dyn Api, ids: &[String]) -> Result<i32> {
    for id in ids {
        println!("{}", api.wait_container(id).await?);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> RunArgs {
        let mut v = vec!["hullr", "run"];
        v.extend_from_slice(args);
        match crate::cli::Cli::parse_from(v).command {
            crate::cli::Command::Run(a) => a,
            _ => unreachable!(),
        }
    }

    #[test]
    fn run_flags() {
        let a = parse(&["-d", "--rm", "-p", "8080:80", "-e", "A=1", "--platform", "linux/arm64", "nginx", "nginx", "-g", "daemon off;"]);
        let s = spec_from_args(&a).unwrap();
        assert!(a.detach && s.auto_remove);
        assert_eq!(s.ports[0].host_port, 8080);
        assert_eq!(s.platform.unwrap().architecture, "arm64");
        assert_eq!(s.cmd.unwrap(), vec!["nginx", "-g", "daemon off;"]);
        let a = parse(&["--network", "host", "-it", "alpine"]);
        let s = spec_from_args(&a).unwrap();
        assert_eq!(s.network, NetworkMode::Host);
        assert!(s.tty && s.interactive && s.cmd.is_none());
    }

    #[test]
    fn network_flags() {
        let s = |args: &[&str]| spec_from_args(&parse(args));
        let ok = s(&["--network", "back", "--network", "front", "--network-alias", "api", "--network-alias", "www", "--ip", "10.5.0.9",
            "--dns", "1.1.1.1", "--dns", "9.9.9.9", "--dns-search", "lan", "--dns-option", "ndots:2", "x"]).unwrap();
        assert_eq!(ok.network, NetworkMode::Sandbox("back".into()));
        assert_eq!(ok.networks, vec![NetworkAttach { name: "front".into(), ip: None, aliases: vec![] }]);
        assert_eq!((ok.aliases, ok.ip.as_deref()), (vec!["api".to_string(), "www".to_string()], Some("10.5.0.9")));
        assert_eq!((ok.dns, ok.dns_search, ok.dns_options), (vec!["1.1.1.1".into(), "9.9.9.9".into()], vec!["lan".into()], vec!["ndots:2".into()]));
        assert_eq!(s(&["--network", "sandbox:a", "x"]).unwrap().network, NetworkMode::Sandbox("a".into()));
        assert_eq!(s(&["--net", "container:db", "x"]).unwrap().network, NetworkMode::Container("db".into()));
        assert_eq!(s(&["--network", "bridge", "x"]).unwrap().network, NetworkMode::Private);
        assert_eq!(s(&["x"]).unwrap().network, NetworkMode::Private);
        // flags that need a named network, bad values, mixed network kinds
        assert!(s(&["--ip", "10.5.0.9", "x"]).is_err());
        assert!(s(&["--network-alias", "a", "--network", "host", "x"]).is_err());
        assert!(s(&["--network", "n", "--ip", "nope", "x"]).is_err());
        assert!(s(&["--dns", "not-an-ip", "x"]).is_err());
        assert!(s(&["--network", "host", "--network", "n", "x"]).is_err());
        assert!(s(&["--network", "n", "--network", "host", "x"]).is_err());
    }

    #[test]
    fn health_flags() {
        let h = |args: &[&str]| spec_from_args(&parse(args)).unwrap().healthcheck;
        assert_eq!(h(&["x"]), None);
        assert_eq!(h(&["--no-healthcheck", "x"]).unwrap().test, ["NONE"]);
        let o = h(&["--health-interval", "1m", "--health-retries", "4", "x"]).unwrap();
        assert!(o.test.is_empty());
        assert_eq!((o.interval_secs, o.retries, o.timeout_secs), (Some(60), Some(4), None));
        assert_eq!(h(&["--health-cmd", "true", "x"]).unwrap().test, ["CMD-SHELL", "true"]);
        assert!(spec_from_args(&parse(&["--health-timeout", "soon", "x"])).is_err());
    }

    #[test]
    fn memory() {
        assert_eq!(parse_memory("512m").unwrap(), 512 << 20);
        assert_eq!(parse_memory("1g").unwrap(), 1 << 30);
        assert!(parse_memory("lots").is_err());
    }

    fn info(name: &str, state: ContainerState) -> ContainerInfo {
        ContainerInfo {
            id: format!("{name}0123456789abcdef"),
            name: name.into(),
            image: "nginx:1".into(),
            image_id: "sha256:feed".into(),
            command: vec!["sh".into()],
            created: 100,
            state,
            exit_code: Some(3),
            pid: None,
            started_at: None,
            finished_at: None,
            health: None,
            platform: Platform::host(),
            spec: ContainerSpec {
                ports: vec![PortMapping::parse("8080:80").unwrap()],
                labels: [("a".to_string(), "1".to_string())].into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn ps_filters() {
        let c = info("web", ContainerState::Exited);
        let m = |f: &str| {
            let key = f.split('=').next().unwrap();
            ps_matches(&c, &Filters::parse(&[f.to_string()], &[key]).unwrap(), None, None)
        };
        for yes in ["name=we", "name=^web$", "id=web0", "label=a=1", "status=exited", "exited=3", "ancestor=nginx:1", "ancestor=feed", "publish=8080", "publish=80/tcp", "health=none", "network=bridge"] {
            assert!(m(yes), "{yes}");
        }
        for no in ["name=^we$", "id=x", "label=a=2", "status=running", "exited=0", "ancestor=redis", "publish=8080/udp", "health=healthy", "network=host"] {
            assert!(!m(no), "{no}");
        }
        let none = Filters::default();
        assert!(ps_matches(&c, &none, Some(99), Some(101)) && !ps_matches(&c, &none, Some(100), None));
    }

    #[test]
    fn ps_fields() {
        let row = ps_row(&info("web", ContainerState::Running), false, Some(2000));
        let l = output::format::lines("{{.ID}} {{.Names}} {{.Labels}} {{.Size}} {{.State}}", PS_HEADERS, &[row.clone()]).unwrap();
        assert_eq!(l, ["web012345678 web a=1 2.0kB running"]);
        // Every documented field exists and the default table renders.
        assert!(PS_HEADERS.iter().all(|(f, _)| row.get(f).is_some()));
        assert!(output::format::lines(PS_TABLE, PS_HEADERS, &[row]).unwrap()[0].starts_with("CONTAINER ID"));
        let row = stats_row(&info("web", ContainerState::Running), &Stats::default(), false);
        assert!(STATS_HEADERS.iter().all(|(f, _)| row.get(f).is_some()));
    }
}
