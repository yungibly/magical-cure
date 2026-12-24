//! Reading the machine's process table. Platform-specific readers live in
//! `linux` and `macos`; pure parsers and path rules stay shared.

#[cfg(target_os = "linux")]
mod linux;
mod macos;

#[cfg(target_os = "linux")]
pub use linux::{
    args_of, cwd_of, exe_of, identity, is_same_image, last_output, memory_of, origin_of, read_table, slice_of,
    started, stat, system_memory, tick_rate, uptime, PortIndex, ProcPorts,
};
#[cfg(target_os = "macos")]
pub use macos::{
    args_of, cwd_of, exe_of, identity, is_same_image, last_output, memory_of, origin_of, read_table, slice_of,
    started, stat, system_memory, tick_rate, uptime, PortIndex, ProcPorts,
};

/// Result of checking a process identity (`pid` + `start` + effective UID).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// Confirmed alive, same start time, owned by this effective user.
    Mine,
    /// Confirmed alive, owned by another user.
    OtherUser,
    /// Confirmed exited, zombie, or PID reused by a different process.
    Gone,
    /// Process may still exist, but its identity/ownership could not be verified.
    Unknown,
}

use crate::model::{Epoch, ProcId};
use std::path::Path;

/// One process in the table.
#[derive(Clone, Debug)]
pub struct Stat {
    pub id: ProcId,
    pub ppid: u32,
    /// Session. A child shares it with whoever started it, unless it made its own.
    pub sid: u32,
    /// It has a terminal.
    pub on_tty: bool,
    /// The name the kernel knows it by (15 bytes on Linux, 31 on macOS).
    pub comm: String,
    /// User and system time, in platform ticks (`tick_rate()` per second).
    pub ticks: u64,
    /// Linux: where arguments sit in memory (tells a fork from a new exec).
    pub args_at: u64,
    /// Direct start timestamp (Unix epoch seconds) when the OS provides it.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub started: Option<Epoch>,
    /// Unused placeholder kept lightweight; memory is queried on demand.
    #[allow(dead_code)]
    pub footprint: Option<u64>,
    /// Ended, but not yet collected by its parent.
    pub ended: bool,
    /// Stopped with Ctrl-Z or SIGSTOP.
    pub paused: bool,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub kernel: bool,
}

/// Arguments as they are in memory: each ends with a zero byte. A program that
/// writes a title over them leaves zeros behind it.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn parse_args(raw: &[u8]) -> Vec<String> {
    let end = raw.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    if end == 0 {
        return Vec::new();
    }
    raw[..end].split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

/// For people: one line, of a sane length, and nothing a terminal would act on.
pub fn printable(args: &[String]) -> String {
    const LONG: usize = 1000;
    let mut line = String::new();
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
        }
        for c in arg.chars() {
            line.push(if c.is_control() { ' ' } else { c });
            if line.len() >= LONG {
                return line;
            }
        }
    }
    line
}

/// What the environment a process was started with says about who started it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    /// The main process of the systemd service it was started in.
    pub service: Option<u32>,
    /// An agent that gives its pid to what it starts.
    pub agent: Option<u32>,
    /// Started by some agent.
    pub by_agent: bool,
}

pub fn parse_environ(raw: &[u8]) -> Hints {
    let mut hints = Hints::default();
    for entry in raw.split(|b| *b == 0) {
        let Some(at) = entry.iter().position(|b| *b == b'=') else { continue };
        let number = || std::str::from_utf8(&entry[at + 1..]).ok().and_then(|v| v.parse().ok());
        match &entry[..at] {
            b"SYSTEMD_EXEC_PID" => hints.service = number(),
            b"CLAUDE_PID" | b"OPENCODE_PID" => {
                hints.agent = number();
                hints.by_agent = true;
            }
            b"CLAUDECODE" | b"OPENCODE" | b"GEMINI_CLI" | b"CODEX_THREAD_ID" | b"CURSOR_AGENT" | b"AI_AGENT" => {
                hints.by_agent = true;
            }
            _ => {}
        }
    }
    hints
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slice {
    /// systemd or launchd runs it as a background service.
    Service,
    /// It is in this container.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Container(String),
    Other,
}

/// Services or apps in which people work: what runs in them was started by hand.
#[cfg(target_os = "linux")]
pub(super) fn is_app(name: &str) -> bool {
    const PLACES: [&str; 24] = [
        "terminal",
        "iterm",
        "ghostty",
        "kitty",
        "konsole",
        "wezterm",
        "alacritty",
        "foot",
        "ptyxis",
        "warp",
        "tmux",
        "screen",
        "zellij",
        "emacs",
        "code",
        "cursor",
        "zed",
        "windsurf",
        "xcode",
        "ssh",
        "getty",
        "display-manager",
        "orbstack",
        "colima",
    ];
    name.starts_with("app-") || name.starts_with("user@") || PLACES.iter().any(|p| name.contains(p))
}

/// Is this folder part of somebody's project? Either it is in a git checkout, or
/// it is gone and was not one of the hidden or system folders programs keep for
/// themselves. A home folder that is itself a checkout (dotfiles) does not count,
/// nor does what is installed in a project.
pub fn is_project(path: &Path, gone: bool, home: &Path) -> bool {
    if path.iter().any(|part| part == "node_modules") {
        return false;
    }
    up(path, home).any(|p| p.join(".git").exists())
        || (gone && up(path, home).next().is_some() && !is_installed(path) && !is_hidden(path))
}

fn up<'a>(path: &'a Path, home: &'a Path) -> impl Iterator<Item = &'a Path> {
    path.ancestors().take_while(move |p| *p != home && p.parent().is_some())
}

fn is_hidden(path: &Path) -> bool {
    path.to_string_lossy().contains("/.")
}

/// Does the file of an unknown program that runs in `cwd` come from a project, or
/// from the folder for scratch files? Editors' helpers, plugins and desktop
/// programs are started from a checkout too, but they are kept elsewhere.
pub fn is_homemade(file: &Path, cwd: &Path, gone: bool, home: &Path) -> bool {
    let path = cwd.join(file).canonicalize();
    let lost = path.is_err();
    let path = path.unwrap_or_else(|_| cwd.join(file));
    let temp = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
    // Some plugins are checkouts themselves, in a hidden folder. So are the
    // worktrees of some agents, but then it runs in there.
    let is_project = |p: &Path| (cwd.starts_with(p) || !is_hidden(p)) && p.join(".git").exists();
    !is_installed(file)
        && (up(&path, home).any(is_project)
            || (path.starts_with(&temp) && !is_hidden(&path))
            // It went with the folder. What is kept elsewhere would still be there.
            || (gone && lost))
}

/// Is this file or folder part of the system or of an installed program?
pub fn is_installed(path: &Path) -> bool {
    const SYSTEM: [&str; 18] = [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/opt",
        "/snap",
        "/nix",
        "/app",
        "/var/lib",
        "/home/linuxbrew",
        "/System",
        "/Applications",
        "/Library",
        "/private/var/lib",
        "/private/var/db",
        "/private/var/run",
        "/private/etc",
    ];
    const PRIVATE: [&str; 12] = [
        "/.local/",
        "/.cargo/bin/",
        "/go/bin/",
        "/.nvm/",
        "/.bun/bin/",
        "/Library/",
        "/Applications/",
        "/.rustup/",
        "/.pyenv/",
        "/.rbenv/",
        "/.asdf/",
        "/.mise/",
    ];
    SYSTEM.iter().any(|s| path.starts_with(s)) || {
        let path = path.to_string_lossy();
        PRIVATE.iter().any(|p| path.contains(p))
    }
}

/// cure itself and everything it was started from, nearest first.
pub fn own_line() -> Vec<u32> {
    let mut line = vec![std::process::id()];
    while let Some(parent) = line.last().and_then(|pid| stat(*pid)).map(|s| s.ppid) {
        if parent == 0 || line.contains(&parent) {
            break;
        }
        line.push(parent);
    }
    line
}

pub fn my_uid() -> u32 {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn arguments() {
        assert_eq!(parse_args(b"node\0server.js\0\0\0"), ["node", "server.js"]);
        assert_eq!(parse_args(b"x\0\0y\0"), ["x", "", "y"]);
        assert!(parse_args(b"\0\0").is_empty() && parse_args(b"").is_empty());
        assert_eq!(printable(&["a\x1b[2J".into(), "b\nc".into()]), "a [2J b c");
        assert!(printable(&["é".repeat(5000)]).len() < 1100);
    }

    #[test]
    fn environment() {
        let raw = b"PATH=/bin\0SYSTEMD_EXEC_PID=812\0CLAUDECODE=1\0CLAUDE_PID=370\0";
        assert_eq!(parse_environ(raw), Hints { service: Some(812), agent: Some(370), by_agent: true });
        assert_eq!(parse_environ(b"XCLAUDECODE=1\0nonsense\0"), Hints::default());
    }

    #[test]
    fn projects() {
        let tmp = std::env::temp_dir().canonicalize().unwrap().join(format!("cure-project-{}", std::process::id()));
        let repo = tmp.join("home/code/shop");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("web")).unwrap();
        let home = tmp.join("home");
        assert!(is_project(&repo.join("web"), false, &home));
        assert!(is_project(&repo.join(".claude/worktrees/gone"), true, &home));
        assert!(!is_project(&repo.join("node_modules/pyright/dist"), false, &home));
        assert!(!is_project(&home.join("code"), false, &home));
        assert!(is_project(&home.join("code/shop-gone"), true, &home));
        assert!(!is_project(&home.join(".cache/app"), true, &home));
        assert!(!is_project(Path::new("/opt/app-1.2"), true, &home));
        fs::write(repo.join("worker.py"), "").unwrap();
        fs::create_dir_all(home.join(".apps")).unwrap();
        fs::write(home.join(".apps/draw"), "").unwrap();
        assert!(is_homemade(Path::new("../worker.py"), &repo.join("web"), false, &home));
        assert!(!is_homemade(Path::new("../../.apps/draw"), &repo, false, &home));
        let is_homemade = |file: &str, cwd: &Path| is_homemade(&home.join(file), cwd, !cwd.exists(), &home);
        let tree = home.join(".agent/worktrees/feat");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), "").unwrap();
        for (file, cwd) in [
            ("code/shop/worker.py", &repo),
            ("code/shop/.venv/bin/worker", &repo),
            ("code/shop/worker.py", &tree),
            (".agent/worktrees/feat/worker.py", &tree),
            (".agent/worktrees/gone/worker.py", &home.join(".agent/worktrees/gone")),
        ] {
            assert!(is_homemade(file, cwd), "{file}");
        }
        fs::create_dir_all(home.join(".tmux/plugins/x/.git")).unwrap();
        for file in [
            ".tmux/plugins/x/run.sh",
            ".vscode-server/code-1a",
            ".local/bin/tool",
            "/home/u/apps/draw/draw",
            "/Applications/Foo.app/Contents/MacOS/Foo",
            "/Users/u/Library/Caches/tool/helper",
            "/opt/homebrew/bin/node",
        ] {
            assert!(!is_homemade(file, &repo), "{file}");
        }
        // macOS $TMPDIR (/private/var/folders/...) and /private/var/tmp must not count as installed.
        assert!(!is_installed(Path::new("/private/var/folders/ab/cd/T/worker.py")));
        assert!(!is_installed(Path::new("/private/var/tmp/worker.py")));
        assert!(is_installed(Path::new("/private/var/db/something")));
        // Dotfiles kept in git do not make everything a project.
        fs::create_dir_all(home.join(".git")).unwrap();
        assert!(!is_project(&home.join("code"), false, &home));
        assert!(!is_project(&home, false, &home));
        assert!(!is_project(Path::new("/"), false, &home));
        fs::remove_dir_all(&tmp).unwrap();
    }
}
