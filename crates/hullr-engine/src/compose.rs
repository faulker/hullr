//! `compose up/down/ps/ls` on top of the engine primitives.

use crate::{health, records, records::Record, volumes, Engine};
use hullr_core::api::{Progress, ProgressFn};
use hullr_core::labels::{CONFIG_HASH, ONEOFF, PROJECT, SERVICE};
use hullr_core::*;
use hullr_compose::{DependsCondition, Project};
use std::time::Duration;

fn status(engine: &Engine, msg: String, progress: &ProgressFn) {
    let _ = engine;
    progress(Progress::Status { message: msg });
}

fn project_records(engine: &Engine, project: &str) -> Vec<Record> {
    records::list(&engine.paths)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.label(PROJECT) == Some(project))
        .collect()
}

/// The service's own container; `compose run` one-offs never count.
fn service_record<'a>(recs: &'a [Record], service: &str) -> Option<&'a Record> {
    recs.iter().find(|r| r.label(SERVICE) == Some(service) && r.label(ONEOFF).is_none())
}

/// Whether `svc` must be recreated even if unchanged. Dependencies pulled in by
/// a named service are not forced.
fn force_recreate(opts: &ComposeOptions, svc: &str) -> bool {
    opts.force_recreate && (opts.services.is_empty() || opts.services.iter().any(|s| s == svc))
}

pub async fn up(engine: &Engine, opts: ComposeOptions, progress: ProgressFn) -> Result<ComposeStatus> {
    let ssh = opts.ssh.clone();
    let r = up_inner(engine, opts, progress).await;
    engine.ssh.end(ssh.as_ref());
    r
}

async fn up_inner(engine: &Engine, opts: ComposeOptions, progress: ProgressFn) -> Result<ComposeStatus> {
    let project = hullr_compose::load(&opts)?;
    for w in &project.warnings {
        status(engine, format!("warning: {w}"), &progress);
    }
    let order = project.up_order(&opts)?;

    // Named volumes declared by the project.
    for (key, def) in &project.volumes {
        let name = def.name.clone().unwrap_or_else(|| format!("{}_{key}", project.name));
        if def.external {
            if !volumes::data_dir(&engine.paths, &name).exists() {
                return Err(Error::NotFound(format!("external volume '{name}' does not exist")));
            }
        } else {
            let mut labels = std::collections::BTreeMap::new();
            labels.insert(PROJECT.to_string(), project.name.clone());
            volumes::ensure(&engine.paths, &name, labels)?;
        }
    }

    // Images: build what needs building, pull what is missing.
    for svc in &order {
        ensure_service_image(engine, &project, svc, opts.build, opts.ssh.as_ref(), &progress).await?;
    }

    // One sandbox per network (the project's `default` one, its other
    // networks, and external ones shared with other projects): every
    // service gets its own netns with a link onto each bridge it joins and
    // reaches its peers by name through the network's DNS server.
    for cfg in project.network_configs() {
        crate::netconfig::save(&engine.paths, &cfg)?;
    }
    let recs = crate::records::list(&engine.paths)?;
    for (net, _) in project.used_networks() {
        crate::networks::ensure(engine, &net, &recs)?;
    }

    for svc in &order {
        let service = &project.services[svc];
        for dep in &service.depends_on {
            if opts.no_deps && !order.contains(&dep.service) {
                continue;
            }
            wait_dependency(engine, &project, &dep.service, dep.condition, &progress).await?;
        }
        let hash = project.config_hash(svc);
        let existing = project_records(engine, &project.name);
        if let Some(r) = service_record(&existing, svc) {
            if !force_recreate(&opts, svc) && r.label(CONFIG_HASH) == Some(hash.as_str()) {
                if engine.is_running(&r.id) {
                    status(engine, format!("Container {} Running", r.name), &progress);
                } else {
                    status(engine, format!("Container {} Starting", r.name), &progress);
                    hullr_core::Api::start_container(engine, &r.id, false).await?;
                    status(engine, format!("Container {} Started", r.name), &progress);
                }
                continue;
            }
            status(engine, format!("Container {} Recreate", r.name), &progress);
            hullr_core::Api::stop_container(engine, &r.id, 10).await?;
            hullr_core::Api::remove_container(engine, &r.id, true).await?;
        }
        let mut spec = project.container_spec(svc)?;
        spec.labels.insert(CONFIG_HASH.into(), hash);
        // The image is already resolved above; never re-pull here.
        spec.pull = PullPolicy::Missing;
        let name = spec.name.clone().unwrap_or_default();
        status(engine, format!("Container {name} Creating"), &progress);
        let id = hullr_core::Api::create_container(engine, spec, progress.clone()).await?;
        hullr_core::Api::start_container(engine, &id, false).await?;
        status(engine, format!("Container {name} Started"), &progress);
    }
    ps_project(engine, &project)
}

async fn ensure_service_image(
    engine: &Engine,
    project: &Project,
    svc: &str,
    force_build: bool,
    ssh: Option<&SshForward>,
    progress: &ProgressFn,
) -> Result<()> {
    let service = &project.services[svc];
    let image = project.image_name(svc);
    let platform = service.platform.as_deref().map(Platform::parse).transpose()?;
    if let Some(b) = &service.build {
        if force_build || engine.images.find(&image, platform.as_ref())?.is_none() {
            status(engine, format!("Building {svc}"), progress);
            let opts = project.build_options(svc, b, ssh)?;
            engine.build_in_session(&opts, progress.clone()).await?;
        }
        return Ok(());
    }
    engine.ensure_image(&image, platform.as_ref(), PullPolicy::Missing, progress.clone()).await?;
    Ok(())
}

async fn wait_dependency(
    engine: &Engine,
    project: &Project,
    dep: &str,
    cond: DependsCondition,
    progress: &ProgressFn,
) -> Result<()> {
    let recs = project_records(engine, &project.name);
    let Some(r) = service_record(&recs, dep) else {
        return Err(Error::NotFound(format!("dependency {dep} has no container")));
    };
    match cond {
        DependsCondition::Started => Ok(()),
        DependsCondition::Healthy => {
            status(engine, format!("Container {} Waiting (healthy)", r.name), progress);
            health::wait_healthy(engine, &r.id, Duration::from_secs(300)).await?;
            status(engine, format!("Container {} Healthy", r.name), progress);
            Ok(())
        }
        DependsCondition::CompletedSuccessfully => {
            status(engine, format!("Container {} Waiting (exit)", r.name), progress);
            let code = engine.runtime.wait(&r.id).await?;
            if code != 0 {
                return Err(Error::Runtime(format!("{} exited with code {code}", r.name)));
            }
            Ok(())
        }
    }
}

pub async fn down(engine: &Engine, opts: ComposeOptions, progress: ProgressFn) -> Result<()> {
    // Work even if the compose file is gone: fall back to labels.
    let (name, project) = match hullr_compose::load(&opts) {
        Ok(p) => (p.name.clone(), Some(p)),
        Err(e) => match &opts.project_name {
            Some(n) => (n.clone(), None),
            None => return Err(e),
        },
    };
    let mut recs = project_records(engine, &name);
    // Reverse start order: dependents stop first.
    if let Some(p) = &project {
        if let Ok(order) = p.start_order(&[]) {
            recs.sort_by_key(|r| {
                std::cmp::Reverse(order.iter().position(|s| Some(s.as_str()) == r.label(SERVICE)).unwrap_or(0))
            });
        }
    }
    for r in &recs {
        status(engine, format!("Container {} Stopping", r.name), &progress);
        hullr_core::Api::stop_container(engine, &r.id, 10).await?;
        hullr_core::Api::remove_container(engine, &r.id, true).await?;
        status(engine, format!("Container {} Removed", r.name), &progress);
    }
    // The project's own networks; external ones belong to nobody.
    let mut owned = vec![name.clone()];
    if let Some(p) = &project {
        let used = p.used_networks();
        owned.retain(|n| !used.iter().any(|(u, ext)| u == n && *ext));
        owned.extend(used.into_iter().filter(|(n, ext)| !ext && *n != name).map(|(n, _)| n));
    }
    for n in &owned {
        let _ = engine.runtime.remove_sandbox(n);
        crate::netconfig::delete(&engine.paths, n)?;
    }
    if opts.remove_volumes {
        for v in volumes::list(&engine.paths)? {
            if v.labels.get(PROJECT) == Some(&name) {
                volumes::remove(&engine.paths, &v.name)?;
                status(engine, format!("Volume {} Removed", v.name), &progress);
            }
        }
    }
    Ok(())
}

fn ps_project(engine: &Engine, project: &Project) -> Result<ComposeStatus> {
    let recs = project_records(engine, &project.name);
    Ok(ComposeStatus {
        project: project.name.clone(),
        services: project
            .services
            .keys()
            .map(|svc| ComposeService {
                service: svc.clone(),
                container: service_record(&recs, svc).map(|r| engine.to_info(r)),
            })
            .collect(),
    })
}

pub fn ps(engine: &Engine, opts: &ComposeOptions) -> Result<ComposeStatus> {
    match hullr_compose::load(opts) {
        Ok(p) => ps_project(engine, &p),
        Err(e) => {
            let Some(name) = &opts.project_name else { return Err(e) };
            Ok(from_labels(engine, name))
        }
    }
}

fn from_labels(engine: &Engine, project: &str) -> ComposeStatus {
    let recs = project_records(engine, project);
    ComposeStatus {
        project: project.to_string(),
        services: recs
            .iter()
            .map(|r| ComposeService {
                service: r.label(SERVICE).unwrap_or("?").to_string(),
                container: Some(engine.to_info(r)),
            })
            .collect(),
    }
}

pub fn list(engine: &Engine) -> Result<Vec<ComposeStatus>> {
    let mut names: Vec<String> = records::list(&engine.paths)?
        .iter()
        .filter_map(|r| r.label(PROJECT).map(String::from))
        .collect();
    names.sort();
    names.dedup();
    Ok(names.iter().map(|n| from_labels(engine, n)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record for `service` in project `p`, optionally a `compose run` one-off.
    fn rec(id: &str, service: &str, oneoff: bool) -> Record {
        let mut spec = ContainerSpec::default();
        spec.labels.insert(PROJECT.into(), "p".into());
        spec.labels.insert(SERVICE.into(), service.into());
        if oneoff {
            spec.labels.insert(ONEOFF.into(), "true".into());
        }
        Record {
            id: id.into(),
            name: id.into(),
            image: String::new(),
            image_id: String::new(),
            command: vec![],
            created: 0,
            platform: Platform::host(),
            spec,
            healthcheck: None,
            health: None,
            volumes: vec![],
        }
    }

    #[test]
    fn service_record_skips_one_offs() {
        let recs = vec![rec("run1", "web", true), rec("web1", "web", false)];
        assert_eq!(service_record(&recs, "web").map(|r| r.id.as_str()), Some("web1"));
        assert!(service_record(&recs[..1], "web").is_none());
    }

    #[test]
    fn force_recreate_covers_requested_services_only() {
        let opts = |force_recreate, services: &[&str]| ComposeOptions {
            force_recreate,
            services: services.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        assert!(!force_recreate(&opts(false, &[]), "web"));
        assert!(!force_recreate(&opts(false, &["web"]), "web"));
        assert!(force_recreate(&opts(true, &[]), "web"));
        assert!(force_recreate(&opts(true, &["web"]), "web"));
        assert!(!force_recreate(&opts(true, &["web"]), "db"));
    }
}
