//! The contract every front end (CLI, TUI, GUI) programs against.

use crate::*;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

/// Progress reported by long operations (pull, build, compose up).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Progress {
    /// A one-line status message.
    Status { message: String },
    /// Layer download progress. `total` is 0 when unknown.
    Layer { id: String, current: u64, total: u64, done: bool },
    /// Build step `step` of `total`, e.g. `RUN apk add curl`.
    Step { step: usize, total: usize, text: String, cached: bool },
    /// Raw output from a build step or compose service.
    Output { source: String, line: String },
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// A progress sink that drops everything.
pub fn no_progress() -> ProgressFn {
    Arc::new(|_| {})
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub ts: i64,
    pub kind: EventKind,
    /// Container id, image id or project name.
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    ContainerCreated,
    ContainerStarted,
    ContainerDied,
    ContainerRemoved,
    ImagePulled,
    ImageBuilt,
    ImageRemoved,
    VolumeCreated,
    VolumeRemoved,
}

pub type EventStream = BoxStream<'static, Result<Event>>;
pub type LogLineStream = BoxStream<'static, Result<LogLine>>;

/// A bidirectional stream speaking `stream::Frame`s.
pub trait AttachIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AttachIo for T {}
pub type AttachStream = Box<dyn AttachIo>;

#[async_trait::async_trait]
pub trait Api: Send + Sync {
    async fn info(&self) -> Result<SystemInfo>;

    // ---- containers ----
    async fn list_containers(&self, all: bool) -> Result<Vec<ContainerInfo>>;
    /// Accepts id, id prefix or name.
    async fn inspect_container(&self, id: &str) -> Result<ContainerInfo>;
    /// Pulls the image if the spec's pull policy says so. Returns the id.
    async fn create_container(&self, spec: ContainerSpec, progress: ProgressFn) -> Result<String>;
    /// With `wait_for_attach`, the process does not exec until the first
    /// attach connects (so no output is lost), or 30s pass.
    async fn start_container(&self, id: &str, wait_for_attach: bool) -> Result<()>;
    async fn stop_container(&self, id: &str, timeout_secs: u32) -> Result<()>;
    async fn kill_container(&self, id: &str, signal: &str) -> Result<()>;
    async fn restart_container(&self, id: &str, timeout_secs: u32) -> Result<()>;
    async fn remove_container(&self, id: &str, force: bool) -> Result<()>;
    /// Wait for exit; returns the exit code.
    async fn wait_container(&self, id: &str) -> Result<i32>;
    async fn logs(&self, id: &str, opts: LogOptions) -> Result<LogLineStream>;
    async fn stats(&self, id: &str) -> Result<Stats>;
    /// Attach to the container's main process stdio.
    async fn attach(&self, id: &str) -> Result<AttachStream>;
    /// Run a new process in a running container.
    async fn exec(&self, id: &str, spec: ExecSpec) -> Result<AttachStream>;

    async fn rename_container(&self, _id: &str, _name: &str) -> Result<()> {
        Err(crate::Error::Unsupported("rename".into()))
    }
    /// Remove a container and its anonymous volumes.
    async fn remove_container_volumes(&self, _id: &str, _force: bool) -> Result<()> {
        Err(crate::Error::Unsupported("removing anonymous volumes".into()))
    }

    // ---- images ----
    async fn list_images(&self) -> Result<Vec<ImageInfo>>;
    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo>;
    async fn pull_image(&self, reference: &str, platform: Option<Platform>, progress: ProgressFn) -> Result<ImageInfo>;
    async fn push_image(&self, reference: &str, progress: ProgressFn) -> Result<()>;
    async fn tag_image(&self, source: &str, target: &str) -> Result<()>;
    /// Returns untagged/deleted ids.
    async fn remove_image(&self, reference: &str, force: bool) -> Result<Vec<String>>;
    async fn build_image(&self, opts: BuildOptions, progress: ProgressFn) -> Result<ImageInfo>;
    /// A spare stream for a build's ssh agent connections. When one is used,
    /// the agent id arrives as a line, then raw agent traffic. Ends with the
    /// build.
    async fn build_ssh(&self, _session: &str) -> Result<AttachStream> {
        Err(crate::Error::Unsupported("ssh forwarding".into()))
    }
    /// Store registry credentials (in `~/.docker/config.json` format).
    async fn login(&self, registry: &str, username: &str, password: &str) -> Result<()>;

    /// Forget a registry's saved credentials. False if there were none.
    async fn logout(&self, _registry: &str) -> Result<bool> {
        Err(crate::Error::Unsupported("logout".into()))
    }
    /// Search Docker Hub.
    async fn search(&self, _term: &str, _limit: u32) -> Result<Vec<SearchResult>> {
        Err(crate::Error::Unsupported("search".into()))
    }

    // ---- volumes ----
    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>>;
    async fn create_volume(&self, name: &str) -> Result<VolumeInfo>;
    async fn create_volume_labeled(&self, _name: &str, _labels: std::collections::BTreeMap<String, String>) -> Result<VolumeInfo> {
        Err(crate::Error::Unsupported("volume labels".into()))
    }
    async fn remove_volume(&self, name: &str, force: bool) -> Result<()>;

    // ---- networks ----
    /// Sandbox networks (compose projects' and external ones) with members.
    async fn list_networks(&self) -> Result<Vec<NetworkInfo>> {
        Err(crate::Error::Unsupported("networks".into()))
    }
    /// One network by name.
    async fn inspect_network(&self, _name: &str) -> Result<NetworkInfo> {
        Err(crate::Error::Unsupported("networks".into()))
    }
    /// Create (or update the settings of) a network and start its bridge
    /// and DNS server.
    async fn create_network(&self, _cfg: NetworkConfig) -> Result<NetworkInfo> {
        Err(crate::Error::Unsupported("network create".into()))
    }
    /// Remove a network: its settings and bridge. Refuses while containers
    /// are attached unless `force`.
    async fn remove_network(&self, _name: &str, _force: bool) -> Result<()> {
        Err(crate::Error::Unsupported("network rm".into()))
    }
    /// Remove every network no container is attached to; returns names.
    async fn prune_networks(&self) -> Result<Vec<String>> {
        Err(crate::Error::Unsupported("network prune".into()))
    }
    /// Attach a container to a network (applied at its next start).
    async fn connect_network(&self, _req: NetworkConnect) -> Result<()> {
        Err(crate::Error::Unsupported("network connect".into()))
    }
    /// Detach a container from a network (applied at its next start).
    async fn disconnect_network(&self, _network: &str, _container: &str) -> Result<()> {
        Err(crate::Error::Unsupported("network disconnect".into()))
    }
    /// Settings every network starts from.
    async fn network_defaults(&self) -> Result<NetworkDefaults> {
        Err(crate::Error::Unsupported("network defaults".into()))
    }
    /// Replace the network defaults; returns what was stored.
    async fn set_network_defaults(&self, _d: NetworkDefaults) -> Result<NetworkDefaults> {
        Err(crate::Error::Unsupported("network defaults".into()))
    }

    // ---- compose ----
    async fn compose_up(&self, opts: ComposeOptions, progress: ProgressFn) -> Result<ComposeStatus>;
    async fn compose_down(&self, opts: ComposeOptions, progress: ProgressFn) -> Result<()>;
    async fn compose_ps(&self, opts: ComposeOptions) -> Result<ComposeStatus>;
    /// All projects that have containers.
    async fn compose_list(&self) -> Result<Vec<ComposeStatus>>;

    // ---- system ----
    async fn prune(&self, all_images: bool, volumes: bool) -> Result<PruneReport>;
    async fn prune_scoped(&self, _opts: PruneOptions) -> Result<PruneReport> {
        Err(crate::Error::Unsupported("scoped prune".into()))
    }
    async fn disk_usage(&self) -> Result<DiskUsage> {
        Err(crate::Error::Unsupported("disk usage".into()))
    }
    /// Recorded events from `since` (unix seconds), then new ones. With
    /// `until` in the past only recorded ones are returned.
    async fn events_since(&self, _since: i64, _until: Option<i64>) -> Result<EventStream> {
        Err(crate::Error::Unsupported("past events".into()))
    }
    async fn events(&self) -> Result<EventStream>;
}
