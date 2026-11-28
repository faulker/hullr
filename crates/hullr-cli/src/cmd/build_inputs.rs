//! Secrets and ssh agents a build may use: flag parsing, and the relay that
//! joins the build's agent connections to the local ssh agent.

use anyhow::{bail, Context, Result};
use hullr_core::{Api, BuildSecret, SshForward};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Parse `--secret id=x[,src=file|,env=VAR]` and read its value.
pub fn secret(spec: &str) -> Result<BuildSecret> {
    let (mut id, mut src, mut env, mut kind) = (None, None, None, None);
    for f in spec.split(',') {
        let (k, v) = f.split_once('=').with_context(|| format!("bad --secret '{spec}' (want id=NAME,src=FILE or id=NAME,env=VAR)"))?;
        match k.trim() {
            "id" => id = Some(v.to_string()),
            "src" | "source" => src = Some(v.to_string()),
            "env" => env = Some(v.to_string()),
            "type" if v == "file" || v == "env" => kind = Some(v.to_string()),
            o => bail!("bad --secret option '{o}={v}'"),
        }
    }
    let id = id.filter(|i| !i.is_empty()).with_context(|| format!("--secret '{spec}' needs an id"))?;
    if kind.as_deref() == Some("env") && env.is_none() {
        env = Some(src.take().unwrap_or_else(|| id.clone()));
    }
    if kind.is_none() && src.is_none() && env.is_none() && std::env::var_os(&id).is_some() {
        env = Some(id.clone());
    }
    let value = match (env, src) {
        (Some(_), Some(_)) => bail!("--secret '{id}': give src or env, not both"),
        (Some(v), None) => {
            use std::os::unix::ffi::OsStringExt;
            std::env::var_os(&v).with_context(|| format!("--secret '{id}': ${v} is not set"))?.into_vec()
        }
        (None, src) => {
            let p = PathBuf::from(src.unwrap_or_else(|| id.clone()));
            std::fs::read(&p).with_context(|| format!("--secret '{id}': reading {}", p.display()))?
        }
    };
    Ok(BuildSecret { id, value })
}

/// Agent sockets by id.
pub type Agents = BTreeMap<String, PathBuf>;

/// Parse `--ssh default` / `--ssh id=socket` flags.
pub fn agents(specs: &[String]) -> Result<Agents> {
    let mut out = Agents::new();
    for s in specs {
        let (id, path) = s.split_once('=').unwrap_or((s, ""));
        let path = match path {
            "" => std::env::var_os("SSH_AUTH_SOCK")
                .map(PathBuf::from)
                .with_context(|| format!("--ssh {id}: SSH_AUTH_SOCK is not set (is an ssh agent running?)"))?,
            p => PathBuf::from(p),
        };
        use std::os::unix::fs::FileTypeExt;
        let md = std::fs::metadata(&path).with_context(|| format!("--ssh {id}: {}", path.display()))?;
        if !md.file_type().is_socket() {
            bail!("--ssh {id}: {} is not an agent socket (add key files to an agent with ssh-add)", path.display());
        }
        out.insert(id.to_string(), path);
    }
    Ok(out)
}

/// Run `work`, serving the agents for as long as it takes. `work` gets the
/// forward to put in its options, or None when there are no agents.
pub async fn with_ssh<T, F, Fut>(api: &dyn Api, agents: Agents, work: F) -> Result<T>
where
    F: FnOnce(Option<SshForward>) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    if agents.is_empty() {
        return work(None).await;
    }
    let fwd = SshForward { session: hullr_core::new_id(), ids: agents.keys().cloned().collect() };
    let relay = async {
        serve(api, &fwd.session, &agents).await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        r = work(Some(fwd.clone())) => r,
        _ = relay => unreachable!("the relay never finishes"),
    }
}

/// Keep one spare stream open; each one used is joined to its agent.
async fn serve(api: &dyn Api, session: &str, agents: &Agents) {
    let mut conns = tokio::task::JoinSet::new();
    while let Ok(mut s) = api.build_ssh(session).await {
        // Byte by byte: what follows the line belongs to the agent.
        let mut id = Vec::new();
        loop {
            match s.read_u8().await {
                Ok(b'\n') => break,
                Ok(b) if id.len() < 256 => id.push(b),
                _ => return,
            }
        }
        let Some(path) = agents.get(&*String::from_utf8_lossy(&id)).cloned() else { continue };
        conns.spawn(async move {
            match tokio::net::UnixStream::connect(&path).await {
                Ok(mut a) => {
                    let _ = tokio::io::copy_bidirectional(&mut a, &mut s).await;
                }
                Err(_) => {
                    let _ = s.shutdown().await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_sources() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("tok");
        std::fs::write(&f, "s3cret").unwrap();
        let s = secret(&format!("id=a,src={}", f.display())).unwrap();
        assert_eq!((s.id.as_str(), s.value.as_slice()), ("a", &b"s3cret"[..]));
        assert!(!format!("{s:?}").contains("115"), "bytes are not shown");
        assert!(!secret("id=p,env=PATH").unwrap().value.is_empty());
        assert!(!secret("id=PATH").unwrap().value.is_empty(), "falls back to the variable");
        for bad in ["a", "src=x", "id=a,src=/nope/x", "id=a,env=HULLR_SURELY_UNSET", "id=a,bogus=1", "id=a,src=x,env=PATH"] {
            assert!(secret(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ssh_specs() {
        let t = tempfile::tempdir().unwrap();
        let sock = t.path().join("s");
        let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let a = agents(&[format!("gh={}", sock.display())]).unwrap();
        assert_eq!(a["gh"], sock);
        std::fs::write(t.path().join("key"), "k").unwrap();
        assert!(agents(&[format!("gh={}", t.path().join("key").display())]).is_err());
    }
}
