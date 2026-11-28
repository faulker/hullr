//! Remote `ADD` sources: HTTP(S) URLs and git repositories.

use crate::fsutil::{resolve_in_root, rm_rf};
use hullr_core::{Context, Error, Result};
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A fetched source, ready to be copied.
#[derive(Debug, Clone)]
pub struct Remote {
    /// Downloaded file, or directory for git.
    pub path: PathBuf,
    /// File name taken from the URL; may be empty.
    pub name: String,
    /// Content identity for the build cache.
    pub id: String,
    pub mtime: Option<SystemTime>,
}

/// What to fetch, and the scratch directory to fetch it into.
pub struct Request<'a> {
    pub source: &'a str,
    pub checksum: Option<&'a str>,
    pub keep_git_dir: bool,
    pub dir: &'a Path,
    /// ssh agent socket for git over ssh.
    pub agent: Option<&'a Path>,
}

/// A git source: `<url>[#<ref>[:<subdir>]]`.
#[derive(Debug, PartialEq, Eq)]
struct GitUrl {
    url: String,
    reference: Option<String>,
    subdir: Option<String>,
}

/// Parse a git source; None when `s` is not one.
fn git_url(s: &str) -> Option<GitUrl> {
    let (url, frag) = match s.split_once('#') {
        Some((u, f)) => (u, f),
        None => (s, ""),
    };
    let http = url.starts_with("http://") || url.starts_with("https://");
    // `user@host:path`, as git and Docker read it.
    let scp = !url.contains("://")
        && url.split_once(':').is_some_and(|(host, path)| {
            !path.is_empty() && host.split_once('@').is_some_and(|(u, h)| !u.is_empty() && !h.is_empty() && !host.contains('/'))
        });
    if !(url.starts_with("git://") || url.starts_with("ssh://") || scp || (http && url.ends_with(".git"))) {
        return None;
    }
    let (r, sub) = frag.split_once(':').unwrap_or((frag, ""));
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    Some(GitUrl { url: url.into(), reference: some(r), subdir: some(sub) })
}

/// Is this ADD source fetched from somewhere else?
pub fn is_remote(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://") || git_url(s).is_some()
}

/// Fetch a URL or git source.
pub async fn fetch(req: &Request<'_>) -> Result<Remote> {
    std::fs::create_dir_all(req.dir).context("create download dir")?;
    match git_url(req.source) {
        Some(g) => git(&g, req, "https:http:ssh:git").await,
        None => http(req).await,
    }
}

/// Download over HTTP and verify the checksum.
async fn http(req: &Request<'_>) -> Result<Remote> {
    let path = req.dir.join("file");
    let modified = hullr_image::fetch::download(req.source, &path).await?;
    if let Some(want) = req.checksum {
        verify(&path, want)?;
    }
    let no_query = req.source.split(['?', '#']).next().unwrap_or("");
    let after_host = no_query.split_once("://").and_then(|(_, r)| r.split_once('/')).map(|(_, p)| p).unwrap_or("");
    let name = after_host.rsplit('/').next().unwrap_or("").to_string();
    if name == ".." || name == "." {
        return Err(Error::Build(format!("bad file name in URL {}", req.source)));
    }
    let id = format!("http:{name}:{}", hash::<Sha256>(&path)?);
    Ok(Remote { path, name, id, mtime: modified.map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)) })
}

/// Hex digest of a file.
fn hash<D: Digest>(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p).context(format!("read {}", p.display()))?;
    let mut h = D::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex::encode(h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// Check a file against `algo:hex`.
fn verify(p: &Path, want: &str) -> Result<()> {
    let (algo, hex) = want.split_once(':').ok_or_else(|| Error::Build(format!("bad --checksum '{want}' (want sha256:<hex>)")))?;
    let got = match algo {
        "sha256" => hash::<Sha256>(p)?,
        "sha384" => hash::<Sha384>(p)?,
        "sha512" => hash::<Sha512>(p)?,
        o => return Err(Error::Build(format!("unsupported --checksum algorithm '{o}'"))),
    };
    if !got.eq_ignore_ascii_case(hex) {
        return Err(Error::Build(format!("checksum mismatch: expected {want}, got {algo}:{got}")));
    }
    Ok(())
}

/// Run git in `dir`, isolated from the user's configuration.
async fn run_git(dir: &Path, agent: Option<&Path>, protocols: &str, args: &[&str]) -> Result<String> {
    let known = dir.join("known_hosts");
    let mut cmd = tokio::process::Command::new("git");
    // Never the daemon's own agent.
    match agent {
        Some(a) => cmd.env("SSH_AUTH_SOCK", a),
        None => cmd.env_remove("SSH_AUTH_SOCK"),
    };
    let out = cmd
        .args(["-c", "core.hooksPath=/dev/null", "-c", "advice.detachedHead=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", protocols)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env(
            "GIT_SSH_COMMAND",
            format!("ssh -F /dev/null -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o 'UserKnownHostsFile={}'", known.display()),
        )
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Error::Build("ADD from a git repository needs the 'git' program, which is not installed".into()),
            _ => Error::Build(format!("run git: {e}")),
        })?;
    if !out.status.success() {
        return Err(Error::Build(format!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Check out a git source.
async fn git(g: &GitUrl, req: &Request<'_>, protocols: &str) -> Result<Remote> {
    let reference = g.reference.as_deref().unwrap_or("HEAD");
    if reference.starts_with('-') || g.url.starts_with('-') || reference.chars().any(|c| c.is_whitespace() || c.is_control() || c == ':' || c == '+') {
        return Err(Error::Build(format!("bad git reference in '{}'", req.source)));
    }
    let repo = req.dir.join("repo");
    std::fs::create_dir_all(&repo)?;
    let run = |args: &'static [&'static str]| run_git(&repo, req.agent, protocols, args);
    run(&["init", "-q"]).await?;
    run_git(&repo, req.agent, protocols, &["remote", "add", "--", "origin", &g.url]).await?;
    // A shallow fetch handles branches, tags and (on most servers) full
    // commit ids; anything else needs the whole history.
    let shallow = run_git(&repo, req.agent, protocols, &["fetch", "-q", "--depth", "1", "--no-tags", "--", "origin", reference]).await;
    let commit = match shallow {
        Ok(_) => run(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"]).await?,
        Err(first) => {
            run(&["fetch", "-q", "--tags", "--", "origin", "+refs/heads/*:refs/remotes/origin/*"]).await.map_err(|_| first)?;
            run_git(&repo, req.agent, protocols, &["rev-parse", "--verify", "--end-of-options", &format!("{reference}^{{commit}}")])
                .await
                .map_err(|_| Error::Build(format!("git reference '{reference}' not found in {}", g.url)))?
        }
    };
    if let Some(want) = req.checksum {
        let hex = want.to_ascii_lowercase();
        if hex.len() < 7 || !commit.starts_with(&hex) {
            return Err(Error::Build(format!("checksum mismatch: expected commit {want}, got {commit}")));
        }
    }
    run_git(&repo, req.agent, protocols, &["checkout", "-q", "--detach", &commit]).await?;
    if repo.join(".gitmodules").exists() {
        run(&["submodule", "update", "-q", "--init", "--recursive", "--depth", "1"]).await?;
    }
    let _ = std::fs::remove_file(repo.join("known_hosts"));
    if !req.keep_git_dir {
        remove_git_dirs(&repo)?;
    }
    let path = match &g.subdir {
        Some(s) => resolve_in_root(&repo, s, true)?,
        None => repo,
    };
    if !path.is_dir() {
        return Err(Error::Build(format!("'{}' is not a directory in {}", g.subdir.as_deref().unwrap_or("."), g.url)));
    }
    let id = format!("git:{commit}:{}:{}", g.subdir.as_deref().unwrap_or(""), req.keep_git_dir);
    Ok(Remote { path, name: String::new(), id, mtime: None })
}

/// Remove `.git` here and in submodules.
fn remove_git_dirs(dir: &Path) -> Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        let p = e.path();
        let is_dir = e.file_type()?.is_dir();
        if e.file_name() == ".git" {
            if is_dir {
                rm_rf(&p);
            } else {
                std::fs::remove_file(&p)?;
            }
        } else if is_dir {
            remove_git_dirs(&p)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn recognises_sources() {
        let g = |s: &str| git_url(s).map(|g| (g.url, g.reference, g.subdir));
        let o = |s: &str| Some(s.to_string());
        assert_eq!(g("https://h/a.git#v1:sub/d"), Some(("https://h/a.git".into(), o("v1"), o("sub/d"))));
        assert_eq!(g("git@github.com:a/b.git"), Some(("git@github.com:a/b.git".into(), None, None)));
        assert_eq!(g("ssh://git@h/a#:d"), Some(("ssh://git@h/a".into(), None, o("d"))));
        assert!(g("git://h/a").is_some());
        for s in ["https://h/a.tgz", "dir/a.git", "a@b", "./git@h:x/y", "C:x"] {
            assert!(g(s).is_none(), "{s}");
        }
        assert!(is_remote("http://h/f") && !is_remote("ftp://h/f") && !is_remote("local"));
    }

    /// Serve canned responses by path on localhost.
    fn server() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut c = c;
                let mut buf = [0u8; 4096];
                let n = c.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req.split(' ').nth(1).unwrap_or("").split('?').next().unwrap().to_string();
                let r = match path.as_str() {
                    "/d/file.txt" => "HTTP/1.1 200 OK\r\nLast-Modified: Tue, 15 Nov 1994 08:12:31 GMT\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_string(),
                    "/moved.txt" => "HTTP/1.1 302 Found\r\nLocation: /d/file.txt\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                };
                let _ = c.write_all(r.as_bytes());
            }
        });
        base
    }

    #[tokio::test]
    async fn http_downloads() {
        let base = server();
        let t = tempfile::tempdir().unwrap();
        let get = |path: &str, sum: Option<&'static str>| {
            let (src, dir) = (format!("{base}{path}"), t.path().join(path.replace('/', "_")));
            async move { fetch(&Request { source: &src, checksum: sum, keep_git_dir: false, dir: &dir, agent: None }).await }
        };
        const GOOD: &str = "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let r = get("/d/file.txt?x=1", Some(GOOD)).await.unwrap();
        assert_eq!((r.name.as_str(), std::fs::read_to_string(&r.path).unwrap().as_str()), ("file.txt", "hello"));
        assert_eq!(r.mtime.unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), 784887151);
        let r = get("/moved.txt", None).await.unwrap();
        assert_eq!(r.name, "moved.txt");
        for (path, sum, want) in [
            ("/gone", None, "404"),
            ("/d/file.txt", Some("sha256:00"), "mismatch"),
            ("/d/file.txt", Some("md5:00"), "algorithm"),
        ] {
            let e = get(path, sum).await.unwrap_err().to_string();
            assert!(e.contains(want), "{e}");
        }
    }

    /// Make a repo with a tag and a second commit; None without git.
    fn repo(dir: &Path) -> Option<String> {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            eprintln!("skipped: git is not installed");
            return None;
        }
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(o.status.success(), "{args:?} {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("sub/f"), "one").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "1"]);
        git(&["tag", "v1"]);
        let first = git(&["rev-parse", "HEAD"]);
        std::fs::write(dir.join("sub/f"), "two").unwrap();
        git(&["commit", "-qam", "2"]);
        Some(first)
    }

    #[tokio::test]
    async fn git_checkouts() {
        let t = tempfile::tempdir().unwrap();
        let origin = t.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        let Some(first) = repo(&origin) else { return };
        let url = format!("file://{}", origin.display());
        let mut n = 0;
        let mut get = |r: Option<&str>, sub: Option<&str>, sum: Option<&str>, keep: bool| {
            n += 1;
            let dir = t.path().join(format!("c{n}"));
            std::fs::create_dir(&dir).unwrap();
            let g = GitUrl { url: url.clone(), reference: r.map(Into::into), subdir: sub.map(Into::into) };
            let sum = sum.map(str::to_string);
            async move { git(&g, &Request { source: "src", checksum: sum.as_deref(), keep_git_dir: keep, dir: &dir, agent: None }, "file").await }
        };
        let read = |r: &Remote, f: &str| std::fs::read_to_string(r.path.join(f)).unwrap();
        let head = get(None, None, None, false).await.unwrap();
        assert_eq!(read(&head, "sub/f"), "two");
        assert!(!head.path.join(".git").exists());
        assert!(get(Some("main"), None, None, true).await.unwrap().path.join(".git").exists());
        let v1 = get(Some("v1"), Some("sub"), None, false).await.unwrap();
        assert_eq!(read(&v1, "f"), "one");
        assert_ne!(v1.id, head.id);
        // A short commit id cannot be fetched shallowly.
        assert_eq!(read(&get(Some(&first[..8]), None, Some(&first), false).await.unwrap(), "sub/f"), "one");
        assert!(get(None, None, Some(&first), false).await.unwrap_err().to_string().contains("mismatch"));
        assert!(get(Some("nope"), None, None, false).await.is_err());
        assert!(get(None, Some("missing"), None, false).await.is_err());
        for r in ["--upload-pack=touch x", "-x", "a b", "+x", "a:b"] {
            assert!(get(Some(r), None, None, false).await.unwrap_err().to_string().contains("bad git reference"), "{r}");
        }
    }

    #[tokio::test]
    async fn local_git_protocols_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let origin = t.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        if repo(&origin).is_none() {
            return;
        }
        let g = GitUrl { url: format!("ext::sh -c 'touch {}/pwned'", t.path().display()), reference: None, subdir: None };
        let dir = t.path().join("c");
        std::fs::create_dir(&dir).unwrap();
        let r = git(&g, &Request { source: "s", checksum: None, keep_git_dir: false, dir: &dir, agent: None }, "https:http:ssh:git").await;
        assert!(r.is_err() && !t.path().join("pwned").exists());
    }
}
