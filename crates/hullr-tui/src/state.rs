//! UI state and the reducer. `App::update` is a pure function from a message
//! to state changes plus a list of [`Cmd`] side effects for the runtime to
//! execute. Nothing in here touches the terminal or the API.

use crate::detail::{push_capped, Detail, DetailTab, LogEntry, LogPrefs, MAX_HISTORY};
use crate::format::{parse_run_line, sanitize_line};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hullr_core::api::Progress;
use hullr_core::{
    ComposeStatus, ContainerInfo, ContainerState, ImageInfo, NetworkInfo, Stats, SystemInfo, VolumeInfo,
};
use ratatui::layout::{Position, Rect};
use std::collections::VecDeque;
use std::path::PathBuf;

/// Ticks arrive every 250 ms; refresh every 8 of them (2 s).
pub const TICKS_PER_REFRESH: u32 = 8;
const LOG_PAGE: usize = 10;
/// Rows moved per mouse wheel notch.
const WHEEL_ROWS: usize = 3;
/// Columns one pan step moves the logs sideways.
const PAN_COLS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Containers,
    Images,
    Volumes,
    Compose,
    Networks,
    System,
}

impl Tab {
    pub const ALL: [Tab; 6] =
        [Tab::Containers, Tab::Images, Tab::Volumes, Tab::Compose, Tab::Networks, Tab::System];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Containers => "Containers",
            Tab::Images => "Images",
            Tab::Volumes => "Volumes",
            Tab::Compose => "Compose",
            Tab::Networks => "Networks",
            Tab::System => "System",
        }
    }

    pub fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(i: usize) -> Tab {
        Tab::ALL[i % Tab::ALL.len()]
    }

    /// Index into per-list selection arrays; the System tab has no list.
    fn list_slot(self) -> Option<usize> {
        match self {
            Tab::System => None,
            t => Some(t.index()),
        }
    }
}

/// Sub-tabs of the network detail view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetTab {
    Leases,
    Dns,
}

impl NetTab {
    pub const ALL: [NetTab; 2] = [NetTab::Leases, NetTab::Dns];

    pub fn title(self) -> &'static str {
        match self {
            NetTab::Leases => "Leases",
            NetTab::Dns => "DNS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub text: String,
    pub level: Level,
    ticks_left: u32,
}

/// Side effects requested by the reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Refresh { all: bool },
    /// Follow logs and stats for a container; `None` stops watching.
    Watch(Option<WatchTarget>),
    Start(String),
    Stop(String),
    Restart(String),
    RemoveContainer { id: String, force: bool },
    Shell(String),
    Pull(String),
    Run(Box<hullr_core::ContainerSpec>),
    RemoveImage(String),
    CreateVolume(String),
    RemoveVolume(String),
    Prune { all_images: bool, volumes: bool },
    ComposeUp { dir: PathBuf },
    ComposeDown { project: String, dir: PathBuf },
    /// List the processes in a running container (`ps`).
    Top(String),
    /// Open a URL in the host's browser.
    OpenUrl(String),
    /// Turn terminal mouse capture on or off.
    SetMouse(bool),
    /// Ask GitHub whether a newer hullr is out.
    CheckUpdate,
    /// Download and install a release over this hullr.
    InstallUpdate(hullr_update::Release),
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTarget {
    pub id: String,
    /// Stats are only polled for running containers.
    pub running: bool,
}

/// Everything that can happen to the UI.
#[derive(Debug)]
pub enum Msg {
    Key(KeyEvent),
    Tick { now: i64 },
    Containers(Result<Vec<ContainerInfo>, String>),
    Images(Result<Vec<ImageInfo>, String>),
    Volumes(Result<Vec<VolumeInfo>, String>),
    Compose(Result<Vec<ComposeStatus>, String>),
    Info(Result<SystemInfo, String>),
    Stats { id: String, stats: Stats },
    /// `ts` is unix milliseconds.
    Log { id: String, ts: i64, stderr: bool, line: String },
    Networks(Result<Vec<NetworkInfo>, String>),
    Top { id: String, result: Result<Vec<String>, String> },
    Mouse(MouseEvent),
    /// The terminal size, columns then rows.
    Resize { w: u16, h: u16 },
    Progress(Progress),
    /// An action finished. `Ok` carries a success message.
    OpDone(Result<String, String>),
    /// Something changed on the engine (from the event stream).
    EngineEvent,
    /// The terminal was resized or otherwise needs a redraw.
    Redraw,
    /// The compose project's directory, remembered for `down`.
    ComposeDir { project: String, dir: PathBuf },
    /// An update check finished: the newer release, if any.
    UpdateChecked(Result<Option<hullr_update::Release>, String>),
    /// An update install finished.
    UpdateInstalled(Result<hullr_update::Version, String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Pull,
    Run,
    Volume,
    ComposeUp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerProgress {
    pub id: String,
    pub current: u64,
    pub total: u64,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressView {
    pub title: String,
    pub lines: VecDeque<String>,
    pub layers: Vec<LayerProgress>,
    pub done: Option<Result<String, String>>,
    pub auto_close: bool,
}

impl ProgressView {
    pub fn new(title: impl Into<String>, auto_close: bool) -> Self {
        Self { title: title.into(), lines: VecDeque::new(), layers: Vec::new(), done: None, auto_close }
    }

    fn push_line(&mut self, s: String) {
        self.lines.push_back(sanitize_line(&s));
        while self.lines.len() > 200 {
            self.lines.pop_front();
        }
    }

    pub fn apply(&mut self, p: Progress) {
        match p {
            Progress::Status { message } => self.push_line(message),
            Progress::Layer { id, current, total, done } => {
                if let Some(l) = self.layers.iter_mut().find(|l| l.id == id) {
                    l.current = current;
                    l.total = total;
                    l.done = done;
                } else {
                    self.layers.push(LayerProgress { id, current, total, done });
                }
            }
            Progress::Step { step, total, text, cached } => {
                let c = if cached { " (cached)" } else { "" };
                self.push_line(format!("[{step}/{total}] {text}{c}"));
            }
            Progress::Output { source, line } => self.push_line(format!("{source} | {line}")),
        }
    }

    /// Combined bytes across layers with a known size, as `(current, total)`.
    pub fn overall(&self) -> Option<(u64, u64)> {
        let known: Vec<&LayerProgress> = self.layers.iter().filter(|l| l.total > 0).collect();
        if known.is_empty() {
            return None;
        }
        let total = known.iter().map(|l| l.total).sum();
        let cur = known.iter().map(|l| if l.done { l.total } else { l.current.min(l.total) }).sum();
        Some((cur, total))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Modal {
    None,
    Help,
    Confirm { prompt: String, yes: Cmd },
    Input { kind: InputKind, title: String, hint: String, buf: String },
    Progress(ProgressView),
    /// The selected container's detail pane, fullscreen.
    Detail,
    /// The selected network's leases and DNS, fullscreen.
    NetDetail,
}

pub struct App {
    pub tab: Tab,
    pub now: i64,
    pub cwd: PathBuf,
    pub quit: bool,

    pub containers: Vec<ContainerInfo>,
    pub images: Vec<ImageInfo>,
    pub volumes: Vec<VolumeInfo>,
    pub projects: Vec<ComposeStatus>,
    pub info: Option<SystemInfo>,
    /// The System tab's update section.
    pub updates: hullr_update::Status,
    /// Which lists have loaded at least once.
    pub loaded: [bool; 5],
    /// Last refresh error, shown in the empty states.
    pub conn_error: Option<String>,

    pub show_all: bool,
    pub filter: String,
    pub filter_edit: bool,
    pub sel: [usize; 5],
    sel_key: [Option<String>; 5],

    pub modal: Modal,
    pub status: Option<Status>,

    pub detail: Detail,
    pub detail_tab: DetailTab,
    pub log_prefs: LogPrefs,
    pub networks: Vec<NetworkInfo>,
    /// Sub-tab and scroll offset of the network detail view.
    pub net_tab: NetTab,
    pub net_scroll: usize,
    /// Mouse capture is on (the runtime enables it at start).
    pub mouse: bool,
    /// Terminal size (columns, rows), for mouse hit testing.
    pub size: (u16, u16),
    watching: Option<String>,
    watch_key: Option<String>,
    compose_dirs: Vec<(String, PathBuf)>,
    ticks: u32,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            tab: Tab::Containers,
            now: hullr_core::now_unix(),
            cwd: std::env::current_dir().unwrap_or_default(),
            quit: false,
            containers: vec![],
            images: vec![],
            volumes: vec![],
            projects: vec![],
            info: None,
            updates: hullr_update::Status::Idle,
            loaded: [false; 5],
            conn_error: None,
            show_all: true,
            filter: String::new(),
            filter_edit: false,
            sel: [0; 5],
            sel_key: Default::default(),
            modal: Modal::None,
            status: None,
            detail: Detail::default(),
            detail_tab: DetailTab::Logs,
            log_prefs: LogPrefs::default(),
            networks: vec![],
            net_tab: NetTab::Leases,
            net_scroll: 0,
            mouse: true,
            size: crossterm::terminal::size().unwrap_or((80, 24)),
            watching: None,
            watch_key: None,
            compose_dirs: vec![],
            ticks: 0,
        }
    }

    // ---- visible lists ------------------------------------------------

    fn matches(&self, hay: &[&str]) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        let q = self.filter.to_lowercase();
        hay.iter().any(|h| h.to_lowercase().contains(&q))
    }

    pub fn visible_containers(&self) -> Vec<&ContainerInfo> {
        self.containers
            .iter()
            .filter(|c| self.matches(&[&c.name, &c.image, c.short_id()]))
            .collect()
    }

    pub fn visible_images(&self) -> Vec<&ImageInfo> {
        self.images
            .iter()
            .filter(|i| {
                let mut hay: Vec<&str> = i.repo_tags.iter().map(String::as_str).collect();
                hay.push(i.short_id());
                self.matches(&hay)
            })
            .collect()
    }

    pub fn visible_volumes(&self) -> Vec<&VolumeInfo> {
        self.volumes.iter().filter(|v| self.matches(&[&v.name])).collect()
    }

    pub fn visible_projects(&self) -> Vec<&ComposeStatus> {
        self.projects.iter().filter(|p| self.matches(&[&p.project])).collect()
    }

    pub fn visible_networks(&self) -> Vec<&NetworkInfo> {
        self.networks.iter().filter(|n| self.matches(&[&n.name, &n.subnet])).collect()
    }

    fn visible_len(&self, tab: Tab) -> usize {
        match tab {
            Tab::Containers => self.visible_containers().len(),
            Tab::Images => self.visible_images().len(),
            Tab::Volumes => self.visible_volumes().len(),
            Tab::Compose => self.visible_projects().len(),
            Tab::Networks => self.visible_networks().len(),
            Tab::System => 0,
        }
    }

    fn key_at(&self, tab: Tab, i: usize) -> Option<String> {
        match tab {
            Tab::Containers => self.visible_containers().get(i).map(|c| c.id.clone()),
            Tab::Images => self.visible_images().get(i).map(|c| c.id.clone()),
            Tab::Volumes => self.visible_volumes().get(i).map(|c| c.name.clone()),
            Tab::Compose => self.visible_projects().get(i).map(|c| c.project.clone()),
            Tab::Networks => self.visible_networks().get(i).map(|n| n.name.clone()),
            Tab::System => None,
        }
    }

    pub fn selected_container(&self) -> Option<&ContainerInfo> {
        self.visible_containers().get(self.sel[0]).copied()
    }

    pub fn selected_image(&self) -> Option<&ImageInfo> {
        self.visible_images().get(self.sel[1]).copied()
    }

    pub fn selected_volume(&self) -> Option<&VolumeInfo> {
        self.visible_volumes().get(self.sel[2]).copied()
    }

    pub fn selected_network(&self) -> Option<&NetworkInfo> {
        self.visible_networks().get(self.sel[4]).copied()
    }

    pub fn selected_project(&self) -> Option<&ComposeStatus> {
        self.visible_projects().get(self.sel[3]).copied()
    }

    /// After the data or the filter changed: keep the same item selected if it
    /// still exists, otherwise clamp.
    fn reselect(&mut self, tab: Tab) {
        let Some(slot) = tab.list_slot() else { return };
        let len = self.visible_len(tab);
        if let Some(key) = self.sel_key[slot].clone() {
            for i in 0..len {
                if self.key_at(tab, i).as_deref() == Some(key.as_str()) {
                    self.sel[slot] = i;
                    return;
                }
            }
        }
        self.sel[slot] = self.sel[slot].min(len.saturating_sub(1));
        self.sel_key[slot] = self.key_at(tab, self.sel[slot]);
    }

    fn move_sel(&mut self, delta: isize) {
        let Some(slot) = self.tab.list_slot() else { return };
        let len = self.visible_len(self.tab);
        if len == 0 {
            return;
        }
        let next = (self.sel[slot] as isize + delta).clamp(0, len as isize - 1) as usize;
        self.set_sel(next);
    }

    fn set_sel(&mut self, i: usize) {
        let Some(slot) = self.tab.list_slot() else { return };
        let len = self.visible_len(self.tab);
        self.sel[slot] = i.min(len.saturating_sub(1));
        self.sel_key[slot] = self.key_at(self.tab, self.sel[slot]);
    }

    // ---- status ---------------------------------------------------------

    pub fn set_status(&mut self, level: Level, text: impl Into<String>) {
        let ticks_left = if level == Level::Error { 24 } else { 14 };
        self.status = Some(Status { text: text.into(), level, ticks_left });
    }

    // ---- reducer --------------------------------------------------------

    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        let mut cmds = Vec::new();
        match msg {
            Msg::Key(k) => self.on_key(k, &mut cmds),
            Msg::Tick { now } => {
                self.now = now;
                self.ticks += 1;
                #[allow(clippy::manual_is_multiple_of)]
                if self.ticks % TICKS_PER_REFRESH == 0 {
                    cmds.push(Cmd::Refresh { all: self.show_all });
                    self.want_top(&mut cmds);
                }
                if let Some(s) = &mut self.status {
                    s.ticks_left = s.ticks_left.saturating_sub(1);
                    if s.ticks_left == 0 {
                        self.status = None;
                    }
                }
            }
            Msg::Containers(r) => match r {
                Ok(mut v) => {
                    v.sort_by(|a, b| a.name.cmp(&b.name));
                    self.containers = v;
                    self.loaded[0] = true;
                    self.conn_error = None;
                    self.reselect(Tab::Containers);
                }
                Err(e) => self.conn_error = Some(e),
            },
            Msg::Images(r) => match r {
                Ok(mut v) => {
                    v.sort_by_key(|i| std::cmp::Reverse(i.created));
                    self.images = v;
                    self.loaded[1] = true;
                    self.reselect(Tab::Images);
                }
                Err(e) => self.conn_error = Some(e),
            },
            Msg::Volumes(r) => match r {
                Ok(mut v) => {
                    v.sort_by(|a, b| a.name.cmp(&b.name));
                    self.volumes = v;
                    self.loaded[2] = true;
                    self.reselect(Tab::Volumes);
                }
                Err(e) => self.conn_error = Some(e),
            },
            Msg::Compose(r) => match r {
                Ok(mut v) => {
                    v.sort_by(|a, b| a.project.cmp(&b.project));
                    self.projects = v;
                    self.loaded[3] = true;
                    self.reselect(Tab::Compose);
                }
                Err(e) => self.conn_error = Some(e),
            },
            Msg::Info(r) => match r {
                Ok(i) => self.info = Some(i),
                Err(e) => self.conn_error = Some(e),
            },
            Msg::Stats { id, stats } => {
                if self.watching.as_deref() == Some(&id) {
                    push_capped(&mut self.detail.cpu_hist, (stats.cpu_percent * 10.0).max(0.0) as u64, MAX_HISTORY);
                    push_capped(&mut self.detail.mem_hist, stats.memory_bytes, MAX_HISTORY);
                    self.detail.stats = Some(stats);
                }
            }
            Msg::Log { id, ts, stderr, line } => {
                if self.watching.as_deref() == Some(&id) {
                    self.detail.push_log(LogEntry { ts, stderr, text: sanitize_line(&line) });
                }
            }
            Msg::Networks(r) => {
                // Older engines have no networks; that is not a connection error.
                if let Ok(mut v) = r {
                    v.sort_by(|a, b| a.name.cmp(&b.name));
                    self.networks = v;
                    self.loaded[4] = true;
                    self.reselect(Tab::Networks);
                    let max = crate::views::networks::max_scroll(self);
                    self.net_scroll = self.net_scroll.min(max);
                }
            }
            Msg::Top { id, result } => {
                if self.watching.as_deref() == Some(&id) {
                    self.detail.top = Some(result);
                }
            }
            Msg::Mouse(m) => self.on_mouse(m, &mut cmds),
            Msg::Resize { w, h } => self.size = (w, h),
            Msg::Progress(p) => {
                if let Modal::Progress(v) = &mut self.modal {
                    v.apply(p);
                }
            }
            Msg::OpDone(r) => {
                if let Modal::Progress(v) = &mut self.modal {
                    v.done = Some(r.clone());
                    if v.auto_close && r.is_ok() {
                        self.modal = Modal::None;
                    }
                }
                match &r {
                    Ok(m) => self.set_status(Level::Success, m.clone()),
                    Err(e) => self.set_status(Level::Error, e.clone()),
                }
                cmds.push(Cmd::Refresh { all: self.show_all });
            }
            Msg::Redraw => {}
            Msg::EngineEvent => cmds.push(Cmd::Refresh { all: self.show_all }),
            Msg::ComposeDir { project, dir } => {
                self.compose_dirs.retain(|(p, _)| *p != project);
                self.compose_dirs.push((project, dir));
            }
            Msg::UpdateChecked(r) => {
                self.updates = match r {
                    Ok(Some(rel)) => hullr_update::Status::Available(rel),
                    Ok(None) => hullr_update::Status::UpToDate,
                    Err(e) => hullr_update::Status::Failed(e),
                }
            }
            Msg::UpdateInstalled(r) => {
                let done = r.as_ref().map(|v| format!("Updated to {v}")).map_err(Clone::clone);
                if let Modal::Progress(v) = &mut self.modal {
                    v.done = Some(done);
                }
                match r {
                    Ok(v) => {
                        self.set_status(Level::Success, format!("Updated to {v}. {}", hullr_update::restart_hint()));
                        self.updates = hullr_update::Status::Installed(v);
                    }
                    Err(e) => {
                        self.set_status(Level::Error, e.clone());
                        self.updates = hullr_update::Status::Failed(e);
                    }
                }
            }
        }
        // The System tab checks for updates the first time it is shown.
        if self.tab == Tab::System && self.updates == hullr_update::Status::Idle {
            self.updates = hullr_update::Status::Checking;
            cmds.push(Cmd::CheckUpdate);
        }
        self.sync_watch(&mut cmds);
        cmds
    }

    /// Emit a `Watch` command when the container that should be followed
    /// changed (selection, tab, or its running state).
    fn sync_watch(&mut self, cmds: &mut Vec<Cmd>) {
        let want = if self.tab == Tab::Containers {
            self.selected_container().map(|c| (c.id.clone(), c.state == ContainerState::Running, c.started_at))
        } else {
            None
        };
        let key = want.as_ref().map(|(id, run, st)| format!("{id}:{run}:{st:?}"));
        if key != self.watch_key {
            let id_changed = want.as_ref().map(|w| &w.0) != self.watching.as_ref();
            if id_changed || key.is_none() {
                self.detail = Detail::default();
            } else {
                // Same container restarted: logs will be re-fetched.
                self.detail.logs.clear();
                self.detail.log_scroll = 0;
                self.detail.top = None;
            }
            self.watching = want.as_ref().map(|w| w.0.clone());
            self.watch_key = key;
            cmds.push(Cmd::Watch(want.map(|(id, running, _)| WatchTarget { id, running })));
            self.want_top(cmds);
        }
    }

    /// Ask for a fresh process list when the Top tab is showing a running
    /// container.
    fn want_top(&self, cmds: &mut Vec<Cmd>) {
        if self.tab != Tab::Containers || self.detail_tab != DetailTab::Top {
            return;
        }
        if let Some(c) = self.selected_container() {
            if c.state == ContainerState::Running {
                cmds.push(Cmd::Top(c.id.clone()));
            }
        }
    }

    /// Switch the detail pane to the tab `delta` steps away.
    fn step_detail_tab(&mut self, delta: isize, cmds: &mut Vec<Cmd>) {
        self.set_detail_tab(self.detail_tab.step(delta), cmds);
    }

    fn set_detail_tab(&mut self, t: DetailTab, cmds: &mut Vec<Cmd>) {
        if t == self.detail_tab {
            return;
        }
        self.detail_tab = t;
        self.detail.scroll = 0;
        self.want_top(cmds);
    }

    /// Scroll the active detail tab, clamped to its content.
    fn scroll_detail(&mut self, delta: isize) {
        self.detail.scroll_by(self.detail_tab, delta);
        let max = crate::views::detail::max_scroll(self);
        self.detail.scroll = self.detail.scroll.min(max);
    }

    /// Pan the logs sideways by `steps` pan steps (positive is right). Only
    /// on the Logs tab; a no-op while wrapping.
    fn pan_logs(&mut self, steps: isize) {
        if self.detail_tab == DetailTab::Logs {
            let max = crate::views::detail::max_hscroll(self);
            self.detail.pan_by(steps * PAN_COLS as isize, max);
        }
    }

    /// Keys shared by the detail pane and its fullscreen view. Returns false
    /// when the key is not one of them.
    fn detail_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = LOG_PAGE as isize;
        match k.code {
            KeyCode::Char(']') => self.step_detail_tab(1, cmds),
            KeyCode::Char('[') => self.step_detail_tab(-1, cmds),
            KeyCode::PageUp => self.scroll_detail(page),
            KeyCode::PageDown => self.scroll_detail(-page),
            KeyCode::Char('u') if ctrl => self.scroll_detail(page),
            KeyCode::Char('d') if ctrl => self.scroll_detail(-page),
            KeyCode::Char('<') => self.pan_logs(-1),
            KeyCode::Char('>') => self.pan_logs(1),
            KeyCode::Char('w') => {
                self.log_prefs.wrap = !self.log_prefs.wrap;
                self.detail.log_hscroll = 0;
                let on = if self.log_prefs.wrap { "on" } else { "off" };
                self.set_status(Level::Info, format!("Log wrapping {on}"));
            }
            KeyCode::Char('t') => {
                self.log_prefs.timestamps = !self.log_prefs.timestamps;
                let on = if self.log_prefs.timestamps { "shown" } else { "hidden" };
                self.set_status(Level::Info, format!("Log timestamps {on}"));
            }
            _ => return false,
        }
        true
    }

    /// Jump to the next log match: `older` goes up.
    fn search_step(&mut self, older: bool, inclusive: bool) {
        let term = self.log_prefs.search.clone();
        if term.is_empty() {
            self.set_status(Level::Info, "Press / to search the logs first");
        } else if !self.detail.find(&term, older, inclusive) {
            let dir = if older { "older" } else { "newer" };
            self.set_status(Level::Info, format!("No {dir} match for '{term}'"));
        }
    }

    /// Mouse: wheel scrolls what is under the pointer, a left click selects a
    /// container row or a detail tab.
    fn on_mouse(&mut self, m: MouseEvent, cmds: &mut Vec<Cmd>) {
        if !self.mouse || self.filter_edit {
            return;
        }
        let at = Position::new(m.column, m.row);
        let screen = Rect::new(0, 0, self.size.0, self.size.1);
        if self.modal == Modal::NetDetail {
            match m.kind {
                MouseEventKind::ScrollUp => self.scroll_net(-(WHEEL_ROWS as isize)),
                MouseEventKind::ScrollDown => self.scroll_net(WHEEL_ROWS as isize),
                _ => {}
            }
            return;
        }
        let fullscreen = matches!(self.modal, Modal::Detail);
        if !fullscreen && (self.modal != Modal::None || self.tab != Tab::Containers) {
            if self.modal == Modal::None {
                match m.kind {
                    MouseEventKind::ScrollDown => self.move_sel(1),
                    MouseEventKind::ScrollUp => self.move_sel(-1),
                    _ => {}
                }
            }
            return;
        }
        let body = crate::ui::body_area(screen);
        let (list, detail) = if fullscreen { (Rect::default(), body) } else { crate::views::containers::split(body) };
        let wheel = WHEEL_ROWS as isize;
        if detail.contains(at) {
            let shift = m.modifiers.contains(KeyModifiers::SHIFT);
            match m.kind {
                MouseEventKind::ScrollLeft => self.pan_logs(-1),
                MouseEventKind::ScrollRight => self.pan_logs(1),
                MouseEventKind::ScrollUp if shift => self.pan_logs(-1),
                MouseEventKind::ScrollDown if shift => self.pan_logs(1),
                MouseEventKind::ScrollUp => self.scroll_detail(wheel),
                MouseEventKind::ScrollDown => self.scroll_detail(-wheel),
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(t) = crate::views::detail::tab_at(detail, at) {
                        self.set_detail_tab(t, cmds);
                    }
                }
                _ => {}
            }
        } else if list.contains(at) {
            match m.kind {
                MouseEventKind::ScrollUp => self.move_sel(-1),
                MouseEventKind::ScrollDown => self.move_sel(1),
                MouseEventKind::Down(MouseButton::Left) => {
                    let len = self.visible_containers().len();
                    if let Some(i) = crate::views::containers::row_at(list, at, self.sel[0], len) {
                        self.set_sel(i);
                    }
                }
                _ => {}
            }
        }
    }

    // ---- keys -------------------------------------------------------------

    fn on_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) {
        if k.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            cmds.push(Cmd::Quit);
            return;
        }
        let modal = std::mem::replace(&mut self.modal, Modal::None);
        match modal {
            Modal::None => {
                if self.filter_edit {
                    self.on_filter_key(k);
                } else {
                    self.on_main_key(k, cmds);
                }
            }
            Modal::Help => {
                // Any key closes help.
            }
            Modal::Confirm { prompt, yes } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.run_cmd(yes, cmds),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.modal = Modal::Confirm { prompt, yes },
            },
            Modal::Input { kind, title, hint, mut buf } => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => self.submit_input(kind, title, hint, buf, cmds),
                KeyCode::Backspace => {
                    buf.pop();
                    self.modal = Modal::Input { kind, title, hint, buf };
                }
                KeyCode::Char('u') if ctrl => {
                    buf.clear();
                    self.modal = Modal::Input { kind, title, hint, buf };
                }
                KeyCode::Char('w') if ctrl => {
                    let trimmed = buf.trim_end().len();
                    let cut = buf[..trimmed].rfind(' ').map(|i| i + 1).unwrap_or(0);
                    buf.truncate(cut);
                    self.modal = Modal::Input { kind, title, hint, buf };
                }
                KeyCode::Char(c) if !ctrl => {
                    buf.push(c);
                    self.modal = Modal::Input { kind, title, hint, buf };
                }
                _ => self.modal = Modal::Input { kind, title, hint, buf },
            },
            Modal::Progress(v) => {
                if v.done.is_some() && matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    // closed
                } else if v.done.is_none() && k.code == KeyCode::Esc {
                    self.set_status(Level::Info, "Still running in the background");
                } else {
                    self.modal = Modal::Progress(v);
                }
            }
            Modal::NetDetail => {
                self.modal = Modal::NetDetail;
                self.net_detail_key(k);
            }
            Modal::Detail => {
                self.modal = Modal::Detail;
                if self.log_prefs.search_edit {
                    self.on_search_key(k);
                } else {
                    self.fullscreen_key(k, cmds);
                }
            }
        }
    }

    /// Keys in the fullscreen detail view.
    fn fullscreen_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) {
        if self.detail_key(k, cmds) {
            return;
        }
        let logs = self.detail_tab == DetailTab::Logs;
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') => self.modal = Modal::None,
            KeyCode::Char('k') | KeyCode::Up => self.scroll_detail(1),
            KeyCode::Char('j') | KeyCode::Down => self.scroll_detail(-1),
            KeyCode::Left if logs => self.pan_logs(-1),
            KeyCode::Right if logs => self.pan_logs(1),
            KeyCode::Char('g') | KeyCode::Home => {
                self.detail.scroll_to(self.detail_tab, true);
                self.scroll_detail(0);
            }
            KeyCode::Char('G') | KeyCode::End | KeyCode::Char('f') => {
                self.detail.scroll_to(self.detail_tab, false);
                self.scroll_detail(0);
            }
            KeyCode::Char('m') => self.toggle_mouse(cmds),
            KeyCode::Char('/') if logs => {
                self.log_prefs.search.clear();
                self.log_prefs.search_edit = true;
            }
            KeyCode::Char('n') if logs => self.search_step(true, false),
            KeyCode::Char('N') if logs => self.search_step(false, false),
            _ => {}
        }
    }

    /// Typing a log search term.
    fn on_search_key(&mut self, k: KeyEvent) {
        let p = &mut self.log_prefs;
        match k.code {
            KeyCode::Esc => {
                p.search.clear();
                p.search_edit = false;
            }
            KeyCode::Enter => {
                p.search_edit = false;
                self.search_step(true, true);
            }
            KeyCode::Backspace => {
                p.search.pop();
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => p.search.push(c),
            _ => {}
        }
    }

    fn toggle_mouse(&mut self, cmds: &mut Vec<Cmd>) {
        self.mouse = !self.mouse;
        let msg = if self.mouse { "Mouse on" } else { "Mouse off: drag to select text" };
        self.set_status(Level::Info, msg);
        cmds.push(Cmd::SetMouse(self.mouse));
    }

    fn on_filter_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => {
                self.filter.clear();
                self.filter_edit = false;
            }
            KeyCode::Enter => self.filter_edit = false,
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => self.filter.push(c),
            _ => {}
        }
        for t in [Tab::Containers, Tab::Images, Tab::Volumes, Tab::Compose, Tab::Networks] {
            if let Some(slot) = t.list_slot() {
                self.sel_key[slot] = None;
                self.sel[slot] = 0;
            }
            self.reselect(t);
        }
    }

    fn switch_tab(&mut self, t: Tab) {
        self.tab = t;
    }

    fn on_main_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('q') => {
                self.quit = true;
                cmds.push(Cmd::Quit);
            }
            KeyCode::Char('?') | KeyCode::F(1) => self.modal = Modal::Help,
            KeyCode::Tab => self.switch_tab(Tab::from_index(self.tab.index() + 1)),
            KeyCode::BackTab => self.switch_tab(Tab::from_index(self.tab.index() + Tab::ALL.len() - 1)),
            KeyCode::Right => self.switch_tab(Tab::from_index(self.tab.index() + 1)),
            KeyCode::Left => self.switch_tab(Tab::from_index(self.tab.index() + Tab::ALL.len() - 1)),
            KeyCode::Char(c @ '1'..='6') => self.switch_tab(Tab::from_index(c as usize - '1' as usize)),
            KeyCode::Char('/') => self.filter_edit = true,
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    for t in [Tab::Containers, Tab::Images, Tab::Volumes, Tab::Compose, Tab::Networks] {
                        self.reselect(t);
                    }
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_sel(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_sel(-1),
            KeyCode::Char('g') | KeyCode::Home => self.set_sel(0),
            KeyCode::Char('G') | KeyCode::End => self.set_sel(usize::MAX),
            KeyCode::Char('m') => self.toggle_mouse(cmds),
            KeyCode::Char('r') if ctrl => cmds.push(Cmd::Refresh { all: self.show_all }),
            KeyCode::F(5) => cmds.push(Cmd::Refresh { all: self.show_all }),
            KeyCode::Char('P') => {
                self.modal = Modal::Confirm {
                    prompt: "Prune stopped containers and unused images? Volumes are kept.".into(),
                    yes: Cmd::Prune { all_images: false, volumes: false },
                }
            }
            KeyCode::Char('A') => {
                self.modal = Modal::Confirm {
                    prompt: "Deep prune: remove ALL unused images and unused VOLUMES (their data is lost)?".into(),
                    yes: Cmd::Prune { all_images: true, volumes: true },
                }
            }
            _ => match self.tab {
                Tab::Containers => self.container_key(k, cmds),
                Tab::Images => self.image_key(k),
                Tab::Volumes => self.volume_key(k),
                Tab::Compose => self.compose_key(k),
                Tab::Networks => self.network_key(k),
                Tab::System => self.system_key(k, cmds),
            },
        }
    }

    /// `u` on the System tab: install an available update (after a
    /// confirm), otherwise check again.
    fn system_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) {
        if k.code != KeyCode::Char('u') || self.updates.busy() {
            return;
        }
        match &self.updates {
            hullr_update::Status::Available(rel) => {
                self.modal = Modal::Confirm {
                    prompt: format!(
                        "Update hullr {} to {}? {}",
                        hullr_update::CURRENT,
                        rel.version,
                        hullr_update::service_note()
                    ),
                    yes: Cmd::InstallUpdate(rel.clone()),
                }
            }
            _ => {
                self.updates = hullr_update::Status::Checking;
                cmds.push(Cmd::CheckUpdate);
            }
        }
    }

    fn open_input(&mut self, kind: InputKind, title: &str, hint: &str, buf: String) {
        self.modal = Modal::Input { kind, title: title.into(), hint: hint.into(), buf };
    }

    fn container_key(&mut self, k: KeyEvent, cmds: &mut Vec<Cmd>) {
        if self.detail_key(k, cmds) {
            return;
        }
        let sel = self.selected_container().map(|c| (c.id.clone(), c.name.clone(), c.state));
        match (k.code, sel) {
            (KeyCode::Char('r'), _) => self.open_input(
                InputKind::Run,
                "Run a container",
                "image [-p 8080:80] [-e KEY=VAL] [-v src:dst] [--name n] [--restart always] [command...]",
                String::new(),
            ),
            (KeyCode::Char('a'), _) => {
                self.show_all = !self.show_all;
                let msg = if self.show_all { "Showing all containers" } else { "Showing running containers only" };
                self.set_status(Level::Info, msg);
                cmds.push(Cmd::Refresh { all: self.show_all });
            }
            (KeyCode::Char('s'), Some((id, name, _))) => {
                self.set_status(Level::Info, format!("Starting {name}..."));
                cmds.push(Cmd::Start(id));
            }
            (KeyCode::Char('x'), Some((id, name, _))) => {
                self.set_status(Level::Info, format!("Stopping {name}..."));
                cmds.push(Cmd::Stop(id));
            }
            (KeyCode::Char('R'), Some((id, name, _))) => {
                self.set_status(Level::Info, format!("Restarting {name}..."));
                cmds.push(Cmd::Restart(id));
            }
            (KeyCode::Char('d') | KeyCode::Delete, Some((id, name, state))) => {
                let force = matches!(state, ContainerState::Running | ContainerState::Paused | ContainerState::Restarting);
                let prompt = if force {
                    format!("Stop and remove running container '{name}'? Its filesystem is deleted.")
                } else {
                    format!("Remove container '{name}'? Its filesystem is deleted.")
                };
                self.modal = Modal::Confirm { prompt, yes: Cmd::RemoveContainer { id, force } };
            }
            (KeyCode::Char('l') | KeyCode::Enter, Some(_)) => self.modal = Modal::Detail,
            (KeyCode::Char('o'), Some(_)) => {
                let port = self.selected_container().and_then(|c| c.spec.ports.first().map(|p| p.host_port));
                match port {
                    Some(p) => {
                        let url = format!("http://localhost:{p}");
                        self.set_status(Level::Info, format!("Opening {url}"));
                        cmds.push(Cmd::OpenUrl(url));
                    }
                    None => self.set_status(Level::Error, "This container publishes no ports"),
                }
            }
            (KeyCode::Char('e'), Some((id, _, state))) => {
                if state == ContainerState::Running {
                    cmds.push(Cmd::Shell(id));
                } else {
                    self.set_status(Level::Error, "Start the container first (s), then open a shell");
                }
            }
            (KeyCode::Char('s' | 'x' | 'R' | 'd' | 'l' | 'e' | 'o') | KeyCode::Enter | KeyCode::Delete, None) => {
                self.set_status(Level::Info, "No container selected. Press r to run one");
            }
            _ => {}
        }
    }

    fn image_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('p') => self.open_input(
                InputKind::Pull,
                "Pull an image",
                "name[:tag], e.g. nginx:latest or ghcr.io/org/app:1.2",
                String::new(),
            ),
            KeyCode::Char('r') | KeyCode::Enter => {
                if let Some(img) = self.selected_image() {
                    let r = img.repo_tags.first().cloned().unwrap_or_else(|| img.id.clone());
                    let r = crate::format::short_ref(&r).to_string();
                    self.open_input(
                        InputKind::Run,
                        "Run a container",
                        "image [-p 8080:80] [-e KEY=VAL] [-v src:dst] [--name n] [--restart always] [command...]",
                        format!("{r} "),
                    );
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(img) = self.selected_image() {
                    let r = img.repo_tags.first().cloned().unwrap_or_else(|| img.id.clone());
                    let shown = crate::format::short_ref(&r).to_string();
                    self.modal = Modal::Confirm {
                        prompt: format!("Remove image '{shown}'?"),
                        yes: Cmd::RemoveImage(r),
                    };
                }
            }
            _ => {}
        }
    }

    /// Keys on the Networks list: Enter or `l` opens the leases and DNS view.
    fn network_key(&mut self, k: KeyEvent) {
        if matches!(k.code, KeyCode::Char('l') | KeyCode::Enter) {
            if self.selected_network().is_some() {
                self.net_scroll = 0;
                self.modal = Modal::NetDetail;
            } else {
                self.set_status(Level::Info, "No network selected");
            }
        }
    }

    /// Keys in the network detail view: sub-tabs, scrolling, back.
    fn net_detail_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = LOG_PAGE as isize;
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') | KeyCode::Enter => self.modal = Modal::None,
            KeyCode::Char(']') | KeyCode::Right | KeyCode::Tab => self.set_net_tab(NetTab::Dns),
            KeyCode::Char('[') | KeyCode::Left | KeyCode::BackTab => self.set_net_tab(NetTab::Leases),
            KeyCode::Char('j') | KeyCode::Down => self.scroll_net(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_net(-1),
            KeyCode::PageDown => self.scroll_net(page),
            KeyCode::PageUp => self.scroll_net(-page),
            KeyCode::Char('d') if ctrl => self.scroll_net(page),
            KeyCode::Char('u') if ctrl => self.scroll_net(-page),
            KeyCode::Char('g') | KeyCode::Home => self.net_scroll = 0,
            KeyCode::Char('G') | KeyCode::End => self.net_scroll = crate::views::networks::max_scroll(self),
            _ => {}
        }
    }

    fn set_net_tab(&mut self, t: NetTab) {
        if t != self.net_tab {
            self.net_tab = t;
            self.net_scroll = 0;
        }
    }

    /// Scroll the network detail rows, clamped to the content.
    fn scroll_net(&mut self, delta: isize) {
        let max = crate::views::networks::max_scroll(self);
        self.net_scroll = (self.net_scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    fn volume_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('n') => self.open_input(InputKind::Volume, "New volume", "volume name", String::new()),
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(v) = self.selected_volume() {
                    self.modal = Modal::Confirm {
                        prompt: format!("Remove volume '{}'? Its data is lost.", v.name),
                        yes: Cmd::RemoveVolume(v.name.clone()),
                    };
                }
            }
            _ => {}
        }
    }

    fn compose_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('u') => {
                let dir = self.cwd.display().to_string();
                self.open_input(
                    InputKind::ComposeUp,
                    "Compose up",
                    "directory containing compose.yaml",
                    dir,
                );
            }
            KeyCode::Char('x') | KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(p) = self.selected_project() {
                    let project = p.project.clone();
                    let dir = self
                        .compose_dirs
                        .iter()
                        .find(|(n, _)| *n == project)
                        .map(|(_, d)| d.clone())
                        .unwrap_or_else(|| self.cwd.clone());
                    self.modal = Modal::Confirm {
                        prompt: format!("Bring down project '{project}'? Containers are stopped and removed."),
                        yes: Cmd::ComposeDown { project, dir },
                    };
                }
            }
            _ => {}
        }
    }

    fn submit_input(&mut self, kind: InputKind, title: String, hint: String, buf: String, cmds: &mut Vec<Cmd>) {
        let text = buf.trim().to_string();
        if text.is_empty() {
            self.set_status(Level::Error, "Nothing entered");
            self.modal = Modal::Input { kind, title, hint, buf };
            return;
        }
        match kind {
            InputKind::Pull => self.run_cmd(Cmd::Pull(text), cmds),
            InputKind::Volume => self.run_cmd(Cmd::CreateVolume(text), cmds),
            InputKind::ComposeUp => self.run_cmd(Cmd::ComposeUp { dir: PathBuf::from(text) }, cmds),
            InputKind::Run => match parse_run_line(&text, &self.cwd) {
                Ok(spec) => self.run_cmd(Cmd::Run(Box::new(spec)), cmds),
                Err(e) => {
                    self.set_status(Level::Error, e);
                    self.modal = Modal::Input { kind, title, hint, buf };
                }
            },
        }
    }

    /// Queue a command, opening a progress popup for long operations.
    fn run_cmd(&mut self, cmd: Cmd, cmds: &mut Vec<Cmd>) {
        match &cmd {
            Cmd::Pull(r) => self.modal = Modal::Progress(ProgressView::new(format!("Pulling {r}"), true)),
            Cmd::Run(s) => self.modal = Modal::Progress(ProgressView::new(format!("Running {}", s.image), true)),
            Cmd::ComposeUp { dir } => {
                self.modal = Modal::Progress(ProgressView::new(format!("Compose up in {}", dir.display()), false))
            }
            Cmd::ComposeDown { project, .. } => {
                self.modal = Modal::Progress(ProgressView::new(format!("Compose down {project}"), false))
            }
            Cmd::Prune { .. } => self.set_status(Level::Info, "Pruning..."),
            Cmd::InstallUpdate(rel) => {
                self.updates = hullr_update::Status::Installing(rel.clone());
                self.modal = Modal::Progress(ProgressView::new(format!("Updating hullr to {}", rel.version), false))
            }
            Cmd::RemoveContainer { .. } => self.set_status(Level::Info, "Removing..."),
            Cmd::RemoveImage(_) => self.set_status(Level::Info, "Removing image..."),
            Cmd::RemoveVolume(_) | Cmd::CreateVolume(_) => self.set_status(Level::Info, "Working..."),
            _ => {}
        }
        cmds.push(cmd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    fn key(c: char) -> Msg {
        Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    fn code(c: KeyCode) -> Msg {
        Msg::Key(KeyEvent::new(c, KeyModifiers::NONE))
    }

    fn loaded() -> App {
        let mut app = App::new();
        app.update(Msg::Containers(Ok(vec![
            container("web", ContainerState::Running),
            container("db", ContainerState::Exited),
            container("cache", ContainerState::Running),
        ])));
        app
    }

    #[test]
    fn containers_sorted_and_first_selected_triggers_watch() {
        let mut app = App::new();
        let cmds = app.update(Msg::Containers(Ok(vec![
            container("web", ContainerState::Running),
            container("db", ContainerState::Exited),
        ])));
        assert_eq!(app.containers[0].name, "db");
        assert_eq!(app.selected_container().unwrap().name, "db");
        assert!(matches!(&cmds[..], [Cmd::Watch(Some(t))] if !t.running));
    }

    #[test]
    fn navigation_clamps_and_rewatches() {
        let mut app = loaded();
        app.update(key('k'));
        assert_eq!(app.sel[0], 0);
        let cmds = app.update(key('j'));
        assert_eq!(app.sel[0], 1);
        assert!(matches!(&cmds[..], [Cmd::Watch(Some(t))] if !t.running)); // db is exited
        app.update(key('G'));
        assert_eq!(app.sel[0], 2);
        app.update(key('j'));
        assert_eq!(app.sel[0], 2);
        app.update(key('g'));
        assert_eq!(app.sel[0], 0);
    }

    #[test]
    fn selection_follows_item_across_refresh() {
        let mut app = loaded();
        app.update(key('G')); // web
        assert_eq!(app.selected_container().unwrap().name, "web");
        app.update(Msg::Containers(Ok(vec![
            container("aaa", ContainerState::Running),
            container("db", ContainerState::Exited),
            container("cache", ContainerState::Running),
            container("web", ContainerState::Running),
        ])));
        assert_eq!(app.selected_container().unwrap().name, "web");
        assert_eq!(app.sel[0], 3);
    }

    #[test]
    fn tabs_switch_with_keys() {
        let mut app = loaded();
        app.update(key('2'));
        assert_eq!(app.tab, Tab::Images);
        app.update(code(KeyCode::Tab));
        assert_eq!(app.tab, Tab::Volumes);
        app.update(code(KeyCode::BackTab));
        assert_eq!(app.tab, Tab::Images);
        app.update(key('6'));
        assert_eq!(app.tab, Tab::System);
        let cmds = app.update(key('1'));
        assert_eq!(app.tab, Tab::Containers);
        assert!(matches!(&cmds[..], [Cmd::Watch(Some(_))]));
    }

    fn release(v: &str) -> hullr_update::Release {
        hullr_update::Release {
            version: hullr_update::Version::parse(v).unwrap(),
            tag: format!("v{v}"),
            url: String::new(),
            assets: vec![],
        }
    }

    #[test]
    fn system_tab_checks_for_updates_once() {
        let mut app = loaded();
        let cmds = app.update(key('6'));
        assert!(cmds.contains(&Cmd::CheckUpdate));
        assert_eq!(app.updates, hullr_update::Status::Checking);
        // `u` does nothing while the check runs, and leaving and coming back
        // does not check again.
        assert!(!app.update(key('u')).contains(&Cmd::CheckUpdate));
        app.update(Msg::UpdateChecked(Ok(None)));
        assert_eq!(app.updates, hullr_update::Status::UpToDate);
        app.update(key('1'));
        assert!(!app.update(key('6')).contains(&Cmd::CheckUpdate));
        // `u` checks again.
        assert!(app.update(key('u')).contains(&Cmd::CheckUpdate));
    }

    #[test]
    fn update_asks_then_installs() {
        let mut app = loaded();
        app.update(key('6'));
        app.update(Msg::UpdateChecked(Ok(Some(release("9.0.0")))));
        app.update(key('u'));
        assert!(matches!(&app.modal, Modal::Confirm { prompt, .. }
            if prompt.contains("to 9.0.0") && prompt.contains(hullr_update::service_note())));
        let cmds = app.update(key('y'));
        assert!(cmds.contains(&Cmd::InstallUpdate(release("9.0.0"))));
        assert!(matches!(&app.updates, hullr_update::Status::Installing(_)));
        assert!(matches!(&app.modal, Modal::Progress(_)));
        app.update(Msg::UpdateInstalled(Ok(hullr_update::Version(9, 0, 0))));
        assert_eq!(app.updates, hullr_update::Status::Installed(hullr_update::Version(9, 0, 0)));
        assert!(matches!(&app.modal, Modal::Progress(v) if v.done == Some(Ok("Updated to 9.0.0".into()))));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Success);
    }

    #[test]
    fn update_failures_are_shown() {
        let mut app = loaded();
        app.update(key('6'));
        app.update(Msg::UpdateChecked(Err("cannot reach GitHub".into())));
        assert_eq!(app.updates, hullr_update::Status::Failed("cannot reach GitHub".into()));
        app.update(Msg::UpdateInstalled(Err("permission denied".into())));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn leaving_containers_stops_watching() {
        let mut app = loaded();
        let cmds = app.update(key('2'));
        assert_eq!(cmds, vec![Cmd::Watch(None)]);
    }

    #[test]
    fn filter_narrows_and_esc_clears() {
        let mut app = loaded();
        app.update(key('/'));
        assert!(app.filter_edit);
        app.update(key('w'));
        app.update(key('e'));
        assert_eq!(app.visible_containers().len(), 1);
        app.update(code(KeyCode::Enter));
        assert!(!app.filter_edit);
        assert_eq!(app.selected_container().unwrap().name, "web");
        app.update(code(KeyCode::Esc));
        assert_eq!(app.visible_containers().len(), 3);
    }

    #[test]
    fn filter_esc_in_edit_mode_clears() {
        let mut app = loaded();
        app.update(key('/'));
        app.update(key('z'));
        assert_eq!(app.visible_containers().len(), 0);
        app.update(code(KeyCode::Esc));
        assert!(app.filter.is_empty() && !app.filter_edit);
        assert_eq!(app.visible_containers().len(), 3);
    }

    #[test]
    fn remove_needs_confirmation() {
        let mut app = loaded();
        app.update(key('G')); // running web
        let cmds = app.update(key('d'));
        assert!(!cmds.iter().any(|c| matches!(c, Cmd::RemoveContainer { .. })));
        assert!(matches!(&app.modal, Modal::Confirm { prompt, .. } if prompt.contains("Stop and remove")));
        let cmds = app.update(key('y'));
        assert!(cmds.iter().any(|c| matches!(c, Cmd::RemoveContainer { force: true, .. })));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn confirm_cancel() {
        let mut app = loaded();
        app.update(key('d'));
        let cmds = app.update(key('n'));
        assert!(cmds.iter().all(|c| !matches!(c, Cmd::RemoveContainer { .. })));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn start_stop_restart_emit_commands() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        assert!(app.update(key('s')).contains(&Cmd::Start(id.clone())));
        assert!(app.update(key('x')).contains(&Cmd::Stop(id.clone())));
        assert!(app.update(key('R')).contains(&Cmd::Restart(id)));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Info);
    }

    #[test]
    fn shell_requires_running() {
        let mut app = loaded();
        // "cache" sorts first and is running.
        assert_eq!(app.selected_container().unwrap().name, "cache");
        assert!(app.update(key('e')).iter().any(|c| matches!(c, Cmd::Shell(_))));
        app.update(key('j')); // db, exited
        let cmds = app.update(key('e'));
        assert!(!cmds.iter().any(|c| matches!(c, Cmd::Shell(_))));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn toggle_all_refreshes() {
        let mut app = loaded();
        let cmds = app.update(key('a'));
        assert!(!app.show_all);
        assert!(cmds.contains(&Cmd::Refresh { all: false }));
    }

    #[test]
    fn tick_refreshes_every_two_seconds_and_expires_status() {
        let mut app = App::new();
        app.set_status(Level::Info, "hi");
        let mut refreshes = 0;
        for i in 0..16 {
            let cmds = app.update(Msg::Tick { now: 100 + i });
            refreshes += cmds.iter().filter(|c| matches!(c, Cmd::Refresh { .. })).count();
        }
        assert_eq!(refreshes, 2);
        assert!(app.status.is_none());
        assert_eq!(app.now, 115);
    }

    #[test]
    fn engine_event_refreshes() {
        let mut app = App::new();
        assert_eq!(app.update(Msg::EngineEvent), vec![Cmd::Refresh { all: true }]);
    }

    #[test]
    fn logs_and_stats_only_for_watched() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Log { id: "other".into(), ts: 0, stderr: false, line: "x".into() });
        assert!(app.detail.logs.is_empty());
        app.update(Msg::Log { id: id.clone(), ts: 0, stderr: true, line: "\u{1b}[31mboom\u{1b}[0m".into() });
        assert_eq!(app.detail.logs[0], LogEntry { ts: 0, stderr: true, text: "boom".into() });
        app.update(Msg::Stats { id: id.clone(), stats: Stats { cpu_percent: 12.34, memory_bytes: 1000, ..Default::default() } });
        assert_eq!(app.detail.cpu_hist.back(), Some(&123));
        assert_eq!(app.detail.mem_hist.back(), Some(&1000));
        app.update(Msg::Stats { id: "other".into(), stats: Stats::default() });
        assert_eq!(app.detail.cpu_hist.len(), 1);
    }

    #[test]
    fn log_scroll_holds_position_when_scrolled() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        for i in 0..30 {
            app.update(Msg::Log { id: id.clone(), ts: 0, stderr: false, line: format!("l{i}") });
        }
        app.update(code(KeyCode::PageUp));
        assert_eq!(app.detail.log_scroll, 10);
        app.update(Msg::Log { id, ts: 0, stderr: false, line: "new".into() });
        assert_eq!(app.detail.log_scroll, 11);
        app.update(Msg::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)));
        assert_eq!(app.detail.log_scroll, 1);
    }

    #[test]
    fn fullscreen_logs_keys() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        for i in 0..50 {
            app.update(Msg::Log { id: id.clone(), ts: 0, stderr: false, line: format!("l{i}") });
        }
        app.update(key('l'));
        assert_eq!(app.modal, Modal::Detail);
        app.update(key('g'));
        assert_eq!(app.detail.log_scroll, 49);
        app.update(key('G'));
        assert_eq!(app.detail.log_scroll, 0);
        app.update(code(KeyCode::Esc));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn pull_prompt_to_progress_flow() {
        let mut app = loaded();
        app.update(key('2'));
        app.update(key('p'));
        assert!(matches!(app.modal, Modal::Input { kind: InputKind::Pull, .. }));
        for c in "alpine".chars() {
            app.update(key(c));
        }
        let cmds = app.update(code(KeyCode::Enter));
        assert!(cmds.contains(&Cmd::Pull("alpine".into())));
        assert!(matches!(app.modal, Modal::Progress(_)));
        app.update(Msg::Progress(Progress::Layer { id: "l1".into(), current: 5, total: 10, done: false }));
        app.update(Msg::Progress(Progress::Layer { id: "l1".into(), current: 10, total: 10, done: true }));
        app.update(Msg::Progress(Progress::Status { message: "done".into() }));
        if let Modal::Progress(v) = &app.modal {
            assert_eq!(v.layers.len(), 1);
            assert_eq!(v.overall(), Some((10, 10)));
            assert_eq!(v.lines.len(), 1);
        }
        let cmds = app.update(Msg::OpDone(Ok("Pulled alpine".into())));
        assert_eq!(app.modal, Modal::None);
        assert!(cmds.contains(&Cmd::Refresh { all: true }));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Success);
    }

    #[test]
    fn failed_op_keeps_popup_open() {
        let mut app = App::new();
        app.modal = Modal::Progress(ProgressView::new("Pulling x", true));
        app.update(Msg::OpDone(Err("registry error: nope".into())));
        assert!(matches!(&app.modal, Modal::Progress(v) if v.done == Some(Err("registry error: nope".into()))));
        app.update(code(KeyCode::Esc));
        assert_eq!(app.modal, Modal::None);
        assert_eq!(app.status.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn empty_input_rejected_and_run_line_parsed() {
        let mut app = App::new();
        app.update(key('r'));
        let cmds = app.update(code(KeyCode::Enter));
        assert!(cmds.is_empty());
        assert!(matches!(app.modal, Modal::Input { .. }));
        for c in "-p 8080:80 nginx".chars() {
            app.update(key(c));
        }
        let cmds = app.update(code(KeyCode::Enter));
        match &cmds[0] {
            Cmd::Run(s) => {
                assert_eq!(s.image, "nginx");
                assert_eq!(s.ports[0].container_port, 80);
            }
            c => panic!("unexpected {c:?}"),
        }
    }

    #[test]
    fn bad_run_line_stays_in_prompt() {
        let mut app = App::new();
        app.update(key('r'));
        for c in "-p bad nginx".chars() {
            app.update(key(c));
        }
        let cmds = app.update(code(KeyCode::Enter));
        assert!(cmds.is_empty());
        assert!(matches!(app.modal, Modal::Input { .. }));
        assert_eq!(app.status.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn input_editing_keys() {
        let mut app = App::new();
        app.update(key('2'));
        app.update(key('p'));
        for c in "foo bar".chars() {
            app.update(key(c));
        }
        app.update(Msg::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)));
        assert!(matches!(&app.modal, Modal::Input { buf, .. } if buf == "foo "));
        app.update(code(KeyCode::Backspace));
        assert!(matches!(&app.modal, Modal::Input { buf, .. } if buf == "foo"));
        app.update(Msg::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)));
        assert!(matches!(&app.modal, Modal::Input { buf, .. } if buf.is_empty()));
        app.update(code(KeyCode::Esc));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn image_remove_and_run_shortcut() {
        let mut app = App::new();
        app.update(Msg::Images(Ok(vec![image("docker.io/library/nginx:latest")])));
        app.update(key('2'));
        app.update(key('r'));
        assert!(matches!(&app.modal, Modal::Input { kind: InputKind::Run, buf, .. } if buf == "nginx:latest "));
        app.update(code(KeyCode::Esc));
        app.update(key('d'));
        let cmds = app.update(key('y'));
        assert!(cmds.contains(&Cmd::RemoveImage("docker.io/library/nginx:latest".into())));
    }

    #[test]
    fn prune_needs_confirmation() {
        let mut app = App::new();
        let cmds = app.update(key('P'));
        assert!(cmds.is_empty());
        let cmds = app.update(key('y'));
        assert!(cmds.contains(&Cmd::Prune { all_images: false, volumes: false }));
        app.update(key('A'));
        let cmds = app.update(key('y'));
        assert!(cmds.contains(&Cmd::Prune { all_images: true, volumes: true }));
    }

    #[test]
    fn volumes_create_and_delete() {
        let mut app = App::new();
        app.update(Msg::Volumes(Ok(vec![volume("data")])));
        app.update(key('3'));
        app.update(key('n'));
        for c in "cache".chars() {
            app.update(key(c));
        }
        assert!(app.update(code(KeyCode::Enter)).contains(&Cmd::CreateVolume("cache".into())));
        app.update(key('d'));
        assert!(app.update(key('y')).contains(&Cmd::RemoveVolume("data".into())));
    }

    #[test]
    fn compose_down_uses_remembered_dir() {
        let mut app = App::new();
        app.update(Msg::Compose(Ok(vec![ComposeStatus { project: "shop".into(), services: vec![] }])));
        app.update(Msg::ComposeDir { project: "shop".into(), dir: "/srv/shop".into() });
        app.update(key('4'));
        app.update(key('x'));
        let cmds = app.update(key('y'));
        assert!(cmds.contains(&Cmd::ComposeDown { project: "shop".into(), dir: "/srv/shop".into() }));
        assert!(matches!(app.modal, Modal::Progress(_)));
    }

    #[test]
    fn help_toggles_and_any_key_closes() {
        let mut app = App::new();
        app.update(key('?'));
        assert_eq!(app.modal, Modal::Help);
        app.update(key('x'));
        assert_eq!(app.modal, Modal::None);
    }

    #[test]
    fn quit_keys() {
        let mut app = App::new();
        assert_eq!(app.update(key('q')), vec![Cmd::Quit]);
        assert!(app.quit);
        let mut app = App::new();
        app.update(Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(app.quit);
    }

    #[test]
    fn q_in_prompt_types_instead_of_quitting() {
        let mut app = App::new();
        app.update(key('r'));
        app.update(key('q'));
        assert!(!app.quit);
        assert!(matches!(&app.modal, Modal::Input { buf, .. } if buf == "q"));
    }

    #[test]
    fn errors_populate_conn_error_and_clear() {
        let mut app = App::new();
        app.update(Msg::Containers(Err("engine unreachable".into())));
        assert_eq!(app.conn_error.as_deref(), Some("engine unreachable"));
        app.update(Msg::Containers(Ok(vec![])));
        assert!(app.conn_error.is_none() && app.loaded[0]);
    }

    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Msg {
        Msg::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })
    }

    #[test]
    fn detail_tabs_cycle_and_reset_scroll() {
        let mut app = loaded();
        assert_eq!(app.detail_tab, DetailTab::Logs);
        app.update(key(']'));
        assert_eq!(app.detail_tab, DetailTab::Stats);
        app.update(key('['));
        app.update(key('['));
        assert_eq!(app.detail_tab, DetailTab::Top);
        app.detail.scroll = 4;
        app.update(key(']'));
        assert_eq!((app.detail_tab, app.detail.scroll), (DetailTab::Logs, 0));
    }

    #[test]
    fn top_requested_only_on_top_tab_for_running() {
        let mut app = loaded(); // cache, running
        let id = app.selected_container().unwrap().id.clone();
        assert!(!app.update(key(']')).iter().any(|c| matches!(c, Cmd::Top(_))));
        app.update(key('['));
        let cmds = app.update(key('['));
        assert_eq!(app.detail_tab, DetailTab::Top);
        assert!(cmds.contains(&Cmd::Top(id)));
        // Refreshed every 2s while showing.
        let mut tops = 0;
        for i in 0..TICKS_PER_REFRESH {
            tops += app.update(Msg::Tick { now: i as i64 }).iter().filter(|c| matches!(c, Cmd::Top(_))).count();
        }
        assert_eq!(tops, 1);
        // Moving to the exited "db" re-watches but asks for no processes.
        let cmds = app.update(key('j'));
        assert!(!cmds.iter().any(|c| matches!(c, Cmd::Top(_))));
    }

    #[test]
    fn top_result_only_for_watched() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        app.update(Msg::Top { id: "other".into(), result: Ok(vec!["x".into()]) });
        assert!(app.detail.top.is_none());
        app.update(Msg::Top { id, result: Ok(vec!["PID".into()]) });
        assert_eq!(app.detail.top, Some(Ok(vec!["PID".into()])));
    }

    #[test]
    fn open_port_needs_a_published_port() {
        let mut app = loaded();
        assert!(app.update(key('o')).contains(&Cmd::OpenUrl("http://localhost:8080".into())));
        let mut c = container("bare", ContainerState::Running);
        c.spec.ports.clear();
        app.update(Msg::Containers(Ok(vec![c])));
        assert!(app.update(key('o')).is_empty());
        assert_eq!(app.status.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn wrap_timestamps_and_mouse_toggle() {
        let mut app = loaded();
        app.update(key('w'));
        app.update(key('t'));
        assert!(app.log_prefs.wrap && app.log_prefs.timestamps);
        assert_eq!(app.update(key('m')), vec![Cmd::SetMouse(false)]);
        assert!(!app.mouse);
        assert_eq!(app.update(key('m')), vec![Cmd::SetMouse(true)]);
    }

    #[test]
    fn fullscreen_search_and_scroll_keys() {
        let mut app = loaded();
        let id = app.selected_container().unwrap().id.clone();
        for t in ["warn one", "ok", "WARN two", "ok"] {
            app.update(Msg::Log { id: id.clone(), ts: 0, stderr: false, line: t.into() });
        }
        app.update(key('l'));
        app.update(key('/'));
        // While typing, letters go to the search, not to commands.
        for c in "warn".chars() {
            app.update(key(c));
        }
        assert!(app.log_prefs.search_edit && app.modal == Modal::Detail);
        app.update(code(KeyCode::Enter));
        assert_eq!(app.detail.log_scroll, 1);
        app.update(key('n'));
        assert_eq!(app.detail.log_scroll, 3);
        app.update(key('n'));
        assert_eq!(app.status.as_ref().unwrap().text, "No older match for 'warn'");
        app.update(key('N'));
        assert_eq!(app.detail.log_scroll, 1);
        app.update(key('j'));
        assert_eq!(app.detail.log_scroll, 0);
        app.update(key('g'));
        assert_eq!(app.detail.log_scroll, 3);
        app.update(key('q'));
        assert_eq!(app.modal, Modal::None);
        assert!(!app.quit);
    }

    #[test]
    fn text_tab_scroll_is_clamped_to_content() {
        let mut app = loaded();
        app.size = (120, 30);
        app.update(key(']'));
        app.update(key(']')); // Config: taller than the pane
        app.update(code(KeyCode::PageDown));
        assert_eq!(app.detail.scroll, LOG_PAGE);
        for _ in 0..20 {
            app.update(code(KeyCode::PageDown));
        }
        let max = crate::views::detail::max_scroll(&app);
        assert!(max > 0 && app.detail.scroll == max, "scroll {} max {max}", app.detail.scroll);
        app.update(code(KeyCode::PageUp));
        assert_eq!(app.detail.scroll, max - LOG_PAGE);
    }

    #[test]
    fn mouse_wheel_and_clicks() {
        let mut app = loaded();
        app.size = (120, 30);
        let id = app.selected_container().unwrap().id.clone();
        for i in 0..20 {
            app.update(Msg::Log { id: id.clone(), ts: 0, stderr: false, line: format!("l{i}") });
        }
        // Wide layout: list on the left 35%, detail on the right. Body starts at y=2.
        app.update(mouse(MouseEventKind::ScrollUp, 90, 15));
        assert_eq!(app.detail.log_scroll, WHEEL_ROWS);
        // Click the third row (y = 2 border + 1 header + 2).
        app.update(mouse(MouseEventKind::Down(MouseButton::Left), 10, 6));
        assert_eq!(app.selected_container().unwrap().name, "web");
        app.update(mouse(MouseEventKind::ScrollUp, 10, 10));
        assert_eq!(app.selected_container().unwrap().name, "db");
        // Click the "Stats" label in the detail tab strip (x = 42 + 2 + 6, y = 3).
        let cmds = app.update(mouse(MouseEventKind::Down(MouseButton::Left), 50, 3));
        assert_eq!(app.detail_tab, DetailTab::Stats);
        assert!(cmds.is_empty());
        // Mouse off: events are ignored.
        app.update(key('m'));
        app.update(mouse(MouseEventKind::ScrollDown, 10, 10));
        assert_eq!(app.selected_container().unwrap().name, "db");
    }

    #[test]
    fn resize_updates_size() {
        let mut app = App::new();
        app.update(Msg::Resize { w: 200, h: 50 });
        assert_eq!(app.size, (200, 50));
    }

    #[test]
    fn networks_tab_navigation_and_detail_keys() {
        let mut app = App::new();
        let mut a = network("alpha");
        a.records = (0..30)
            .map(|i| hullr_core::DnsRecord { name: format!("n{i}"), ip: "10.89.0.9".into(), ..Default::default() })
            .collect();
        app.update(Msg::Networks(Ok(vec![network("beta"), a])));
        app.update(key('5'));
        assert_eq!(app.tab, Tab::Networks);
        assert_eq!(app.selected_network().unwrap().name, "alpha");
        app.update(key('j'));
        assert_eq!(app.selected_network().unwrap().name, "beta");
        app.update(key('k'));
        app.update(key('l'));
        assert_eq!(app.modal, Modal::NetDetail);
        app.update(key(']'));
        assert_eq!(app.net_tab, NetTab::Dns);
        app.update(key('G'));
        assert!(app.net_scroll > 0);
        app.update(key('g'));
        assert_eq!(app.net_scroll, 0);
        app.update(key('['));
        assert_eq!(app.net_tab, NetTab::Leases);
        app.update(key('q'));
        assert_eq!(app.modal, Modal::None);
        app.update(key('6'));
        assert_eq!(app.tab, Tab::System);
    }

    #[test]
    fn enter_on_empty_networks_list_opens_nothing() {
        let mut app = App::new();
        app.update(key('5'));
        app.update(Msg::Key(KeyEvent::from(KeyCode::Enter)));
        assert_eq!(app.modal, Modal::None);
    }
}
