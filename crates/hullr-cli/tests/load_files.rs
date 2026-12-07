//! The real `hullr` binary loading Dockerfiles and compose files, talking to a
//! fake daemon that records what it was asked to do.

use futures::StreamExt;
use hullr_core::api::*;
use hullr_core::*;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Seen {
    builds: Vec<BuildOptions>,
    pulls: Vec<String>,
    ups: Vec<ComposeOptions>,
    logs: Vec<String>,
    stops: Vec<String>,
    log_opts: Vec<LogOptions>,
    prunes: Vec<PruneOptions>,
    calls: Vec<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Seen>>, Arc<tokio::sync::Mutex<Option<tokio::io::DuplexStream>>>, Arc<tokio::sync::Notify>);

/// Result of every call these tests never make.
fn uns<T>() -> Result<T> {
    Err(Error::Unsupported("fake".into()))
}

/// A minimal image record.
fn image() -> ImageInfo {
    ImageInfo { id: "sha256:fake".into(), repo_tags: vec![], size: 0, created: 0, platform: Platform::host(), config: Default::default() }
}

/// A running container whose id and name are `id`.
fn container(id: &str) -> ContainerInfo {
    ContainerInfo {
        id: id.into(),
        name: id.into(),
        image: "fake".into(),
        image_id: "sha256:fake".into(),
        command: vec![],
        created: 0,
        state: ContainerState::Running,
        exit_code: None,
        pid: None,
        started_at: None,
        finished_at: None,
        health: None,
        platform: Platform::host(),
        spec: Default::default(),
    }
}

#[async_trait::async_trait]
impl Api for Fake {
    async fn build_image(&self, o: BuildOptions, _: ProgressFn) -> Result<ImageInfo> {
        let ssh = o.ssh.clone();
        self.0.lock().unwrap().builds.push(o);
        if let Some(f) = ssh {
            // Act like a step that talks to its agent.
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            // Take the stream in its own statement: a guard held across
            // `notified()` would block `build_ssh` from filling the slot.
            let mut s = loop {
                let taken = self.1.lock().await.take();
                match taken {
                    Some(s) => break s,
                    None => self.2.notified().await,
                }
            };
            s.write_all(format!("{}\nping", f.ids[0]).as_bytes()).await?;
            let mut b = [0u8; 4];
            s.read_exact(&mut b).await?;
            if &b != b"pong" {
                return Err(Error::Build("wrong agent answer".into()));
            }
        }
        Ok(image())
    }
    async fn build_ssh(&self, _: &str) -> Result<AttachStream> {
        let (ours, theirs) = tokio::io::duplex(1024);
        let mut slot = self.1.lock().await;
        if slot.is_none() {
            *slot = Some(ours);
        } else {
            return uns();
        }
        self.2.notify_one();
        Ok(Box::new(theirs))
    }
    async fn pull_image(&self, r: &str, _: Option<Platform>, _: ProgressFn) -> Result<ImageInfo> {
        self.0.lock().unwrap().pulls.push(r.into());
        Ok(image())
    }
    async fn compose_up(&self, o: ComposeOptions, _: ProgressFn) -> Result<ComposeStatus> {
        // Load like the engine does, so bad options fail the command.
        let p = hullr_compose::load(&o)?;
        self.0.lock().unwrap().ups.push(o);
        // Like the engine, report every service of the project.
        let services = p.services.keys().map(|s| ComposeService { service: s.clone(), container: Some(container(s)) }).collect();
        Ok(ComposeStatus { project: p.name, services })
    }
    async fn compose_down(&self, _: ComposeOptions, _: ProgressFn) -> Result<()> { uns() }
    async fn compose_ps(&self, o: ComposeOptions) -> Result<ComposeStatus> {
        let p = hullr_compose::load(&o)?;
        let services = p.services.keys().map(|s| ComposeService { service: s.clone(), container: None }).collect();
        Ok(ComposeStatus { project: p.name, services })
    }
    async fn compose_list(&self) -> Result<Vec<ComposeStatus>> { uns() }
    async fn info(&self) -> Result<SystemInfo> { uns() }
    async fn list_containers(&self, _: bool) -> Result<Vec<ContainerInfo>> { Ok(vec![container("web"), container("db")]) }
    async fn inspect_container(&self, id: &str) -> Result<ContainerInfo> {
        match id {
            "web" | "db" => Ok(container(id)),
            _ => Err(Error::NotFound(format!("no such container: {id}"))),
        }
    }
    async fn prune_scoped(&self, o: PruneOptions) -> Result<PruneReport> {
        self.0.lock().unwrap().prunes.push(o);
        Ok(Default::default())
    }
    async fn rename_container(&self, id: &str, name: &str) -> Result<()> {
        self.0.lock().unwrap().calls.push(format!("rename {id} {name}"));
        Ok(())
    }
    async fn remove_container_volumes(&self, id: &str, force: bool) -> Result<()> {
        self.0.lock().unwrap().calls.push(format!("rm -v {id} {force}"));
        Ok(())
    }
    async fn create_volume_labeled(&self, name: &str, labels: std::collections::BTreeMap<String, String>) -> Result<VolumeInfo> {
        Ok(VolumeInfo { name: name.into(), path: "/v".into(), created: 0, labels })
    }
    async fn create_container(&self, _: ContainerSpec, _: ProgressFn) -> Result<String> { uns() }
    async fn start_container(&self, _: &str, _: bool) -> Result<()> { uns() }
    async fn stop_container(&self, id: &str, _: u32) -> Result<()> {
        self.0.lock().unwrap().stops.push(id.into());
        Ok(())
    }
    async fn kill_container(&self, id: &str, signal: &str) -> Result<()> {
        self.0.lock().unwrap().calls.push(format!("kill {id} {signal}"));
        Ok(())
    }
    async fn restart_container(&self, _: &str, _: u32) -> Result<()> { uns() }
    async fn remove_container(&self, _: &str, _: bool) -> Result<()> { uns() }
    async fn wait_container(&self, _: &str) -> Result<i32> { Ok(0) }
    async fn logs(&self, id: &str, o: LogOptions) -> Result<LogLineStream> {
        self.0.lock().unwrap().logs.push(id.into());
        self.0.lock().unwrap().log_opts.push(o);
        Ok(futures::stream::empty().boxed())
    }
    async fn stats(&self, _: &str) -> Result<Stats> { uns() }
    async fn attach(&self, _: &str) -> Result<AttachStream> { uns() }
    async fn exec(&self, _: &str, _: ExecSpec) -> Result<AttachStream> { uns() }
    async fn list_images(&self) -> Result<Vec<ImageInfo>> { uns() }
    async fn inspect_image(&self, _: &str) -> Result<ImageInfo> { uns() }
    async fn push_image(&self, _: &str, _: ProgressFn) -> Result<()> { uns() }
    async fn tag_image(&self, _: &str, _: &str) -> Result<()> { uns() }
    async fn remove_image(&self, _: &str, _: bool) -> Result<Vec<String>> { uns() }
    async fn login(&self, _: &str, _: &str, _: &str) -> Result<()> { uns() }
    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> { uns() }
    async fn create_volume(&self, _: &str) -> Result<VolumeInfo> { uns() }
    async fn remove_volume(&self, _: &str, _: bool) -> Result<()> { uns() }
    async fn prune(&self, _: bool, _: bool) -> Result<PruneReport> { uns() }
    async fn events(&self) -> Result<EventStream> { uns() }
}

struct Daemon {
    dir: tempfile::TempDir,
    fake: Fake,
    _rt: tokio::runtime::Runtime,
}

impl Daemon {
    /// Serve a fake daemon on a socket in a temp dir.
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = {
            let _g = rt.enter();
            tokio::net::UnixListener::bind(dir.path().join("s")).unwrap()
        };
        rt.spawn(hullr_api::serve_listener(Arc::new(fake.clone()), listener));
        Daemon { dir, fake, _rt: rt }
    }

    /// Run `hullr ARGS` in `cwd` without the caller's compose settings.
    fn hullr(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hullr"))
            .args(args)
            .current_dir(cwd)
            .env("HULLR_SOCKET", self.dir.path().join("s"))
            .env("HULLR_HOME", self.dir.path().join("home"))
            .env("NO_COLOR", "true")
            .env_remove("COMPOSE_PROFILES")
            .env_remove("COMPOSE_PROJECT_NAME")
            .env_remove("WEB_PORT")
            .env_remove("WHO")
            .output()
            .unwrap()
    }

    /// Like `hullr`, but the command must succeed; returns stdout + stderr.
    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let o = self.hullr(cwd, args);
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "hullr {args:?}: {text}");
        text
    }

    /// The most recent build request.
    fn last_build(&self) -> BuildOptions {
        self.fake.0.lock().unwrap().builds.last().cloned().unwrap()
    }
}

/// A fixture path under `tests/fixtures`.
fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(rel).canonicalize().unwrap()
}

#[test]
fn build_sends_context_and_dockerfile() {
    let d = Daemon::start();
    let app = fixture("app");
    d.ok(&app.join("web"), &["build", "-t", "x:1", "."]);
    let b = d.last_build();
    assert_eq!((b.context, b.dockerfile, b.tags), (app.join("web"), None, vec!["x:1".to_string()]));

    // -f is relative to the working directory, not to the context.
    d.ok(&app, &["build", "-f", "worker/Dockerfile.worker", "--target", "final", "--build-arg", "WORD=w", "worker"]);
    let b = d.last_build();
    assert_eq!(b.context, app.join("worker"));
    assert_eq!(b.dockerfile.as_deref(), Some(app.join("worker/Dockerfile.worker").as_path()));
    assert_eq!((b.target.as_deref(), b.build_args["WORD"].as_str()), (Some("final"), "w"));

    let o = d.hullr(&app, &["build", "no-such-dir"]);
    assert!(!o.status.success());
}

#[test]
fn compose_commands_find_docker_compose_yml() {
    let d = Daemon::start();
    let app = fixture("app");
    for (cwd, args) in [
        (app.clone(), vec!["compose", "ps"]),
        (fixture("."), vec!["compose", "-f", "app/docker-compose.yml", "ps"]),
        (fixture("."), vec!["compose", "--project-directory", "app", "ps"]),
    ] {
        let out = d.ok(&cwd, &args);
        for s in ["web", "worker", "inline", "db"] {
            assert!(out.contains(s), "{args:?}: {out}");
        }
        assert!(!out.contains("tracing"), "profile is off: {out}");
    }
    d.ok(&app, &["compose", "up", "-d", "--build", "web"]);
    let seen = d.fake.0.lock().unwrap();
    assert_eq!(seen.ups[0].project_dir, app);
    assert!(seen.ups[0].build);
    assert_eq!(seen.ups[0].services, ["web"]);
    assert!(!seen.ups[0].force_recreate && !seen.ups[0].no_deps);
}

#[test]
fn compose_up_switches() {
    let d = Daemon::start();
    let app = fixture("app");
    d.ok(&app, &["compose", "up", "--detach", "--force-recreate", "--no-deps", "web"]);
    {
        let seen = d.fake.0.lock().unwrap();
        assert!(seen.ups[0].force_recreate && seen.ups[0].no_deps && !seen.ups[0].build);
        assert!(seen.logs.is_empty() && seen.stops.is_empty(), "detached");
    }
    // Attached: only the services that were started are followed and stopped.
    for (args, want) in [(&["--no-deps", "web"][..], &["web"][..]), (&["web"], &["db", "web"])] {
        d.ok(&app, &[&["compose", "up"], args].concat());
        let mut seen = d.fake.0.lock().unwrap();
        for mut got in [std::mem::take(&mut seen.logs), std::mem::take(&mut seen.stops)] {
            got.sort();
            assert_eq!(got, want, "{args:?}");
        }
    }
}

#[test]
fn compose_build_and_pull_use_the_file() {
    let d = Daemon::start();
    let app = fixture("app");
    d.ok(&app, &["compose", "build"]);
    d.ok(&app, &["compose", "pull"]);
    let seen = d.fake.0.lock().unwrap();
    let by_tag = |t: &str| seen.builds.iter().find(|b| b.tags == [t]).unwrap_or_else(|| panic!("{t} not built"));
    assert_eq!(seen.builds.len(), 3);
    assert_eq!(by_tag("app-web").context, app.join("web"));
    let w = by_tag("app-worker");
    assert_eq!(w.dockerfile.as_deref(), Some(app.join("worker/Dockerfile.worker").as_path()));
    assert_eq!(w.target.as_deref(), Some("final"));
    assert!(by_tag("app-inline").dockerfile_inline.as_ref().unwrap().contains("inline-ok"));
    assert_eq!(seen.pulls, ["alpine:3.20"]);
}

#[test]
fn compose_warnings_and_errors_reach_the_user() {
    let d = Daemon::start();
    let t = tempfile::tempdir().unwrap();
    let o = d.hullr(t.path(), &["compose", "build"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("no compose file found"));

    std::fs::write(t.path().join("docker-compose.yml"), "services: {a: {build: ., oom_score_adj: 1}}").unwrap();
    assert!(d.ok(t.path(), &["compose", "build"]).contains("unsupported key 'oom_score_adj'"));

    std::fs::write(t.path().join("docker-compose.yml"), "services: [").unwrap();
    let o = d.hullr(t.path(), &["compose", "up", "-d"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("docker-compose.yml"));
}

#[test]
fn container_commands_and_their_group_spelling() {
    let d = Daemon::start();
    let t = tempfile::tempdir().unwrap();
    let ok = |args: &[&str]| d.ok(t.path(), args);
    for group in [&[][..], &["container"]] {
        let run = |args: &[&str]| ok(&[group, args].concat());
        assert_eq!(run(&["inspect", "-f", "{{.Name}} {{.State.Status}}", "web"]), "/web running\n");
        run(&["rename", "web", "www"]);
        run(&["rm", "-fv", "web"]);
        run(&["stop", "-s", "INT", "-t", "0", "web"]);
        run(&["logs", "--since", "1700000000", "--until", "2023-11-15", "--tail", "all", "web"]);
        let mut seen = d.fake.0.lock().unwrap();
        assert_eq!(std::mem::take(&mut seen.calls), ["rename web www", "rm -v web true", "kill web INT"]);
        assert_eq!(std::mem::take(&mut seen.stops), ["web"]);
        let o = seen.log_opts.pop().unwrap();
        assert_eq!((o.since, o.until, o.tail), (Some(1_700_000_000_000), Some(1_700_006_400_000), None));
    }
    for ls in [&["ps"][..], &["container", "ls"]] {
        assert_eq!(ok(&[ls, &["--filter", "name=db", "--format", "{{.Names}}:{{.State}}"]].concat()), "db:running\n");
    }
    assert!(!d.hullr(t.path(), &["ps", "--filter", "nope=1"]).status.success());
    assert!(!d.hullr(t.path(), &["ps", "--format", "{{.Nope}}"]).status.success());
    assert!(!d.hullr(t.path(), &["inspect", "--type", "container", "ghost"]).status.success());
}

#[test]
fn prunes_are_scoped() {
    let d = Daemon::start();
    let t = tempfile::tempdir().unwrap();
    let pruned = |args: &[&str]| {
        d.ok(t.path(), args);
        d.fake.0.lock().unwrap().prunes.pop().unwrap()
    };
    let none = PruneOptions::default();
    assert_eq!(pruned(&["container", "prune", "-f"]), PruneOptions { containers: true, ..none.clone() });
    assert_eq!(pruned(&["image", "prune", "-af"]), PruneOptions { images: true, all_images: true, ..none.clone() });
    assert_eq!(pruned(&["volume", "prune", "-f"]), PruneOptions { volumes: true, ..none.clone() });
    assert_eq!(pruned(&["builder", "prune", "-f"]), PruneOptions { build_cache: true, ..none.clone() });
    let o = pruned(&["system", "prune", "-f", "--volumes", "--filter", "label=a"]);
    assert!(o.containers && o.images && o.volumes && o.build_cache && !o.all_volumes && !o.all_images);
    assert_eq!(o.labels, [("a".to_string(), None)]);
    // Without -f it asks, and no answer means no.
    let o = d.hullr(t.path(), &["system", "prune"]);
    assert!(!o.status.success() && d.fake.0.lock().unwrap().prunes.is_empty());
    assert_eq!(d.ok(t.path(), &["volume", "create", "--label", "a=1"]).trim().len(), 64);
}

#[test]
fn build_relays_the_ssh_agent_and_sends_secrets() {
    use std::io::{Read, Write};
    let d = Daemon::start();
    let web = fixture("app/web");
    // A fake agent that answers one ping.
    let sock = d.dir.path().join("agent");
    let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut b = [0u8; 4];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
        c.write_all(b"pong").unwrap();
    });
    std::fs::write(d.dir.path().join("tok"), "val").unwrap();
    let out = d.ok(
        &web,
        &[
            "build",
            "--ssh",
            &format!("default={}", sock.display()),
            "--secret",
            &format!("id=t,src={}", d.dir.path().join("tok").display()),
            "--allow",
            "security.insecure",
            ".",
        ],
    );
    assert!(!out.contains("val\n"));
    let b = d.last_build();
    assert_eq!((b.secrets[0].id.as_str(), b.secrets[0].value.as_slice()), ("t", &b"val"[..]));
    assert_eq!(b.allow, ["security.insecure"]);
    assert!(b.ssh.unwrap().session.len() >= 32);
    let o = d.hullr(&web, &["build", "--secret", "id=t,src=/nope", "."]);
    assert!(!o.status.success());
}
