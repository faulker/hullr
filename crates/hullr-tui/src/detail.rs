//! State for the container detail pane: which tab is showing, live data for
//! the watched container (logs, stats, processes), and the pure log viewport
//! math (scrolling, wrapping, search). Nothing here draws or does I/O.

use std::collections::VecDeque;

pub const MAX_LOG_LINES: usize = 5000;
pub const MAX_HISTORY: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Logs,
    Stats,
    Config,
    Env,
    Network,
    Top,
}

impl DetailTab {
    pub const ALL: [DetailTab; 6] =
        [DetailTab::Logs, DetailTab::Stats, DetailTab::Config, DetailTab::Env, DetailTab::Network, DetailTab::Top];

    pub fn title(self) -> &'static str {
        match self {
            DetailTab::Logs => "Logs",
            DetailTab::Stats => "Stats",
            DetailTab::Config => "Config",
            DetailTab::Env => "Env",
            DetailTab::Network => "Network",
            DetailTab::Top => "Top",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// The tab `delta` steps away, wrapping around.
    pub fn step(self, delta: isize) -> DetailTab {
        let n = Self::ALL.len() as isize;
        Self::ALL[(self.index() as isize + delta).rem_euclid(n) as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Unix milliseconds.
    pub ts: i64,
    pub stderr: bool,
    pub text: String,
}

/// How logs are shown. Kept on the app so it survives switching containers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogPrefs {
    pub wrap: bool,
    pub timestamps: bool,
    /// Case-insensitive search term; empty means no search.
    pub search: String,
    /// The search term is being typed.
    pub search_edit: bool,
}

/// Live data for the selected container.
#[derive(Debug, Default)]
pub struct Detail {
    pub stats: Option<hullr_core::Stats>,
    pub cpu_hist: VecDeque<u64>,
    pub mem_hist: VecDeque<u64>,
    pub logs: VecDeque<LogEntry>,
    /// Log entries scrolled up from the bottom; 0 means following.
    pub log_scroll: usize,
    /// Columns panned right in the logs (ignored while wrapping).
    pub log_hscroll: usize,
    /// Rows scrolled down from the top in the other tabs.
    pub scroll: usize,
    /// Last `ps` output (lines) or why it failed.
    pub top: Option<Result<Vec<String>, String>>,
}

pub fn push_capped<T>(q: &mut VecDeque<T>, v: T, cap: usize) {
    q.push_back(v);
    while q.len() > cap {
        q.pop_front();
    }
}

impl Detail {
    /// Append a log line, keeping a scrolled viewport still.
    pub fn push_log(&mut self, e: LogEntry) {
        push_capped(&mut self.logs, e, MAX_LOG_LINES);
        if self.log_scroll > 0 {
            self.log_scroll = (self.log_scroll + 1).min(self.logs.len().saturating_sub(1));
        }
    }

    /// Scroll the active tab: positive moves toward older logs / further down
    /// the other tabs' content.
    pub fn scroll_by(&mut self, tab: DetailTab, delta: isize) {
        if tab == DetailTab::Logs {
            let max = self.logs.len().saturating_sub(1) as isize;
            self.log_scroll = (self.log_scroll as isize + delta).clamp(0, max) as usize;
        } else {
            // Upper bound is applied at draw time, where the content height is known.
            self.scroll = (self.scroll as isize - delta).max(0) as usize;
        }
    }

    /// Pan the logs `delta` columns (positive is right), clamped to `0..=max`.
    pub fn pan_by(&mut self, delta: isize, max: usize) {
        self.log_hscroll = (self.log_hscroll as isize + delta).clamp(0, max as isize) as usize;
    }

    /// Jump to the oldest (`top`) or newest end of the active tab.
    pub fn scroll_to(&mut self, tab: DetailTab, top: bool) {
        match (tab, top) {
            (DetailTab::Logs, true) => self.log_scroll = self.logs.len().saturating_sub(1),
            (DetailTab::Logs, false) => self.log_scroll = 0,
            (_, true) => self.scroll = 0,
            (_, false) => self.scroll = usize::MAX / 2,
        }
    }

    /// Move to the next match of `term`: `older` searches up from the line at
    /// the bottom of the viewport, otherwise down. `inclusive` also accepts
    /// the bottom line itself. Returns false when there is no further match.
    pub fn find(&mut self, term: &str, older: bool, inclusive: bool) -> bool {
        if term.is_empty() || self.logs.is_empty() {
            return false;
        }
        let len = self.logs.len();
        let anchor = len - 1 - self.log_scroll.min(len - 1);
        let hit = |i: &usize| contains_ci(&self.logs[*i].text, term);
        let found = if older {
            let end = if inclusive { anchor + 1 } else { anchor };
            (0..end).rev().find(hit)
        } else {
            let start = if inclusive { anchor } else { anchor + 1 };
            (start..len).find(hit)
        };
        match found {
            Some(i) => {
                self.log_scroll = len - 1 - i;
                true
            }
            None => false,
        }
    }
}

/// ASCII case-insensitive substring test (byte offsets stay valid).
pub fn contains_ci(hay: &str, needle: &str) -> bool {
    !needle.is_empty() && hay.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

/// Byte ranges of every ASCII case-insensitive match of `needle` in `hay`.
pub fn match_ranges(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return vec![];
    }
    let (h, n) = (hay.to_ascii_lowercase(), needle.to_ascii_lowercase());
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = h[from..].find(&n) {
        let s = from + i;
        out.push((s, s + n.len()));
        from = s + n.len();
    }
    out
}

/// `2023-11-14 22:13:20 ` for a unix-milliseconds timestamp.
pub fn ts_prefix(ms: i64) -> String {
    let s = ms.div_euclid(1000);
    format!("{}:{:02} ", crate::format::fmt_datetime(s), s.rem_euclid(60))
}

/// Split `s` into rows of at most `width` characters (at least one row).
fn chunk(s: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() || width == 0 {
        return vec![String::new()];
    }
    chars.chunks(width).map(|c| c.iter().collect()).collect()
}

/// A log entry as displayed, with its timestamp prefix when enabled.
fn display_text(e: &LogEntry, prefs: &LogPrefs) -> String {
    if prefs.timestamps { format!("{}{}", ts_prefix(e.ts), e.text) } else { e.text.clone() }
}

/// Width in characters of the longest log entry as displayed.
pub fn widest_log(logs: &VecDeque<LogEntry>, prefs: &LogPrefs) -> usize {
    let prefix = if prefs.timestamps { logs.front().map_or(0, |e| ts_prefix(e.ts).chars().count()) } else { 0 };
    logs.iter().map(|e| e.text.chars().count()).max().unwrap_or(0) + prefix
}

/// The rows to show in a log viewport `height` x `width`, bottom-anchored at
/// the entry `scroll` lines up from the newest. With `wrap`, long entries
/// take several rows; otherwise they start `hscroll` columns in and are cut
/// with an ellipsis.
pub fn log_rows<'a>(
    logs: &'a VecDeque<LogEntry>,
    prefs: &LogPrefs,
    scroll: usize,
    hscroll: usize,
    height: usize,
    width: usize,
) -> Vec<(&'a LogEntry, String)> {
    let mut rows: VecDeque<(&LogEntry, String)> = VecDeque::new();
    if height == 0 {
        return vec![];
    }
    let end = logs.len().saturating_sub(scroll);
    for e in logs.range(..end).rev() {
        let text = display_text(e, prefs);
        let parts = if prefs.wrap {
            chunk(&text, width)
        } else {
            let panned: String = text.chars().skip(hscroll).collect();
            vec![crate::format::truncate(&panned, width)]
        };
        for p in parts.into_iter().rev() {
            rows.push_front((e, p));
            if rows.len() == height {
                return rows.into();
            }
        }
    }
    rows.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logs(n: usize) -> VecDeque<LogEntry> {
        (0..n).map(|i| LogEntry { ts: 0, stderr: false, text: format!("line {i}") }).collect()
    }

    fn texts(rows: &[(&LogEntry, String)]) -> Vec<String> {
        rows.iter().map(|(_, s)| s.clone()).collect()
    }

    #[test]
    fn tabs_cycle_both_ways() {
        assert_eq!(DetailTab::Logs.step(1), DetailTab::Stats);
        assert_eq!(DetailTab::Logs.step(-1), DetailTab::Top);
        assert_eq!(DetailTab::Top.step(1), DetailTab::Logs);
    }

    #[test]
    fn viewport_is_bottom_anchored_and_scrolls() {
        let l = logs(10);
        let p = LogPrefs::default();
        assert_eq!(texts(&log_rows(&l, &p, 0, 0, 3, 80)), ["line 7", "line 8", "line 9"]);
        assert_eq!(texts(&log_rows(&l, &p, 2, 0, 3, 80)), ["line 5", "line 6", "line 7"]);
        assert_eq!(texts(&log_rows(&l, &p, 9, 0, 3, 80)), ["line 0"]);
        assert!(log_rows(&l, &p, 0, 0, 0, 80).is_empty());
    }

    #[test]
    fn wrap_splits_long_lines_and_truncate_cuts_them() {
        let mut l = logs(1);
        l.push_back(LogEntry { ts: 0, stderr: false, text: "abcdefghij".into() });
        let mut p = LogPrefs::default();
        assert_eq!(texts(&log_rows(&l, &p, 0, 0, 5, 4)), ["lin\u{2026}", "abc\u{2026}"]);
        p.wrap = true;
        assert_eq!(texts(&log_rows(&l, &p, 0, 0, 5, 4)), ["line", " 0", "abcd", "efgh", "ij"]);
        // Too tall: the top of the oldest visible entry is dropped.
        assert_eq!(texts(&log_rows(&l, &p, 0, 0, 3, 4)), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn hscroll_pans_unwrapped_lines_only() {
        let l: VecDeque<_> = [LogEntry { ts: 0, stderr: false, text: "abcdefghij".into() }].into();
        let mut p = LogPrefs::default();
        assert_eq!(texts(&log_rows(&l, &p, 0, 6, 1, 80)), ["ghij"]);
        assert_eq!(texts(&log_rows(&l, &p, 0, 3, 1, 4)), ["def\u{2026}"]);
        p.wrap = true;
        assert_eq!(texts(&log_rows(&l, &p, 0, 6, 3, 4)), ["abcd", "efgh", "ij"]);
        assert_eq!(widest_log(&l, &LogPrefs::default()), 10);
    }

    #[test]
    fn pan_clamps_to_range() {
        let mut d = Detail::default();
        d.pan_by(20, 12);
        assert_eq!(d.log_hscroll, 12);
        d.pan_by(-50, 12);
        assert_eq!(d.log_hscroll, 0);
    }

    #[test]
    fn timestamps_prefix_lines() {
        let l: VecDeque<_> = [LogEntry { ts: 1_700_000_000_123, stderr: false, text: "hi".into() }].into();
        let p = LogPrefs { timestamps: true, ..Default::default() };
        assert_eq!(texts(&log_rows(&l, &p, 0, 0, 1, 80)), ["2023-11-14 22:13:20 hi"]);
    }

    #[test]
    fn scroll_clamps_and_holds_on_new_lines() {
        let mut d = Detail { logs: logs(5), ..Default::default() };
        d.scroll_by(DetailTab::Logs, 100);
        assert_eq!(d.log_scroll, 4);
        d.scroll_by(DetailTab::Logs, -1);
        d.push_log(LogEntry { ts: 0, stderr: false, text: "new".into() });
        assert_eq!(d.log_scroll, 4);
        d.scroll_to(DetailTab::Logs, false);
        assert_eq!(d.log_scroll, 0);
        d.scroll_by(DetailTab::Config, -3);
        assert_eq!(d.scroll, 3);
        d.scroll_by(DetailTab::Config, 10);
        assert_eq!(d.scroll, 0);
    }

    #[test]
    fn search_moves_between_matches() {
        let mut d = Detail::default();
        for t in ["ERROR a", "ok", "error b", "ok", "ok"] {
            d.push_log(LogEntry { ts: 0, stderr: false, text: t.into() });
        }
        assert!(d.find("error", true, true));
        assert_eq!(d.log_scroll, 2); // "error b"
        assert!(d.find("error", true, false));
        assert_eq!(d.log_scroll, 4); // "ERROR a"
        assert!(!d.find("error", true, false));
        assert!(d.find("error", false, false));
        assert_eq!(d.log_scroll, 2);
        assert!(!d.find("missing", true, true));
    }

    #[test]
    fn match_ranges_are_case_insensitive() {
        assert_eq!(match_ranges("Err err ERR", "err"), vec![(0, 3), (4, 7), (8, 11)]);
        assert!(match_ranges("abc", "").is_empty());
        assert!(contains_ci("Hello", "hELLO"));
    }
}
