//! Git worktree discovery, parallel inspection, age-aware triage, and safe purification.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Directories skipped while searching for git repos.
const SKIP_SCAN_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "vendor",
    ".cache",
    ".cargo",
    ".rustup",
    ".next",
    ".nuxt",
    ".turbo",
    ".zig-cache",
    "zig-out",
    "snaps",
];

/// Heavy build/dependency cache directories that can be safely "polished" without touching source.
const CACHE_DIR_NAMES: &[&str] = &[
    "target",
    "node_modules",
    ".next",
    ".nuxt",
    ".turbo",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "dist",
    "zig-out",
    ".zig-cache",
    ".parcel-cache",
    ".svelte-kit",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Directory deleted / prunable metadata only.
    Ghost = 0,
    /// Linked, clean, merged/even, unlocked: safe to purify.
    Safe = 1,
    /// Unmerged/dirty linked worktree untouched longer than stale threshold (default 7d).
    Stale = 2,
    /// Recently touched unmerged or uncommitted worktree worth reviewing.
    Review = 3,
    /// Main worktree, bare repo, locked/kept worktree, or freshly created clean worktree.
    Active = 4,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Ghost => "Ghost",
            Tier::Safe => "Safe",
            Tier::Stale => "Stale",
            Tier::Review => "Recent",
            Tier::Active => "Active",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Tier::Ghost => "\u{2715}",  // ✕
            Tier::Safe => "\u{2726}",   // ✦
            Tier::Stale => "\u{2606}",  // ☆
            Tier::Review => "\u{2727}", // ✧
            Tier::Active => "\u{2661}", // ♡
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeState {
    BaseBranch,
    Merged,
    PatchMerged,
    Even,
    Unmerged(usize),
    DetachedMerged,
    DetachedUnmerged(usize),
    Unborn,
    Unknown,
}

impl MergeState {
    pub fn short(self) -> String {
        match self {
            MergeState::BaseBranch => "base".into(),
            MergeState::Merged => "merged".into(),
            MergeState::PatchMerged => "patch-merged".into(),
            MergeState::Even => "even".into(),
            MergeState::Unmerged(n) => format!("+{n} unmerged"),
            MergeState::DetachedMerged => "detached(ok)".into(),
            MergeState::DetachedUnmerged(n) => format!("detached(+{n})"),
            MergeState::Unborn => "no commits".into(),
            MergeState::Unknown => "missing".into(),
        }
    }

    pub fn is_safely_merged(self) -> bool {
        matches!(
            self,
            MergeState::Merged
                | MergeState::PatchMerged
                | MergeState::Even
                | MergeState::DetachedMerged
        )
    }

    pub fn unmerged_count(self) -> usize {
        match self {
            MergeState::Unmerged(n) | MergeState::DetachedUnmerged(n) => n,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CacheDir {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct WorktreeInfo {
    pub repo_name: String,
    pub main_path: PathBuf,
    pub base_branch: String,
    pub path: PathBuf,
    pub head_sha: String,
    pub branch: Option<String>,
    pub is_main: bool,
    pub is_bare: bool,
    pub is_detached: bool,
    pub exists: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub merge_state: MergeState,
    pub behind_base: usize,
    pub ahead_upstream: usize,
    pub staged: usize,
    pub modified: usize,
    pub untracked: usize,
    pub conflicts: usize,
    pub status_lines: Vec<String>,
    pub unmerged_commits: Vec<String>,
    pub diff_stat: Vec<String>,
    pub last_active_epoch: i64,
    pub total_bytes: Option<u64>,
    pub caches: Vec<CacheDir>,
    pub tier: Tier,
    /// PIDs of live dev processes matched to this worktree (filled by proc tracker).
    pub attached_pids: Vec<u32>,
    pub attached_ram: u64,
}

impl WorktreeInfo {
    pub fn is_dirty(&self) -> bool {
        self.staged + self.modified + self.untracked + self.conflicts > 0
    }

    pub fn dirty_total(&self) -> usize {
        self.staged + self.modified + self.untracked + self.conflicts
    }

    pub fn cache_bytes(&self) -> u64 {
        self.caches.iter().map(|c| c.bytes).sum()
    }

    pub fn can_remove(&self) -> bool {
        !self.is_main && !self.is_bare
    }

    pub fn needs_force_remove(&self) -> bool {
        self.tier != Tier::Ghost
            && (self.is_dirty() || self.merge_state.unmerged_count() > 0 || self.locked.is_some())
    }

    pub fn display_branch(&self) -> String {
        if self.is_bare {
            "(bare)".into()
        } else if let Some(b) = &self.branch {
            b.clone()
        } else if self.head_sha.len() >= 7 {
            format!("@{}", &self.head_sha[..7])
        } else {
            "(detached)".into()
        }
    }

    pub fn dir_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string()
    }

    pub fn reason_summary(&self) -> String {
        if self.tier == Tier::Ghost {
            return "missing dir".into();
        }
        let mut parts = Vec::new();
        if self.is_main {
            parts.push("home base".into());
        }
        if let Some(reason) = &self.locked {
            if reason.is_empty() {
                parts.push("kept".into());
            } else {
                parts.push(format!("kept:{reason}"));
            }
        }
        match self.merge_state {
            MergeState::Unmerged(n) | MergeState::DetachedUnmerged(n) => {
                parts.push(format!("+{n} commit{}", if n == 1 { "" } else { "s" }));
            }
            MergeState::Merged if !self.is_main => parts.push("merged".into()),
            MergeState::PatchMerged if !self.is_main => parts.push("patch-merged".into()),
            MergeState::Even if !self.is_main => parts.push("even".into()),
            MergeState::DetachedMerged if !self.is_main => parts.push("detached".into()),
            MergeState::Unborn => parts.push("no commits".into()),
            _ => {}
        }
        if self.conflicts > 0 {
            parts.push(format!("{} conflict", self.conflicts));
        }
        let edited = self.staged + self.modified;
        if edited > 0 {
            parts.push(format!("{edited} edited"));
        }
        if self.untracked > 0 {
            parts.push(format!("{} new", self.untracked));
        }
        if parts.is_empty() {
            "clean".into()
        } else {
            parts.join(" · ")
        }
    }

    pub fn age_seconds(&self, now_epoch: i64) -> i64 {
        if self.last_active_epoch <= 0 {
            return 0;
        }
        (now_epoch - self.last_active_epoch).max(0)
    }

    /// Reclassify worktree tier using the user's `stale_days` threshold (None = disable Stale tier).
    pub fn recompute_tier(&mut self, now_epoch: i64, stale_days: Option<u64>) {
        if !self.exists || self.prunable.is_some() {
            self.tier = Tier::Ghost;
            self.total_bytes = Some(0);
            return;
        }
        if self.is_main || self.is_bare {
            self.tier = Tier::Active;
            return;
        }
        // Locked worktrees are explicitly pinned/kept by the user so sweeps never touch them!
        if self.locked.is_some() {
            self.tier = Tier::Active;
            return;
        }
        if self.is_dirty()
            || self.merge_state.unmerged_count() > 0
            || matches!(self.merge_state, MergeState::Unborn | MergeState::Unknown)
        {
            if let Some(days) = stale_days {
                let cutoff = (days as i64) * 86_400;
                if self.last_active_epoch > 0 && self.age_seconds(now_epoch) >= cutoff {
                    self.tier = Tier::Stale;
                    return;
                }
            }
            self.tier = Tier::Review;
            return;
        }
        if self.merge_state.is_safely_merged() {
            if self.merge_state == MergeState::Even && self.age_seconds(now_epoch) < 1800 {
                self.tier = Tier::Active;
            } else {
                self.tier = Tier::Safe;
            }
        } else {
            self.tier = Tier::Review;
        }
    }
}

#[derive(Clone, Debug)]
pub struct SizeUpdate {
    pub path: PathBuf,
    pub total_bytes: u64,
    pub caches: Vec<CacheDir>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    Triage,
    DiskSize,
    Age,
    Name,
}

impl SortMode {
    pub fn next(self) -> Self {
        match self {
            SortMode::Triage => SortMode::DiskSize,
            SortMode::DiskSize => SortMode::Age,
            SortMode::Age => SortMode::Name,
            SortMode::Name => SortMode::Triage,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortMode::Triage => "Grouped",
            SortMode::DiskSize => "Size",
            SortMode::Age => "Oldest",
            SortMode::Name => "Name",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    All,
    Purifiable,
    StaleAndSafe,
    Recent,
    HeavyCache,
}

impl FilterMode {
    pub fn next(self) -> Self {
        match self {
            FilterMode::All => FilterMode::StaleAndSafe,
            FilterMode::StaleAndSafe => FilterMode::Purifiable,
            FilterMode::Purifiable => FilterMode::Recent,
            FilterMode::Recent => FilterMode::HeavyCache,
            FilterMode::HeavyCache => FilterMode::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FilterMode::All => "All",
            FilterMode::StaleAndSafe => "Safe + Stale",
            FilterMode::Purifiable => "Safe Only",
            FilterMode::Recent => "Recent Work",
            FilterMode::HeavyCache => "Heavy Caches",
        }
    }

    pub fn matches(self, wt: &WorktreeInfo) -> bool {
        match self {
            FilterMode::All => true,
            FilterMode::StaleAndSafe => matches!(wt.tier, Tier::Ghost | Tier::Safe | Tier::Stale),
            FilterMode::Purifiable => matches!(wt.tier, Tier::Ghost | Tier::Safe),
            FilterMode::Recent => wt.tier == Tier::Review,
            FilterMode::HeavyCache => wt.cache_bytes() >= 10 * 1024 * 1024 || !wt.caches.is_empty(),
        }
    }
}

pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn canonical_common_dir(repo_dir: &Path) -> Option<PathBuf> {
    if let Some(s) = git_out(repo_dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) {
        let p = PathBuf::from(s.trim());
        return Some(fs::canonicalize(&p).unwrap_or(p));
    }
    let s = git_out(repo_dir, &["rev-parse", "--git-common-dir"])?;
    let raw = PathBuf::from(s.trim());
    let abs = if raw.is_absolute() { raw } else { repo_dir.join(raw) };
    Some(fs::canonicalize(&abs).unwrap_or(abs))
}

fn walk_for_repos(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<PathBuf>) {
    if depth > max_depth {
        return;
    }
    if dir.join(".git").exists() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') || SKIP_SCAN_DIRS.contains(&name_str) {
            continue;
        }
        walk_for_repos(&entry.path(), depth + 1, max_depth, out);
    }
}

/// Discover unique git repositories from CLI roots (or CWD).
pub fn discover_repo_dirs(roots: &[PathBuf], scan_all: bool) -> Vec<(PathBuf, PathBuf)> {
    let mut candidates = Vec::new();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    if roots.is_empty() {
        let in_repo = git_out(&cwd, &["rev-parse", "--show-toplevel"]).map(|s| PathBuf::from(s.trim()));
        if scan_all {
            let scan_root = match &in_repo {
                Some(top) => top.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| cwd.clone()),
                None => cwd.clone(),
            };
            walk_for_repos(&scan_root, 0, 3, &mut candidates);
            if let Some(top) = in_repo {
                candidates.push(top);
            }
        } else if let Some(top) = in_repo {
            candidates.push(top);
        } else {
            walk_for_repos(&cwd, 0, 3, &mut candidates);
        }
    } else {
        for r in roots {
            let joined = if r.is_absolute() { r.clone() } else { cwd.join(r) };
            let root = fs::canonicalize(&joined).unwrap_or(joined);
            if root.join(".git").exists() {
                candidates.push(root);
            } else if let Some(top) = git_out(&root, &["rev-parse", "--show-toplevel"]) {
                candidates.push(PathBuf::from(top.trim()));
            } else {
                walk_for_repos(&root, 0, 3, &mut candidates);
            }
        }
    }

    let mut seen = HashSet::new();
    let mut repos = Vec::new();
    for c in candidates {
        if let Some(common) = canonical_common_dir(&c) {
            if seen.insert(common.clone()) {
                repos.push((c, common));
            }
        }
    }
    repos
}

#[derive(Default)]
struct RawWorktree {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    detached: bool,
    bare: bool,
    locked: Option<String>,
    prunable: Option<String>,
}

fn parse_porcelain(text: &str) -> Vec<RawWorktree> {
    let mut list = Vec::new();
    let mut cur: Option<RawWorktree> = None;

    for line in text.lines() {
        if line.trim().is_empty() {
            if let Some(wt) = cur.take() {
                if !wt.path.as_os_str().is_empty() {
                    list.push(wt);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(wt) = cur.take() {
                if !wt.path.as_os_str().is_empty() {
                    list.push(wt);
                }
            }
            cur = Some(RawWorktree {
                path: PathBuf::from(rest),
                ..Default::default()
            });
            continue;
        }
        let Some(wt) = cur.as_mut() else {
            continue;
        };
        if let Some(rest) = line.strip_prefix("HEAD ") {
            wt.head = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            let b = rest.trim().strip_prefix("refs/heads/").unwrap_or(rest.trim());
            wt.branch = Some(b.to_string());
        } else if line == "detached" {
            wt.detached = true;
        } else if line == "bare" {
            wt.bare = true;
        } else if line == "locked" {
            wt.locked = Some(String::new());
        } else if let Some(rest) = line.strip_prefix("locked ") {
            wt.locked = Some(rest.trim().to_string());
        } else if line == "prunable" {
            wt.prunable = Some(String::new());
        } else if let Some(rest) = line.strip_prefix("prunable ") {
            wt.prunable = Some(rest.trim().to_string());
        }
    }
    if let Some(wt) = cur {
        if !wt.path.as_os_str().is_empty() {
            list.push(wt);
        }
    }
    list
}

fn detect_base_refs(repo_dir: &Path, main_branch: Option<&str>) -> (String, Vec<(String, String)>) {
    let mut refs: Vec<(String, String)> = Vec::new();
    let mut primary = None;

    let mut try_push = |name: String| {
        if refs.iter().any(|(r, _)| r == &name) {
            return false;
        }
        if let Some(sha) = git_out(repo_dir, &["rev-parse", "--verify", "--quiet", &name]) {
            let sha = sha.trim().to_string();
            if !sha.is_empty() {
                refs.push((name, sha));
                return true;
            }
        }
        false
    };

    if let Some(sym) = git_out(repo_dir, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]) {
        let trimmed = sym.trim();
        if let Some(short) = trimmed.strip_prefix("refs/remotes/origin/") {
            if try_push(short.to_string()) {
                primary = Some(short.to_string());
            }
            let origin_ref = format!("origin/{short}");
            if try_push(origin_ref.clone()) && primary.is_none() {
                primary = Some(origin_ref);
            }
        }
    }

    for cand in ["main", "master", "trunk", "develop"] {
        let mut found = false;
        if git_ok(repo_dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{cand}")])
            && try_push(cand.to_string())
        {
            if primary.is_none() {
                primary = Some(cand.to_string());
            }
            found = true;
        }
        let origin_ref = format!("origin/{cand}");
        if git_ok(repo_dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{origin_ref}")])
            && try_push(origin_ref.clone())
        {
            if primary.is_none() {
                primary = Some(origin_ref);
            }
            found = true;
        }
        if found {
            break;
        }
    }

    if primary.is_none() {
        if let Some(mb) = main_branch {
            if try_push(mb.to_string()) {
                primary = Some(mb.to_string());
            }
        }
    }

    (primary.unwrap_or_else(|| "main".into()), refs)
}

fn file_mtime_epoch(p: &Path) -> i64 {
    fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct InspectJob {
    repo_name: String,
    main_path: PathBuf,
    base_name: String,
    base_refs: Vec<(String, String)>,
    raw: RawWorktree,
    is_main: bool,
}

fn inspect_worktree(job: InspectJob, now: i64, stale_days: Option<u64>) -> WorktreeInfo {
    let exists = job.raw.path.exists();
    let mut info = WorktreeInfo {
        repo_name: job.repo_name,
        main_path: job.main_path,
        base_branch: job.base_name.clone(),
        path: job.raw.path,
        head_sha: job.raw.head,
        branch: job.raw.branch,
        is_main: job.is_main,
        is_bare: job.raw.bare,
        is_detached: job.raw.detached,
        exists,
        locked: job.raw.locked,
        prunable: job.raw.prunable,
        merge_state: MergeState::Unknown,
        behind_base: 0,
        ahead_upstream: 0,
        staged: 0,
        modified: 0,
        untracked: 0,
        conflicts: 0,
        status_lines: Vec::new(),
        unmerged_commits: Vec::new(),
        diff_stat: Vec::new(),
        last_active_epoch: 0,
        total_bytes: None,
        caches: Vec::new(),
        tier: Tier::Active,
        attached_pids: Vec::new(),
        attached_ram: 0,
    };

    if !exists || info.is_bare {
        info.recompute_tier(now, stale_days);
        return info;
    }

    // 1. Working tree status (include submodules so dirty submodules are never silently lost).
    if let Some(st) = git_out(
        &info.path,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    ) {
        for line in st.lines() {
            if line.len() < 3 {
                continue;
            }
            let bytes = line.as_bytes();
            let (x, y) = (bytes[0] as char, bytes[1] as char);
            let is_conflict = matches!(
                (x, y),
                ('D', 'D') | ('A', 'U') | ('U', 'D') | ('U', 'A') | ('D', 'U') | ('A', 'A') | ('U', 'U')
            );
            if is_conflict {
                info.conflicts += 1;
            } else if x == '?' && y == '?' {
                info.untracked += 1;
            } else {
                if x != ' ' && x != '?' {
                    info.staged += 1;
                }
                if y != ' ' && y != '?' {
                    info.modified += 1;
                }
            }
            if info.status_lines.len() < 24 {
                // Track latest mtime of actual dirty files so recent edits stay in Recent Work!
                let rel = line[3..].trim().trim_matches('"');
                if let Some(path_part) = rel.split(" -> ").last() {
                    info.last_active_epoch = info.last_active_epoch.max(file_mtime_epoch(&info.path.join(path_part)));
                }
                info.status_lines.push(line.to_string());
            }
        }
    }

    // 2. Last commit timestamp + worktree root mtime.
    if let Some(ts) = git_out(&info.path, &["log", "-1", "--format=%ct"]) {
        if let Ok(t) = ts.trim().parse::<i64>() {
            info.last_active_epoch = info.last_active_epoch.max(t);
        }
    }
    info.last_active_epoch = info.last_active_epoch.max(file_mtime_epoch(&info.path));

    // 3. Unborn HEAD check (empty repo with no commits).
    if info.head_sha.is_empty() && !git_ok(&info.path, &["rev-parse", "--verify", "--quiet", "HEAD"]) {
        info.merge_state = MergeState::Unborn;
        info.recompute_tier(now, stale_days);
        return info;
    }

    // 4. Upstream divergence (only if branch exists).
    if info.branch.is_some() {
        if let Some(up) = git_out(&info.path, &["rev-list", "--left-right", "--count", "@{u}...HEAD"]) {
            let mut parts = up.split_whitespace();
            let _behind_u = parts.next();
            if let Some(ahead_u) = parts.next().and_then(|s| s.parse::<usize>().ok()) {
                info.ahead_upstream = ahead_u;
            }
        }
    }

    // 5. Compare against base branch(es) using a single `--left-right --count` per ref.
    let on_base_branch = info
        .branch
        .as_deref()
        .map(|b| b == job.base_name)
        .unwrap_or(false);

    if on_base_branch {
        info.merge_state = MergeState::BaseBranch;
        if let Some((origin_ref, _)) = job.base_refs.iter().find(|(r, _)| r.starts_with("origin/")) {
            if let Some(cnt) = git_out(&info.path, &["rev-list", "--count", &format!("HEAD..{origin_ref}")]) {
                info.behind_base = cnt.trim().parse().unwrap_or(0);
            }
        }
    } else if !job.base_refs.is_empty() {
        let mut best_ahead = usize::MAX;
        let mut best_behind = 0usize;
        let mut best_ref = job.base_refs[0].0.clone();
        let mut best_sha = job.base_refs[0].1.clone();

        for (bref, bsha) in &job.base_refs {
            if !info.head_sha.is_empty() && info.head_sha == *bsha {
                best_ahead = 0;
                best_behind = 0;
                best_ref = bref.clone();
                best_sha = bsha.clone();
                break;
            }
            if let Some(lr) = git_out(
                &info.path,
                &["rev-list", "--left-right", "--count", &format!("{bref}...HEAD")],
            ) {
                let mut parts = lr.split_whitespace();
                let behind = parts.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let ahead = parts.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(usize::MAX);
                if ahead < best_ahead {
                    best_ahead = ahead;
                    best_behind = behind;
                    best_ref = bref.clone();
                    best_sha = bsha.clone();
                    if ahead == 0 {
                        break;
                    }
                }
            }
        }
        info.behind_base = best_behind;

        if best_ahead == 0 {
            if info.is_detached {
                info.merge_state = MergeState::DetachedMerged;
            } else {
                let same_commit = !info.head_sha.is_empty() && info.head_sha == best_sha;
                info.merge_state = if same_commit {
                    MergeState::Even
                } else {
                    MergeState::Merged
                };
            }
        } else if best_ahead < usize::MAX {
            let mut patch_merged = false;
            if best_ahead <= 40 {
                if let Some(cherry) = git_out(&info.path, &["cherry", &best_ref, "HEAD"]) {
                    let lines: Vec<&str> = cherry.lines().filter(|l| !l.trim().is_empty()).collect();
                    if !lines.is_empty() && lines.iter().all(|l| l.starts_with('-')) {
                        patch_merged = true;
                    }
                }
            }
            if patch_merged {
                info.merge_state = MergeState::PatchMerged;
            } else {
                info.merge_state = if info.is_detached {
                    MergeState::DetachedUnmerged(best_ahead)
                } else {
                    MergeState::Unmerged(best_ahead)
                };
                if let Some(log) = git_out(&info.path, &["log", "--oneline", "-n", "10", &format!("{best_ref}..HEAD")]) {
                    info.unmerged_commits = log.lines().map(|s| s.to_string()).collect();
                }
            }
        }
    }

    // 6. Diff stat preview if dirty.
    if info.staged > 0 || info.modified > 0 {
        if let Some(ds) = git_out(&info.path, &["diff", "HEAD", "--stat=44"]) {
            info.diff_stat = ds.lines().take(8).map(|s| s.to_string()).collect();
        }
    }

    info.recompute_tier(now, stale_days);
    info
}

/// Scan all discovered repos and inspect every worktree in parallel.
pub fn scan_worktrees(roots: &[PathBuf], scan_all: bool, stale_days: Option<u64>) -> Vec<WorktreeInfo> {
    let repos = discover_repo_dirs(roots, scan_all);
    let now = now_epoch();
    let mut jobs = Vec::new();

    for (repo_dir, _common_dir) in repos {
        let Some(porcelain) = git_out(&repo_dir, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        let raw_list = parse_porcelain(&porcelain);
        if raw_list.is_empty() {
            continue;
        }
        let main_path = raw_list[0].path.clone();
        let main_branch = raw_list[0].branch.clone();
        let repo_name = main_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string();
        let (base_name, base_refs) = detect_base_refs(&repo_dir, main_branch.as_deref());

        for (idx, raw) in raw_list.into_iter().enumerate() {
            jobs.push(InspectJob {
                repo_name: repo_name.clone(),
                main_path: main_path.clone(),
                base_name: base_name.clone(),
                base_refs: base_refs.clone(),
                raw,
                is_main: idx == 0,
            });
        }
    }

    if jobs.is_empty() {
        return Vec::new();
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 12)
        .min(jobs.len());

    let queue = Mutex::new(jobs);
    let results = Mutex::new(Vec::new());

    std::thread::scope(|sc| {
        for _ in 0..workers {
            sc.spawn(|| loop {
                let job = {
                    let mut q = queue.lock().unwrap();
                    q.pop()
                };
                let Some(job) = job else {
                    break;
                };
                let wt = inspect_worktree(job, now, stale_days);
                results.lock().unwrap().push(wt);
            });
        }
    });

    let mut out = results.into_inner().unwrap();
    sort_worktrees(&mut out, SortMode::Triage);
    out
}

pub fn sort_worktrees(list: &mut [WorktreeInfo], mode: SortMode) {
    match mode {
        SortMode::Triage => list.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| a.last_active_epoch.cmp(&b.last_active_epoch))
                .then_with(|| b.total_bytes.unwrap_or(0).cmp(&a.total_bytes.unwrap_or(0)))
                .then_with(|| a.path.cmp(&b.path))
        }),
        SortMode::DiskSize => list.sort_by(|a, b| {
            b.total_bytes
                .unwrap_or(0)
                .cmp(&a.total_bytes.unwrap_or(0))
                .then_with(|| a.tier.cmp(&b.tier))
        }),
        SortMode::Age => list.sort_by(|a, b| {
            a.last_active_epoch
                .cmp(&b.last_active_epoch)
                .then_with(|| a.tier.cmp(&b.tier))
        }),
        SortMode::Name => list.sort_by(|a, b| {
            a.repo_name
                .cmp(&b.repo_name)
                .then_with(|| a.display_branch().cmp(&b.display_branch()))
                .then_with(|| a.path.cmp(&b.path))
        }),
    }
}

/// Pure-Rust non-symlink-following directory size calculator.
fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                if let Ok(md) = entry.metadata() {
                    total = total.saturating_add(md.len());
                }
            } else if ft.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

/// Measure total disk usage and detect cleanable heavy cache dirs inside a worktree.
/// Any directories in `skip_roots` (e.g. nested `.claude/worktrees/*` inside a main repo) are skipped.
pub fn measure_worktree_disk(path: &Path, skip_roots: &[PathBuf]) -> SizeUpdate {
    if !path.exists() {
        return SizeUpdate {
            path: path.to_path_buf(),
            total_bytes: 0,
            caches: Vec::new(),
        };
    }
    let skip_set: HashSet<PathBuf> = skip_roots
        .iter()
        .filter(|p| p.as_path() != path && p.starts_with(path))
        .cloned()
        .collect();
    let mut total_bytes = 0u64;
    let mut caches = Vec::new();
    let mut stack = vec![(path.to_path_buf(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ft.is_file() {
                if let Ok(md) = entry.metadata() {
                    total_bytes = total_bytes.saturating_add(md.len());
                }
            } else if ft.is_dir() {
                if skip_set.contains(&p) {
                    continue;
                }
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str == ".git" {
                    total_bytes = total_bytes.saturating_add(dir_size(&p));
                    continue;
                }
                if depth <= 2 && CACHE_DIR_NAMES.contains(&name_str.as_ref()) {
                    let sz = dir_size(&p);
                    total_bytes = total_bytes.saturating_add(sz);
                    if sz > 0 {
                        let rel = p
                            .strip_prefix(path)
                            .map(|r| r.display().to_string())
                            .unwrap_or_else(|_| name_str.to_string());
                        caches.push(CacheDir {
                            name: rel,
                            path: p,
                            bytes: sz,
                        });
                    }
                } else {
                    stack.push((p, depth + 1));
                }
            }
        }
    }

    caches.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    SizeUpdate {
        path: path.to_path_buf(),
        total_bytes,
        caches,
    }
}

/// Spawn a parallel background worker pool that measures worktree disk sizes without blocking UI.
pub fn spawn_disk_scanner(paths: Vec<PathBuf>, all_roots: Vec<PathBuf>, tx: Sender<SizeUpdate>) {
    if paths.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 6)
            .min(paths.len());
        let queue = Mutex::new(paths);
        let all_roots = &all_roots;
        let tx = &tx;
        std::thread::scope(|sc| {
            for _ in 0..workers {
                sc.spawn(|| loop {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        q.pop()
                    };
                    let Some(p) = next else {
                        break;
                    };
                    let upd = measure_worktree_disk(&p, all_roots);
                    if tx.send(upd).is_err() {
                        break;
                    }
                });
            }
        });
    });
}

#[derive(Clone, Debug)]
pub struct PurifyResult {
    pub bytes_freed: u64,
    #[allow(dead_code)]
    pub message: String,
}

/// Toggle `git worktree lock` / `unlock` so the user can pin a worktree as "kept" (immune to stale sweeps).
pub fn toggle_lock_worktree(wt: &WorktreeInfo, dry_run: bool) -> Result<String, String> {
    if wt.is_main || wt.is_bare || wt.tier == Tier::Ghost {
        return Err("Only live linked worktrees can be pinned/unlocked.".into());
    }
    let unlocking = wt.locked.is_some();
    if dry_run {
        return Ok(if unlocking {
            format!("[dry-run] unpinned {}", wt.dir_name())
        } else {
            format!("[dry-run] pinned {} as kept", wt.dir_name())
        });
    }
    let path_str = wt.path.to_string_lossy().to_string();
    let args: Vec<&str> = if unlocking {
        vec!["worktree", "unlock", &path_str]
    } else {
        vec!["worktree", "lock", "--reason", "kept via cure", &path_str]
    };
    let out = Command::new("git")
        .arg("-C")
        .arg(&wt.main_path)
        .args(&args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(if unlocking {
        format!("Unpinned {}", wt.dir_name())
    } else {
        format!("Pinned {} as kept (protected from sweeps)", wt.dir_name())
    })
}

/// Safely purify a single worktree (prune ghost, remove clean linked, or force-remove reviewed/stale).
pub fn purify_worktree(
    wt: &WorktreeInfo,
    force: bool,
    delete_merged_branch: bool,
    dry_run: bool,
) -> Result<PurifyResult, String> {
    if wt.is_main || wt.is_bare {
        return Err("Main worktree is your home base! Use [c] to polish its caches instead.".into());
    }
    if wt.locked.is_some() && !force {
        return Err("Worktree is pinned/locked — press [l] to unpin or confirm force-purify.".into());
    }
    if !force && (wt.is_dirty() || wt.merge_state.unmerged_count() > 0) {
        return Err("Worktree has unmerged or uncommitted changes; confirmation required.".into());
    }

    let bytes = wt.total_bytes.unwrap_or(0);
    if wt.tier == Tier::Ghost {
        if dry_run {
            return Ok(PurifyResult {
                bytes_freed: 0,
                message: format!("[dry-run] pruned ghost worktree {}", wt.dir_name()),
            });
        }
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt.main_path)
            .args(["worktree", "prune"])
            .output()
            .map_err(|e| format!("failed to run git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        return Ok(PurifyResult {
            bytes_freed: 0,
            message: format!("Pruned ghost worktree {}", wt.dir_name()),
        });
    }

    if dry_run {
        return Ok(PurifyResult {
            bytes_freed: bytes,
            message: format!("[dry-run] purified {} ({})", wt.dir_name(), wt.display_branch()),
        });
    }

    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
        if wt.locked.is_some() {
            args.push("--force");
        }
    }
    let path_str = wt.path.to_string_lossy().to_string();
    let out = Command::new("git")
        .arg("-C")
        .arg(&wt.main_path)
        .args(&args)
        .arg(&path_str)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.to_ascii_lowercase().contains("submodule") {
            if !force {
                let status = git_out(
                    &wt.path,
                    &[
                        "status",
                        "--porcelain=v1",
                        "--untracked-files=normal",
                        "--ignore-submodules=none",
                    ],
                );
                match status {
                    Some(s) if s.trim().is_empty() => {}
                    _ => {
                        return Err(
                            "Worktree or a submodule has uncommitted changes; confirm force-purify."
                                .into(),
                        );
                    }
                }
            }

            let mut retry_args = vec!["worktree", "remove", "--force"];
            if wt.locked.is_some() {
                retry_args.push("--force");
            }
            let retry = Command::new("git")
                .arg("-C")
                .arg(&wt.main_path)
                .args(&retry_args)
                .arg(&path_str)
                .output()
                .map_err(|e| format!("failed to run git: {e}"))?;

            if !retry.status.success() {
                let retry_err = String::from_utf8_lossy(&retry.stderr).trim().to_string();
                if retry_err.to_ascii_lowercase().contains("submodule")
                    && wt.path != wt.main_path
                    && wt.path.exists()
                {
                    fs::remove_dir_all(&wt.path)
                        .map_err(|e| format!("failed to remove submodule worktree dir: {e}"))?;
                    let prune = Command::new("git")
                        .arg("-C")
                        .arg(&wt.main_path)
                        .args(["worktree", "prune"])
                        .output()
                        .map_err(|e| format!("failed to prune worktree metadata: {e}"))?;
                    if !prune.status.success() {
                        return Err(String::from_utf8_lossy(&prune.stderr).trim().to_string());
                    }
                } else {
                    return Err(retry_err);
                }
            }
        } else {
            return Err(stderr);
        }
    }

    let mut note = format!("Purified {}", wt.dir_name());
    if delete_merged_branch {
        if let Some(branch) = &wt.branch {
            if wt.merge_state.is_safely_merged() && branch != &wt.base_branch {
                if git_ok(&wt.main_path, &["branch", "-d", branch]) {
                    note.push_str(&format!(" & deleted branch {branch}"));
                }
            }
        }
    }

    Ok(PurifyResult {
        bytes_freed: bytes,
        message: note,
    })
}

/// Remove detected heavy cache directories inside a worktree without touching source files.
pub fn polish_caches(wt: &WorktreeInfo, dry_run: bool) -> Result<PurifyResult, String> {
    if wt.caches.is_empty() {
        return Err("No heavy build/dependency caches detected in this worktree.".into());
    }
    let mut freed = 0u64;
    let mut count = 0usize;
    for cache in &wt.caches {
        if !cache.path.starts_with(&wt.path) || cache.path == wt.path {
            continue;
        }
        if dry_run {
            freed += cache.bytes;
            count += 1;
            continue;
        }
        if cache.path.exists() {
            fs::remove_dir_all(&cache.path)
                .map_err(|e| format!("failed to remove {}: {e}", cache.name))?;
            freed += cache.bytes;
            count += 1;
        }
    }
    let prefix = if dry_run { "[dry-run] " } else { "" };
    Ok(PurifyResult {
        bytes_freed: freed,
        message: format!("{prefix}Polished {count} cache dir(s) in {}", wt.dir_name()),
    })
}
