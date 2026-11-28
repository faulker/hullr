//! pull, push, images, rmi, build, search, login, logout.

use super::build_inputs;
use super::inspect::short;
use crate::cli::{BuildArgs, ImagesArgs, LoginArgs, PullArgs, PushArgs, SearchArgs};
use crate::output::filter::{glob, Filters};
use crate::output::time::{self, rfc3339};
use crate::output::{self, ago};
use anyhow::{bail, Context, Result};
use hullr_core::*;
use serde_json::{json, Value};
use std::io::{IsTerminal, Read, Write};

/// Progress, unless quiet.
fn progress(quiet: bool) -> ProgressFn {
    if quiet {
        api::no_progress()
    } else {
        output::progress_printer()
    }
}

pub async fn pull(api: &dyn Api, a: PullArgs) -> Result<i32> {
    let platform = a.platform.as_deref().map(Platform::parse).transpose()?;
    let info = api.pull_image(&a.image, platform, progress(a.quiet)).await?;
    let name = short(&a.image);
    if a.quiet {
        println!("{name}");
    } else {
        eprintln!("{} {name} ({}, {})", output::green("Pulled"), info.platform, human_bytes(info.size));
    }
    Ok(0)
}

pub async fn push(api: &dyn Api, a: PushArgs) -> Result<i32> {
    api.push_image(&a.image, progress(a.quiet)).await?;
    if a.quiet {
        println!("{}", short(&a.image));
    }
    Ok(0)
}

const TABLE: &str = "table {{.Repository}}\t{{.Tag}}\t{{.ID}}\t{{.CreatedSince}}\t{{.Size}}\t{{.Platform}}";
const HEADERS: &[(&str, &str)] = &[
    ("Repository", "REPOSITORY"),
    ("Tag", "TAG"),
    ("ID", "IMAGE ID"),
    ("CreatedSince", "CREATED"),
    ("CreatedAt", "CREATED AT"),
    ("Size", "SIZE"),
    ("Platform", "PLATFORM"),
];

/// One row per (repository, tag) of an image that `keep` accepts.
fn rows(i: &ImageInfo, no_trunc: bool, keep: &dyn Fn(&str, &str) -> bool) -> Vec<Value> {
    let mut names: Vec<(String, String)> = i
        .repo_tags
        .iter()
        .map(|t| match ImageRef::parse(t) {
            Ok(r) => (ImageRef { tag: None, digest: None, ..r.clone() }.short(), r.tag.unwrap_or_else(|| "<none>".into())),
            Err(_) => (t.clone(), "<none>".into()),
        })
        .collect();
    if names.is_empty() {
        names.push(("<none>".into(), "<none>".into()));
    }
    names.retain(|(r, t)| keep(r, t));
    names
        .into_iter()
        .map(|(repo, tag)| {
            json!({
                "Repository": repo,
                "Tag": tag,
                "ID": if no_trunc { &i.id } else { i.short_id() },
                "CreatedSince": ago(i.created),
                "CreatedAt": rfc3339(i.created * 1000),
                "Size": human_bytes(i.size),
                "Platform": i.platform.to_string(),
            })
        })
        .collect()
}

/// Match `REPOSITORY[:TAG]` patterns (globs allowed).
fn reference(pattern: &str, repo: &str, tag: &str) -> bool {
    match pattern.rsplit_once(':').filter(|(_, t)| !t.contains('/')) {
        Some((r, t)) => glob(r, repo) && glob(t, tag),
        None => glob(pattern, repo),
    }
}

pub async fn list(api: &dyn Api, a: ImagesArgs) -> Result<i32> {
    let f = Filters::parse(&a.list.filter, &["dangling", "label", "before", "since", "until", "reference"])?;
    let mut bounds = [None, None];
    for (slot, key) in bounds.iter_mut().zip(["since", "before"]) {
        if let Some(r) = f.get(key).last() {
            *slot = Some(api.inspect_image(r).await?.created);
        }
    }
    let until = f.get("until").last().map(|u| time::parse(u)).transpose()?;
    let images = api.list_images().await?;
    if images.is_empty() && !a.list.quiet && a.list.format.is_none() {
        eprintln!("No images yet. Try: hullr pull alpine");
        return Ok(0);
    }
    let want = a.repository.as_deref().map(short_repo);
    let keep = |r: &str, t: &str| want.as_ref().is_none_or(|w| reference(w, r, t)) && f.any("reference", |p| reference(p, r, t));
    let mut out: Vec<Value> = vec![];
    for i in &images {
        let ok = f.flag("dangling", i.repo_tags.is_empty())?
            && f.labels(&i.config.labels)
            && bounds[0].is_none_or(|t| i.created > t)
            && bounds[1].is_none_or(|t| i.created < t)
            && until.is_none_or(|u| i.created * 1000 < u);
        let matching = rows(i, a.list.no_trunc, &keep);
        if !ok || matching.is_empty() {
            continue;
        }
        if a.list.quiet {
            println!("{}", if a.list.no_trunc { &i.id } else { i.short_id() });
        }
        out.extend(matching);
    }
    if !a.list.quiet {
        output::rows(a.list.format.as_deref(), TABLE, HEADERS, &out)?;
    }
    Ok(0)
}

/// `docker.io/library/nginx[:tag]` as it is shown in listings, keeping a
/// missing tag missing.
fn short_repo(s: &str) -> String {
    match ImageRef::parse(s) {
        Ok(r) if s.rsplit('/').next().is_some_and(|l| l.contains(':')) => r.short(),
        Ok(r) => ImageRef { tag: None, digest: None, ..r }.short(),
        Err(_) => s.to_string(),
    }
}

pub async fn search(api: &dyn Api, a: SearchArgs) -> Result<i32> {
    let f = Filters::parse(&a.filter, &["is-official", "stars"])?;
    let stars = f.get("stars").last().map(|s| s.parse::<u64>().with_context(|| format!("bad stars filter '{s}'"))).transpose()?;
    let mut out: Vec<Value> = vec![];
    for r in api.search(&a.term, a.limit).await? {
        if !f.flag("is-official", r.official)? || stars.is_some_and(|s| r.stars < s) {
            continue;
        }
        out.push(json!({
            "Name": r.name,
            "Description": if a.no_trunc { r.description } else { output::truncate(&r.description, 45) },
            "StarCount": r.stars,
            "IsOfficial": if r.official { "[OK]" } else { "" },
        }));
    }
    let headers = [("Name", "NAME"), ("Description", "DESCRIPTION"), ("StarCount", "STARS"), ("IsOfficial", "OFFICIAL")];
    output::rows(a.format.as_deref(), "table {{.Name}}\t{{.Description}}\t{{.StarCount}}\t{{.IsOfficial}}", &headers, &out)?;
    Ok(0)
}

pub async fn logout(api: &dyn Api, registry: Option<String>) -> Result<i32> {
    let registry = registry.unwrap_or_else(|| "docker.io".into());
    if api.logout(&registry).await? {
        eprintln!("Removed login credentials for {registry}");
    } else {
        eprintln!("Not logged in to {registry}");
    }
    Ok(0)
}

pub async fn rmi(api: &dyn Api, images: &[String], force: bool) -> Result<i32> {
    let mut code = 0;
    for i in images {
        match api.remove_image(i, force).await {
            Ok(removed) => {
                for r in removed {
                    println!("Deleted: {r}");
                }
            }
            Err(e) => {
                output::error(&format!("{i}: {e}"));
                code = 1;
            }
        }
    }
    Ok(code)
}

fn kv(list: &[String]) -> Result<std::collections::BTreeMap<String, String>> {
    let mut m = std::collections::BTreeMap::new();
    for s in list {
        match s.split_once('=') {
            Some((k, v)) => {
                m.insert(k.to_string(), v.to_string());
            }
            // `--build-arg FOO` takes FOO from the environment, like Docker.
            None => {
                if let Ok(v) = std::env::var(s) {
                    m.insert(s.clone(), v);
                }
            }
        }
    }
    Ok(m)
}

pub async fn build(api: &dyn Api, b: BuildArgs) -> Result<i32> {
    let context = std::fs::canonicalize(&b.context).with_context(|| format!("build context {}", b.context.display()))?;
    if !context.is_dir() {
        bail!("build context {} is not a directory", context.display());
    }
    let dockerfile = b.file.as_ref().map(|f| if f.is_absolute() { f.clone() } else { std::env::current_dir().unwrap_or_default().join(f) });
    let opts = BuildOptions {
        context,
        dockerfile,
        dockerfile_inline: None,
        secrets: b.secret.iter().map(|s| build_inputs::secret(s)).collect::<Result<_>>()?,
        ssh: None,
        allow: b.allow.clone(),
        tags: b.tag.clone(),
        build_args: kv(&b.build_arg)?,
        target: b.target.clone(),
        platform: b.platform.as_deref().map(Platform::parse).transpose()?,
        no_cache: b.no_cache,
        pull: b.pull,
        labels: kv(&b.label)?,
    };
    let started = std::time::Instant::now();
    let info = build_inputs::with_ssh(api, build_inputs::agents(&b.ssh)?, |ssh| async move {
        Ok(api.build_image(BuildOptions { ssh, ..opts }, output::progress_printer()).await?)
    })
    .await?;
    eprintln!(
        "{} {} in {:.1}s",
        output::green("Built"),
        if b.tag.is_empty() { info.short_id().to_string() } else { b.tag.join(", ") },
        started.elapsed().as_secs_f64()
    );
    println!("{}", info.id);
    Ok(0)
}

pub async fn login(api: &dyn Api, a: LoginArgs) -> Result<i32> {
    let LoginArgs { registry, username, password, password_stdin } = a;
    let registry = registry.unwrap_or_else(|| "docker.io".into());
    let username = match username {
        Some(u) => u,
        None => {
            eprint!("Username: ");
            let _ = std::io::stderr().flush();
            let mut s = String::new();
            std::io::stdin().read_line(&mut s)?;
            s.trim().to_string()
        }
    };
    let password = if password_stdin {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s.trim_end_matches(['\n', '\r']).to_string()
    } else if let Some(p) = password {
        output::warn("passing a password on the command line is insecure; prefer --password-stdin");
        p
    } else {
        read_secret("Password: ")?
    };
    if username.is_empty() || password.is_empty() {
        bail!("username and password are required");
    }
    api.login(&registry, &username, &password).await?;
    eprintln!("{} to {registry}", output::green("Login succeeded"));
    Ok(0)
}

/// Read a line with echo off when stdin is a terminal.
fn read_secret(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let tty = std::io::stdin().is_terminal();
    // SAFETY: termios get/set on stdin; restored before returning.
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    if tty && unsafe { libc::tcgetattr(0, &mut old) } == 0 {
        let mut new = old;
        new.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &new) };
    }
    let mut s = String::new();
    let r = std::io::stdin().read_line(&mut s);
    if tty {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &old) };
        eprintln!();
    }
    r?;
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_and_rows() {
        assert!(reference("nginx", "nginx", "1") && reference("ng*:1*", "nginx", "1.2"));
        assert!(reference("localhost:5000/app", "localhost:5000/app", "x") && !reference("nginx:2", "nginx", "1"));
        assert_eq!((short_repo("nginx").as_str(), short_repo("nginx:1").as_str()), ("nginx", "nginx:1"));
        let i = ImageInfo {
            id: "sha256:0123456789abcdef".into(),
            repo_tags: vec!["docker.io/library/nginx:1".into(), "docker.io/library/web:2".into()],
            size: 5,
            created: 0,
            platform: Platform::host(),
            config: Default::default(),
        };
        let r = rows(&i, false, &|r, _| r == "nginx");
        assert_eq!(r.len(), 1);
        assert_eq!((r[0]["Tag"].as_str(), r[0]["ID"].as_str()), (Some("1"), Some("0123456789ab")));
        assert!(HEADERS.iter().all(|(f, _)| r[0].get(f).is_some()));
    }
}
