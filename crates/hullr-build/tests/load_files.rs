//! Loading Dockerfiles from disk: parsing every fixture, and building through
//! the public API into a real `ImageStore` (no runtime or network needed).

use hullr_build::{build, dockerfile, BuildHost};
use hullr_core::{api::ProgressFn, BuildOptions, Error, LogStream, Platform, Result, RunStep};
use hullr_image::{ImageStore, StoredImage};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A fixture path under `tests/fixtures`.
fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(rel)
}

/// A host with a real store that can neither pull nor run.
struct Host(ImageStore);

#[async_trait::async_trait]
impl BuildHost for Host {
    fn store(&self) -> &ImageStore {
        &self.0
    }
    async fn base_image(&self, r: &str, _: Option<&Platform>, _: bool, _: ProgressFn) -> Result<StoredImage> {
        Err(Error::Unsupported(format!("pull {r}")))
    }
    async fn run(
        &self,
        _: &Path,
        _: RunStep,
        _: &Platform,
        _: &(dyn for<'b> Fn(LogStream, &'b [u8]) + Send + Sync),
    ) -> Result<i32> {
        Err(Error::Unsupported("run".into()))
    }
    fn cache_dir(&self) -> PathBuf {
        self.0.root().join("cache")
    }
}

/// A host over a fresh store in a temp dir.
fn host() -> (tempfile::TempDir, Host) {
    let t = tempfile::tempdir().unwrap();
    let h = Host(ImageStore::open(t.path().join("images")).unwrap());
    (t, h)
}

/// Build `opts` with no-op progress.
async fn run(t: &tempfile::TempDir, h: &Host, opts: BuildOptions) -> Result<StoredImage> {
    build(&opts, h, &t.path().join("work"), Arc::new(|_| {})).await
}

/// A directory holding one Dockerfile called `name`.
fn ctx(name: &str, text: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join(name), text).unwrap();
    std::fs::write(t.path().join("f"), "x").unwrap();
    t
}

#[test]
fn every_fixture_parses_with_bom_and_crlf_too() {
    for (rel, stages) in [("app/web/Dockerfile", 2), ("app/worker/Dockerfile.worker", 2), ("scratch/Dockerfile", 2)] {
        let text = std::fs::read_to_string(fixture(rel)).unwrap();
        let plain = dockerfile::parse(&text).unwrap_or_else(|e| panic!("{rel}: {e}"));
        assert_eq!(plain.stages.len(), stages, "{rel}");
        assert_eq!(dockerfile::parse(&format!("\u{feff}{text}")).unwrap(), plain, "{rel} with BOM");
        assert_eq!(dockerfile::parse(&text.replace('\n', "\r\n")).unwrap(), plain, "{rel} with CRLF");
        assert_eq!(dockerfile::parse(text.trim_end()).unwrap(), plain, "{rel} without final newline");
    }
}

#[test]
fn shift_operators_and_quoted_text_are_not_heredocs() {
    for line in [
        r#"RUN echo "$((1 <<2))""#,
        r#"RUN sh -c "echo a <<b""#,
        "RUN echo 'a <<b'",
        r#"RUN echo "quote \" <<b""#,
        r#"RUN ["sh", "-c", "echo <<b"]"#,
        r"RUN echo \<<b",
    ] {
        let df = dockerfile::parse(&format!("FROM x\n{line}\nUSER u\n")).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(df.stages[0].instructions.len(), 2, "{line}");
    }
}

#[test]
fn heredoc_delimiter_forms() {
    for (open, close) in [("<<EOF", "EOF"), ("<<MY-END", "MY-END"), ("<<end.1", "end.1"), ("<<'EOF'", "EOF"), ("<<-\"EOF\"", "\tEOF"), ("cat \"a b\" <<EOF > /x", "EOF")] {
        let df = dockerfile::parse(&format!("FROM x\nRUN {open}\necho hi\n{close}\nUSER u\n")).unwrap_or_else(|e| panic!("{open}: {e}"));
        assert_eq!(df.stages[0].instructions.len(), 2, "{open}");
    }
    let e = dockerfile::parse("FROM x\nRUN <<EOF\nnever closed\n").unwrap_err().to_string();
    assert!(e.contains("line 2") && e.contains("EOF"), "{e}");
}

#[tokio::test]
async fn scratch_fixture_builds_into_a_real_store() {
    let (t, h) = host();
    let opts = BuildOptions {
        context: fixture("scratch"),
        tags: vec!["fixture:1".into()],
        build_args: [("WHO".to_string(), "tests".to_string())].into(),
        ..Default::default()
    };
    let img = run(&t, &h, opts.clone()).await.unwrap();
    assert_eq!(h.0.get("fixture:1").unwrap().info.id, img.info.id);
    assert_eq!(img.info.config.env, ["WHO=tests"]);
    assert_eq!(img.info.config.labels["org.example.name"], "scratch fixture");
    let root = h.0.rootfs(&img).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("out/hello.txt")).unwrap(), "hello\n");
    assert_eq!(std::fs::read_to_string(root.join("generated.txt")).unwrap(), "made for tests\n");
    assert!(!root.join("in").exists(), "earlier stage must not leak");

    let assets = run(&t, &h, BuildOptions { target: Some("assets".into()), build_args: Default::default(), ..opts }).await.unwrap();
    let root = h.0.rootfs(&assets).unwrap();
    assert!(root.join("in/hello.txt").exists() && !root.join("in/skip.txt").exists(), ".dockerignore applies");
}

#[tokio::test]
async fn dockerfile_path_forms() {
    let (t, h) = host();
    let c = ctx("Custom.dockerfile", "FROM scratch\nLABEL from=custom\n");
    std::fs::write(c.path().join("Dockerfile"), "FROM scratch\nLABEL from=default\n").unwrap();
    let base = BuildOptions { context: c.path().to_path_buf(), ..Default::default() };
    for (dockerfile, want) in [
        (None, "default"),
        (Some(PathBuf::from("Custom.dockerfile")), "custom"),
        (Some(c.path().join("Custom.dockerfile")), "custom"),
    ] {
        let img = run(&t, &h, BuildOptions { dockerfile, ..base.clone() }).await.unwrap();
        assert_eq!(img.info.config.labels["from"], want);
    }
    let inline = Some("FROM scratch\nLABEL from=inline\nCOPY f /f\n".to_string());
    let img = run(&t, &h, BuildOptions { dockerfile_inline: inline, ..base }).await.unwrap();
    assert_eq!(img.info.config.labels["from"], "inline", "inline text wins over the file on disk");
}

#[tokio::test]
async fn edits_to_the_dockerfile_are_picked_up() {
    let (t, h) = host();
    let c = ctx("Dockerfile", "FROM scratch\nCOPY f /one\n");
    let o = BuildOptions { context: c.path().to_path_buf(), ..Default::default() };
    run(&t, &h, o.clone()).await.unwrap();
    std::fs::write(c.path().join("Dockerfile"), "FROM scratch\nCOPY f /two\n").unwrap();
    let img = run(&t, &h, o).await.unwrap();
    let root = h.0.rootfs(&img).unwrap();
    assert!(root.join("two").exists() && !root.join("one").exists());
}

#[tokio::test]
async fn broken_dockerfiles_give_useful_errors() {
    let (t, h) = host();
    for (text, want) in [
        ("", "no FROM"),
        ("FROM scratch\nFORM x\n", "line 2"),
        ("RUN echo hi\nFROM scratch\n", "before the first FROM"),
        ("FROM scratch\nCOPY missing /x\n", "missing"),
    ] {
        let c = ctx("Dockerfile", text);
        let o = BuildOptions { context: c.path().to_path_buf(), ..Default::default() };
        let e = run(&t, &h, o).await.unwrap_err().to_string();
        assert!(e.contains(want), "{text:?} gave {e:?}");
    }
    let empty = tempfile::tempdir().unwrap();
    let o = BuildOptions { context: empty.path().to_path_buf(), ..Default::default() };
    assert!(run(&t, &h, o).await.unwrap_err().to_string().contains("cannot read Dockerfile"));
}
