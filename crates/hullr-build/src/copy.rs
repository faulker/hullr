//! `COPY` / `ADD` mechanics: source resolution (globs, `.dockerignore`,
//! `--exclude`, `--parents`, heredocs, fetched remotes), destination
//! semantics, and a content digest of the sources for the build cache.

use crate::archive;
use crate::chmod::Chmod;
use crate::fsutil::{clean_abs, resolve_in_root};
use crate::ignore::{glob_component, has_glob_meta, DockerIgnore};
use crate::remote::Remote;
use hullr_core::{Context, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// A heredoc usable as a COPY source: `(name, content)`.
pub type HeredocSrc = (String, String);

pub struct CopyCtx<'a> {
    /// Build context directory, or the rootfs of a `--from` source.
    pub src_root: &'a Path,
    /// Only the build context is filtered by `.dockerignore`.
    pub ignore: Option<&'a DockerIgnore>,
    /// The working rootfs being modified (unused for digests).
    pub dest_root: &'a Path,
    /// Current container WORKDIR (absolute).
    pub workdir: &'a str,
    pub is_add: bool,
    pub opts: CopyOpts,
}

/// Flags of one COPY/ADD, already expanded.
#[derive(Default)]
pub struct CopyOpts {
    pub chmod: Option<Chmod>,
    /// `--exclude` patterns, matched relative to each source.
    pub exclude: DockerIgnore,
    pub parents: bool,
    /// ADD `--unpack`; unset extracts local archives only.
    pub unpack: Option<bool>,
    /// URL and git sources fetched beforehand, by source text.
    pub remotes: HashMap<String, Remote>,
}

/// What a copy wrote: every path created or changed, and the owners that
/// extracted archives recorded (applied unless `--chown` is given).
#[derive(Default)]
pub struct Copied {
    pub touched: Vec<PathBuf>,
    pub owners: Vec<(PathBuf, (u32, u32))>,
}

#[derive(Debug)]
enum Src {
    /// `rel` is relative to the source root; `keep` is the part of it that
    /// `--parents` recreates under the destination.
    Path { abs: PathBuf, rel: String, keep: String },
    Heredoc { name: String, content: String },
    Remote(Remote),
}

fn heredoc_name(src: &str) -> Option<String> {
    let s = src.strip_prefix("<<")?;
    let s = s.strip_prefix('-').unwrap_or(s);
    Some(s.trim_matches(['"', '\'']).to_string())
}

fn is_ignored(ctx: &CopyCtx, rel: &str) -> bool {
    ctx.ignore.map(|i| i.is_ignored(rel)).unwrap_or(false)
}

/// Expand one cleaned pattern to the existing paths it names. `deep` lets a
/// `**` component span directories (only `--parents` allows that).
fn expand_pattern(ctx: &CopyCtx, pat: &str, deep: bool) -> Result<Vec<String>> {
    let mut cur: Vec<String> = vec![String::new()];
    for comp in pat.split('/').filter(|c| !c.is_empty()) {
        let mut next = Vec::new();
        for dir in &cur {
            let join = |n: &str| if dir.is_empty() { n.to_string() } else { format!("{dir}/{n}") };
            if deep && comp == "**" {
                next.push(dir.clone());
                let host = resolve_in_root(ctx.src_root, dir, true)?;
                if host.is_dir() {
                    walk_filtered(ctx, &host, dir, dir, &mut |_, rel, md| {
                        if md.is_dir() {
                            next.push(rel.to_string());
                        }
                        Ok(())
                    })?;
                }
            } else if has_glob_meta(comp) {
                let host = resolve_in_root(ctx.src_root, dir, true)?;
                if let Ok(rd) = std::fs::read_dir(&host) {
                    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                    names.sort();
                    next.extend(names.iter().filter(|n| glob_component(comp, n)).map(|n| join(n)));
                }
            } else {
                next.push(join(comp));
            }
        }
        cur = next;
    }
    Ok(cur)
}

fn resolve_sources(ctx: &CopyCtx, sources: &[String], heredocs: &[HeredocSrc]) -> Result<Vec<Src>> {
    let mut out: Vec<Src> = Vec::new();
    for s in sources {
        if let Some(name) = heredoc_name(s) {
            let (n, c) = heredocs
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| Error::Build(format!("heredoc '{name}' not found")))?;
            out.push(Src::Heredoc { name: n.clone(), content: c.clone() });
            continue;
        }
        if let Some(r) = ctx.opts.remotes.get(s) {
            out.push(Src::Remote(r.clone()));
            continue;
        }
        let clean = |p: &str| clean_abs(p).trim_start_matches('/').to_string();
        // (rel, keep) pairs. With --parents, `a/./b/c` keeps only `b/c`.
        let mut rels: Vec<(String, String)> = Vec::new();
        let pivot = s.trim_start_matches("./").split_once("/./");
        match pivot.filter(|_| ctx.opts.parents) {
            Some((left, right)) => {
                for l in expand_pattern(ctx, &clean(left), true)? {
                    for r in expand_pattern(ctx, &clean(&format!("{l}/{right}")), true)? {
                        let keep = r[l.len()..].trim_start_matches('/').to_string();
                        rels.push((r, keep));
                    }
                }
            }
            None => rels.extend(expand_pattern(ctx, &clean(s), ctx.opts.parents)?.into_iter().map(|r| (r.clone(), r))),
        }
        let globbed = has_glob_meta(s);
        let mut found = false;
        for (rel, keep) in rels {
            let abs = resolve_in_root(ctx.src_root, &rel, true)?;
            if std::fs::symlink_metadata(&abs).is_err() || (is_ignored(ctx, &rel) && !rel.is_empty()) {
                continue;
            }
            found = true;
            // Named directly or by a glob, a file can be excluded by its
            // name; a directory only when a glob picked it up.
            let base = rel.rsplit('/').next().unwrap_or(&rel);
            if (globbed || !abs.is_dir())
                && (ctx.opts.exclude.is_ignored(base) || (ctx.opts.parents && ctx.opts.exclude.is_ignored(&rel)))
            {
                continue;
            }
            out.push(Src::Path { abs, rel, keep });
        }
        if !found {
            return Err(Error::Build(format!("COPY/ADD source '{s}' not found (or excluded by .dockerignore)")));
        }
    }
    Ok(out)
}

/// Should the entry `rel` (below source `top`) be left out?
fn is_skipped(ctx: &CopyCtx, rel: &str, top: &str) -> bool {
    if is_ignored(ctx, rel) {
        return true;
    }
    let inner = rel.strip_prefix(top).unwrap_or(rel).trim_start_matches('/');
    ctx.opts.exclude.is_ignored(inner) || (ctx.opts.parents && ctx.opts.exclude.is_ignored(rel))
}

/// Visit every entry below `abs` (depth first, sorted), honoring ignores.
/// `top` is the source's own path, which excludes are relative to.
fn walk_filtered(
    ctx: &CopyCtx,
    abs: &Path,
    rel: &str,
    top: &str,
    f: &mut dyn FnMut(&Path, &str, &std::fs::Metadata) -> Result<()>,
) -> Result<()> {
    let mut names: Vec<_> = std::fs::read_dir(abs)
        .context(format!("read {}", abs.display()))?
        .flatten()
        .map(|e| e.file_name())
        .collect();
    names.sort();
    for n in names {
        let p = abs.join(&n);
        let r = if rel.is_empty() { n.to_string_lossy().into_owned() } else { format!("{rel}/{}", n.to_string_lossy()) };
        if is_skipped(ctx, &r, top) {
            continue;
        }
        let md = std::fs::symlink_metadata(&p)?;
        f(&p, &r, &md)?;
        if md.is_dir() {
            walk_filtered(ctx, &p, &r, top, f)?;
        }
    }
    Ok(())
}

/// Hex digest over the paths, modes and contents of everything the
/// instruction would copy.
pub fn source_digest(ctx: &CopyCtx, sources: &[String], heredocs: &[HeredocSrc]) -> Result<String> {
    let srcs = resolve_sources(ctx, sources, heredocs)?;
    let mut h = Sha256::new();
    let mut hash_entry = |p: &Path, rel: &str, md: &std::fs::Metadata| -> Result<()> {
        h.update(rel.as_bytes());
        h.update([0]);
        h.update((md.mode() & 0o7777).to_le_bytes());
        if md.file_type().is_symlink() {
            h.update(b"L");
            h.update(std::fs::read_link(p)?.as_os_str().as_encoded_bytes());
        } else if md.is_file() {
            h.update(b"F");
            let mut f = std::fs::File::open(p).context(format!("read {}", p.display()))?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        } else {
            h.update(b"D");
        }
        h.update([0xff]);
        Ok(())
    };
    for s in &srcs {
        match s {
            Src::Heredoc { name, content } => {
                let mut hh = Sha256::new();
                hh.update(name.as_bytes());
                hh.update(content.as_bytes());
                // fold through the same hasher via a pseudo entry
                let key = hex::encode(hh.finalize());
                hash_entry_heredoc(&mut hash_entry, &key)?;
            }
            Src::Path { abs, rel, keep } => {
                let md = std::fs::metadata(abs)?;
                hash_entry(abs, &format!("{rel}|{}", if ctx.opts.parents { keep } else { "" }), &md)?;
                if md.is_dir() {
                    walk_filtered(ctx, abs, rel, rel, &mut hash_entry)?;
                }
            }
            Src::Remote(r) => hash_entry_heredoc(&mut hash_entry, &r.id)?,
        }
    }
    Ok(hex::encode(h.finalize()))
}

fn hash_entry_heredoc(f: &mut dyn FnMut(&Path, &str, &std::fs::Metadata) -> Result<()>, key: &str) -> Result<()> {
    // Represent the heredoc as a pseudo directory entry named by its digest.
    let md = std::fs::metadata(".")?;
    f(Path::new("."), &format!("<<heredoc:{key}"), &md)
}

/// Perform the copy.
pub fn do_copy(ctx: &CopyCtx, sources: &[String], dest: &str, heredocs: &[HeredocSrc]) -> Result<Copied> {
    let srcs = resolve_sources(ctx, sources, heredocs)?;
    let chmod = ctx.opts.chmod.as_ref();
    let dest_abs = if dest.starts_with('/') { clean_abs(dest) } else { clean_abs(&format!("{}/{}", ctx.workdir, dest)) };
    let dir_hint = dest.ends_with('/') || dest == "." || dest.ends_with("/.") || dest == "..";
    if (srcs.len() > 1 || sources.len() > 1) && !dir_hint {
        return Err(Error::Build(
            "when copying multiple sources the destination must be a directory ending with '/'".into(),
        ));
    }
    let dest_host = resolve_in_root(ctx.dest_root, &dest_abs, true)?;
    let dest_is_dir = dir_hint || ctx.opts.parents || dest_host.is_dir();
    let mut out = Copied::default();
    let touched = &mut out.touched;

    let ensure_dir = |p: &Path, touched: &mut Vec<PathBuf>| -> Result<()> {
        if !p.exists() {
            // record each newly created ancestor under dest_root
            let mut missing = Vec::new();
            let mut cur = p;
            while !cur.exists() && cur.starts_with(ctx.dest_root) && cur != ctx.dest_root {
                missing.push(cur.to_path_buf());
                match cur.parent() {
                    Some(par) => cur = par,
                    None => break,
                }
            }
            std::fs::create_dir_all(p).context(format!("create {}", p.display()))?;
            touched.extend(missing.into_iter().rev());
        }
        Ok(())
    };

    for s in &srcs {
        let (abs, rel, keep, name, unpack) = match s {
            Src::Heredoc { name, content } => {
                let target = if dest_is_dir { dest_host.join(name) } else { dest_host.clone() };
                if let Some(par) = target.parent() {
                    ensure_dir(par, touched)?;
                }
                write_file(&target, content.as_bytes(), 0o644, chmod)?;
                touched.push(target);
                continue;
            }
            Src::Path { abs, rel, keep } => {
                let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (abs, rel.as_str(), keep.as_str(), name, ctx.is_add && ctx.opts.unpack.unwrap_or(true))
            }
            Src::Remote(r) => {
                if dest_is_dir && r.name.is_empty() && !r.path.is_dir() {
                    return Err(Error::Build(format!("cannot tell a file name from the URL for '{dest}'; give a full path")));
                }
                (&r.path, "", "", r.name.clone(), ctx.opts.unpack.unwrap_or(false))
            }
        };
        let md = std::fs::metadata(abs)?;
        if md.is_dir() {
            let target = if ctx.opts.parents { resolve_in_root(ctx.dest_root, &format!("{dest_abs}/{keep}"), true)? } else { dest_host.clone() };
            ensure_dir(&target, touched)?;
            if let Some(c) = chmod {
                let cur = std::fs::metadata(&target)?.mode();
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(c.apply(cur, true)))?;
            }
            // Remote trees are not part of the context, so its ignore file
            // does not apply to them.
            let remote_ctx;
            let cctx = match s {
                Src::Remote(_) => {
                    remote_ctx = CopyCtx {
                        src_root: abs,
                        ignore: None,
                        dest_root: ctx.dest_root,
                        workdir: ctx.workdir,
                        is_add: true,
                        opts: CopyOpts { chmod: ctx.opts.chmod.clone(), exclude: ctx.opts.exclude.clone(), ..Default::default() },
                    };
                    &remote_ctx
                }
                _ => ctx,
            };
            copy_dir(cctx, abs, rel, rel, &target, touched)?;
        } else if unpack && archive::is_tar(abs) {
            ensure_dir(&dest_host, touched)?;
            for e in archive::extract(abs, ctx.dest_root, &dest_abs)? {
                if let Some(c) = chmod {
                    let md = std::fs::symlink_metadata(&e.path)?;
                    if !md.file_type().is_symlink() {
                        let m = c.apply(md.mode(), md.is_dir());
                        std::fs::set_permissions(&e.path, std::fs::Permissions::from_mode(m))?;
                    }
                }
                touched.push(e.path.clone());
                out.owners.push((e.path, e.owner));
            }
        } else {
            let target = if ctx.opts.parents {
                resolve_in_root(ctx.dest_root, &format!("{dest_abs}/{keep}"), false)?
            } else if dest_is_dir {
                dest_host.join(&name)
            } else {
                dest_host.clone()
            };
            if let Some(par) = target.parent() {
                ensure_dir(par, touched)?;
            }
            copy_file(abs, &target, chmod)?;
            if let Src::Remote(r) = s {
                if chmod.is_none() {
                    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))?;
                }
                if let Some(t) = r.mtime {
                    let _ = std::fs::File::options().append(true).open(&target).and_then(|f| f.set_modified(t));
                }
            }
            touched.push(target);
        }
    }
    Ok(out)
}

fn write_file(target: &Path, data: &[u8], mode: u32, chmod: Option<&Chmod>) -> Result<()> {
    clear_target(target)?;
    std::fs::write(target, data).context(format!("write {}", target.display()))?;
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(chmod.map_or(mode, |c| c.apply(mode, false))))?;
    Ok(())
}

/// Remove a symlink or file at `target` so writes never go through it.
fn clear_target(target: &Path) -> Result<()> {
    if let Ok(md) = std::fs::symlink_metadata(target) {
        if md.is_dir() {
            return Err(Error::Build(format!("cannot overwrite directory {} with a file", target.display())));
        }
        std::fs::remove_file(target)?;
    }
    Ok(())
}

fn copy_file(src: &Path, target: &Path, chmod: Option<&Chmod>) -> Result<()> {
    clear_target(target)?;
    std::fs::copy(src, target).context(format!("copy {} to {}", src.display(), target.display()))?;
    if let Some(c) = chmod {
        let cur = std::fs::metadata(target)?.mode();
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(c.apply(cur, false)))?;
    }
    Ok(())
}

fn copy_dir(
    ctx: &CopyCtx,
    src: &Path,
    rel: &str,
    top: &str,
    dst: &Path,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let chmod = ctx.opts.chmod.as_ref();
    let mut entries: Vec<_> = std::fs::read_dir(src)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let r = if rel.is_empty() { name.to_string_lossy().into_owned() } else { format!("{rel}/{}", name.to_string_lossy()) };
        if is_skipped(ctx, &r, top) {
            continue;
        }
        let from = e.path();
        let to = dst.join(&name);
        let md = std::fs::symlink_metadata(&from)?;
        if md.file_type().is_symlink() {
            if std::fs::symlink_metadata(&to).is_ok() {
                if to.is_dir() && !std::fs::symlink_metadata(&to)?.file_type().is_symlink() {
                    std::fs::remove_dir_all(&to)?;
                } else {
                    std::fs::remove_file(&to)?;
                }
            }
            symlink(std::fs::read_link(&from)?, &to)?;
        } else if md.is_dir() {
            if !to.is_dir() {
                clear_target(&to)?;
                std::fs::create_dir(&to)?;
            }
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(chmod.map_or(md.mode() & 0o7777, |c| c.apply(md.mode(), true))))?;
            touched.push(to.clone());
            copy_dir(ctx, &from, &r, top, &to, touched)?;
            continue;
        } else if md.is_file() {
            copy_file(&from, &to, chmod)?;
        } else {
            continue;
        }
        touched.push(to);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        _td: tempfile::TempDir,
        ctx_dir: PathBuf,
        root: PathBuf,
    }
    fn setup() -> T {
        let td = tempfile::tempdir().unwrap();
        let ctx_dir = td.path().join("ctx");
        let root = td.path().join("root");
        std::fs::create_dir_all(&ctx_dir).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        T { _td: td, ctx_dir, root }
    }
    fn put(base: &Path, rel: &str, content: &str) {
        let p = base.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    fn cx<'a>(t: &'a T, ig: Option<&'a DockerIgnore>, wd: &'a str, add: bool) -> CopyCtx<'a> {
        CopyCtx { src_root: &t.ctx_dir, ignore: ig, dest_root: &t.root, workdir: wd, is_add: add, opts: CopyOpts::default() }
    }
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn file_to_file_dir_and_workdir() {
        let t = setup();
        put(&t.ctx_dir, "a.txt", "A");
        let c = cx(&t, None, "/app", false);
        do_copy(&c, &s(&["a.txt"]), "/etc/renamed", &[]).unwrap();
        assert_eq!(std::fs::read_to_string(t.root.join("etc/renamed")).unwrap(), "A");
        do_copy(&c, &s(&["a.txt"]), "/opt/dir/", &[]).unwrap();
        assert_eq!(std::fs::read_to_string(t.root.join("opt/dir/a.txt")).unwrap(), "A");
        do_copy(&c, &s(&["a.txt"]), "rel.txt", &[]).unwrap();
        assert_eq!(std::fs::read_to_string(t.root.join("app/rel.txt")).unwrap(), "A");
        do_copy(&c, &s(&["a.txt"]), ".", &[]).unwrap();
        assert!(t.root.join("app/a.txt").exists());
        // existing directory without trailing slash
        do_copy(&c, &s(&["a.txt"]), "/opt/dir", &[]).unwrap();
        assert!(t.root.join("opt/dir/a.txt").exists());
    }

    #[test]
    fn directory_contents_and_globs() {
        let t = setup();
        put(&t.ctx_dir, "src/x.rs", "x");
        put(&t.ctx_dir, "src/deep/y.rs", "y");
        put(&t.ctx_dir, "f1.txt", "1");
        put(&t.ctx_dir, "f2.txt", "2");
        put(&t.ctx_dir, "other.md", "m");
        let c = cx(&t, None, "/", false);
        do_copy(&c, &s(&["src"]), "/dst", &[]).unwrap();
        assert!(t.root.join("dst/x.rs").exists() && t.root.join("dst/deep/y.rs").exists());
        do_copy(&c, &s(&["f*.txt"]), "/globbed/", &[]).unwrap();
        assert!(t.root.join("globbed/f1.txt").exists() && t.root.join("globbed/f2.txt").exists());
        assert!(!t.root.join("globbed/other.md").exists());
        // glob in a directory component
        do_copy(&c, &s(&["sr?/*.rs"]), "/g2/", &[]).unwrap();
        assert!(t.root.join("g2/x.rs").exists());
        // multiple sources need a directory destination
        assert!(do_copy(&c, &s(&["f1.txt", "f2.txt"]), "/nodir", &[]).is_err());
        assert!(do_copy(&c, &s(&["f*.txt"]), "/nodir", &[]).is_err());
        assert!(do_copy(&c, &s(&["missing"]), "/x", &[]).is_err());
        assert!(do_copy(&c, &s(&["nomatch*"]), "/x/", &[]).is_err());
    }

    #[test]
    fn dockerignore_applies() {
        let t = setup();
        put(&t.ctx_dir, "keep.txt", "k");
        put(&t.ctx_dir, "secret.env", "s");
        put(&t.ctx_dir, "d/inner.log", "l");
        put(&t.ctx_dir, "d/inner.txt", "t");
        let ig = DockerIgnore::parse("*.env\n**/*.log\n");
        let c = cx(&t, Some(&ig), "/", false);
        do_copy(&c, &s(&["."]), "/out", &[]).unwrap();
        assert!(t.root.join("out/keep.txt").exists());
        assert!(!t.root.join("out/secret.env").exists());
        assert!(!t.root.join("out/d/inner.log").exists());
        assert!(t.root.join("out/d/inner.txt").exists());
        assert!(do_copy(&c, &s(&["secret.env"]), "/x", &[]).is_err());
        // digest ignores excluded files
        let d1 = source_digest(&c, &s(&["."]), &[]).unwrap();
        put(&t.ctx_dir, "secret.env", "changed");
        assert_eq!(d1, source_digest(&c, &s(&["."]), &[]).unwrap());
        put(&t.ctx_dir, "keep.txt", "changed");
        assert_ne!(d1, source_digest(&c, &s(&["."]), &[]).unwrap());
    }

    #[test]
    fn chmod_symlinks_and_heredoc() {
        let t = setup();
        put(&t.ctx_dir, "bin/run.sh", "#!/bin/sh");
        std::os::unix::fs::symlink("run.sh", t.ctx_dir.join("bin/alias")).unwrap();
        let c = cx(&t, None, "/", false);
        let mut c = c;
        c.opts.chmod = Some(Chmod::Octal(0o755));
        let touched = do_copy(&c, &s(&["bin"]), "/usr/bin2", &[]).unwrap().touched;
        let md = std::fs::metadata(t.root.join("usr/bin2/run.sh")).unwrap();
        assert_eq!(md.mode() & 0o777, 0o755);
        assert_eq!(std::fs::read_link(t.root.join("usr/bin2/alias")).unwrap(), PathBuf::from("run.sh"));
        assert!(touched.contains(&t.root.join("usr/bin2/run.sh")));
        assert!(touched.contains(&t.root.join("usr")));

        let hd = vec![("EOF".to_string(), "hello\n".to_string())];
        do_copy(&c, &s(&["<<EOF"]), "/etc/greeting", &hd).unwrap();
        assert_eq!(std::fs::read_to_string(t.root.join("etc/greeting")).unwrap(), "hello\n");
        do_copy(&c, &s(&["<<'EOF'"]), "/etc/d/", &hd).unwrap();
        assert!(t.root.join("etc/d/EOF").exists());
    }

    #[test]
    fn dest_symlink_stays_inside_root() {
        let t = setup();
        put(&t.ctx_dir, "f", "F");
        std::fs::create_dir_all(t.root.join("real")).unwrap();
        std::os::unix::fs::symlink("/real", t.root.join("link")).unwrap();
        let c = cx(&t, None, "/", false);
        do_copy(&c, &s(&["f"]), "/link/", &[]).unwrap();
        assert!(t.root.join("real/f").exists());
    }

    #[test]
    fn add_extracts_tar() {
        let t = setup();
        let tar_path = t.ctx_dir.join("a.tar");
        {
            let f = std::fs::File::create(&tar_path).unwrap();
            let mut b = tar::Builder::new(f);
            let data = b"inside";
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, "pkg/file.txt", &data[..]).unwrap();
            b.finish().unwrap();
        }
        put(&t.ctx_dir, "plain.txt", "p");
        let c = cx(&t, None, "/", true);
        do_copy(&c, &s(&["a.tar"]), "/unpacked/", &[]).unwrap();
        assert_eq!(std::fs::read_to_string(t.root.join("unpacked/pkg/file.txt")).unwrap(), "inside");
        do_copy(&c, &s(&["plain.txt"]), "/unpacked/", &[]).unwrap();
        assert!(t.root.join("unpacked/plain.txt").exists());
        // COPY does not extract
        let c2 = cx(&t, None, "/", false);
        do_copy(&c2, &s(&["a.tar"]), "/raw/", &[]).unwrap();
        assert!(t.root.join("raw/a.tar").exists());
        // ADD --unpack=false keeps the archive
        let mut c3 = cx(&t, None, "/", true);
        c3.opts.unpack = Some(false);
        do_copy(&c3, &s(&["a.tar"]), "/kept/", &[]).unwrap();
        assert!(t.root.join("kept/a.tar").exists());
    }

    #[test]
    fn digest_is_content_sensitive() {
        let t = setup();
        put(&t.ctx_dir, "a", "1");
        let c = cx(&t, None, "/", false);
        let d1 = source_digest(&c, &s(&["a"]), &[]).unwrap();
        assert_eq!(d1, source_digest(&c, &s(&["a"]), &[]).unwrap());
        put(&t.ctx_dir, "a", "2");
        assert_ne!(d1, source_digest(&c, &s(&["a"]), &[]).unwrap());
        let h1 = source_digest(&c, &s(&["<<X"]), &[("X".into(), "a".into())]).unwrap();
        let h2 = source_digest(&c, &s(&["<<X"]), &[("X".into(), "b".into())]).unwrap();
        assert_ne!(h1, h2);
    }

    #[test]
    fn exclude_is_relative_to_each_source() {
        let t = setup();
        for f in ["src/a.rs", "src/b.txt", "src/deep/c.txt", "src/deep/d.rs", "x.txt", "y.md"] {
            put(&t.ctx_dir, f, f);
        }
        let mut c = cx(&t, None, "/", false);
        c.opts.exclude = DockerIgnore::parse("*.txt");
        do_copy(&c, &s(&["src"]), "/one", &[]).unwrap();
        assert!(t.root.join("one/a.rs").exists() && t.root.join("one/deep/c.txt").exists());
        assert!(!t.root.join("one/b.txt").exists());
        do_copy(&c, &s(&["*.*"]), "/two/", &[]).unwrap();
        assert!(t.root.join("two/y.md").exists() && !t.root.join("two/x.txt").exists());
        c.opts.exclude = DockerIgnore::parse("**/*.txt\ndeep");
        do_copy(&c, &s(&["src"]), "/three", &[]).unwrap();
        assert!(t.root.join("three/a.rs").exists() && !t.root.join("three/deep").exists());
        // excluded files do not affect the cache key
        let d = source_digest(&c, &s(&["src"]), &[]).unwrap();
        put(&t.ctx_dir, "src/b.txt", "changed");
        assert_eq!(d, source_digest(&c, &s(&["src"]), &[]).unwrap());
        put(&t.ctx_dir, "src/a.rs", "changed");
        assert_ne!(d, source_digest(&c, &s(&["src"]), &[]).unwrap());
    }

    #[test]
    fn parents_keep_directories() {
        let t = setup();
        for f in ["x/a.txt", "x/y/b.txt", "x/y/c.md", "z.txt"] {
            put(&t.ctx_dir, f, f);
        }
        let mut c = cx(&t, None, "/", false);
        c.opts.parents = true;
        do_copy(&c, &s(&["./x/a.txt", "z.txt"]), "/p/", &[]).unwrap();
        assert!(t.root.join("p/x/a.txt").exists() && t.root.join("p/z.txt").exists());
        do_copy(&c, &s(&["x/**/*.txt"]), "/deep/", &[]).unwrap();
        assert!(t.root.join("deep/x/a.txt").exists() && t.root.join("deep/x/y/b.txt").exists());
        assert!(!t.root.join("deep/x/y/c.md").exists());
        do_copy(&c, &s(&["x/./y/*.md"]), "/pivot/", &[]).unwrap();
        assert!(t.root.join("pivot/y/c.md").exists() && !t.root.join("pivot/x").exists());
        do_copy(&c, &s(&["x/y"]), "/dir/", &[]).unwrap();
        assert!(t.root.join("dir/x/y/b.txt").exists());
    }

    #[test]
    fn symbolic_chmod_depends_on_the_file() {
        let t = setup();
        put(&t.ctx_dir, "d/plain", "x");
        put(&t.ctx_dir, "d/sub/prog", "x");
        std::fs::set_permissions(t.ctx_dir.join("d/sub/prog"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(t.ctx_dir.join("d/plain"), std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut c = cx(&t, None, "/", false);
        c.opts.chmod = Some(Chmod::parse("u=rwX,go=rX").unwrap());
        do_copy(&c, &s(&["d"]), "/o", &[]).unwrap();
        let mode = |p: &str| std::fs::metadata(t.root.join(p)).unwrap().mode() & 0o777;
        assert_eq!((mode("o/plain"), mode("o/sub"), mode("o/sub/prog")), (0o644, 0o755, 0o755));
    }
}
