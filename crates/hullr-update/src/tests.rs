use super::*;
use std::os::unix::fs::PermissionsExt;

/// Build a release-shaped `.tar.gz` holding `files` under one top folder.
fn archive(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    for (path, data, mode) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(*mode);
        h.set_cksum();
        b.append_data(&mut h, format!("hullr-v9.9.9-test/{path}"), *data)
            .unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

#[test]
fn versions_parse_and_compare() {
    assert_eq!(Version::parse("v1.2.3"), Some(Version(1, 2, 3)));
    assert_eq!(Version::parse("0.10.0-rc.1+abc"), Some(Version(0, 10, 0)));
    assert_eq!(Version::parse("2"), Some(Version(2, 0, 0)));
    assert_eq!(Version::parse("latest"), None);
    assert_eq!(Version::parse(""), None);
    assert!(Version(0, 10, 0) > Version(0, 9, 9));
    assert!(Version(1, 0, 0) > Version(0, 99, 99));
    assert_eq!(Version(1, 2, 3).to_string(), "1.2.3");
    assert_eq!(Version::current().to_string(), CURRENT);
}

#[test]
fn parses_github_release() {
    let json = r#"{"tag_name":"v0.3.1","html_url":"https://github.com/faulker/hullr/releases/tag/v0.3.1",
        "assets":[{"name":"checksums-sha256.txt","browser_download_url":"https://x/c","size":1}]}"#;
    let r = parse_release(json).unwrap();
    assert_eq!(r.version, Version(0, 3, 1));
    assert_eq!(r.tag, "v0.3.1");
    assert_eq!(r.assets[0].name, "checksums-sha256.txt");
    assert!(parse_release(r#"{"tag_name":"nightly","html_url":""}"#).is_err());
    assert!(parse_release("not json").is_err());
}

#[test]
fn finds_checksums() {
    let sums = "AABB  hullr-v1.0.0-x86_64-unknown-linux-gnu.tar.gz\nccdd *hullr-v1.0.0-aarch64-apple-darwin.tar.gz\n";
    assert_eq!(
        find_checksum(sums, "hullr-v1.0.0-x86_64-unknown-linux-gnu.tar.gz").as_deref(),
        Some("aabb")
    );
    assert_eq!(
        find_checksum(sums, "hullr-v1.0.0-aarch64-apple-darwin.tar.gz").as_deref(),
        Some("ccdd")
    );
    assert_eq!(find_checksum(sums, "other.tar.gz"), None);
}

#[test]
fn asset_names_match_the_release_workflow() {
    assert_eq!(
        asset_name("v1.2.3", "aarch64-apple-darwin"),
        "hullr-v1.2.3-aarch64-apple-darwin.tar.gz"
    );
    assert!(
        target().is_some(),
        "every CI target has a published archive"
    );
}

#[test]
fn destinations_stay_inside_the_install() {
    let exe = Path::new("/opt/hullr/bin/hullr");
    assert_eq!(
        destination(Path::new("bin/hullr"), exe),
        Some(exe.to_path_buf())
    );
    assert_eq!(
        destination(Path::new("share/hullr/vm/kernel"), exe),
        Some(PathBuf::from("/opt/hullr/share/hullr/vm/kernel"))
    );
    assert_eq!(destination(Path::new("README.md"), exe), None);
    assert_eq!(destination(Path::new("share/../../etc/passwd"), exe), None);
    assert_eq!(destination(Path::new("bin/other"), exe), None);
}

#[test]
fn installs_binary_and_vm_files() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("hullr");
    std::fs::write(&exe, b"old").unwrap();
    let bytes = archive(&[
        ("README.md", b"readme", 0o644),
        ("bin/hullr", b"new binary", 0o700),
        ("share/hullr/vm/kernel", b"kernel", 0o644),
    ]);
    install_archive(&bytes, &exe).unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), b"new binary");
    assert_eq!(
        std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        std::fs::read(dir.path().join("share/hullr/vm/kernel")).unwrap(),
        b"kernel"
    );
    assert!(!dir.path().join("README.md").exists());
    // No temporary files are left behind.
    assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 1);
}

#[test]
fn archive_without_binary_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("bin/hullr");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"old").unwrap();
    let bytes = archive(&[("share/hullr/vm/kernel", b"kernel", 0o644)]);
    let err = install_archive(&bytes, &exe).unwrap_err().to_string();
    assert!(err.contains("no bin/hullr"), "{err}");
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    assert!(!dir.path().join("share/hullr/vm/kernel").exists());
    assert!(!dir.path().join("share/hullr/vm/.kernel.update").exists());
}

#[test]
fn garbage_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("hullr");
    assert!(install_archive(b"not an archive", &exe).is_err());
}

#[test]
fn extracts_only_vm_files() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("vm");
    let bytes = archive(&[
        ("bin/hullr", b"binary", 0o755),
        ("share/hullr/vm/kernel", b"kernel", 0o644),
        ("share/hullr/vm/initrd", b"initrd", 0o644),
        ("share/hullr/vm/versions.txt", b"v", 0o644),
    ]);
    extract_vm_files(&bytes, &out).unwrap();
    assert_eq!(std::fs::read(out.join("kernel")).unwrap(), b"kernel");
    assert_eq!(std::fs::read(out.join("initrd")).unwrap(), b"initrd");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
}

#[test]
fn installs_vm_files_atomically_and_prunes_old_versions() {
    let dir = tempfile::tempdir().unwrap();
    let boot = dir.path().join("boot");
    let old = boot.join("0.0.1");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("kernel"), b"old").unwrap();
    let dest = boot.join("0.0.2");

    // An archive without the VM leaves nothing behind.
    let bad = archive(&[("bin/hullr", b"binary", 0o755)]);
    let err = install_vm_files(&bad, &dest).unwrap_err().to_string();
    assert!(err.contains("no VM kernel"), "{err}");
    assert!(!dest.exists());
    assert_eq!(std::fs::read_dir(&boot).unwrap().count(), 1);

    let good = archive(&[
        ("share/hullr/vm/kernel", b"kernel", 0o644),
        ("share/hullr/vm/initrd", b"initrd", 0o644),
    ]);
    install_vm_files(&good, &dest).unwrap();
    assert_eq!(std::fs::read(dest.join("kernel")).unwrap(), b"kernel");
    assert!(!old.exists());
    assert_eq!(std::fs::read_dir(&boot).unwrap().count(), 1);
}

#[test]
fn status_busy() {
    assert!(Status::Checking.busy());
    assert!(!Status::Idle.busy());
    assert!(!Status::Failed("x".into()).busy());
}

/// Downloads the real latest release and installs it into a temp folder.
#[tokio::test]
#[ignore = "needs network access to GitHub"]
async fn installs_latest_release_from_github() {
    let rel = latest().await.unwrap().expect("a published release");
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("bin/hullr");
    let v = install_to(&rel, exe.clone(), &|m| eprintln!("{m}"))
        .await
        .unwrap();
    assert_eq!(v, rel.version);
    assert!(std::fs::metadata(&exe).unwrap().len() > 1_000_000);
    if cfg!(target_os = "macos") {
        assert!(dir.path().join("share/hullr/vm/kernel").is_file());
    }
}

/// Write an executable `sh` script that stands in for `hullr`.
fn fake_hullr(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("hullr");
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[tokio::test]
async fn run_cli_streams_lines_and_passes_flags() {
    let dir = tempfile::tempdir().unwrap();
    let exe = fake_hullr(
        dir.path(),
        "echo \"args: $*\"\necho stopping >&2\necho done",
    );
    let lines = std::sync::Mutex::new(Vec::new());
    run_cli(&exe, &|l| lines.lock().unwrap().push(l))
        .await
        .unwrap();
    let lines = lines.into_inner().unwrap();
    assert!(
        lines.contains(&"args: update --yes --no-color".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"stopping".to_string()) && lines.contains(&"done".to_string()));
}

#[tokio::test]
async fn run_cli_failure_reports_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let exe = fake_hullr(
        dir.path(),
        "echo working\necho 'Error: permission denied' >&2\nexit 1",
    );
    let err = run_cli(&exe, &|_| {}).await.unwrap_err().to_string();
    assert_eq!(err, "permission denied");
    // stdout written after stderr must not mask the error.
    let exe = fake_hullr(
        dir.path(),
        "echo 'Error: disk full' >&2\nsleep 0.1\necho trailing\nexit 1",
    );
    assert_eq!(
        run_cli(&exe, &|_| {}).await.unwrap_err().to_string(),
        "disk full"
    );
    // With no stderr, the last stdout line is used.
    let exe = fake_hullr(dir.path(), "echo 'Error: only stdout'\nexit 1");
    assert_eq!(
        run_cli(&exe, &|_| {}).await.unwrap_err().to_string(),
        "only stdout"
    );
    let exe = fake_hullr(dir.path(), "exit 3");
    assert!(run_cli(&exe, &|_| {})
        .await
        .unwrap_err()
        .to_string()
        .contains("exited"));
}

#[test]
fn notes_mention_services() {
    assert!(service_note().contains("restart"));
    assert!(restart_hint().contains("TUI or GUI"));
}

#[tokio::test]
#[ignore = "needs network access to GitHub"]
async fn fetches_vm_files_of_latest_release() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let rel = latest().await.unwrap().expect("a published release");
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("boot").join(rel.tag.trim_start_matches('v'));
    fetch_vm_files(&rel.tag, &dest, &|m| eprintln!("{m}")).await.unwrap();
    assert!(std::fs::metadata(dest.join("kernel")).unwrap().len() > 1_000_000);
    assert!(std::fs::metadata(dest.join("initrd")).unwrap().len() > 1_000_000);
}
