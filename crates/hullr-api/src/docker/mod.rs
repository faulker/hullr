//! Docker Engine API (v1.43 subset) served on the same socket as hullr's own
//! protocol, so tools that speak to `docker.sock` work with `hullr.sock`.
//!
//! `server::handle` sniffs the first byte: `{` is hullr's JSON-lines
//! protocol, anything else is HTTP and lands in [`handle`]. Every route is a
//! translation onto `hullr_core::Api`; nothing here reaches into the engine.
//! See `docs/docker-compat.md` for the supported endpoints.

pub mod convert;
pub mod http;
pub mod mux;

use convert as cv;
use futures::StreamExt;
use http::{chunk, Head, CHUNK_END};
use hullr_core::api::{AttachStream, Progress, ProgressFn};
use hullr_core::stream::{read_frame, write_frame, Frame};
use hullr_core::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

type Rd = BufReader<tokio::io::Chain<Cursor<Vec<u8>>, OwnedReadHalf>>;
type Wr = OwnedWriteHalf;

/// How long an attach to a created container waits for it to start.
const ATTACH_WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(100);
/// Finished exec records kept for `GET /exec/{id}/json`.
const MAX_EXECS: usize = 1000;

/// A Docker exec between `create` and `inspect`.
#[derive(Debug, Clone)]
struct ExecRec {
    container: String,
    spec: ExecSpec,
    running: bool,
    exit: Option<i32>,
}

/// Shared by all Docker connections on one listener.
///
/// This is transient per-session bookkeeping that Docker's API shape needs
/// (exec ids live from create to inspect; resize targets exist only while a
/// stream is open). Durable state stays in the engine's files.
pub struct Docker {
    api: Arc<dyn Api>,
    execs: Mutex<HashMap<String, ExecRec>>,
    /// Frame senders of open attach/exec streams, by container or exec id.
    inputs: Mutex<HashMap<String, mpsc::UnboundedSender<Frame>>>,
    /// Created containers with an attach waiting for them to start.
    pending_attach: Mutex<HashSet<String>>,
}

impl Docker {
    pub fn new(api: Arc<dyn Api>) -> Arc<Self> {
        Arc::new(Self {
            api,
            execs: Mutex::default(),
            inputs: Mutex::default(),
            pending_attach: Mutex::default(),
        })
    }
}

/// What a route left for the connection loop to do.
enum Out {
    Json(u16, Value),
    /// A status with no body (204) or an empty 200.
    Empty(u16),
    /// The route wrote a complete response itself; keep the connection.
    Written,
    /// The connection was hijacked or must close.
    Close,
}

/// Serve HTTP requests on `conn` until it closes. `first` is the byte the
/// protocol sniffer already read.
pub async fn handle(d: Arc<Docker>, conn: UnixStream, first: u8) {
    let (rd, mut wr) = conn.into_split();
    let mut rd: Rd = BufReader::new(Cursor::new(vec![first]).chain(rd));
    loop {
        let head = match http::read_head(&mut rd).await {
            Ok(Some(h)) => h,
            Ok(None) => return,
            Err(e) => {
                let body = serde_json::to_vec(&json!({ "message": e.to_string() })).unwrap_or_default();
                let _ = http::send(&mut wr, &http::response(400, "application/json", &[("Connection", "close")], &body, false)).await;
                return;
            }
        };
        let keep = head.keep_alive();
        let is_build = head.method == "POST" && head.path == "/build";
        let body = if is_build {
            Vec::new()
        } else {
            match http::read_body(&mut rd, &head).await {
                Ok(b) => b,
                Err(_) => return,
            }
        };
        let head_only = head.method == "HEAD";
        let out = route(&d, &head, &body, &mut rd, &mut wr).await;
        let bytes = match out {
            Ok(Out::Json(status, v)) => {
                let mut b = serde_json::to_vec(&v).unwrap_or_default();
                b.push(b'\n');
                http::response(status, "application/json", &[], &b, head_only)
            }
            Ok(Out::Empty(status)) => http::response(status, "application/json", &[], b"", head_only),
            Ok(Out::Written) => Vec::new(),
            Ok(Out::Close) => return,
            Err(e) => {
                let mut b = serde_json::to_vec(&cv::error_body(&e)).unwrap_or_default();
                b.push(b'\n');
                http::response(cv::status_for(&e), "application/json", &[], &b, head_only)
            }
        };
        if !bytes.is_empty() && http::send(&mut wr, &bytes).await.is_err() {
            return;
        }
        if !keep {
            return;
        }
    }
}

fn json_body(body: &[u8]) -> Result<Value> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(body).map_err(|e| Error::Invalid(format!("bad JSON body: {e}")))
}

fn not_found() -> Result<Out> {
    Ok(Out::Json(404, json!({ "message": "page not found" })))
}

/// Dispatch one request.
async fn route(d: &Arc<Docker>, h: &Head, body: &[u8], rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let api = &d.api;
    let path = h.path.trim_end_matches('/');
    if let Some(rest) = path.strip_prefix("/images/") {
        return images_route(d, h, rest, wr).await;
    }
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (h.method.as_str(), segs.as_slice()) {
        ("GET" | "HEAD", ["_ping"]) => {
            let extra = [
                ("Builder-Version", "1"),
                ("Cache-Control", "no-cache, no-store, must-revalidate"),
                ("Pragma", "no-cache"),
            ];
            let r = http::response(200, "text/plain; charset=utf-8", &extra, b"OK", h.method == "HEAD");
            http::send(wr, &r).await?;
            Ok(Out::Written)
        }
        ("GET", ["version"]) => Ok(Out::Json(200, cv::version(&api.info().await?))),
        ("GET", ["info"]) => Ok(Out::Json(200, cv::info(&api.info().await?))),
        ("GET", ["events"]) => events(d, h, rd, wr).await,
        ("GET", ["system", "df"]) => Ok(Out::Json(200, disk_usage(&api.disk_usage().await?))),
        ("POST", ["auth"]) => {
            let b = json_body(body)?;
            let user = b.get("username").and_then(|v| v.as_str()).unwrap_or_default();
            let pass = b.get("password").and_then(|v| v.as_str()).unwrap_or_default();
            let server = b.get("serveraddress").and_then(|v| v.as_str()).unwrap_or_default();
            api.login(&cv::registry_name(server), user, pass).await?;
            Ok(Out::Json(200, json!({ "Status": "Login Succeeded", "IdentityToken": "" })))
        }

        // ---- containers ----
        ("GET", ["containers", "json"]) => {
            let f = cv::parse_filters(h.q("filters"))?;
            let all = h.q_bool("all") || f.contains_key("status");
            let now = now_unix();
            let mut list: Vec<Value> = api
                .list_containers(all)
                .await?
                .iter()
                .filter(|c| cv::container_matches(c, &f))
                .map(|c| cv::container_summary(c, now))
                .collect();
            if let Some(n) = h.q("limit").and_then(|l| l.parse::<i64>().ok()).filter(|n| *n > 0) {
                list.truncate(n as usize);
            }
            Ok(Out::Json(200, Value::Array(list)))
        }
        ("POST", ["containers", "create"]) => {
            let spec = cv::spec_from_create(&json_body(body)?, h.q("name").map(String::from), h.q("platform"))?;
            let id = api.create_container(spec, hullr_core::api::no_progress()).await?;
            Ok(Out::Json(201, json!({ "Id": id, "Warnings": [] })))
        }
        ("POST", ["containers", "prune"]) => {
            let o = cv::prune_filters(h.q("filters"), PruneOptions { containers: true, ..Default::default() })?;
            let r = api.prune_scoped(o).await?;
            Ok(Out::Json(200, json!({ "ContainersDeleted": r.containers, "SpaceReclaimed": r.bytes_reclaimed })))
        }
        ("GET", ["containers", id, "json"]) => Ok(Out::Json(200, cv::container_inspect(&api.inspect_container(id).await?))),
        ("POST", ["containers", id, "start"]) => {
            let c = api.inspect_container(id).await?;
            if c.state == ContainerState::Running {
                return Ok(Out::Empty(304));
            }
            let wait = d.pending_attach.lock().unwrap().remove(&c.id);
            api.start_container(&c.id, wait).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["containers", id, "stop"]) => {
            api.stop_container(id, h.q("t").and_then(|t| t.parse().ok()).unwrap_or(10)).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["containers", id, "restart"]) => {
            api.restart_container(id, h.q("t").and_then(|t| t.parse().ok()).unwrap_or(10)).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["containers", id, "kill"]) => {
            api.kill_container(id, h.q("signal").filter(|s| !s.is_empty()).unwrap_or("KILL")).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["containers", id, "rename"]) => {
            let name = h.q("name").ok_or_else(|| Error::Invalid("rename needs a name".into()))?;
            api.rename_container(id, name).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["containers", id, "wait"]) => wait(d, h, id, rd, wr).await,
        ("POST", ["containers", id, "resize"]) => {
            if let Ok(c) = api.inspect_container(id).await {
                resize(d, &c.id, h);
            }
            Ok(Out::Empty(200))
        }
        ("POST", ["containers", id, "attach"]) => attach(d, h, id, rd, wr).await,
        ("POST", ["containers", _, "pause" | "unpause"]) => Err(Error::Unsupported("pause".into())),
        ("DELETE", ["containers", id]) => {
            if h.q_bool("v") {
                api.remove_container_volumes(id, h.q_bool("force")).await?;
            } else {
                api.remove_container(id, h.q_bool("force")).await?;
            }
            Ok(Out::Empty(204))
        }
        ("GET", ["containers", id, "logs"]) => logs(d, h, id, rd, wr).await,
        ("GET", ["containers", id, "stats"]) => stats(d, h, id, rd, wr).await,

        // ---- exec ----
        ("POST", ["containers", id, "exec"]) => {
            let spec = cv::exec_from_create(&json_body(body)?)?;
            let c = api.inspect_container(id).await?;
            if c.state != ContainerState::Running {
                return Err(Error::Conflict(format!("container {} is not running", c.id)));
            }
            let exec_id = new_id();
            let mut execs = d.execs.lock().unwrap();
            if execs.len() >= MAX_EXECS {
                execs.retain(|_, e| e.running || e.exit.is_none());
            }
            execs.insert(exec_id.clone(), ExecRec { container: c.id, spec, running: false, exit: None });
            Ok(Out::Json(201, json!({ "Id": exec_id })))
        }
        ("POST", ["exec", id, "start"]) => exec_start(d, h, id, &json_body(body)?, rd, wr).await,
        ("POST", ["exec", id, "resize"]) => {
            resize(d, id, h);
            Ok(Out::Empty(200))
        }
        ("GET", ["exec", id, "json"]) => {
            let e = d.execs.lock().unwrap().get(*id).cloned().ok_or_else(|| Error::NotFound(format!("no such exec: {id}")))?;
            Ok(Out::Json(
                200,
                json!({
                    "ID": id,
                    "Running": e.running,
                    "ExitCode": e.exit.unwrap_or(0),
                    "ProcessConfig": {
                        "entrypoint": e.spec.cmd.first(),
                        "arguments": e.spec.cmd.iter().skip(1).collect::<Vec<_>>(),
                        "tty": e.spec.tty,
                        "user": e.spec.user.clone().unwrap_or_default(),
                        "privileged": false,
                    },
                    "OpenStdin": e.spec.interactive,
                    "OpenStdout": true,
                    "OpenStderr": true,
                    "ContainerID": e.container,
                    "Pid": 0,
                    "CanRemove": false,
                    "DetachKeys": "",
                }),
            ))
        }

        // ---- volumes ----
        ("GET", ["volumes"]) => {
            let f = cv::parse_filters(h.q("filters"))?;
            let labels = f.get("label").cloned().unwrap_or_default();
            let vols: Vec<Value> = api
                .list_volumes()
                .await?
                .iter()
                .filter(|v| cv::labels_match(&labels, &v.labels))
                .filter(|v| f.get("name").is_none_or(|ns| ns.iter().any(|n| v.name.contains(n.as_str()))))
                .map(cv::volume)
                .collect();
            Ok(Out::Json(200, json!({ "Volumes": vols, "Warnings": [] })))
        }
        ("POST", ["volumes", "create"]) => {
            let b = json_body(body)?;
            let name = b.get("Name").and_then(|v| v.as_str()).filter(|n| !n.is_empty()).map(String::from).unwrap_or_else(new_id);
            let labels: std::collections::BTreeMap<String, String> = b
                .get("Labels")
                .and_then(|l| l.as_object())
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
                .unwrap_or_default();
            let v = if labels.is_empty() { api.create_volume(&name).await? } else { api.create_volume_labeled(&name, labels).await? };
            Ok(Out::Json(201, cv::volume(&v)))
        }
        ("POST", ["volumes", "prune"]) => {
            let o = cv::prune_filters(h.q("filters"), PruneOptions { volumes: true, ..Default::default() })?;
            let r = api.prune_scoped(o).await?;
            Ok(Out::Json(200, json!({ "VolumesDeleted": r.volumes, "SpaceReclaimed": r.bytes_reclaimed })))
        }
        ("GET", ["volumes", name]) => {
            let v = api.list_volumes().await?.into_iter().find(|v| v.name == *name);
            let v = v.ok_or_else(|| Error::NotFound(format!("no such volume: {name}")))?;
            Ok(Out::Json(200, cv::volume(&v)))
        }
        ("DELETE", ["volumes", name]) => {
            api.remove_volume(name, h.q_bool("force")).await?;
            Ok(Out::Empty(204))
        }

        // ---- networks (built-in bridge/host/none plus user-defined ones; the id is the name) ----
        ("GET", ["networks"]) => {
            let mut list: Vec<Value> = ["bridge", "host", "none"].iter().map(|n| cv::builtin_network(n)).collect();
            // A backend without sandbox networks still lists the built-ins.
            match api.list_networks().await {
                Ok(nets) => list.extend(nets.iter().map(cv::network)),
                Err(Error::Unsupported(_)) => {}
                Err(e) => return Err(e),
            }
            Ok(Out::Json(200, Value::Array(list)))
        }
        ("POST", ["networks", "create"]) => {
            let b = json_body(body)?;
            let cfg = cv::network_from_create(&b)?;
            let exists = cv::is_builtin_network(&cfg.name)
                || (b.get("CheckDuplicate").and_then(|v| v.as_bool()).unwrap_or(false)
                    && api.list_networks().await?.iter().any(|n| n.name == cfg.name && n.configured));
            if exists {
                return Err(Error::Conflict(format!("network with name {} already exists", cfg.name)));
            }
            let n = api.create_network(cfg).await?;
            Ok(Out::Json(201, json!({ "Id": n.name, "Warning": "" })))
        }
        ("POST", ["networks", "prune"]) => {
            let deleted = api.prune_networks().await?;
            Ok(Out::Json(200, json!({ "NetworksDeleted": deleted })))
        }
        ("GET", ["networks", name]) if cv::is_builtin_network(name) => Ok(Out::Json(200, cv::builtin_network(name))),
        ("GET", ["networks", name]) => Ok(Out::Json(200, cv::network(&api.inspect_network(name).await?))),
        ("DELETE", ["networks", name]) => {
            if cv::is_builtin_network(name) {
                return Err(Error::Conflict(format!("{name} is a pre-defined network and cannot be removed")));
            }
            api.remove_network(name, false).await?;
            Ok(Out::Empty(204))
        }
        ("POST", ["networks", name, "connect"]) => {
            api.connect_network(cv::network_connect(name, &json_body(body)?)?).await?;
            Ok(Out::Empty(200))
        }
        ("POST", ["networks", name, "disconnect"]) => {
            let b = json_body(body)?;
            let c = b.get("Container").and_then(|v| v.as_str()).ok_or_else(|| Error::Invalid("Container is required".into()))?;
            api.disconnect_network(name, c).await?;
            Ok(Out::Empty(200))
        }

        // ---- build ----
        ("POST", ["build"]) => build(d, h, rd, wr).await,
        ("POST", ["build", "prune"]) => {
            let r = api.prune_scoped(PruneOptions { build_cache: true, ..Default::default() }).await?;
            Ok(Out::Json(200, json!({ "CachesDeleted": [], "SpaceReclaimed": r.bytes_reclaimed })))
        }
        _ => not_found(),
    }
}

/// `GET /system/df`.
fn disk_usage(u: &DiskUsage) -> Value {
    let images: Vec<Value> = u
        .images
        .iter()
        .map(|i| {
            json!({
                "Id": i.id, "ParentId": "", "RepoTags": [cv::familiar(&i.name)], "RepoDigests": [],
                "Created": 0, "Size": i.size, "SharedSize": 0, "VirtualSize": i.size, "Labels": {},
                "Containers": if i.active { 1 } else { 0 },
            })
        })
        .collect();
    let containers: Vec<Value> = u
        .containers
        .iter()
        .map(|c| {
            json!({
                "Id": c.id, "Names": [format!("/{}", c.name)], "Image": "", "ImageID": "", "Command": "",
                "Created": 0, "SizeRw": c.size, "SizeRootFs": c.size, "Labels": {},
                "State": if c.active { "running" } else { "exited" }, "Status": "", "Mounts": [], "Ports": [],
            })
        })
        .collect();
    let volumes: Vec<Value> = u
        .volumes
        .iter()
        .map(|v| {
            json!({
                "Name": v.name, "Driver": "local", "Mountpoint": "", "CreatedAt": cv::ZERO_TIME, "Labels": {},
                "Scope": "local", "Options": {}, "UsageData": { "Size": v.size, "RefCount": if v.active { 1 } else { 0 } },
            })
        })
        .collect();
    json!({
        "LayersSize": u.images.iter().map(|i| i.size).sum::<u64>(),
        "Images": images,
        "Containers": containers,
        "Volumes": volumes,
        "BuildCache": [],
    })
}

/// Resolves when the client closes its side. Data it sends meanwhile is
/// dropped (Docker clients don't pipeline behind a streaming response).
async fn closed(rd: &mut Rd) {
    let mut buf = [0u8; 512];
    loop {
        match rd.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// Write one JSON line as a chunk.
async fn json_chunk(wr: &mut Wr, v: &Value) -> std::io::Result<()> {
    let mut b = serde_json::to_vec(v).unwrap_or_default();
    b.push(b'\n');
    http::send(wr, &chunk(&b)).await
}

/// Send a Resize frame to an open attach/exec stream, if there is one.
fn resize(d: &Docker, key: &str, h: &Head) {
    let num = |k: &str| h.q(k).and_then(|v| v.parse::<u16>().ok());
    if let (Some(rows), Some(cols)) = (num("h"), num("w")) {
        if let Some(tx) = d.inputs.lock().unwrap().get(key) {
            let _ = tx.send(Frame::Resize { cols, rows });
        }
    }
}

/// `POST /containers/{id}/wait?condition=not-running|next-exit|removed`.
/// Polls the container record, so it also sees `--rm` removals.
async fn wait(d: &Docker, h: &Head, id: &str, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let first = d.api.inspect_container(id).await?;
    let condition = h.q("condition").unwrap_or("not-running").to_string();
    // Docker sends the head at once; clients start the container after it.
    http::send(wr, &http::chunked_head(200, "application/json")).await?;
    let api = d.api.clone();
    let full_id = first.id.clone();
    let poll = async move {
        let mut last = first.exit_code.unwrap_or(0);
        let initial_finish = first.finished_at;
        loop {
            match api.inspect_container(&full_id).await {
                Ok(c) => {
                    last = c.exit_code.unwrap_or(last);
                    let stopped = !matches!(c.state, ContainerState::Running | ContainerState::Restarting);
                    let done = match condition.as_str() {
                        "removed" => false,
                        "next-exit" => c.state == ContainerState::Exited && c.finished_at != initial_finish,
                        _ => stopped,
                    };
                    if done {
                        return last;
                    }
                }
                Err(_) => return last,
            }
            tokio::time::sleep(POLL).await;
        }
    };
    let code = tokio::select! {
        c = poll => c,
        _ = closed(rd) => return Ok(Out::Close),
    };
    json_chunk(wr, &json!({ "StatusCode": code, "Error": null })).await?;
    http::send(wr, CHUNK_END).await?;
    Ok(Out::Written)
}

/// `GET /containers/{id}/logs`.
async fn logs(d: &Docker, h: &Head, id: &str, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let c = d.api.inspect_container(id).await?;
    let (mut want_out, mut want_err) = (h.q_bool("stdout"), h.q_bool("stderr"));
    if !want_out && !want_err {
        (want_out, want_err) = (true, true);
    }
    let secs_ms = |k: &str| h.q(k).and_then(cv::parse_unix).filter(|s| *s > 0.0).map(|s| (s * 1000.0) as i64);
    let opts = LogOptions {
        follow: h.q_bool("follow"),
        tail: h.q("tail").and_then(|t| t.parse().ok()),
        timestamps: h.q_bool("timestamps"),
        since: secs_ms("since"),
        until: secs_ms("until"),
    };
    let ts = opts.timestamps;
    let mut s = d.api.logs(&c.id, opts).await?;
    let muxed = !c.spec.tty;
    http::send(wr, &http::chunked_head(200, if muxed { mux::MUX_TYPE } else { mux::RAW_TYPE })).await?;
    let pump = async {
        while let Some(item) = s.next().await {
            let Ok(l) = item else { break };
            let (stream, want) = match l.stream {
                LogStream::Stdout => (mux::STDOUT, want_out),
                LogStream::Stderr => (mux::STDERR, want_err),
            };
            if !want {
                continue;
            }
            let mut text = if ts { format!("{} ", cv::rfc3339_ms(l.ts)) } else { String::new() };
            text.push_str(&l.line);
            text.push('\n');
            if http::send(wr, &chunk(&mux::encode(stream, text.as_bytes(), muxed))).await.is_err() {
                return false;
            }
        }
        true
    };
    let ok = tokio::select! {
        ok = pump => ok,
        _ = closed(rd) => false,
    };
    if !ok {
        return Ok(Out::Close);
    }
    http::send(wr, CHUNK_END).await?;
    Ok(Out::Written)
}

/// `GET /containers/{id}/stats`: one sample, or one per second.
async fn stats(d: &Docker, h: &Head, id: &str, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let c = d.api.inspect_container(id).await?;
    if !h.q_bool_or("stream", true) || h.q_bool("one-shot") {
        return Ok(Out::Json(200, cv::stats(&c, &d.api.stats(&c.id).await?, now_unix())));
    }
    http::send(wr, &http::chunked_head(200, "application/json")).await?;
    let pump = async {
        loop {
            let Ok(s) = d.api.stats(&c.id).await else { return };
            if json_chunk(wr, &cv::stats(&c, &s, now_unix())).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        _ = pump => {}
        _ = closed(rd) => {}
    }
    Ok(Out::Close)
}

/// `GET /events` with `since`, `until` and `type`/`event`/`container` filters.
async fn events(d: &Docker, h: &Head, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let f = cv::parse_filters(h.q("filters"))?;
    let since = h.q("since").and_then(cv::parse_unix).map(|s| s as i64);
    let until = h.q("until").and_then(cv::parse_unix).map(|s| s as i64);
    let mut s = match (since, until) {
        (None, None) => d.api.events().await?,
        (since, until) => d.api.events_since(since.unwrap_or(0), until).await?,
    };
    http::send(wr, &http::chunked_head(200, "application/json")).await?;
    let pump = async {
        while let Some(item) = s.next().await {
            let Ok(e) = item else { break };
            let (ty, action) = cv::event_type_action(e.kind);
            let pass = |k: &str, v: &str| f.get(k).is_none_or(|vs| vs.is_empty() || vs.iter().any(|x| x == v));
            let container_ok =
                f.get("container").is_none_or(|vs| vs.iter().any(|x| e.id.starts_with(x.as_str()) || *x == e.name));
            if !(pass("type", ty) && pass("event", action) && container_ok) {
                continue;
            }
            if json_chunk(wr, &cv::event(&e)).await.is_err() {
                return false;
            }
        }
        true
    };
    let ok = tokio::select! {
        ok = pump => ok,
        _ = closed(rd) => false,
    };
    if !ok {
        return Ok(Out::Close);
    }
    http::send(wr, CHUNK_END).await?;
    Ok(Out::Written)
}

/// `POST /containers/{id}/attach`. Docker clients attach before start, so a
/// created container gets the hijack head at once and is connected when it
/// starts (the start then waits for this attach, so no output is lost).
async fn attach(d: &Arc<Docker>, h: &Head, id: &str, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let c = d.api.inspect_container(id).await?;
    let tty = c.spec.tty;
    let ct = if tty { mux::RAW_TYPE } else { mux::MUX_TYPE };
    let stream = match c.state {
        ContainerState::Running | ContainerState::Restarting => {
            let s = d.api.attach(&c.id).await?;
            http::send(wr, &http::hijack_head(h.wants_upgrade(), ct)).await?;
            s
        }
        ContainerState::Created => {
            d.pending_attach.lock().unwrap().insert(c.id.clone());
            http::send(wr, &http::hijack_head(h.wants_upgrade(), ct)).await?;
            let deadline = tokio::time::Instant::now() + ATTACH_WAIT;
            loop {
                if let Ok(s) = d.api.attach(&c.id).await {
                    break s;
                }
                if tokio::time::Instant::now() > deadline {
                    d.pending_attach.lock().unwrap().remove(&c.id);
                    let _ = wr.shutdown().await;
                    return Ok(Out::Close);
                }
                tokio::time::sleep(POLL).await;
            }
        }
        _ => return Err(Error::Conflict("You cannot attach to a stopped container, start it first".into())),
    };
    let io = Io { stdin: h.q_bool("stdin"), stdout: h.q_bool_or("stdout", true), stderr: h.q_bool_or("stderr", true), tty };
    pump(d, &c.id, stream, io, rd, wr, |_| {}).await;
    Ok(Out::Close)
}

/// `POST /exec/{id}/start`, detached or hijacked.
async fn exec_start(d: &Arc<Docker>, h: &Head, id: &str, body: &Value, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    let rec = d.execs.lock().unwrap().get(id).cloned().ok_or_else(|| Error::NotFound(format!("no such exec: {id}")))?;
    if rec.running || rec.exit.is_some() {
        return Err(Error::Conflict(format!("exec {id} has already run")));
    }
    let stream = d.api.exec(&rec.container, rec.spec.clone()).await?;
    let set_running = |running: bool, exit: Option<i32>| {
        if let Some(e) = d.execs.lock().unwrap().get_mut(id) {
            e.running = running;
            e.exit = exit.or(e.exit);
        }
    };
    set_running(true, None);
    if body.get("Detach").and_then(|v| v.as_bool()).unwrap_or(false) {
        let (d2, id2) = (d.clone(), id.to_string());
        tokio::spawn(async move {
            let (mut srd, _swr) = tokio::io::split(stream);
            let mut code = None;
            while let Ok(Some(f)) = read_frame(&mut srd).await {
                if let Frame::Exit(c) = f {
                    code = Some(c);
                    break;
                }
            }
            if let Some(e) = d2.execs.lock().unwrap().get_mut(&id2) {
                e.running = false;
                e.exit = code;
            }
        });
        return Ok(Out::Empty(200));
    }
    let tty = body.get("Tty").and_then(|v| v.as_bool()).unwrap_or(rec.spec.tty);
    let ct = if tty { mux::RAW_TYPE } else { mux::MUX_TYPE };
    http::send(wr, &http::hijack_head(h.wants_upgrade(), ct)).await?;
    let io = Io { stdin: rec.spec.interactive, stdout: true, stderr: true, tty };
    let mut exit = None;
    pump(d, id, stream, io, rd, wr, |code| exit = code).await;
    set_running(false, exit);
    Ok(Out::Close)
}

/// Which streams a hijacked session carries.
#[derive(Clone, Copy)]
struct Io {
    stdin: bool,
    stdout: bool,
    stderr: bool,
    tty: bool,
}

/// Translate between the client's raw Docker stream and hullr frames until
/// the process exits or the client goes away. `on_exit` sees the exit code
/// before the client's side is closed, so a following inspect has it.
async fn pump(d: &Docker, key: &str, stream: AttachStream, io: Io, rd: &mut Rd, wr: &mut Wr, on_exit: impl FnOnce(Option<i32>)) {
    let (mut srd, mut swr) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::unbounded_channel::<Frame>();
    d.inputs.lock().unwrap().insert(key.to_string(), tx.clone());

    let to_container = async move {
        while let Some(f) = rx.recv().await {
            if write_frame(&mut swr, &f).await.is_err() {
                break;
            }
        }
    };
    let from_client = async move {
        if !io.stdin {
            return;
        }
        let mut buf = vec![0u8; 32 << 10];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Frame::CloseStdin);
                    return;
                }
                Ok(n) => {
                    if tx.send(Frame::Stdin(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
    };
    let muxed = !io.tty;
    let from_container = async {
        loop {
            let (stream, data) = match read_frame(&mut srd).await {
                Ok(Some(Frame::Stdout(b))) if io.stdout => (mux::STDOUT, b),
                Ok(Some(Frame::Stderr(b))) if io.stderr => (mux::STDERR, b),
                Ok(Some(Frame::Error(m))) => (mux::STDERR, format!("{m}\n").into_bytes()),
                Ok(Some(Frame::Exit(c))) => return Some(c),
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return None,
            };
            if http::send(wr, &mux::encode(stream, &data, muxed)).await.is_err() {
                return None;
            }
        }
    };
    let inputs = async {
        tokio::join!(to_container, from_client);
        std::future::pending::<()>().await
    };
    let code = tokio::select! {
        c = from_container => c,
        _ = inputs => None,
    };
    d.inputs.lock().unwrap().remove(key);
    on_exit(code);
    let _ = wr.shutdown().await;
}

/// Stream a long Api call's progress as JSON lines. Writes the chunked head
/// first; the caller writes the final lines and `CHUNK_END`.
async fn run_job<T, F, Fut>(wr: &mut Wr, job: F, render: impl Fn(&Progress) -> Option<Value>) -> std::io::Result<Result<T>>
where
    T: Send + 'static,
    F: FnOnce(ProgressFn) -> Fut,
    Fut: Future<Output = Result<T>> + Send + 'static,
{
    enum Msg<T> {
        P(Progress),
        Done(Result<T>),
    }
    http::send(wr, &http::chunked_head(200, "application/json")).await?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg<T>>();
    let ptx = tx.clone();
    let progress: ProgressFn = Arc::new(move |p| {
        let _ = ptx.send(Msg::P(p));
    });
    let fut = job(progress);
    tokio::spawn(async move {
        let r = fut.await;
        let _ = tx.send(Msg::Done(r));
    });
    while let Some(m) = rx.recv().await {
        match m {
            Msg::P(p) => {
                if let Some(v) = render(&p) {
                    json_chunk(wr, &v).await?;
                }
            }
            Msg::Done(r) => return Ok(r),
        }
    }
    Ok(Err(Error::Other("job ended without a result".into())))
}

/// Docker's error line inside a streamed response.
fn error_line(e: &Error) -> Value {
    json!({ "errorDetail": { "message": e.to_string() }, "error": e.to_string() })
}

/// Pull/push progress as Docker status lines.
fn status_progress(p: &Progress) -> Option<Value> {
    match p {
        Progress::Status { message } => Some(json!({ "status": message })),
        Progress::Layer { id, current, total, done } => {
            let short: String = id.trim_start_matches("sha256:").chars().take(12).collect();
            if *done {
                Some(json!({ "status": "Pull complete", "id": short, "progressDetail": {} }))
            } else {
                Some(json!({ "status": "Downloading", "id": short, "progressDetail": { "current": current, "total": total } }))
            }
        }
        Progress::Output { line, .. } => Some(json!({ "status": line })),
        Progress::Step { .. } => None,
    }
}

/// Build progress as Docker's classic builder `stream` lines.
fn build_progress(p: &Progress) -> Option<Value> {
    let text = match p {
        Progress::Step { step, total, text, cached } => {
            let mut s = format!("Step {step}/{total} : {text}\n");
            if *cached {
                s.push_str(" ---> Using cache\n");
            }
            s
        }
        Progress::Output { line, .. } => format!("{line}\n"),
        Progress::Status { message } => format!("{message}\n"),
        Progress::Layer { .. } => return None,
    };
    Some(json!({ "stream": text }))
}

/// Routes under `/images/`. Image names contain slashes, so the action is
/// taken from the end of the path rather than by segment.
async fn images_route(d: &Docker, h: &Head, rest: &str, wr: &mut Wr) -> Result<Out> {
    let api = &d.api;
    let m = h.method.as_str();
    match (m, rest) {
        ("GET", "json") => {
            let f = cv::parse_filters(h.q("filters"))?;
            let list: Vec<Value> =
                api.list_images().await?.iter().filter(|i| cv::image_matches(i, &f)).map(cv::image_summary).collect();
            return Ok(Out::Json(200, Value::Array(list)));
        }
        ("GET", "search") => {
            let term = h.q("term").ok_or_else(|| Error::Invalid("search needs a term".into()))?;
            let limit = h.q("limit").and_then(|l| l.parse().ok()).unwrap_or(25);
            let hits: Vec<Value> = api
                .search(term, limit)
                .await?
                .iter()
                .map(|r| json!({ "name": r.name, "description": r.description, "star_count": r.stars, "is_official": r.official, "is_automated": false }))
                .collect();
            return Ok(Out::Json(200, Value::Array(hits)));
        }
        ("POST", "create") => return pull(d, h, wr).await,
        ("POST", "prune") => {
            let o = cv::prune_filters(h.q("filters"), PruneOptions { images: true, ..Default::default() })?;
            let r = api.prune_scoped(o).await?;
            let deleted: Vec<Value> = r.images.iter().map(|i| json!({ "Deleted": i })).collect();
            return Ok(Out::Json(200, json!({ "ImagesDeleted": deleted, "SpaceReclaimed": r.bytes_reclaimed })));
        }
        _ => {}
    }
    if m == "DELETE" {
        let removed = api.remove_image(rest, h.q_bool("force")).await?;
        let out: Vec<Value> = removed
            .iter()
            .map(|r| if r.starts_with("sha256:") { json!({ "Deleted": r }) } else { json!({ "Untagged": cv::familiar(r) }) })
            .collect();
        return Ok(Out::Json(200, Value::Array(out)));
    }
    let (name, action) = rest.rsplit_once('/').ok_or_else(|| Error::NotFound("page not found".into()))?;
    match (m, action) {
        ("GET", "json") => Ok(Out::Json(200, cv::image_inspect(&api.inspect_image(name).await?))),
        ("GET", "history") => {
            let i = api.inspect_image(name).await?;
            Ok(Out::Json(
                200,
                json!([{ "Id": i.id, "Created": i.created, "CreatedBy": "", "Tags": i.repo_tags.iter().map(|t| cv::familiar(t)).collect::<Vec<_>>(), "Size": i.size, "Comment": "" }]),
            ))
        }
        ("POST", "tag") => {
            let repo = h.q("repo").filter(|r| !r.is_empty()).ok_or_else(|| Error::Invalid("tag needs a repo".into()))?;
            let tag = h.q("tag").filter(|t| !t.is_empty()).unwrap_or("latest");
            api.tag_image(name, &format!("{repo}:{tag}")).await?;
            Ok(Out::Empty(201))
        }
        ("POST", "push") => {
            let reference = match h.q("tag").filter(|t| !t.is_empty()) {
                Some(t) => format!("{name}:{t}"),
                None => name.to_string(),
            };
            let api = api.clone();
            let r2 = reference.clone();
            let r = run_job(wr, move |p| async move { api.push_image(&r2, p).await }, status_progress).await?;
            let line = match r {
                Ok(()) => json!({ "status": format!("Pushed {reference}") }),
                Err(e) => error_line(&e),
            };
            json_chunk(wr, &line).await?;
            http::send(wr, CHUNK_END).await?;
            Ok(Out::Written)
        }
        _ => not_found(),
    }
}

/// `POST /images/create?fromImage=&tag=&platform=` (pull).
async fn pull(d: &Docker, h: &Head, wr: &mut Wr) -> Result<Out> {
    if h.q("fromSrc").is_some() {
        return Err(Error::Unsupported("image import".into()));
    }
    let image = h.q("fromImage").filter(|i| !i.is_empty()).ok_or_else(|| Error::Invalid("fromImage is required".into()))?;
    let reference = match h.q("tag").filter(|t| !t.is_empty()) {
        Some(t) if t.contains(':') => format!("{image}@{t}"),
        Some(t) => format!("{image}:{t}"),
        None => image.to_string(),
    };
    let platform = h.q("platform").filter(|p| !p.is_empty()).map(Platform::parse).transpose()?;
    let api = d.api.clone();
    let r2 = reference.clone();
    let r = run_job(wr, move |p| async move { api.pull_image(&r2, platform, p).await }, status_progress).await?;
    let line = match r {
        Ok(i) => json!({ "status": format!("Digest: {}", i.id) }),
        Err(e) => error_line(&e),
    };
    json_chunk(wr, &line).await?;
    if line.get("error").is_none() {
        json_chunk(wr, &json!({ "status": format!("Status: Image is up to date for {}", cv::familiar(&reference)) })).await?;
    }
    http::send(wr, CHUNK_END).await?;
    Ok(Out::Written)
}

/// `POST /build`: unpack the tar context under the data root, build it, and
/// stream classic-builder output. The context is removed afterwards.
async fn build(d: &Docker, h: &Head, rd: &mut Rd, wr: &mut Wr) -> Result<Out> {
    if h.q("remote").is_some_and(|r| !r.is_empty()) {
        return Err(Error::Unsupported("remote build contexts".into()));
    }
    let info = d.api.info().await?;
    let scratch = info.data_root.join("build");
    tokio::fs::create_dir_all(&scratch).await?;
    let token: String = new_id().chars().take(16).collect();
    let tar_path = scratch.join(format!("docker-ctx-{token}.tar"));
    let dir = scratch.join(format!("docker-ctx-{token}"));
    let r = async {
        let mut f = tokio::fs::File::create(&tar_path).await?;
        http::copy_body(rd, h, &mut f, u64::MAX).await.map_err(|e| Error::Invalid(format!("build context: {e}")))?;
        f.flush().await?;
        drop(f);
        let (t, dst) = (tar_path.clone(), dir.clone());
        tokio::task::spawn_blocking(move || unpack_context(&t, &dst))
            .await
            .map_err(|e| Error::Other(format!("unpack: {e}")))??;
        build_options(h, &dir)
    }
    .await;
    let _ = tokio::fs::remove_file(&tar_path).await;
    let opts = match r {
        Ok(o) => o,
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return Err(e);
        }
    };
    let tags = opts.tags.clone();
    let api = d.api.clone();
    let r = run_job(wr, move |p| async move { api.build_image(opts, p).await }, build_progress).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    match r? {
        Ok(img) => {
            json_chunk(wr, &json!({ "aux": { "ID": img.id } })).await?;
            json_chunk(wr, &json!({ "stream": format!("Successfully built {}\n", img.short_id()) })).await?;
            for t in tags {
                json_chunk(wr, &json!({ "stream": format!("Successfully tagged {t}\n") })).await?;
            }
        }
        Err(e) => json_chunk(wr, &error_line(&e)).await?,
    }
    http::send(wr, CHUNK_END).await?;
    Ok(Out::Written)
}

/// Unpack a (possibly gzipped) tar into `dst`. `unpack` refuses entries that
/// would land outside `dst`.
fn unpack_context(tar_path: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    use std::io::Read;
    let mut f = std::fs::File::open(tar_path)?;
    let mut magic = [0u8; 2];
    let n = f.read(&mut magic)?;
    let f = std::fs::File::open(tar_path)?;
    std::fs::create_dir_all(dst)?;
    let res = if n == 2 && magic == [0x1f, 0x8b] {
        tar::Archive::new(flate2::read::GzDecoder::new(f)).unpack(dst)
    } else {
        tar::Archive::new(f).unpack(dst)
    };
    res.map_err(|e| Error::Invalid(format!("bad build context tar: {e}")))
}

/// `/build` query parameters as `BuildOptions` for the unpacked `dir`.
fn build_options(h: &Head, dir: &std::path::Path) -> Result<BuildOptions> {
    let dockerfile = h.q("dockerfile").filter(|f| !f.is_empty()).unwrap_or("Dockerfile");
    let df = normalize(&dir.join(dockerfile));
    if !df.starts_with(dir) {
        return Err(Error::Invalid(format!("dockerfile '{dockerfile}' is outside the build context")));
    }
    let map = |k: &str| -> Result<std::collections::BTreeMap<String, String>> {
        let Some(raw) = h.q(k).filter(|r| !r.is_empty()) else { return Ok(Default::default()) };
        let v: Value = serde_json::from_str(raw).map_err(|e| Error::Invalid(format!("bad {k}: {e}")))?;
        Ok(v.as_object()
            .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect())
            .unwrap_or_default())
    };
    Ok(BuildOptions {
        context: dir.to_path_buf(),
        dockerfile: Some(df),
        tags: h.q_all("t").into_iter().filter(|t| !t.is_empty()).map(String::from).collect(),
        build_args: map("buildargs")?,
        labels: map("labels")?,
        target: h.q("target").filter(|t| !t.is_empty()).map(String::from),
        platform: h.q("platform").filter(|p| !p.is_empty()).map(Platform::parse).transpose()?,
        no_cache: h.q_bool("nocache"),
        pull: h.q_bool("pull"),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(target: &str) -> Head {
        http::parse_head(&[format!("POST {target} HTTP/1.1")]).unwrap()
    }

    #[test]
    fn build_query() {
        let h = head("/build?t=a:1&t=b&dockerfile=sub/Dockerfile&buildargs=%7B%22X%22%3A%221%22%2C%22Y%22%3Anull%7D&nocache=1&target=final");
        let o = build_options(&h, std::path::Path::new("/ctx")).unwrap();
        assert_eq!(o.tags, vec!["a:1", "b"]);
        assert_eq!(o.dockerfile.unwrap(), std::path::PathBuf::from("/ctx/sub/Dockerfile"));
        assert_eq!(o.build_args.len(), 1);
        assert!(o.no_cache);
        assert_eq!(o.target.as_deref(), Some("final"));
        assert!(build_options(&head("/build?dockerfile=../../etc/passwd"), std::path::Path::new("/ctx")).is_err());
    }

    #[test]
    fn progress_lines() {
        let v = build_progress(&Progress::Step { step: 1, total: 2, text: "RUN x".into(), cached: true }).unwrap();
        assert_eq!(v["stream"], "Step 1/2 : RUN x\n ---> Using cache\n");
        let v = status_progress(&Progress::Layer { id: "sha256:abcdef0123456789".into(), current: 1, total: 2, done: false }).unwrap();
        assert_eq!(v["id"], "abcdef012345");
    }

    #[test]
    fn unpack_gzip_and_plain() {
        let t = tempfile::tempdir().unwrap();
        let mut b = tar::Builder::new(Vec::new());
        let data = b"FROM scratch\n";
        let mut hdr = tar::Header::new_gnu();
        hdr.set_size(data.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        b.append_data(&mut hdr, "Dockerfile", &data[..]).unwrap();
        let raw = b.into_inner().unwrap();
        let plain = t.path().join("p.tar");
        std::fs::write(&plain, &raw).unwrap();
        unpack_context(&plain, &t.path().join("p")).unwrap();
        assert_eq!(std::fs::read(t.path().join("p/Dockerfile")).unwrap(), data);

        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &raw).unwrap();
        let gzp = t.path().join("g.tar.gz");
        std::fs::write(&gzp, gz.finish().unwrap()).unwrap();
        unpack_context(&gzp, &t.path().join("g")).unwrap();
        assert!(t.path().join("g/Dockerfile").exists());
    }
}
