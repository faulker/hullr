//! End-to-end runtime tests. They need Linux, namespaces and an alpine
//! rootfs, so they are `#[ignore]`d; run them with
//! `cargo test -p hullr-runtime -- --ignored --test-threads=1`.
//!
//! The rootfs comes from `$HULLR_TEST_ALPINE_TGZ` (a minirootfs or image
//! layer tarball) or is downloaded from dl-cdn.alpinelinux.org. Foreign
//! arch tests use `$HULLR_TEST_ALPINE_ARM64_TGZ`.

#![cfg(target_os = "linux")]

use hullr_core::stream::{read_frame, write_frame, Frame};
use hullr_core::{ExecSpec, LogStream, MountKind, NetworkMode, Platform, RestartPolicy};
use hullr_runtime::{ResolvedMount, RunSpec, RunStep, Runtime, RuntimeConfig, Status};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ALPINE_URL: &str = "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/alpine-minirootfs-3.20.3-x86_64.tar.gz";

fn exe() -> PathBuf {
    // target/debug/deps/e2e-xxxx -> target/debug/examples/hullr-rt
    let me = std::env::current_exe().unwrap();
    let p = me.parent().unwrap().parent().unwrap().join("examples/hullr-rt");
    assert!(p.exists(), "build the example first: cargo build -p hullr-runtime --example hullr-rt");
    p
}

fn rootfs(var: &str, url: Option<&str>, into: &Path) -> Option<PathBuf> {
    let tgz = match std::env::var_os(var) {
        Some(p) => PathBuf::from(p),
        None => {
            let url = url?;
            let p = std::env::temp_dir().join("hullr-test-alpine.tar.gz");
            if !p.exists() {
                let ok = std::process::Command::new("curl").args(["-sSfL", "-o"]).arg(&p).arg(url).status().ok()?.success();
                if !ok {
                    let _ = std::fs::remove_file(&p);
                    return None;
                }
            }
            p
        }
    };
    std::fs::create_dir_all(into).unwrap();
    let ok = std::process::Command::new("tar").arg("-xzf").arg(&tgz).arg("-C").arg(into).status().unwrap().success();
    ok.then(|| into.to_path_buf())
}

struct Env {
    _tmp: tempfile::TempDir,
    rt: Runtime,
    lower: PathBuf,
    root: PathBuf,
}

/// Kill anything a failed test left running, so panics do not leak shims.
impl Drop for Env {
    fn drop(&mut self) {
        let Ok(rd) = std::fs::read_dir(self.root.join("containers")) else { return };
        for d in rd.flatten() {
            let id = d.file_name().to_string_lossy().into_owned();
            if let Ok(st) = self.rt.state(&id) {
                if let Some(pid) = st.pid {
                    let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
                }
            }
            if let Ok(p) = std::fs::read_to_string(d.path().join("shim.pid")) {
                let _ = std::process::Command::new("kill").args(["-9", p.trim()]).status();
            }
        }
        let _ = self.rt.remove_sandbox("proj");
    }
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let lower = rootfs("HULLR_TEST_ALPINE_TGZ", Some(ALPINE_URL), &root.join("alpine")).expect("alpine rootfs");
    let cfg = RuntimeConfig { containers_dir: root.join("containers"), sandboxes_dir: root.join("sandboxes"), exe: exe() };
    std::fs::create_dir_all(&cfg.containers_dir).unwrap();
    Env { rt: Runtime::new(cfg).unwrap(), lower, root, _tmp: tmp }
}

fn spec(e: &Env, id: &str, args: &[&str]) -> RunSpec {
    RunSpec {
        id: id.into(),
        hostname: id.into(),
        lower: e.lower.clone(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: vec![],
        cwd: "/".into(),
        user: None,
        mounts: vec![],
        ports: vec![],
        network: NetworkMode::None,
        extra_hosts: vec![],
        tty: false,
        interactive: false,
        platform: Platform::host(),
        restart: RestartPolicy::No,
        stop_signal: None,
        memory_limit: None,
        cpus: None,
        cap_add: vec![],
        cap_drop: vec![],
        devices: vec![],
        shm_size: None,
        group_add: vec![],
        ip: None,
        networks: vec![],
        no_new_privileges: false,
        unmask_paths: false,
        embedded_dns: false,
        dns: vec![],
        dns_search: vec![],
        dns_options: vec![],
        internal: false,
    }
}

fn logs(rt: &Runtime, id: &str) -> Vec<String> {
    std::fs::read_to_string(rt.log_path(id))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<hullr_core::LogLine>(l).unwrap().line)
        .collect()
}

/// Collect output frames until Exit; returns (stdout+stderr text, code).
async fn drain(s: tokio::net::UnixStream) -> (String, i32) {
    let (mut r, _w) = s.into_split();
    let mut out = Vec::new();
    while let Some(f) = read_frame(&mut r).await.unwrap() {
        match f {
            Frame::Stdout(d) | Frame::Stderr(d) => out.extend(d),
            Frame::Error(e) => out.extend(e.into_bytes()),
            Frame::Exit(c) => return (String::from_utf8_lossy(&out).into_owned(), c),
            _ => {}
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), -1)
}

async fn run(e: &Env, s: RunSpec) -> (Vec<String>, i32) {
    let id = s.id.clone();
    e.rt.create(&s).unwrap();
    e.rt.start(&id, false).await.unwrap();
    let code = tokio::time::timeout(Duration::from_secs(30), e.rt.wait(&id)).await.unwrap().unwrap();
    let l = logs(&e.rt, &id);
    e.rt.remove(&id).unwrap();
    (l, code)
}

#[tokio::test]
#[ignore]
async fn echo_detached_and_errors() {
    let e = env();
    let (mut l, code) = run(&e, spec(&e, "echo", &["sh", "-c", "echo hi; echo oops >&2; exit 3"])).await;
    assert_eq!(code, 3);
    // stdout and stderr are separate pipes, so their relative order is not
    // guaranteed (same as Docker).
    l.sort();
    assert_eq!(l, ["hi", "oops"].map(String::from).to_vec());
    // A missing binary is reported by start itself.
    e.rt.create(&spec(&e, "missing", &["/bin/foo"])).unwrap();
    let err = e.rt.start("missing", false).await.unwrap_err().to_string();
    assert!(err.contains("exec: no such file: /bin/foo"), "{err}");
    assert_eq!(e.rt.state("missing").unwrap().status, Status::Exited);
    e.rt.remove("missing").unwrap();
}

#[tokio::test]
#[ignore]
async fn non_root_can_reopen_stdio() {
    let e = env();
    let mut s = spec(&e, "stdio", &["sh", "-c", "echo out-ok > /dev/stdout && echo err-ok > /dev/stderr"]);
    s.user = Some("65534:65534".into());
    let (mut l, code) = run(&e, s).await;
    l.sort();
    assert_eq!((l, code), (vec!["err-ok".to_string(), "out-ok".to_string()], 0));
}

/// CapBnd mask (hex) from /proc/self/status inside the container.
fn cap_bnd(lines: &[String]) -> u64 {
    let l = lines.iter().find_map(|l| l.strip_prefix("CapBnd:")).expect("CapBnd line");
    u64::from_str_radix(l.trim(), 16).unwrap()
}

#[tokio::test]
#[ignore]
async fn cap_add_and_devices() {
    let e = env();
    let status = ["grep", "CapBnd", "/proc/self/status"];
    let (l, code) = run(&e, spec(&e, "caps-default", &status)).await;
    assert_eq!(code, 0);
    assert_eq!(cap_bnd(&l) & (1 << 12), 0, "NET_ADMIN must not be in the default set");

    let mut s = spec(&e, "caps-net-admin", &status);
    s.cap_add = vec!["NET_ADMIN".into()];
    s.cap_drop = vec!["CHOWN".into()];
    let (l, _) = run(&e, s).await;
    let mask = cap_bnd(&l);
    assert_ne!(mask & (1 << 12), 0, "NET_ADMIN added");
    assert_eq!(mask & 1, 0, "CHOWN dropped");

    let mut s = spec(&e, "devices", &["sh", "-c", "test -c /dev/net/fake && echo ok"]);
    s.devices = vec![hullr_runtime::DeviceMapping { host: "/dev/null".into(), container: "/dev/net/fake".into() }];
    let (l, code) = run(&e, s).await;
    assert_eq!((l, code), (vec!["ok".to_string()], 0));

    let mut s = spec(&e, "shm-groups", &["sh", "-c", "df -k /dev/shm | tail -1 | awk '{print $2}'; id -G"]);
    s.shm_size = Some(128 << 20);
    s.group_add = vec!["1234".into()];
    let (l, code) = run(&e, s).await;
    assert_eq!(code, 0, "{l:?}");
    assert_eq!(l[0], "131072", "/dev/shm is 128 MiB");
    assert!(l[1].split(' ').any(|g| g == "1234"), "{l:?}");
}

#[tokio::test]
#[ignore]
async fn security_opts() {
    let e = env();
    let nnp = ["grep", "NoNewPrivs", "/proc/self/status"];
    let (l, _) = run(&e, spec(&e, "nnp-off", &nnp)).await;
    assert_eq!(l, ["NoNewPrivs:\t0"]);

    let mut s = spec(&e, "nnp-on", &["sleep", "300"]);
    s.no_new_privileges = true;
    e.rt.create(&s).unwrap();
    e.rt.start("nnp-on", false).await.unwrap();
    let (out, _) = drain(e.rt.exec("nnp-on", &ExecSpec { cmd: nnp.map(String::from).to_vec(), ..Default::default() }).await.unwrap()).await;
    assert!(out.contains("NoNewPrivs:\t1"), "exec inherits it: {out}");
    e.rt.stop("nnp-on", 1).await.unwrap();
    e.rt.remove("nnp-on").unwrap();
    let mut s = spec(&e, "nnp-init", &nnp);
    s.no_new_privileges = true;
    assert_eq!(run(&e, s).await.0, ["NoNewPrivs:\t1"]);

    // /proc/kcore is bound to /dev/null (size 0) unless unmasked.
    let kcore = ["sh", "-c", "test -s /proc/kcore && echo real || echo masked"];
    assert_eq!(run(&e, spec(&e, "masked", &kcore)).await.0, ["masked"]);
    let mut s = spec(&e, "unmasked", &kcore);
    s.unmask_paths = true;
    assert_eq!(run(&e, s).await.0, ["real"]);
}

#[tokio::test]
#[ignore]
async fn tty_shell_via_attach() {
    let e = env();
    let mut s = spec(&e, "tty", &["sh"]);
    s.tty = true;
    s.interactive = true;
    e.rt.create(&s).unwrap();
    e.rt.start("tty", true).await.unwrap();
    let conn = e.rt.attach("tty").await.unwrap();
    let (mut r, mut w) = conn.into_split();
    write_frame(&mut w, &Frame::Resize { cols: 123, rows: 45 }).await.unwrap();
    write_frame(&mut w, &Frame::Stdin(b"tty; stty size; echo $TERM; exit 7\n".to_vec())).await.unwrap();
    let mut out = Vec::new();
    let code = loop {
        match tokio::time::timeout(Duration::from_secs(15), read_frame(&mut r)).await.unwrap().unwrap() {
            Some(Frame::Stdout(d)) => out.extend(d),
            Some(Frame::Exit(c)) => break c,
            Some(_) => {}
            None => panic!("eof"),
        }
    };
    let out = String::from_utf8_lossy(&out);
    assert_eq!(code, 7, "{out}");
    assert!(out.contains("/dev/pts/0"), "{out}");
    assert!(out.contains("45 123"), "{out}");
    assert!(out.contains("xterm"), "{out}");
    assert_eq!(e.rt.wait("tty").await.unwrap(), 7);
    // tty logs are split on newlines with \r stripped.
    assert!(logs(&e.rt, "tty").iter().any(|l| l == "/dev/pts/0"));
    e.rt.remove("tty").unwrap();
}

#[tokio::test]
#[ignore]
async fn exec_stop_and_stats() {
    let e = env();
    e.rt.create(&spec(&e, "sleeper", &["sleep", "300"])).unwrap();
    e.rt.start("sleeper", false).await.unwrap();
    assert_eq!(e.rt.state("sleeper").unwrap().status, Status::Running);
    let (out, code) = drain(e.rt.exec("sleeper", &ExecSpec { cmd: vec!["ps".into()], ..Default::default() }).await.unwrap()).await;
    assert_eq!(code, 0);
    let first = out.lines().nth(1).unwrap_or_default();
    assert!(first.trim_start().starts_with("1 ") && first.contains("sleep 300"), "{out}");
    let (out, code) = drain(
        e.rt.exec("sleeper", &ExecSpec { cmd: vec!["sh".into(), "-c".into(), "tty; exit 4".into()], tty: true, ..Default::default() })
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 4);
    assert!(out.contains("/dev/pts/"), "{out}");
    let (out, code) = drain(e.rt.exec("sleeper", &ExecSpec { cmd: vec!["nope".into()], ..Default::default() }).await.unwrap()).await;
    assert_eq!(code, 127, "{out}");
    let st = e.rt.stats("sleeper").unwrap();
    assert!(st.pids >= 1 && st.memory_bytes > 0, "{st:?}");
    let t = std::time::Instant::now();
    // sleep as pid 1 ignores SIGTERM, so this needs the SIGKILL fallback.
    e.rt.stop("sleeper", 1).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
    let st = e.rt.state("sleeper").unwrap();
    assert_eq!((st.status, st.exit_code, st.stopped_by_user), (Status::Exited, Some(137), true));
    assert!(e.root.join("containers/sleeper/stopped").exists(), "hullr stop must leave the stopped marker");
    e.rt.remove("sleeper").unwrap();
    assert!(!e.root.join("containers/sleeper").exists());
}

/// Stop succeeds when the process is gone even if pasta/slirp ignores
/// SIGTERM for longer than the stop timeout. Remove then reaps the shim.
#[tokio::test]
#[ignore]
async fn stop_succeeds_when_network_helper_ignores_sigterm() {
    let e = env();
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let pasta = bin.join("pasta");
    std::fs::write(&pasta, "#!/bin/sh\ntrap '' TERM\nwhile :; do sleep 60; done\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pasta, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    struct RestorePath {
        path: Option<std::ffi::OsString>,
        no_pasta: Option<std::ffi::OsString>,
    }
    impl Drop for RestorePath {
        fn drop(&mut self) {
            match &self.path {
                Some(p) => std::env::set_var("PATH", p),
                None => std::env::remove_var("PATH"),
            }
            match &self.no_pasta {
                Some(v) => std::env::set_var("HULLR_NO_PASTA", v),
                None => std::env::remove_var("HULLR_NO_PASTA"),
            }
        }
    }
    let _restore = RestorePath { path: std::env::var_os("PATH"), no_pasta: std::env::var_os("HULLR_NO_PASTA") };
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(_restore.path.clone().unwrap_or_default());
    std::env::set_var("PATH", &path);
    std::env::remove_var("HULLR_NO_PASTA");
    if !e.rt.capabilities().user_networking {
        eprintln!("skipping: no pasta/slirp4netns");
        return;
    }

    let mut s = spec(&e, "slow-net", &["sh", "-c", "trap 'exit 0' TERM; sleep 300"]);
    s.network = NetworkMode::Private;
    e.rt.create(&s).unwrap();
    e.rt.start("slow-net", false).await.unwrap();
    let t = std::time::Instant::now();
    e.rt.stop("slow-net", 1).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(8), "stop waited on the network helper");
    let st = e.rt.state("slow-net").unwrap();
    assert_eq!(st.status, Status::Exited);
    assert!(st.stopped_by_user);
    e.rt.remove("slow-net").unwrap();
    assert!(!e.root.join("containers/slow-net/shim.pid").exists());
}

/// If the recorded pid dies but the shim still reports Running, stop
/// returns an error after the kill path. Used by compose recreate tests.
#[tokio::test]
#[ignore]
async fn stop_errors_when_process_still_reported_running() {
    let e = env();
    e.rt.create(&spec(&e, "stuck", &["sleep", "300"])).unwrap();
    e.rt.start("stuck", false).await.unwrap();
    let real = e.rt.state("stuck").unwrap().pid.expect("pid");
    let mut decoy = std::process::Command::new("sleep").arg("300").spawn().unwrap();
    let state_path = e.root.join("containers/stuck/state.json");
    let mut st: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    st["pid"] = serde_json::json!(decoy.id());
    std::fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    let err = e.rt.stop("stuck", 1).await.unwrap_err();
    assert!(err.to_string().contains("did not stop"), "{err}");
    let _ = decoy.kill();
    let _ = decoy.wait();
    st["pid"] = serde_json::json!(real);
    std::fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    e.rt.stop("stuck", 2).await.unwrap();
    e.rt.remove("stuck").unwrap();
}

#[tokio::test]
#[ignore]
async fn unless_stopped_restarts_after_crash_and_honors_stop() {
    let e = env();
    let mut s = spec(&e, "keep", &["sh", "-c", "trap 'exit 0' TERM; sleep 300"]);
    s.restart = RestartPolicy::UnlessStopped;
    e.rt.create(&s).unwrap();
    e.rt.start("keep", false).await.unwrap();
    let pid = e.rt.state("keep").unwrap().pid.expect("pid");
    let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = e.rt.state("keep").unwrap();
        if st.status == Status::Running && st.pid != Some(pid) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "unless-stopped did not restart after crash: {st:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    e.rt.stop("keep", 2).await.unwrap();
    let st = e.rt.state("keep").unwrap();
    assert_eq!(st.status, Status::Exited);
    assert!(st.stopped_by_user);
    assert!(e.root.join("containers/keep/stopped").exists());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(e.rt.state("keep").unwrap().status, Status::Exited, "user stop must stay stopped");
    e.rt.remove("keep").unwrap();
}

#[tokio::test]
#[ignore]
async fn unexpected_exit_does_not_leave_stopped_marker() {
    let e = env();
    let mut s = spec(&e, "crash", &["sh", "-c", "sleep 300"]);
    s.restart = RestartPolicy::No;
    e.rt.create(&s).unwrap();
    e.rt.start("crash", false).await.unwrap();
    let pid = e.rt.state("crash").unwrap().pid.expect("pid");
    let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
    let _ = tokio::time::timeout(Duration::from_secs(10), e.rt.wait("crash")).await;
    assert!(!e.root.join("containers/crash/stopped").exists());
    assert!(!e.rt.state("crash").unwrap().stopped_by_user);
    e.rt.remove("crash").unwrap();
}

#[tokio::test]
#[ignore]
async fn restart_on_failure() {
    let e = env();
    let mut s = spec(&e, "flaky", &["sh", "-c", "echo run; exit 1"]);
    s.restart = RestartPolicy::OnFailure(2);
    let (l, code) = run(&e, s).await;
    assert_eq!(code, 1);
    assert_eq!(l, ["run", "run", "run"].map(String::from).to_vec());
}

#[tokio::test]
#[ignore]
async fn mounts_and_networks() {
    let e = env();
    let host = e.root.join("shared");
    std::fs::create_dir_all(&host).unwrap();
    std::fs::write(host.join("in.txt"), "from-host\n").unwrap();
    let mut s = spec(&e, "mnt", &["sh", "-c", "cat /data/in.txt; echo back > /data/out.txt; echo x > /ro/f || echo ro-ok; ls /scratch && echo tmpfs-ok"]);
    s.mounts = vec![
        ResolvedMount { kind: MountKind::Bind, source: host.clone(), target: "/data".into(), read_only: false, extra: Default::default() },
        ResolvedMount { kind: MountKind::Bind, source: host.clone(), target: "/ro".into(), read_only: true, extra: Default::default() },
        ResolvedMount { kind: MountKind::Tmpfs, source: PathBuf::new(), target: "/scratch".into(), read_only: false, extra: Default::default() },
    ];
    let (l, code) = run(&e, s).await;
    assert_eq!(code, 0, "{l:?}");
    assert!(l.contains(&"from-host".to_string()) && l.contains(&"ro-ok".to_string()) && l.contains(&"tmpfs-ok".to_string()), "{l:?}");
    assert_eq!(std::fs::read_to_string(host.join("out.txt")).unwrap(), "back\n");

    let ifaces = "cat /proc/net/dev | tail -n +3 | cut -d: -f1 | tr -d ' ' | sort | tr '\\n' ,";
    let (l, _) = run(&e, spec(&e, "netnone", &["sh", "-c", ifaces])).await;
    assert_eq!(l, ["lo,"].map(String::from).to_vec());
    let mut s = spec(&e, "nethost", &["sh", "-c", ifaces]);
    s.network = NetworkMode::Host;
    let (l, _) = run(&e, s).await;
    let host_ifaces = std::fs::read_to_string("/proc/net/dev").unwrap().lines().count() - 2;
    assert_eq!(l[0].matches(',').count(), host_ifaces, "{l:?}");
}

#[tokio::test]
#[ignore]
async fn private_network_with_ports() {
    let e = env();
    if !e.rt.capabilities().user_networking {
        eprintln!("skipping: no pasta/slirp4netns");
        return;
    }
    let mut s = spec(&e, "web", &["sh", "-c", "ip -4 addr show | grep -q 'scope global' && echo has-addr; echo hello-port | nc -l -p 80"]);
    s.network = NetworkMode::Private;
    s.ports = vec![hullr_core::PortMapping::parse("127.0.0.1:18089:80").unwrap()];
    e.rt.create(&s).unwrap();
    e.rt.start("web", false).await.unwrap();
    let mut got = String::new();
    for _ in 0..50 {
        if let Ok(mut c) = std::net::TcpStream::connect("127.0.0.1:18089") {
            use std::io::Read;
            c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let _ = c.read_to_string(&mut got);
            if !got.is_empty() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(got.trim(), "hello-port");
    let _ = tokio::time::timeout(Duration::from_secs(10), e.rt.wait("web")).await;
    assert!(logs(&e.rt, "web").contains(&"has-addr".to_string()));
    let _ = e.rt.stop("web", 1).await;
    e.rt.remove("web").unwrap();
}

#[tokio::test]
#[ignore]
async fn sandbox_members_have_own_netns() {
    let e = env();
    e.rt.ensure_sandbox("proj", &Default::default()).unwrap();
    // Two members both listen on :9000; each has its own port space.
    for (id, ip) in [("srv1", "10.89.0.10"), ("srv2", "10.89.0.11")] {
        let mut s = spec(&e, id, &["sh", "-c", &format!("echo from-{id} | nc -l -p 9000")]);
        s.network = NetworkMode::Sandbox("proj".into());
        s.ip = Some(ip.into());
        e.rt.create(&s).unwrap();
        e.rt.start(id, false).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut c = spec(&e, "cli", &["sh", "-c", "nc 10.89.0.10 9000 </dev/null; nc 10.89.0.11 9000 </dev/null; nc -w1 127.0.0.1 9000 </dev/null || echo no-local"]);
    c.network = NetworkMode::Sandbox("proj".into());
    c.ip = Some("10.89.0.12".into());
    let (l, _) = run(&e, c).await;
    assert_eq!(l, ["from-srv1", "from-srv2", "no-local"].map(String::from).to_vec());
    // A non-root user may bind :80 in its own netns, like under Docker.
    let mut u = spec(&e, "lowport", &["sh", "-c", "timeout 1 nc -l -p 80; [ $? -ne 1 ] && echo bound"]);
    u.network = NetworkMode::Sandbox("proj".into());
    u.ip = Some("10.89.0.13".into());
    u.user = Some("65534".into());
    let (l, _) = run(&e, u).await;
    assert_eq!(l, ["bound"].map(String::from).to_vec());
    for id in ["srv1", "srv2"] {
        let _ = tokio::time::timeout(Duration::from_secs(5), e.rt.wait(id)).await;
        let _ = e.rt.stop(id, 1).await;
        e.rt.remove(id).unwrap();
    }
    e.rt.remove_sandbox("proj").unwrap();
    assert!(!e.root.join("sandboxes/proj").exists());
}

/// Restarting a member must not leave peers talking to the old veth MAC.
#[tokio::test]
#[ignore]
async fn sandbox_peer_reachable_immediately_after_restart() {
    let e = env();
    let n = e.rt.ensure_sandbox("proj", &Default::default()).unwrap();
    let (srv_ip, cli_ip) = (format!("10.{n}.0.40"), format!("10.{n}.0.41"));
    let mut srv = spec(&e, "srv", &["sh", "-c", "while true; do echo from-srv | nc -l -p 9000; done"]);
    srv.network = NetworkMode::Sandbox("proj".into());
    srv.ip = Some(srv_ip.clone());
    e.rt.create(&srv).unwrap();
    e.rt.start("srv", false).await.unwrap();
    let mut cli = spec(&e, "cli", &["sh", "-c", "sleep 3600"]);
    cli.network = NetworkMode::Sandbox("proj".into());
    cli.ip = Some(cli_ip);
    e.rt.create(&cli).unwrap();
    e.rt.start("cli", false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ping_spec = ExecSpec {
        cmd: vec!["sh".into(), "-c".into(), format!("ping -c 1 -W 1 {srv_ip}")],
        kill_on_disconnect: true,
        ..Default::default()
    };
    let (out, code) = drain(e.rt.exec("cli", &ping_spec).await.unwrap()).await;
    assert_eq!(code, 0, "peer unreachable before restart: {out}");
    e.rt.stop("srv", 2).await.unwrap();
    e.rt.start("srv", false).await.unwrap();
    let (out, code) = drain(e.rt.exec("cli", &ping_spec).await.unwrap()).await;
    assert_eq!(code, 0, "peer unreachable immediately after restart: {out}");
    let _ = e.rt.stop("cli", 1).await;
    let _ = e.rt.stop("srv", 1).await;
    e.rt.remove("cli").unwrap();
    e.rt.remove("srv").unwrap();
    e.rt.remove_sandbox("proj").unwrap();
}

#[tokio::test]
#[ignore]
async fn container_joins_several_sandboxes() {
    let e = env();
    // Each sandbox gets its own subnet so one container can sit on both.
    let a = e.rt.ensure_sandbox("neta", &Default::default()).unwrap();
    let b = e.rt.ensure_sandbox("netb", &Default::default()).unwrap();
    assert_ne!(a, b);
    assert_eq!(e.rt.ensure_sandbox("neta", &Default::default()).unwrap(), a, "subnet is kept");
    let (ip_a, ip_b) = (format!("10.{a}.0.20"), format!("10.{b}.0.20"));
    for (id, net, ip) in [("sa", "neta", &ip_a), ("sb", "netb", &ip_b)] {
        let mut s = spec(&e, id, &["sh", "-c", &format!("echo from-{id} | nc -l -p 9000")]);
        s.network = NetworkMode::Sandbox(net.into());
        s.ip = Some(ip.clone());
        e.rt.create(&s).unwrap();
        e.rt.start(id, false).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut c = spec(&e, "both", &["sh", "-c", &format!("nc {ip_a} 9000 </dev/null; nc {ip_b} 9000 </dev/null")]);
    c.network = NetworkMode::Sandbox("neta".into());
    c.ip = Some(format!("10.{a}.0.21"));
    c.networks = vec![hullr_core::NetworkAttach { name: "netb".into(), ip: Some(format!("10.{b}.0.21")), aliases: vec![] }];
    let (l, _) = run(&e, c).await;
    assert_eq!(l, ["from-sa", "from-sb"].map(String::from).to_vec());
    for id in ["sa", "sb"] {
        let _ = tokio::time::timeout(Duration::from_secs(5), e.rt.wait(id)).await;
        let _ = e.rt.stop(id, 1).await;
        e.rt.remove(id).unwrap();
    }
    e.rt.remove_sandbox("neta").unwrap();
    e.rt.remove_sandbox("netb").unwrap();
}

/// Members resolve each other through the sandbox's DNS server, a name
/// added to the table later resolves without a restart, /etc/hosts holds
/// no peers, and an internal network forwards nothing upstream.
#[tokio::test]
#[ignore]
async fn sandbox_dns_resolves_members() {
    use hullr_runtime::dns::{DnsClient, DnsTable};
    let e = env();
    let n = e.rt.ensure_sandbox("proj", &Default::default()).unwrap();
    let gw = hullr_core::sandbox_gateway(n);
    assert_eq!(e.rt.sandbox_dns("proj").unwrap().as_deref(), Some(gw.as_str()));
    let (srv_ip, cli_ip) = (format!("10.{n}.0.30"), format!("10.{n}.0.31"));
    let names = |extra: bool| {
        let mut v = vec![("srv".to_string(), srv_ip.clone())];
        if extra {
            v.push(("late".to_string(), srv_ip.clone()));
        }
        v
    };
    let table = |extra: bool, internal: bool| {
        let mut t = DnsTable { internal, ..Default::default() };
        t.clients.insert(cli_ip.clone(), DnsClient { names: names(extra), upstreams: vec![] });
        t
    };
    e.rt.set_dns_table("proj", &table(false, false)).unwrap();
    let mut s = spec(&e, "srv", &["sh", "-c", "echo up | nc -l -p 9000"]);
    s.network = NetworkMode::Sandbox("proj".into());
    s.ip = Some(srv_ip.clone());
    e.rt.create(&s).unwrap();
    e.rt.start("srv", false).await.unwrap();
    let script = "nslookup srv | grep -c Address; sleep 2; nslookup late >/dev/null && echo late-ok; grep -c srv /etc/hosts; nslookup example.com >/dev/null && echo ext-ok || echo ext-no";
    let mut c = spec(&e, "cli", &["sh", "-c", script]);
    c.network = NetworkMode::Sandbox("proj".into());
    c.ip = Some(cli_ip.clone());
    c.embedded_dns = true;
    c.dns = vec![gw.clone()];
    let rt_table = {
        let rt = &e.rt;
        move || rt.set_dns_table("proj", &table(true, false)).unwrap()
    };
    let started = run(&e, c.clone());
    let late = async {
        tokio::time::sleep(Duration::from_millis(800)).await;
        rt_table();
    };
    let ((l, _), ()) = tokio::join!(started, late);
    assert!(l.len() >= 3 && l[1] == "late-ok" && l[2] == "0", "{l:?}");
    e.rt.set_dns_table("proj", &table(true, true)).unwrap();
    let mut c2 = c.clone();
    c2.id = "cli2".into();
    c2.args = vec!["sh".into(), "-c".into(), "nslookup example.com >/dev/null && echo ext-ok || echo ext-no".into()];
    let (l, _) = run(&e, c2).await;
    assert_eq!(l.last().map(String::as_str), Some("ext-no"), "internal: no forwarding");
    assert!(e.rt.dns_stats("proj").is_ok());
    let _ = e.rt.stop("srv", 1).await;
    e.rt.remove("srv").unwrap();
    e.rt.remove_sandbox("proj").unwrap();
}

#[tokio::test]
#[ignore]
async fn run_in_rootfs_build_step() {
    let e = env();
    let out = std::sync::Mutex::new(Vec::new());
    let cb = |s: LogStream, d: &[u8]| {
        if s == LogStream::Stdout {
            out.lock().unwrap().extend_from_slice(d)
        }
    };
    let code = e
        .rt
        .run_in_rootfs(&e.lower, RunStep { args: vec!["sh".into(), "-c".into(), "apk --version && touch /built".into()], cwd: "/".into(), ..Default::default() }, &Platform::host(), &cb)
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("apk-tools"));
    assert!(e.lower.join("built").exists(), "writes land in the rootfs dir");
}

#[tokio::test]
#[ignore]
async fn build_step_mounts_network_and_security() {
    use hullr_runtime::ResolvedMount;
    let e = env();
    let src = e.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f"), "orig").unwrap();
    let secret = e.root.join("secret");
    std::fs::write(&secret, "s3").unwrap();
    let bind = |source: &Path, target: &str, read_only, extra| ResolvedMount {
        kind: MountKind::Bind,
        source: source.into(),
        target: target.into(),
        read_only,
        extra,
    };
    let mounts = vec![
        bind(&src, "/ro", true, Default::default()),
        bind(&src, "/rw", false, hullr_core::MountExtra { discard: Some(e.root.join("discard")), ..Default::default() }),
        bind(&secret, "/run/s", true, hullr_core::MountExtra { mode: Some(0o440), ..Default::default() }),
        ResolvedMount {
            kind: MountKind::Tmpfs,
            source: PathBuf::new(),
            target: "/t".into(),
            read_only: false,
            extra: hullr_core::MountExtra { size: Some(1 << 20), ..Default::default() },
        },
    ];
    let script = "set -e; ! touch /ro/x 2>/dev/null; echo new > /rw/f; test $(cat /rw/f) = new; \
                  test $(stat -c %a /run/s) = 440; test $(cat /run/s) = s3; touch /t/x; test \"$(ls /sys/class/net)\" = lo; \
                  grep -q 'CapBnd:.*00000000a80425fb' /proc/self/status";
    let step = RunStep { args: vec!["sh".into(), "-c".into(), script.into()], cwd: "/".into(), mounts, no_network: true, ..Default::default() };
    let show = |_: LogStream, d: &[u8]| eprint!("{}", String::from_utf8_lossy(d));
    assert_eq!(e.rt.run_in_rootfs(&e.lower, step, &Platform::host(), &show).await.unwrap(), 0);
    assert_eq!(std::fs::read_to_string(src.join("f")).unwrap(), "orig", "discarded");

    let args = vec!["sh".into(), "-c".into(), "! grep -q 'CapBnd:.*00000000a80425fb' /proc/self/status".into()];
    let step = RunStep { args, cwd: "/".into(), insecure: true, ..Default::default() };
    assert_eq!(e.rt.run_in_rootfs(&e.lower, step, &Platform::host(), &show).await.unwrap(), 0);
}

#[tokio::test]
#[ignore]
async fn foreign_arch() {
    let e = env();
    let arm = rootfs("HULLR_TEST_ALPINE_ARM64_TGZ", None, &e.root.join("arm64"));
    let Some(arm) = arm else {
        eprintln!("skipping: set HULLR_TEST_ALPINE_ARM64_TGZ");
        return;
    };
    let p = Platform::parse("linux/arm64").unwrap();
    if !e.rt.capabilities().emulated.iter().any(|x| x.architecture == "arm64") {
        let err = hullr_runtime::emulation::check(&p).unwrap_err().to_string();
        assert!(err.contains("hullr system emulation enable"));
        eprintln!("skipping: arm64 binfmt not registered");
        return;
    }
    let mut s = spec(&e, "arm", &["uname", "-m"]);
    s.lower = arm;
    s.platform = p;
    let (l, code) = run(&e, s).await;
    assert_eq!((code, l), (0, vec!["aarch64".to_string()]));
}
