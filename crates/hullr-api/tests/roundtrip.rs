//! Client <-> server round trips against a fake Api.

use futures::StreamExt;
use hullr_api::{serve_listener, Client};
use hullr_core::api::*;
use hullr_core::stream::{read_frame, write_frame, Frame};
use hullr_core::*;
use std::sync::Arc;

struct Fake;

fn uns<T>() -> Result<T> {
    Err(Error::Unsupported("fake".into()))
}

#[async_trait::async_trait]
impl Api for Fake {
    async fn info(&self) -> Result<SystemInfo> {
        uns()
    }
    async fn list_containers(&self, all: bool) -> Result<Vec<ContainerInfo>> {
        if all { Ok(vec![]) } else { Err(Error::NotFound("only all".into())) }
    }
    async fn inspect_container(&self, _: &str) -> Result<ContainerInfo> { uns() }
    async fn create_container(&self, spec: ContainerSpec, progress: ProgressFn) -> Result<String> {
        progress(Progress::Status { message: "pulling".into() });
        Ok(format!("id-{}", spec.image))
    }
    async fn start_container(&self, _: &str, _: bool) -> Result<()> { Ok(()) }
    async fn stop_container(&self, _: &str, _: u32) -> Result<()> { uns() }
    async fn kill_container(&self, _: &str, _: &str) -> Result<()> { uns() }
    async fn restart_container(&self, _: &str, _: u32) -> Result<()> { uns() }
    async fn remove_container(&self, _: &str, _: bool) -> Result<()> { uns() }
    async fn rename_container(&self, id: &str, name: &str) -> Result<()> {
        if (id, name) == ("a", "b") { Ok(()) } else { uns() }
    }
    async fn remove_container_volumes(&self, id: &str, force: bool) -> Result<()> {
        if (id, force) == ("a", true) { Ok(()) } else { uns() }
    }
    async fn logout(&self, r: &str) -> Result<bool> { Ok(r == "ghcr.io") }
    async fn search(&self, term: &str, limit: u32) -> Result<Vec<SearchResult>> {
        Ok(vec![SearchResult { name: term.into(), stars: limit.into(), ..Default::default() }])
    }
    async fn create_volume_labeled(&self, name: &str, labels: std::collections::BTreeMap<String, String>) -> Result<VolumeInfo> {
        Ok(VolumeInfo { name: name.into(), path: "/v".into(), created: 0, labels })
    }
    async fn list_networks(&self) -> Result<Vec<NetworkInfo>> {
        let rec = DnsRecord { name: "db".into(), ip: "10.90.0.2".into(), container: "app-db-1".into(), kind: DnsRecordKind::Alias };
        Ok(vec![NetworkInfo {
            name: "shared-net".into(),
            subnet: "10.90.0.0/16".into(),
            running: true,
            gateway: "10.90.0.1".into(),
            dns: true,
            records: vec![rec],
            stats: Some(DnsStats { answered: 3, forwarded: 2, failed: 1 }),
            ..Default::default()
        }])
    }
    async fn create_network(&self, cfg: NetworkConfig) -> Result<NetworkInfo> {
        Ok(NetworkInfo { name: cfg.name, internal: cfg.internal, configured: true, ..Default::default() })
    }
    async fn remove_network(&self, name: &str, force: bool) -> Result<()> {
        if (name, force) == ("n", true) { Ok(()) } else { Err(Error::Conflict("busy".into())) }
    }
    async fn prune_networks(&self) -> Result<Vec<String>> { Ok(vec!["idle".into()]) }
    async fn connect_network(&self, req: NetworkConnect) -> Result<()> {
        if req.aliases == ["api"] && req.ip.as_deref() == Some("10.90.0.9") { Ok(()) } else { uns() }
    }
    async fn disconnect_network(&self, network: &str, container: &str) -> Result<()> {
        if (network, container) == ("n", "web") { Ok(()) } else { uns() }
    }
    async fn network_defaults(&self) -> Result<NetworkDefaults> { Ok(NetworkDefaults::default()) }
    async fn set_network_defaults(&self, d: NetworkDefaults) -> Result<NetworkDefaults> { Ok(d) }
    async fn inspect_network(&self, name: &str) -> Result<NetworkInfo> {
        if name == "shared-net" { Ok(NetworkInfo { name: name.into(), ..Default::default() }) } else { Err(Error::NotFound(format!("no such network: {name}"))) }
    }
    async fn prune_scoped(&self, o: PruneOptions) -> Result<PruneReport> {
        Ok(PruneReport { containers: o.labels.into_iter().map(|l| l.0).collect(), ..Default::default() })
    }
    async fn disk_usage(&self) -> Result<DiskUsage> { Ok(DiskUsage { build_cache: 9, ..Default::default() }) }
    async fn events_since(&self, since: i64, until: Option<i64>) -> Result<EventStream> {
        let e = Event { ts: since + until.unwrap_or(0), kind: EventKind::ImagePulled, id: "i".into(), name: "n".into() };
        Ok(futures::stream::iter([Ok(e)]).boxed())
    }
    async fn wait_container(&self, _: &str) -> Result<i32> { Ok(3) }
    async fn logs(&self, id: &str, _: LogOptions) -> Result<LogLineStream> {
        if id == "missing" {
            return Err(Error::NotFound("no such container".into()));
        }
        let lines = (0..3).map(|i| Ok(LogLine { ts: i, stream: LogStream::Stdout, line: format!("l{i}") }));
        Ok(futures::stream::iter(lines).boxed())
    }
    async fn stats(&self, _: &str) -> Result<Stats> { uns() }
    async fn attach(&self, _: &str) -> Result<AttachStream> {
        // Echo server: Stdin -> Stdout, CloseStdin -> Exit(7).
        let (a, mut b) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            while let Ok(Some(f)) = read_frame(&mut b).await {
                match f {
                    Frame::Stdin(d) => write_frame(&mut b, &Frame::Stdout(d)).await.unwrap(),
                    Frame::CloseStdin => {
                        write_frame(&mut b, &Frame::Exit(7)).await.unwrap();
                        break;
                    }
                    _ => {}
                }
            }
        });
        Ok(Box::new(a))
    }
    async fn exec(&self, _: &str, _: ExecSpec) -> Result<AttachStream> { uns() }
    async fn list_images(&self) -> Result<Vec<ImageInfo>> { Ok(vec![]) }
    async fn inspect_image(&self, _: &str) -> Result<ImageInfo> { uns() }
    async fn pull_image(&self, _: &str, _: Option<Platform>, _: ProgressFn) -> Result<ImageInfo> { uns() }
    async fn push_image(&self, _: &str, _: ProgressFn) -> Result<()> { uns() }
    async fn tag_image(&self, _: &str, _: &str) -> Result<()> { uns() }
    async fn remove_image(&self, _: &str, _: bool) -> Result<Vec<String>> { uns() }
    async fn build_image(&self, _: BuildOptions, _: ProgressFn) -> Result<ImageInfo> { uns() }
    async fn build_ssh(&self, session: &str) -> Result<AttachStream> {
        let (a, mut b) = tokio::io::duplex(64);
        let line = format!("{session}\n");
        tokio::spawn(async move { tokio::io::AsyncWriteExt::write_all(&mut b, line.as_bytes()).await });
        Ok(Box::new(a))
    }
    async fn login(&self, _: &str, _: &str, _: &str) -> Result<()> { uns() }
    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> { uns() }
    async fn create_volume(&self, _: &str) -> Result<VolumeInfo> { uns() }
    async fn remove_volume(&self, _: &str, _: bool) -> Result<()> { uns() }
    async fn compose_up(&self, _: ComposeOptions, _: ProgressFn) -> Result<ComposeStatus> { uns() }
    async fn compose_down(&self, _: ComposeOptions, _: ProgressFn) -> Result<()> { uns() }
    async fn compose_ps(&self, _: ComposeOptions) -> Result<ComposeStatus> { uns() }
    async fn compose_list(&self) -> Result<Vec<ComposeStatus>> { uns() }
    async fn prune(&self, _: bool, _: bool) -> Result<PruneReport> { uns() }
    async fn events(&self) -> Result<EventStream> { uns() }
}

async fn setup() -> (tempfile::TempDir, Client) {
    let t = tempfile::tempdir().unwrap();
    let sock = t.path().join("s.sock");
    let l = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(serve_listener(Arc::new(Fake), l));
    (t, Client::new(sock))
}

#[tokio::test]
async fn calls_progress_and_errors() {
    let (_t, c) = setup().await;
    assert!(c.ping().await);
    assert_eq!(c.list_containers(true).await.unwrap().len(), 0);
    assert!(matches!(c.list_containers(false).await, Err(Error::NotFound(_))));
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    let s2 = seen.clone();
    let id = c
        .create_container(
            ContainerSpec { image: "alpine".into(), ..Default::default() },
            Arc::new(move |p| s2.lock().unwrap().push(p)),
        )
        .await
        .unwrap();
    assert_eq!(id, "id-alpine");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(c.wait_container("x").await.unwrap(), 3);
    assert!(matches!(c.info().await, Err(Error::Unsupported(_))));
}

#[tokio::test]
async fn docker_parity_calls() {
    let (_d, c) = setup().await;
    assert_eq!(c.api_version().await, API_VERSION);
    c.rename_container("a", "b").await.unwrap();
    c.remove_container_volumes("a", true).await.unwrap();
    assert!(c.logout("ghcr.io").await.unwrap() && !c.logout("docker.io").await.unwrap());
    let hits = c.search("redis", 7).await.unwrap();
    assert_eq!((hits[0].name.as_str(), hits[0].stars), ("redis", 7));
    let labels: std::collections::BTreeMap<_, _> = [("k".to_string(), "v".to_string())].into();
    assert_eq!(c.create_volume_labeled("data", labels.clone()).await.unwrap().labels, labels);
    let o = PruneOptions { labels: vec![("keep".into(), None)], ..Default::default() };
    assert_eq!(c.prune_scoped(o).await.unwrap().containers, ["keep"]);
    assert_eq!(c.disk_usage().await.unwrap().build_cache, 9);
    let got: Vec<i64> = c.events_since(5, Some(2)).await.unwrap().map(|e| e.unwrap().ts).collect().await;
    assert_eq!(got, [7]);
    let nets = c.list_networks().await.unwrap();
    assert_eq!((nets[0].name.as_str(), nets[0].subnet.as_str(), nets[0].running), ("shared-net", "10.90.0.0/16", true));
    assert_eq!(c.inspect_network("shared-net").await.unwrap().name, "shared-net");
    assert!(matches!(c.inspect_network("nope").await, Err(Error::NotFound(_))));
    assert_eq!((nets[0].gateway.as_str(), nets[0].dns), ("10.90.0.1", true));
    assert_eq!(nets[0].records[0].kind, DnsRecordKind::Alias);
    assert_eq!(nets[0].stats, Some(DnsStats { answered: 3, forwarded: 2, failed: 1 }));
    let made = c.create_network(NetworkConfig { name: "n".into(), internal: true, ..Default::default() }).await.unwrap();
    assert!(made.internal && made.configured);
    c.remove_network("n", true).await.unwrap();
    assert!(matches!(c.remove_network("n", false).await, Err(Error::Conflict(_))));
    assert_eq!(c.prune_networks().await.unwrap(), ["idle"]);
    let req = NetworkConnect { network: "n".into(), container: "web".into(), aliases: vec!["api".into()], ip: Some("10.90.0.9".into()) };
    c.connect_network(req).await.unwrap();
    c.disconnect_network("n", "web").await.unwrap();
    assert!(c.network_defaults().await.unwrap().embedded_dns);
    let d = NetworkDefaults { dns_upstreams: vec!["9.9.9.9".into()], embedded_dns: false, ..Default::default() };
    assert_eq!(c.set_network_defaults(d.clone()).await.unwrap(), d);
}

/// A NetworkInfo from an older server (no DNS fields) still parses.
#[test]
fn old_network_info_parses() {
    let n: NetworkInfo = serde_json::from_str(r#"{"name":"a","subnet":"","running":false,"containers":[{"id":"i","name":"n","ip":null,"running":true}]}"#).unwrap();
    assert_eq!((n.name.as_str(), n.dns, n.records.len(), n.containers[0].aliases.len()), ("a", false, 0, 0));
}

#[tokio::test]
async fn streams() {
    let (_t, c) = setup().await;
    let lines: Vec<String> = c.logs("x", Default::default()).await.unwrap().map(|l| l.unwrap().line).collect().await;
    assert_eq!(lines, vec!["l0", "l1", "l2"]);
    assert!(matches!(c.logs("missing", Default::default()).await, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn attach_upgrade() {
    let (_t, c) = setup().await;
    let mut s = c.attach("x").await.unwrap();
    write_frame(&mut s, &Frame::Stdin(b"hello".to_vec())).await.unwrap();
    assert_eq!(read_frame(&mut s).await.unwrap(), Some(Frame::Stdout(b"hello".to_vec())));
    write_frame(&mut s, &Frame::CloseStdin).await.unwrap();
    assert_eq!(read_frame(&mut s).await.unwrap(), Some(Frame::Exit(7)));
}

#[tokio::test]
async fn build_ssh_upgrade() {
    let (_t, c) = setup().await;
    let mut s = c.build_ssh("sess").await.unwrap();
    let mut got = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut s, &mut got).await.unwrap();
    assert_eq!(got, "sess\n");
}

#[test]
fn listen_parse() {
    use hullr_api::Listen;
    assert_eq!("vsock:1024".parse::<Listen>().unwrap(), Listen::Vsock(1024));
    assert_eq!("unix:/x.sock".parse::<Listen>().unwrap(), Listen::Unix("/x.sock".into()));
    assert!("vsock:x".parse::<Listen>().is_err());
}
