//! The hullr engine: implements `hullr_core::Api` on top of the image store,
//! the runtime, the builder and the compose loader.
//!
//! The engine keeps no in-memory state that matters. Container records live
//! in `<root>/engine/containers/<id>.json`, runtime state is owned by each
//! container's shim, and events are appended to `<root>/engine/events.jsonl`.
//! That is what lets several `hullr` processes (CLI, TUI, daemon) share one
//! data root safely, with or without a daemon.

mod compose;
mod events;
mod health;
mod lock;
mod logs;
mod names;
mod netconfig;
mod networks;
mod records;
mod resolve;
mod ssh;
mod volumes;

use futures::StreamExt;
use hullr_core::api::{AttachStream, EventKind, EventStream, LogLineStream};
use hullr_core::paths::Paths;
use hullr_core::*;
use hullr_image::{ImageStore, StoredImage};
use hullr_runtime::{Runtime, RuntimeConfig, Status};
use records::Record;
use std::path::PathBuf;
use std::sync::Arc;

pub use health::health_loop;

pub struct Engine {
    pub(crate) paths: Paths,
    pub(crate) images: ImageStore,
    pub(crate) runtime: Runtime,
    pub(crate) mode: String,
    pub(crate) ssh: ssh::Relay,
}

impl Engine {
    /// Open (creating if needed) the data root. `exe` is the hullr binary the
    /// runtime re-execs for its helpers. `mode` is reported by `info`.
    pub fn open(paths: Paths, exe: PathBuf, mode: &str) -> Result<Arc<Self>> {
        paths.ensure().context("creating data root")?;
        std::fs::create_dir_all(records::dir(&paths))?;
        let images = ImageStore::open(paths.images())?;
        let runtime = Runtime::new(RuntimeConfig {
            containers_dir: paths.containers(),
            sandboxes_dir: paths.sandboxes(),
            exe,
        })?;
        Ok(Arc::new(Self { paths, images, runtime, mode: mode.to_string(), ssh: Default::default() }))
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    pub(crate) fn emit(&self, kind: EventKind, id: &str, name: &str) {
        events::append(&self.paths, kind, id, name);
    }

    /// Resolve an id, id prefix or name to a record.
    pub(crate) fn find_record(&self, key: &str) -> Result<Record> {
        records::find(&self.paths, key)
    }

    pub(crate) fn to_info(&self, r: &Record) -> ContainerInfo {
        let st = self.runtime.state(&r.id).ok();
        let state = match st.as_ref().map(|s| s.status) {
            Some(Status::Created) | None => ContainerState::Created,
            Some(Status::Running) => ContainerState::Running,
            Some(Status::Restarting) => ContainerState::Restarting,
            Some(Status::Exited) => ContainerState::Exited,
        };
        ContainerInfo {
            id: r.id.clone(),
            name: r.name.clone(),
            image: r.image.clone(),
            image_id: r.image_id.clone(),
            command: r.command.clone(),
            created: r.created,
            state,
            exit_code: st.as_ref().and_then(|s| s.exit_code),
            pid: st.as_ref().and_then(|s| s.pid),
            started_at: st.as_ref().and_then(|s| s.started_at),
            finished_at: st.as_ref().and_then(|s| s.finished_at),
            health: if state == ContainerState::Running { r.health } else { None },
            platform: r.platform.clone(),
            spec: r.spec.clone(),
        }
    }

    pub(crate) fn is_running(&self, id: &str) -> bool {
        matches!(
            self.runtime.state(id).map(|s| s.status),
            Ok(Status::Running) | Ok(Status::Restarting)
        )
    }

    /// True once the container process is gone (Docker NotRunning).
    fn process_exited(&self, id: &str) -> bool {
        match self.runtime.state(id) {
            Ok(st) => !matches!(st.status, Status::Running | Status::Restarting),
            Err(_) => false,
        }
    }

    /// Image ids used by any container record.
    pub(crate) fn images_in_use(&self) -> std::collections::HashSet<String> {
        records::list(&self.paths)
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.image_id)
            .collect()
    }

    /// Find an image locally, pulling according to `policy`.
    pub(crate) async fn ensure_image(
        &self,
        reference: &str,
        platform: Option<&Platform>,
        policy: PullPolicy,
        progress: ProgressFn,
    ) -> Result<StoredImage> {
        if policy != PullPolicy::Always {
            if let Some(img) = self.images.find(reference, platform)? {
                return Ok(img);
            }
            if policy == PullPolicy::Never {
                return Err(Error::NotFound(format!("image '{reference}' (pull policy is never)")));
            }
        }
        let r = ImageRef::parse(reference)?;
        progress(api::Progress::Status { message: format!("Pulling {}", r.short()) });
        let img = self.images.pull(&r, platform, progress).await?;
        self.emit(EventKind::ImagePulled, &img.info.id, &r.short());
        Ok(img)
    }

    /// Remove exited `--rm` containers whose owner is gone. Called lazily by
    /// listings and periodically by the daemon.
    pub fn collect_garbage(&self) {
        for r in records::list(&self.paths).unwrap_or_default() {
            if r.spec.auto_remove {
                if let Ok(st) = self.runtime.state(&r.id) {
                    if st.status == Status::Exited {
                        let _ = self.remove_now(&r);
                    }
                }
            }
        }
    }

    /// Build without ending the ssh session, which `compose up` shares
    /// between several builds.
    pub(crate) async fn build_in_session(&self, opts: &BuildOptions, progress: ProgressFn) -> Result<ImageInfo> {
        let host = BuildHostImpl { engine: self };
        let img = hullr_build::build(opts, &host, &self.paths.build(), progress).await?;
        self.emit(EventKind::ImageBuilt, &img.info.id, &opts.tags.join(","));
        Ok(img.info)
    }

    fn remove_now(&self, r: &Record) -> Result<()> {
        match self.runtime.remove(&r.id) {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let _lock = lock::FileLock::acquire(&self.paths.engine().join("create.lock"))?;
        let nets = networks::networks_of(r, &records::list(&self.paths)?);
        records::delete(&self.paths, &r.id)?;
        // Drop it from its peers' /etc/hosts.
        networks::refresh(self, &nets)?;
        self.emit(EventKind::ContainerRemoved, &r.id, &r.name);
        Ok(())
    }

    /// Start containers whose restart policy says they should be running
    /// but whose shim is gone (e.g. after a reboot). Used by the daemon.
    /// Goes through `start_container` so their networks are brought up
    /// first, and retries failures a few times (a peer they join may come
    /// up later in the same pass).
    pub async fn restore_restart_policies(&self) {
        const ATTEMPTS: u32 = 5;
        let recs = match records::list(&self.paths) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("hullr: restore: list containers: {e}");
                return;
            }
        };
        let with_state: Vec<_> = recs.into_iter().filter_map(|r| Some((self.runtime.state(&r.id).ok()?, r))).collect();
        let mut pending = boot_starts(&with_state);
        for attempt in 1..=ATTEMPTS {
            let mut failed = Vec::new();
            for (id, name) in pending {
                if let Err(e) = self.start_container(&id, false).await {
                    failed.push((id, name, e));
                }
            }
            if failed.is_empty() {
                return;
            }
            for (_, name, e) in &failed {
                let next = if attempt < ATTEMPTS { ", retrying" } else { ", giving up" };
                eprintln!("hullr: restore {name} (attempt {attempt}/{ATTEMPTS}): {e}{next}");
            }
            pending = failed.into_iter().map(|(id, name, _)| (id, name)).collect();
            if attempt < ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_secs(2 * attempt as u64)).await;
            }
        }
    }
}

/// The containers to start when the daemon comes up, as (id, name) in start
/// order. `always` brings a container back even after a user stop (as
/// Docker does on daemon start); `unless-stopped` only when it was not
/// stopped by the user. Containers that share another container's network
/// namespace start after the rest.
fn boot_starts(list: &[(hullr_runtime::RuntimeState, Record)]) -> Vec<(String, String)> {
    let mut out: Vec<&Record> = list
        .iter()
        .filter(|(st, r)| {
            st.status == Status::Exited
                && match r.spec.restart {
                    RestartPolicy::Always => true,
                    RestartPolicy::UnlessStopped => !st.stopped_by_user,
                    _ => false,
                }
        })
        .map(|(_, r)| r)
        .collect();
    out.sort_by_key(|r| (matches!(r.spec.network, NetworkMode::Container(_)), r.created));
    out.into_iter().map(|r| (r.id.clone(), r.name.clone())).collect()
}

#[async_trait::async_trait]
impl Api for Engine {
    async fn info(&self) -> Result<SystemInfo> {
        let caps = self.runtime.capabilities();
        let recs = records::list(&self.paths)?;
        let running = recs.iter().filter(|r| self.is_running(&r.id)).count();
        Ok(SystemInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            host_platform: Platform::host(),
            mode: self.mode.clone(),
            data_root: self.paths.root.clone(),
            rootless: caps.rootless,
            emulated_platforms: caps.emulated.iter().map(|p| p.to_string()).collect(),
            containers: recs.len(),
            running,
            images: self.images.list().map(|l| l.len()).unwrap_or(0),
            warnings: caps.warnings,
        })
    }

    async fn list_containers(&self, all: bool) -> Result<Vec<ContainerInfo>> {
        self.collect_garbage();
        let mut out: Vec<ContainerInfo> = records::list(&self.paths)?
            .iter()
            .map(|r| self.to_info(r))
            .filter(|c| all || c.state == ContainerState::Running || c.state == ContainerState::Restarting)
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.created));
        Ok(out)
    }

    async fn inspect_container(&self, id: &str) -> Result<ContainerInfo> {
        Ok(self.to_info(&self.find_record(id)?))
    }

    async fn create_container(&self, spec: ContainerSpec, progress: ProgressFn) -> Result<String> {
        resolve::create(self, spec, progress).await
    }

    async fn start_container(&self, id: &str, wait_for_attach: bool) -> Result<()> {
        let r = self.find_record(id)?;
        if self.is_running(&r.id) {
            return Ok(());
        }
        {
            let recs = records::list(&self.paths)?;
            for (net, _) in r.spec.sandbox_networks() {
                networks::ensure(self, &net, &recs)?;
            }
        }
        // Reassign any address that is no longer on its sandbox subnet,
        // then bring /etc/hosts and DNS up to date.
        {
            let _lock = lock::FileLock::acquire(&self.paths.engine().join("create.lock"))?;
            networks::heal_addresses(self, &r.id)?;
            let r = self.find_record(&r.id)?;
            networks::refresh(self, &networks::networks_of(&r, &networks::load(self)?))?;
        }
        self.runtime.start(&r.id, wait_for_attach).await?;
        records::set_health(&self.paths, &r.id, r.healthcheck.as_ref().map(|_| Health::Starting))?;
        self.emit(EventKind::ContainerStarted, &r.id, &r.name);
        Ok(())
    }

    async fn stop_container(&self, id: &str, timeout_secs: u32) -> Result<()> {
        let r = self.find_record(id)?;
        if self.is_running(&r.id) {
            let res = self.runtime.stop(&r.id, timeout_secs).await;
            // Docker emits die when the process exits, even if a later
            // cleanup step fails.
            if self.process_exited(&r.id) {
                self.emit(EventKind::ContainerDied, &r.id, &r.name);
            }
            res?;
        }
        Ok(())
    }

    async fn kill_container(&self, id: &str, signal: &str) -> Result<()> {
        let r = self.find_record(id)?;
        if !self.is_running(&r.id) {
            return Err(Error::Conflict(format!("container {} is not running", r.name)));
        }
        self.runtime.kill(&r.id, hullr_runtime::parse_signal(signal)?)
    }

    async fn restart_container(&self, id: &str, timeout_secs: u32) -> Result<()> {
        self.stop_container(id, timeout_secs).await?;
        self.start_container(id, false).await
    }

    async fn remove_container(&self, id: &str, force: bool) -> Result<()> {
        let r = self.find_record(id)?;
        if self.is_running(&r.id) {
            if !force {
                return Err(Error::Conflict(format!(
                    "container {} is running; stop it first or use --force",
                    r.name
                )));
            }
            self.runtime.kill(&r.id, 9)?;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(10), self.runtime.wait(&r.id)).await;
        }
        self.remove_now(&r)
    }

    async fn rename_container(&self, id: &str, name: &str) -> Result<()> {
        let name = name.trim_start_matches('/');
        if !names::valid(name) {
            return Err(Error::Invalid(format!("invalid container name '{name}'")));
        }
        let _lock = lock::FileLock::acquire(&self.paths.engine().join("create.lock"))?;
        let mut r = self.find_record(id)?;
        if records::list(&self.paths)?.iter().any(|o| o.name == name) {
            return Err(Error::Conflict(format!("container name '{name}' is already in use")));
        }
        r.name = name.to_string();
        r.spec.name = Some(name.to_string());
        records::save(&self.paths, &r)
    }

    async fn remove_container_volumes(&self, id: &str, force: bool) -> Result<()> {
        let r = self.find_record(id)?;
        self.remove_container(&r.id, force).await?;
        let rest = records::list(&self.paths)?;
        for v in r.anonymous_volumes() {
            if !rest.iter().any(|o| o.volumes.contains(&v)) {
                volumes::remove(&self.paths, &v)?;
                self.emit(EventKind::VolumeRemoved, &v, &v);
            }
        }
        Ok(())
    }

    async fn wait_container(&self, id: &str) -> Result<i32> {
        let r = self.find_record(id)?;
        self.runtime.wait(&r.id).await
    }

    async fn logs(&self, id: &str, opts: LogOptions) -> Result<LogLineStream> {
        let r = self.find_record(id)?;
        logs::stream(self.runtime.log_path(&r.id), opts, {
            let id = r.id.clone();
            let paths = self.paths.clone();
            // `follow` ends once the container is gone or exited for good.
            move || {
                let p = paths.container(&id).join("state.json");
                match std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<hullr_runtime::RuntimeState>(&b).ok()) {
                    Some(s) => matches!(s.status, Status::Running | Status::Restarting | Status::Created),
                    None => false,
                }
            }
        })
    }

    async fn stats(&self, id: &str) -> Result<Stats> {
        let r = self.find_record(id)?;
        if !self.is_running(&r.id) {
            return Ok(Stats::default());
        }
        self.runtime.stats(&r.id)
    }

    async fn attach(&self, id: &str) -> Result<AttachStream> {
        let r = self.find_record(id)?;
        Ok(Box::new(self.runtime.attach(&r.id).await?))
    }

    async fn exec(&self, id: &str, spec: ExecSpec) -> Result<AttachStream> {
        let r = self.find_record(id)?;
        if !self.is_running(&r.id) {
            return Err(Error::Conflict(format!("container {} is not running", r.name)));
        }
        Ok(Box::new(self.runtime.exec(&r.id, &spec).await?))
    }

    async fn list_images(&self) -> Result<Vec<ImageInfo>> {
        let mut l = self.images.list()?;
        l.sort_by_key(|c| std::cmp::Reverse(c.created));
        Ok(l)
    }

    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo> {
        Ok(self.images.get(reference)?.info)
    }

    async fn pull_image(&self, reference: &str, platform: Option<Platform>, progress: ProgressFn) -> Result<ImageInfo> {
        Ok(self.ensure_image(reference, platform.as_ref(), PullPolicy::Always, progress).await?.info)
    }

    async fn push_image(&self, reference: &str, progress: ProgressFn) -> Result<()> {
        let r = ImageRef::parse(reference)?;
        self.images.push(&r, progress).await
    }

    async fn tag_image(&self, source: &str, target: &str) -> Result<()> {
        let img = self.images.get(source)?;
        self.images.tag(&img.info.id, &ImageRef::parse(target)?)
    }

    async fn remove_image(&self, reference: &str, force: bool) -> Result<Vec<String>> {
        let used = self.images_in_use();
        let removed = self.images.remove(reference, force, &|id| used.contains(id))?;
        for id in &removed {
            self.emit(EventKind::ImageRemoved, id, reference);
        }
        Ok(removed)
    }

    async fn build_image(&self, opts: BuildOptions, progress: ProgressFn) -> Result<ImageInfo> {
        let r = self.build_in_session(&opts, progress).await;
        self.ssh.end(opts.ssh.as_ref());
        r
    }

    async fn build_ssh(&self, session: &str) -> Result<api::AttachStream> {
        self.ssh.offer(session)
    }

    async fn login(&self, registry: &str, username: &str, password: &str) -> Result<()> {
        self.images.login(registry, username, password).await
    }

    async fn logout(&self, registry: &str) -> Result<bool> {
        self.images.logout(registry)
    }

    async fn search(&self, term: &str, limit: u32) -> Result<Vec<SearchResult>> {
        self.images.search(term, limit).await
    }

    async fn list_networks(&self) -> Result<Vec<NetworkInfo>> {
        networks::list(self)
    }

    async fn inspect_network(&self, name: &str) -> Result<NetworkInfo> {
        netconfig::inspect(self, name)
    }

    async fn create_network(&self, cfg: hullr_core::NetworkConfig) -> Result<NetworkInfo> {
        netconfig::create(self, cfg)
    }

    async fn remove_network(&self, name: &str, force: bool) -> Result<()> {
        netconfig::remove(self, name, force)
    }

    async fn prune_networks(&self) -> Result<Vec<String>> {
        netconfig::prune(self)
    }

    async fn connect_network(&self, req: hullr_core::NetworkConnect) -> Result<()> {
        netconfig::connect(self, req)
    }

    async fn disconnect_network(&self, network: &str, container: &str) -> Result<()> {
        netconfig::disconnect(self, network, container)
    }

    async fn network_defaults(&self) -> Result<hullr_core::NetworkDefaults> {
        netconfig::defaults(&self.paths)
    }

    async fn set_network_defaults(&self, d: hullr_core::NetworkDefaults) -> Result<hullr_core::NetworkDefaults> {
        netconfig::set_defaults(self, d)
    }

    async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> {
        volumes::list(&self.paths)
    }

    async fn create_volume(&self, name: &str) -> Result<VolumeInfo> {
        self.create_volume_labeled(name, Default::default()).await
    }

    async fn create_volume_labeled(&self, name: &str, labels: std::collections::BTreeMap<String, String>) -> Result<VolumeInfo> {
        let (v, created) = volumes::ensure(&self.paths, name, labels)?;
        if created {
            self.emit(EventKind::VolumeCreated, name, name);
        }
        Ok(v)
    }

    async fn remove_volume(&self, name: &str, force: bool) -> Result<()> {
        let users: Vec<String> = records::list(&self.paths)?
            .into_iter()
            .filter(|r| r.volume_names().iter().any(|v| v == name))
            .map(|r| r.name)
            .collect();
        if !users.is_empty() && !force {
            return Err(Error::Conflict(format!("volume {name} is used by: {}", users.join(", "))));
        }
        volumes::remove(&self.paths, name)?;
        self.emit(EventKind::VolumeRemoved, name, name);
        Ok(())
    }

    async fn compose_up(&self, opts: ComposeOptions, progress: ProgressFn) -> Result<ComposeStatus> {
        compose::up(self, opts, progress).await
    }

    async fn compose_down(&self, opts: ComposeOptions, progress: ProgressFn) -> Result<()> {
        compose::down(self, opts, progress).await
    }

    async fn compose_ps(&self, opts: ComposeOptions) -> Result<ComposeStatus> {
        compose::ps(self, &opts)
    }

    async fn compose_list(&self) -> Result<Vec<ComposeStatus>> {
        compose::list(self)
    }

    async fn prune(&self, all_images: bool, prune_volumes: bool) -> Result<PruneReport> {
        self.prune_scoped(PruneOptions {
            containers: true,
            images: true,
            all_images,
            volumes: prune_volumes,
            all_volumes: prune_volumes,
            build_cache: true,
            ..Default::default()
        })
        .await
    }

    async fn prune_scoped(&self, o: PruneOptions) -> Result<PruneReport> {
        let mut report = PruneReport::default();
        if o.containers {
            for r in records::list(&self.paths)? {
                if o.matches(r.created, &r.spec.labels) && !self.is_running(&r.id) && self.remove_now(&r).is_ok() {
                    report.containers.push(r.id);
                }
            }
        }
        if o.images {
            // Images the filters protect count as used.
            let mut used = self.images_in_use();
            used.extend(self.images.list()?.into_iter().filter(|i| !o.matches(i.created, &i.config.labels)).map(|i| i.id));
            let (imgs, bytes) = self.images.prune(o.all_images, &|id| used.contains(id))?;
            report.images = imgs;
            report.bytes_reclaimed += bytes;
        }
        if o.build_cache {
            report.bytes_reclaimed +=
                hullr_build::prune_caches(&self.paths.build_cache(), &|p| self.runtime.remove_tree(p))?;
        }
        if o.volumes {
            let in_use: std::collections::HashSet<String> =
                records::list(&self.paths)?.iter().flat_map(|r| r.volume_names()).collect();
            for v in volumes::list(&self.paths)? {
                let wanted = o.all_volumes || volumes::is_anonymous(&v.name);
                if wanted && !in_use.contains(&v.name) && o.matches(v.created, &v.labels) {
                    let size = volumes::size(&v.path);
                    if volumes::remove(&self.paths, &v.name).is_ok() {
                        report.bytes_reclaimed += size;
                        report.volumes.push(v.name);
                    }
                }
            }
        }
        Ok(report)
    }

    async fn disk_usage(&self) -> Result<DiskUsage> {
        let recs = records::list(&self.paths)?;
        let used = self.images_in_use();
        let item = |id: &str, name: String, size, active| UsageItem { id: id.to_string(), name, size, active };
        Ok(DiskUsage {
            images: self
                .images
                .list()?
                .iter()
                .map(|i| item(&i.id, i.repo_tags.join(", "), i.size, used.contains(&i.id)))
                .collect(),
            containers: recs
                .iter()
                .map(|r| item(&r.id, r.name.clone(), volumes::size(&self.paths.container(&r.id).join("upper")), self.is_running(&r.id)))
                .collect(),
            volumes: volumes::list(&self.paths)?
                .iter()
                .map(|v| item(&v.name, v.name.clone(), volumes::size(&v.path), recs.iter().any(|r| r.volumes.contains(&v.name))))
                .collect(),
            build_cache: hullr_build::tree_size(&self.paths.build_cache()),
        })
    }

    async fn events_since(&self, since: i64, until: Option<i64>) -> Result<EventStream> {
        Ok(events::since(&self.paths, since, until).boxed())
    }

    async fn events(&self) -> Result<EventStream> {
        Ok(events::follow(&self.paths).boxed())
    }
}

/// Adapter giving the builder access to the store and runtime.
struct BuildHostImpl<'a> {
    engine: &'a Engine,
}

#[async_trait::async_trait]
impl hullr_build::BuildHost for BuildHostImpl<'_> {
    fn store(&self) -> &ImageStore {
        &self.engine.images
    }

    async fn base_image(
        &self,
        reference: &str,
        platform: Option<&Platform>,
        pull_always: bool,
        progress: ProgressFn,
    ) -> Result<StoredImage> {
        let policy = if pull_always { PullPolicy::Always } else { PullPolicy::Missing };
        self.engine.ensure_image(reference, platform, policy, progress).await
    }

    async fn run(
        &self,
        rootfs: &std::path::Path,
        step: RunStep,
        platform: &Platform,
        output: &(dyn for<'b> Fn(LogStream, &'b [u8]) + Send + Sync),
    ) -> Result<i32> {
        self.engine.runtime.run_in_rootfs(rootfs, step, platform, output).await
    }

    fn cache_dir(&self) -> PathBuf {
        self.engine.paths.build_cache()
    }

    fn ssh_agent(&self, fwd: &SshForward, id: &str) -> Result<hullr_build::SshAgent> {
        self.engine.ssh.listen(fwd, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, name: &str) -> Record {
        Record {
            id: id.into(),
            name: name.into(),
            image: "alpine".into(),
            image_id: "sha256:x".into(),
            command: vec![],
            created: 1,
            platform: Platform::host(),
            spec: ContainerSpec::default(),
            healthcheck: None,
            health: None,
            volumes: vec![],
        }
    }

    fn engine(dir: &std::path::Path) -> Arc<Engine> {
        Engine::open(Paths::new(dir), "hullr".into(), "test").unwrap()
    }

    fn exited(by_user: bool) -> hullr_runtime::RuntimeState {
        hullr_runtime::RuntimeState {
            status: Status::Exited,
            pid: None,
            exit_code: Some(137),
            started_at: None,
            finished_at: None,
            restart_count: 0,
            stopped_by_user: by_user,
        }
    }

    #[test]
    fn boot_starts_follows_restart_policy() {
        let rec = |id: &str, p: RestartPolicy, created: i64, net: NetworkMode| {
            let mut r = record(id, id);
            r.spec.restart = p;
            r.spec.network = net;
            r.created = created;
            r
        };
        let sb = || NetworkMode::Sandbox("proj".into());
        let running = hullr_runtime::RuntimeState { status: Status::Running, ..exited(false) };
        let list = vec![
            (exited(false), rec("joiner", RestartPolicy::Always, 1, NetworkMode::Container("web".into()))),
            (exited(false), rec("web", RestartPolicy::UnlessStopped, 3, sb())),
            (exited(true), rec("stopped", RestartPolicy::UnlessStopped, 2, sb())),
            (exited(true), rec("always", RestartPolicy::Always, 2, sb())),
            (exited(false), rec("no", RestartPolicy::No, 2, sb())),
            (exited(false), rec("fail", RestartPolicy::OnFailure(3), 2, sb())),
            (running, rec("up", RestartPolicy::Always, 2, sb())),
        ];
        let ids: Vec<_> = boot_starts(&list).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["always", "web", "joiner"]);
    }

    #[tokio::test]
    async fn rename() {
        let t = tempfile::tempdir().unwrap();
        let e = engine(t.path());
        records::save(&e.paths, &record("a1", "web")).unwrap();
        records::save(&e.paths, &record("b2", "db")).unwrap();
        e.rename_container("web", "www").await.unwrap();
        assert_eq!(e.find_record("a1").unwrap().name, "www");
        assert!(matches!(e.rename_container("www", "db").await, Err(Error::Conflict(_))));
        assert!(matches!(e.rename_container("www", "../x").await, Err(Error::Invalid(_))));
    }

    #[tokio::test]
    async fn volume_prune_keeps_named_used_and_filtered() {
        let t = tempfile::tempdir().unwrap();
        let e = engine(t.path());
        let (anon, used) = ("a".repeat(32), "b".repeat(32));
        for v in [anon.as_str(), used.as_str(), "data"] {
            e.create_volume(v).await.unwrap();
        }
        e.create_volume_labeled("kept", [("keep".to_string(), String::new())].into()).await.unwrap();
        let mut r = record("a1", "web");
        r.volumes = vec![used.clone()];
        assert_eq!(r.anonymous_volumes(), [used.clone()]);
        records::save(&e.paths, &r).unwrap();

        let o = PruneOptions { volumes: true, ..Default::default() };
        assert_eq!(e.prune_scoped(o.clone()).await.unwrap().volumes, [anon]);
        let all = PruneOptions { all_volumes: true, not_labels: vec![("keep".into(), None)], ..o };
        assert_eq!(e.prune_scoped(all).await.unwrap().volumes, ["data"]);
        let du = e.disk_usage().await.unwrap();
        assert_eq!(du.volumes.iter().map(|v| (v.name.as_str(), v.active)).collect::<Vec<_>>(), [(used.as_str(), true), ("kept", false)]);
    }
}
