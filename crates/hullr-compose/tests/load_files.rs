//! Loading real compose files from `tests/fixtures`.

use hullr_compose::{load_with_process_env, DependsCondition, Project};
use hullr_core::{ComposeOptions, MountKind};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The sample project's directory.
fn app() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/app").canonicalize().unwrap()
}

/// Load the project in `dir` with an empty process environment.
fn load(dir: &Path) -> hullr_core::Result<Project> {
    load_with_process_env(&ComposeOptions { project_dir: dir.to_path_buf(), ..Default::default() }, &BTreeMap::new())
}

/// Write one file into a fresh directory and load it.
fn load_text(name: &str, text: &str) -> hullr_core::Result<Project> {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join(name), text).unwrap();
    load(t.path())
}

#[test]
fn app_fixture_loads_completely() {
    let p = load(&app()).unwrap();
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    assert_eq!(p.services.keys().collect::<Vec<_>>(), ["web", "worker", "inline", "db"]);

    let web = &p.services["web"];
    assert_eq!(web.ports[0].host_port, 18765, ".env value");
    assert!(web.environment.contains(&"LOG_LEVEL=info".to_string()), "anchor and default");
    assert!(web.environment.contains(&"GREETING=hello hullr".to_string()));
    let web_dir = app().join("web");
    assert_eq!((web.volumes[0].kind, web.volumes[0].source.as_str()), (MountKind::Bind, web_dir.to_str().unwrap()));
    assert!(web.volumes[0].read_only);
    assert_eq!(web.volumes[1].source, "app_data");
    assert_eq!(web.depends_on.len(), 1, "disabled optional dependency is dropped");
    assert_eq!(web.depends_on[0].condition, DependsCondition::Healthy);

    // Build sections must point at files that exist.
    assert!(web.build.as_ref().unwrap().context.join("Dockerfile").is_file());
    let worker = p.services["worker"].build.as_ref().unwrap();
    assert!(worker.dockerfile.as_ref().unwrap().is_file());
    assert_eq!((worker.target.as_deref(), worker.args["WORD"].as_str()), (Some("final"), "from-compose"));
    let inline = p.services["inline"].build.as_ref().unwrap();
    assert!(inline.dockerfile_inline.as_ref().unwrap().starts_with("FROM alpine:3.20\nCMD"));

    let order = p.start_order(&[]).unwrap();
    assert!(order.iter().position(|s| s == "db") < order.iter().position(|s| s == "web"));
    for s in p.services.keys() {
        p.container_spec(s).unwrap();
    }
}

#[test]
fn every_default_name_is_found_in_order() {
    let t = tempfile::tempdir().unwrap();
    // Least preferred first: each new file must win over the previous ones.
    for name in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"] {
        std::fs::write(t.path().join(name), format!("services: {{a: {{image: '{name}'}}}}")).unwrap();
        assert_eq!(load(t.path()).unwrap().services["a"].image.as_deref(), Some(name));
    }
}

#[test]
fn bom_and_crlf_load_identically() {
    let text = std::fs::read_to_string(app().join("docker-compose.yml")).unwrap();
    let env = BTreeMap::from([("WEB_PORT".to_string(), "1".to_string()), ("WHO".to_string(), "x".to_string())]);
    let t = tempfile::tempdir().unwrap();
    let f = t.path().join("docker-compose.yml");
    let opts = ComposeOptions { project_dir: t.path().to_path_buf(), ..Default::default() };
    std::fs::write(&f, &text).unwrap();
    let plain = load_with_process_env(&opts, &env).unwrap();
    for variant in [format!("\u{feff}{text}"), text.replace('\n', "\r\n")] {
        std::fs::write(&f, variant).unwrap();
        assert_eq!(load_with_process_env(&opts, &env).unwrap(), plain);
    }
}

#[test]
fn optional_dependency_rules() {
    let dep = |req: &str| format!("services: {{a: {{image: x, depends_on: {{z: {{condition: service_started, required: {req}}}}}}}}}");
    assert!(load_text("compose.yml", &dep("false")).unwrap().services["a"].depends_on.is_empty());
    assert!(load_text("compose.yml", &dep("true")).unwrap_err().to_string().contains("undefined service 'z'"));
    let present = "services: {a: {image: x, depends_on: {z: {required: false}}}, z: {image: y}}";
    assert_eq!(load_text("compose.yml", present).unwrap().start_order(&[]).unwrap(), ["z", "a"]);
}

#[test]
fn inline_dockerfile_changes_hash_and_conflicts_with_dockerfile() {
    let mk = |s: &str| load_text("compose.yml", &format!("name: p\nservices: {{a: {{build: {{context: /ctx, {s}}}}}}}"));
    let (a, b) = (mk("dockerfile_inline: FROM a").unwrap(), mk("dockerfile_inline: FROM b").unwrap());
    assert_ne!(a.config_hash("a"), b.config_hash("a"));
    assert!(mk("dockerfile: D, dockerfile_inline: FROM a").unwrap_err().to_string().contains("both"));
}

#[test]
fn broken_files_name_the_file_or_service() {
    for (text, want) in [
        ("services:\n  a: [", "docker-compose.yml"),
        ("", "mapping"),
        ("services:\n  a:\n", "'a'"),
        ("services: {a: {image: x}, a: {image: y}}", "duplicate"),
        ("services: {a: {image: x, ports: [nope]}}", "'a'"),
        ("services: {a: {image: '${MISSING:?set me}'}}", "set me"),
    ] {
        let e = load_text("docker-compose.yml", text).unwrap_err().to_string();
        assert!(e.contains(want), "{text:?} gave {e:?}");
    }
}

/// Write files into a fresh directory named `proj` and load the project.
fn load_tree(files: &[(&str, &str)], names: &[&str]) -> (tempfile::TempDir, hullr_core::Result<Project>) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("proj");
    for (n, c) in files {
        let p = dir.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, c).unwrap();
    }
    let opts = ComposeOptions { project_dir: dir, files: names.iter().map(PathBuf::from).collect(), ..Default::default() };
    let p = load_with_process_env(&opts, &BTreeMap::new());
    (t, p)
}

#[test]
fn reset_and_override_tags() {
    let base = "services: {a: {image: x, ports: ['1:1'], command: c, environment: {A: '1', B: '2'}, volumes: [v:/v]}}\nvolumes: {v: }";
    let over = "services:\n  a:\n    ports: !override ['2:2']\n    command: !reset null\n    environment:\n      A: !reset null\n    volumes: !reset []\n";
    let (_t, p) = load_tree(&[("a.yml", base), ("b.yml", over)], &["a.yml", "b.yml"]);
    let p = p.unwrap();
    let a = &p.services["a"];
    assert_eq!(a.ports.iter().map(|p| p.host_port).collect::<Vec<_>>(), [2]);
    assert_eq!((a.command.as_ref(), a.volumes.len()), (None, 0));
    assert_eq!(a.environment, ["B=2"]);
    // A later file adds to what is left; tags in a single file are harmless.
    let (_t, p) = load_tree(&[("a.yml", base), ("b.yml", over), ("c.yml", "services: {a: {ports: ['3:3']}}")], &["a.yml", "b.yml", "c.yml"]);
    assert_eq!(p.unwrap().services["a"].ports.len(), 2);
    let (_t, p) = load_tree(&[("a.yml", "services: {a: {image: x, ports: !reset [], command: !override [z]}}")], &["a.yml"]);
    let p = p.unwrap();
    assert!(p.services["a"].ports.is_empty());
    assert_eq!(p.services["a"].command.as_ref().unwrap(), &["z"]);
}

#[test]
fn extends_same_file_and_other_files() {
    let (t, p) = load_tree(
        &[
            ("compose.yml", "services:\n  web:\n    extends: {file: shared/base.yml, service: mid}\n    environment: {B: own}\n    ports: ['2:2']\n  twin:\n    extends: web\n    image: other\n"),
            ("shared/base.yml", "services:\n  root: {image: x, build: ./ctx, env_file: e.env, volumes: ['./d:/d', 'named:/n'], environment: {A: '${V:-dflt}', B: base}}\n  mid: {extends: {service: root}, ports: ['1:1'], restart: always}\n"),
            ("shared/e.env", "FROM_FILE=1\n"),
        ],
        &[],
    );
    let p = p.unwrap();
    let shared = t.path().join("proj/shared");
    let w = &p.services["web"];
    assert_eq!(w.build.as_ref().unwrap().context, shared.join("ctx"));
    assert_eq!(w.volumes[0].source, shared.join("d").to_str().unwrap());
    assert_eq!(w.volumes[1].source, "proj_named");
    assert_eq!(w.environment, ["FROM_FILE=1", "A=dflt", "B=own"]);
    assert_eq!(w.ports.len(), 2);
    assert_eq!(p.services["twin"].image.as_deref(), Some("other"));
    assert_eq!(p.services["twin"].ports.len(), 2);

    for (yaml, want) in [
        ("services: {a: {extends: b}, b: {extends: a, image: x}}", "a -> b -> a"),
        ("services: {a: {extends: nope}}", "'nope' not found"),
        ("services: {a: {extends: {file: gone.yml, service: x}}}", "gone.yml"),
        ("services: {a: {extends: {file: x.yml}}}", "needs 'service'"),
    ] {
        let e = load_text("compose.yml", yaml).unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn include_projects() {
    let (t, p) = load_tree(
        &[
            ("compose.yml", "include:\n  - db/compose.yml\n  - {path: [x/a.yml, x/b.yml], project_directory: x/dir, env_file: x/v.env}\nservices:\n  web: {image: w, depends_on: [db]}\n"),
            ("db/compose.yml", "include: [deep/c.yml]\nservices:\n  db: {image: 'pg:${TAG}', build: ., environment: [TAG], volumes: ['./data:/d', store:/s]}\nvolumes: {store: }\n"),
            ("db/.env", "TAG=16\n"),
            ("db/deep/c.yml", "services: {deep: {image: d, volumes: ['./q:/q']}}"),
            ("x/a.yml", "services: {x: {image: one, volumes: ['./f:/f']}}"),
            ("x/b.yml", "services: {x: {image: 'two-${N}'}}"),
            ("x/v.env", "N=9\n"),
        ],
        &[],
    );
    let p = p.unwrap();
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    let proj = t.path().join("proj");
    let db = &p.services["db"];
    assert_eq!((db.image.as_deref(), db.environment.as_slice()), (Some("pg:16"), &["TAG=16".to_string()][..]));
    assert_eq!(db.build.as_ref().unwrap().context, proj.join("db"));
    assert_eq!(db.volumes[0].source, proj.join("db/data").to_str().unwrap());
    assert_eq!(db.volumes[1].source, "proj_store");
    assert_eq!(p.services["deep"].volumes[0].source, proj.join("db/deep/q").to_str().unwrap());
    assert_eq!(p.services["x"].image.as_deref(), Some("two-9"));
    assert_eq!(p.services["x"].volumes[0].source, proj.join("x/dir/f").to_str().unwrap());
    assert_eq!(p.start_order(&["web".into()]).unwrap(), ["db", "web"]);

    for (files, want) in [
        (vec![("compose.yml", "include: [o.yml]\nservices: {a: {image: x}}"), ("o.yml", "services: {a: {image: y}}")], "already defined"),
        (vec![("compose.yml", "include: [o.yml]\nservices: {a: {image: x}}"), ("o.yml", "include: [compose.yml]\nservices: {b: {image: y}}")], "include cycle"),
        (vec![("compose.yml", "include: [gone.yml]\nservices: {a: {image: x}}")], "gone.yml"),
    ] {
        let (_t, p) = load_tree(&files, &[]);
        let e = p.unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn build_secrets_and_ssh() {
    let yaml = "services:\n  a:\n    build: {context: ., secrets: [tok, {source: envy, target: /run/secrets/renamed}], ssh: [default, gh=./s.sock]}\nsecrets:\n  tok: {file: ./tok.txt}\n  envy: {environment: E}\n";
    let (t, p) = load_tree(&[("compose.yml", yaml), ("tok.txt", "file-value"), (".env", "E=env-value\n")], &[]);
    let p = p.unwrap();
    let b = p.services["a"].build.as_ref().unwrap();
    assert!(!format!("{p:?}").contains("env-value"), "values are not shown");
    assert_eq!(b.ssh, ["default".to_string(), format!("gh={}", t.path().join("proj/s.sock").display())]);
    let fwd = hullr_core::SshForward { session: "s".into(), ids: vec!["default".into(), "gh".into()] };
    let o = p.build_options("a", b, Some(&fwd)).unwrap();
    let got: Vec<(&str, &[u8])> = o.secrets.iter().map(|s| (s.id.as_str(), s.value.as_slice())).collect();
    assert_eq!(got, [("tok", &b"file-value"[..]), ("renamed", &b"env-value"[..])]);
    assert_eq!(o.ssh.unwrap().ids, ["default", "gh"]);
    let e = load_text("compose.yml", "services: {a: {build: {secrets: [x]}}}").unwrap_err().to_string();
    assert!(e.contains("'x' is not declared"), "{e}");
}
