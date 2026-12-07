//! Shared test fixtures, including a mock `Api`.

use async_trait::async_trait;
use hullr_core::api::*;
use hullr_core::*;
use std::sync::Mutex;

pub fn platform() -> Platform {
    Platform::new("linux", "arm64", Some("v8"))
}

pub fn container(name: &str, state: ContainerState) -> ContainerInfo {
    ContainerInfo {
        id: format!("{:0<64}", format!("{:x}", name.bytes().map(u64::from).sum::<u64>() * 7919)),
        name: name.into(),
        image: "nginx:latest".into(),
        image_id: "sha256:abc".into(),
        command: vec!["nginx".into(), "-g".into(), "daemon off;".into()],
        created: 1_700_000_000,
        state,
        exit_code: if state == ContainerState::Exited { Some(0) } else { None },
        pid: None,
        started_at: Some(1_700_000_000),
        finished_at: Some(1_700_000_100),
        health: None,
        platform: platform(),
        spec: ContainerSpec {
            image: "nginx:latest".into(),
            ports: vec![PortMapping::parse("8080:80").unwrap()],
            env: vec!["A=1".into()],
            ..Default::default()
        },
    }
}

/// A sandbox network with one running lease, one DNS record and counters.
pub fn network(name: &str) -> NetworkInfo {
    NetworkInfo {
        name: name.into(),
        subnet: "10.89.0.0/16".into(),
        running: true,
        gateway: "10.89.0.1".into(),
        dns: true,
        upstreams: vec!["1.1.1.1".into()],
        search: vec!["lab.test".into()],
        containers: vec![
            NetworkMember {
                id: "a1".into(),
                name: "api".into(),
                ip: Some("10.89.0.7".into()),
                running: true,
                hostname: "api-host".into(),
                aliases: vec!["backend".into()],
                dns: vec!["9.9.9.9".into()],
            },
            NetworkMember { id: "b2".into(), name: "db".into(), ip: Some("10.89.0.8".into()), ..Default::default() },
        ],
        records: vec![
            DnsRecord { name: "api".into(), ip: "10.89.0.7".into(), container: "api".into(), kind: DnsRecordKind::Name },
            DnsRecord { name: "backend".into(), ip: "10.89.0.7".into(), container: "api".into(), kind: DnsRecordKind::Alias },
        ],
        stats: Some(DnsStats { answered: 12, forwarded: 5, failed: 1 }),
        ..Default::default()
    }
}

pub fn image(tag: &str) -> ImageInfo {
    ImageInfo {
        id: format!("sha256:{:0<64}", tag.len()),
        repo_tags: vec![tag.into()],
        size: 142_000_000,
        created: 1_700_000_000,
        platform: platform(),
        config: ImageConfig::default(),
    }
}

pub fn volume(name: &str) -> VolumeInfo {
    VolumeInfo { name: name.into(), path: format!("/data/{name}").into(), created: 1_700_000_000, labels: Default::default() }
}

pub fn system_info() -> SystemInfo {
    SystemInfo {
        version: "0.1.0".into(),
        os: "linux".into(),
        host_platform: platform(),
        mode: "in-process".into(),
        data_root: "/var/lib/hullr".into(),
        rootless: true,
        emulated_platforms: vec!["linux/amd64".into()],
        containers: 2,
        running: 1,
        images: 1,
        warnings: vec!["no cgroup delegation, memory limits ignored".into()],
    }
}

/// An `Api` returning canned data and recording mutating calls.
#[derive(Default)]
pub struct MockApi {
    pub containers: Vec<ContainerInfo>,
    pub images: Vec<ImageInfo>,
    pub volumes: Vec<VolumeInfo>,
    pub calls: Mutex<Vec<String>>,
    /// Scripted exec results: (joined argv, exit code, output). An exit code
    /// of -1 never answers (for timeouts); unknown commands exit 127.
    pub execs: Vec<(String, i32, String)>,
    pub networks: Vec<NetworkInfo>,
}

impl MockApi {
    pub fn sample() -> Self {
        Self {
            containers: vec![container("web", ContainerState::Running), container("db", ContainerState::Exited)],
            images: vec![image("docker.io/library/nginx:latest")],
            volumes: vec![volume("pgdata")],
            calls: Mutex::new(vec![]),
            execs: vec![],
            networks: vec![],
        }
    }

    /// Script the result of an exec whose argv joins to `cmd`.
    pub fn with_exec(mut self, cmd: &str, code: i32, out: &str) -> Self {
        self.execs.push((cmd.into(), code, out.into()));
        self
    }

    fn record(&self, s: impl Into<String>) {
        self.calls.lock().unwrap().push(s.into());
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("mock".into()))
}

#[async_trait]
impl Api for MockApi {
    async fn info(&self) -> Result<SystemInfo> {
        Ok(system_info())
    }
    async fn list_containers(&self, all: bool) -> Result<Vec<ContainerInfo>> {
        Ok(self
            .containers
            .iter()
            .filter(|c| all || c.state == ContainerState::Running)
            .cloned()
            .collect())
    }
    async fn inspect_container(&self, _id: &str) -> Result<ContainerInfo> {
        unsupported()
    }
    async fn create_container(&self, spec: ContainerSpec, progress: ProgressFn) -> Result<String> {
        progress(Progress::Status { message: "creating".into() });
        self.record(format!("create {}", spec.image));
        Ok("c0ffee".into())
    }
    async fn start_container(&self, id: &str, _w: bool) -> Result<()> {
        self.record(format!("start {id}"));
        Ok(())
    }
    async fn stop_container(&self, id: &str, _t: u32) -> Result<()> {
        self.record(format!("stop {id}"));
        Ok(())
    }
    async fn kill_container(&self, _id: &str, _s: &str) -> Result<()> {
        unsupported()
    }
    async fn restart_container(&self, id: &str, _t: u32) -> Result<()> {
        self.record(format!("restart {id}"));
        Ok(())
    }
    async fn remove_container(&self, id: &str, force: bool) -> Result<()> {
        self.record(format!("rm {id} force={force}"));
        Ok(())
    }
    async fn wait_container(&self, _id: &str) -> Result<i32> {
        unsupported()
    }
    async fn logs(&self, _id: &str, _o: LogOptions) -> Result<LogLineStream> {
        let lines = vec![
            Ok(LogLine { ts: 1, stream: LogStream::Stdout, line: "listening on :80".into() }),
            Ok(LogLine { ts: 2, stream: LogStream::Stderr, line: "warn: slow disk".into() }),
        ];
        Ok(Box::pin(futures::stream::iter(lines)))
    }
    async fn stats(&self, _id: &str) -> Result<Stats> {
        Ok(Stats { cpu_percent: 12.5, memory_bytes: 20_000_000, memory_limit: Some(512_000_000), pids: 4, ..Default::default() })
    }
    async fn attach(&self, _id: &str) -> Result<AttachStream> {
        unsupported()
    }
    async fn exec(&self, id: &str, s: ExecSpec) -> Result<AttachStream> {
        use hullr_core::stream::{read_frame, write_frame, Frame};
        let cmd = s.cmd.join(" ");
        self.record(format!("exec {id} {cmd}"));
        let (code, out) = self
            .execs
            .iter()
            .find(|(c, _, _)| *c == cmd)
            .map(|(_, code, out)| (*code, out.clone()))
            .unwrap_or((127, format!("{cmd}: not found")));
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            if code == -1 {
                // Hold the stream open without answering.
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                return;
            }
            // Wait for the client to close stdin, then answer.
            while let Ok(Some(f)) = read_frame(&mut server).await {
                if f == Frame::CloseStdin {
                    break;
                }
            }
            let _ = write_frame(&mut server, &Frame::Stdout(out.into_bytes())).await;
            let _ = write_frame(&mut server, &Frame::Exit(code)).await;
        });
        Ok(Box::new(client))
    }
    async fn list_networks(&self) -> Result<Vec<NetworkInfo>> {
        Ok(self.networks.clone())
    }
    async fn list_images(&self) -> Result<Vec<ImageInfo>> {
        Ok(self.images.clone())
    }
    async fn inspect_image(&self, _r: &str) -> Result<ImageInfo> {
        unsupported()
    }
    async fn pull_image(&self, r: &str, _p: Option<Platform>, progress: ProgressFn) -> Result<ImageInfo> {
        progress(Progress::Layer { id: "abc".into(), current: 5, total: 10, done: false });
        self.record(format!("pull {r}"));
        Ok(image(r))
    }
    async fn push_image(&self, _r: &str, _p: ProgressFn) -> Result<()> {
        unsupported()
    }
    async fn tag_image(&self, _s: &str, _t: &str) -> Result<()> {
        unsupported()
    }
    async fn remove_image(&self, r: &str, _f: bool) -> Result<Vec<String>> {
        self.record(format!("rmi {r}"));
        Ok(vec![r.into()])
    }
    async fn build_image(&self, _o: BuildOptions, _p: ProgressFn) -> Result<ImageInfo> {
        unsupported()
    }
    async fn login(&self, _r: &str, _u: &str, _p: &str) -> Result<()> {
        unsupported()
    }
    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> {
        Ok(self.volumes.clone())
    }
    async fn create_volume(&self, name: &str) -> Result<VolumeInfo> {
        self.record(format!("volume create {name}"));
        Ok(volume(name))
    }
    async fn remove_volume(&self, name: &str, _f: bool) -> Result<()> {
        self.record(format!("volume rm {name}"));
        Ok(())
    }
    async fn compose_up(&self, o: ComposeOptions, _p: ProgressFn) -> Result<ComposeStatus> {
        self.record(format!("compose up {}", o.project_dir.display()));
        Ok(ComposeStatus { project: "demo".into(), services: vec![] })
    }
    async fn compose_down(&self, o: ComposeOptions, _p: ProgressFn) -> Result<()> {
        self.record(format!("compose down {:?}", o.project_name));
        Ok(())
    }
    async fn compose_ps(&self, _o: ComposeOptions) -> Result<ComposeStatus> {
        unsupported()
    }
    async fn compose_list(&self) -> Result<Vec<ComposeStatus>> {
        let web = self.containers.first().cloned();
        Ok(vec![ComposeStatus {
            project: "demo".into(),
            services: vec![ComposeService { service: "web".into(), container: web }],
        }])
    }
    async fn prune(&self, a: bool, v: bool) -> Result<PruneReport> {
        self.record(format!("prune {a} {v}"));
        Ok(PruneReport { containers: vec!["x".into()], images: vec![], volumes: vec![], bytes_reclaimed: 1_500_000 })
    }
    async fn events(&self) -> Result<EventStream> {
        unsupported()
    }
}

/// Render `app` into a test backend and return the screen as text.
pub fn render(app: &crate::state::App, w: u16, h: u16) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| crate::ui::draw(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}
