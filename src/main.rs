//! cure: Pretty Cure-inspired TUI for purifying git worktrees and RAM-bloating dev processes.

mod canvas;
mod fmt;
mod kirakira;
mod proc;
mod shader;
mod ui;
mod worktree;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, style, terminal};

use canvas::Canvas;
use fmt::*;
use proc::{banish_process, sort_procs, MemInfo, ProcInfo, ProcSeverity, ProcSort, ProcTracker};
use shader::PurityBrooch;
use ui::{compute_wt_scroll, render_ui, Modal, ProcFilter, PurifyProgress, Tab, UiState};
use worktree::{
    now_epoch, polish_caches, purify_worktree, scan_worktrees, sort_worktrees, spawn_disk_scanner,
    toggle_lock_worktree, CacheDir, FilterMode, SizeUpdate, SortMode, Tier, WorktreeInfo,
};

const PROC_REFRESH_SECS: f32 = 2.0;
const BURST_SECS: f32 = 1.9;
const STALE_PRESETS: &[Option<u64>] = &[Some(3), Some(7), Some(14), Some(30), None];

struct Opts {
    roots: Vec<PathBuf>,
    scan_all: bool,
    dry_run: bool,
    status_only: bool,
    stale_days: Option<u64>,
    fps: f32,
}

fn parse_args() -> Opts {
    let mut o = Opts {
        roots: Vec::new(),
        scan_all: false,
        dry_run: false,
        status_only: false,
        stale_days: Some(7),
        fps: 24.0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-a" | "--all" => o.scan_all = true,
            "-n" | "--dry-run" => o.dry_run = true,
            "--status" => o.status_only = true,
            "--stale-days" => {
                if let Some(v) = it.next().and_then(|s| s.parse::<u64>().ok()) {
                    o.stale_days = if v == 0 { None } else { Some(v) };
                }
            }
            "--fps" => {
                if let Some(v) = it.next().and_then(|s| s.parse::<f32>().ok()) {
                    o.fps = v.clamp(5.0, 60.0);
                }
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other if !other.starts_with('-') => o.roots.push(PathBuf::from(other)),
            other => {
                eprintln!("cure: unknown option '{other}' (try --help)");
                std::process::exit(2);
            }
        }
    }
    o
}

fn print_help() {
    println!("\u{2726} cure \u{2661} Pretty Worktree & RAM Purification TUI\n");
    println!("USAGE:");
    println!("  cure [OPTIONS] [PATHS...]\n");
    println!("OPTIONS:");
    println!("  -a, --all            Scan sibling/all git repos in parent directory");
    println!("      --stale-days N   Mark untouched unmerged worktrees stale after N days (default 7, 0=off)");
    println!("  -n, --dry-run        Simulate purify/polish/banish without deleting or killing");
    println!("      --status         Print a one-shot summary to stdout and exit");
    println!("      --fps N          Animation frame rate (default 24)");
    println!("  -h, --help           Show this help message\n");
    println!("KEYS:");
    println!("  Space                Mark/unmark row & advance cursor");
    println!("  m / M / u            Mark all Safe / Mark all Stale / Clear marks");
    println!("  p / Enter            Purify marked items (or current row)");
    println!("  P                    Starlight Sweep menu (1: Safe+Ghost, 2: +Stale)");
    println!("  t                    Cycle stale age threshold (3d / 7d / 14d / 30d / off)");
    println!("  l                    Pin/Keep worktree (git worktree lock)");
    println!("  c / w                Polish heavy caches / Jump worktree <-> attached proc");
    println!("  Tab / 1 / 2          Switch Worktrees <-> Dev Processes");
    println!("  f / s / /            Filter / Sort / Live search");
    println!("  a / r / e / ?        Toggle all-repos / Rescan / Sparkle encore / Help");
}

enum PurifyEvent {
    Starting {
        current: String,
    },
    ItemDone {
        label: String,
        removed_wt: Option<PathBuf>,
        polished_wt: Option<PathBuf>,
        freed_disk: u64,
        freed_ram: u64,
        err: Option<String>,
    },
    Finished {
        ok_count: usize,
        err_count: usize,
        first_err: Option<String>,
        banner: String,
        quip: String,
        rescan_after: bool,
    },
}

struct App {
    roots: Vec<PathBuf>,
    scan_all: bool,
    dry_run: bool,
    stale_days: Option<u64>,

    tab: Tab,
    worktrees: Vec<WorktreeInfo>,
    visible_wt: Vec<usize>,
    wt_sel: usize,
    wt_scroll: usize,
    wt_filter: FilterMode,
    wt_sort: SortMode,
    marked_wt: HashSet<PathBuf>,

    tracker: ProcTracker,
    procs: Vec<ProcInfo>,
    visible_procs: Vec<usize>,
    proc_sel: usize,
    proc_scroll: usize,
    proc_filter: ProcFilter,
    proc_sort: ProcSort,
    marked_procs: HashSet<u32>,
    mem: MemInfo,

    /// Cached disk usage so background rescans don't re-walk unchanged worktrees needlessly.
    disk_cache: HashMap<PathBuf, (u64, Vec<CacheDir>)>,
    scan_rx: Option<Receiver<Vec<WorktreeInfo>>>,
    size_rx: Option<Receiver<SizeUpdate>>,
    purify_rx: Option<Receiver<PurifyEvent>>,
    scanning_repos: bool,
    disk_pending: usize,
    last_proc_refresh: Instant,

    search: String,
    search_active: bool,
    modal: Option<Modal>,

    purity: f32,
    anim_t: f32,
    burst: f32,
    burst_banner: Option<String>,
    quip: String,
    quip_is_err: bool,
    quip_custom_until: f32,
    freed_disk: u64,
    freed_ram: u64,
    now_epoch: i64,
}

impl App {
    fn new(opts: &Opts) -> Self {
        let mut app = App {
            roots: opts.roots.clone(),
            scan_all: opts.scan_all,
            dry_run: opts.dry_run,
            stale_days: opts.stale_days,
            tab: Tab::Worktrees,
            worktrees: Vec::new(),
            visible_wt: Vec::new(),
            wt_sel: 0,
            wt_scroll: 0,
            wt_filter: FilterMode::All,
            wt_sort: SortMode::Triage,
            marked_wt: HashSet::new(),
            tracker: ProcTracker::new(),
            procs: Vec::new(),
            visible_procs: Vec::new(),
            proc_sel: 0,
            proc_scroll: 0,
            proc_filter: ProcFilter::DevOnly,
            proc_sort: ProcSort::Ram,
            marked_procs: HashSet::new(),
            mem: MemInfo::default(),
            disk_cache: HashMap::new(),
            scan_rx: None,
            size_rx: None,
            purify_rx: None,
            scanning_repos: false,
            disk_pending: 0,
            last_proc_refresh: Instant::now() - Duration::from_secs(10),
            search: String::new(),
            search_active: false,
            modal: None,
            purity: 1.0,
            anim_t: 0.0,
            burst: 0.0,
            burst_banner: None,
            quip: "\u{2726} Discovering repositories & worktrees...".into(),
            quip_is_err: false,
            quip_custom_until: 0.0,
            freed_disk: 0,
            freed_ram: 0,
            now_epoch: now_epoch(),
        };
        // Sample /proc immediately (fast ~5ms) and kick off parallel git scan in background!
        app.refresh_procs();
        app.start_worktree_scan(false);
        app
    }

    fn start_worktree_scan(&mut self, clear_disk_cache: bool) {
        if clear_disk_cache {
            self.disk_cache.clear();
        }
        let roots = self.roots.clone();
        let scan_all = self.scan_all;
        let stale_days = self.stale_days;
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        self.scanning_repos = true;
        std::thread::spawn(move || {
            let wts = scan_worktrees(&roots, scan_all, stale_days);
            let _ = tx.send(wts);
        });
    }

    fn poll_worktree_scan(&mut self) {
        let finished = if let Some(rx) = &self.scan_rx {
            rx.try_recv().ok()
        } else {
            None
        };
        let Some(mut wts) = finished else {
            return;
        };
        self.scan_rx = None;
        self.scanning_repos = false;
        self.now_epoch = now_epoch();

        // Reuse cached disk measurements for worktrees we already sized.
        let mut to_measure = Vec::new();
        let all_roots: Vec<PathBuf> = wts.iter().map(|w| w.path.clone()).collect();
        for wt in &mut wts {
            if wt.exists && !wt.is_bare {
                if let Some((bytes, caches)) = self.disk_cache.get(&wt.path) {
                    wt.total_bytes = Some(*bytes);
                    wt.caches = caches.clone();
                } else {
                    to_measure.push(wt.path.clone());
                }
            }
        }

        // Drop marks for paths that no longer exist.
        let live_paths: HashSet<PathBuf> = wts.iter().map(|w| w.path.clone()).collect();
        self.marked_wt.retain(|p| live_paths.contains(p));

        self.worktrees = wts;
        self.disk_pending = to_measure.len();
        if !to_measure.is_empty() {
            let (tx, rx) = mpsc::channel();
            self.size_rx = Some(rx);
            spawn_disk_scanner(to_measure, all_roots, tx);
        } else {
            self.size_rx = None;
        }
        self.refresh_procs();
    }

    fn refresh_procs(&mut self) {
        self.now_epoch = now_epoch();
        let (mem, procs) = self
            .tracker
            .sample(&mut self.worktrees, self.proc_filter.include_other_heavy());
        self.mem = mem;
        self.procs = procs;
        let live_pids: HashSet<u32> = self.procs.iter().map(|p| p.pid).collect();
        self.marked_procs.retain(|pid| live_pids.contains(pid));
        self.last_proc_refresh = Instant::now();
        self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
        self.rebuild_views();
        if self.anim_t >= self.quip_custom_until && self.purify_rx.is_none() {
            self.quip = self.auto_quip();
            self.quip_is_err = false;
        }
    }

    fn poll_disk_updates(&mut self) {
        let mut changed = false;
        if let Some(rx) = &self.size_rx {
            while let Ok(upd) = rx.try_recv() {
                self.disk_pending = self.disk_pending.saturating_sub(1);
                self.disk_cache
                    .insert(upd.path.clone(), (upd.total_bytes, upd.caches.clone()));
                if let Some(wt) = self.worktrees.iter_mut().find(|w| w.path == upd.path) {
                    wt.total_bytes = Some(upd.total_bytes);
                    wt.caches = upd.caches;
                    changed = true;
                }
            }
        }
        if self.disk_pending == 0 {
            self.size_rx = None;
        }
        if changed {
            self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
            self.rebuild_views();
        }
    }

    fn poll_purify_events(&mut self) {
        let mut events = Vec::new();
        if let Some(rx) = &self.purify_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return;
        }
        let mut finished = false;
        let mut trigger_rescan = false;
        for ev in events {
            match ev {
                PurifyEvent::Starting { current } => {
                    if let Some(Modal::Purifying(prog)) = &mut self.modal {
                        prog.current = current;
                    }
                }
                PurifyEvent::ItemDone {
                    label,
                    removed_wt,
                    polished_wt,
                    freed_disk,
                    freed_ram,
                    err,
                } => {
                    self.freed_disk += freed_disk;
                    self.freed_ram += freed_ram;
                    if let Some(Modal::Purifying(prog)) = &mut self.modal {
                        prog.done += 1;
                        prog.freed_disk += freed_disk;
                        prog.freed_ram += freed_ram;
                        if err.is_none() {
                            prog.completed.push(label);
                        }
                    }
                    if !self.dry_run {
                        if let Some(path) = removed_wt {
                            self.worktrees.retain(|w| w.path != path);
                            self.marked_wt.remove(&path);
                            self.disk_cache.remove(&path);
                            self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
                            self.rebuild_views();
                        }
                        if let Some(path) = polished_wt {
                            self.disk_cache.remove(&path);
                            if let Some(wt) = self.worktrees.iter_mut().find(|w| w.path == path) {
                                wt.caches.clear();
                                if let Some(tb) = wt.total_bytes {
                                    wt.total_bytes = Some(tb.saturating_sub(freed_disk));
                                }
                            }
                            self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
                            self.rebuild_views();
                        }
                    }
                }
                PurifyEvent::Finished {
                    ok_count,
                    err_count,
                    first_err,
                    banner,
                    quip,
                    rescan_after,
                } => {
                    finished = true;
                    trigger_rescan = rescan_after;
                    self.modal = None;
                    if ok_count > 0 {
                        self.trigger_burst(banner);
                    }
                    if err_count > 0 {
                        let msg = match first_err {
                            Some(e) => format!("\u{2727} {ok_count} purified, {err_count} failed: {e}"),
                            None => format!("\u{2727} {ok_count} purified, {err_count} failed"),
                        };
                        self.say(msg, true, 6.0);
                    } else {
                        self.say(quip, false, 5.0);
                    }
                }
            }
        }
        if finished {
            self.purify_rx = None;
            self.marked_wt.clear();
            self.marked_procs.clear();
            if trigger_rescan && !self.dry_run {
                self.refresh_procs();
                self.start_worktree_scan(false);
            }
        }
    }

    fn reclassify_stale_tiers(&mut self) {
        self.now_epoch = now_epoch();
        for wt in &mut self.worktrees {
            wt.recompute_tier(self.now_epoch, self.stale_days);
        }
        self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
        self.rebuild_views();
    }

    fn rebuild_views(&mut self) {
        let prev_wt_path = self
            .visible_wt
            .get(self.wt_sel)
            .and_then(|&i| self.worktrees.get(i))
            .map(|w| w.path.clone());
        let prev_pid = self
            .visible_procs
            .get(self.proc_sel)
            .and_then(|&i| self.procs.get(i))
            .map(|p| p.pid);

        sort_worktrees(&mut self.worktrees, self.wt_sort);
        sort_procs(&mut self.procs, self.proc_sort);

        let q = self.search.trim().to_ascii_lowercase();

        self.visible_wt = self
            .worktrees
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                if !self.wt_filter.matches(w) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                w.repo_name.to_ascii_lowercase().contains(&q)
                    || w.display_branch().to_ascii_lowercase().contains(&q)
                    || w.path.to_string_lossy().to_ascii_lowercase().contains(&q)
                    || w.reason_summary().to_ascii_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();

        self.visible_procs = self
            .procs
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                if !self.proc_filter.matches(p) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                p.name.to_ascii_lowercase().contains(&q)
                    || p.cmdline.to_ascii_lowercase().contains(&q)
                    || p.cwd
                        .as_ref()
                        .map(|c| c.to_string_lossy().to_ascii_lowercase().contains(&q))
                        .unwrap_or(false)
                    || p.linked_label
                        .as_ref()
                        .map(|l| l.to_ascii_lowercase().contains(&q))
                        .unwrap_or(false)
            })
            .map(|(i, _)| i)
            .collect();

        if let Some(p) = prev_wt_path {
            if let Some(pos) = self
                .visible_wt
                .iter()
                .position(|&i| self.worktrees[i].path == p)
            {
                self.wt_sel = pos;
            }
        }
        if self.visible_wt.is_empty() {
            self.wt_sel = 0;
        } else {
            self.wt_sel = self.wt_sel.min(self.visible_wt.len() - 1);
        }

        if let Some(pid) = prev_pid {
            if let Some(pos) = self
                .visible_procs
                .iter()
                .position(|&i| self.procs[i].pid == pid)
            {
                self.proc_sel = pos;
            }
        }
        if self.visible_procs.is_empty() {
            self.proc_sel = 0;
        } else {
            self.proc_sel = self.proc_sel.min(self.visible_procs.len() - 1);
        }
    }

    fn auto_quip(&self) -> String {
        if self.scanning_repos && self.worktrees.is_empty() {
            return "\u{2726} Scanning repositories in parallel...".into();
        }
        let orphans: Vec<&ProcInfo> = self
            .procs
            .iter()
            .filter(|p| p.severity == ProcSeverity::Orphan)
            .collect();
        if !orphans.is_empty() {
            let ram: u64 = orphans.iter().map(|p| p.rss_bytes).sum();
            return format!(
                "\u{2715} {} orphan dev proc(s) haunting stale/deleted dirs ({} RAM) — press [Tab] then [B] to banish!",
                orphans.len(),
                fmt_bytes(ram)
            );
        }
        let ready = self
            .worktrees
            .iter()
            .filter(|w| matches!(w.tier, Tier::Ghost | Tier::Safe))
            .count();
        let stale = self.worktrees.iter().filter(|w| w.tier == Tier::Stale).count();
        if ready > 0 || stale > 0 {
            let days = self.stale_days.unwrap_or(7);
            return match (ready, stale) {
                (r, s) if r > 0 && s > 0 => format!(
                    "\u{2726} {r} ready & {s} stale ({days}d+) worktrees! Press [P] for quick Starlight Sweep or [Space] to pick~"
                ),
                (r, 0) => format!(
                    "\u{2726} {r} safe/ghost worktree(s) ready to purify! Press [P] to sweep or [p] on one~ \u{2661}"
                ),
                (_, s) => format!(
                    "\u{2606} {s} worktree(s) untouched for {days}d+ — press [P] to sweep them or [l] to keep favorites!"
                ),
            };
        }
        let bloated: Vec<&ProcInfo> = self
            .procs
            .iter()
            .filter(|p| p.severity == ProcSeverity::Bloated)
            .collect();
        if let Some(top) = bloated.first() {
            return format!(
                "\u{25c6} {} (PID {}) is using {} RAM! Press [Tab] to inspect.",
                top.name,
                top.pid,
                fmt_bytes(top.rss_bytes)
            );
        }
        "\u{2726} Everything is sparkling pure! Ready for your next magical coding session~ \u{2661}".into()
    }

    fn say(&mut self, msg: impl Into<String>, is_err: bool, secs: f32) {
        self.quip = msg.into();
        self.quip_is_err = is_err;
        self.quip_custom_until = self.anim_t + secs;
    }

    fn trigger_burst(&mut self, banner: impl Into<String>) {
        self.burst = 1.0;
        self.burst_banner = Some(banner.into());
    }

    fn update(&mut self, dt: f32) {
        self.anim_t += dt;
        if self.burst > 0.0 {
            self.burst = (self.burst - dt / BURST_SECS).max(0.0);
            if self.burst <= 0.0 {
                self.burst_banner = None;
            }
        }
        self.poll_worktree_scan();
        self.poll_disk_updates();
        self.poll_purify_events();
        if self.purify_rx.is_none() && self.last_proc_refresh.elapsed().as_secs_f32() >= PROC_REFRESH_SECS {
            self.refresh_procs();
        }
    }

    fn ensure_proc_scroll(&mut self, list_rows: usize) {
        let h = list_rows.max(1);
        if self.proc_sel < self.proc_scroll {
            self.proc_scroll = self.proc_sel;
        } else if self.proc_sel >= self.proc_scroll + h {
            self.proc_scroll = self.proc_sel + 1 - h;
        }
    }

    fn move_sel(&mut self, delta: isize) {
        match self.tab {
            Tab::Worktrees => {
                if !self.visible_wt.is_empty() {
                    let max = self.visible_wt.len() as isize - 1;
                    self.wt_sel = (self.wt_sel as isize + delta).clamp(0, max) as usize;
                }
            }
            Tab::Processes => {
                if !self.visible_procs.is_empty() {
                    let max = self.visible_procs.len() as isize - 1;
                    self.proc_sel = (self.proc_sel as isize + delta).clamp(0, max) as usize;
                }
            }
        }
    }

    fn handle_key(&mut self, code: KeyCode, mods: KeyModifiers, list_rows: usize) -> bool {
        if mods.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            return true;
        }

        // Ignore input while background purification is actively running.
        if matches!(self.modal, Some(Modal::Purifying(_))) {
            return false;
        }

        if self.modal.is_some() {
            self.handle_modal_key(code);
            return false;
        }

        if self.search_active {
            match code {
                KeyCode::Esc => {
                    self.search.clear();
                    self.search_active = false;
                    self.rebuild_views();
                }
                KeyCode::Enter => {
                    self.search_active = false;
                }
                KeyCode::Backspace => {
                    self.search.pop();
                    self.rebuild_views();
                }
                KeyCode::Char(ch) if !mods.contains(KeyModifiers::CONTROL) => {
                    self.search.push(ch);
                    self.rebuild_views();
                }
                _ => {}
            }
            return false;
        }

        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.rebuild_views();
                } else if !self.marked_wt.is_empty() || !self.marked_procs.is_empty() {
                    self.marked_wt.clear();
                    self.marked_procs.clear();
                    self.say("\u{2726} Cleared all marks.", false, 2.0);
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.tab = match self.tab {
                    Tab::Worktrees => Tab::Processes,
                    Tab::Processes => Tab::Worktrees,
                };
            }
            KeyCode::Char('1') => self.tab = Tab::Worktrees,
            KeyCode::Char('2') => self.tab = Tab::Processes,
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-(list_rows.max(4) as isize / 2)),
            KeyCode::PageDown => self.move_sel(list_rows.max(4) as isize / 2),
            KeyCode::Char('g') | KeyCode::Home => self.move_sel(-100_000),
            KeyCode::Char('G') | KeyCode::End => self.move_sel(100_000),
            KeyCode::Char(' ') => self.toggle_mark_current(),
            KeyCode::Char('u') => {
                self.marked_wt.clear();
                self.marked_procs.clear();
                self.say("\u{2726} Cleared all marks.", false, 2.0);
            }
            KeyCode::Char('m') if self.tab == Tab::Worktrees => self.mark_group(false),
            KeyCode::Char('M') if self.tab == Tab::Worktrees => self.mark_group(true),
            KeyCode::Char('t') if self.tab == Tab::Worktrees => self.cycle_stale_days(),
            KeyCode::Char('l') if self.tab == Tab::Worktrees => self.toggle_keep_selected(),
            KeyCode::Char('/') => {
                self.search_active = true;
            }
            KeyCode::Char('f') => match self.tab {
                Tab::Worktrees => {
                    self.wt_filter = self.wt_filter.next();
                    self.rebuild_views();
                    self.say(format!("\u{2726} Filter: {}", self.wt_filter.label()), false, 2.5);
                }
                Tab::Processes => {
                    self.proc_filter = self.proc_filter.next();
                    self.refresh_procs();
                    self.say(format!("\u{2726} Process filter: {}", self.proc_filter.label()), false, 2.5);
                }
            },
            KeyCode::Char('s') => match self.tab {
                Tab::Worktrees => {
                    self.wt_sort = self.wt_sort.next();
                    self.rebuild_views();
                    self.say(format!("\u{2726} Sort: {}", self.wt_sort.label()), false, 2.5);
                }
                Tab::Processes => {
                    self.proc_sort = self.proc_sort.next();
                    self.rebuild_views();
                    self.say(format!("\u{2726} Sort processes by {}", self.proc_sort.label()), false, 2.5);
                }
            },
            KeyCode::Char('a') => {
                self.scan_all = !self.scan_all;
                self.start_worktree_scan(false);
                self.say(
                    if self.scan_all {
                        "\u{2726} Scanning all sibling git repositories in parallel..."
                    } else {
                        "\u{2726} Focused back on target repository..."
                    },
                    false,
                    3.0,
                );
            }
            KeyCode::Char('r') => {
                self.start_worktree_scan(true);
                self.refresh_procs();
                self.say("\u{2726} Rescanning worktrees, disk sizes, and processes...", false, 2.5);
            }
            KeyCode::Char('e') => {
                self.trigger_burst("PRISM SPARKLE ENCORE!");
                self.say("\u{2726} Cure Brooch shining at full power! \u{2661}", false, 3.0);
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help);
            }
            KeyCode::Char('w') => self.jump_cross_link(),
            KeyCode::Char('p') | KeyCode::Enter => match self.tab {
                Tab::Worktrees => self.open_purify_worktrees_action(),
                Tab::Processes => self.open_banish_procs_action(false),
            },
            KeyCode::Char('P') if self.tab == Tab::Worktrees => self.open_sweep_menu(),
            KeyCode::Char('c') if self.tab == Tab::Worktrees => self.open_polish_caches(),
            KeyCode::Char('x') if self.tab == Tab::Processes => self.open_banish_procs_action(false),
            KeyCode::Char('X') if self.tab == Tab::Processes => self.open_banish_procs_action(true),
            KeyCode::Char('B') if self.tab == Tab::Processes => self.open_batch_orphans(),
            _ => {}
        }
        false
    }

    fn toggle_mark_current(&mut self) {
        match self.tab {
            Tab::Worktrees => {
                let Some(&idx) = self.visible_wt.get(self.wt_sel) else {
                    return;
                };
                let wt = &self.worktrees[idx];
                if !wt.can_remove() {
                    self.say("\u{2661} Home base can't be marked for deletion (use [c] for caches).", false, 2.5);
                    return;
                }
                let p = wt.path.clone();
                if !self.marked_wt.remove(&p) {
                    self.marked_wt.insert(p);
                }
                self.move_sel(1);
            }
            Tab::Processes => {
                let Some(&idx) = self.visible_procs.get(self.proc_sel) else {
                    return;
                };
                let pid = self.procs[idx].pid;
                if !self.marked_procs.remove(&pid) {
                    self.marked_procs.insert(pid);
                }
                self.move_sel(1);
            }
        }
    }

    fn mark_group(&mut self, include_stale: bool) {
        let mut added = 0usize;
        for &idx in &self.visible_wt {
            let wt = &self.worktrees[idx];
            let hit = matches!(wt.tier, Tier::Ghost | Tier::Safe)
                || (include_stale && wt.tier == Tier::Stale);
            if hit && wt.can_remove() && self.marked_wt.insert(wt.path.clone()) {
                added += 1;
            }
        }
        if added > 0 {
            self.say(
                format!(
                    "\u{2726} Marked {added} worktree(s) ({} total) — press [p] to purify!",
                    self.marked_wt.len()
                ),
                false,
                3.5,
            );
        } else {
            self.say("\u{2727} No additional worktrees in that group to mark.", false, 2.5);
        }
    }

    fn cycle_stale_days(&mut self) {
        let pos = STALE_PRESETS
            .iter()
            .position(|&x| x == self.stale_days)
            .unwrap_or(1);
        self.stale_days = STALE_PRESETS[(pos + 1) % STALE_PRESETS.len()];
        self.reclassify_stale_tiers();
        let lbl = match self.stale_days {
            Some(d) => format!("\u{2606} Stale threshold set to {d}d+ (untouched unmerged worktrees grouped as Stale)"),
            None => "\u{2727} Stale grouping disabled (all unmerged worktrees shown in Recent Work)".into(),
        };
        self.say(lbl, false, 3.5);
    }

    fn toggle_keep_selected(&mut self) {
        let Some(&idx) = self.visible_wt.get(self.wt_sel) else {
            return;
        };
        let wt = self.worktrees[idx].clone();
        match toggle_lock_worktree(&wt, self.dry_run) {
            Ok(msg) => {
                if !self.dry_run {
                    if let Some(w) = self.worktrees.iter_mut().find(|w| w.path == wt.path) {
                        w.locked = if w.locked.is_some() {
                            None
                        } else {
                            Some("kept via cure".into())
                        };
                        w.recompute_tier(self.now_epoch, self.stale_days);
                    }
                    self.marked_wt.remove(&wt.path);
                    self.purity = compute_purity(&self.worktrees, &self.procs, self.mem);
                    self.rebuild_views();
                }
                self.say(format!("\u{2661} {msg}"), false, 3.5);
            }
            Err(e) => self.say(format!("\u{2715} {e}"), true, 4.0),
        }
    }

    fn jump_cross_link(&mut self) {
        match self.tab {
            Tab::Worktrees => {
                let Some(&idx) = self.visible_wt.get(self.wt_sel) else {
                    return;
                };
                let Some(&pid) = self.worktrees[idx].attached_pids.first() else {
                    self.say("\u{2727} No active dev processes attached to this worktree.", false, 2.5);
                    return;
                };
                self.tab = Tab::Processes;
                self.proc_filter = ProcFilter::AllHeavy;
                self.search.clear();
                self.refresh_procs();
                if let Some(pos) = self.visible_procs.iter().position(|&i| self.procs[i].pid == pid) {
                    self.proc_sel = pos;
                }
            }
            Tab::Processes => {
                let Some(&idx) = self.visible_procs.get(self.proc_sel) else {
                    return;
                };
                let Some(path) = self.procs[idx].linked_worktree.clone() else {
                    self.say("\u{2727} This process isn't matched to any scanned worktree.", false, 2.5);
                    return;
                };
                self.tab = Tab::Worktrees;
                self.wt_filter = FilterMode::All;
                self.search.clear();
                self.rebuild_views();
                if let Some(pos) = self.visible_wt.iter().position(|&i| self.worktrees[i].path == path) {
                    self.wt_sel = pos;
                }
            }
        }
    }

    fn open_purify_worktrees_action(&mut self) {
        if !self.marked_wt.is_empty() {
            let targets: Vec<WorktreeInfo> = self
                .worktrees
                .iter()
                .filter(|w| self.marked_wt.contains(&w.path) && w.can_remove())
                .cloned()
                .collect();
            if targets.is_empty() {
                return;
            }
            let has_attached = targets.iter().any(|w| !w.attached_pids.is_empty());
            self.modal = Some(Modal::ConfirmPurifyWorktrees {
                title: format!("Purify {} marked worktree(s)?", targets.len()),
                targets,
                delete_branches: true,
                kill_attached: has_attached,
            });
            return;
        }

        let Some(&idx) = self.visible_wt.get(self.wt_sel) else {
            return;
        };
        let wt = self.worktrees[idx].clone();
        if !wt.can_remove() {
            self.say(
                "\u{2661} That's your home base! Press [c] to polish its build caches instead~",
                false,
                4.0,
            );
            return;
        }
        let has_attached = !wt.attached_pids.is_empty();
        let headline = format!("Purify {} ({})?", wt.dir_name(), wt.display_branch());
        self.modal = Some(Modal::ConfirmPurifyWorktrees {
            title: headline,
            targets: vec![wt],
            delete_branches: true,
            kill_attached: has_attached,
        });
    }

    fn open_sweep_menu(&mut self) {
        if !self.marked_wt.is_empty() {
            self.open_purify_worktrees_action();
            return;
        }
        let safe_targets: Vec<WorktreeInfo> = self
            .worktrees
            .iter()
            .filter(|w| matches!(w.tier, Tier::Ghost | Tier::Safe))
            .cloned()
            .collect();
        let stale_targets: Vec<WorktreeInfo> = self
            .worktrees
            .iter()
            .filter(|w| w.tier == Tier::Stale)
            .cloned()
            .collect();
        if safe_targets.is_empty() && stale_targets.is_empty() {
            self.say(
                "\u{2726} Nothing safe or stale to sweep! Use [Space] to mark specific worktrees, or [t] to adjust stale age.",
                false,
                4.5,
            );
            return;
        }
        // Pre-select option 2 if there are stale items and no safe items, else option 0 (Safe).
        let default_choice = if safe_targets.is_empty() { 1 } else { 0 };
        let has_attached = safe_targets
            .iter()
            .chain(stale_targets.iter())
            .any(|w| !w.attached_pids.is_empty());
        self.modal = Some(Modal::SweepMenu {
            safe_targets,
            stale_targets,
            selected_choice: default_choice,
            delete_branches: true,
            kill_attached: has_attached,
        });
    }

    fn open_polish_caches(&mut self) {
        let Some(&idx) = self.visible_wt.get(self.wt_sel) else {
            return;
        };
        let wt = self.worktrees[idx].clone();
        if wt.caches.is_empty() {
            let msg = if self.disk_pending > 0 {
                "\u{2727} Still measuring caches in background — wait a moment!"
            } else {
                "\u{2726} No heavy caches (target/, node_modules/, .venv/) found in this worktree~"
            };
            self.say(msg, false, 3.0);
            return;
        }
        self.modal = Some(Modal::ConfirmPolishCaches { wt });
    }

    fn open_banish_procs_action(&mut self, force: bool) {
        let targets: Vec<ProcInfo> = if !self.marked_procs.is_empty() {
            self.procs
                .iter()
                .filter(|p| self.marked_procs.contains(&p.pid))
                .cloned()
                .collect()
        } else {
            let Some(&idx) = self.visible_procs.get(self.proc_sel) else {
                return;
            };
            vec![self.procs[idx].clone()]
        };
        if targets.is_empty() {
            return;
        }
        self.modal = Some(Modal::ConfirmBanishProcs { targets, force });
    }

    fn open_batch_orphans(&mut self) {
        let targets: Vec<ProcInfo> = self
            .procs
            .iter()
            .filter(|p| p.severity == ProcSeverity::Orphan)
            .cloned()
            .collect();
        if targets.is_empty() {
            self.say("\u{2726} No orphan dev processes found — all familiars accounted for! \u{2661}", false, 3.5);
            return;
        }
        self.modal = Some(Modal::ConfirmBanishProcs {
            targets,
            force: false,
        });
    }

    fn spawn_purify_worktrees(
        &mut self,
        title: String,
        targets: Vec<WorktreeInfo>,
        delete_branches: bool,
        kill_attached: bool,
    ) {
        let total = targets.len();
        if total == 0 {
            return;
        }
        let first_name = targets[0].dir_name();
        let proc_ram_map: HashMap<u32, u64> = self.procs.iter().map(|p| (p.pid, p.rss_bytes)).collect();
        let dry_run = self.dry_run;
        let (tx, rx) = mpsc::channel();
        self.purify_rx = Some(rx);
        self.modal = Some(Modal::Purifying(PurifyProgress {
            title: title.clone(),
            done: 0,
            total,
            current: first_name,
            freed_disk: 0,
            freed_ram: 0,
            completed: Vec::new(),
        }));

        std::thread::spawn(move || {
            let mut ok_count = 0usize;
            let mut err_count = 0usize;
            let mut first_err = None;
            let mut total_disk = 0u64;
            let mut total_ram = 0u64;

            for wt in targets {
                let sz_tag = wt
                    .total_bytes
                    .filter(|&b| b > 0)
                    .map(|b| format!(" ({})", fmt_bytes(b)))
                    .unwrap_or_default();
                let label = wt.dir_name();
                let _ = tx.send(PurifyEvent::Starting {
                    current: format!("{label}{sz_tag}"),
                });

                let mut killed_ram = 0u64;
                if kill_attached {
                    for &pid in &wt.attached_pids {
                        if banish_process(pid, false, dry_run).is_ok() {
                            killed_ram += proc_ram_map.get(&pid).copied().unwrap_or(0);
                        }
                    }
                }

                let force = wt.needs_force_remove();
                match purify_worktree(&wt, force, delete_branches, dry_run) {
                    Ok(res) => {
                        ok_count += 1;
                        total_disk += res.bytes_freed;
                        total_ram += killed_ram;
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label,
                            removed_wt: Some(wt.path),
                            polished_wt: None,
                            freed_disk: res.bytes_freed,
                            freed_ram: killed_ram,
                            err: None,
                        });
                    }
                    Err(e) => {
                        err_count += 1;
                        if first_err.is_none() {
                            first_err = Some(format!("{label}: {e}"));
                        }
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label,
                            removed_wt: None,
                            polished_wt: None,
                            freed_disk: 0,
                            freed_ram: killed_ram,
                            err: Some(e),
                        });
                    }
                }
            }

            let ram_extra = if total_ram > 0 {
                format!(" & {} RAM", fmt_bytes(total_ram))
            } else {
                String::new()
            };
            let banner = format!(
                "STARLIGHT PURIFICATION! Cleared {ok_count} wt · {} disk{ram_extra}",
                fmt_bytes(total_disk)
            );
            let quip = format!(
                "\u{2726} Purified {ok_count} worktree(s) — reclaimed {} disk{ram_extra}! \u{2661}",
                fmt_bytes(total_disk)
            );
            let _ = tx.send(PurifyEvent::Finished {
                ok_count,
                err_count,
                first_err,
                banner,
                quip,
                rescan_after: true,
            });
        });
    }

    fn spawn_polish_caches(&mut self, wt: WorktreeInfo) {
        let dry_run = self.dry_run;
        let label = wt.dir_name();
        let (tx, rx) = mpsc::channel();
        self.purify_rx = Some(rx);
        self.modal = Some(Modal::Purifying(PurifyProgress {
            title: format!("Polishing caches in {label}"),
            done: 0,
            total: wt.caches.len().max(1),
            current: wt.caches.first().map(|c| c.name.clone()).unwrap_or_default(),
            freed_disk: 0,
            freed_ram: 0,
            completed: Vec::new(),
        }));

        std::thread::spawn(move || {
            let mut freed = 0u64;
            let mut ok = 0usize;
            let mut errs = 0usize;
            let mut first_err = None;

            for cache in &wt.caches {
                let _ = tx.send(PurifyEvent::Starting {
                    current: format!("{} ({})", cache.name, fmt_bytes(cache.bytes)),
                });
                let single_wt = WorktreeInfo {
                    caches: vec![cache.clone()],
                    ..wt.clone()
                };
                match polish_caches(&single_wt, dry_run) {
                    Ok(res) => {
                        ok += 1;
                        freed += res.bytes_freed;
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label: cache.name.clone(),
                            removed_wt: None,
                            polished_wt: None,
                            freed_disk: res.bytes_freed,
                            freed_ram: 0,
                            err: None,
                        });
                    }
                    Err(e) => {
                        errs += 1;
                        if first_err.is_none() {
                            first_err = Some(e.clone());
                        }
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label: cache.name.clone(),
                            removed_wt: None,
                            polished_wt: None,
                            freed_disk: 0,
                            freed_ram: 0,
                            err: Some(e),
                        });
                    }
                }
            }
            // Mark polished_wt on final tick via Finished rescan_after + cache clear
            let _ = tx.send(PurifyEvent::ItemDone {
                label: String::new(),
                removed_wt: None,
                polished_wt: Some(wt.path),
                freed_disk: 0,
                freed_ram: 0,
                err: Some(String::new()), // don't push empty chip
            });

            let banner = format!("SPARKLE POLISH! Reclaimed {} of build caches", fmt_bytes(freed));
            let quip = format!("\u{2726} Polished {ok} cache dir(s) in {label} ({})! \u{2661}", fmt_bytes(freed));
            let _ = tx.send(PurifyEvent::Finished {
                ok_count: ok,
                err_count: errs,
                first_err,
                banner,
                quip,
                rescan_after: true,
            });
        });
    }

    fn spawn_banish_procs(&mut self, targets: Vec<ProcInfo>, force: bool) {
        let total = targets.len();
        if total == 0 {
            return;
        }
        let dry_run = self.dry_run;
        let first = targets[0].name.clone();
        let (tx, rx) = mpsc::channel();
        self.purify_rx = Some(rx);
        self.modal = Some(Modal::Purifying(PurifyProgress {
            title: format!("Banishing {total} process(es)"),
            done: 0,
            total,
            current: first,
            freed_disk: 0,
            freed_ram: 0,
            completed: Vec::new(),
        }));

        std::thread::spawn(move || {
            let mut ok = 0usize;
            let mut errs = 0usize;
            let mut first_err = None;
            let mut freed_ram = 0u64;

            for p in targets {
                let _ = tx.send(PurifyEvent::Starting {
                    current: format!("{} (PID {} · {})", p.name, p.pid, fmt_bytes(p.rss_bytes)),
                });
                match banish_process(p.pid, force, dry_run) {
                    Ok(_) => {
                        ok += 1;
                        freed_ram += p.rss_bytes;
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label: p.name,
                            removed_wt: None,
                            polished_wt: None,
                            freed_disk: 0,
                            freed_ram: p.rss_bytes,
                            err: None,
                        });
                    }
                    Err(e) => {
                        errs += 1;
                        if first_err.is_none() {
                            first_err = Some(e.clone());
                        }
                        let _ = tx.send(PurifyEvent::ItemDone {
                            label: p.name,
                            removed_wt: None,
                            polished_wt: None,
                            freed_disk: 0,
                            freed_ram: 0,
                            err: Some(e),
                        });
                    }
                }
            }
            if !dry_run {
                std::thread::sleep(Duration::from_millis(90));
            }
            let banner = format!("HEART BANISH! Freed ~{} RAM from {ok} proc(s)", fmt_bytes(freed_ram));
            let quip = format!("\u{2726} Banished {ok} process(es) (~{} RAM)! \u{2661}", fmt_bytes(freed_ram));
            let _ = tx.send(PurifyEvent::Finished {
                ok_count: ok,
                err_count: errs,
                first_err,
                banner,
                quip,
                rescan_after: true,
            });
        });
    }

    fn handle_modal_key(&mut self, code: KeyCode) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        match modal {
            Modal::Help => {}
            Modal::Purifying(p) => {
                self.modal = Some(Modal::Purifying(p));
            }
            Modal::SweepMenu {
                safe_targets,
                stale_targets,
                mut selected_choice,
                mut delete_branches,
                mut kill_attached,
            } => match code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    selected_choice = 0;
                    self.modal = Some(Modal::SweepMenu {
                        safe_targets,
                        stale_targets,
                        selected_choice,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    selected_choice = 1;
                    self.modal = Some(Modal::SweepMenu {
                        safe_targets,
                        stale_targets,
                        selected_choice,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Char('b') => {
                    delete_branches = !delete_branches;
                    self.modal = Some(Modal::SweepMenu {
                        safe_targets,
                        stale_targets,
                        selected_choice,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Char('p') => {
                    kill_attached = !kill_attached;
                    self.modal = Some(Modal::SweepMenu {
                        safe_targets,
                        stale_targets,
                        selected_choice,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Char('1') => {
                    if safe_targets.is_empty() {
                        self.say("\u{2727} No Safe & Ghost worktrees right now — try [2] for Stale!", false, 3.0);
                    } else {
                        self.spawn_purify_worktrees(
                            "Starlight Sweep (Safe & Ghost)".into(),
                            safe_targets,
                            delete_branches,
                            kill_attached,
                        );
                    }
                }
                KeyCode::Char('2') => {
                    let mut all = safe_targets;
                    all.extend(stale_targets);
                    if all.is_empty() {
                        self.say("\u{2726} Nothing safe or stale to sweep!", false, 2.5);
                    } else {
                        let days = self.stale_days.unwrap_or(7);
                        self.spawn_purify_worktrees(
                            format!("Starlight Sweep (Safe + Stale {days}d+)"),
                            all,
                            delete_branches,
                            kill_attached,
                        );
                    }
                }
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    if selected_choice == 0 {
                        if safe_targets.is_empty() {
                            self.say("\u{2727} No Safe & Ghost worktrees — press [2] to sweep Stale!", false, 3.0);
                        } else {
                            self.spawn_purify_worktrees(
                                "Starlight Sweep (Safe & Ghost)".into(),
                                safe_targets,
                                delete_branches,
                                kill_attached,
                            );
                        }
                    } else {
                        let mut all = safe_targets;
                        all.extend(stale_targets);
                        let days = self.stale_days.unwrap_or(7);
                        self.spawn_purify_worktrees(
                            format!("Starlight Sweep (Safe + Stale {days}d+)"),
                            all,
                            delete_branches,
                            kill_attached,
                        );
                    }
                }
                _ => {
                    if code == KeyCode::Char('K') {
                        kill_attached = !kill_attached;
                    }
                    self.modal = Some(Modal::SweepMenu {
                        safe_targets,
                        stale_targets,
                        selected_choice,
                        delete_branches,
                        kill_attached,
                    });
                }
            },

            Modal::ConfirmPurifyWorktrees {
                title,
                targets,
                mut delete_branches,
                mut kill_attached,
            } => match code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {}
                KeyCode::Char('b') => {
                    delete_branches = !delete_branches;
                    self.modal = Some(Modal::ConfirmPurifyWorktrees {
                        title,
                        targets,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Char('k') => {
                    kill_attached = !kill_attached;
                    self.modal = Some(Modal::ConfirmPurifyWorktrees {
                        title,
                        targets,
                        delete_branches,
                        kill_attached,
                    });
                }
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.spawn_purify_worktrees(
                        format!("Purifying {} worktree(s)", targets.len()),
                        targets,
                        delete_branches,
                        kill_attached,
                    );
                }
                _ => {
                    self.modal = Some(Modal::ConfirmPurifyWorktrees {
                        title,
                        targets,
                        delete_branches,
                        kill_attached,
                    });
                }
            },

            Modal::ConfirmPolishCaches { wt } => match code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {}
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.spawn_polish_caches(wt);
                }
                _ => {
                    self.modal = Some(Modal::ConfirmPolishCaches { wt });
                }
            },

            Modal::ConfirmBanishProcs { targets, force } => match code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {}
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.spawn_banish_procs(targets, force);
                }
                _ => {
                    self.modal = Some(Modal::ConfirmBanishProcs { targets, force });
                }
            },
        }
    }
}

fn run_status(opts: &Opts) {
    let mut worktrees = scan_worktrees(&opts.roots, opts.scan_all, opts.stale_days);
    let all_paths: Vec<PathBuf> = worktrees.iter().map(|w| w.path.clone()).collect();
    for wt in &mut worktrees {
        if wt.exists && !wt.is_bare {
            let upd = worktree::measure_worktree_disk(&wt.path, &all_paths);
            wt.total_bytes = Some(upd.total_bytes);
            wt.caches = upd.caches;
        }
    }
    let mut tracker = ProcTracker::new();
    let (mem, procs) = tracker.sample(&mut worktrees, false);
    sort_worktrees(&mut worktrees, SortMode::Triage);
    let purity = compute_purity(&worktrees, &procs, mem);
    let now = now_epoch();

    println!(
        "\x1b[1;38;2;255;126;200m\u{2726} CURE \u{2661}\x1b[0m  Purity: \x1b[1m{:.0}%\x1b[0m ({})  |  RAM: {}/{}",
        purity * 100.0,
        purity_rank(purity),
        fmt_bytes(mem.used_bytes()),
        fmt_bytes(mem.total_bytes)
    );
    println!();
    println!("\x1b[1;38;2;196;152;255m\u{2726} Worktrees ({}):\x1b[0m", worktrees.len());
    if worktrees.is_empty() {
        println!("  (none found — pass a directory or use --all)");
    } else {
        for wt in &worktrees {
            let col = match wt.tier {
                Tier::Ghost => "\x1b[38;2;255;126;138m",
                Tier::Safe => "\x1b[38;2;120;242;198m",
                Tier::Stale => "\x1b[38;2;255;174;126m",
                Tier::Review => "\x1b[38;2;255;214;114m",
                Tier::Active => "\x1b[38;2;136;214;255m",
            };
            let sz = wt.total_bytes.map(fmt_bytes).unwrap_or_else(|| "-".into());
            let proc_tag = if wt.attached_pids.is_empty() {
                String::new()
            } else {
                format!("  [{}p {}]", wt.attached_pids.len(), fmt_bytes(wt.attached_ram))
            };
            println!(
                "  {col}{} {:<6}\x1b[0m  {:<26} {:>6} {:>5}  {}{}",
                wt.tier.badge(),
                wt.tier.label(),
                format!("{} ({})", wt.dir_name(), wt.display_branch()),
                sz,
                fmt_age(wt.age_seconds(now)),
                wt.reason_summary(),
                proc_tag
            );
        }
    }
    println!();
    println!("\x1b[1;38;2;196;152;255m\u{25c6} Top Dev Processes ({}):\x1b[0m", procs.len());
    if procs.is_empty() {
        println!("  (none running)");
    } else {
        for p in procs.iter().take(10) {
            let col = match p.severity {
                ProcSeverity::Orphan => "\x1b[38;2;255;126;138m",
                ProcSeverity::Bloated => "\x1b[38;2;255;82;164m",
                ProcSeverity::Warm => "\x1b[38;2;255;214;114m",
                ProcSeverity::Light => "\x1b[38;2;120;242;198m",
            };
            let where_s = if p.cwd_deleted {
                "(deleted dir!)".into()
            } else if let Some(lbl) = &p.linked_label {
                format!("wt:{lbl}")
            } else if let Some(cwd) = &p.cwd {
                shorten_home(cwd)
            } else {
                "-".into()
            };
            println!(
                "  {col}{} {:<7}\x1b[0m  {:>6}  {:<22} {:>6}  {}",
                p.severity.badge(),
                p.kind.label(),
                p.pid,
                p.name,
                fmt_bytes(p.rss_bytes),
                where_s
            );
        }
    }
}

fn restore_terminal() {
    let mut out = io::stdout();
    let _ = execute!(
        out,
        style::ResetColor,
        cursor::Show,
        terminal::LeaveAlternateScreen
    );
    let _ = terminal::disable_raw_mode();
}

fn run_tui(opts: &Opts) -> io::Result<()> {
    let mut app = App::new(opts);
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(
        out,
        terminal::EnterAlternateScreen,
        cursor::Hide,
        terminal::Clear(terminal::ClearType::All)
    )?;
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev_hook(info);
    }));

    let res = event_loop(&mut out, &mut app, opts.fps);
    restore_terminal();
    res
}

fn event_loop(out: &mut io::Stdout, app: &mut App, fps: f32) -> io::Result<()> {
    let (c, r) = terminal::size()?;
    let mut canvas = Canvas::new(c as usize, r as usize);
    let mut brooch = PurityBrooch::new(34, 10);
    let mut buf = Vec::with_capacity(1 << 19);
    let budget = Duration::from_secs_f32(1.0 / fps);
    let mut last = Instant::now();

    loop {
        let frame_start = Instant::now();
        let list_rows = canvas.rows.saturating_sub(10).max(1);

        while event::poll(Duration::ZERO)? {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    if app.handle_key(k.code, k.modifiers, list_rows) {
                        return Ok(());
                    }
                }
                Event::Resize(nc, nr) => {
                    canvas.resize(nc as usize, nr as usize);
                    execute!(out, terminal::Clear(terminal::ClearType::All))?;
                }
                _ => {}
            }
        }

        let now = Instant::now();
        let dt = (now - last).as_secs_f32().min(0.1);
        last = now;
        app.update(dt);
        app.ensure_proc_scroll(canvas.rows.saturating_sub(11).max(1));

        let casting = app.purify_rx.is_some();
        let st = UiState {
            tab: app.tab,
            worktrees: &app.worktrees,
            visible_wt: &app.visible_wt,
            wt_sel: app.wt_sel,
            wt_scroll: app.wt_scroll,
            wt_filter: app.wt_filter,
            wt_sort: app.wt_sort,
            marked_wt: &app.marked_wt,
            stale_days: app.stale_days,
            procs: &app.procs,
            visible_procs: &app.visible_procs,
            proc_sel: app.proc_sel,
            proc_scroll: app.proc_scroll,
            proc_filter: app.proc_filter,
            proc_sort: app.proc_sort,
            marked_procs: &app.marked_procs,
            mem: app.mem,
            purity: app.purity,
            anim_t: app.anim_t,
            casting,
            scanning_repos: app.scanning_repos,
            burst: app.burst,
            burst_banner: app.burst_banner.as_deref(),
            quip: &app.quip,
            quip_is_err: app.quip_is_err,
            search: &app.search,
            search_active: app.search_active,
            scan_all: app.scan_all,
            dry_run: app.dry_run,
            disk_pending: app.disk_pending,
            freed_disk: app.freed_disk,
            freed_ram: app.freed_ram,
            modal: app.modal.as_ref(),
            now_epoch: app.now_epoch,
        };
        let wt_view_h = canvas.rows.saturating_sub(10).max(1);
        app.wt_scroll = compute_wt_scroll(&st, wt_view_h);
        let st_scrolled = UiState {
            wt_scroll: app.wt_scroll,
            ..st
        };

        render_ui(&mut canvas, &mut brooch, &st_scrolled);
        canvas.encode(&mut buf);
        out.write_all(&buf)?;
        out.flush()?;

        if let Some(rest) = budget.checked_sub(frame_start.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

fn main() -> io::Result<()> {
    let opts = parse_args();
    if opts.status_only {
        run_status(&opts);
        return Ok(());
    }
    run_tui(&opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::{Command, Stdio};
    use worktree::MergeState;

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Cure Test")
            .env("GIT_AUTHOR_EMAIL", "cure@example.test")
            .env("GIT_COMMITTER_NAME", "Cure Test")
            .env("GIT_COMMITTER_EMAIL", "cure@example.test")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn worktree_triage_stale_cache_polish_and_proc_linkage() {
        let base = std::env::temp_dir().join(format!("cure_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let main_repo = base.join("demo-repo");
        fs::create_dir_all(&main_repo).unwrap();

        run_git(&main_repo, &["init", "-b", "main"]);
        fs::write(main_repo.join(".gitignore"), "/target\n").unwrap();
        fs::write(main_repo.join("README.md"), "# demo\n").unwrap();
        run_git(&main_repo, &["add", "."]);
        run_git(&main_repo, &["commit", "-m", "initial commit"]);

        // 1. Merged linked worktree
        let merged_wt = base.join("wt-merged");
        run_git(&main_repo, &["worktree", "add", "-b", "feat/merged", merged_wt.to_str().unwrap()]);
        fs::write(merged_wt.join("merged.txt"), "done\n").unwrap();
        run_git(&merged_wt, &["add", "."]);
        run_git(&merged_wt, &["commit", "-m", "add merged feature"]);
        run_git(&main_repo, &["merge", "--no-ff", "feat/merged", "-m", "merge feat/merged"]);
        fs::create_dir_all(merged_wt.join("target/debug")).unwrap();
        fs::write(merged_wt.join("target/debug/blob.bin"), vec![42u8; 65_536]).unwrap();

        // 2. Patch-merged (cherry-picked) linked worktree
        let cherry_wt = base.join("wt-cherry");
        run_git(&main_repo, &["worktree", "add", "-b", "feat/cherry", cherry_wt.to_str().unwrap()]);
        fs::write(cherry_wt.join("cherry.txt"), "sweet\n").unwrap();
        run_git(&cherry_wt, &["add", "."]);
        run_git(&cherry_wt, &["commit", "-m", "cherry feature"]);
        fs::write(main_repo.join("main_extra.txt"), "extra\n").unwrap();
        run_git(&main_repo, &["add", "."]);
        run_git(&main_repo, &["commit", "-m", "advance main"]);
        run_git(&main_repo, &["cherry-pick", "feat/cherry"]);

        // 3. Recent unmerged worktree
        let unmerged_wt = base.join("wt-unmerged");
        run_git(&main_repo, &["worktree", "add", "-b", "feat/wip", unmerged_wt.to_str().unwrap()]);
        fs::write(unmerged_wt.join("wip.rs"), "fn magic() {}\n").unwrap();
        run_git(&unmerged_wt, &["add", "."]);
        run_git(&unmerged_wt, &["commit", "-m", "wip magic"]);

        // 4. Dirty worktree
        let dirty_wt = base.join("wt-dirty");
        run_git(&main_repo, &["worktree", "add", "-b", "feat/dirty", dirty_wt.to_str().unwrap()]);
        fs::write(dirty_wt.join("README.md"), "# modified\n").unwrap();
        fs::write(dirty_wt.join("scratch.tmp"), "untracked\n").unwrap();

        // 5. Ghost worktree
        let ghost_wt = base.join("wt-ghost");
        run_git(&main_repo, &["worktree", "add", "-b", "feat/ghost", ghost_wt.to_str().unwrap()]);
        fs::remove_dir_all(&ghost_wt).unwrap();

        let mut wts = scan_worktrees(&[base.clone()], true, Some(7));
        let all_paths: Vec<PathBuf> = wts.iter().map(|w| w.path.clone()).collect();
        for wt in &mut wts {
            if wt.exists {
                let upd = worktree::measure_worktree_disk(&wt.path, &all_paths);
                wt.total_bytes = Some(upd.total_bytes);
                wt.caches = upd.caches;
            }
        }
        assert_eq!(wts.len(), 6);

        let find = |wts: &[WorktreeInfo], name: &str| -> WorktreeInfo {
            wts.iter().find(|w| w.dir_name() == name).unwrap().clone()
        };

        assert_eq!(find(&wts, "demo-repo").tier, Tier::Active);
        assert_eq!(find(&wts, "wt-ghost").tier, Tier::Ghost);
        assert_eq!(find(&wts, "wt-ghost").total_bytes, Some(0));

        let w_merged = find(&wts, "wt-merged");
        assert_eq!(w_merged.tier, Tier::Safe);
        assert_eq!(w_merged.merge_state, MergeState::Merged);
        assert!(w_merged.cache_bytes() >= 65_536);

        let w_cherry = find(&wts, "wt-cherry");
        assert_eq!(w_cherry.tier, Tier::Safe);
        assert_eq!(w_cherry.merge_state, MergeState::PatchMerged);

        // Verify stale reclassification when last_active_epoch is 10d ago + lock protects it!
        let mut w_old = find(&wts, "wt-unmerged");
        assert_eq!(w_old.tier, Tier::Review);
        w_old.last_active_epoch = now_epoch() - 10 * 86_400;
        w_old.recompute_tier(now_epoch(), Some(7));
        assert_eq!(w_old.tier, Tier::Stale);
        w_old.recompute_tier(now_epoch(), Some(14));
        assert_eq!(w_old.tier, Tier::Review);
        w_old.locked = Some("kept".into());
        w_old.recompute_tier(now_epoch(), Some(7));
        assert_eq!(w_old.tier, Tier::Active, "locked/kept worktree stays protected from stale!");

        // Pin/unpin via real `git worktree lock` / `unlock`
        let w_dirty = find(&wts, "wt-dirty");
        toggle_lock_worktree(&w_dirty, false).unwrap();
        let wts_locked = scan_worktrees(&[base.clone()], true, Some(7));
        assert!(find(&wts_locked, "wt-dirty").locked.is_some());
        assert_eq!(find(&wts_locked, "wt-dirty").tier, Tier::Active);
        toggle_lock_worktree(&find(&wts_locked, "wt-dirty"), false).unwrap();

        // Spawn dummy python3 inside wt-merged to verify /proc linking & orphan banish
        let mut child = Command::new("python3")
            .args(["-c", "import time; time.sleep(30)"])
            .current_dir(&merged_wt)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn python3");
        let child_pid = child.id();
        std::thread::sleep(Duration::from_millis(120));

        let mut tracker = ProcTracker::new();
        let (_mem, procs) = tracker.sample(&mut wts, false);
        let linked = procs.iter().find(|p| p.pid == child_pid).expect("python3 tracked");
        assert!(linked.linked_stale);
        assert_eq!(linked.severity, ProcSeverity::Orphan);
        banish_process(child_pid, false, false).unwrap();
        let _ = child.wait();

        // Cache polish & purify
        let pol = polish_caches(&w_merged, false).unwrap();
        assert!(pol.bytes_freed >= 65_536);
        assert!(!merged_wt.join("target").exists());
        assert!(merged_wt.join("merged.txt").exists());
        purify_worktree(&w_merged, false, true, false).unwrap();
        assert!(!merged_wt.exists());
        purify_worktree(&find(&wts, "wt-ghost"), false, false, false).unwrap();

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn submodule_worktrees_and_nested_claude_worktrees() {
        let base = std::env::temp_dir().join(format!("cure_submod_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub_repo = base.join("dsp-lib");
        let main_repo = base.join("audio-plugins");
        fs::create_dir_all(&sub_repo).unwrap();
        fs::create_dir_all(&main_repo).unwrap();

        run_git(&sub_repo, &["init", "-b", "main"]);
        fs::write(sub_repo.join("dsp.h"), "// dsp\n").unwrap();
        run_git(&sub_repo, &["add", "."]);
        run_git(&sub_repo, &["commit", "-m", "init sub"]);

        run_git(&main_repo, &["init", "-b", "main"]);
        fs::write(main_repo.join(".gitignore"), "/.claude\n").unwrap();
        fs::write(main_repo.join("plugin.rs"), "fn main() {}\n").unwrap();
        run_git(&main_repo, &["add", "."]);
        run_git(&main_repo, &["commit", "-m", "init main"]);
        run_git(
            &main_repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub_repo.to_str().unwrap(),
                "libs/dsp",
            ],
        );
        run_git(&main_repo, &["commit", "-m", "add dsp submodule"]);

        let wt_clean = main_repo.join(".claude/worktrees/wt-clean");
        run_git(&main_repo, &["worktree", "add", "-b", "claude/clean", wt_clean.to_str().unwrap()]);
        run_git(&wt_clean, &["-c", "protocol.file.allow=always", "submodule", "update", "--init"]);
        fs::write(wt_clean.join("done.txt"), "done\n").unwrap();
        run_git(&wt_clean, &["add", "done.txt"]);
        run_git(&wt_clean, &["commit", "-m", "done"]);
        run_git(&main_repo, &["merge", "--no-ff", "claude/clean", "-m", "merge claude/clean"]);

        let wt_dirty = main_repo.join(".claude/worktrees/wt-dirty-sub");
        run_git(&main_repo, &["worktree", "add", "-b", "claude/dirty-sub", wt_dirty.to_str().unwrap()]);
        run_git(&wt_dirty, &["-c", "protocol.file.allow=always", "submodule", "update", "--init"]);
        fs::write(wt_dirty.join("libs/dsp/dsp.h"), "// modified inside submodule\n").unwrap();

        let wts = scan_worktrees(&[main_repo.clone()], false, Some(7));
        let clean_info = wts.iter().find(|w| w.dir_name() == "wt-clean").unwrap().clone();
        let dirty_info = wts.iter().find(|w| w.dir_name() == "wt-dirty-sub").unwrap().clone();

        assert_eq!(clean_info.tier, Tier::Safe);
        assert_eq!(dirty_info.tier, Tier::Review);

        purify_worktree(&clean_info, false, true, false).unwrap();
        assert!(!wt_clean.exists());
        assert!(purify_worktree(&dirty_info, false, false, false).is_err());
        purify_worktree(&dirty_info, true, false, false).unwrap();
        assert!(!wt_dirty.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
