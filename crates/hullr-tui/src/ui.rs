//! The pure render function: state in, frame out.

use crate::state::{App, Modal, Tab};
use crate::theme;
use crate::views::{compose, containers, images, modals, networks, system, volumes};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

/// Split the screen into (tab bar, body, status bar).
fn regions(area: Rect) -> (Rect, Rect, Rect) {
    // A blank line under the tabs when there is room for it.
    let gap = u16::from(area.height >= 20);
    let [tabs, body, status] =
        Layout::vertical([Constraint::Length(1 + gap), Constraint::Min(3), Constraint::Length(1)]).areas(area);
    (tabs, body, status)
}

/// Where the active tab (or a fullscreen view) is drawn. Shared with mouse
/// hit testing so clicks land on what was drawn.
pub fn body_area(screen: Rect) -> Rect {
    regions(screen).1
}

/// Draw the whole screen.
pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Block::new().style(theme::base()), area);
    let (tabs, body, status_area) = regions(area);

    if matches!(app.modal, Modal::NetDetail) {
        networks::draw_detail(f, body, app);
    } else if matches!(app.modal, Modal::Detail) {
        crate::views::detail::draw(f, body, app);
    } else {
        draw_tabs(f, tabs, app);
        match app.tab {
            Tab::Containers => containers::draw(f, body, app),
            Tab::Images => images::draw(f, body, app),
            Tab::Volumes => volumes::draw(f, body, app),
            Tab::Compose => compose::draw(f, body, app),
            Tab::Networks => networks::draw(f, body, app),
            Tab::System => system::draw(f, body, app),
        }
    }
    f.render_widget(Paragraph::new(modals::status_line(app)), status_area);
    modals::draw(f, area, app);
}

/// Tab pills on the left, brand on the right.
fn draw_tabs(f: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::raw(" ")];
    for t in Tab::ALL {
        let count = match t {
            Tab::Containers if app.loaded[0] => format!(" {}", app.containers.len()),
            Tab::Images if app.loaded[1] => format!(" {}", app.images.len()),
            Tab::Volumes if app.loaded[2] => format!(" {}", app.volumes.len()),
            Tab::Compose if app.loaded[3] => format!(" {}", app.projects.len()),
            Tab::Networks if app.loaded[4] => format!(" {}", app.networks.len()),
            _ => String::new(),
        };
        let style = if t == app.tab { theme::primary() } else { theme::muted() };
        spans.push(Span::styled(format!(" {} {}{} ", t.index() + 1, t.title(), count), style));
    }
    let [left, right] = Layout::horizontal([Constraint::Min(10), Constraint::Length(8)]).areas(area);
    f.render_widget(Paragraph::new(Line::from(spans)), left);
    f.render_widget(Paragraph::new(Span::styled("hullr ", theme::title())).right_aligned(), right);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Msg, ProgressView};
    use crate::testutil::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use hullr_core::ContainerState;

    fn key(c: char) -> Msg {
        Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    fn populated() -> App {
        let mut app = App::new();
        app.now = 1_700_000_300;
        app.update(Msg::Containers(Ok(vec![
            container("web", ContainerState::Running),
            container("db", ContainerState::Exited),
        ])));
        app.update(Msg::Images(Ok(vec![image("docker.io/library/nginx:latest")])));
        app.update(Msg::Volumes(Ok(vec![volume("pgdata")])));
        app.update(Msg::Compose(Ok(vec![])));
        app.update(Msg::Info(Ok(system_info())));
        app
    }

    #[test]
    fn system_tab_shows_update_panel() {
        let mut app = populated();
        app.update(Msg::Key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('6'))));
        let s = render(&app, 130, 30);
        assert!(s.contains("Update") && s.contains("checking GitHub"), "{s}");
        app.update(Msg::UpdateChecked(Ok(Some(hullr_update::Release {
            version: hullr_update::Version(9, 1, 0),
            tag: "v9.1.0".into(),
            url: String::new(),
            assets: vec![],
        }))));
        let s = render(&app, 130, 30);
        assert!(s.contains("9.1.0 is available") && s.contains("update now"), "{s}");
        assert!(s.contains(hullr_update::CURRENT));
    }

    #[test]
    fn containers_table_renders_columns_and_status() {
        let app = populated();
        let s = render(&app, 130, 30);
        for want in ["Containers", "Name", "Status", "web", "db", "nginx:latest", "8080->80", "Exited (0)"] {
            assert!(s.contains(want), "missing {want:?} in:\n{s}");
        }
        // Image and ports live in the detail pane, not the list.
        let head = s.lines().find(|l| l.contains("Name")).unwrap();
        assert!(!head.contains("Image") && !head.contains("Ports"), "{head}");
        assert!(s.contains("1 Containers 2"));
    }

    #[test]
    fn detail_pane_shows_summary_stats_and_logs() {
        let mut app = populated();
        app.update(key('G')); // web
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Stats {
            id: id.clone(),
            stats: hullr_core::Stats { cpu_percent: 12.5, memory_bytes: 20_000_000, memory_limit: Some(512_000_000), pids: 4, ..Default::default() },
        });
        app.update(Msg::Log { id, ts: 0, stderr: false, line: "hello from web".into() });
        let s = render(&app, 130, 34);
        for want in ["Logs", "Stats", "Config", "Network", "Top", "hello from web", "Up ", "following"] {
            assert!(s.contains(want), "missing {want:?} in:\n{s}");
        }
        app.update(key(']'));
        let s = render(&app, 130, 34);
        for want in ["CPU", "12.5%", "20.0MB / 512.0MB", "PIDS 4"] {
            assert!(s.contains(want), "missing {want:?} in:\n{s}");
        }
    }

    #[test]
    fn config_env_network_tabs_render() {
        let mut app = populated();
        app.update(key('G')); // web
        app.update(key(']'));
        app.update(key(']'));
        let s = render(&app, 130, 50);
        for want in ["Container", "Image ID", "sha256:abc", "Platform", "Restart", "Mounts", "Labels"] {
            assert!(s.contains(want), "config missing {want:?} in:\n{s}");
        }
        app.update(key(']'));
        assert!(render(&app, 130, 34).contains("A=1"));
        app.update(key(']'));
        let s = render(&app, 130, 40);
        for want in ["private", "0.0.0.0:8080 -> 80/tcp", "http://localhost:8080", "Aliases"] {
            assert!(s.contains(want), "network missing {want:?} in:\n{s}");
        }
    }

    #[test]
    fn network_tab_shows_sandbox_subnet() {
        let mut app = populated();
        let mut c = container("api", ContainerState::Running);
        c.spec.network = hullr_core::NetworkMode::Sandbox("shop".into());
        c.spec.ip = Some("10.89.0.7".into());
        app.update(Msg::Containers(Ok(vec![c])));
        app.update(Msg::Networks(Ok(vec![hullr_core::NetworkInfo {
            name: "shop".into(),
            subnet: "10.89.0.0/16".into(),
            running: true,
            containers: vec![],
            ..Default::default()
        }])));
        app.detail_tab = crate::detail::DetailTab::Network;
        let s = render(&app, 130, 40);
        assert!(s.contains("ip 10.89.0.7") && s.contains("subnet 10.89.0.0/16"), "{s}");
    }

    #[test]
    fn top_tab_renders_processes_and_errors() {
        let mut app = populated();
        app.update(key('G')); // web, running
        let id = app.selected_container().unwrap().id.clone();
        app.detail_tab = crate::detail::DetailTab::Top;
        assert!(render(&app, 130, 34).contains("Loading processes"));
        app.update(Msg::Top { id: id.clone(), result: Ok(vec!["PID   USER  COMMAND".into(), "1     root  nginx".into()]) });
        let s = render(&app, 130, 34);
        assert!(s.contains("PID   USER  COMMAND") && s.contains("1     root  nginx"), "{s}");
        app.update(Msg::Top { id, result: Err("ps: not found".into()) });
        assert!(render(&app, 130, 34).contains("Could not list processes"));
    }

    #[test]
    fn search_highlights_matches_in_fullscreen() {
        let mut app = populated();
        let id = app.selected_container().unwrap().id.clone();
        for l in ["boot ok", "disk Error here", "fine"] {
            app.update(Msg::Log { id: id.clone(), ts: 0, stderr: false, line: l.into() });
        }
        app.update(key('l'));
        app.update(key('/'));
        for c in "error".chars() {
            app.update(key(c));
        }
        assert!(render(&app, 100, 20).contains("/error_"));
        app.update(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE).into_msg());
        assert_eq!(app.detail.log_scroll, 1);
        let b = buffer(&app, 100, 20);
        let hit = b.content.iter().any(|c| c.symbol() == "E" && c.bg == theme::WARNING);
        assert!(hit, "match is not highlighted");
    }

    #[test]
    fn logs_pan_sideways() {
        let mut app = populated();
        app.size = (130, 30);
        let id = app.selected_container().unwrap().id.clone();
        let line = format!("start{}TAILEND", "-".repeat(200));
        app.update(Msg::Log { id, ts: 0, stderr: false, line });
        assert!(!render(&app, 130, 30).contains("TAILEND"));
        for _ in 0..40 {
            app.update(key('>'));
        }
        let s = render(&app, 130, 30);
        assert!(s.contains("TAILEND") && !s.contains("start-"), "{s}");
        assert!(s.contains("\u{2192}"), "{s}");
        app.update(key('<'));
        assert!(app.detail.log_hscroll > 0);
        // Wrapping shows everything, so the pan resets.
        app.update(key('w'));
        assert_eq!(app.detail.log_hscroll, 0);
        app.update(key('>'));
        assert_eq!(app.detail.log_hscroll, 0);
    }

    #[test]
    fn fullscreen_arrows_and_shift_wheel_pan_logs() {
        use crossterm::event::{MouseEvent, MouseEventKind};
        let mut app = populated();
        app.size = (130, 30);
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Log { id, ts: 0, stderr: false, line: "y".repeat(400) });
        app.update(key('l'));
        app.update(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE).into_msg());
        assert_eq!(app.detail.log_hscroll, 8);
        app.update(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE).into_msg());
        assert_eq!(app.detail.log_hscroll, 0);
        let wheel = |kind| Msg::Mouse(MouseEvent { kind, column: 50, row: 10, modifiers: KeyModifiers::SHIFT });
        app.update(wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.detail.log_hscroll, 8);
        app.update(wheel(MouseEventKind::ScrollRight));
        assert_eq!(app.detail.log_hscroll, 16);
    }

    #[test]
    fn empty_states_are_friendly() {
        let mut app = App::new();
        app.update(Msg::Containers(Ok(vec![])));
        let s = render(&app, 100, 24);
        assert!(s.contains("No containers yet"), "{s}");
        assert!(s.contains("Press r to run one"), "{s}");
        app.update(key('2'));
        app.update(Msg::Images(Ok(vec![])));
        assert!(render(&app, 100, 24).contains("Press p to pull one"));
        app.update(key('3'));
        app.update(Msg::Volumes(Ok(vec![])));
        assert!(render(&app, 100, 24).contains("Press n to create one"));
        app.update(key('4'));
        app.update(Msg::Compose(Ok(vec![])));
        assert!(render(&app, 100, 24).contains("No compose projects"));
    }

    #[test]
    fn loading_and_error_states() {
        let mut app = App::new();
        assert!(render(&app, 100, 24).contains("Loading containers"));
        app.update(Msg::Containers(Err("connection refused".into())));
        let s = render(&app, 100, 24);
        assert!(s.contains("Can't reach the engine") && s.contains("connection refused"), "{s}");
    }

    #[test]
    fn running_only_empty_hint() {
        let mut app = App::new();
        app.show_all = false;
        app.update(Msg::Containers(Ok(vec![])));
        assert!(render(&app, 100, 24).contains("No running containers"));
    }

    #[test]
    fn help_lists_every_key() {
        let mut app = populated();
        app.update(key('?'));
        let s = render(&app, 100, 60);
        for (_, keys) in crate::views::modals::HELP {
            for (k, d) in *keys {
                assert!(s.contains(k), "help is missing key {k:?}");
                assert!(s.contains(&d[..d.len().min(20)]), "help is missing text {d:?}");
            }
        }
    }

    #[test]
    fn confirm_and_input_modals() {
        let mut app = populated();
        app.update(key('d'));
        let s = render(&app, 100, 24);
        assert!(s.contains("Are you sure?") && s.contains("Remove container 'db'"), "{s}");
        app.update(key('n'));
        app.update(key('r'));
        app.update(key('n'));
        app.update(key('g'));
        let s = render(&app, 100, 24);
        assert!(s.contains("Run a container") && s.contains("> ng"), "{s}");
    }

    #[test]
    fn progress_popup_shows_layers_and_result() {
        let mut app = populated();
        let mut v = ProgressView::new("Pulling alpine", true);
        v.apply(hullr_core::api::Progress::Layer { id: "sha256:aabbccddeeff1122".into(), current: 5_000_000, total: 10_000_000, done: false });
        v.apply(hullr_core::api::Progress::Status { message: "Resolving manifest".into() });
        app.modal = crate::state::Modal::Progress(v);
        let s = render(&app, 100, 30);
        for want in ["Pulling alpine", "50%", "aabbccddeeff", "Resolving manifest", "hide"] {
            assert!(s.contains(want), "missing {want:?} in:\n{s}");
        }
        app.update(Msg::OpDone(Err("registry error: denied".into())));
        let s = render(&app, 100, 30);
        assert!(s.contains("Failed: registry error: denied"), "{s}");
    }

    #[test]
    fn other_tabs_render() {
        let mut app = populated();
        app.update(key('2'));
        let s = render(&app, 120, 24);
        assert!(s.contains("nginx:latest") && s.contains("142.0MB") && s.contains("linux/arm64/v8"), "{s}");
        app.update(key('3'));
        assert!(render(&app, 120, 24).contains("pgdata"));
        app.update(key('4'));
        app.update(Msg::Compose(Ok(vec![hullr_core::ComposeStatus {
            project: "shop".into(),
            services: vec![hullr_core::ComposeService { service: "web".into(), container: Some(container("shop-web", ContainerState::Running)) }],
        }])));
        let s = render(&app, 120, 24);
        assert!(s.contains("shop") && s.contains("1/1 running") && s.contains("web"), "{s}");
        app.update(key('6'));
        let s = render(&app, 120, 24);
        assert!(s.contains("Warnings") && s.contains("no cgroup delegation") && s.contains("in-process") && s.contains("linux/amd64"), "{s}");
    }

    #[test]
    fn fullscreen_logs_and_status_bar() {
        let mut app = populated();
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Log { id, ts: 0, stderr: true, line: "kaboom".into() });
        app.update(key('l'));
        let s = render(&app, 100, 20);
        assert!(s.contains("kaboom") && s.contains("Esc back") && s.contains("search"), "{s}");
        // The main tab bar is hidden in fullscreen.
        assert!(!s.contains("2 Images"), "{s}");
        app.update(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE).into_msg());
        app.set_status(crate::state::Level::Error, "boom happened");
        assert!(render(&app, 100, 20).contains("boom happened"));
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        let mut app = populated();
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Log { id, ts: 0, stderr: false, line: "x".repeat(300) });
        app.log_prefs.wrap = true;
        app.log_prefs.timestamps = true;
        app.log_prefs.search = "xx".into();
        for (w, h) in [(1, 1), (10, 3), (30, 8), (60, 12), (200, 60)] {
            for t in ['1', '2', '3', '4', '5', '6'] {
                app.update(key(t));
                render(&app, w, h);
            }
            app.update(key('1'));
            for _ in crate::detail::DetailTab::ALL {
                app.update(key(']'));
                render(&app, w, h);
                app.update(key('l'));
                render(&app, w, h);
                app.update(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE).into_msg());
            }
            app.update(key('?'));
            render(&app, w, h);
            app.update(key('x'));
        }
    }

    /// Render and hand back the styled buffer.
    fn buffer(app: &App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        term.backend().buffer().clone()
    }

    #[test]
    fn theme_covers_every_cell_and_marks_the_active_tab() {
        let mut app = populated();
        for modal in [false, true] {
            if modal {
                app.update(key('?'));
            }
            let b = buffer(&app, 120, 30);
            assert!(b.content.iter().all(|c| c.bg != ratatui::style::Color::Reset), "unthemed cell, modal={modal}");
        }
        app.update(key('x'));
        let b = buffer(&app, 120, 30);
        assert_eq!(b[(2, 0)].bg, theme::PRIMARY);
    }

    #[test]
    fn dialogs_dim_the_background() {
        let mut app = populated();
        app.update(key('d'));
        let b = buffer(&app, 120, 30);
        assert_eq!(b[(2, 0)].bg, theme::BACKGROUND);
        assert_eq!(b[(60, 15)].bg, theme::CARD);
    }

    #[test]
    fn id_column_only_when_wide() {
        let app = populated();
        let narrow = render(&app, 150, 30);
        let head = narrow.lines().find(|l| l.contains("Status")).unwrap();
        assert!(!head.contains(" ID "), "{head}");
        let wide = render(&app, 200, 30);
        let head = wide.lines().find(|l| l.contains("Status")).unwrap();
        assert!(head.contains(" ID "), "{head}");
    }

    trait IntoMsg {
        fn into_msg(self) -> Msg;
    }
    impl IntoMsg for KeyEvent {
        fn into_msg(self) -> Msg {
            Msg::Key(self)
        }
    }

    /// An app on the Networks tab with one network loaded.
    fn networks_app() -> App {
        let mut app = populated();
        app.update(Msg::Networks(Ok(vec![network("shop")])));
        app.update(key('5'));
        app
    }

    #[test]
    fn networks_tab_lists_gateway_and_dns_state() {
        let app = networks_app();
        assert_eq!(app.tab, crate::state::Tab::Networks);
        let s = render(&app, 130, 30);
        assert!(s.contains("shop") && s.contains("10.89.0.0/16") && s.contains("10.89.0.1"), "{s}");
        assert!(s.contains("Members") && s.contains("on"), "{s}");
        let mut n = network("lab");
        n.dns = false;
        n.running = false;
        n.internal = true;
        let mut app = networks_app();
        app.update(Msg::Networks(Ok(vec![n])));
        let s = render(&app, 130, 30);
        assert!(s.contains("stopped") && s.contains("internal"), "{s}");
    }

    #[test]
    fn network_detail_shows_leases_then_dns() {
        let mut app = networks_app();
        app.update(key('l'));
        assert_eq!(app.modal, Modal::NetDetail);
        let s = render(&app, 130, 30);
        assert!(s.contains("10.89.0.7") && s.contains("api-host") && s.contains("backend"), "{s}");
        assert!(s.contains("9.9.9.9") && s.contains("running") && s.contains("stopped"), "{s}");
        app.update(key(']'));
        let s = render(&app, 130, 30);
        assert!(s.contains("1.1.1.1") && s.contains("lab.test"), "{s}");
        assert!(s.contains("12 answered, 5 forwarded, 1 failed"), "{s}");
        assert!(s.contains("alias") && s.contains("backend"), "{s}");
        app.update(key('['));
        assert!(render(&app, 130, 30).contains("api-host"));
        app.update(Msg::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn dns_tab_without_upstreams_says_host_resolvers() {
        let mut n = network("shop");
        n.upstreams.clear();
        n.stats = None;
        let mut app = networks_app();
        app.update(Msg::Networks(Ok(vec![n])));
        app.update(key('l'));
        app.update(key(']'));
        let s = render(&app, 130, 30);
        assert!(s.contains("host resolvers") && s.contains("no counters yet"), "{s}");
    }

    #[test]
    fn container_network_tab_shows_dns_settings_and_aliases() {
        let mut app = populated();
        let mut c = container("api", ContainerState::Running);
        c.spec.network = hullr_core::NetworkMode::Sandbox("shop".into());
        c.spec.dns = vec!["9.9.9.9".into()];
        c.spec.dns_search = vec!["lab.test".into()];
        c.spec.dns_options = vec!["ndots:2".into()];
        c.spec.aliases = vec!["backend".into()];
        app.update(Msg::Containers(Ok(vec![c])));
        app.detail_tab = crate::detail::DetailTab::Network;
        let s = render(&app, 130, 40);
        assert!(s.contains("9.9.9.9") && s.contains("lab.test") && s.contains("ndots:2") && s.contains("backend"), "{s}");
    }
}
