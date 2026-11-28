//! `RUN --mount=...`: parsing, cache locking and scratch files.

use crate::fsutil::{clean_abs, resolve_in_root, rm_rf};
use hullr_core::{Context, Error, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Bind,
    Cache,
    Tmpfs,
    Secret,
    Ssh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    Shared,
    Private,
    Locked,
}

/// One parsed `--mount`. Unset options are None.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMount {
    pub kind: Type,
    pub target: Option<String>,
    pub source: Option<String>,
    pub from: Option<String>,
    pub id: Option<String>,
    pub env: Option<String>,
    /// Explicit `rw` / `ro`.
    pub read_only: Option<bool>,
    pub required: bool,
    pub sharing: Sharing,
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// Split on commas, keeping `"a,b"` together (the CSV form Docker uses).
fn fields(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// `64m`, `1g`, `100` to bytes.
fn parse_size(s: &str) -> Option<u64> {
    let t = s.to_ascii_lowercase();
    let t = t.trim_end_matches('b').trim_end_matches('i');
    let split = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let n: u64 = t[..split].parse().ok()?;
    let shift = match &t[split..] {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        _ => return None,
    };
    n.checked_mul(1 << shift)
}

impl RunMount {
    /// Parse the text after `--mount=`. `expand` substitutes build variables.
    pub fn parse(raw: &str, expand: &dyn Fn(&str) -> Result<String>) -> Result<Self> {
        let bad = |m: String| Error::Build(format!("RUN --mount={raw}: {m}"));
        let mut m = RunMount {
            kind: Type::Bind,
            target: None,
            source: None,
            from: None,
            id: None,
            env: None,
            read_only: None,
            required: false,
            sharing: Sharing::Shared,
            size: None,
            mode: None,
            uid: None,
            gid: None,
        };
        let mut seen = Vec::new();
        for f in fields(raw) {
            let (k, v) = match f.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), Some(expand(v)?)),
                None => (f.trim().to_ascii_lowercase(), None),
            };
            let text = || v.clone().filter(|v| !v.is_empty()).ok_or_else(|| bad(format!("'{k}' needs a value")));
            let num = |radix: u32| -> Result<u32> {
                let t = text()?;
                u32::from_str_radix(&t, radix).map_err(|_| bad(format!("bad {k} '{t}'")))
            };
            let flag = || match v.as_deref() {
                None | Some("true" | "1") => Ok(true),
                Some("false" | "0") => Ok(false),
                Some(o) => Err(bad(format!("bad {k} '{o}'"))),
            };
            match k.as_str() {
                "type" => {
                    m.kind = match text()?.as_str() {
                        "bind" => Type::Bind,
                        "cache" => Type::Cache,
                        "tmpfs" => Type::Tmpfs,
                        "secret" => Type::Secret,
                        "ssh" => Type::Ssh,
                        o => return Err(bad(format!("unknown mount type '{o}'"))),
                    }
                }
                "target" | "dst" | "destination" => m.target = Some(text()?),
                "source" | "src" => m.source = Some(text()?),
                "from" => m.from = Some(text()?),
                "id" => m.id = Some(text()?),
                "env" => m.env = Some(text()?),
                "ro" | "readonly" => m.read_only = Some(flag()?),
                "rw" | "readwrite" => m.read_only = Some(!flag()?),
                "required" => m.required = flag()?,
                "sharing" => {
                    m.sharing = match text()?.as_str() {
                        "shared" => Sharing::Shared,
                        "private" => Sharing::Private,
                        "locked" => Sharing::Locked,
                        o => return Err(bad(format!("bad sharing '{o}'"))),
                    }
                }
                "size" => {
                    let t = text()?;
                    m.size = Some(parse_size(&t).ok_or_else(|| bad(format!("bad size '{t}'")))?);
                }
                "mode" => m.mode = Some(num(8)?),
                "uid" => m.uid = Some(num(10)?),
                "gid" => m.gid = Some(num(10)?),
                o => return Err(bad(format!("unknown option '{o}'"))),
            }
            seen.push(match k.as_str() {
                "dst" | "destination" => "target".to_string(),
                "src" => "source".into(),
                "readonly" | "rw" | "readwrite" => "ro".into(),
                _ => k,
            });
        }
        let allowed: &[&str] = match m.kind {
            Type::Bind => &["target", "source", "from", "ro"],
            Type::Cache => &["target", "source", "from", "ro", "id", "sharing", "mode", "uid", "gid"],
            Type::Tmpfs => &["target", "size"],
            // `src` is an old spelling of a secret's id.
            Type::Secret => &["target", "source", "id", "env", "required", "mode", "uid", "gid"],
            Type::Ssh => &["target", "id", "required", "mode", "uid", "gid"],
        };
        if let Some(k) = seen.iter().find(|k| *k != "type" && !allowed.contains(&k.as_str())) {
            return Err(bad(format!("'{k}' does not apply to this mount type")));
        }
        if matches!(m.kind, Type::Bind | Type::Cache | Type::Tmpfs) && m.target.is_none() {
            return Err(bad("needs 'target'".into()));
        }
        if m.kind == Type::Secret && m.id.is_none() {
            let base = |t: &String| t.rsplit('/').next().unwrap_or("").to_string();
            m.id = m.source.clone().or_else(|| m.target.as_ref().map(base)).or_else(|| m.env.clone());
            if m.id.as_deref().unwrap_or("").is_empty() {
                return Err(bad("needs 'id'".into()));
            }
        }
        Ok(m)
    }

    /// Absolute container path of the mount.
    pub fn target_path(&self, workdir: &str, default: &str) -> Result<String> {
        let t = self.target.as_deref().unwrap_or(default);
        let abs = if t.starts_with('/') { clean_abs(t) } else { clean_abs(&format!("{workdir}/{t}")) };
        if abs == "/" {
            return Err(Error::Build("RUN --mount cannot target /".into()));
        }
        Ok(abs)
    }
}

/// The `from=` stage named by a raw mount, for working out needed stages.
pub fn from_of(raw: &str) -> Option<String> {
    fields(raw).iter().find_map(|f| f.split_once('=').filter(|(k, _)| k.trim().eq_ignore_ascii_case("from")).map(|(_, v)| v.to_string()))
}

/// An flock held until dropped.
pub struct Lock(#[allow(dead_code)] File);

/// Try to lock `path`; None when someone else holds it.
pub fn try_lock(path: &Path, exclusive: bool) -> Result<Option<Lock>> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .context(format!("open {}", path.display()))?;
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    // SAFETY: valid open fd; released when the file is dropped.
    if unsafe { libc::flock(f.as_raw_fd(), op | libc::LOCK_NB) } == 0 {
        return Ok(Some(Lock(f)));
    }
    let e = std::io::Error::last_os_error();
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return Ok(None);
    }
    Err(e.into())
}

/// Lock and return the directory of cache `id`, calling `seed` with the new
/// directory when it does not exist yet. The bool says it was just created.
pub async fn open_cache(
    root: &Path,
    id: &str,
    sharing: Sharing,
    seed: impl Fn(&Path) -> Result<()>,
) -> Result<(PathBuf, Lock, bool)> {
    std::fs::create_dir_all(root).context("create build cache dir")?;
    let name = hex::encode(Sha256::digest(id.as_bytes()));
    let mut n = 0;
    loop {
        let name = if n == 0 { name.clone() } else { format!("{name}-{n}") };
        let dir = root.join(&name);
        let lock_path = root.join(format!("{name}.lock"));
        // Creating needs the lock alone, so nobody sees a half seeded cache.
        let exclusive = sharing != Sharing::Shared || !dir.exists();
        match try_lock(&lock_path, exclusive)? {
            // Pruned between the check and the lock: start over.
            Some(_) if !exclusive && !dir.exists() => continue,
            Some(lock) => {
                let fresh = !dir.exists();
                if fresh {
                    let tmp = root.join(format!("{name}.tmp"));
                    rm_rf(&tmp);
                    std::fs::create_dir(&tmp)?;
                    seed(&tmp)?;
                    std::fs::rename(&tmp, &dir)?;
                }
                if sharing == Sharing::Shared && exclusive {
                    // Let other shared users in.
                    // SAFETY: converting a lock held on a valid fd.
                    unsafe { libc::flock(lock.0.as_raw_fd(), libc::LOCK_SH) };
                }
                return Ok((dir, lock, fresh));
            }
            None if sharing == Sharing::Private => n += 1,
            None => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// A private directory removed on drop. Secrets prefer memory-backed storage.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Result<Self> {
        Ok(Self(hullr_core::paths::private_temp_dir("hullr-secret").context("create a directory for build secrets")?))
    }

    /// Write a file only we can read.
    pub fn file(&self, name: &str, data: &[u8]) -> Result<PathBuf> {
        let p = self.0.join(name);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p)?;
        std::io::Write::write_all(&mut f, data)?;
        Ok(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        rm_rf(&self.0);
    }
}

/// Paths in a rootfs that the runtime creates only to mount over them.
pub struct Stubs(Vec<PathBuf>);

impl Stubs {
    /// Note which of `targets` (and their parents) do not exist yet.
    pub fn before(root: &Path, targets: &[String]) -> Result<Self> {
        let always = ["/proc", "/sys", "/dev", "/etc/hosts", "/etc/resolv.conf"];
        let mut out = Vec::new();
        for t in always.into_iter().chain(targets.iter().map(String::as_str)) {
            let mut p = resolve_in_root(root, t, true)?;
            while p != root && p.starts_with(root) && std::fs::symlink_metadata(&p).is_err() {
                out.push(p.clone());
                if !p.pop() {
                    break;
                }
            }
        }
        // Deepest first.
        out.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        out.dedup();
        Ok(Self(out))
    }

    /// Remove what was created, unless the step put something there.
    pub fn remove(self) {
        for p in self.0 {
            match std::fs::symlink_metadata(&p) {
                Ok(md) if md.is_dir() => {
                    let _ = std::fs::remove_dir(&p);
                }
                Ok(md) if md.is_file() && md.len() == 0 => {
                    let _ = std::fs::remove_file(&p);
                }
                _ => {}
            }
        }
    }
}

/// Delete every cache nobody is using. `remove` deletes one tree.
pub fn prune_caches(root: &Path, remove: &dyn Fn(&Path) -> Result<()>) -> Result<u64> {
    let mut freed = 0;
    let Ok(rd) = std::fs::read_dir(root) else { return Ok(0) };
    for e in rd.flatten().filter(|e| e.path().is_dir()) {
        let lock = root.join(format!("{}.lock", e.file_name().to_string_lossy()));
        if let Some(_held) = try_lock(&lock, true)? {
            let size = tree_size(&e.path());
            remove(&e.path())?;
            freed += size;
        }
    }
    Ok(freed)
}

/// Total size of the files in a tree.
pub fn tree_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match std::fs::symlink_metadata(e.path()) {
            Ok(md) if md.is_dir() => tree_size(&e.path()),
            Ok(md) => md.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Make a fresh cache directory usable by everyone the mode allows.
pub fn set_mode(p: &Path, mode: u32) -> Result<()> {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).context(format!("chmod {}", p.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<RunMount> {
        RunMount::parse(s, &|v| Ok(v.replace("$V", "val")))
    }

    #[test]
    fn parses_every_type() {
        let m = p("type=cache,target=/c,id=$V,sharing=locked,mode=0700,uid=1,gid=2,from=s,source=/x,ro").unwrap();
        assert_eq!((m.kind, m.id.as_deref(), m.sharing, m.mode, m.uid, m.gid), (Type::Cache, Some("val"), Sharing::Locked, Some(0o700), Some(1), Some(2)));
        assert_eq!(m.read_only, Some(true));
        let m = p("target=/b").unwrap();
        assert_eq!((m.kind, m.read_only), (Type::Bind, None));
        assert_eq!(p("dst=/b,rw").unwrap().read_only, Some(false));
        assert_eq!(p("type=tmpfs,target=/t,size=64m").unwrap().size, Some(64 << 20));
        assert_eq!(p("type=secret,target=/a/tok").unwrap().id.as_deref(), Some("tok"));
        assert_eq!(p("type=secret,env=TOK").unwrap().id.as_deref(), Some("TOK"));
        assert!(p("type=ssh,required").unwrap().required);
        assert_eq!(p("type=bind,\"target=/a,b\"").unwrap().target.as_deref(), Some("/a,b"));
        for bad in [
            "type=nope,target=/x",
            "type=cache",
            "target=/x,bogus=1",
            "type=tmpfs,target=/t,from=x",
            "type=secret",
            "type=cache,target=/c,sharing=x",
            "type=cache,target=/c,mode=9",
            "type=tmpfs,target=/t,size=big",
            "type=bind,target=",
            "type=bind,target=/x,uid=1",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
        assert_eq!(p("target=rel").unwrap().target_path("/w", "").unwrap(), "/w/rel");
        assert!(p("target=/a/..").unwrap().target_path("/", "").is_err());
        assert_eq!(from_of("type=bind,from=st,target=/x").as_deref(), Some("st"));
        assert_eq!(from_of("type=tmpfs,target=/x"), None);
    }

    #[tokio::test]
    async fn cache_sharing_and_prune() {
        let t = tempfile::tempdir().unwrap();
        let seeded = |p: &Path| Ok(std::fs::write(p.join("seed"), "x")?);
        let none = |_: &Path| Ok(());
        let (a, la, fresh) = open_cache(t.path(), "id", Sharing::Shared, seeded).await.unwrap();
        assert!(fresh && a.join("seed").exists());
        let (b, lb, fresh) = open_cache(t.path(), "id", Sharing::Shared, none).await.unwrap();
        assert!(!fresh);
        assert_eq!(a, b, "shared users see one directory");
        let (c, lc, _) = open_cache(t.path(), "id", Sharing::Private, none).await.unwrap();
        assert_ne!(a, c, "private gets its own while busy");
        let rm = |p: &Path| Ok(std::fs::remove_dir_all(p)?);
        assert_eq!(prune_caches(t.path(), &rm).unwrap(), 0, "in use");
        assert!(a.exists());
        let locked = open_cache(t.path(), "id", Sharing::Locked, none);
        assert!(tokio::time::timeout(Duration::from_millis(300), locked).await.is_err(), "locked waits");
        drop((la, lb, lc));
        let (d, ld, _) = open_cache(t.path(), "id", Sharing::Locked, none).await.unwrap();
        assert_eq!(a, d);
        drop(ld);
        assert_eq!(prune_caches(t.path(), &rm).unwrap(), 1);
        assert!(!a.exists() && !c.exists());
    }

    #[test]
    fn stubs_remove_only_what_is_empty() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("run")).unwrap();
        let s = Stubs::before(r, &["/run/secrets/tok".into(), "/made/here".into()]).unwrap();
        std::fs::create_dir_all(r.join("run/secrets")).unwrap();
        std::fs::write(r.join("run/secrets/tok"), "").unwrap();
        std::fs::create_dir_all(r.join("made/here")).unwrap();
        std::fs::write(r.join("made/kept"), "data").unwrap();
        std::fs::create_dir(r.join("proc")).unwrap();
        s.remove();
        assert!(r.join("run").exists() && !r.join("run/secrets").exists() && !r.join("proc").exists());
        assert!(r.join("made/kept").exists() && !r.join("made/here").exists());
    }
}
