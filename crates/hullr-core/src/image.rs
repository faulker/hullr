use crate::Platform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The runtime-relevant part of an OCI image config (`config` object).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// e.g. `80/tcp`
    #[serde(default)]
    pub exposed_ports: Vec<String>,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<HealthCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Vec<String>>,
    /// `ONBUILD` instructions, run when another image is built from this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_build: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    /// `["CMD", ...]`, `["CMD-SHELL", "..."]` or `["NONE"]`, as in Docker.
    pub test: Vec<String>,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_retries")]
    pub retries: u32,
    #[serde(default)]
    pub start_period_secs: u64,
    /// Time between probes during the start period.
    #[serde(default = "default_start_interval")]
    pub start_interval_secs: u64,
}

impl Default for HealthCheck {
    /// Docker's defaults with an empty test.
    fn default() -> Self {
        Self {
            test: vec![],
            interval_secs: default_interval(),
            timeout_secs: default_timeout(),
            retries: default_retries(),
            start_period_secs: 0,
            start_interval_secs: default_start_interval(),
        }
    }
}

/// What a container asks for; unset fields come from the image's healthcheck.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthOverride {
    /// Empty inherits the image's test; `["NONE"]` disables the healthcheck.
    #[serde(default)]
    pub test: Vec<String>,
    #[serde(default)]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub retries: Option<u32>,
    #[serde(default)]
    pub start_period_secs: Option<u64>,
    #[serde(default)]
    pub start_interval_secs: Option<u64>,
}

impl HealthOverride {
    /// The effective healthcheck: this, then `image`, then Docker's defaults.
    /// `None` when there is no test or it is disabled.
    pub fn resolve(&self, image: Option<&HealthCheck>) -> Option<HealthCheck> {
        let base = image.cloned().unwrap_or_default();
        let test = if self.test.is_empty() { base.test } else { self.test.clone() };
        if test.is_empty() || test[0] == "NONE" {
            return None;
        }
        Some(HealthCheck {
            test,
            interval_secs: self.interval_secs.unwrap_or(base.interval_secs),
            timeout_secs: self.timeout_secs.unwrap_or(base.timeout_secs),
            retries: self.retries.unwrap_or(base.retries),
            start_period_secs: self.start_period_secs.unwrap_or(base.start_period_secs),
            start_interval_secs: self.start_interval_secs.unwrap_or(base.start_interval_secs),
        })
    }
}

fn default_start_interval() -> u64 {
    5
}

fn default_interval() -> u64 {
    30
}
fn default_timeout() -> u64 {
    30
}
fn default_retries() -> u32 {
    3
}

/// Summary of a stored image, for `images` listings and UIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfo {
    /// `sha256:<hex>` of the image config blob.
    pub id: String,
    /// Normalized refs, e.g. `docker.io/library/nginx:latest`.
    pub repo_tags: Vec<String>,
    /// Bytes on disk (unpacked).
    pub size: u64,
    /// Unix seconds.
    pub created: i64,
    pub platform: Platform,
    #[serde(default)]
    pub config: ImageConfig,
}

impl ImageInfo {
    pub fn short_id(&self) -> &str {
        let hex = self.id.strip_prefix("sha256:").unwrap_or(&self.id);
        &hex[..hex.len().min(12)]
    }
}

/// A secret's value. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildSecret {
    pub id: String,
    pub value: Vec<u8>,
}

impl std::fmt::Debug for BuildSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BuildSecret({}, <redacted>)", self.id)
    }
}

/// ssh agents a client serves during one build (see `Api::build_ssh`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshForward {
    /// Random, for this build only.
    pub session: String,
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildOptions {
    /// Build context directory (absolute).
    pub context: PathBuf,
    /// Dockerfile path; defaults to `<context>/Dockerfile`.
    #[serde(default)]
    pub dockerfile: Option<PathBuf>,
    /// Values for `RUN --mount=type=secret`.
    #[serde(default)]
    pub secrets: Vec<BuildSecret>,
    /// Agents for `RUN --mount=type=ssh` and ssh git sources.
    #[serde(default)]
    pub ssh: Option<SshForward>,
    /// Entitlements granted, e.g. `security.insecure`.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Dockerfile text to use instead of reading a file.
    #[serde(default)]
    pub dockerfile_inline: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub build_args: BTreeMap<String, String>,
    /// Stop at this stage name.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default)]
    pub no_cache: bool,
    /// Always re-pull base images.
    #[serde(default)]
    pub pull: bool,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_override_resolution() {
        let img = HealthCheck { test: vec!["CMD".into(), "a".into()], interval_secs: 7, retries: 9, ..Default::default() };
        let o = HealthOverride { interval_secs: Some(2), ..Default::default() };
        let r = o.resolve(Some(&img)).unwrap();
        assert_eq!((r.test.clone(), r.interval_secs, r.retries, r.timeout_secs), (img.test.clone(), 2, 9, 30));
        let only_retries = HealthOverride { retries: Some(1), ..Default::default() };
        assert_eq!(only_retries.resolve(Some(&img)).unwrap().interval_secs, 7, "inherited");
        assert!(o.resolve(None).is_none(), "no test anywhere");
        assert!(HealthOverride { test: vec!["NONE".into()], ..Default::default() }.resolve(Some(&img)).is_none());
        let none = HealthCheck { test: vec!["NONE".into()], ..Default::default() };
        assert!(o.resolve(Some(&none)).is_none());
        // Specs saved before overrides existed still load.
        let old: HealthOverride = serde_json::from_str(r#"{"test":["CMD","x"],"interval_secs":3,"timeout_secs":30,"retries":3,"start_period_secs":0}"#).unwrap();
        assert_eq!(old.resolve(None).unwrap().interval_secs, 3);
    }
}
