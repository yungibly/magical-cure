//! Formatting helpers and Purity Score calculation.

use crate::proc::{MemInfo, ProcInfo, ProcSeverity};
use crate::worktree::{Tier, WorktreeInfo};

pub fn fmt_bytes(b: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let v = b as f64;
    if v >= TIB {
        format!("{:.1}T", v / TIB)
    } else if v >= GIB {
        format!("{:.1}G", v / GIB)
    } else if v >= MIB {
        if v >= 100.0 * MIB {
            format!("{:.0}M", v / MIB)
        } else {
            format!("{:.1}M", v / MIB)
        }
    } else if v >= KIB {
        format!("{:.0}K", v / KIB)
    } else {
        format!("{b}B")
    }
}

pub fn fmt_signed_bytes(delta: i64) -> String {
    if delta == 0 {
        return "0".into();
    }
    let sign = if delta > 0 { "+" } else { "-" };
    format!("{sign}{}", fmt_bytes(delta.unsigned_abs()))
}

pub fn fmt_age(secs: i64) -> String {
    if secs <= 0 {
        return "-".into();
    }
    let s = secs as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else if s < 86400 * 60 {
        format!("{}d", s / 86400)
    } else {
        format!("{}mo", s / (86400 * 30))
    }
}

pub fn fmt_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d{}h", secs / 86400, (secs % 86400) / 3600)
    }
}

pub fn shorten_home(path: &std::path::Path) -> String {
    let s = path.display().to_string();
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() && s.starts_with(&home) {
            return format!("~{}", &s[home.len()..]);
        }
    }
    s
}

/// Compute overall workspace/machine Purity Score in `[0.05, 1.0]`.
pub fn compute_purity(worktrees: &[WorktreeInfo], procs: &[ProcInfo], mem: MemInfo) -> f32 {
    let mut score = 1.0f32;

    let ghosts = worktrees.iter().filter(|w| w.tier == Tier::Ghost).count();
    let safe = worktrees.iter().filter(|w| w.tier == Tier::Safe).count();
    let stale = worktrees.iter().filter(|w| w.tier == Tier::Stale).count();
    let review = worktrees.iter().filter(|w| w.tier == Tier::Review).count();
    let cache_gib = worktrees.iter().map(|w| w.cache_bytes()).sum::<u64>() as f32
        / (1024.0 * 1024.0 * 1024.0);

    score -= (ghosts as f32 * 0.08).min(0.24);
    score -= (safe as f32 * 0.09).min(0.28);
    score -= (stale as f32 * 0.07).min(0.28);
    score -= (review as f32 * 0.02).min(0.10);
    score -= (cache_gib * 0.025).min(0.16);

    let orphans = procs.iter().filter(|p| p.severity == ProcSeverity::Orphan).count();
    let bloated = procs.iter().filter(|p| p.severity == ProcSeverity::Bloated).count();
    score -= (orphans as f32 * 0.14).min(0.35);
    score -= (bloated as f32 * 0.07).min(0.24);

    let ram_ratio = mem.used_ratio();
    if ram_ratio > 0.60 {
        score -= (ram_ratio - 0.60) * 0.75;
    }

    score.clamp(0.05, 1.0)
}

pub fn purity_rank(purity: f32) -> &'static str {
    let pct = (purity * 100.0).round() as u32;
    match pct {
        90..=100 => "\u{2726} Radiant Starlight! \u{2661}",
        70..=89 => "\u{273f} Sparkling Clear~",
        45..=69 => "\u{2727} Getting Cluttered...",
        20..=44 => "\u{25c6} Gloom Spreading!",
        _ => "\u{2715} Crisis! Purify Now!",
    }
}
