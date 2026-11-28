//! Docker Engine API over the hullr socket, against a fake Api. Requests are
//! written as raw HTTP so the wire format itself is under test.

use futures::StreamExt;
use hullr_api::docker::mux;
use hullr_api::{serve_listener, Client};
use hullr_core::api::*;
use hullr_core::stream::{read_frame, write_frame, Frame};
use hullr_core::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[derive(Default)]
struct Fake {
    root: std::path::PathBuf,
    containers: Mutex<HashMap<String, ContainerInfo>>,
    /// `wait_for_attach` of each start call.
    starts: Mutex<Vec<bool>>,
    /// Dockerfile text seen by the last build.
    built: Mutex<Option<String>>,
}

fn uns<T>() -> Result<T> {
    Err(Error::Unsupported("fake".into()))
}

impl Fake {
    fn get(&self, id: &str) -> Result<ContainerInfo> {
        let m = self.containers.lock().unwrap();
        m.values()
            .find(|c| c.id == id || c.name == id || c.id.starts_with(id))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("no such container: {id}")))
    }
}

/// Server side of a fake stream: runs `f` on the other end of a duplex.
fn duplex<F, Fut>(f: F) -> AttachStream
where
    F: FnOnce(tokio::io::DuplexStream) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (a, b) = tokio::io::duplex(4096);
    tokio::spawn(f(b));
    Box::new(a)
}

#[async_trait::async_trait]
impl Api for Fake {
    async fn info(&self) -> Result<SystemInfo> {
        Ok(SystemInfo {
            version: "0.1.0".into(),
            os: "linux".into(),
            host_platform: Platform::new("linux", "amd64", None),
            mode: "daemon".into(),
            data_root: self.root.clone(),
            rootless: true,
            emulated_platforms: vec![],
            containers: self.containers.lock().unwrap().len(),
            running: 0,
            images: 0,
            warnings: vec![],
        })
    }
    async fn list_containers(&self, _all: bool) -> Result<Vec<ContainerInfo>> {
        Ok(self.containers.lock().unwrap().values().cloned().collect())
    }
    async fn inspect_container(&self, id: &str) -> Result<ContainerInfo> {
        self.get(id)
    }
    async fn create_container(&self, spec: ContainerSpec, _: ProgressFn) -> Result<String> {
        let id = format!("{:0<64}", spec.name.clone().unwrap_or_else(|| "c".into()));
        let c = ContainerInfo {
            id: id.clone(),
            name: spec.name.clone().unwrap_or_else(|| "c".into()),
            image: spec.image.clone(),
            image_id: "sha256:img".into(),
            command: spec.cmd.clone().unwrap_or_default(),
            created: 0,
            state: ContainerState::Created,
            exit_code: None,
            pid: None,
            started_at: None,
            finished_at: None,
            health: None,
            platform: Platform::new("linux", "amd64", None),
            spec,
        };
        self.containers.lock().unwrap().insert(id.clone(), c);
        Ok(id)
    }
    async fn start_container(&self, id: &str, wait_for_attach: bool) -> Result<()> {
        self.starts.lock().unwrap().push(wait_for_attach);
        let mut m = self.containers.lock().unwrap();
        let c = m.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        c.state = ContainerState::Running;
        c.started_at = Some(1);
        Ok(())
    }
    async fn stop_container(&self, id: &str, _: u32) -> Result<()> {
        let mut m = self.containers.lock().unwrap();
        let c = m.values_mut().find(|c| c.id == id || c.name == id).ok_or_else(|| Error::NotFound(id.into()))?;
        c.state = ContainerState::Exited;
        c.exit_code = Some(137);
        c.finished_at = Some(2);
        Ok(())
    }
    async fn kill_container(&self, _: &str, _: &str) -> Result<()> { uns() }
    async fn restart_container(&self, _: &str, _: u32) -> Result<()> { uns() }
    async fn remove_container(&self, id: &str, _: bool) -> Result<()> {
        let full = self.get(id)?.id;
        self.containers.lock().unwrap().remove(&full);
        Ok(())
    }
    async fn wait_container(&self, _: &str) -> Result<i32> { uns() }
    async fn logs(&self, _: &str, _: LogOptions) -> Result<LogLineStream> {
        let lines = vec![
            Ok(LogLine { ts: 0, stream: LogStream::Stdout, line: "out".into() }),
            Ok(LogLine { ts: 0, stream: LogStream::Stderr, line: "err".into() }),
        ];
        Ok(futures::stream::iter(lines).boxed())
    }
    async fn stats(&self, _: &str) -> Result<Stats> {
        Ok(Stats { cpu_percent: 25.0, memory_bytes: 100, pids: 3, ..Default::default() })
    }
    async fn attach(&self, id: &str) -> Result<AttachStream> {
        if self.get(id)?.state != ContainerState::Running {
            return Err(Error::Conflict("not running".into()));
        }
        Ok(duplex(|mut b| async move {
            write_frame(&mut b, &Frame::Stdout(b"hello\n".to_vec())).await.unwrap();
            write_frame(&mut b, &Frame::Exit(0)).await.unwrap();
        }))
    }
    async fn exec(&self, _: &str, _: ExecSpec) -> Result<AttachStream> {
        // Echo: Stdin -> Stdout, CloseStdin -> Exit(5).
        Ok(duplex(|mut b| async move {
            while let Ok(Some(f)) = read_frame(&mut b).await {
                match f {
                    Frame::Stdin(d) => write_frame(&mut b, &Frame::Stdout(d)).await.unwrap(),
                    Frame::CloseStdin => {
                        write_frame(&mut b, &Frame::Exit(5)).await.unwrap();
                        break;
                    }
                    _ => {}
                }
            }
        }))
    }
    async fn list_images(&self) -> Result<Vec<ImageInfo>> { Ok(vec![image()]) }
    async fn inspect_image(&self, r: &str) -> Result<ImageInfo> {
        if r == "docker.io/library/alpine:3" { Ok(image()) } else { Err(Error::NotFound(r.into())) }
    }
    async fn pull_image(&self, r: &str, _: Option<Platform>, p: ProgressFn) -> Result<ImageInfo> {
        p(Progress::Status { message: format!("pulling {r}") });
        p(Progress::Layer { id: "sha256:aaaaaaaaaaaaaaaa".into(), current: 1, total: 2, done: false });
        Ok(image())
    }
    async fn push_image(&self, _: &str, _: ProgressFn) -> Result<()> { uns() }
    async fn tag_image(&self, _: &str, _: &str) -> Result<()> { Ok(()) }
    async fn remove_image(&self, _: &str, _: bool) -> Result<Vec<String>> {
        Ok(vec!["docker.io/library/alpine:3".into(), "sha256:img".into()])
    }
    async fn build_image(&self, o: BuildOptions, p: ProgressFn) -> Result<ImageInfo> {
        let df = std::fs::read_to_string(o.dockerfile.unwrap())?;
        *self.built.lock().unwrap() = Some(df);
        p(Progress::Step { step: 1, total: 1, text: "FROM scratch".into(), cached: false });
        Ok(image())
    }
    async fn login(&self, _: &str, _: &str, _: &str) -> Result<()> { Ok(()) }
    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> {
        Ok(vec![VolumeInfo { name: "data".into(), path: "/v/data".into(), created: 0, labels: Default::default() }])
    }
    async fn create_volume(&self, name: &str) -> Result<VolumeInfo> {
        Ok(VolumeInfo { name: name.into(), path: "/v".into(), created: 0, labels: Default::default() })
    }
    async fn remove_volume(&self, _: &str, _: bool) -> Result<()> { Ok(()) }
    async fn compose_up(&self, _: ComposeOptions, _: ProgressFn) -> Result<ComposeStatus> { uns() }
    async fn compose_down(&self, _: ComposeOptions, _: ProgressFn) -> Result<()> { uns() }
    async fn compose_ps(&self, _: ComposeOptions) -> Result<ComposeStatus> { uns() }
    async fn compose_list(&self) -> Result<Vec<ComposeStatus>> { uns() }
    async fn prune(&self, _: bool, _: bool) -> Result<PruneReport> { uns() }
    async fn events(&self) -> Result<EventStream> {
        let e = Event { ts: 5, kind: EventKind::ContainerStarted, id: "abc".into(), name: "web".into() };
        Ok(futures::stream::iter([Ok(e)]).boxed())
    }
}

fn image() -> ImageInfo {
    ImageInfo {
        id: "sha256:img".into(),
        repo_tags: vec!["docker.io/library/alpine:3".into()],
        size: 10,
        created: 0,
        platform: Platform::new("linux", "amd64", None),
        config: Default::default(),
    }
}

async fn setup() -> (tempfile::TempDir, std::path::PathBuf, Arc<Fake>) {
    let t = tempfile::tempdir().unwrap();
    let sock = t.path().join("s.sock");
    let fake = Arc::new(Fake { root: t.path().join("root"), ..Default::default() });
    let l = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(serve_listener(fake.clone(), l));
    (t, sock, fake)
}

struct Resp {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    /// Each line of a JSON-lines body.
    fn lines(&self) -> Vec<serde_json::Value> {
        String::from_utf8_lossy(&self.body).lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

/// Split a full response into status, headers and a de-chunked body.
fn parse(raw: &[u8]) -> Resp {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("no header end");
    let headers = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = headers[9..12].parse().unwrap();
    let mut body = raw[split + 4..].to_vec();
    if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut out = Vec::new();
        let mut b = &body[..];
        loop {
            let nl = b.windows(2).position(|w| w == b"\r\n").unwrap();
            let n = usize::from_str_radix(std::str::from_utf8(&b[..nl]).unwrap(), 16).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&b[nl + 2..nl + 2 + n]);
            b = &b[nl + 4 + n..];
        }
        body = out;
    }
    Resp { status, headers, body }
}

/// One request on its own connection (`Connection: close`), read to EOF.
async fn req(sock: &std::path::Path, method: &str, path: &str, body: &[u8]) -> Resp {
    let mut c = UnixStream::connect(sock).await.unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    c.write_all(head.as_bytes()).await.unwrap();
    c.write_all(body).await.unwrap();
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).await.unwrap();
    parse(&raw)
}

/// Read a hijacked response: header, then the raw stream until EOF.
async fn hijack(c: &mut UnixStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (String::from_utf8_lossy(&raw[..split]).into_owned(), raw[split + 4..].to_vec())
}

#[tokio::test]
async fn ping_and_native_protocol_share_the_socket() {
    let (_t, sock, _) = setup().await;
    let r = req(&sock, "GET", "/_ping", b"").await;
    assert_eq!((r.status, r.body.as_slice()), (200, &b"OK"[..]));
    assert!(r.headers.contains("Api-Version: 1.43"));
    assert!(r.headers.contains("Builder-Version: 1"));
    let r = req(&sock, "HEAD", "/v1.41/_ping", b"").await;
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
    assert!(Client::new(&sock).ping().await, "hullr JSON protocol still works");
    let v = req(&sock, "GET", "/version", b"").await.json();
    assert_eq!(v["ApiVersion"], "1.43");
    assert_eq!(req(&sock, "GET", "/info", b"").await.json()["Driver"], "hullr");
}

#[tokio::test]
async fn keep_alive_serves_several_requests() {
    let (_t, sock, _) = setup().await;
    let mut c = UnixStream::connect(&sock).await.unwrap();
    c.write_all(b"GET /_ping HTTP/1.1\r\nHost: d\r\n\r\nGET /v1.43/_ping HTTP/1.1\r\nHost: d\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&raw).matches("HTTP/1.1 200 OK").count(), 2);
}

#[tokio::test]
async fn errors_and_unknown_routes() {
    let (_t, sock, _) = setup().await;
    let r = req(&sock, "GET", "/containers/nope/json", b"").await;
    assert_eq!(r.status, 404);
    assert!(r.json()["message"].as_str().unwrap().contains("nope"));
    assert_eq!(req(&sock, "GET", "/swarm", b"").await.status, 404);
    assert_eq!(req(&sock, "POST", "/containers/create", b"{}").await.status, 400);
    assert_eq!(req(&sock, "POST", "/containers/create", b"not json").await.status, 400);
}

#[tokio::test]
async fn container_lifecycle() {
    let (_t, sock, fake) = setup().await;
    let body = br#"{"Image":"alpine","Cmd":["echo","hi"],"Labels":{"app":"x"},"HostConfig":{"PortBindings":{"80/tcp":[{"HostPort":"8080"}]}}}"#;
    let r = req(&sock, "POST", "/v1.43/containers/create?name=web", body).await;
    assert_eq!(r.status, 201);
    let id = r.json()["Id"].as_str().unwrap().to_string();

    let list = req(&sock, "GET", "/containers/json?all=1&filters=%7B%22label%22%3A%5B%22app%3Dx%22%5D%7D", b"").await.json();
    assert_eq!(list[0]["Names"][0], "/web");
    assert_eq!(list[0]["Ports"][0]["PublicPort"], 8080);
    let none = req(&sock, "GET", "/containers/json?all=1&filters=%7B%22label%22%3A%5B%22app%3Dy%22%5D%7D", b"").await.json();
    assert_eq!(none.as_array().unwrap().len(), 0);

    assert_eq!(req(&sock, "POST", "/containers/web/start", b"").await.status, 204);
    assert_eq!(req(&sock, "POST", "/containers/web/start", b"").await.status, 304);
    assert_eq!(fake.starts.lock().unwrap().as_slice(), &[false]);
    let i = req(&sock, "GET", "/containers/web/json", b"").await.json();
    assert_eq!(i["State"]["Running"], true);
    assert_eq!(i["Id"], id);

    // wait returns once the container stops.
    let s2 = sock.clone();
    let waiter = tokio::spawn(async move { req(&s2, "POST", "/containers/web/wait?condition=not-running", b"").await });
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(req(&sock, "POST", "/containers/web/stop?t=1", b"").await.status, 204);
    let w = waiter.await.unwrap();
    assert_eq!(w.json()["StatusCode"], 137);

    assert_eq!(req(&sock, "DELETE", "/containers/web?force=1", b"").await.status, 204);
    assert_eq!(req(&sock, "GET", "/containers/web/json", b"").await.status, 404);
}

#[tokio::test]
async fn logs_are_multiplexed() {
    let (_t, sock, _) = setup().await;
    req(&sock, "POST", "/containers/create?name=l", br#"{"Image":"alpine"}"#).await;
    let r = req(&sock, "GET", "/containers/l/logs?stdout=1&stderr=1", b"").await;
    assert_eq!(r.status, 200);
    assert!(r.headers.contains(mux::MUX_TYPE));
    assert_eq!(mux::decode(&r.body), vec![(1, b"out\n".to_vec()), (2, b"err\n".to_vec())]);
    let r = req(&sock, "GET", "/containers/l/logs?stderr=1", b"").await;
    assert_eq!(mux::decode(&r.body), vec![(2, b"err\n".to_vec())]);
}

#[tokio::test]
async fn attach_before_start_waits_for_the_container() {
    let (_t, sock, fake) = setup().await;
    req(&sock, "POST", "/containers/create?name=a", br#"{"Image":"alpine"}"#).await;
    let mut c = UnixStream::connect(&sock).await.unwrap();
    c.write_all(b"POST /containers/a/attach?stream=1&stdout=1&stderr=1 HTTP/1.1\r\nHost: d\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
        .await
        .unwrap();
    // The hijack head comes before the container starts, as Docker clients expect.
    let mut head = vec![0u8; 12];
    c.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.1 101");
    assert_eq!(req(&sock, "POST", "/containers/a/start", b"").await.status, 204);
    let (_, out) = hijack(&mut c).await;
    assert!(out.ends_with(&mux::encode(1, b"hello\n", true)));
    assert_eq!(fake.starts.lock().unwrap().as_slice(), &[true], "start waited for the attach");
}

#[tokio::test]
async fn exec_create_start_inspect() {
    let (_t, sock, _) = setup().await;
    req(&sock, "POST", "/containers/create?name=e", br#"{"Image":"alpine"}"#).await;
    let r = req(&sock, "POST", "/containers/e/exec", br#"{"Cmd":["cat"]}"#).await;
    assert_eq!(r.status, 409, "container is not running");
    req(&sock, "POST", "/containers/e/start", b"").await;
    let r = req(&sock, "POST", "/containers/e/exec", br#"{"Cmd":["cat"],"AttachStdin":true,"AttachStdout":true}"#).await;
    assert_eq!(r.status, 201);
    let exec_id = r.json()["Id"].as_str().unwrap().to_string();

    let mut c = UnixStream::connect(&sock).await.unwrap();
    let body = br#"{"Detach":false,"Tty":false}"#;
    let head = format!(
        "POST /exec/{exec_id}/start HTTP/1.1\r\nHost: d\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    c.write_all(head.as_bytes()).await.unwrap();
    c.write_all(body).await.unwrap();
    c.write_all(b"ping").await.unwrap();
    c.shutdown().await.unwrap();
    let (h, out) = hijack(&mut c).await;
    assert!(h.starts_with("HTTP/1.1 101 UPGRADED"));
    assert_eq!(mux::decode(&out), vec![(1, b"ping".to_vec())]);

    let i = req(&sock, "GET", &format!("/exec/{exec_id}/json"), b"").await.json();
    assert_eq!((i["Running"].as_bool(), i["ExitCode"].as_i64()), (Some(false), Some(5)));
    assert_eq!(req(&sock, "GET", "/exec/nope/json", b"").await.status, 404);
}

#[tokio::test]
async fn images_pull_tag_remove() {
    let (_t, sock, _) = setup().await;
    let list = req(&sock, "GET", "/images/json", b"").await.json();
    assert_eq!(list[0]["RepoTags"][0], "alpine:3");
    let i = req(&sock, "GET", "/images/docker.io/library/alpine:3/json", b"").await.json();
    assert_eq!(i["Id"], "sha256:img");

    let r = req(&sock, "POST", "/images/create?fromImage=alpine&tag=3", b"").await;
    assert_eq!(r.status, 200);
    let lines = r.lines();
    assert_eq!(lines[0]["status"], "pulling alpine:3");
    assert_eq!(lines[1]["progressDetail"]["total"], 2);
    assert!(lines.iter().all(|l| l.get("error").is_none()));

    assert_eq!(req(&sock, "POST", "/images/alpine:3/tag?repo=me/alpine&tag=x", b"").await.status, 201);
    let del = req(&sock, "DELETE", "/images/alpine:3", b"").await.json();
    assert_eq!(del[0]["Untagged"], "alpine:3");
    assert_eq!(del[1]["Deleted"], "sha256:img");

    // A failing push reports its error inside the stream.
    let r = req(&sock, "POST", "/images/alpine/push?tag=3", b"").await;
    assert!(r.lines().last().unwrap()["error"].as_str().unwrap().contains("fake"));
}

#[tokio::test]
async fn build_from_chunked_tar() {
    let (_t, sock, fake) = setup().await;
    let mut b = tar::Builder::new(Vec::new());
    let data = b"FROM scratch\n";
    let mut hdr = tar::Header::new_gnu();
    hdr.set_size(data.len() as u64);
    hdr.set_mode(0o644);
    hdr.set_cksum();
    b.append_data(&mut hdr, "Dockerfile", &data[..]).unwrap();
    let tar = b.into_inner().unwrap();

    let mut c = UnixStream::connect(&sock).await.unwrap();
    c.write_all(b"POST /v1.43/build?t=me/app:1 HTTP/1.1\r\nHost: d\r\nConnection: close\r\nContent-Type: application/x-tar\r\nTransfer-Encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    for part in tar.chunks(700) {
        c.write_all(format!("{:x}\r\n", part.len()).as_bytes()).await.unwrap();
        c.write_all(part).await.unwrap();
        c.write_all(b"\r\n").await.unwrap();
    }
    c.write_all(b"0\r\n\r\n").await.unwrap();
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).await.unwrap();
    let r = parse(&raw);
    let lines = r.lines();
    assert_eq!(lines[0]["stream"], "Step 1/1 : FROM scratch\n");
    assert!(lines.iter().any(|l| l["aux"]["ID"] == "sha256:img"));
    assert!(lines.iter().any(|l| l["stream"] == "Successfully tagged me/app:1\n"));
    assert_eq!(fake.built.lock().unwrap().as_deref(), Some("FROM scratch\n"));
    // The unpacked context is cleaned up.
    let left: Vec<_> = std::fs::read_dir(fake.root.join("build")).unwrap().collect();
    assert!(left.is_empty());
}

#[tokio::test]
async fn volumes_events_stats() {
    let (_t, sock, _) = setup().await;
    let v = req(&sock, "GET", "/volumes", b"").await.json();
    assert_eq!(v["Volumes"][0]["Name"], "data");
    assert_eq!(req(&sock, "GET", "/volumes/data", b"").await.json()["Mountpoint"], "/v/data");
    assert_eq!(req(&sock, "POST", "/volumes/create", br#"{"Name":"n"}"#).await.status, 201);
    assert_eq!(req(&sock, "DELETE", "/volumes/n", b"").await.status, 204);

    let ev = req(&sock, "GET", "/events", b"").await.lines();
    assert_eq!(ev[0]["Action"], "start");
    let ev = req(&sock, "GET", "/events?filters=%7B%22type%22%3A%5B%22image%22%5D%7D", b"").await.lines();
    assert!(ev.is_empty());

    req(&sock, "POST", "/containers/create?name=s", br#"{"Image":"alpine"}"#).await;
    let s = req(&sock, "GET", "/containers/s/stats?stream=false", b"").await.json();
    assert_eq!(s["pids_stats"]["current"], 3);
    assert_eq!(req(&sock, "GET", "/networks", b"").await.json().as_array().unwrap().len(), 3);
}
