//! Linux /proc dev-process RAM tracker, growth sparklines, worktree linkage, and safe banish.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::worktree::{Tier, WorktreeInfo};

const HISTORY_LEN: usize = 24;
const BLOAT_RSS_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
const WARM_RSS_BYTES: u64 = 256 * 1024 * 1024;   // 256 MiB
const OTHER_HEAVY_THRESHOLD: u64 = 128 * 1024 * 1024; // 128 MiB when showing all user procs

#[derive(Clone, Copy, Debug, Default)]
pub struct MemInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

impl MemInfo {
    pub fn used_bytes(self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    pub fn used_ratio(self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.used_bytes() as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKind {
    Lsp,
    Build,
    Runtime,
    Test,
    Service,
    Other,
}

impl DevKind {
    pub fn label(self) -> &'static str {
        match self {
            DevKind::Lsp => "LSP",
            DevKind::Build => "Build",
            DevKind::Runtime => "Runtime",
            DevKind::Test => "Test",
            DevKind::Service => "Service",
            DevKind::Other => "Other",
        }
    }

    pub fn is_dev(self) -> bool {
        self != DevKind::Other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcSeverity {
    /// CWD deleted or attached to a stale/merged/ghost worktree.
    Orphan = 0,
    /// >= 1 GiB RSS, growing rapidly, or heavy swap.
    Bloated = 1,
    /// >= 256 MiB RSS.
    Warm = 2,
    /// Light process.
    Light = 3,
}

impl ProcSeverity {
    pub fn badge(self) -> &'static str {
        match self {
            ProcSeverity::Orphan => "\u{2715}",  // ✕
            ProcSeverity::Bloated => "\u{25c6}", // ◆
            ProcSeverity::Warm => "\u{2727}",    // ✧
            ProcSeverity::Light => "\u{2661}",   // ♡
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcSeverity::Orphan => "Orphan",
            ProcSeverity::Bloated => "Bloated",
            ProcSeverity::Warm => "Warm",
            ProcSeverity::Light => "Light",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcSort {
    Ram,
    Severity,
    Growth,
    Cpu,
}

impl ProcSort {
    pub fn next(self) -> Self {
        match self {
            ProcSort::Ram => ProcSort::Severity,
            ProcSort::Severity => ProcSort::Growth,
            ProcSort::Growth => ProcSort::Cpu,
            ProcSort::Cpu => ProcSort::Ram,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcSort::Ram => "RAM",
            ProcSort::Severity => "Severity",
            ProcSort::Growth => "Growth",
            ProcSort::Cpu => "CPU",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub cmdline: String,
    pub cwd: Option<PathBuf>,
    pub cwd_deleted: bool,
    pub kind: DevKind,
    pub rss_bytes: u64,
    pub swap_bytes: u64,
    pub rss_delta: i64,
    pub history: Vec<u64>,
    pub cpu_pct: f32,
    pub uptime_secs: u64,
    pub linked_worktree: Option<PathBuf>,
    pub linked_label: Option<String>,
    pub linked_stale: bool,
    pub severity: ProcSeverity,
}

struct PrevSample {
    cpu_ticks: u64,
    initial_rss: u64,
    history: VecDeque<u64>,
}

pub struct ProcTracker {
    my_uid: u32,
    protected_pids: std::collections::HashSet<u32>,
    prev: HashMap<u32, PrevSample>,
    last_sample: Option<Instant>,
}

impl ProcTracker {
    pub fn new() -> Self {
        ProcTracker {
            my_uid: read_self_euid(),
            protected_pids: collect_ancestor_pids(),
            prev: HashMap::new(),
            last_sample: None,
        }
    }

    /// Scan /proc, update growth sparklines & CPU%, and link processes to worktrees.
    pub fn sample(
        &mut self,
        worktrees: &mut [WorktreeInfo],
        include_other_heavy: bool,
    ) -> (MemInfo, Vec<ProcInfo>) {
        let mem = read_meminfo();
        let sys_uptime = read_system_uptime();
        let now = Instant::now();
        let dt = self
            .last_sample
            .map(|t| now.duration_since(t).as_secs_f32().max(0.05))
            .unwrap_or(1.0);
        self.last_sample = Some(now);

        for wt in worktrees.iter_mut() {
            wt.attached_pids.clear();
            wt.attached_ram = 0;
        }

        // Canonicalize worktree paths once for reliable prefix matching.
        let wt_paths: Vec<(usize, PathBuf, PathBuf)> = worktrees
            .iter()
            .enumerate()
            .map(|(i, wt)| {
                let canon = fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
                (i, wt.path.clone(), canon)
            })
            .collect();

        let mut next_prev = HashMap::new();
        let mut procs = Vec::new();

        let Ok(entries) = fs::read_dir("/proc") else {
            return (mem, procs);
        };

        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if self.protected_pids.contains(&pid) {
                continue;
            }

            let pdir = entry.path();
            let Some((euid, rss_bytes, swap_bytes)) = read_status(&pdir) else {
                continue;
            };
            if euid != self.my_uid || rss_bytes == 0 {
                continue;
            }
            let Some((_ppid, comm, cpu_ticks, starttime)) = read_stat(&pdir) else {
                continue;
            };
            let args = read_cmdline(&pdir);
            if args.is_empty() {
                continue;
            }
            let cmdline = args.join(" ");
            let kind = classify_process(&comm, &args);
            if !kind.is_dev() && !(include_other_heavy && rss_bytes >= OTHER_HEAVY_THRESHOLD) {
                continue;
            }

            let (cwd, cwd_deleted) = read_cwd(&pdir);

            // Match to longest worktree path by cwd or command line arguments.
            let mut matched_idx: Option<usize> = None;
            let mut matched_len = 0usize;
            for &(idx, ref raw_p, ref canon_p) in &wt_paths {
                let mut hit = false;
                if let Some(c) = &cwd {
                    if c.starts_with(raw_p) || c.starts_with(canon_p) {
                        hit = true;
                    }
                }
                if !hit {
                    let raw_s = raw_p.to_string_lossy();
                    let canon_s = canon_p.to_string_lossy();
                    if args.iter().any(|a| {
                        !a.contains('\n')
                            && !a.contains(' ')
                            && (a.contains(raw_s.as_ref()) || a.contains(canon_s.as_ref()))
                    }) {
                        hit = true;
                    }
                }
                if hit {
                    let len = canon_p.as_os_str().len();
                    if len > matched_len {
                        matched_len = len;
                        matched_idx = Some(idx);
                    }
                }
            }

            let (linked_worktree, linked_label, linked_stale) = match matched_idx {
                Some(idx) => {
                    let wt = &mut worktrees[idx];
                    wt.attached_pids.push(pid);
                    wt.attached_ram = wt.attached_ram.saturating_add(rss_bytes);
                    let stale = matches!(wt.tier, Tier::Ghost | Tier::Safe | Tier::Stale);
                    (
                        Some(wt.path.clone()),
                        Some(format!("{}:{}", wt.dir_name(), wt.display_branch())),
                        stale,
                    )
                }
                None => (None, None, false),
            };

            let (cpu_pct, rss_delta, history) = if let Some(mut old) = self.prev.remove(&pid) {
                let tick_delta = cpu_ticks.saturating_sub(old.cpu_ticks) as f32;
                let cpu = ((tick_delta / 100.0) / dt * 100.0).clamp(0.0, 9999.0);
                if old.history.len() >= HISTORY_LEN {
                    old.history.pop_front();
                }
                old.history.push_back(rss_bytes);
                let delta = rss_bytes as i64 - old.initial_rss as i64;
                let hist_vec: Vec<u64> = old.history.iter().copied().collect();
                next_prev.insert(
                    pid,
                    PrevSample {
                        cpu_ticks,
                        initial_rss: old.initial_rss,
                        history: old.history,
                    },
                );
                (cpu, delta, hist_vec)
            } else {
                let mut h = VecDeque::with_capacity(HISTORY_LEN);
                h.push_back(rss_bytes);
                next_prev.insert(
                    pid,
                    PrevSample {
                        cpu_ticks,
                        initial_rss: rss_bytes,
                        history: h,
                    },
                );
                (0.0, 0, vec![rss_bytes])
            };

            let uptime_secs = (sys_uptime - starttime as f64 / 100.0).max(0.0) as u64;
            let growing_fast = rss_delta >= 100 * 1024 * 1024; // +100 MiB since tracking began

            let severity = if cwd_deleted || linked_stale {
                ProcSeverity::Orphan
            } else if rss_bytes >= BLOAT_RSS_BYTES
                || swap_bytes >= 256 * 1024 * 1024
                || (growing_fast && rss_bytes >= WARM_RSS_BYTES)
            {
                ProcSeverity::Bloated
            } else if rss_bytes >= WARM_RSS_BYTES {
                ProcSeverity::Warm
            } else {
                ProcSeverity::Light
            };

            procs.push(ProcInfo {
                pid,
                name: friendly_name(&comm, &args),
                cmdline,
                cwd,
                cwd_deleted,
                kind,
                rss_bytes,
                swap_bytes,
                rss_delta,
                history,
                cpu_pct,
                uptime_secs,
                linked_worktree,
                linked_label,
                linked_stale,
                severity,
            });
        }

        self.prev = next_prev;
        procs
            .sort_by(|a, b| b.rss_bytes.cmp(&a.rss_bytes).then_with(|| a.pid.cmp(&b.pid)));
        (mem, procs)
    }
}

pub fn sort_procs(procs: &mut [ProcInfo], mode: ProcSort) {
    match mode {
        ProcSort::Ram => procs.sort_by(|a, b| {
            b.rss_bytes
                .cmp(&a.rss_bytes)
                .then_with(|| a.severity.cmp(&b.severity))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        ProcSort::Severity => procs.sort_by(|a, b| {
            a.severity
                .cmp(&b.severity)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        ProcSort::Growth => procs.sort_by(|a, b| {
            b.rss_delta
                .cmp(&a.rss_delta)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
        }),
        ProcSort::Cpu => procs.sort_by(|a, b| {
            b.cpu_pct
                .total_cmp(&a.cpu_pct)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
        }),
    }
}

/// Send SIGTERM (gentle) or SIGKILL (force) to a process.
pub fn banish_process(pid: u32, force: bool, dry_run: bool) -> Result<String, String> {
    let sig = if force { "-KILL" } else { "-TERM" };
    if dry_run {
        return Ok(format!("[dry-run] sent SIG{} to PID {pid}", if force { "KILL" } else { "TERM" }));
    }
    let out = Command::new("kill")
        .args([sig, &pid.to_string()])
        .output()
        .map_err(|e| format!("failed to run kill: {e}"))?;
    if out.status.success() {
        Ok(format!(
            "Banished PID {pid} ({})",
            if force { "SIGKILL" } else { "SIGTERM" }
        ))
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("could not signal PID {pid}")
        } else {
            err
        })
    }
}

fn collect_ancestor_pids() -> std::collections::HashSet<u32> {
    let mut set = std::collections::HashSet::new();
    let mut cur = std::process::id();
    for _ in 0..32 {
        if cur == 0 || !set.insert(cur) {
            break;
        }
        let pdir = PathBuf::from(format!("/proc/{cur}"));
        match read_stat(&pdir) {
            Some((ppid, _, _, _)) if ppid > 1 => cur = ppid,
            _ => break,
        }
    }
    set
}

fn read_self_euid() -> u32 {
    let Ok(text) = fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut it = rest.split_whitespace();
            let _ruid = it.next();
            if let Some(euid) = it.next().and_then(|s| s.parse::<u32>().ok()) {
                return euid;
            }
        }
    }
    0
}

pub fn read_meminfo() -> MemInfo {
    let mut info = MemInfo::default();
    let Ok(text) = fs::read_to_string("/proc/meminfo") else {
        return info;
    };
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(kb) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let bytes = kb.saturating_mul(1024);
        match key {
            "MemTotal:" => info.total_bytes = bytes,
            "MemAvailable:" => info.available_bytes = bytes,
            "SwapTotal:" => info.swap_total = bytes,
            "SwapFree:" => info.swap_free = bytes,
            _ => {}
        }
    }
    info
}

fn read_system_uptime() -> f64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn read_status(pdir: &Path) -> Option<(u32, u64, u64)> {
    let text = fs::read_to_string(pdir.join("status")).ok()?;
    let mut euid = None;
    let mut rss = 0u64;
    let mut swap = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut it = rest.split_whitespace();
            let _ruid = it.next();
            euid = it.next().and_then(|s| s.parse::<u32>().ok());
        } else if let Some(rest) = line.strip_prefix("VmRSS:") {
            if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                rss = kb.saturating_mul(1024);
            }
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                swap = kb.saturating_mul(1024);
            }
        }
    }
    Some((euid?, rss, swap))
}

fn read_stat(pdir: &Path) -> Option<(u32, String, u64, u64)> {
    let text = fs::read_to_string(pdir.join("stat")).ok()?;
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = text[open + 1..close].to_string();
    let rest = text.get(close + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 20 {
        return None;
    }
    let ppid = fields[1].parse::<u32>().ok()?;
    let utime = fields[11].parse::<u64>().ok()?;
    let stime = fields[12].parse::<u64>().ok()?;
    let starttime = fields[19].parse::<u64>().ok()?;
    Some((ppid, comm, utime.saturating_add(stime), starttime))
}

fn read_cmdline(pdir: &Path) -> Vec<String> {
    let Ok(raw) = fs::read(pdir.join("cmdline")) else {
        return Vec::new();
    };
    raw.split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
}

fn read_cwd(pdir: &Path) -> (Option<PathBuf>, bool) {
    let Ok(link) = fs::read_link(pdir.join("cwd")) else {
        return (None, false);
    };
    let s = link.to_string_lossy();
    if let Some(stripped) = s.strip_suffix(" (deleted)") {
        return (Some(PathBuf::from(stripped)), true);
    }
    let deleted = !link.exists();
    (Some(link), deleted)
}

fn classify_process(comm: &str, args: &[String]) -> DevKind {
    let c = comm.to_ascii_lowercase();
    let full = args.join(" ").to_ascii_lowercase();

    // Language servers (including node-hosted ones like tsserver/pyright/eslint).
    const LSP_TOKENS: &[&str] = &[
        "rust-analyzer",
        "tsserver",
        "typescript-language-server",
        "pyright",
        "basedpyright",
        "pylsp",
        "jedi-language-server",
        "gopls",
        "clangd",
        "zls",
        "lua-language-server",
        "svelte-language-server",
        "tailwindcss-language-server",
        "vscode-eslint-language-server",
        "eslint_d",
        "jdtls",
        "solargraph",
        "ruby-lsp",
        "omnisharp",
        "nil",
        "tinymist",
        "ruff server",
    ];
    if LSP_TOKENS.iter().any(|k| c.contains(k) || full.contains(k)) {
        return DevKind::Lsp;
    }

    // Test runners
    const TEST_TOKENS: &[&str] = &[
        "pytest",
        "vitest",
        "jest",
        "mocha",
        "playwright",
        "cypress",
        "nextest",
        "rspec",
        "phpunit",
    ];
    if TEST_TOKENS.iter().any(|k| c.contains(k) || full.contains(k)) {
        return DevKind::Test;
    }

    // Build tools & bundlers
    const BUILD_NAMES: &[&str] = &[
        "cargo",
        "rustc",
        "cc1",
        "cc1plus",
        "clang",
        "gcc",
        "g++",
        "ld",
        "lld",
        "mold",
        "esbuild",
        "swc",
        "cmake",
        "ninja",
        "make",
        "bazel",
        "gradle",
        "mvn",
        "zig",
        "go",
        "trunk",
        "sccache",
    ];
    const BUILD_ARGS: &[&str] = &[
        "vite",
        "webpack",
        "turbopack",
        "next-server",
        "next dev",
        "tsc",
        "rollup",
        "parcel",
        "esbuild",
        "gradle",
        "maven",
        "tailwind",
    ];
    if BUILD_NAMES.contains(&c.as_str()) || BUILD_ARGS.iter().any(|k| full.contains(k)) {
        return DevKind::Build;
    }

    // Dev databases / containers / background services
    const SERVICE_NAMES: &[&str] = &[
        "docker",
        "dockerd",
        "podman",
        "buildkitd",
        "postgres",
        "mysqld",
        "mariadbd",
        "redis-server",
        "valkey-server",
        "mongod",
        "minio",
        "nats-server",
        "surreal",
        "ollama",
        "qemu-system",
    ];
    if SERVICE_NAMES.iter().any(|k| c.starts_with(k)) {
        return DevKind::Service;
    }

    // Dev runtimes & servers
    const RUNTIME_NAMES: &[&str] = &[
        "node",
        "nodejs",
        "bun",
        "deno",
        "python",
        "python3",
        "uvicorn",
        "gunicorn",
        "celery",
        "ruby",
        "bundle",
        "java",
        "beam.smp",
        "dotnet",
        "php",
        "air",
        "watchexec",
        "bacon",
    ];
    if RUNTIME_NAMES.iter().any(|k| c == *k || c.starts_with("python3.")) {
        return DevKind::Runtime;
    }

    DevKind::Other
}

/// Produce a compact, readable name for processes like `node:vite` or `python3:pytest`.
fn friendly_name(comm: &str, args: &[String]) -> String {
    let lower = comm.to_ascii_lowercase();
    if matches!(lower.as_str(), "node" | "nodejs" | "bun" | "deno" | "python" | "python3")
        || lower.starts_with("python3.")
    {
        let mut skip_next = false;
        for arg in args.iter().skip(1) {
            if skip_next {
                skip_next = false;
                continue;
            }
            if matches!(arg.as_str(), "-c" | "-e" | "--eval" | "-p" | "--print") {
                skip_next = true;
                continue;
            }
            if arg.starts_with('-') || arg.contains('\n') || arg.contains(' ') {
                continue;
            }
            let base = Path::new(arg)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(arg);
            if !base.is_empty() && base != "index.js" && base != "cli.js" {
                let short = base
                    .trim_end_matches(".js")
                    .trim_end_matches(".mjs")
                    .trim_end_matches(".py");
                return format!("{comm}:{short}");
            }
        }
    }
    comm.to_string()
}
