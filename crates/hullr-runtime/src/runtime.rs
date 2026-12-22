//! Linux implementation behind the public `Runtime` methods. Each method
//! is a thin client of the files and helpers the shim maintains.

use crate::state::{self, InitConfig, Layout, NetPlan};
use crate::util::{rt_err, short_path};
use crate::{cgroup, emulation, net, sandbox, shim, Capabilities, RunSpec, Runtime, RuntimeState, Status};
use hullr_core::{Error, ExecSpec, LogStream, NetworkMode, Platform, RestartPolicy, Result, Stats};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::net::UnixStream;

impl Runtime {
    fn layout(&self, id: &str) -> Result<Layout> {
        if id.is_empty() || id.contains('/') || id.starts_with('.') {
            return Err(Error::Invalid(format!("bad container id '{id}'")));
        }
        Ok(Layout::new(self.cfg.containers_dir.join(id)))
    }

    fn existing(&self, id: &str) -> Result<Layout> {
        let l = self.layout(id)?;
        if !l.spec().exists() {
            return Err(Error::NotFound(format!("container {id}")));
        }
        Ok(l)
    }
}

fn overlay_supported(rootless: bool) -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let listed = std::fs::read_to_string("/proc/filesystems").map(|s| s.contains("\toverlay")).unwrap_or(false);
        if !listed || std::env::var_os("HULLR_NO_OVERLAY").is_some() {
            return false;
        }
        if !rootless {
            return true;
        }
        // Unprivileged overlay mounts need Linux 5.11+.
        let rel = nix::sys::utsname::uname().map(|u| u.release().to_string_lossy().into_owned()).unwrap_or_default();
        let mut it = rel.split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse::<u32>().ok());
        let (maj, min) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
        (maj, min) >= (5, 11)
    })
}

pub fn capabilities(_rt: &Runtime) -> Capabilities {
    let rootless = crate::util::euid() != 0;
    let mut warnings = vec![];
    let overlay = overlay_supported(rootless);
    if !overlay {
        warnings.push("overlayfs unavailable: containers get a full copy of their image".into());
    }
    let user_networking = net::detect_user_net().is_some();
    if !user_networking {
        warnings.push("pasta/slirp4netns not found or /dev/net/tun not accessible: private networking falls back to host networking, ports are not published".into());
    }
    let cgroups = cgroup::base().is_some();
    if !cgroups {
        warnings.push("no delegated cgroup v2: memory/cpu limits are ignored, stats come from /proc".into());
    }
    if rootless && !crate::ns::IdMapping::detect().full() {
        warnings.push("no /etc/subuid range (or newuidmap): containers can only use uid 0".into());
    }
    Capabilities { rootless, overlay, user_networking, cgroups, emulated: emulation::emulated(), warnings }
}

pub fn create(rt: &Runtime, spec: &RunSpec) -> Result<()> {
    let l = rt.layout(&spec.id)?;
    if l.spec().exists() {
        return Err(Error::Conflict(format!("container {}", spec.id)));
    }
    if !spec.lower.is_dir() {
        return Err(Error::NotFound(format!("image rootfs {}", spec.lower.display())));
    }
    for d in [l.dir.clone(), l.rootfs(), l.upper(), l.work()] {
        std::fs::create_dir_all(&d)?;
    }
    let host_hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
    let host_net = matches!(spec.network, NetworkMode::Host);
    std::fs::write(l.file("hosts"), net::hosts_file(&spec.hostname, &spec.network, &spec.extra_hosts, &host_hosts))?;
    std::fs::write(l.file("resolv.conf"), net::container_resolv_conf(spec, host_net))?;
    std::fs::write(l.file("hostname"), format!("{}\n", spec.hostname))?;
    l.write_state(&state::initial_state())?;
    hullr_core::paths::write_atomic(&l.spec(), &serde_json::to_vec_pretty(spec)?)?;
    Ok(())
}

pub async fn start(rt: &Runtime, id: &str, wait_for_attach: bool) -> Result<()> {
    let l = rt.existing(id)?;
    let spec = l.read_spec()?;
    emulation::check(&spec.platform)?;
    if process_running(&l) {
        return Err(Error::Conflict(format!("container {id} is already running")));
    }
    // A previous stop may have returned while the shim was still cleaning up.
    reap_shim(&l).await?;
    let _ = std::fs::remove_file(l.stopped());
    let exe = rt.cfg.exe.clone();
    let sandboxes = rt.cfg.sandboxes_dir.clone();
    let dir = l.dir.clone();
    let line = tokio::task::spawn_blocking(move || {
        let mut args: Vec<&std::ffi::OsStr> = vec!["__shim".as_ref(), dir.as_os_str()];
        if wait_for_attach {
            args.push("--wait-attach".as_ref());
        }
        crate::util::spawn_detached(
            &exe,
            &args,
            &[(shim::ENV_EXE, exe.as_os_str()), (shim::ENV_SANDBOXES, sandboxes.as_os_str())],
            // Generous: the copy fallback may duplicate a large image.
            Duration::from_secs(600),
        )
    })
    .await
    .map_err(|e| rt_err(format!("start task: {e}")))??;
    match line.strip_prefix("ERR ") {
        None if line == "OK" => Ok(()),
        Some(m) => Err(Error::Runtime(m.to_string())),
        None => Err(rt_err(format!("unexpected shim reply: {line}"))),
    }
}

pub fn state(rt: &Runtime, id: &str) -> Result<RuntimeState> {
    let l = rt.existing(id)?;
    let st = l.read_state().unwrap_or_else(|_| state::initial_state());
    Ok(state::reconcile(st, state::shim_pid(&l).is_some()))
}

pub async fn wait(rt: &Runtime, id: &str) -> Result<i32> {
    let l = rt.existing(id)?;
    loop {
        let alive = state::shim_pid(&l).is_some();
        let st = state::reconcile(l.read_state().unwrap_or_else(|_| state::initial_state()), alive);
        // Docker wait returns when the process is gone, not when the shim
        // has finished network cleanup.
        if st.status == Status::Exited && !process_running(&l) {
            return Ok(st.exit_code.unwrap_or(0));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn signal_pid(pid: u32, sig: i32) -> Result<()> {
    // SAFETY: kill(2) with a pid recorded by the shim.
    if unsafe { libc::kill(pid as i32, sig) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(rt_err(format!("kill {pid}: {e}")));
        }
    }
    Ok(())
}

fn stop_signal(spec: &RunSpec) -> i32 {
    spec.stop_signal.as_deref().and_then(|s| crate::parse_signal(s).ok()).unwrap_or(libc::SIGTERM)
}

pub fn kill(rt: &Runtime, id: &str, signal: i32) -> Result<()> {
    let l = rt.existing(id)?;
    let st = state(rt, id)?;
    if !matches!(st.status, Status::Running | Status::Restarting) {
        return Err(Error::Conflict(format!("container {id} is not running")));
    }
    let spec = l.read_spec()?;
    if signal == libc::SIGKILL || signal == libc::SIGTERM || signal == stop_signal(&spec) {
        std::fs::write(l.stopped(), "")?;
    }
    if let Some(pid) = st.pid {
        signal_pid(pid, signal)?;
    }
    Ok(())
}

/// True while the container process is alive, or the shim is between
/// restarts (`Restarting` has no pid yet).
fn process_running(l: &Layout) -> bool {
    let st = l.read_state().unwrap_or_else(|_| state::initial_state());
    if st.pid.is_some_and(state::is_pid_alive) {
        return true;
    }
    matches!(st.status, Status::Running | Status::Restarting) && state::shim_pid(l).is_some()
}

/// Wait until the container process is gone or `deadline` passes.
async fn wait_process_gone(l: &Layout, deadline: Instant) -> bool {
    while process_running(l) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !process_running(l)
}

/// Wait for a leftover shim, then SIGKILL it. Used after the container
/// process has already exited (Docker `rm -f` / task delete).
fn reap_shim_blocking(l: &Layout) -> Result<()> {
    let wait_shim = |limit: Duration| {
        let deadline = Instant::now() + limit;
        while state::shim_pid(l).is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        state::shim_pid(l).is_none()
    };
    if wait_shim(Duration::from_secs(10)) {
        return Ok(());
    }
    if let Some(pid) = state::shim_pid(l) {
        signal_pid(pid, libc::SIGKILL)?;
    }
    if wait_shim(Duration::from_secs(2)) {
        Ok(())
    } else {
        Err(rt_err(format!("container {} shim did not exit", l.id())))
    }
}

async fn reap_shim(l: &Layout) -> Result<()> {
    let l = l.clone();
    tokio::task::spawn_blocking(move || reap_shim_blocking(&l))
        .await
        .map_err(|e| rt_err(format!("reap shim: {e}")))?
}

pub async fn stop(rt: &Runtime, id: &str, timeout_secs: u32) -> Result<()> {
    let l = rt.existing(id)?;
    let spec = l.read_spec()?;
    if !process_running(&l) && state::shim_pid(&l).is_none() {
        return Ok(());
    }
    // Intentional stop: unless-stopped must not restart this container.
    std::fs::write(l.stopped(), "")?;
    if !process_running(&l) {
        return Ok(());
    }
    if let Some(pid) = l.read_state().ok().and_then(|s| s.pid) {
        signal_pid(pid, stop_signal(&spec))?;
    }
    if wait_process_gone(&l, Instant::now() + Duration::from_secs(timeout_secs as u64)).await {
        return Ok(());
    }
    if let Some(pid) = l.read_state().ok().and_then(|s| s.pid).filter(|p| state::is_pid_alive(*p)) {
        signal_pid(pid, libc::SIGKILL)?;
    }
    if wait_process_gone(&l, Instant::now() + Duration::from_secs(10)).await {
        return Ok(());
    }
    // Docker's last resort: SIGKILL the pid directly and wait 2s.
    if let Some(pid) = l.read_state().ok().and_then(|s| s.pid).filter(|p| state::is_pid_alive(*p)) {
        signal_pid(pid, libc::SIGKILL)?;
    }
    if wait_process_gone(&l, Instant::now() + Duration::from_secs(2)).await {
        Ok(())
    } else {
        Err(rt_err(format!("container {id} did not stop")))
    }
}

pub async fn attach(rt: &Runtime, id: &str) -> Result<UnixStream> {
    let l = rt.existing(id)?;
    if state::shim_pid(&l).is_none() {
        return Err(Error::Conflict(format!("container {id} is not running")));
    }
    let (_dir, p) = short_path(&l.dir, "shim.sock")?;
    let s = std::os::unix::net::UnixStream::connect(&p).map_err(|e| rt_err(format!("attach: {e}")))?;
    s.set_nonblocking(true)?;
    Ok(UnixStream::from_std(s)?)
}

pub async fn exec(rt: &Runtime, id: &str, spec: &ExecSpec) -> Result<UnixStream> {
    let l = rt.existing(id)?;
    let st = state(rt, id)?;
    let pid = match (st.status, st.pid) {
        (Status::Running, Some(p)) => p,
        _ => return Err(Error::Conflict(format!("container {id} is not running"))),
    };
    if spec.cmd.is_empty() {
        return Err(Error::Invalid("exec needs a command".into()));
    }
    let s = crate::exec::spawn(&rt.cfg.exe, &l.dir, pid, spec)?;
    s.set_nonblocking(true)?;
    Ok(UnixStream::from_std(s)?)
}

pub fn stats(rt: &Runtime, id: &str) -> Result<Stats> {
    let l = rt.existing(id)?;
    let st = state(rt, id)?;
    let (Status::Running, Some(pid)) = (st.status, st.pid) else { return Ok(Stats::default()) };
    let spec = l.read_spec()?;
    Ok(rt.tracker.stats(id, pid, spec.memory_limit))
}

pub fn remove(rt: &Runtime, id: &str) -> Result<()> {
    let l = rt.existing(id)?;
    if process_running(&l) {
        return Err(Error::Conflict(format!("container {id} is running")));
    }
    // Process is gone; finish leftover shim cleanup the way Docker rm does.
    reap_shim_blocking(&l)?;
    for m in [l.rootfs(), l.file("netns")] {
        let _ = nix::mount::umount2(&m, nix::mount::MntFlags::MNT_DETACH);
    }
    cgroup::remove(id);
    remove_tree(&rt.cfg.exe, &l.dir)
}

/// Remove a directory that may contain files owned by subordinate ids or
/// overlay's mode-000 work dirs: retry inside a user namespace if needed.
pub fn remove_tree(exe: &Path, dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) if crate::util::euid() == 0 => return Err(e.into()),
        Err(_) => {}
    }
    let out = std::process::Command::new(exe)
        .arg("__rm")
        .arg(dir)
        .output()
        .map_err(|e| rt_err(format!("spawn remove helper: {e}")))?;
    if !out.status.success() || dir.exists() {
        return Err(rt_err(format!("remove {}: {}", dir.display(), String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(())
}

/// `__rm <dir>`: delete a tree as root of a fresh user namespace.
pub fn rm_main(dir: &Path) -> i32 {
    if crate::util::euid() != 0 {
        if let Err(e) = crate::ns::enter_userns(&crate::ns::IdMapping::detect()) {
            eprintln!("{e}");
            return 1;
        }
        crate::ns::become_root();
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

pub fn ensure_sandbox(rt: &Runtime, name: &str, opts: &crate::SandboxOpts) -> Result<u8> {
    let dir = sandbox::dir_for(&rt.cfg.sandboxes_dir, name)?;
    sandbox::ensure(&rt.cfg.exe, &dir, opts)
}

pub fn update_spec(rt: &Runtime, spec: &RunSpec) -> Result<()> {
    let l = rt.existing(&spec.id)?;
    hullr_core::paths::write_atomic(&l.spec(), &serde_json::to_vec_pretty(spec)?)?;
    // In place: a running container has this inode bind-mounted.
    let host_net = matches!(spec.network, NetworkMode::Host);
    std::fs::write(l.file("resolv.conf"), net::container_resolv_conf(spec, host_net))?;
    Ok(())
}

pub fn run_spec(rt: &Runtime, id: &str) -> Result<RunSpec> {
    rt.existing(id)?.read_spec()
}

/// Regenerate the container's hosts file. Written in place (not renamed):
/// a running container has this very inode bind-mounted at /etc/hosts.
pub fn set_hosts(rt: &Runtime, id: &str, entries: &[(String, String)]) -> Result<()> {
    let l = rt.existing(id)?;
    let spec = l.read_spec()?;
    let host_hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
    std::fs::write(l.file("hosts"), net::hosts_file(&spec.hostname, &spec.network, entries, &host_hosts))?;
    Ok(())
}

pub fn remove_sandbox(rt: &Runtime, name: &str) -> Result<()> {
    sandbox::remove(&sandbox::dir_for(&rt.cfg.sandboxes_dir, name)?)
}

pub async fn run_in_rootfs(
    rt: &Runtime,
    rootfs: &Path,
    step: crate::RunStep,
    platform: &Platform,
    output: &(dyn Fn(LogStream, &[u8]) + Send + Sync),
) -> Result<i32> {
    use std::os::fd::AsRawFd;
    use tokio::io::AsyncReadExt;
    emulation::check(platform)?;
    let rootfs = std::fs::canonicalize(rootfs).map_err(|e| rt_err(format!("rootfs {}: {e}", rootfs.display())))?;
    // The step config can hold secrets, so nobody else may read it.
    let tmp = hullr_core::paths::private_temp_dir("hullr-run")?;
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(tmp.clone());
    let hostname = "hullr-build".to_string();
    let host_hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
    std::fs::write(tmp.join("hosts"), net::hosts_file(&hostname, &NetworkMode::Host, &[], &host_hosts))?;
    std::fs::write(tmp.join("resolv.conf"), net::host_resolv_conf(true))?;
    let spec = RunSpec {
        id: "build".into(),
        hostname,
        lower: rootfs.clone(),
        args: step.args,
        env: step.env,
        cwd: step.cwd,
        user: step.user,
        mounts: step.mounts,
        ports: vec![],
        network: if step.no_network { NetworkMode::None } else { NetworkMode::Host },
        extra_hosts: vec![],
        tty: false,
        interactive: false,
        platform: platform.clone(),
        restart: RestartPolicy::No,
        stop_signal: None,
        memory_limit: None,
        cpus: None,
        cap_add: vec![],
        cap_drop: vec![],
        devices: vec![],
        shm_size: None,
        group_add: vec![],
        no_new_privileges: false,
        unmask_paths: false,
        embedded_dns: false,
        dns: vec![],
        dns_search: vec![],
        dns_options: vec![],
        internal: false,
        ip: None,
        networks: vec![],
    };
    let cfg = InitConfig {
        spec,
        rootfs,
        overlay: None,
        copied_marker: None,
        etc_files: vec![
            (tmp.join("hosts"), "/etc/hosts".into()),
            (tmp.join("resolv.conf"), "/etc/resolv.conf".into()),
        ],
        net: if step.no_network { NetPlan::New } else { NetPlan::Host },
        insecure: step.insecure,
    };
    let cfg_path = tmp.join("init.json");
    std::fs::write(&cfg_path, serde_json::to_vec(&cfg)?)?;

    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    let tfd = theirs.as_raw_fd();
    let mut cmd = tokio::process::Command::new(&rt.cfg.exe);
    cmd.arg("__init")
        .arg(&cfg_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            crate::util::install_handoff_fd(tfd)
        });
    }
    let mut child = cmd.spawn().map_err(|e| rt_err(format!("spawn init: {e}")))?;
    drop(cmd);
    drop(theirs);
    let sync = tokio::task::spawn_blocking(move || -> (std::result::Result<(), String>, Vec<String>) {
        let fd = ours.as_raw_fd();
        let mut warns = vec![];
        while let Some(line) = crate::util::read_line(fd) {
            let (c, a) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            match c {
                "NS" => {
                    crate::util::write_all_fd(fd, b"GO\n");
                }
                "WARN" => warns.push(a.to_string()),
                "OK" => return (Ok(()), warns),
                "ERR" => return (Err(a.to_string()), warns),
                _ => {}
            }
        }
        (Err("build step init exited during setup".into()), warns)
    });
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let (mut ob, mut eb) = (vec![0u8; 16384], vec![0u8; 16384]);
    let (mut o_open, mut e_open) = (true, true);
    while o_open || e_open {
        tokio::select! {
            r = out.read(&mut ob), if o_open => match r {
                Ok(0) | Err(_) => o_open = false,
                Ok(n) => output(LogStream::Stdout, &ob[..n]),
            },
            r = err.read(&mut eb), if e_open => match r {
                Ok(0) | Err(_) => e_open = false,
                Ok(n) => output(LogStream::Stderr, &eb[..n]),
            },
        }
    }
    let status = child.wait().await?;
    let (res, warns) = sync.await.map_err(|e| rt_err(format!("sync task: {e}")))?;
    for w in warns {
        output(LogStream::Stderr, format!("hullr: warning: {w}\n").as_bytes());
    }
    res.map_err(Error::Runtime)?;
    Ok(crate::util::exit_code(status))
}

/// Move surviving shims and sandbox holders out of a systemd unit cgroup.
pub(crate) fn rehome_survivors(containers: &Path, sandboxes: &Path) {
    let mut failed = Vec::new();
    if let Ok(rd) = std::fs::read_dir(containers) {
        for ent in rd.flatten() {
            let layout = Layout::new(ent.path());
            if let Some(pid) = state::shim_pid(&layout) {
                let leaf = crate::cgroup_path::leaf_name("shim-", &layout.id());
                failed.extend(cgroup::detach_tree(pid, &leaf));
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(sandboxes) {
        for ent in rd.flatten() {
            let dir = ent.path();
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            let leaf = crate::cgroup_path::leaf_name("sb-", &name);
            for pid in sandbox::live_pids(&dir) {
                failed.extend(cgroup::detach_tree(pid, &leaf));
            }
        }
    }
    if let Some(e) = failed.first() {
        eprintln!(
            "hullr: warning: {} process(es) stayed in the service cgroup (pid {}: {})",
            failed.len(),
            e.pid,
            e.err
        );
    }
}

#[cfg(test)]
mod rehome_tests {
    use super::rehome_survivors;

    #[test]
    fn rehome_ignores_missing_and_empty_dirs() {
        let d = tempfile::tempdir().unwrap();
        let containers = d.path().join("containers");
        std::fs::create_dir(&containers).unwrap();
        rehome_survivors(&containers, &d.path().join("sandboxes"));
        rehome_survivors(&d.path().join("missing"), &containers);
    }
}
