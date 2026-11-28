//! SSH agent forwarding into builds.
//!
//! The client opens spare streams with `build_ssh(session)`. When a step
//! connects to its agent socket, a spare stream is taken, the wanted agent id
//! is written to it as one line, and the two are joined.

use hullr_build::SshAgent;
use hullr_core::api::AttachStream;
use hullr_core::{Context, Error, Result, SshForward};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

type Queue = Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<DuplexStream>>>;

/// Rendezvous between client streams and build steps, by session. Only lives
/// as long as a build, so nothing here needs to be persisted.
#[derive(Default)]
pub struct Relay(Mutex<HashMap<String, (mpsc::UnboundedSender<DuplexStream>, Queue)>>);

impl Relay {
    /// Both ends of a session's queue, creating it on first use.
    fn session(&self, id: &str) -> (mpsc::UnboundedSender<DuplexStream>, Queue) {
        let mut m = self.0.lock().unwrap();
        m.entry(id.to_string())
            .or_insert_with(|| {
                let (tx, rx) = mpsc::unbounded_channel();
                (tx, Arc::new(tokio::sync::Mutex::new(rx)))
            })
            .clone()
    }

    /// A client's spare stream.
    pub fn offer(&self, session: &str) -> Result<AttachStream> {
        if session.len() < 32 {
            return Err(Error::Invalid("bad ssh session".into()));
        }
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        self.session(session).0.send(ours).map_err(|_| Error::Conflict("the build has ended".into()))?;
        Ok(Box::new(theirs))
    }

    /// Close a session and its spare streams.
    pub fn end(&self, fwd: Option<&SshForward>) {
        if let Some(f) = fwd {
            self.0.lock().unwrap().remove(&f.session);
        }
    }

    /// Listen on a fresh agent socket for `id`.
    pub fn listen(&self, fwd: &SshForward, id: &str) -> Result<SshAgent> {
        // A short path: unix socket paths are limited to about 100 bytes.
        let dir = hullr_core::paths::private_temp_dir("hullr-ssh").context("create ssh agent dir")?;
        let mut guard = Guard { dir: dir.clone(), task: None };
        let path = dir.join("agent");
        let l = UnixListener::bind(&path).context("bind ssh agent socket")?;
        let queue = self.session(&fwd.session).1;
        let id = id.to_string();
        guard.task = Some(tokio::spawn(async move {
            // Dropped with this task, which ends every open connection.
            let mut conns = tokio::task::JoinSet::new();
            while let Ok((mut c, _)) = l.accept().await {
                let (queue, id) = (queue.clone(), id.clone());
                conns.spawn(async move {
                    let next = async { queue.lock().await.recv().await };
                    if let Ok(Some(mut s)) = tokio::time::timeout(Duration::from_secs(30), next).await {
                        if s.write_all(format!("{id}\n").as_bytes()).await.is_ok() {
                            let _ = tokio::io::copy_bidirectional(&mut c, &mut s).await;
                        }
                    }
                });
            }
        }));
        Ok(SshAgent { path, guard: Box::new(guard) })
    }
}

/// Stops the relay and removes its socket.
struct Guard {
    dir: PathBuf,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::net::UnixStream;

    #[tokio::test]
    async fn pairs_connections_with_spare_streams() {
        let r = Relay::default();
        let fwd = SshForward { session: hullr_core::new_id(), ids: vec!["default".into()] };
        assert!(r.offer("short").is_err());
        let mut spare = BufReader::new(r.offer(&fwd.session).unwrap());
        let agent = r.listen(&fwd, "default").unwrap();
        let mut step = UnixStream::connect(&agent.path).await.unwrap();
        let mut line = String::new();
        spare.read_line(&mut line).await.unwrap();
        assert_eq!(line, "default\n");
        step.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        spare.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
        spare.get_mut().write_all(b"pong").await.unwrap();
        step.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"pong");

        // The end of the build closes spare streams and the socket.
        let mut idle = r.offer(&fwd.session).unwrap();
        let path = agent.path.clone();
        drop(agent);
        r.end(Some(&fwd));
        tokio::task::yield_now().await;
        assert!(!path.exists());
        let n = tokio::time::timeout(Duration::from_secs(2), idle.read(&mut b)).await.unwrap().unwrap();
        assert_eq!(n, 0);
    }
}
