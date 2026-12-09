//! Self-update from GitHub releases (https://github.com/faulker/hullr).
//!
//! `check` asks GitHub for the latest release and returns it when it is newer
//! than this build. `install` downloads the archive for this platform, checks
//! it against the release's `checksums-sha256.txt`, and swaps the files in
//! place: the binary at `current_exe()` and, on macOS, the VM kernel and
//! initrd at `<exe dir>/../share/hullr/vm`.
//!
//! `fetch_vm_files` pulls just the VM kernel and initrd of this version's
//! release, for macOS installs that only have the bare binary.
//!
//! This is host-local work, so it does not go through `hullr_core::Api` (on
//! macOS the engine lives in the VM, which must not update the host).

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// The GitHub repository releases come from.
pub const REPO: &str = "faulker/hullr";
/// The version of this build (CI stamps it from the release tag).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const CHECKSUMS: &str = "checksums-sha256.txt";

/// A plain `MAJOR.MINOR.PATCH` version, compared numerically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// Parse `1.2.3` or `v1.2.3`; pre-release and build suffixes are ignored.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches('v');
        let core = s.split(['-', '+']).next()?;
        let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
        let v = Version(
            it.next()??,
            it.next().flatten().unwrap_or(0),
            it.next().flatten().unwrap_or(0),
        );
        Some(v)
    }

    /// The version of this build.
    pub fn current() -> Version {
        Version::parse(CURRENT).unwrap_or(Version(0, 0, 0))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A downloadable file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

/// A published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    /// The release's page on GitHub (notes, assets).
    pub url: String,
    pub assets: Vec<Asset>,
}

/// Where a front end's update section is at. Shared by the TUI and GUI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    /// Not checked yet.
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(Release),
    /// Installed; takes effect when hullr is restarted.
    Installed(Version),
    Failed(String),
}

impl Status {
    /// True while a check or install is running.
    pub fn busy(&self) -> bool {
        matches!(self, Status::Checking | Status::Installing(_))
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Turn the GitHub API's release JSON into a [`Release`].
pub fn parse_release(json: &str) -> Result<Release> {
    let r: GhRelease = serde_json::from_str(json).context("unexpected reply from GitHub")?;
    let version = Version::parse(&r.tag_name)
        .ok_or_else(|| anyhow!("release tag '{}' is not a version", r.tag_name))?;
    Ok(Release {
        version,
        tag: r.tag_name,
        url: r.html_url,
        assets: r.assets,
    })
}

/// The release target triple for this build, or `None` when no prebuilt
/// archive is published for it.
pub fn target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else {
        None
    }
}

/// The archive name the release workflow publishes for `target`.
pub fn asset_name(tag: &str, target: &str) -> String {
    format!("hullr-{tag}-{target}.tar.gz")
}

/// Find the sha256 for `name` in `shasum -a 256` output.
pub fn find_checksum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        // shasum marks binary mode with a leading '*'.
        let file = file.trim_start().trim_start_matches('*');
        (file == name).then(|| hash.to_ascii_lowercase())
    })
}

/// What to tell the user after an install. `hullr update` restarts the
/// daemon or VM itself; only open TUI or GUI windows keep the old version.
pub fn restart_hint() -> &'static str {
    "Restart any open hullr TUI or GUI to use it."
}

/// What an update does to running services, for confirm prompts.
pub fn service_note() -> &'static str {
    if cfg!(target_os = "macos") {
        "The hullr VM restarts, so running containers stop (ones with a restart policy come back)."
    } else {
        "A running hullr daemon restarts; containers keep running."
    }
}

/// Run `exe update --yes` and pass each line it prints to `note`. This is
/// how the TUI and GUI update: the CLI stops and restarts the daemon or VM
/// they are connected to. On failure the error is the last stderr line (or the last
/// stdout line when stderr was empty).
pub async fn run_cli(exe: &Path, note: &(dyn Fn(String) + Send + Sync)) -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut child = tokio::process::Command::new(exe)
        .args(["update", "--yes", "--no-color"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot run {}", exe.display()))?;
    let mut out = BufReader::new(child.stdout.take().context("no stdout")?).lines();
    let mut err = BufReader::new(child.stderr.take().context("no stderr")?).lines();
    let (mut out_done, mut err_done) = (false, false);
    // The two pipes interleave nondeterministically, so track each stream's last line
    // separately and report stderr's (where errors go) in preference to stdout's.
    let (mut last_out, mut last_err) = (String::new(), String::new());
    while !(out_done && err_done) {
        let (line, is_err) = tokio::select! {
            l = out.next_line(), if !out_done => (l.unwrap_or(None).or_else(|| { out_done = true; None }), false),
            l = err.next_line(), if !err_done => (l.unwrap_or(None).or_else(|| { err_done = true; None }), true),
        };
        if let Some(l) = line {
            let l = l.trim().to_string();
            if !l.is_empty() {
                if is_err {
                    last_err = l.clone()
                } else {
                    last_out = l.clone()
                }
                note(l);
            }
        }
    }
    let status = child.wait().await.context("waiting for hullr update")?;
    if status.success() {
        return Ok(());
    }
    let last = if last_err.is_empty() {
        last_out
    } else {
        last_err
    };
    let last = last.strip_prefix("Error: ").unwrap_or(&last);
    if last.is_empty() {
        bail!("hullr update exited with {status}");
    }
    bail!("{last}")
}

/// [`run_cli`] with this process's own binary.
pub async fn install_via_cli(note: &(dyn Fn(String) + Send + Sync)) -> Result<()> {
    let exe = std::env::current_exe().context("cannot find the running hullr binary")?;
    run_cli(&exe, note).await
}

/// HTTP client with a generic user agent (GitHub requires one).
fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("hullr-updater/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .context("cannot create HTTP client")
}

/// Fetch the latest release from GitHub. `None` when nothing is published.
pub async fn latest() -> Result<Option<Release>> {
    fetch_release(&format!("https://api.github.com/repos/{REPO}/releases/latest")).await
}

/// Fetch the release tagged `tag`. `None` when there is no such release.
pub async fn release_for(tag: &str) -> Result<Option<Release>> {
    fetch_release(&format!("https://api.github.com/repos/{REPO}/releases/tags/{tag}")).await
}

/// GET one release from the GitHub API. A 404 is `None`.
async fn fetch_release(url: &str) -> Result<Option<Release>> {
    let resp = client()?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .context("cannot reach GitHub")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        bail!("GitHub answered {} for {url}", resp.status());
    }
    let body = resp.text().await.context("cannot read GitHub's reply")?;
    parse_release(&body).map(Some)
}

/// The latest release when it is newer than this build.
pub async fn check() -> Result<Option<Release>> {
    Ok(latest().await?.filter(|r| r.version > Version::current()))
}

/// Download a URL into memory.
async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("cannot download {url}"))?;
    if !resp.status().is_success() {
        bail!("download of {url} failed: {}", resp.status());
    }
    Ok(resp
        .bytes()
        .await
        .with_context(|| format!("download of {url} was cut off"))?
        .to_vec())
}

/// Download, verify and install `release` over this installation. `note`
/// receives progress messages. Returns the installed version.
pub async fn install(release: &Release, note: &(dyn Fn(String) + Send + Sync)) -> Result<Version> {
    let exe = std::env::current_exe().context("cannot find the running hullr binary")?;
    // Follow symlinks so a linked install replaces the real file.
    let exe = exe.canonicalize().unwrap_or(exe);
    install_to(release, exe, note).await
}

/// [`install`] over the installation whose binary is `exe`.
pub async fn install_to(
    release: &Release,
    exe: PathBuf,
    note: &(dyn Fn(String) + Send + Sync),
) -> Result<Version> {
    let bytes = download_verified(release, note).await?;

    note(format!(
        "Installing into {}",
        exe.parent().unwrap_or(Path::new("/")).display()
    ));
    tokio::task::spawn_blocking(move || install_archive(&bytes, &exe))
        .await
        .context("install task failed")??;
    note(format!("Installed hullr {}", release.version));
    Ok(release.version)
}

/// Download this platform's archive of `release` and check it against the
/// release's checksums. Returns the archive bytes.
async fn download_verified(release: &Release, note: &(dyn Fn(String) + Send + Sync)) -> Result<Vec<u8>> {
    let target = target().ok_or_else(|| {
        anyhow!("no prebuilt hullr is published for this platform; build from source")
    })?;
    let name = asset_name(&release.tag, target);
    let find = |n: &str| release.assets.iter().find(|a| a.name == n);
    let archive = find(&name).ok_or_else(|| anyhow!("release {} has no {name}", release.tag))?;
    let sums =
        find(CHECKSUMS).ok_or_else(|| anyhow!("release {} has no {CHECKSUMS}", release.tag))?;

    let http = client()?;
    note(format!("Downloading {name}"));
    let sums =
        String::from_utf8_lossy(&download(&http, &sums.browser_download_url).await?).into_owned();
    let want =
        find_checksum(&sums, &name).ok_or_else(|| anyhow!("{CHECKSUMS} does not list {name}"))?;
    let bytes = download(&http, &archive.browser_download_url).await?;
    note(format!(
        "Downloaded {:.1} MB, verifying",
        bytes.len() as f64 / 1e6
    ));
    let got = hex::encode(Sha256::digest(&bytes));
    if got != want {
        bail!("checksum mismatch for {name}: expected {want}, got {got}; nothing was changed");
    }

    Ok(bytes)
}

/// The two boot files the macOS VM needs, as they sit in a release archive.
const VM_FILES: [&str; 2] = ["kernel", "initrd"];

/// Download the VM kernel and initrd of hullr `version` into `dest` (the
/// `<root>/vm/boot/<version>` folder). The archive is checked against the
/// release's checksums, unpacked into a temporary sibling of `dest` and
/// renamed into place, so `dest` is either complete or absent. Sibling
/// folders for other versions are removed afterwards.
pub async fn fetch_vm_files(
    version: &str,
    dest: &Path,
    note: &(dyn Fn(String) + Send + Sync),
) -> Result<()> {
    let tag = format!("v{}", version.trim_start_matches('v'));
    let release = release_for(&tag).await?.ok_or_else(|| {
        anyhow!("no hullr release {tag} on GitHub to download the VM from; build it with `vm/build.sh --install`")
    })?;
    let bytes = download_verified(&release, note).await?;
    let dest = dest.to_path_buf();
    tokio::task::spawn_blocking(move || install_vm_files(&bytes, &dest))
        .await
        .context("VM install task failed")??;
    note(format!("Installed the hullr VM files for {tag}"));
    Ok(())
}

/// Unpack the VM files from a release archive into `dest` atomically, then
/// remove sibling version folders.
pub fn install_vm_files(bytes: &[u8], dest: &Path) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("bad VM folder {}", dest.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| io_err(e, "create", parent))?;
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("vm");
    let tmp = parent.join(format!(".{name}.{}.download", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let result = extract_vm_files(bytes, &tmp).and_then(|()| {
        // Another hullr process may have finished first; theirs is as good.
        if dest.is_dir() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Ok(());
        }
        std::fs::rename(&tmp, dest).map_err(|e| io_err(e, "create", dest))
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        return result;
    }
    if let Ok(entries) = std::fs::read_dir(parent) {
        for e in entries.flatten() {
            let p = e.path();
            if p != dest && p.is_dir() && !e.file_name().to_string_lossy().starts_with('.') {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
    Ok(())
}

/// Write `share/hullr/vm/{kernel,initrd}` from a release archive into `dir`.
/// Errors if either is missing.
pub fn extract_vm_files(bytes: &[u8], dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| io_err(e, "create", dir))?;
    let mut found = 0;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in ar.entries().context("the release archive is not a .tar.gz")? {
        let mut entry = entry.context("the release archive is damaged")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("bad path in the release archive")?.into_owned();
        let rel: PathBuf = path.components().skip(1).collect();
        let Some(file) = VM_FILES.iter().find(|f| rel == Path::new("share/hullr/vm").join(f)) else {
            continue;
        };
        let mut data = Vec::new();
        entry.read_to_end(&mut data).context("the release archive is damaged")?;
        let out = dir.join(file);
        write_file(&out, &data, 0o644).map_err(|e| io_err(e, "write", &out))?;
        found += 1;
    }
    if found != VM_FILES.len() {
        bail!("the release archive has no VM kernel and initrd (share/hullr/vm)");
    }
    Ok(())
}

/// Map an archive path (top folder already stripped) to where it goes:
/// `bin/hullr` replaces `exe`, `share/hullr/...` goes to `<exe dir>/../share`.
/// Anything else (README, unknown files) is skipped.
fn destination(rel: &Path, exe: &Path) -> Option<PathBuf> {
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    if rel == Path::new("bin/hullr") {
        return Some(exe.to_path_buf());
    }
    if rel.starts_with("share/hullr") {
        return Some(exe.parent()?.parent()?.join(rel));
    }
    None
}

/// A permission error says what to do about it.
fn io_err(e: std::io::Error, what: &str, path: &Path) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        anyhow!(
            "cannot {what} {}: permission denied (run the update with sudo)",
            path.display()
        )
    } else {
        anyhow!("cannot {what} {}: {e}", path.display())
    }
}

/// Install a release `.tar.gz` over the installation whose binary is `exe`.
/// Every file is written to a temporary name next to its destination first;
/// only when all are written are they renamed into place, the binary last.
pub fn install_archive(bytes: &[u8], exe: &Path) -> Result<()> {
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = stage(bytes, exe, &mut staged);
    if let Err(e) = result {
        for (tmp, _) in &staged {
            let _ = std::fs::remove_file(tmp);
        }
        return Err(e);
    }
    if !staged.iter().any(|(_, dest)| dest == exe) {
        for (tmp, _) in &staged {
            let _ = std::fs::remove_file(tmp);
        }
        bail!("the release archive has no bin/hullr");
    }
    // Binary last, so a failure part way leaves the old binary runnable.
    staged.sort_by_key(|(_, dest)| dest == exe);
    for (tmp, dest) in &staged {
        std::fs::rename(tmp, dest).map_err(|e| io_err(e, "replace", dest))?;
    }
    Ok(())
}

/// Write each archive file to a temporary sibling of its destination.
fn stage(bytes: &[u8], exe: &Path, staged: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in ar
        .entries()
        .context("the release archive is not a .tar.gz")?
    {
        let mut entry = entry.context("the release archive is damaged")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .context("bad path in the release archive")?
            .into_owned();
        // Archives hold one top folder, hullr-<tag>-<target>/.
        let rel: PathBuf = path.components().skip(1).collect();
        let Some(dest) = destination(&rel, exe) else {
            continue;
        };
        let dir = dest
            .parent()
            .ok_or_else(|| anyhow!("bad destination {}", dest.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| io_err(e, "create", dir))?;
        let file_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("hullr");
        let tmp = dir.join(format!(".{file_name}.update"));
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .context("the release archive is damaged")?;
        let mode = if dest == exe {
            0o755
        } else {
            entry.header().mode().unwrap_or(0o644) & 0o777
        };
        write_file(&tmp, &data, mode).map_err(|e| io_err(e, "write", &tmp))?;
        staged.push((tmp, dest));
    }
    Ok(())
}

/// Write `data` to `path` with `mode` and flush it to disk.
fn write_file(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    f.write_all(data)?;
    // The umask may have trimmed the mode.
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    f.sync_all()
}

#[cfg(test)]
mod tests;
