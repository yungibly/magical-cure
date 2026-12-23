//! Airy, open Precure TUI layout with grouped worktree sections, multi-select,
//! braindead-simple Stale Sweep modal, and live background Purifying progress.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::canvas::{theme, Canvas, Rgb};
use crate::fmt::*;
use crate::proc::{MemInfo, ProcInfo, ProcSeverity, ProcSort};
use crate::shader::{ribbon_color, PurityBrooch};
use crate::worktree::{FilterMode, SortMode, Tier, WorktreeInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Worktrees,
    Processes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcFilter {
    DevOnly,
    AllHeavy,
    ProblemsOnly,
}

impl ProcFilter {
    pub fn next(self) -> Self {
        match self {
            ProcFilter::DevOnly => ProcFilter::AllHeavy,
            ProcFilter::AllHeavy => ProcFilter::ProblemsOnly,
            ProcFilter::ProblemsOnly => ProcFilter::DevOnly,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcFilter::DevOnly => "Dev",
            ProcFilter::AllHeavy => "All >128M",
            ProcFilter::ProblemsOnly => "Orphans & Bloat",
        }
    }

    pub fn include_other_heavy(self) -> bool {
        matches!(self, ProcFilter::AllHeavy)
    }

    pub fn matches(self, p: &ProcInfo) -> bool {
        match self {
            ProcFilter::DevOnly => p.kind.is_dev(),
            ProcFilter::AllHeavy => true,
            ProcFilter::ProblemsOnly => {
                matches!(p.severity, ProcSeverity::Orphan | ProcSeverity::Bloated)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct PurifyProgress {
    pub title: String,
    pub done: usize,
    pub total: usize,
    pub current: String,
    pub freed_disk: u64,
    pub freed_ram: u64,
    pub completed: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Modal {
    /// Braindead-easy Starlight Sweep picker when pressing `P` with nothing marked.
    SweepMenu {
        safe_targets: Vec<WorktreeInfo>,
        stale_targets: Vec<WorktreeInfo>,
        selected_choice: usize, // 0 = Safe+Ghost, 1 = Safe+Ghost+Stale
        delete_branches: bool,
        kill_attached: bool,
    },
    ConfirmPurifyWorktrees {
        title: String,
        targets: Vec<WorktreeInfo>,
        delete_branches: bool,
        kill_attached: bool,
    },
    ConfirmPolishCaches {
        wt: WorktreeInfo,
    },
    ConfirmBanishProcs {
        targets: Vec<ProcInfo>,
        force: bool,
    },
    /// Live animated progress overlay while background worker purifies/deletes.
    Purifying(PurifyProgress),
    Help,
}

pub struct UiState<'a> {
    pub tab: Tab,
    pub worktrees: &'a [WorktreeInfo],
    pub visible_wt: &'a [usize],
    pub wt_sel: usize,
    pub wt_scroll: usize,
    pub wt_filter: FilterMode,
    pub wt_sort: SortMode,
    pub marked_wt: &'a HashSet<PathBuf>,
    pub stale_days: Option<u64>,

    pub procs: &'a [ProcInfo],
    pub visible_procs: &'a [usize],
    pub proc_sel: usize,
    pub proc_scroll: usize,
    pub proc_filter: ProcFilter,
    pub proc_sort: ProcSort,
    pub marked_procs: &'a HashSet<u32>,

    pub mem: MemInfo,
    pub purity: f32,
    pub anim_t: f32,
    pub casting: bool,
    pub scanning_repos: bool,
    pub burst: f32,
    pub burst_banner: Option<&'a str>,
    pub quip: &'a str,
    pub quip_is_err: bool,
    pub search: &'a str,
    pub search_active: bool,
    pub scan_all: bool,
    pub dry_run: bool,
    pub disk_pending: usize,
    pub freed_disk: u64,
    pub freed_ram: u64,
    pub modal: Option<&'a Modal>,
    pub now_epoch: i64,
}

/// Logical display row in the open grouped Worktrees list.
#[derive(Clone, Copy)]
enum WtRow {
    Spacer,
    Header {
        group: WtGroup,
        count: usize,
    },
    Item {
        vis_idx: usize,
        wt_idx: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WtGroup {
    Ready,  // Ghost + Safe
    Stale,  // Stale (7d+)
    Recent, // Review (< 7d)
    Active, // Main / Kept / Active
}

fn group_of(tier: Tier) -> WtGroup {
    match tier {
        Tier::Ghost | Tier::Safe => WtGroup::Ready,
        Tier::Stale => WtGroup::Stale,
        Tier::Review => WtGroup::Recent,
        Tier::Active => WtGroup::Active,
    }
}

fn build_wt_rows(st: &UiState<'_>) -> Vec<WtRow> {
    let mut rows = Vec::with_capacity(st.visible_wt.len() + 10);
    if st.wt_sort != SortMode::Triage {
        for (vis_idx, &wt_idx) in st.visible_wt.iter().enumerate() {
            rows.push(WtRow::Item { vis_idx, wt_idx });
        }
        return rows;
    }

    let mut cur_group: Option<WtGroup> = None;
    for (vis_idx, &wt_idx) in st.visible_wt.iter().enumerate() {
        let g = group_of(st.worktrees[wt_idx].tier);
        if cur_group != Some(g) {
            if cur_group.is_some() {
                rows.push(WtRow::Spacer);
            }
            let count = st
                .visible_wt
                .iter()
                .filter(|&&i| group_of(st.worktrees[i].tier) == g)
                .count();
            rows.push(WtRow::Header { group: g, count });
            cur_group = Some(g);
        }
        rows.push(WtRow::Item { vis_idx, wt_idx });
    }
    rows
}

/// Compute the visual row scroll offset so the selected worktree (and its section header) stays visible.
pub fn compute_wt_scroll(st: &UiState<'_>, view_h: usize) -> usize {
    if view_h == 0 || st.visible_wt.is_empty() {
        return 0;
    }
    let rows = build_wt_rows(st);
    let sel_row = rows
        .iter()
        .position(|r| matches!(r, WtRow::Item { vis_idx, .. } if *vis_idx == st.wt_sel))
        .unwrap_or(0);
    let mut scroll = st.wt_scroll.min(rows.len().saturating_sub(1));
    // Include section header directly above the selected item when scrolling up.
    let top_target = if sel_row > 0 && matches!(rows[sel_row - 1], WtRow::Header { .. }) {
        sel_row - 1
    } else {
        sel_row
    };
    if top_target < scroll {
        scroll = top_target;
    } else if sel_row >= scroll + view_h {
        scroll = sel_row + 1 - view_h;
    }
    scroll
}

pub fn render_ui(canvas: &mut Canvas, brooch: &mut PurityBrooch, st: &UiState<'_>) {
    canvas.clear(theme::BG_DEEP);
    let cols = canvas.cols;
    let rows = canvas.rows;
    if cols < 44 || rows < 14 {
        canvas.text(
            2,
            1,
            cols.saturating_sub(4),
            "\u{2726} CURE needs a slightly larger terminal (44x14+)",
            theme::PINK,
            theme::BG_DEEP,
            true,
            false,
        );
        return;
    }

    let pad = if cols >= 90 { 2 } else { 1 };
    let usable_w = cols.saturating_sub(pad * 2);

    draw_header(canvas, pad, usable_w, st);
    draw_nav_bar(canvas, pad, usable_w, 4, st);

    let body_y = 6;
    let footer_h = 3; // 1 blank + quip + keycaps
    let body_h = rows.saturating_sub(body_y + footer_h);

    let show_side = cols >= 92 && body_h >= 12;
    let gutter = if cols >= 110 { 3 } else { 2 };
    let side_w = if show_side {
        (usable_w * 30 / 100).clamp(32, 42)
    } else {
        0
    };
    let main_w = if show_side {
        usable_w.saturating_sub(side_w + gutter)
    } else {
        usable_w
    };

    match st.tab {
        Tab::Worktrees => draw_worktree_list(canvas, pad, body_y, main_w, body_h, st),
        Tab::Processes => draw_proc_list(canvas, pad, body_y, main_w, body_h, st),
    }

    if show_side {
        let side_x = pad + main_w + gutter;
        draw_sidebar(canvas, brooch, side_x, body_y, side_w, body_h, st);
    }

    draw_footer(canvas, pad, usable_w, rows - 2, st);

    if let Some(modal) = st.modal {
        canvas.dim_backdrop();
        draw_modal(canvas, modal, st);
    }
}

fn draw_header(canvas: &mut Canvas, pad: usize, w: usize, st: &UiState<'_>) {
    canvas.fill_rect(0, 0, canvas.cols, 2, theme::BG_HEADER);

    // Row 0: Brand + mode pills on left; Purity bar on right.
    let mut x = pad;
    x += canvas.text(x, 0, w, "\u{2726} CURE \u{2661}  ", theme::PINK, theme::BG_HEADER, true, false);
    x += canvas.text(
        x,
        0,
        (pad + w).saturating_sub(x),
        "Worktree & RAM Purification",
        theme::TEXT_SUB,
        theme::BG_HEADER,
        false,
        false,
    );
    if st.dry_run {
        x += 2;
        x += canvas.text(x, 0, (pad + w).saturating_sub(x), " DRY-RUN ", theme::GOLD, theme::BG_PILL, true, false);
    }
    if st.scan_all {
        x += 1;
        let _ = canvas.text(x, 0, (pad + w).saturating_sub(x), " ALL-REPOS ", theme::SKY, theme::BG_PILL, false, false);
    }

    let pct = (st.purity * 100.0).round() as u32;
    let p_col = purity_color(st.purity);
    let p_lbl = format!("\u{2726} Purity {pct:3}%  ");
    let bar_w = 10;
    let rw = p_lbl.chars().count() + bar_w;
    if pad + w > x + rw + 2 {
        let rx = pad + w - rw;
        canvas.text(rx, 0, p_lbl.chars().count(), &p_lbl, p_col, theme::BG_HEADER, true, false);
        canvas.draw_bar(rx + p_lbl.chars().count(), 0, bar_w, st.purity, p_col, theme::BORDER_SOFT, theme::BG_HEADER);
    }

    // Row 1: Celebration banner during burst, OR open RAM & bucket summary!
    if st.burst > 0.05 {
        if let Some(banner) = st.burst_banner {
            for col in 0..canvas.cols {
                let u = col as f32 / canvas.cols.max(1) as f32;
                let rc = ribbon_color(u, st.anim_t, st.burst);
                let bg = [
                    (rc[0] as u16 / 4) as u8 + 18,
                    (rc[1] as u16 / 4) as u8 + 10,
                    (rc[2] as u16 / 4) as u8 + 26,
                ];
                canvas.put(col, 1, ' ', theme::TEXT, bg, true, false);
            }
            let msg = format!(" \u{2726} {banner} \u{2661} ");
            let start = canvas.cols.saturating_sub(msg.chars().count()) / 2;
            for (i, ch) in msg.chars().enumerate() {
                if start + i < canvas.cols {
                    let bg = canvas.cells[canvas.cols + start + i].bg;
                    canvas.put(start + i, 1, ch, theme::GOLD, bg, true, false);
                }
            }
        }
    } else {
        let dev_ram: u64 = st.procs.iter().filter(|p| p.kind.is_dev()).map(|p| p.rss_bytes).sum();
        let ready = st
            .worktrees
            .iter()
            .filter(|w| matches!(w.tier, Tier::Ghost | Tier::Safe))
            .count();
        let stale = st.worktrees.iter().filter(|w| w.tier == Tier::Stale).count();
        let recent = st.worktrees.iter().filter(|w| w.tier == Tier::Review).count();
        let orphans = st.procs.iter().filter(|p| p.severity == ProcSeverity::Orphan).count();

        let mut sx = pad;
        let max_x = pad + w;
        let ram_txt = format!(
            "RAM {}/{} ",
            fmt_bytes(st.mem.used_bytes()),
            fmt_bytes(st.mem.total_bytes)
        );
        sx += canvas.text(sx, 1, max_x.saturating_sub(sx), &ram_txt, theme::SKY, theme::BG_HEADER, false, false);
        if max_x > sx + 9 {
            let rcol = if st.mem.used_ratio() > 0.82 {
                theme::CORAL
            } else if st.mem.used_ratio() > 0.65 {
                theme::GOLD
            } else {
                theme::MINT
            };
            canvas.draw_bar(sx, 1, 7, st.mem.used_ratio(), rcol, theme::BORDER_SOFT, theme::BG_HEADER);
            sx += 8;
        }
        sx += canvas.text(
            sx,
            1,
            max_x.saturating_sub(sx),
            &format!("  Dev {}  ", fmt_bytes(dev_ram)),
            theme::LILAC,
            theme::BG_HEADER,
            false,
            false,
        );
        if ready > 0 {
            sx += canvas.text(
                sx,
                1,
                max_x.saturating_sub(sx),
                &format!("·  \u{2726} {ready} ready  "),
                theme::MINT,
                theme::BG_HEADER,
                true,
                false,
            );
        }
        if stale > 0 {
            let sl = match st.stale_days {
                Some(d) => format!("·  \u{2606} {stale} stale {d}d+  "),
                None => format!("·  \u{2606} {stale} stale  "),
            };
            sx += canvas.text(sx, 1, max_x.saturating_sub(sx), &sl, theme::PEACH, theme::BG_HEADER, true, false);
        }
        if recent > 0 {
            sx += canvas.text(
                sx,
                1,
                max_x.saturating_sub(sx),
                &format!("·  \u{2727} {recent} recent  "),
                theme::GOLD,
                theme::BG_HEADER,
                false,
                false,
            );
        }
        if orphans > 0 {
            sx += canvas.text(
                sx,
                1,
                max_x.saturating_sub(sx),
                &format!("·  \u{2715} {orphans} orphan  "),
                theme::CORAL,
                theme::BG_HEADER,
                true,
                false,
            );
        }

        let right_status = if st.scanning_repos {
            let spin = ['\u{2726}', '\u{2727}', '\u{22c6}', '\u{2736}'][(st.anim_t * 8.0) as usize % 4];
            Some((format!("{spin} scanning repos..."), theme::PINK))
        } else if st.freed_disk > 0 || st.freed_ram > 0 {
            Some((
                format!(
                    "\u{2661} Freed {} disk · {} RAM",
                    fmt_bytes(st.freed_disk),
                    fmt_bytes(st.freed_ram)
                ),
                theme::PINK,
            ))
        } else if st.disk_pending > 0 {
            let spin = ['\u{2726}', '\u{2727}', '\u{22c6}', '\u{2736}'][(st.anim_t * 6.0) as usize % 4];
            Some((format!("{spin} sizing {}...", st.disk_pending), theme::TEXT_DIM))
        } else {
            None
        };
        if let Some((txt, col)) = right_status {
            let len = txt.chars().count();
            if max_x > sx + len + 1 {
                canvas.text(max_x - len, 1, len, &txt, col, theme::BG_HEADER, true, false);
            }
        }
    }

    // Row 2: Subtle pastel starlight divider ribbon spanning the content width.
    for i in 0..w {
        let u = i as f32 / w.max(1) as f32;
        let fg = ribbon_color(u, st.anim_t, if st.casting { 0.45 } else { st.burst });
        let ch = if i == 0 || i + 1 == w || i % 24 == 12 {
            '\u{2726}'
        } else {
            '\u{2500}'
        };
        canvas.put(pad + i, 2, ch, fg, theme::BG_DEEP, false, false);
    }
}

fn draw_nav_bar(canvas: &mut Canvas, pad: usize, w: usize, y: usize, st: &UiState<'_>) {
    let mut x = pad;
    let max_x = pad + w;

    let wt_lbl = format!(" \u{2726} Worktrees ({}) ", st.visible_wt.len());
    let (fg, bg, bold) = if st.tab == Tab::Worktrees {
        (theme::PINK, theme::BG_SEL, true)
    } else {
        (theme::TEXT_SUB, theme::BG_PANEL, false)
    };
    x += canvas.text(x, y, max_x.saturating_sub(x), &wt_lbl, fg, bg, bold, false);
    x += 1;

    let pr_lbl = format!(" \u{25c6} Dev Procs ({}) ", st.visible_procs.len());
    let (fg, bg, bold) = if st.tab == Tab::Processes {
        (theme::PINK, theme::BG_SEL, true)
    } else {
        (theme::TEXT_SUB, theme::BG_PANEL, false)
    };
    x += canvas.text(x, y, max_x.saturating_sub(x), &pr_lbl, fg, bg, bold, false);

    // Show live Marked count pill whenever items are marked with Space!
    let marked_n = match st.tab {
        Tab::Worktrees => st.marked_wt.len(),
        Tab::Processes => st.marked_procs.len(),
    };
    if marked_n > 0 {
        x += 2;
        let ml = format!(" \u{2726} {marked_n} marked · [p] purify · [u] clear ");
        x += canvas.text(x, y, max_x.saturating_sub(x), &ml, theme::GOLD, theme::BG_PILL, true, false);
    }

    if st.search_active || !st.search.is_empty() {
        x += 2;
        let cur = if st.search_active { "_" } else { "" };
        let q = format!(" / {}{} ", st.search, cur);
        let bg = if st.search_active { theme::BG_SEL } else { theme::BG_PANEL };
        x += canvas.text(x, y, max_x.saturating_sub(x), &q, theme::GOLD, bg, st.search_active, false);
    }

    let stale_txt = match st.stale_days {
        Some(d) => format!("{d}d+"),
        None => "off".into(),
    };
    let meta = match st.tab {
        Tab::Worktrees => format!(
            "Stale[t]: {stale_txt}  ·  Filter[f]: {}  ·  Sort[s]: {}",
            st.wt_filter.label(),
            st.wt_sort.label()
        ),
        Tab::Processes => format!(
            "Filter[f]: {}  ·  Sort[s]: {}",
            st.proc_filter.label(),
            st.proc_sort.label()
        ),
    };
    let mlen = meta.chars().count();
    if max_x > x + mlen + 2 {
        canvas.text(max_x - mlen, y, mlen, &meta, theme::TEXT_SUB, theme::BG_DEEP, false, false);
    }
}

fn draw_worktree_list(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    st: &UiState<'_>,
) {
    if h < 3 || w < 24 {
        return;
    }

    if st.scanning_repos && st.worktrees.is_empty() {
        let spin = ['\u{2726}', '\u{2727}', '\u{22c6}', '\u{2736}'][(st.anim_t * 8.0) as usize % 4];
        canvas.text(
            x + 1,
            y + 2,
            w.saturating_sub(2),
            &format!("{spin} Discovering git repositories & worktrees in parallel..."),
            theme::PINK,
            theme::BG_DEEP,
            true,
            false,
        );
        return;
    }

    if st.visible_wt.is_empty() {
        let msg = if st.worktrees.is_empty() {
            "\u{2726} No git worktrees found here. Press [a] to scan sibling repos, or pass a folder!"
        } else {
            "\u{2727} Nothing matches this filter/search. Press [f] or [Esc] to show all."
        };
        canvas.text(x + 1, y + 2, w.saturating_sub(2), msg, theme::TEXT_SUB, theme::BG_DEEP, false, false);
        return;
    }

    // Subtle column label bar at top of open list.
    let col_age = 5usize;
    let col_disk = 7usize;
    let col_proc = if w >= 72 { 8usize } else { 0 };
    let left_prefix = 7usize; // `▎ [✦] ✦ `
    let gaps = if col_proc > 0 { 5 } else { 4 };
    let flex = w.saturating_sub(left_prefix + col_age + col_disk + col_proc + gaps);
    let col_name = (flex * 34 / 100).clamp(14, 24);
    let col_branch = (flex * 30 / 100).clamp(12, 22);
    let col_state = flex.saturating_sub(col_name + col_branch);

    let mut cx = x + left_prefix;
    canvas.text(cx, y, col_name, "WORKTREE", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_name + 1;
    canvas.text(cx, y, col_branch, "BRANCH", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_branch + 1;
    if col_state > 3 {
        canvas.text(cx, y, col_state, "STATUS", theme::TEXT_DIM, theme::BG_DEEP, false, false);
        cx += col_state + 1;
    }
    if col_proc > 0 {
        canvas.text_right(cx, y, col_proc, "PROCS", theme::TEXT_DIM, theme::BG_DEEP, false, false);
        cx += col_proc + 1;
    }
    canvas.text_right(cx, y, col_disk, "DISK", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_disk + 1;
    canvas.text_right(cx, y, col_age, "AGE", theme::TEXT_DIM, theme::BG_DEEP, false, false);

    let list_y = y + 1;
    let list_h = h.saturating_sub(1);
    let rows = build_wt_rows(st);
    let scroll = compute_wt_scroll(st, list_h);

    for row_i in 0..list_h {
        let idx = scroll + row_i;
        if idx >= rows.len() {
            break;
        }
        let ry = list_y + row_i;
        match rows[idx] {
            WtRow::Spacer => {}
            WtRow::Header { group, count } => {
                let (title, hint, col) = match group {
                    WtGroup::Ready => (
                        format!("\u{2726} Ready to Purify ({count})"),
                        "clean & merged or missing — safe to sweep",
                        theme::MINT,
                    ),
                    WtGroup::Stale => {
                        let days = st.stale_days.unwrap_or(7);
                        (
                            format!("\u{2606} Stale {days}d+ ({count})"),
                            "old & untouched — [P] sweep or [l] keep",
                            theme::PEACH,
                        )
                    }
                    WtGroup::Recent => (
                        format!("\u{2727} Recent Work ({count})"),
                        "actively touched — inspect before clearing",
                        theme::GOLD,
                    ),
                    WtGroup::Active => (
                        format!("\u{2661} Home & Kept ({count})"),
                        "protected — [c] polish caches only",
                        theme::SKY,
                    ),
                };
                let mut hx = x;
                hx += canvas.text(hx, ry, w, &title, col, theme::BG_DEEP, true, false);
                hx += 2;
                let h_len = hint.chars().count();
                if x + w > hx + h_len + 4 {
                    hx += canvas.text(hx, ry, (x + w).saturating_sub(hx), hint, theme::TEXT_DIM, theme::BG_DEEP, false, false);
                    hx += 2;
                }
                if x + w > hx + 2 {
                    canvas.hline(hx, ry, (x + w).saturating_sub(hx), theme::BORDER_SOFT, theme::BG_DEEP);
                }
            }
            WtRow::Item { vis_idx, wt_idx } => {
                let wt = &st.worktrees[wt_idx];
                let selected = vis_idx == st.wt_sel;
                let marked = st.marked_wt.contains(&wt.path);
                let bg = if selected { theme::BG_SEL } else { theme::BG_DEEP };
                if selected {
                    canvas.fill_rect(x, ry, w, 1, bg);
                    canvas.put(x, ry, '\u{258e}', theme::PINK, bg, true, false); // ▎
                }

                // Multi-select mark box (clean spaces on non-removable home base)
                if wt.can_remove() {
                    if marked {
                        canvas.text(x + 1, ry, 3, "[\u{2726}]", theme::PINK, bg, true, false);
                    } else {
                        canvas.text(x + 1, ry, 3, "[ ]", theme::TEXT_DIM, bg, false, false);
                    }
                }
                let tcol = tier_color(wt.tier);
                canvas.text(x + 5, ry, 1, wt.tier.badge(), tcol, bg, selected || marked, false);

                let mut cx = x + left_prefix;
                let name = wt.dir_name();
                let name_col = if marked {
                    theme::PINK
                } else if selected {
                    theme::TEXT
                } else {
                    theme::TEXT
                };
                canvas.text(cx, ry, col_name, &name, name_col, bg, selected || marked, false);
                cx += col_name + 1;

                let branch = wt.display_branch();
                let bcol = if selected { theme::LILAC } else { theme::TEXT_SUB };
                canvas.text(cx, ry, col_branch, &branch, bcol, bg, false, false);
                cx += col_branch + 1;

                if col_state > 3 {
                    let summary = wt.reason_summary();
                    let scol = match wt.tier {
                        Tier::Ghost => theme::CORAL,
                        Tier::Safe => theme::MINT,
                        Tier::Stale => theme::PEACH,
                        Tier::Review => theme::GOLD,
                        Tier::Active => theme::TEXT_DIM,
                    };
                    canvas.text(cx, ry, col_state, &summary, scol, bg, false, false);
                    cx += col_state + 1;
                }

                if col_proc > 0 {
                    if !wt.attached_pids.is_empty() {
                        let pstr = format!("{}p {}", wt.attached_pids.len(), fmt_bytes(wt.attached_ram));
                        let pcol = if matches!(wt.tier, Tier::Ghost | Tier::Safe | Tier::Stale) {
                            theme::CORAL
                        } else {
                            theme::SKY
                        };
                        canvas.text_right(cx, ry, col_proc, &pstr, pcol, bg, true, false);
                    } else {
                        canvas.text_right(cx, ry, col_proc, "\u{00b7}", theme::BORDER_SOFT, bg, false, false);
                    }
                    cx += col_proc + 1;
                }

                let (sz_s, sz_col) = match wt.total_bytes {
                    Some(0) if wt.tier == Tier::Ghost => ("-".into(), theme::TEXT_DIM),
                    Some(b) if b >= 2 * 1024 * 1024 * 1024 => (fmt_bytes(b), theme::GOLD),
                    Some(b) if b >= 300 * 1024 * 1024 => (fmt_bytes(b), theme::PINK),
                    Some(b) => (fmt_bytes(b), theme::TEXT_SUB),
                    None => ("\u{2026}".into(), theme::TEXT_DIM),
                };
                canvas.text_right(cx, ry, col_disk, &sz_s, sz_col, bg, false, false);
                cx += col_disk + 1;

                let age_s = fmt_age(wt.age_seconds(st.now_epoch));
                let age_col = if wt.tier == Tier::Stale {
                    theme::PEACH
                } else {
                    theme::TEXT_DIM
                };
                canvas.text_right(cx, ry, col_age, &age_s, age_col, bg, wt.tier == Tier::Stale, false);
            }
        }
    }
}

fn draw_proc_list(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    st: &UiState<'_>,
) {
    if h < 3 || w < 24 {
        return;
    }

    if st.visible_procs.is_empty() {
        let msg = "\u{2726} Sparkling clean! No matching dev processes running. Press [f] to include all >128M user procs.";
        canvas.text(x + 1, y + 2, w.saturating_sub(2), msg, theme::MINT, theme::BG_DEEP, false, false);
        return;
    }

    let left_prefix = 7usize; // `▎[✦] ✕ `
    let col_pid = 7usize;
    let col_kind = 7usize;
    let col_rss = 7usize;
    let col_spark = 8usize;
    let col_cpu = 6usize;
    let fixed = left_prefix + col_pid + col_kind + col_rss + col_spark + col_cpu + 6;
    let flex = w.saturating_sub(fixed);
    let col_name = (flex * 46 / 100).clamp(12, 24);
    let col_where = flex.saturating_sub(col_name);

    let mut cx = x + left_prefix;
    canvas.text_right(cx, y, col_pid, "PID", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_pid + 1;
    canvas.text(cx, y, col_kind, "KIND", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_kind + 1;
    canvas.text(cx, y, col_name, "PROCESS", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_name + 1;
    canvas.text_right(cx, y, col_rss, "RAM", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_rss + 1;
    canvas.text(cx, y, col_spark, "TREND", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_spark + 1;
    canvas.text_right(cx, y, col_cpu, "CPU%", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    cx += col_cpu + 1;
    if col_where > 3 {
        canvas.text(cx, y, col_where, "WORKTREE / CWD", theme::TEXT_DIM, theme::BG_DEEP, false, false);
    }

    canvas.hline(x, y + 1, w, theme::BORDER_SOFT, theme::BG_DEEP);

    let list_y = y + 2;
    let list_h = h.saturating_sub(2);

    for row_i in 0..list_h {
        let vis_idx = st.proc_scroll + row_i;
        if vis_idx >= st.visible_procs.len() {
            break;
        }
        let p = &st.procs[st.visible_procs[vis_idx]];
        let selected = vis_idx == st.proc_sel;
        let marked = st.marked_procs.contains(&p.pid);
        let bg = if selected { theme::BG_SEL } else { theme::BG_DEEP };
        let ry = list_y + row_i;
        if selected {
            canvas.fill_rect(x, ry, w, 1, bg);
            canvas.put(x, ry, '\u{258e}', theme::PINK, bg, true, false);
        }

        if marked {
            canvas.text(x + 1, ry, 3, "[\u{2726}]", theme::PINK, bg, true, false);
        } else {
            canvas.text(x + 1, ry, 3, "[ ]", theme::TEXT_DIM, bg, false, false);
        }
        canvas.text(x + 5, ry, 1, p.severity.badge(), proc_sev_color(p.severity), bg, true, false);

        let mut cx = x + left_prefix;
        canvas.text_right(cx, ry, col_pid, &p.pid.to_string(), theme::TEXT_DIM, bg, false, false);
        cx += col_pid + 1;
        canvas.text(cx, ry, col_kind, p.kind.label(), theme::LILAC, bg, false, false);
        cx += col_kind + 1;
        canvas.text(cx, ry, col_name, &p.name, if marked { theme::PINK } else { theme::TEXT }, bg, selected || marked, false);
        cx += col_name + 1;

        let rss_col = if p.rss_bytes >= 1024 * 1024 * 1024 {
            theme::CORAL
        } else if p.rss_bytes >= 256 * 1024 * 1024 {
            theme::GOLD
        } else {
            theme::SKY
        };
        canvas.text_right(cx, ry, col_rss, &fmt_bytes(p.rss_bytes), rss_col, bg, p.rss_bytes >= 512 * 1024 * 1024, false);
        cx += col_rss + 1;

        let spark_col = if p.rss_delta > 20 * 1024 * 1024 {
            theme::HOT_PINK
        } else {
            theme::MINT
        };
        canvas.draw_sparkline(cx, ry, col_spark, &p.history, spark_col, bg);
        cx += col_spark + 1;

        let cpu_s = if p.cpu_pct >= 10.0 {
            format!("{:.0}%", p.cpu_pct)
        } else {
            format!("{:.1}%", p.cpu_pct)
        };
        canvas.text_right(cx, ry, col_cpu, &cpu_s, theme::TEXT_SUB, bg, false, false);
        cx += col_cpu + 1;

        if col_where > 3 {
            let (where_s, wcol) = if p.cwd_deleted {
                ("\u{2715} deleted dir".into(), theme::CORAL)
            } else if let Some(lbl) = &p.linked_label {
                if p.linked_stale {
                    (format!("\u{2715} stale: {lbl}"), theme::CORAL)
                } else {
                    (format!("\u{2726} {lbl}"), theme::MINT)
                }
            } else if let Some(cwd) = &p.cwd {
                (shorten_home(cwd), theme::TEXT_DIM)
            } else {
                ("-".into(), theme::TEXT_DIM)
            };
            canvas.text(cx, ry, col_where, &where_s, wcol, bg, p.linked_stale || p.cwd_deleted, false);
        }
    }
}

fn draw_sidebar(
    canvas: &mut Canvas,
    brooch: &mut PurityBrooch,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    st: &UiState<'_>,
) {
    // Sleek Cure Brooch floating card on top!
    let brooch_h = (h * 42 / 100).clamp(10, 13);
    let border_col = if st.casting || st.burst > 0.05 {
        theme::BORDER_FOCUS
    } else {
        theme::BORDER
    };
    let pct = (st.purity * 100.0).round() as u32;
    let right_lbl = if st.casting {
        "CASTING".into()
    } else {
        format!("{pct}%")
    };
    canvas.draw_box(
        x,
        y,
        w,
        brooch_h,
        "\u{2661} Cure Brooch",
        &right_lbl,
        border_col,
        theme::GOLD,
        theme::BG_PANEL,
    );

    if w > 4 && brooch_h > 4 {
        let sw = w - 2;
        let sh = brooch_h - 3;
        let casting_f = if st.casting { 1.0 } else { 0.0 };
        let (frame, glyphs) = brooch.render(sw, sh, st.anim_t, st.purity, casting_f, st.burst);
        canvas.blit_shader(x + 1, y + 1, frame, glyphs);

        let rank = if st.casting {
            "\u{2726} Casting Purification! \u{2661}"
        } else {
            purity_rank(st.purity)
        };
        let ry = y + brooch_h - 2;
        canvas.fill_rect(x + 1, ry, sw, 1, theme::BG_PANEL);
        let rlen = rank.chars().count();
        let rx = x + 1 + sw.saturating_sub(rlen) / 2;
        canvas.text(
            rx,
            ry,
            sw,
            rank,
            if st.casting { theme::PINK } else { purity_color(st.purity) },
            theme::BG_PANEL,
            true,
            false,
        );
    }

    // Generous 1-row gap before open borderless Inspector!
    let insp_y = y + brooch_h + 1;
    let insp_h = h.saturating_sub(brooch_h + 1);
    if insp_h < 5 {
        return;
    }

    match st.tab {
        Tab::Worktrees => draw_worktree_inspector(canvas, x, insp_y, w, insp_h, st),
        Tab::Processes => draw_proc_inspector(canvas, x, insp_y, w, insp_h, st),
    }
}

fn draw_worktree_inspector(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    st: &UiState<'_>,
) {
    let hdr = "\u{2727} Details";
    let hw = canvas.text(x, y, w, hdr, theme::LILAC, theme::BG_DEEP, true, false);
    if w > hw + 2 {
        canvas.hline(x + hw + 1, y, w - hw - 1, theme::BORDER_SOFT, theme::BG_DEEP);
    }

    let Some(&idx) = st.visible_wt.get(st.wt_sel) else {
        return;
    };
    let wt = &st.worktrees[idx];
    let mut row = y + 1;
    let max_row = y + h;

    // Friendly human verdict line right at the top!
    let (verdict, vcol) = match wt.tier {
        Tier::Ghost => ("Directory missing · safe to prune".into(), theme::CORAL),
        Tier::Safe => ("Clean & merged · safe to purify".into(), theme::MINT),
        Tier::Stale => (
            format!("{} untouched · [P] sweep or [l] keep", fmt_age(wt.age_seconds(st.now_epoch))),
            theme::PEACH,
        ),
        Tier::Review => (
            format!("Active work ({} ago) · review before clearing", fmt_age(wt.age_seconds(st.now_epoch))),
            theme::GOLD,
        ),
        Tier::Active if wt.locked.is_some() => ("Pinned as kept · [l] to unpin".into(), theme::SKY),
        Tier::Active => ("Home base · [c] polish caches only".into(), theme::SKY),
    };
    if row < max_row {
        canvas.text(x, row, w, &verdict, vcol, theme::BG_DEEP, true, false);
        row += 2;
    }

    let mut kv = |k: &str, v: &str, col: Rgb, bold: bool| {
        if row >= max_row {
            return;
        }
        let kw = canvas.text(x, row, w, k, theme::TEXT_DIM, theme::BG_DEEP, false, false);
        canvas.text(x + kw, row, w.saturating_sub(kw), v, col, theme::BG_DEEP, bold, false);
        row += 1;
    };

    kv("Repo    ", &wt.repo_name, theme::PINK, true);
    kv("Branch  ", &format!("{} (base: {})", wt.display_branch(), wt.base_branch), theme::TEXT, false);
    kv("Path    ", &shorten_home(&wt.path), theme::TEXT_SUB, false);
    if wt.tier != Tier::Ghost {
        kv(
            "Merge   ",
            &format!("{}  (-{} behind)", wt.merge_state.short(), wt.behind_base),
            if wt.merge_state.unmerged_count() > 0 { theme::GOLD } else { theme::MINT },
            false,
        );
        let disk_val = match wt.total_bytes {
            Some(b) if wt.cache_bytes() > 0 => format!("{}  (caches: {})", fmt_bytes(b), fmt_bytes(wt.cache_bytes())),
            Some(b) => fmt_bytes(b),
            None => "sizing...".into(),
        };
        kv("Disk    ", &disk_val, theme::SKY, false);
    }

    if !wt.attached_pids.is_empty() {
        kv(
            "Procs   ",
            &format!("{} running ({}) · [w] view", wt.attached_pids.len(), fmt_bytes(wt.attached_ram)),
            if matches!(wt.tier, Tier::Ghost | Tier::Safe | Tier::Stale) { theme::CORAL } else { theme::SKY },
            true,
        );
    }

    if !wt.caches.is_empty() && row + 2 <= max_row {
        row += 1;
        if row < max_row {
            canvas.text(x, row, w, "\u{273f} Caches ([c] polish)", theme::LILAC, theme::BG_DEEP, true, false);
            row += 1;
        }
        for c in wt.caches.iter().take(2) {
            if row >= max_row {
                break;
            }
            canvas.text(x, row, w, &format!("  {}  {}", c.name, fmt_bytes(c.bytes)), theme::GOLD, theme::BG_DEEP, false, false);
            row += 1;
        }
    }

    if !wt.unmerged_commits.is_empty() && row + 2 <= max_row {
        row += 1;
        if row < max_row {
            canvas.text(
                x,
                row,
                w,
                &format!("\u{2727} Unmerged ({})", wt.merge_state.unmerged_count()),
                theme::GOLD,
                theme::BG_DEEP,
                true,
                false,
            );
            row += 1;
        }
        for c in wt.unmerged_commits.iter().take(3) {
            if row >= max_row {
                break;
            }
            canvas.text(x, row, w, &format!("  {c}"), theme::TEXT_SUB, theme::BG_DEEP, false, false);
            row += 1;
        }
    }

    if !wt.status_lines.is_empty() && row + 2 <= max_row {
        row += 1;
        if row < max_row {
            canvas.text(
                x,
                row,
                w,
                &format!("\u{25c6} Changes ({})", wt.dirty_total()),
                theme::HOT_PINK,
                theme::BG_DEEP,
                true,
                false,
            );
            row += 1;
        }
        for s in wt.status_lines.iter().take(4) {
            if row >= max_row {
                break;
            }
            let col = if s.starts_with("??") { theme::SKY } else { theme::CORAL };
            canvas.text(x, row, w, &format!("  {s}"), col, theme::BG_DEEP, false, false);
            row += 1;
        }
    }
}

fn draw_proc_inspector(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    st: &UiState<'_>,
) {
    let hdr = "\u{2727} Process Details";
    let hw = canvas.text(x, y, w, hdr, theme::LILAC, theme::BG_DEEP, true, false);
    if w > hw + 2 {
        canvas.hline(x + hw + 1, y, w - hw - 1, theme::BORDER_SOFT, theme::BG_DEEP);
    }

    let Some(&idx) = st.visible_procs.get(st.proc_sel) else {
        return;
    };
    let p = &st.procs[idx];
    let mut row = y + 2;
    let max_row = y + h;

    let mut kv = |k: &str, v: &str, col: Rgb, bold: bool| {
        if row >= max_row {
            return;
        }
        let kw = canvas.text(x, row, w, k, theme::TEXT_DIM, theme::BG_DEEP, false, false);
        canvas.text(x + kw, row, w.saturating_sub(kw), v, col, theme::BG_DEEP, bold, false);
        row += 1;
    };

    kv("Name    ", &format!("{} [{}]", p.name, p.kind.label()), theme::PINK, true);
    kv("PID     ", &format!("{}  ·  up {}", p.pid, fmt_uptime(p.uptime_secs)), theme::TEXT_SUB, false);
    kv(
        "RAM     ",
        &format!("{} ({}, {} swap)", fmt_bytes(p.rss_bytes), fmt_signed_bytes(p.rss_delta), fmt_bytes(p.swap_bytes)),
        if p.rss_bytes >= 1024 * 1024 * 1024 { theme::CORAL } else { theme::GOLD },
        true,
    );
    kv("Status  ", &format!("{} {}", p.severity.badge(), p.severity.label()), proc_sev_color(p.severity), true);
    if let Some(lbl) = &p.linked_label {
        let txt = if p.linked_stale {
            format!("{lbl} (stale!)")
        } else {
            format!("{lbl} [w] jump")
        };
        kv("WT      ", &txt, if p.linked_stale { theme::CORAL } else { theme::MINT }, p.linked_stale);
    }
    if let Some(cwd) = &p.cwd {
        kv("CWD     ", &shorten_home(cwd), if p.cwd_deleted { theme::CORAL } else { theme::TEXT_SUB }, p.cwd_deleted);
    }

    if row + 2 <= max_row {
        row += 1;
        canvas.text(x, row, w, "\u{2726} Live RSS Trend", theme::LILAC, theme::BG_DEEP, true, false);
        row += 1;
        if row < max_row {
            canvas.draw_sparkline(x, row, w.min(24), &p.history, theme::PINK, theme::BG_DEEP);
            row += 1;
        }
    }

    if row + 2 <= max_row {
        row += 1;
        canvas.text(x, row, w, "\u{2727} Command", theme::LILAC, theme::BG_DEEP, true, false);
        row += 1;
        let chars: Vec<char> = p.cmdline.chars().collect();
        let mut pos = 0;
        while pos < chars.len() && row < max_row {
            let end = (pos + w).min(chars.len());
            let chunk: String = chars[pos..end].iter().collect();
            canvas.text(x, row, w, &chunk, theme::TEXT_DIM, theme::BG_DEEP, false, false);
            pos = end;
            row += 1;
        }
    }
}

fn draw_footer(canvas: &mut Canvas, pad: usize, w: usize, y: usize, st: &UiState<'_>) {
    // Row y: Soft mascot quip strip.
    canvas.fill_rect(0, y, canvas.cols, 1, theme::BG_HEADER);
    let qcol = if st.quip_is_err { theme::CORAL } else { theme::PINK };
    canvas.text(pad, y, w, st.quip, qcol, theme::BG_HEADER, st.quip_is_err, false);

    // Row y+1: Airy, scannable keycap bar (only essential actions; press ? for full guide).
    canvas.fill_rect(0, y + 1, canvas.cols, 1, theme::BG_DEEP);
    let stale_lbl = match st.stale_days {
        Some(d) => format!("stale:{d}d"),
        None => "stale:off".into(),
    };
    let items: Vec<(&str, String)> = match st.tab {
        Tab::Worktrees => vec![
            ("Space", "mark".into()),
            ("p", if st.marked_wt.is_empty() { "purify".into() } else { format!("purify({})", st.marked_wt.len()) }),
            ("P", "sweep".into()),
            ("l", "keep".into()),
            ("t", stale_lbl),
            ("c", "cache".into()),
            ("Tab", "procs".into()),
            ("?", "help".into()),
            ("q", "quit".into()),
        ],
        Tab::Processes => vec![
            ("Space", "mark".into()),
            ("p", "banish".into()),
            ("B", "orphans".into()),
            ("w", "worktree".into()),
            ("f", "filter".into()),
            ("s", "sort".into()),
            ("Tab", "worktrees".into()),
            ("?", "help".into()),
            ("q", "quit".into()),
        ],
    };

    let mut x = pad;
    let max_x = pad + w;
    for (key, desc) in items {
        let need = key.chars().count() + 2 + desc.chars().count() + 3;
        if x + need > max_x {
            break;
        }
        x += canvas.text(x, y + 1, max_x.saturating_sub(x), &format!(" {key} "), theme::PINK, theme::BG_PILL, true, false);
        x += canvas.text(x, y + 1, max_x.saturating_sub(x), &format!(" {desc}  "), theme::TEXT_SUB, theme::BG_DEEP, false, false);
    }
}

fn draw_modal(canvas: &mut Canvas, modal: &Modal, st: &UiState<'_>) {
    let cols = canvas.cols;
    let rows = canvas.rows;
    let mw = (cols.saturating_sub(10)).clamp(48, 72);
    let mh = match modal {
        Modal::Help => 20.min(rows.saturating_sub(2)),
        Modal::SweepMenu { .. } => 16.min(rows.saturating_sub(2)),
        Modal::Purifying(_) => 13.min(rows.saturating_sub(2)),
        Modal::ConfirmPurifyWorktrees { .. } => 16.min(rows.saturating_sub(2)),
        _ => 14.min(rows.saturating_sub(2)),
    };
    let mx = cols.saturating_sub(mw) / 2;
    let my = rows.saturating_sub(mh) / 2;

    let (title, border_col, right) = match modal {
        Modal::SweepMenu { .. } => ("\u{2726} Starlight Sweep \u{2661}", theme::BORDER_FOCUS, "Esc cancel"),
        Modal::Purifying(_) => ("\u{2726} Casting Purification... \u{2661}", theme::BORDER_FOCUS, "working"),
        Modal::Help => ("\u{2726} Cure Quick Guide \u{2661}", theme::BORDER_FOCUS, "any key"),
        Modal::ConfirmBanishProcs { force: true, .. } => ("\u{25c6} Force Banish!", theme::CORAL, "Esc cancel"),
        _ => ("\u{2726} Confirm Purification \u{2661}", theme::BORDER_WARN, "Esc cancel"),
    };

    canvas.draw_box(mx, my, mw, mh, title, right, border_col, theme::GOLD, theme::BG_MODAL);
    let ix = mx + 3;
    let iw = mw.saturating_sub(6);
    let mut r = my + 2;
    let bot = my + mh - 2;
    let dry_tag = if st.dry_run { " [DRY-RUN]" } else { "" };

    match modal {
        Modal::SweepMenu {
            safe_targets,
            stale_targets,
            selected_choice,
            delete_branches,
            kill_attached,
        } => {
            canvas.text(
                ix,
                r,
                iw,
                &format!("Choose what to sweep away:{dry_tag}"),
                theme::TEXT,
                theme::BG_MODAL,
                true,
                false,
            );
            r += 2;

            let safe_bytes: u64 = safe_targets.iter().filter_map(|w| w.total_bytes).sum();
            let stale_bytes: u64 = stale_targets.iter().filter_map(|w| w.total_bytes).sum();
            let all_count = safe_targets.len() + stale_targets.len();
            let all_bytes = safe_bytes + stale_bytes;
            let days = st.stale_days.unwrap_or(7);

            // Choice 1: Safe & Ghost
            let bg0 = if *selected_choice == 0 { theme::BG_SEL } else { theme::BG_MODAL };
            canvas.fill_rect(ix - 1, r, iw + 2, 2, bg0);
            let p0 = if *selected_choice == 0 { "\u{25b8} [1]" } else { "  [1]" };
            canvas.text(
                ix,
                r,
                iw,
                &format!("{p0} \u{2726} Safe & Ghost only   ({} wt · {})", safe_targets.len(), fmt_bytes(safe_bytes)),
                theme::MINT,
                bg0,
                *selected_choice == 0,
                false,
            );
            canvas.text(
                ix + 6,
                r + 1,
                iw.saturating_sub(6),
                "Clean & merged worktrees + missing ghosts only",
                theme::TEXT_SUB,
                bg0,
                false,
                false,
            );
            r += 3;

            // Choice 2: Safe + Ghost + Stale
            let bg1 = if *selected_choice == 1 { theme::BG_SEL } else { theme::BG_MODAL };
            canvas.fill_rect(ix - 1, r, iw + 2, 2, bg1);
            let p1 = if *selected_choice == 1 { "\u{25b8} [2]" } else { "  [2]" };
            canvas.text(
                ix,
                r,
                iw,
                &format!(
                    "{p1} \u{2606} Safe + Stale {days}d+  ({all_count} wt · {})",
                    fmt_bytes(all_bytes)
                ),
                theme::PEACH,
                bg1,
                *selected_choice == 1,
                false,
            );
            canvas.text(
                ix + 6,
                r + 1,
                iw.saturating_sub(6),
                &format!(
                    "Also clears {} old worktree(s) ({days}d+) · pinned stay safe",
                    stale_targets.len()
                ),
                theme::TEXT_SUB,
                bg1,
                false,
                false,
            );
            r += 3;

            if r < bot {
                let mb = if *delete_branches { "[x]" } else { "[ ]" };
                let mk = if *kill_attached { "[x]" } else { "[ ]" };
                canvas.text(
                    ix,
                    r,
                    iw,
                    &format!("{mb} [b] delete merged branches    {mk} [p] banish stray procs"),
                    theme::LILAC,
                    theme::BG_MODAL,
                    false,
                    false,
                );
            }

            canvas.text(
                ix,
                bot,
                iw,
                "[1 / 2 / Enter] Cast Starlight Sweep!    [Esc] Cancel",
                theme::PINK,
                theme::BG_MODAL,
                true,
                false,
            );
        }

        Modal::ConfirmPurifyWorktrees {
            title: headline,
            targets,
            delete_branches,
            kill_attached,
        } => {
            let total_disk: u64 = targets.iter().filter_map(|w| w.total_bytes).sum();
            let total_procs: usize = targets.iter().map(|w| w.attached_pids.len()).sum();
            let total_ram: u64 = targets.iter().map(|w| w.attached_ram).sum();
            let recent_risks = targets.iter().filter(|w| w.tier == Tier::Review).count();
            let stale_n = targets.iter().filter(|w| w.tier == Tier::Stale).count();

            canvas.text(ix, r, iw, &format!("{headline}{dry_tag}"), theme::TEXT, theme::BG_MODAL, true, false);
            r += 1;

            if recent_risks > 0 {
                canvas.text(
                    ix,
                    r,
                    iw,
                    &format!("\u{25c6} Caution: includes {recent_risks} recent unmerged/dirty worktree(s)!"),
                    theme::CORAL,
                    theme::BG_MODAL,
                    true,
                    false,
                );
            } else if stale_n > 0 {
                canvas.text(
                    ix,
                    r,
                    iw,
                    &format!("\u{2606} Reclaims ~{} disk ({stale_n} stale old worktree(s) included).", fmt_bytes(total_disk)),
                    theme::PEACH,
                    theme::BG_MODAL,
                    false,
                    false,
                );
            } else {
                canvas.text(
                    ix,
                    r,
                    iw,
                    &format!("\u{2726} All clean & merged! Reclaims ~{} disk.", fmt_bytes(total_disk)),
                    theme::MINT,
                    theme::BG_MODAL,
                    false,
                    false,
                );
            }
            r += 2;

            for wt in targets.iter().take(5) {
                if r + 2 >= bot {
                    break;
                }
                let sz = wt.total_bytes.map(fmt_bytes).unwrap_or_else(|| "-".into());
                let age = fmt_age(wt.age_seconds(st.now_epoch));
                let line = format!(
                    "  {} {:<18} {:<16} {:>6}  {:>4}",
                    wt.tier.badge(),
                    wt.dir_name(),
                    wt.reason_summary(),
                    sz,
                    age
                );
                canvas.text(ix, r, iw, &line, tier_color(wt.tier), theme::BG_MODAL, false, false);
                r += 1;
            }
            if targets.len() > 5 && r + 2 < bot {
                canvas.text(
                    ix,
                    r,
                    iw,
                    &format!("  ... and {} more", targets.len() - 5),
                    theme::TEXT_DIM,
                    theme::BG_MODAL,
                    false,
                    false,
                );
            }

            let mb = if *delete_branches { "[x]" } else { "[ ]" };
            let mut opts_line = format!("{mb} [b] delete merged branches");
            if total_procs > 0 {
                let mk = if *kill_attached { "[x]" } else { "[ ]" };
                opts_line.push_str(&format!("   {mk} [k] banish {total_procs} proc ({})", fmt_bytes(total_ram)));
            }
            if bot >= my + 4 {
                canvas.text(ix, bot - 1, iw, &opts_line, theme::LILAC, theme::BG_MODAL, false, false);
            }
            canvas.text(
                ix,
                bot,
                iw,
                "[y / Enter] Confirm Purification!    [n / Esc] Cancel",
                theme::PINK,
                theme::BG_MODAL,
                true,
                false,
            );
        }

        Modal::ConfirmPolishCaches { wt } => {
            canvas.text(
                ix,
                r,
                iw,
                &format!("\u{273f} Polish caches in {}?{dry_tag}", wt.dir_name()),
                theme::TEXT,
                theme::BG_MODAL,
                true,
                false,
            );
            r += 1;
            canvas.text(
                ix,
                r,
                iw,
                &format!("Source files & git history stay untouched · reclaims ~{}.", fmt_bytes(wt.cache_bytes())),
                theme::MINT,
                theme::BG_MODAL,
                false,
                false,
            );
            r += 2;
            for c in wt.caches.iter().take(5) {
                if r >= bot {
                    break;
                }
                canvas.text(ix, r, iw, &format!("  \u{2727} {}  ({})", c.name, fmt_bytes(c.bytes)), theme::GOLD, theme::BG_MODAL, false, false);
                r += 1;
            }
            canvas.text(ix, bot, iw, "[y / Enter] Polish Caches!    [n / Esc] Cancel", theme::PINK, theme::BG_MODAL, true, false);
        }

        Modal::ConfirmBanishProcs { targets, force } => {
            let total_ram: u64 = targets.iter().map(|p| p.rss_bytes).sum();
            let sig = if *force { "SIGKILL" } else { "SIGTERM" };
            canvas.text(
                ix,
                r,
                iw,
                &format!("Banish {} process(es) with {sig} (~{} RAM)?{dry_tag}", targets.len(), fmt_bytes(total_ram)),
                theme::TEXT,
                theme::BG_MODAL,
                true,
                false,
            );
            r += 2;
            for p in targets.iter().take(5) {
                if r >= bot {
                    break;
                }
                let line = format!("  {} {} (PID {})  ·  {}", p.severity.badge(), p.name, p.pid, fmt_bytes(p.rss_bytes));
                canvas.text(ix, r, iw, &line, proc_sev_color(p.severity), theme::BG_MODAL, false, false);
                r += 1;
            }
            if targets.len() > 5 && r < bot {
                canvas.text(ix, r, iw, &format!("  ... and {} more", targets.len() - 5), theme::TEXT_DIM, theme::BG_MODAL, false, false);
            }
            canvas.text(ix, bot, iw, "[y / Enter] Banish!    [n / Esc] Cancel", theme::PINK, theme::BG_MODAL, true, false);
        }

        Modal::Purifying(prog) => {
            let spin = ['\u{2726}', '\u{2727}', '\u{22c6}', '\u{2736}'][(st.anim_t * 10.0) as usize % 4];
            let ratio = if prog.total == 0 {
                1.0
            } else {
                prog.done as f32 / prog.total as f32
            };
            let pct = (ratio * 100.0).round() as u32;

            canvas.text(ix, r, iw, &format!("{spin} {}", prog.title), theme::PINK, theme::BG_MODAL, true, false);
            r += 2;

            let cur_txt = format!(
                "{}/{}  \u{25b8}  {}",
                (prog.done + 1).min(prog.total.max(1)),
                prog.total.max(1),
                prog.current
            );
            canvas.text(ix, r, iw, &cur_txt, theme::TEXT, theme::BG_MODAL, true, false);
            r += 1;

            let bar_w = iw.saturating_sub(7);
            canvas.draw_progress(ix, r, bar_w, ratio, theme::PINK, theme::BORDER_SOFT, theme::BG_MODAL);
            canvas.text_right(ix + bar_w + 1, r, 5, &format!("{pct:3}%"), theme::GOLD, theme::BG_MODAL, true, false);
            r += 2;

            let mut reclaimed = format!("\u{2661} Reclaimed so far: {} disk", fmt_bytes(prog.freed_disk));
            if prog.freed_ram > 0 {
                reclaimed.push_str(&format!(" · {} RAM", fmt_bytes(prog.freed_ram)));
            }
            canvas.text(ix, r, iw, &reclaimed, theme::MINT, theme::BG_MODAL, false, false);
            r += 1;

            if !prog.completed.is_empty() && r <= bot {
                let recent: String = prog
                    .completed
                    .iter()
                    .rev()
                    .take(4)
                    .map(|n| format!("\u{2713} {n}"))
                    .collect::<Vec<_>>()
                    .join("   ");
                canvas.text(ix, r, iw, &recent, theme::TEXT_DIM, theme::BG_MODAL, false, false);
            }
        }

        Modal::Help => {
            let lines = [
                ("\u{2726} Worktree Groups:", theme::PINK, true),
                ("  \u{2726} Ready   — clean & merged, or missing ghost dirs", theme::MINT, false),
                ("  \u{2606} Stale   — unmerged/dirty but older than threshold [t]", theme::PEACH, false),
                ("  \u{2727} Recent  — touched recently; inspect before clearing", theme::GOLD, false),
                ("  \u{2661} Home    — main worktree or pinned/kept with [l]", theme::SKY, false),
                ("", theme::TEXT, false),
                ("\u{2726} Fast Triage Controls:", theme::PINK, true),
                ("  Space       Toggle mark on row & advance cursor", theme::TEXT_SUB, false),
                ("  m / M / u   Mark all Safe / Mark all Stale / Clear marks", theme::TEXT_SUB, false),
                ("  p / Enter   Purify marked items (or current row)", theme::TEXT_SUB, false),
                ("  P           Open Starlight Sweep (1: Safe, 2: +Stale)", theme::TEXT_SUB, false),
                ("  t           Cycle Stale age cutoff (3d / 7d / 14d / 30d / off)", theme::TEXT_SUB, false),
                ("  l           Pin/Keep worktree (git worktree lock)", theme::TEXT_SUB, false),
                ("  c / w       Polish build caches / Jump worktree <-> proc", theme::TEXT_SUB, false),
                ("  f / s / /   Filter / Sort / Search   ·   a all-repos  r rescan", theme::TEXT_SUB, false),
            ];
            for (txt, col, bold) in lines {
                if r >= bot {
                    break;
                }
                canvas.text(ix, r, iw, txt, col, theme::BG_MODAL, bold, false);
                r += 1;
            }
            canvas.text(ix, bot, iw, "Press any key to close \u{2661}", theme::GOLD, theme::BG_MODAL, true, false);
        }
    }
}

pub fn purity_color(purity: f32) -> Rgb {
    if purity >= 0.75 {
        theme::MINT
    } else if purity >= 0.45 {
        theme::GOLD
    } else {
        theme::CORAL
    }
}

fn tier_color(t: Tier) -> Rgb {
    match t {
        Tier::Ghost => theme::CORAL,
        Tier::Safe => theme::MINT,
        Tier::Stale => theme::PEACH,
        Tier::Review => theme::GOLD,
        Tier::Active => theme::SKY,
    }
}

fn proc_sev_color(s: ProcSeverity) -> Rgb {
    match s {
        ProcSeverity::Orphan => theme::CORAL,
        ProcSeverity::Bloated => theme::HOT_PINK,
        ProcSeverity::Warm => theme::GOLD,
        ProcSeverity::Light => theme::MINT,
    }
}
