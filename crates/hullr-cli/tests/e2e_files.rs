//! Builds and runs `tests/fixtures/app` on a live engine (the VM on macOS).
//! Needs network access and a signed binary on macOS, so it is ignored:
//! `HULLR_BIN=dist/osx-aarch64-debug/bin/hullr cargo test -p hullr-cli --test e2e_files -- --ignored`
//! Without `HULLR_BIN` the freshly built binary is used.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The binary under test, made absolute against the workspace root.
fn bin() -> PathBuf {
    match std::env::var_os("HULLR_BIN") {
        Some(p) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p),
        None => env!("CARGO_BIN_EXE_hullr").into(),
    }
}

struct Project {
    name: String,
    /// Directory under `tests/fixtures`.
    fixture: &'static str,
    services: &'static [&'static str],
    env: Vec<(&'static str, String)>,
}

impl Project {
    /// Run a hullr command in the fixture dir; returns (success, all output).
    fn run(&self, args: &[&str]) -> (bool, String) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(self.fixture);
        let o = Command::new(bin()).args(args).current_dir(dir).env("NO_COLOR", "true").envs(self.env.clone()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    /// Run `hullr compose -p <project> ARGS`.
    fn compose(&self, args: &[&str]) -> (bool, String) {
        self.run(&[&["compose", "-p", &self.name], args].concat())
    }
}

impl Project {
    /// The id of a service's container, if it has one.
    fn container_id(&self, service: &str) -> Option<String> {
        let (ok, out) = self.run(&["inspect", &format!("{}-{service}-1", self.name)]);
        let line = out.lines().find(|l| l.trim_start().starts_with("\"Id\":"))?;
        ok.then(|| line.trim().to_string())
    }

    /// The raw container id, for looking up runtime files.
    fn container_raw_id(&self, service: &str) -> Option<String> {
        let (ok, out) = self.run(&["inspect", "-f", "{{.Id}}", &format!("{}-{service}-1", self.name)]);
        let id = out.trim().trim_start_matches('/').to_string();
        (ok && !id.is_empty()).then_some(id)
    }

    /// Wait until the project's logs contain all of `want`.
    fn wait_for_logs(&self, want: &[&str]) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, logs) = self.compose(&["logs"]);
            let missing: Vec<_> = want.iter().filter(|w| !logs.contains(**w)).collect();
            if missing.is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "missing {missing:?} in:\n{logs}");
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

/// Remove everything the test made, also when it panics.
impl Drop for Project {
    fn drop(&mut self) {
        self.compose(&["down", "-v"]);
        for s in self.services {
            self.run(&["rmi", "-f", &format!("{}-{s}", self.name)]);
        }
    }
}

#[test]
#[ignore = "needs a live engine and network"]
fn fixture_project_builds_and_runs() {
    let p = Project {
        name: format!("hullr-e2e-{}", std::process::id()),
        fixture: "app",
        services: &["web", "worker", "inline"],
        env: vec![],
    };
    let (ok, out) = p.compose(&["up", "-d", "--build"]);
    assert!(ok, "{out}");

    let want = ["message-ok", "shift 4", "heredoc-ok", "hello hullr", "word from-compose", "inline-ok"];
    p.wait_for_logs(&want);
    let (_, ps) = p.compose(&["ps"]);
    assert!(ps.contains("(healthy)") && ps.contains("18765"), "{ps}");

    // Unchanged services are kept; --force-recreate replaces the named one only.
    let ids = || ["web", "db"].map(|s| p.container_id(s).unwrap());
    let before = ids();
    let (ok, out) = p.compose(&["up", "-d"]);
    assert!(ok, "{out}");
    assert_eq!(ids(), before);
    let (ok, out) = p.compose(&["up", "-d", "--force-recreate", "web"]);
    assert!(ok, "{out}");
    let forced = ids();
    assert!(forced[0] != before[0] && forced[1] == before[1], "{before:?} {forced:?}");

    // web depends on db, which --no-deps leaves uncreated.
    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
    let (ok, out) = p.compose(&["up", "-d", "--no-deps", "web"]);
    assert!(ok, "{out}");
    assert!(p.container_id("web").is_some() && p.container_id("db").is_none());

    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
}

/// Recreate a service whose process ignores SIGTERM. Stop falls back to
/// SIGKILL; the service must come back with a new container id.
#[test]
#[ignore = "needs a live engine and network"]
fn force_recreate_slow_stop_gets_a_new_container() {
    let p = Project {
        name: format!("hullr-recreate-{}", std::process::id()),
        fixture: "app",
        services: &["web", "worker", "inline"],
        env: vec![],
    };
    let (ok, out) = p.compose(&["up", "-d", "--build"]);
    assert!(ok, "{out}");
    let before = p.container_id("db").expect("db id");
    let (ok, out) = p.compose(&["up", "-d", "--force-recreate", "db"]);
    assert!(ok, "{out}");
    let after = p.container_id("db").expect("db id after recreate");
    assert_ne!(before, after, "recreate must replace the container");
    let (_, ps) = p.compose(&["ps"]);
    assert!(ps.contains("db") && (ps.contains("Up") || ps.contains("running")), "{ps}");
    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
}

/// Data root the live engine uses, matching `Paths::from_env`.
fn hullr_home() -> PathBuf {
    if let Some(p) = std::env::var_os("HULLR_HOME") {
        return p.into();
    }
    #[cfg(target_os = "linux")]
    if unsafe { libc::geteuid() } == 0 {
        return PathBuf::from("/var/lib/hullr");
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".hullr")
}

/// If stop fails, recreate returns that error and keeps the old container.
#[test]
#[ignore = "needs a live engine and network"]
fn force_recreate_returns_stop_error_and_keeps_old_container() {
    let p = Project {
        name: format!("hullr-recreate-fail-{}", std::process::id()),
        fixture: "app",
        services: &["web", "worker", "inline"],
        env: vec![],
    };
    let (ok, out) = p.compose(&["up", "-d", "--build"]);
    assert!(ok, "{out}");
    let before = p.container_id("db").expect("db id");
    let id = p.container_raw_id("db").expect("raw db id");
    let state_path = hullr_home().join("containers").join(&id).join("state.json");
    if !state_path.exists() {
        eprintln!("skipping: container state is not on this host (macOS VM)");
        let _ = p.compose(&["down", "-v"]);
        return;
    }
    let mut st: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let real = st["pid"].as_u64().expect("pid") as u32;
    let mut decoy = Command::new("sleep").arg("300").spawn().unwrap();
    st["pid"] = serde_json::json!(decoy.id());
    std::fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    let (ok, out) = p.compose(&["up", "-d", "--force-recreate", "db"]);
    let _ = decoy.kill();
    let _ = decoy.wait();
    st["pid"] = serde_json::json!(real);
    std::fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    assert!(!ok, "recreate must fail when stop fails:\n{out}");
    assert!(out.contains("did not stop") || out.to_lowercase().contains("stop"), "{out}");
    assert_eq!(p.container_id("db").as_deref(), Some(before.as_str()), "old container must stay");
    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
}

#[test]
#[ignore = "needs a live engine and network"]
fn services_have_their_own_network_namespace() {
    let p = Project {
        name: format!("hullr-net-{}", std::process::id()),
        fixture: "net",
        services: &[],
        env: vec![],
    };
    let (ok, out) = p.compose(&["up", "-d"]);
    assert!(ok, "{out}");
    // Both bind :80; the probe reaches each by name, not via localhost; the
    // joined service shares a's netns and sees a's port on 127.0.0.1.
    p.wait_for_logs(&["probe:from-a:from-b:no-local", "joined:from-a"]);
    // Peers resolve through the embedded DNS server, not /etc/hosts.
    let a = format!("{}-a-1", p.name);
    let (ok, out) = p.run(&["exec", &a, "sh", "-c", "getent hosts b; echo ---; cat /etc/hosts"]);
    assert!(ok, "{out}");
    let (lookup, hosts) = out.split_once("---").expect("separator");
    assert!(lookup.split_whitespace().any(|w| w == "b"), "b did not resolve:\n{out}");
    assert!(!hosts.split_whitespace().any(|w| w == "b" || w.starts_with(&format!("{}-b", p.name))), "peer in /etc/hosts:\n{hosts}");
    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
}

/// A private ssh agent holding one throwaway key.
struct Agent {
    dir: tempfile::TempDir,
    child: std::process::Child,
}

impl Agent {
    /// Start ssh-agent in the foreground and add a fresh key.
    fn start() -> Self {
        let dir = tempfile::Builder::new().prefix("hl").tempdir().unwrap();
        let sock = dir.path().join("a");
        let child = Command::new("ssh-agent").arg("-D").arg("-a").arg(&sock).stdout(std::process::Stdio::null()).spawn().unwrap();
        let key = dir.path().join("k");
        let ok = |c: &mut Command| assert!(c.output().unwrap().status.success());
        ok(Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "hullr-e2e-key", "-f"]).arg(&key));
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        ok(Command::new("ssh-add").arg(&key).env("SSH_AUTH_SOCK", &sock));
        Agent { dir, child }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "needs a live engine, network and ssh-agent"]
fn every_feature_builds_and_runs() {
    let agent = Agent::start();
    let p = Project {
        name: format!("hullr-full-{}", std::process::id()),
        fixture: "full",
        services: &["full", "child"],
        env: vec![
            ("HULLR_E2E_TOKEN", "e2e-secret-value".into()),
            ("SSH_AUTH_SOCK", agent.dir.path().join("a").display().to_string()),
        ],
    };
    for build in [&["build"][..], &["up", "-d", "--build"][..]] {
        let (ok, out) = p.compose(build);
        assert!(ok, "{out}");
        assert!(!out.contains("e2e-secret-value"), "secret shown:\n{out}");
    }
    p.wait_for_logs(&["full-ok base-ok", "onbuild-ok", "include-ok"]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !p.compose(&["ps"]).1.contains("(healthy)") {
        assert!(Instant::now() < deadline, "{}", p.compose(&["ps"]).1);
        std::thread::sleep(Duration::from_millis(300));
    }
    let (ok, out) = p.compose(&["down", "-v"]);
    assert!(ok, "{out}");
}
