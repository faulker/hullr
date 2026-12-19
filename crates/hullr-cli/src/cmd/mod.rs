//! Command handlers.

mod build_inputs;
mod compose;
mod containers;
mod daemon;
mod images;
mod inspect;
mod network;
mod services;
mod system;
mod update;
mod vm;

use crate::cli::{Cli, Command};
use crate::connect::connect;
use anyhow::Result;
use hullr_core::PruneOptions;

/// Runs a command; returns the process exit code.
pub async fn run(cli: Cli) -> Result<i32> {
    let g = cli.global.clone();
    // Commands that must not auto-connect (they manage the daemon/VM itself).
    match cli.command {
        Command::Daemon(c) => return daemon::run(c, &g).await,
        Command::Vm(c) => return vm::run(c, &g).await,
        Command::Update(a) => return update::run(a, &g).await,
        Command::System(crate::cli::SystemCmd::Emulation(crate::cli::EmulationCmd::Enable)) => {
            return system::emulation_enable(&g).await
        }
        _ => {}
    }
    let api = connect(&g).await?;
    let api = api.as_ref();
    // `container X` and `image X` are other spellings of top-level commands.
    let command = match cli.command {
        Command::Container(c) => match c.top_level() {
            Ok(c) => c,
            Err(a) => {
                let opts = PruneOptions { containers: true, ..Default::default() };
                return system::prune(api, &a, "all stopped containers", opts).await;
            }
        },
        Command::Image(c) => match c.top_level() {
            Ok(c) => c,
            Err(a) => {
                let what = if a.all { "all unused images" } else { "dangling images" };
                let opts = PruneOptions { images: true, all_images: a.all, ..Default::default() };
                return system::prune(api, &a.prune, what, opts).await;
            }
        },
        c => c,
    };
    match command {
        Command::Run(a) => containers::run(api, a, false).await,
        Command::Create(a) => containers::run(api, a, true).await,
        Command::Start(a) => containers::start(api, &a.containers, a.attach, a.interactive).await,
        Command::Stop(a) => {
            let signal = a.signal.as_deref();
            containers::each(&a.containers, |id| containers::stop(api, id, signal, a.timeout)).await
        }
        Command::Restart(a) => {
            let signal = a.signal.as_deref();
            containers::each(&a.containers, |id| containers::restart(api, id, signal, a.timeout)).await
        }
        Command::Kill(a) => containers::each(&a.containers, |id| api.kill_container(id, &a.signal)).await,
        Command::Rm(a) if a.volumes => containers::each(&a.containers, |id| api.remove_container_volumes(id, a.force)).await,
        Command::Rm(a) => containers::each(&a.containers, |id| api.remove_container(id, a.force)).await,
        Command::Rename(a) => {
            api.rename_container(&a.container, &a.name).await?;
            Ok(0)
        }
        Command::Ps(a) => containers::ps(api, a).await,
        Command::Logs(a) => containers::logs(api, a).await,
        Command::Exec(a) => containers::exec(api, a).await,
        Command::Attach(a) => containers::attach(api, &a.container).await,
        Command::Port(a) => containers::port(api, a).await,
        Command::Inspect(a) => inspect::run(api, a).await,
        Command::Stats(a) => containers::stats(api, a).await,
        Command::Wait(a) => containers::wait(api, &a.containers).await,
        Command::Pull(a) => images::pull(api, a).await,
        Command::Push(a) => images::push(api, a).await,
        Command::Images(a) => images::list(api, a).await,
        Command::Rmi(a) => images::rmi(api, &a.images, a.force).await,
        Command::Tag(a) => {
            api.tag_image(&a.source, &a.target).await?;
            Ok(0)
        }
        Command::Build(b) => images::build(api, b).await,
        Command::Login(a) => images::login(api, a).await,
        Command::Logout { registry } => images::logout(api, registry).await,
        Command::Search(a) => images::search(api, a).await,
        Command::Builder(c) => system::builder(api, c).await,
        Command::Events(a) => system::events(api, a).await,
        Command::Version(a) => system::version(api, a).await,
        Command::Volume(v) => system::volume(api, v).await,
        Command::Network(n) => network::run(api, n).await,
        Command::Compose(c) => compose::run(api, c).await,
        Command::System(s) => system::run(api, s).await,
        Command::Info(a) => system::info(api, a).await,
        Command::Tui => {
            // TUI needs an owned Arc; reconnect cheaply.
            let api = connect(&g).await?;
            hullr_tui::run(api).await?;
            Ok(0)
        }
        Command::Gui | Command::Daemon(_) | Command::Vm(_) | Command::Update(_) | Command::Container(_) | Command::Image(_) => {
            unreachable!("handled earlier")
        }
    }
}
