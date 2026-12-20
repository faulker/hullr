//! Compose file loading: discovery, multi-file merge, interpolation,
//! resolution into typed services, ordering and `ContainerSpec` generation.

use hullr_core::{
    DeviceMapping,
    labels, BuildOptions, BuildSecret, ComposeOptions, ContainerSpec, Error, HealthOverride, Mount, NetworkMode, Platform,
    PortMapping, RestartPolicy, Result, SshForward,
};
use indexmap::IndexMap;
use serde_yaml::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod extends;
mod include;
pub mod interpolate;
mod merge;
mod resolve;
pub mod shell;
pub mod units;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    pub services: IndexMap<String, Service>,
    /// Declared top-level named volumes (unprefixed name -> external flag).
    pub volumes: IndexMap<String, VolumeDef>,
    /// Declared top-level networks (key -> external flag / explicit name).
    pub networks: IndexMap<String, NetworkDef>,
    /// Non-fatal problems found while loading (unknown keys, undeclared
    /// volumes). Front ends should print these.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VolumeDef {
    pub external: bool,
    /// Explicit `name:`; otherwise `<project>_<key>`.
    pub name: Option<String>,
}

/// A top-level network: `external` / `name` as for volumes, plus the
/// settings hullr supports on its own networks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetworkDef {
    pub external: bool,
    /// Explicit `name:`; otherwise `<project>_<key>`.
    pub name: Option<String>,
    /// Second octet of `ipam.config[0].subnet` (`10.N.0.0/16`).
    pub subnet: Option<u8>,
    pub internal: bool,
    pub labels: BTreeMap<String, String>,
    /// `x-hullr-dns.upstreams`.
    pub dns_upstreams: Vec<String>,
    /// `x-hullr-dns.search`.
    pub dns_search: Vec<String>,
}

/// A network a service joins (`networks:` entry), by top-level key.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceNetwork {
    pub key: String,
    pub aliases: Vec<String>,
    /// `ipv4_address:` on this network.
    pub ipv4_address: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildDef {
    pub context: PathBuf,
    /// Absolute path when given in the compose file.
    pub dockerfile: Option<PathBuf>,
    /// `dockerfile_inline:` text, used instead of a file.
    pub dockerfile_inline: Option<String>,
    pub args: BTreeMap<String, String>,
    pub target: Option<String>,
    pub secrets: Vec<SecretRef>,
    /// `id` or `id=socket`, as in `build --ssh`.
    pub ssh: Vec<String>,
    /// `build.pull: true`: always re-fetch the `FROM` images.
    pub pull: bool,
}

/// A service's `pull_policy:`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServicePull {
    /// Pull only when the image is not on disk (Docker's default).
    #[default]
    Missing,
    /// Check the registry on every `up` and pull a newer image if there is
    /// one. Docker's `daily`, `weekly` and `every_<duration>` map here too.
    Always,
    /// Never pull: the image must already be on disk.
    Never,
    /// Rebuild on every `up` (services with a `build:` section).
    Build,
}

/// A build secret and where its value comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretRef {
    /// Name inside the build.
    pub id: String,
    pub source: SecretSource,
}

#[derive(Clone, PartialEq)]
pub enum SecretSource {
    File(PathBuf),
    /// From `environment:`; `Debug` never shows it.
    Value(String),
}

impl std::fmt::Debug for SecretSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretSource::File(p) => write!(f, "File({})", p.display()),
            SecretSource::Value(_) => f.write_str("Value(<redacted>)"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependsCondition {
    Started,
    Healthy,
    CompletedSuccessfully,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub service: String,
    pub condition: DependsCondition,
    /// False when the dependency may be missing or disabled by profiles.
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub name: String,
    pub image: Option<String>,
    pub build: Option<BuildDef>,
    pub container_name: Option<String>,
    pub command: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    /// `KEY=VALUE`, env_file entries already merged in (environment wins).
    pub environment: Vec<String>,
    pub ports: Vec<PortMapping>,
    /// Resolved: bind sources absolute, named volume sources are the full
    /// volume name (`<project>_<name>` unless external / explicit name).
    pub volumes: Vec<Mount>,
    pub depends_on: Vec<Dependency>,
    pub healthcheck: Option<HealthOverride>,
    pub restart: RestartPolicy,
    pub working_dir: Option<String>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub platform: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub tty: bool,
    pub stdin_open: bool,
    pub extra_hosts: Vec<(String, String)>,
    pub profiles: Vec<String>,
    pub mem_limit: Option<u64>,
    pub cpus: Option<f64>,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub devices: Vec<DeviceMapping>,
    /// `host`, `none`, `service:X` or `container:X`; `None` is the sandbox.
    pub network_mode: Option<String>,
    /// Networks joined, in order (the first is the primary). Empty means
    /// the project's `default` network.
    pub networks: Vec<ServiceNetwork>,
    pub shm_size: Option<u64>,
    pub group_add: Vec<String>,
    /// Docker security options, validated by [`hullr_core::SecurityOpts`].
    pub security_opt: Vec<String>,
    pub dns: Vec<String>,
    pub dns_search: Vec<String>,
    /// `dns_opt:` resolver options.
    pub dns_opt: Vec<String>,
    pub pull_policy: ServicePull,
}

const DEFAULT_FILES: &[&str] = &["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

/// Compose files to load when none are given, like Docker: search `dir`
/// and then each parent for the first default name, plus its matching
/// override file(s). Returns the directory they were found in, which becomes
/// the project directory.
fn discover_files(dir: &Path) -> Result<(PathBuf, Vec<PathBuf>)> {
    for d in dir.ancestors() {
        for base in DEFAULT_FILES {
            let p = d.join(base);
            if !p.is_file() {
                continue;
            }
            let stem = base.rsplit_once('.').map(|x| x.0).unwrap_or(base);
            let mut files = vec![p];
            for ext in ["yaml", "yml"] {
                let o = d.join(format!("{stem}.override.{ext}"));
                if o.is_file() {
                    files.push(o);
                }
            }
            return Ok((d.to_path_buf(), files));
        }
    }
    Err(Error::NotFound(format!(
        "no compose file found in {} or any parent directory (looked for {})",
        dir.display(),
        DEFAULT_FILES.join(", ")
    )))
}

/// Variables for interpolation.
type Env = BTreeMap<String, String>;

/// Merged compose files, before services are resolved.
struct Model {
    root: Value,
    env: Env,
    /// Environments of services that came from an include.
    envs: BTreeMap<String, Env>,
}

/// Read and interpolate one compose file.
fn read_file(f: &Path, env: &Env) -> Result<Value> {
    let text = std::fs::read_to_string(f)
        .map_err(Error::from)
        .map_err(|e| Error::Invalid(format!("cannot read {}: {e}", f.display())))?;
    let at = |e: String| Error::Invalid(format!("{}: {e}", f.display()));
    let mut v: Value = serde_yaml::from_str(&text).map_err(|e| at(e.to_string()))?;
    v.apply_merge().map_err(|e| at(e.to_string()))?;
    interpolate_value(&mut v, &|k| env.get(k).cloned()).map_err(|e| at(e.to_string()))?;
    Ok(v)
}

/// Load `files` as one project: extends, merging, then includes. `stack` is
/// the chain of files being included, to catch cycles.
fn load_files(files: &[PathBuf], dir: &Path, env: &Env, stack: &[PathBuf]) -> Result<Model> {
    let mut merged: Option<Value> = None;
    let mut includes: Vec<Value> = Vec::new();
    for f in files {
        let mut v = read_file(f, env)?;
        if v.is_null() {
            continue;
        }
        extends::apply(&mut v, f, dir, env)?;
        if let Value::Mapping(m) = &mut v {
            match m.remove("include") {
                Some(Value::Sequence(items)) => includes.extend(items),
                None | Some(Value::Null) => {}
                Some(_) => return Err(Error::Invalid(format!("{}: 'include' must be a list", f.display()))),
            }
        }
        merged = Some(match merged {
            None => v,
            Some(base) => merge::merge(base, v),
        });
    }
    let mut root = merged.unwrap_or(Value::Null);
    merge::strip_tags(&mut root);
    let mut model = Model { root, env: env.clone(), envs: BTreeMap::new() };
    if !includes.is_empty() {
        let stack: Vec<PathBuf> = stack.iter().chain(files).cloned().collect();
        include::apply(&mut model, includes, dir, env, &stack)?;
    }
    Ok(model)
}

/// Load, merge (override files) and interpolate per `opts`.
pub fn load(opts: &ComposeOptions) -> Result<Project> {
    let process: BTreeMap<String, String> = std::env::vars().collect();
    load_with_process_env(opts, &process)
}

/// Like [`load`] with an explicit process environment (for tests).
pub fn load_with_process_env(opts: &ComposeOptions, process: &BTreeMap<String, String>) -> Result<Project> {
    load_full(opts, process).map(|(p, _)| p)
}

/// The project as `compose config` prints it: the merged, interpolated
/// model (extends and includes applied) with the resolved project `name`
/// first and services disabled by their profiles left out. The model is
/// fully validated, so a bad file fails here like it would on `up`.
pub fn config(opts: &ComposeOptions) -> Result<(Project, Value)> {
    let process: BTreeMap<String, String> = std::env::vars().collect();
    config_with_process_env(opts, &process)
}

/// Like [`config`] with an explicit process environment (for tests).
pub fn config_with_process_env(opts: &ComposeOptions, process: &BTreeMap<String, String>) -> Result<(Project, Value)> {
    let (project, root) = load_full(opts, process)?;
    let Value::Mapping(mut root) = root else { unreachable!("load_full checks the root is a mapping") };
    root.remove("version");
    if let Some(Value::Mapping(svcs)) = root.get_mut("services") {
        svcs.retain(|k, _| resolve::scalar(k).is_some_and(|k| project.services.contains_key(&k)));
    }
    let mut out = serde_yaml::Mapping::new();
    out.insert("name".into(), Value::String(project.name.clone()));
    root.remove("name");
    out.extend(root);
    Ok((project, Value::Mapping(out)))
}

/// Load the project and also return the merged model it was resolved from.
fn load_full(opts: &ComposeOptions, process: &BTreeMap<String, String>) -> Result<(Project, Value)> {
    let dir = if opts.project_dir.is_absolute() {
        opts.project_dir.clone()
    } else {
        std::env::current_dir().map(|c| c.join(&opts.project_dir)).unwrap_or_else(|_| opts.project_dir.clone())
    };
    let dir = hullr_core::normalize(&dir);
    let (dir, files) = if opts.files.is_empty() {
        discover_files(&dir)?
    } else {
        let files = opts.files.iter().map(|f| if f.is_absolute() { f.clone() } else { dir.join(f) }).collect();
        (dir, files)
    };

    // precedence: opts.env > process env > .env
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(dir.join(".env")) {
        env.extend(interpolate::parse_dotenv(&text));
    }
    env.extend(process.iter().map(|(k, v)| (k.clone(), v.clone())));
    env.extend(opts.env.iter().map(|(k, v)| (k.clone(), v.clone())));

    let model = load_files(&files, &dir, &env, &[])?;
    let root = &model.root;
    let root = root
        .as_mapping()
        .ok_or_else(|| Error::Invalid("compose file must be a mapping".into()))?;

    let mut warnings = Vec::new();
    for k in root.keys() {
        let k = k.as_str().unwrap_or("?");
        match k {
            "services" | "volumes" | "name" | "version" | "networks" | "include" => {}
            k if k.starts_with("x-") => {}
            "secrets" => {}
            "configs" => warnings.push(format!("top-level '{k}' is not supported and was ignored")),
            _ => warnings.push(format!("unknown top-level key '{k}' ignored")),
        }
    }

    let name = project_name(
        opts.project_name.as_deref(),
        root.get("name").and_then(resolve::scalar).as_deref(),
        env.get("COMPOSE_PROJECT_NAME").map(String::as_str),
        &dir,
    );

    let volumes = external_defs(root.get("volumes"));
    let networks = network_defs(root.get("networks"), &mut warnings)?;

    let secrets = resolve::resolve_secrets(&dir, &env, root.get("secrets"))?;

    let active: BTreeSet<String> = env
        .get("COMPOSE_PROFILES")
        .map(|p| p.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    let mut services: IndexMap<String, Service> = IndexMap::new();
    let mut disabled: BTreeSet<String> = BTreeSet::new();
    let svc_map = match root.get("services") {
        Some(Value::Mapping(m)) => m,
        _ => return Err(Error::Invalid("compose file has no 'services'".into())),
    };
    for (k, v) in svc_map {
        let sname = resolve::scalar(k).ok_or_else(|| Error::Invalid("service names must be strings".into()))?;
        let Value::Mapping(sm) = v else {
            return Err(Error::Invalid(format!("service '{sname}' must be a mapping")));
        };
        let env = model.envs.get(&sname).unwrap_or(&env);
        let mut ctx = resolve::Ctx {
            dir: &dir,
            project: &name,
            env,
            volumes: &volumes,
            networks: &networks,
            secrets: &secrets,
            warnings: &mut warnings,
        };
        let svc = resolve::resolve_service(&mut ctx, &sname, sm)?;
        let enabled = svc.profiles.is_empty()
            || active.contains("*")
            || svc.profiles.iter().any(|p| active.contains(p))
            || opts.services.contains(&sname);
        if enabled {
            services.insert(sname, svc);
        } else {
            disabled.insert(sname);
        }
    }

    let enabled: BTreeSet<String> = services.keys().cloned().collect();
    for s in services.values_mut() {
        s.depends_on.retain(|d| d.required || enabled.contains(&d.service));
    }
    for s in services.values() {
        for d in &s.depends_on {
            if !services.contains_key(&d.service) {
                return Err(if disabled.contains(&d.service) {
                    Error::Invalid(format!(
                        "service '{}' depends on '{}', which is disabled by its profiles",
                        s.name, d.service
                    ))
                } else {
                    Error::Invalid(format!("service '{}' depends on undefined service '{}'", s.name, d.service))
                });
            }
        }
    }

    Ok((Project { name, dir, services, volumes, networks, warnings }, model.root))
}

/// Top-level `volumes:` / `networks:` entries: `external` (bool or the
/// legacy `{name: x}` form) and `name`.
fn external_defs(v: Option<&Value>) -> IndexMap<String, VolumeDef> {
    let mut out = IndexMap::new();
    let Some(Value::Mapping(vm)) = v else { return out };
    for (k, v) in vm {
        let Some(key) = resolve::scalar(k) else { continue };
        let mut def = VolumeDef::default();
        if let Value::Mapping(m) = v {
            match m.get("external") {
                Some(Value::Mapping(ext)) => {
                    def.external = true;
                    def.name = ext.get("name").and_then(resolve::scalar);
                }
                Some(e) => def.external = matches!(e, Value::Bool(true)) || e.as_str() == Some("true"),
                None => {}
            }
            if let Some(n) = m.get("name").and_then(resolve::scalar) {
                def.name = Some(n);
            }
        }
        out.insert(key, def);
    }
    out
}

/// Top-level `networks:` entries: external/name plus `ipam` subnet,
/// `internal`, `labels` and `x-hullr-dns`. Unsupported keys warn.
fn network_defs(v: Option<&Value>, warnings: &mut Vec<String>) -> Result<IndexMap<String, NetworkDef>> {
    let mut out = IndexMap::new();
    let Some(Value::Mapping(vm)) = v else { return Ok(out) };
    let base = external_defs(v);
    for (k, v) in vm {
        let Some(key) = resolve::scalar(k) else { continue };
        let b = base.get(&key).cloned().unwrap_or_default();
        let mut def = NetworkDef { external: b.external, name: b.name, ..Default::default() };
        let bad = |msg: String| Error::Invalid(format!("network '{key}': {msg}"));
        if let Value::Mapping(m) = v {
            for (ok, ov) in m {
                match ok.as_str().unwrap_or("?") {
                    "external" | "name" | "attachable" => {}
                    "driver" => {
                        if let Some(d) = resolve::scalar(ov).filter(|d| d != "bridge") {
                            warnings.push(format!("network '{key}': driver '{d}' ignored (hullr networks are bridges)"));
                        }
                    }
                    "internal" => {
                        def.internal = matches!(ov, Value::Bool(true)) || ov.as_str() == Some("true");
                    }
                    "labels" => {
                        def.labels = resolve::kv_pairs("", "labels", ov)
                            .map_err(|e| bad(e.to_string()))?
                            .into_iter()
                            .map(|(k, v)| (k, v.unwrap_or_default()))
                            .collect();
                    }
                    "ipam" => {
                        let Value::Mapping(ipam) = ov else { return Err(bad("'ipam' must be a mapping".into())) };
                        for ik in ipam.keys() {
                            match ik.as_str().unwrap_or("?") {
                                "config" => {}
                                "driver" if ipam.get("driver").and_then(resolve::scalar).as_deref() == Some("default") => {}
                                other => warnings.push(format!("network '{key}': ipam option '{other}' ignored")),
                            }
                        }
                        let cfg = match ipam.get("config") {
                            Some(Value::Sequence(c)) => c.as_slice(),
                            None | Some(Value::Null) => &[],
                            Some(_) => return Err(bad("'ipam.config' must be a list".into())),
                        };
                        if cfg.len() > 1 {
                            warnings.push(format!("network '{key}': only the first ipam.config entry is used"));
                        }
                        if let Some(Value::Mapping(c)) = cfg.first() {
                            for ck in c.keys() {
                                match ck.as_str().unwrap_or("?") {
                                    "subnet" => {}
                                    other => warnings.push(format!("network '{key}': ipam option '{other}' ignored")),
                                }
                            }
                            if let Some(s) = c.get("subnet").and_then(resolve::scalar) {
                                def.subnet = Some(
                                    hullr_core::parse_sandbox_subnet(&s).map_err(|e| bad(format!("ipam subnet '{s}': {e}")))?,
                                );
                            }
                        }
                    }
                    "x-hullr-dns" => {
                        let Value::Mapping(d) = ov else { return Err(bad("'x-hullr-dns' must be a mapping".into())) };
                        let list = |name: &str| -> Result<Vec<String>> {
                            match d.get(name).filter(|v| !v.is_null()) {
                                None => Ok(vec![]),
                                Some(v) => resolve::string_list("", name, v).map_err(|e| bad(e.to_string())),
                            }
                        };
                        def.dns_upstreams = list("upstreams")?;
                        def.dns_search = list("search")?;
                        for dk in d.keys() {
                            match dk.as_str().unwrap_or("?") {
                                "upstreams" | "search" => {}
                                other => warnings.push(format!("network '{key}': x-hullr-dns option '{other}' ignored")),
                            }
                        }
                    }
                    k if k.starts_with("x-") => {}
                    other => warnings.push(format!("network '{key}': option '{other}' ignored")),
                }
            }
        }
        out.insert(key, def);
    }
    Ok(out)
}

fn interpolate_value(v: &mut Value, lookup: &dyn Fn(&str) -> Option<String>) -> Result<()> {
    match v {
        Value::String(s) => *s = interpolate::interpolate(s, lookup)?,
        Value::Sequence(seq) => {
            for x in seq {
                interpolate_value(x, lookup)?;
            }
        }
        Value::Mapping(m) => {
            for (_, x) in m.iter_mut() {
                interpolate_value(x, lookup)?;
            }
        }
        Value::Tagged(t) => interpolate_value(&mut t.value, lookup)?,
        _ => {}
    }
    Ok(())
}

/// Explicit > file `name:` > `COMPOSE_PROJECT_NAME` > directory name.
fn project_name(explicit: Option<&str>, file: Option<&str>, envname: Option<&str>, dir: &Path) -> String {
    let raw = [explicit, file, envname]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            dir.canonicalize()
                .ok()
                .as_deref()
                .unwrap_or(dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    normalize_project_name(&raw)
}

/// Lowercase and keep only `[a-z0-9_-]`; must start alphanumeric.
pub fn normalize_project_name(raw: &str) -> String {
    let s: String = raw
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .collect();
    let s = s.trim_start_matches(['-', '_']).to_string();
    if s.is_empty() {
        "default".into()
    } else {
        s
    }
}

impl Project {
    /// Topological start order of `only` (all if empty) plus their deps.
    /// Ties are broken by file order.
    pub fn start_order(&self, only: &[String]) -> Result<Vec<String>> {
        let mut include: BTreeSet<&str> = BTreeSet::new();
        if only.is_empty() {
            include.extend(self.services.keys().map(String::as_str));
        } else {
            let mut stack: Vec<&str> = Vec::new();
            for o in only {
                let (k, _) = self
                    .services
                    .get_key_value(o.as_str())
                    .ok_or_else(|| Error::NotFound(format!("no such service '{o}'")))?;
                stack.push(k);
            }
            while let Some(n) = stack.pop() {
                if include.insert(n) {
                    for d in &self.services[n].depends_on {
                        stack.push(&d.service);
                    }
                }
            }
        }
        let mut done: BTreeSet<&str> = BTreeSet::new();
        let mut order: Vec<String> = Vec::new();
        while order.len() < include.len() {
            let next = self.services.keys().map(String::as_str).find(|n| {
                include.contains(n)
                    && !done.contains(n)
                    && self.services[*n].depends_on.iter().all(|d| done.contains(d.service.as_str()))
            });
            match next {
                Some(n) => {
                    done.insert(n);
                    order.push(n.to_string());
                }
                None => {
                    let remaining: Vec<&str> =
                        include.iter().copied().filter(|n| !done.contains(n)).collect();
                    return Err(Error::Invalid(format!(
                        "dependency cycle: {}",
                        self.find_cycle(&remaining).join(" -> ")
                    )));
                }
            }
        }
        Ok(order)
    }

    /// Services `up` acts on, in start order: the requested ones plus their
    /// dependencies, or only the requested ones with `no_deps`.
    pub fn up_order(&self, opts: &ComposeOptions) -> Result<Vec<String>> {
        let mut order = self.start_order(&opts.services)?;
        if opts.no_deps && !opts.services.is_empty() {
            order.retain(|s| opts.services.contains(s));
        }
        Ok(order)
    }

    /// Find one cycle among `candidates` (all of which are stuck), returned
    /// as `a, b, a`.
    fn find_cycle(&self, candidates: &[&str]) -> Vec<String> {
        let mut path: Vec<&str> = Vec::new();
        let mut cur = candidates[0];
        loop {
            if let Some(pos) = path.iter().position(|p| *p == cur) {
                let mut cyc: Vec<String> = path[pos..].iter().map(|s| s.to_string()).collect();
                cyc.push(cur.to_string());
                return cyc;
            }
            path.push(cur);
            let next = self.services[cur]
                .depends_on
                .iter()
                .map(|d| d.service.as_str())
                .find(|d| candidates.contains(d));
            match next {
                Some(n) => cur = n,
                None => return vec![cur.to_string()],
            }
        }
    }

    /// Image name to run/build for a service (`image:` or `<project>-<svc>`).
    pub fn image_name(&self, service: &str) -> String {
        self.services
            .get(service)
            .and_then(|s| s.image.clone())
            .unwrap_or_else(|| format!("{}-{}", self.name, service))
    }

    /// Options to build `service` from its `build:` section, reading secrets.
    pub fn build_options(&self, service: &str, b: &BuildDef, ssh: Option<&SshForward>) -> Result<BuildOptions> {
        let platform = self.services.get(service).and_then(|s| s.platform.as_deref());
        let secrets = b
            .secrets
            .iter()
            .map(|s| {
                let value = match &s.source {
                    SecretSource::Value(v) => v.clone().into_bytes(),
                    SecretSource::File(p) => std::fs::read(p)
                        .map_err(|e| Error::Invalid(format!("service '{service}': reading secret {}: {e}", p.display())))?,
                };
                Ok(BuildSecret { id: s.id.clone(), value })
            })
            .collect::<Result<_>>()?;
        // Only the agents this service asks for.
        let ids: Vec<String> = b.ssh.iter().map(|s| s.split('=').next().unwrap_or(s).to_string()).collect();
        let ssh = ssh.filter(|_| !ids.is_empty()).map(|f| SshForward { session: f.session.clone(), ids });
        Ok(BuildOptions {
            context: b.context.clone(),
            dockerfile: b.dockerfile.clone(),
            dockerfile_inline: b.dockerfile_inline.clone(),
            tags: vec![self.image_name(service)],
            build_args: b.args.clone(),
            target: b.target.clone(),
            platform: platform.map(Platform::parse).transpose()?,
            secrets,
            ssh,
            pull: b.pull,
            ..Default::default()
        })
    }

    /// Container name: `container_name` or `<project>-<svc>-1`.
    pub fn container_name(&self, service: &str) -> String {
        self.services
            .get(service)
            .and_then(|s| s.container_name.clone())
            .unwrap_or_else(|| format!("{}-{}-1", self.name, service))
    }

    /// The ContainerSpec for a service: its first network as the primary
    /// sandbox, the others as extra networks, the service name (plus any
    /// `aliases:`) as names peers resolve, compose labels set. Addresses and
    /// /etc/hosts peers are filled in by the engine.
    pub fn container_spec(&self, service: &str) -> Result<ContainerSpec> {
        let svc = self
            .services
            .get(service)
            .ok_or_else(|| Error::NotFound(format!("no such service '{service}'")))?;
        let mut aliases = vec![service.to_string()];
        // The first listed network is the primary: its aliases are
        // container-wide, the rest stay on their own network.
        let mut ip = None;
        let mut networks = vec![];
        if svc.network_mode.is_none() {
            if let Some((first, rest)) = svc.networks.split_first() {
                for a in &first.aliases {
                    if !aliases.contains(a) {
                        aliases.push(a.clone());
                    }
                }
                ip = first.ipv4_address.clone();
                networks = rest
                    .iter()
                    .map(|n| hullr_core::NetworkAttach {
                        name: self.network_name(&n.key),
                        ip: n.ipv4_address.clone(),
                        aliases: n.aliases.clone(),
                    })
                    .collect();
            }
        }

        let mut lbl = svc.labels.clone();
        lbl.insert(labels::PROJECT.into(), self.name.clone());
        lbl.insert(labels::SERVICE.into(), service.into());
        lbl.insert(labels::CONFIG_HASH.into(), self.config_hash(service));

        Ok(ContainerSpec {
            name: Some(self.container_name(service)),
            image: self.image_name(service),
            platform: svc.platform.as_deref().map(Platform::parse).transpose()?,
            entrypoint: svc.entrypoint.clone(),
            cmd: svc.command.clone(),
            env: svc.environment.clone(),
            working_dir: svc.working_dir.clone(),
            user: svc.user.clone(),
            hostname: Some(svc.hostname.clone().unwrap_or_else(|| service.to_string())),
            ports: svc.ports.clone(),
            mounts: svc.volumes.clone(),
            network: self.network_mode(service),
            ip,
            networks,
            aliases,
            dns: svc.dns.clone(),
            dns_search: svc.dns_search.clone(),
            dns_options: svc.dns_opt.clone(),
            extra_hosts: svc.extra_hosts.clone(),
            labels: lbl,
            tty: svc.tty,
            interactive: svc.stdin_open,
            restart: svc.restart,
            healthcheck: svc.healthcheck.clone(),
            memory_limit: svc.mem_limit,
            cpus: svc.cpus,
            cap_add: svc.cap_add.clone(),
            cap_drop: svc.cap_drop.clone(),
            devices: svc.devices.clone(),
            shm_size: svc.shm_size,
            group_add: svc.group_add.clone(),
            security_opt: svc.security_opt.clone(),
            ..Default::default()
        })
    }

    /// Stable hash of a service's effective config (for recreate detection).
    /// Dependencies and profiles are excluded: they do not change the
    /// container itself.
    pub fn config_hash(&self, service: &str) -> String {
        let Some(s) = self.services.get(service) else { return String::new() };
        let mut canon = serde_json::json!({
            // Engine-assigned addresses and live /etc/hosts peers (older
            // containers had compose-computed ones, so they get recreated).
            "net": "networks",
            "image": self.image_name(service),
            "build": s.build.as_ref().map(|b| {
                let mut v = serde_json::json!({
                    "context": b.context,
                    "dockerfile": b.dockerfile,
                    "args": b.args,
                    "target": b.target,
                });
                // Only when set, so hashes of existing containers stay valid.
                if let Some(t) = &b.dockerfile_inline {
                    v["dockerfile_inline"] = t.as_str().into();
                }
                v
            }),
            "container_name": s.container_name,
            "command": s.command,
            "entrypoint": s.entrypoint,
            "environment": s.environment,
            "ports": s.ports,
            "volumes": s.volumes,
            "healthcheck": s.healthcheck,
            "restart": s.restart,
            "working_dir": s.working_dir,
            "user": s.user,
            "hostname": s.hostname,
            "platform": s.platform,
            "labels": s.labels,
            "tty": s.tty,
            "stdin_open": s.stdin_open,
            "extra_hosts": s.extra_hosts,
            "mem_limit": s.mem_limit,
            "cpus": s.cpus,
        });
        // Only when set, so hashes of existing containers stay valid.
        if !s.cap_add.is_empty() {
            canon["cap_add"] = serde_json::json!(s.cap_add);
        }
        if !s.cap_drop.is_empty() {
            canon["cap_drop"] = serde_json::json!(s.cap_drop);
        }
        if !s.devices.is_empty() {
            canon["devices"] = serde_json::json!(s.devices);
        }
        if let Some(m) = &s.network_mode {
            canon["network_mode"] = m.as_str().into();
        }
        if !s.networks.is_empty() {
            let nets: Vec<serde_json::Value> = s
                .networks
                .iter()
                .map(|n| {
                    let mut v = serde_json::json!({"name": self.network_name(&n.key), "aliases": n.aliases});
                    // Only when set, so hashes of existing containers stay valid.
                    if let Some(ip) = &n.ipv4_address {
                        v["ipv4_address"] = ip.as_str().into();
                    }
                    v
                })
                .collect();
            canon["networks"] = nets.into();
        }
        if let Some(n) = s.shm_size {
            canon["shm_size"] = n.into();
        }
        if !s.group_add.is_empty() {
            canon["group_add"] = serde_json::json!(s.group_add);
        }
        if !s.security_opt.is_empty() {
            canon["security_opt"] = serde_json::json!(s.security_opt);
        }
        if !s.dns.is_empty() {
            canon["dns"] = serde_json::json!(s.dns);
        }
        if !s.dns_search.is_empty() {
            canon["dns_search"] = serde_json::json!(s.dns_search);
        }
        if !s.dns_opt.is_empty() {
            canon["dns_opt"] = serde_json::json!(s.dns_opt);
        }
        let digest = Sha256::digest(canon.to_string().as_bytes());
        hex::encode(digest)[..16].to_string()
    }

    /// The project service a `service:X` / `container:X` mode names.
    fn joined_service<'a>(&'a self, mode: &str) -> Option<&'a str> {
        if let Some(s) = mode.strip_prefix("service:") {
            return self.services.get_key_value(s).map(|(k, _)| k.as_str());
        }
        let c = mode.strip_prefix("container:")?;
        self.services.keys().find(|n| self.container_name(n) == c).map(|k| k.as_str())
    }

    /// Sandbox name of a top-level network key: an explicit `name:`, the
    /// key itself when external, the project name for `default` (as hullr
    /// always named it), otherwise `<project>_<key>`.
    pub fn network_name(&self, key: &str) -> String {
        let def = self.networks.get(key);
        match def {
            Some(NetworkDef { name: Some(n), .. }) => n.clone(),
            Some(NetworkDef { external: true, .. }) => key.to_string(),
            _ if key == "default" => self.name.clone(),
            _ => format!("{}_{key}", self.name),
        }
    }

    /// Sandbox names a service joins, primary first. Empty when it uses
    /// `network_mode` (host, none or another container's netns).
    pub fn service_networks(&self, service: &str) -> Vec<String> {
        let Some(svc) = self.services.get(service) else { return vec![] };
        if svc.network_mode.is_some() {
            return vec![];
        }
        if svc.networks.is_empty() {
            return vec![self.network_name("default")];
        }
        svc.networks.iter().map(|n| self.network_name(&n.key)).collect()
    }

    /// Settings of the project's own (non-external) networks that set any
    /// (`ipam` subnet, `internal`, `labels`, `x-hullr-dns`), by network
    /// name. `up` stores them before starting the networks.
    pub fn network_configs(&self) -> Vec<hullr_core::NetworkConfig> {
        self.networks
            .iter()
            .filter(|(_, d)| {
                !d.external
                    && (d.subnet.is_some()
                        || d.internal
                        || !d.labels.is_empty()
                        || !d.dns_upstreams.is_empty()
                        || !d.dns_search.is_empty())
            })
            .map(|(key, d)| hullr_core::NetworkConfig {
                name: self.network_name(key),
                subnet: d.subnet,
                internal: d.internal,
                dns_upstreams: d.dns_upstreams.clone(),
                dns_search: d.dns_search.clone(),
                labels: d.labels.clone(),
            })
            .collect()
    }

    /// Every sandbox the project's services use, with whether it is
    /// external (shared with other projects, never removed by `down`).
    pub fn used_networks(&self) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for svc in self.services.values() {
            let keys: Vec<&str> = if svc.network_mode.is_some() {
                vec![]
            } else if svc.networks.is_empty() {
                vec!["default"]
            } else {
                svc.networks.iter().map(|n| n.key.as_str()).collect()
            };
            for k in keys {
                let name = self.network_name(k);
                let external = self.networks.get(k).is_some_and(|d| d.external);
                if !out.iter().any(|(n, _)| *n == name) {
                    out.push((name, external));
                }
            }
        }
        out
    }

    /// Network for a service: its own netns on its primary network, or a
    /// joined service's netns (`service:X`, `container:X`), host or none.
    pub fn network_mode(&self, service: &str) -> NetworkMode {
        let Some(mode) = self.services.get(service).and_then(|s| s.network_mode.as_deref()) else {
            let primary = self.service_networks(service).into_iter().next().unwrap_or_else(|| self.name.clone());
            return NetworkMode::Sandbox(primary);
        };
        match mode {
            "host" => NetworkMode::Host,
            "none" => NetworkMode::None,
            m => match self.joined_service(m) {
                Some(x) => NetworkMode::Container(self.container_name(x)),
                None => NetworkMode::Container(m.split_once(':').map(|x| x.1).unwrap_or(m).to_string()),
            },
        }
    }
}
