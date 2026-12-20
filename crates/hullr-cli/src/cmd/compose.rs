//! `hullr compose ...`

use super::build_inputs::{agents, with_ssh};
use super::containers::{attach_and_wait, cleanup_failed, normalize_exit};
use crate::cli::{ComposeArgs, ComposeCmd, ComposeRunArgs};
use crate::output::{self, table};
use anyhow::{Context, Result};
use futures::StreamExt;
use hullr_compose::ServicePull;
use hullr_core::*;
use std::path::PathBuf;

/// Whether `compose pull` should pull a service: it needs an image, and
/// `--ignore-buildable` skips services that have a build section.
fn pulls(has_image: bool, has_build: bool, ignore_buildable: bool) -> bool {
    has_image && !(ignore_buildable && has_build)
}

/// A `--pull` value (clap has already checked it).
fn pull_policy(v: &str) -> PullPolicy {
    match v {
        "always" => PullPolicy::Always,
        "never" => PullPolicy::Never,
        _ => PullPolicy::Missing,
    }
}

fn options(c: &ComposeArgs, services: Vec<String>) -> Result<ComposeOptions> {
    let cwd = std::env::current_dir()?;
    let abs = |p: &PathBuf| if p.is_absolute() { p.clone() } else { cwd.join(p) };
    let files: Vec<PathBuf> = c.file.iter().map(abs).collect();
    let project_dir = match (&c.project_directory, files.first()) {
        (Some(d), _) => abs(d),
        (None, Some(f)) => f.parent().map(PathBuf::from).unwrap_or(cwd.clone()),
        (None, None) => cwd.clone(),
    };
    Ok(ComposeOptions {
        files,
        project_dir,
        project_name: c.project_name.clone(),
        services,
        build: false,
        force_recreate: false,
        no_deps: false,
        pull: None,
        ssh: None,
        remove_volumes: false,
        // The daemon's own environment is not the user's: send ours along.
        env: std::env::vars().collect(),
    })
}

/// Load the project on the client, printing the loader's warnings.
fn load(opts: &ComposeOptions) -> Result<hullr_compose::Project> {
    let project = hullr_compose::load(opts)?;
    for w in &project.warnings {
        output::warn(w);
    }
    Ok(project)
}

pub async fn run(api: &dyn Api, c: ComposeArgs) -> Result<i32> {
    match &c.command {
        ComposeCmd::Up { detach, build, force_recreate, no_deps, pull, services } => {
            let mut opts = options(&c, services.clone())?;
            opts.build = *build;
            opts.force_recreate = *force_recreate;
            opts.no_deps = *no_deps;
            opts.pull = pull.as_deref().map(pull_policy);
            // Agents for the services that will start. The engine reports
            // load problems, so errors are left to it.
            let (order, wanted) = hullr_compose::load(&opts)
                .ok()
                .and_then(|p| {
                    let order = p.up_order(&opts).ok()?;
                    let wanted: Vec<String> =
                        order.iter().filter_map(|s| p.services[s].build.as_ref()).flat_map(|b| b.ssh.clone()).collect();
                    Some((order, wanted))
                })
                .unwrap_or_default();
            let mut status = with_ssh(api, agents(&wanted)?, |ssh| async move {
                Ok(api.compose_up(ComposeOptions { ssh, ..opts }, output::progress_printer()).await?)
            })
            .await?;
            if *detach {
                return Ok(0);
            }
            // Leave services this command did not start alone.
            status.services.retain(|s| order.contains(&s.service));
            eprintln!("{}", output::dim("Attaching to logs. Press Ctrl-C to stop the services."));
            follow_logs(api, &status, true, None).await?;
            eprintln!("Stopping...");
            for s in &status.services {
                if let Some(ct) = &s.container {
                    let _ = api.stop_container(&ct.id, 10).await;
                }
            }
            Ok(0)
        }
        ComposeCmd::Down { volumes } => {
            let mut opts = options(&c, vec![])?;
            opts.remove_volumes = *volumes;
            api.compose_down(opts, output::progress_printer()).await?;
            Ok(0)
        }
        ComposeCmd::Ps => {
            let st = api.compose_ps(options(&c, vec![])?).await?;
            let now = now_unix();
            let rows: Vec<Vec<String>> = st
                .services
                .iter()
                .map(|s| match &s.container {
                    Some(ct) => vec![
                        ct.name.clone(),
                        s.service.clone(),
                        ct.image.clone(),
                        ct.status_text(now),
                        ct.spec.ports.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", "),
                    ],
                    None => vec!["-".into(), s.service.clone(), "-".into(), "not created".into(), String::new()],
                })
                .collect();
            table(&["NAME", "SERVICE", "IMAGE", "STATUS", "PORTS"], &rows);
            Ok(0)
        }
        ComposeCmd::Logs { follow, tail, services } => {
            let st = api.compose_ps(options(&c, vec![])?).await?;
            let st = ComposeStatus {
                project: st.project,
                services: st.services.into_iter().filter(|s| services.is_empty() || services.contains(&s.service)).collect(),
            };
            follow_logs(api, &st, *follow, *tail).await?;
            Ok(0)
        }
        ComposeCmd::Build { pull, services } => {
            let opts = options(&c, services.clone())?;
            let project = &load(&opts)?;
            for (name, svc) in &project.services {
                if !services.is_empty() && !services.contains(name) {
                    continue;
                }
                let Some(b) = &svc.build else { continue };
                eprintln!("{} {name}", output::bold("Building"));
                with_ssh(api, agents(&b.ssh)?, |ssh| async move {
                    let mut bo = project.build_options(name, b, ssh.as_ref())?;
                    bo.pull |= *pull;
                    Ok(api.build_image(bo, output::progress_printer()).await?)
                })
                .await?;
            }
            Ok(0)
        }
        ComposeCmd::Pull { ignore_buildable, services } => {
            let opts = options(&c, services.clone())?;
            let project = load(&opts)?;
            for (name, svc) in &project.services {
                if (!services.is_empty() && !services.contains(name)) || !pulls(svc.image.is_some(), svc.build.is_some(), *ignore_buildable) {
                    continue;
                }
                let img = project.image_name(name);
                let platform = svc.platform.as_deref().map(Platform::parse).transpose()?;
                api.pull_image(&img, platform, output::progress_printer()).await.with_context(|| format!("pulling {img}"))?;
            }
            Ok(0)
        }
        ComposeCmd::Stop { services } | ComposeCmd::Start { services } | ComposeCmd::Restart { services } => {
            let st = api.compose_ps(options(&c, vec![])?).await?;
            let mut code = 0;
            for s in st.services.iter().filter(|s| services.is_empty() || services.contains(&s.service)) {
                let Some(ct) = &s.container else { continue };
                let r = match &c.command {
                    ComposeCmd::Stop { .. } => api.stop_container(&ct.id, 10).await,
                    ComposeCmd::Start { .. } => api.start_container(&ct.id, false).await,
                    _ => api.restart_container(&ct.id, 10).await,
                };
                match r {
                    Ok(()) => eprintln!("Container {} {}", ct.name, output::green("done")),
                    Err(e) => {
                        output::error(&format!("{}: {e}", ct.name));
                        code = 1;
                    }
                }
            }
            Ok(code)
        }
        ComposeCmd::Run(r) => run_one_off(api, &c, r).await,
        ComposeCmd::Config { format, quiet, services, volumes, output: out } => {
            let (project, model) = hullr_compose::config(&options(&c, vec![])?)?;
            for w in &project.warnings {
                output::warn(w);
            }
            if *quiet {
                return Ok(0);
            }
            let text = config_text(&project, &model, format, *services, *volumes)?;
            match out {
                Some(path) => std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?,
                None => print!("{text}"),
            }
            Ok(0)
        }
        ComposeCmd::Ls => {
            let list = api.compose_list().await?;
            if list.is_empty() {
                eprintln!("No compose projects running.");
                return Ok(0);
            }
            let rows: Vec<Vec<String>> = list
                .iter()
                .map(|p| {
                    let running = p
                        .services
                        .iter()
                        .filter(|s| s.container.as_ref().map(|c| c.state == ContainerState::Running).unwrap_or(false))
                        .count();
                    vec![p.project.clone(), format!("running({running}/{})", p.services.len())]
                })
                .collect();
            table(&["NAME", "STATUS"], &rows);
            Ok(0)
        }
    }
}

/// Render `compose config` output: service or volume names one per line,
/// or the whole model as YAML or JSON.
fn config_text(project: &hullr_compose::Project, model: &serde_yaml::Value, format: &str, services: bool, volumes: bool) -> Result<String> {
    let lines = |names: Vec<&String>| names.iter().map(|n| format!("{n}\n")).collect::<String>();
    Ok(if services {
        lines(project.services.keys().collect())
    } else if volumes {
        lines(project.volumes.keys().collect())
    } else if format == "json" {
        serde_json::to_string_pretty(model)? + "\n"
    } else {
        serde_yaml::to_string(model)?
    })
}

/// `compose run`: start the service's dependencies, then run a one-off
/// container from the service config and attach to it (like `hullr run`).
async fn run_one_off(api: &dyn Api, c: &ComposeArgs, r: &ComposeRunArgs) -> Result<i32> {
    let opts = options(c, vec![r.service.clone()])?;
    let project = &load(&opts)?;
    let svc = project.services.get(&r.service).with_context(|| format!("no such service '{}'", r.service))?;
    let deps: Vec<String> = svc.depends_on.iter().map(|d| d.service.clone()).collect();
    if !r.no_deps && !deps.is_empty() {
        let up = ComposeOptions { services: deps, build: r.build, ..options(c, vec![])? };
        api.compose_up(up, output::progress_printer()).await?;
    }
    let policy = run_pull(r.pull.as_deref(), svc.pull_policy);
    if let Some(b) = &svc.build {
        let img = project.image_name(&r.service);
        if r.build || policy == ServicePull::Build || api.inspect_image(&img).await.is_err() {
            eprintln!("{} {}", output::bold("Building"), r.service);
            with_ssh(api, agents(&b.ssh)?, |ssh| async move {
                let mut bo = project.build_options(&r.service, b, ssh.as_ref())?;
                bo.pull |= policy == ServicePull::Always;
                Ok(api.build_image(bo, output::progress_printer()).await?)
            })
            .await?;
        }
    }
    let tty = !r.no_tty && !r.detach && std::io::IsTerminal::is_terminal(&std::io::stdin());
    let mut spec = one_off_spec(project, r, tty, &new_id())?;
    // Build services use the image just built (or already there).
    if svc.build.is_none() {
        spec.pull = match policy {
            ServicePull::Always => PullPolicy::Always,
            ServicePull::Never => PullPolicy::Never,
            ServicePull::Missing | ServicePull::Build => PullPolicy::Missing,
        };
    }
    let id = api.create_container(spec, output::progress_printer()).await?;
    if r.detach {
        if let Err(e) = api.start_container(&id, false).await {
            cleanup_failed(api, &id, r.rm).await;
            return Err(e.into());
        }
        println!("{id}");
        return Ok(0);
    }
    if let Err(e) = api.start_container(&id, true).await {
        cleanup_failed(api, &id, r.rm).await;
        return Err(e.into());
    }
    let code = attach_and_wait(api, &id, tty, true).await?;
    if r.rm && code != hullr_tui::term::DETACHED {
        let _ = api.wait_container(&id).await;
        let _ = api.remove_container(&id, true).await;
    }
    Ok(normalize_exit(code))
}

/// `compose run`'s pull policy: `--pull` wins over the service's `pull_policy`.
fn run_pull(flag: Option<&str>, service: ServicePull) -> ServicePull {
    match flag.map(pull_policy) {
        Some(PullPolicy::Always) => ServicePull::Always,
        Some(PullPolicy::Never) => ServicePull::Never,
        Some(PullPolicy::Missing) => ServicePull::Missing,
        None => service,
    }
}

/// The one-off container spec: the service's own, with `run` overrides, a
/// fresh name and sandbox address, no restart policy and (unless
/// `--service-ports`) no published ports.
fn one_off_spec(project: &hullr_compose::Project, r: &ComposeRunArgs, tty: bool, id: &str) -> Result<ContainerSpec> {
    let mut spec = project.container_spec(&r.service)?;
    let short = &id[..12.min(id.len())];
    spec.name = Some(r.name.clone().unwrap_or_else(|| format!("{}-{}-run-{short}", project.name, r.service)));
    if !r.command.is_empty() {
        spec.cmd = Some(r.command.clone());
    }
    if let Some(e) = &r.entrypoint {
        spec.entrypoint = Some(vec![e.clone()]);
        if r.command.is_empty() {
            spec.cmd = None;
        }
    }
    spec.env.extend(r.env.iter().cloned());
    if r.user.is_some() {
        spec.user = r.user.clone();
    }
    if r.workdir.is_some() {
        spec.working_dir = r.workdir.clone();
    }
    if !r.service_ports {
        spec.ports.clear();
    }
    spec.tty = tty;
    spec.interactive = !r.detach;
    spec.auto_remove = r.rm;
    spec.restart = RestartPolicy::default();
    spec.pull = PullPolicy::Missing;
    spec.labels.remove(labels::CONFIG_HASH);
    spec.labels.insert(labels::ONEOFF.into(), "true".into());
    Ok(spec)
}

/// Interleave service logs with colored `name |` prefixes until Ctrl-C
/// (or the end, without follow).
async fn follow_logs(api: &dyn Api, st: &ComposeStatus, follow: bool, tail: Option<usize>) -> Result<()> {
    let width = st.services.iter().filter_map(|s| s.container.as_ref()).map(|c| c.name.len()).max().unwrap_or(4);
    let mut streams = Vec::new();
    for (i, s) in st.services.iter().enumerate() {
        let Some(ct) = &s.container else { continue };
        let prefix = output::service_color(i, &format!("{:width$} |", ct.name));
        let opts = LogOptions { follow, tail: tail.or(if follow { Some(20) } else { None }), timestamps: false, ..Default::default() };
        let s = api.logs(&ct.id, opts).await?;
        streams.push(s.map(move |l| (prefix.clone(), l)).boxed());
    }
    let mut all = futures::stream::select_all(streams);
    loop {
        tokio::select! {
            item = all.next() => match item {
                Some((p, Ok(l))) => println!("{p} {}", l.line),
                Some((_, Err(e))) => output::warn(&e.to_string()),
                None => break,
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{config_text, one_off_spec, pull_policy, pulls, run_pull};
    use hullr_compose::ServicePull;
    use crate::cli::{Cli, Command, ComposeCmd, ComposeRunArgs};
    use clap::Parser;
    use hullr_core::*;

    /// Parse `hullr compose run <args>`.
    fn run_args(args: &[&str]) -> ComposeRunArgs {
        let cli = Cli::try_parse_from(["hullr", "compose", "run"].iter().chain(args)).unwrap();
        let Command::Compose(c) = cli.command else { panic!("not compose") };
        let ComposeCmd::Run(r) = c.command else { panic!("not run") };
        r
    }

    /// Load a project from inline compose YAML.
    fn project(yaml: &str) -> (tempfile::TempDir, hullr_compose::Project) {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join("compose.yaml"), yaml).unwrap();
        let opts = ComposeOptions { project_dir: td.path().into(), project_name: Some("app".into()), ..Default::default() };
        let p = hullr_compose::load(&opts).unwrap();
        (td, p)
    }

    const YAML: &str = "services:\n  web:\n    image: nginx\n    command: [nginx]\n    restart: always\n    ports: ['8080:80']\n    environment: [A=1]\n";

    #[test]
    fn run_parses_flags_and_command() {
        let r = run_args(&["--rm", "-T", "-e", "B=2", "--no-deps", "web", "sh", "-c", "echo hi"]);
        assert!(r.rm && r.no_tty && r.no_deps && !r.detach);
        assert_eq!(r.env, ["B=2"]);
        assert_eq!(r.service, "web");
        assert_eq!(r.command, ["sh", "-c", "echo hi"]);
    }

    #[test]
    fn one_off_spec_applies_overrides() {
        let (_td, p) = project(YAML);
        let r = run_args(&["--rm", "-e", "B=2", "-u", "1000", "-w", "/src", "web", "sh"]);
        let s = one_off_spec(&p, &r, false, "0123456789abcdef").unwrap();
        assert_eq!(s.name.as_deref(), Some("app-web-run-0123456789ab"));
        assert_eq!(s.cmd, Some(vec!["sh".to_string()]));
        assert_eq!(s.env, ["A=1", "B=2"]);
        assert_eq!(s.user.as_deref(), Some("1000"));
        assert_eq!(s.working_dir.as_deref(), Some("/src"));
        assert!(s.ports.is_empty() && s.auto_remove && s.interactive && !s.tty);
        assert_eq!(s.restart, RestartPolicy::default());
        assert_eq!(s.labels.get(labels::ONEOFF).map(String::as_str), Some("true"));
        assert_eq!(s.labels.get(labels::SERVICE).map(String::as_str), Some("web"));
        assert!(!s.labels.contains_key(labels::CONFIG_HASH));
        // The engine picks its addresses (clear of every other container's).
        assert!(s.ip.is_none());
        assert_eq!(s.network, NetworkMode::Sandbox("app".into()));
        assert_eq!(s.aliases, ["web"]);
    }

    #[test]
    fn one_off_spec_keeps_service_defaults() {
        let (_td, p) = project(YAML);
        let r = run_args(&["--service-ports", "--name", "x", "--entrypoint", "/bin/sh", "web"]);
        let s = one_off_spec(&p, &r, true, "abc").unwrap();
        assert_eq!(s.name.as_deref(), Some("x"));
        assert_eq!(s.entrypoint, Some(vec!["/bin/sh".to_string()]));
        // A new entrypoint drops the service command, like Docker.
        assert_eq!(s.cmd, None);
        assert_eq!(s.ports.len(), 1);
        assert!(s.tty);
    }

    #[test]
    fn pull_skips_buildable_only_when_asked() {
        assert!(pulls(true, true, false));
        assert!(!pulls(true, true, true));
        assert!(pulls(true, false, true));
        assert!(!pulls(false, true, false));
    }

    #[test]
    fn up_build_and_run_parse_pull() {
        let cli = Cli::try_parse_from(["hullr", "compose", "up", "--build", "--force-recreate", "--pull", "always", "-d", "web"]).unwrap();
        let Command::Compose(c) = cli.command else { panic!("not compose") };
        let ComposeCmd::Up { pull, build, services, .. } = c.command else { panic!("not up") };
        assert_eq!(pull.as_deref(), Some("always"));
        assert!(build);
        assert_eq!(services, ["web"]);
        assert!(Cli::try_parse_from(["hullr", "compose", "up", "--pull", "daily"]).is_err());

        let cli = Cli::try_parse_from(["hullr", "compose", "build", "--pull", "web"]).unwrap();
        let Command::Compose(c) = cli.command else { panic!("not compose") };
        let ComposeCmd::Build { pull, services } = c.command else { panic!("not build") };
        assert!(pull);
        assert_eq!(services, ["web"]);

        assert_eq!(run_args(&["--pull", "never", "web"]).pull.as_deref(), Some("never"));
    }

    #[test]
    fn pull_flag_overrides_the_service_policy() {
        assert_eq!(pull_policy("always"), PullPolicy::Always);
        assert_eq!(pull_policy("never"), PullPolicy::Never);
        assert_eq!(pull_policy("missing"), PullPolicy::Missing);
        assert_eq!(run_pull(None, ServicePull::Always), ServicePull::Always);
        assert_eq!(run_pull(Some("never"), ServicePull::Always), ServicePull::Never);
        assert_eq!(run_pull(Some("always"), ServicePull::Build), ServicePull::Always);
    }

    #[test]
    fn pull_parses_ignore_buildable() {
        let cli = Cli::try_parse_from(["hullr", "compose", "pull", "--ignore-buildable", "web"]).unwrap();
        let Command::Compose(c) = cli.command else { panic!("not compose") };
        let ComposeCmd::Pull { ignore_buildable, services } = c.command else { panic!("not pull") };
        assert!(ignore_buildable);
        assert_eq!(services, ["web"]);
    }

    #[test]
    fn config_parses_flags() {
        let cli = Cli::try_parse_from(["hullr", "compose", "config", "--format", "json", "-q", "--services"]).unwrap();
        let Command::Compose(c) = cli.command else { panic!("not compose") };
        let ComposeCmd::Config { format, quiet, services, volumes, output } = c.command else { panic!("not config") };
        assert_eq!(format, "json");
        assert!(quiet && services && !volumes && output.is_none());
        assert!(Cli::try_parse_from(["hullr", "compose", "config", "--format", "toml"]).is_err());
    }

    #[test]
    fn config_text_renders_each_mode() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join("compose.yaml"), "services: {web: {image: nginx}, db: {image: pg}}\nvolumes: {data: {}}").unwrap();
        let opts = ComposeOptions { project_dir: td.path().into(), project_name: Some("app".into()), ..Default::default() };
        let (p, m) = hullr_compose::config(&opts).unwrap();
        assert_eq!(config_text(&p, &m, "yaml", true, false).unwrap(), "web\ndb\n");
        assert_eq!(config_text(&p, &m, "yaml", false, true).unwrap(), "data\n");
        let yaml = config_text(&p, &m, "yaml", false, false).unwrap();
        assert!(yaml.starts_with("name: app\nservices:"), "{yaml}");
        let json: serde_json::Value = serde_json::from_str(&config_text(&p, &m, "json", false, false).unwrap()).unwrap();
        assert_eq!(json["services"]["web"]["image"], "nginx");
    }
}
