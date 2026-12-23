//! Reading /proc. What parses takes text, so that it can be tested without one.

use std::fmt::Write;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// One process, from /proc/PID/stat.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub pid: u32,
    pub ppid: u32,
    /// Session. A child shares it with whoever started it, unless it made its own.
    pub sid: u32,
    /// 0 = no terminal.
    pub tty: i32,
    pub comm: Comm,
    /// User and system time, in clock ticks.
    pub ticks: u64,
    /// See [`crate::model::ProcId::start`].
    pub start: u64,
    /// Where its arguments are in memory. Random for every program that is
    /// started, so it tells a fork (same as the parent's) from a new program.
    pub args_at: u64,
    /// Ended, but not yet collected by its parent.
    pub ended: bool,
    /// Stopped with Ctrl-Z or SIGSTOP.
    pub paused: bool,
    pub kernel: bool,
}

/// The name the kernel knows a process by: 15 bytes at most.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Comm([u8; 16]);

impl Comm {
    pub fn new(name: &[u8]) -> Self {
        let mut comm = Comm::default();
        let len = name.len().min(16);
        comm.0[..len].copy_from_slice(&name[..len]);
        comm
    }

    pub fn as_str(&self) -> &str {
        let len = self.0.iter().position(|b| *b == 0).unwrap_or(16);
        match std::str::from_utf8(&self.0[..len]) {
            Ok(name) => name,
            Err(e) => std::str::from_utf8(&self.0[..e.valid_up_to()]).unwrap_or(""),
        }
    }
}

impl std::fmt::Debug for Comm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

/// The name is in brackets and may itself contain brackets and spaces, so the
/// numbers are counted from the last closing one.
pub fn parse_stat(text: &[u8]) -> Option<Stat> {
    const KERNEL_THREAD: u64 = 0x0020_0000;
    let open = text.iter().position(|b| *b == b'(')?;
    let close = text.iter().rposition(|b| *b == b')')?;
    let pid = std::str::from_utf8(text.get(..open)?).ok()?.trim().parse().ok()?;
    let comm = Comm::new(text.get(open + 1..close)?);

    let rest = std::str::from_utf8(text.get(close + 1..)?).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    let mut numbers = [0u64; 45];
    let mut count = 0;
    let mut tty = 0;
    for (slot, field) in numbers.iter_mut().zip(fields) {
        // The terminal is the only signed one that matters here.
        if count == 3 {
            tty = field.parse().unwrap_or(0);
        }
        *slot = field.parse().unwrap_or(0);
        count += 1;
    }
    if count < 19 {
        return None;
    }
    Some(Stat {
        pid,
        ppid: numbers[0] as u32,
        sid: numbers[2] as u32,
        tty,
        comm,
        ticks: numbers[10] + numbers[11],
        start: numbers[18],
        args_at: numbers[44],
        // The first thread can end before the others do; that is not the end.
        ended: matches!(state, "X" | "x") || (state == "Z" && numbers[16] <= 1),
        paused: matches!(state, "T" | "t"),
        kernel: numbers[5] & KERNEL_THREAD != 0,
    })
}

/// Adds (inode, port) of each listening socket. False once a socket in another
/// state was seen: the kernel lists the listening ones first.
pub fn parse_listening(lines: &str, found: &mut Vec<(u64, u16)>) -> bool {
    for line in lines.lines() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(number), Some(local)) = (fields.next(), fields.next()) else { continue };
        if !number.ends_with(':') {
            continue; // the heading
        }
        if fields.nth(1) != Some("0A") {
            return false;
        }
        let port = local.rsplit(':').next().and_then(|p| u16::from_str_radix(p, 16).ok());
        let inode = fields.nth(5).and_then(|i| i.parse().ok());
        if let (Some(port), Some(inode)) = (port, inode) {
            found.push((inode, port));
        }
    }
    true
}

/// Sizes in bytes, from /proc/PID/status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// Its own, swapped out or not.
    pub own: u64,
    /// Shared memory, e.g. the buffers of a database.
    pub shared: u64,
}

pub fn parse_memory(status: &str) -> Memory {
    let mut memory = Memory::default();
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("RssAnon:").or_else(|| line.strip_prefix("VmSwap:")) {
            memory.own += kilobytes(v);
        } else if let Some(v) = line.strip_prefix("RssShmem:") {
            memory.shared = kilobytes(v);
        }
    }
    memory
}

/// The part of /proc/PID/smaps_rollup that no other process has mapped.
pub fn parse_private(rollup: &str) -> u64 {
    rollup
        .lines()
        .filter_map(|l| l.strip_prefix("Private_Dirty:").or_else(|| l.strip_prefix("SwapPss:")))
        .map(kilobytes)
        .sum()
}

/// (total, in use) in bytes, from /proc/meminfo.
pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map_or(0, kilobytes);
    let total = get("MemTotal:");
    (total, total.saturating_sub(get("MemAvailable:")))
}

fn kilobytes(value: &str) -> u64 {
    let n: u64 = value.split_ascii_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
    n * 1024
}

/// Arguments as they are in memory: each ends with a zero byte. A program that
/// writes a title over them leaves zeros behind it.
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
    /// systemd runs it as a service.
    Service,
    /// It is in this container.
    Container(String),
    Other,
}

/// Which part of the system a process belongs to, from /proc/PID/cgroup.
pub fn parse_cgroup(text: &str) -> Slice {
    for path in text.lines().filter_map(|l| l.splitn(3, ':').nth(2)) {
        if let Some(name) = path.split('/').find(|p| is_container(p)) {
            return Slice::Container(name.to_string());
        }
    }
    let systemd =
        text.lines().find_map(|l| l.strip_prefix("0::").or_else(|| l.split_once(":name=systemd:").map(|(_, p)| p)));
    let unit = systemd.unwrap_or("").split('/').rfind(|p| p.contains('.')).unwrap_or("");
    match unit.strip_suffix(".service") {
        Some(name) if !is_app(name) => Slice::Service,
        _ => Slice::Other,
    }
}

fn is_container(part: &str) -> bool {
    let id = part.trim_end_matches(".scope").rsplit(['-', ':']).next().unwrap_or("");
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Services in which people work: what runs in them was started by hand.
fn is_app(name: &str) -> bool {
    const PLACES: [&str; 16] = [
        "terminal",
        "ghostty",
        "kitty",
        "konsole",
        "wezterm",
        "alacritty",
        "foot",
        "ptyxis",
        "tmux",
        "screen",
        "zellij",
        "emacs",
        "code",
        "ssh",
        "getty",
        "display-manager",
    ];
    name.starts_with("app-") || name.starts_with("user@") || PLACES.iter().any(|p| name.contains(p))
}

/// Reads files below /proc into one buffer that is used again.
#[derive(Default)]
pub struct Proc {
    path: String,
    buf: Vec<u8>,
}

impl Proc {
    pub fn read(&mut self, pid: u32, file: &str) -> Option<&[u8]> {
        self.path.clear();
        let _ = write!(self.path, "/proc/{pid}/{file}");
        self.load()
    }

    pub fn text(&mut self, pid: u32, file: &str) -> Option<&str> {
        self.read(pid, file).and_then(|b| std::str::from_utf8(b).ok())
    }

    /// Read for every process each time, so it is worth doing without the extra
    /// call that finds the end of a file: a line is never longer than this.
    pub fn stat(&mut self, pid: u32) -> Option<Stat> {
        self.path.clear();
        let _ = write!(self.path, "/proc/{pid}/stat");
        let mut line = [0u8; 1024];
        let len = File::open(&self.path).ok()?.read(&mut line).ok()?;
        parse_stat(&line[..len])
    }

    fn load(&mut self) -> Option<&[u8]> {
        self.buf.clear();
        self.buf.reserve(8192);
        let file = File::open(&self.path).ok()?;
        // `take` also keeps the standard library from asking for the size first,
        // which /proc does not know.
        file.take(4 << 20).read_to_end(&mut self.buf).ok()?;
        Some(&self.buf)
    }

    /// (inode, port) of all listening TCP sockets, sorted.
    ///
    /// After the listening ones the kernel walks its whole table of connections,
    /// which takes about a millisecond on a machine with a lot of memory. Reading
    /// in small pieces and leaving early saves most of that.
    pub fn listening(&mut self, found: &mut Vec<(u64, u16)>) {
        found.clear();
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(mut file) = File::open(path) else { continue };
            self.buf.clear();
            let mut chunk = [0u8; 2048];
            while let Ok(n @ 1..) = file.read(&mut chunk) {
                self.buf.extend_from_slice(&chunk[..n]);
                let whole = self.buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                if !parse_listening(std::str::from_utf8(&self.buf[..whole]).unwrap_or(""), found) {
                    break;
                }
                self.buf.drain(..whole);
            }
        }
        found.sort_unstable();
        found.dedup();
    }

    pub fn meminfo(&mut self) -> (u64, u64) {
        self.path.clear();
        self.path.push_str("/proc/meminfo");
        parse_meminfo(std::str::from_utf8(self.load().unwrap_or(b"")).unwrap_or(""))
    }
}

/// The inodes of the sockets a process has open that are also in `wanted`.
pub fn sockets_of(pid: u32, wanted: &[(u64, u16)], found: &mut Vec<u64>) {
    found.clear();
    let Ok(dir) = fs::read_dir(format!("/proc/{pid}/fd")) else { return };
    for entry in dir.flatten() {
        let Ok(link) = fs::read_link(entry.path()) else { continue };
        let inode = link
            .to_str()
            .and_then(|l| l.strip_prefix("socket:["))
            .and_then(|l| l.strip_suffix(']'))
            .and_then(|l| l.parse().ok());
        if let Some(inode) = inode {
            if wanted.binary_search_by_key(&inode, |w| w.0).is_ok() {
                found.push(inode);
            }
        }
    }
    found.sort_unstable();
    found.dedup();
}

/// The folder a process runs in, and whether there is no such folder any more.
pub fn cwd_of(pid: u32) -> (Option<PathBuf>, bool) {
    let link = format!("/proc/{pid}/cwd");
    let Ok(path) = fs::read_link(&link) else { return (None, false) };
    if !path.is_absolute() {
        return (None, false); // "(unreachable)": not in our part of the file system
    }
    let Some(plain) = path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) else {
        return (Some(path), false);
    };
    // A folder may really be called that. The link leads to the folder itself,
    // whatever its name says.
    let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    if id(&path).is_some_and(|real| id(Path::new(&link)) == Some(real)) {
        return (Some(path), false);
    }
    // Switching branches deletes folders and makes them again. The process still
    // sits in the old one, but nobody would say that its folder is gone.
    let plain = PathBuf::from(plain);
    let gone = !plain.is_dir();
    (Some(plain), gone)
}

/// The program file, also if it has been replaced or deleted since.
pub fn exe_of(pid: u32) -> String {
    let path = fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    let path = path.to_string_lossy();
    path.strip_suffix(" (deleted)").unwrap_or(&path).to_string()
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
    // Some plugins are checkouts themselves, in a hidden folder. So are the
    // worktrees of some agents, but then it runs in there.
    let is_project = |p: &Path| (cwd.starts_with(p) || !is_hidden(p)) && p.join(".git").exists();
    !is_installed(file)
        && (up(&path, home).any(is_project)
            || (path.starts_with(std::env::temp_dir()) && !is_hidden(&path))
            // It went with the folder. What is kept elsewhere would still be there.
            || (gone && lost))
}

/// Is this file or folder part of the system or of an installed program?
pub fn is_installed(path: &Path) -> bool {
    const SYSTEM: [&str; 11] =
        ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/opt", "/snap", "/nix", "/app", "/var/lib", "/home/linuxbrew"];
    const PRIVATE: [&str; 5] = ["/.local/", "/.cargo/bin/", "/go/bin/", "/.nvm/", "/.bun/bin/"];
    SYSTEM.iter().any(|s| path.starts_with(s)) || {
        let path = path.to_string_lossy();
        PRIVATE.iter().any(|p| path.contains(p))
    }
}

/// The programs a process was started from, nearest first.
pub fn above(proc: &mut Proc, mut pid: u32) -> Vec<u32> {
    let mut above = Vec::new();
    while let Some(parent) = proc.stat(pid).map(|s| s.ppid) {
        if parent == 0 || above.contains(&parent) {
            break;
        }
        above.push(parent);
        pid = parent;
    }
    above
}

pub fn owner(pid: u32) -> Option<u32> {
    fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid())
}

pub fn my_uid() -> u32 {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::geteuid() }
}

/// Clock ticks per second.
pub fn tick_rate() -> u64 {
    // SAFETY: only reads a number.
    match unsafe { libc::sysconf(libc::_SC_CLK_TCK) } {
        n @ 1.. => n as u64,
        _ => 100,
    }
}

/// Seconds since the machine was started, time asleep included.
pub fn uptime() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` is valid for writing for the length of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_an_awkward_name() {
        let line = b"4242 (a) b (c) S 17 4242 4240 34817 4242 4194304 85 0 0 0 7 5 0 0 20 0 1 0 125310 2928640 365 \
            18446744073709551615 1 2 140727567120096 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 3 4 5 140727567126426 6 7 8 0\n";
        let s = parse_stat(line).unwrap();
        assert_eq!((s.pid, s.ppid, s.sid, s.tty), (4242, 17, 4240, 34817));
        assert_eq!(s.comm.as_str(), "a) b (c");
        assert_eq!((s.ticks, s.start, s.args_at), (12, 125310, 140727567126426));
        assert!(!s.ended && !s.kernel);
    }

    #[test]
    fn stat_of_a_kernel_thread_a_zombie_and_rubbish() {
        let kernel = b"2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0";
        assert!(parse_stat(kernel).unwrap().kernel);
        let zombie = b"9 (sh) Z 1 9 9 0 -1 4228100 0 0 0 0 0 0 0 0 20 0 1 0 77 0 0";
        assert!(parse_stat(zombie).unwrap().ended);
        assert!(parse_stat(b"").is_none());
        assert!(parse_stat(b"9 (sh) S 1 2").is_none());
        assert!(parse_stat(b"9 )sh( S 1 2").is_none());
    }

    #[test]
    fn listening_sockets_come_first() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
            0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 31337 1 0 100 0\n\
            1: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 77 1\n\
            2: 0100007F:9999 0100007F:1435 01 00000000:00000000 00:00000000 00000000  1000        0 5 1\n\
            3: 0100007F:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 6 1\n";
        let mut found = Vec::new();
        assert!(!parse_listening(text, &mut found));
        assert_eq!(found, [(31337, 5173), (77, 3000)]);
    }

    #[test]
    fn memory() {
        let status = "Name:\tnode\nVmRSS:\t 900 kB\nRssAnon:\t     100 kB\nRssFile:\t 700 kB\nRssShmem:\t 7 kB\nVmSwap:\t 20 kB\n";
        assert_eq!(parse_memory(status), Memory { own: 120 * 1024, shared: 7 * 1024 });
        assert_eq!(parse_private("Rss: 900 kB\nPrivate_Clean: 5 kB\nPrivate_Dirty: 3 kB\nSwapPss: 1 kB\n"), 4096);
        assert_eq!(parse_meminfo("MemTotal: 10 kB\nMemFree: 1 kB\nMemAvailable: 4 kB\n"), (10240, 6144));
    }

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
    fn cgroups() {
        let user = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/";
        assert_eq!(parse_cgroup(&format!("{user}syncthing.service\n")), Slice::Service);
        assert_eq!(parse_cgroup(&format!("{user}run-u71.service\n")), Slice::Service);
        assert_eq!(parse_cgroup("0::/system.slice/postgresql@16-main.service\n"), Slice::Service);
        for by_hand in [
            "app-gnome-kitty-4117.scope",
            "app-com.mitchellh.ghostty.service",
            "gnome-terminal-server.service",
            "app-org.gnome.Terminal.slice/vte-spawn-0c.scope",
            "tmux.service",
        ] {
            assert_eq!(parse_cgroup(&format!("{user}{by_hand}\n")), Slice::Other, "{by_hand}");
        }
        assert_eq!(parse_cgroup("0::/user.slice/user-1000.slice/session-3.scope\n"), Slice::Other);
        assert_eq!(parse_cgroup("0::/user.slice/user-1000.slice/user@1000.service/init.scope\n"), Slice::Other);
        assert_eq!(parse_cgroup("0::/\n"), Slice::Other);
        let id = "3f".repeat(32);
        for path in
            [format!("/system.slice/docker-{id}.scope"), format!("/docker/{id}"), format!("/x/libpod-{id}.scope/a")]
        {
            assert!(matches!(parse_cgroup(&format!("12:cpu:/\n0::{path}\n")), Slice::Container(_)), "{path}");
        }
    }

    #[test]
    fn projects() {
        let tmp = std::env::temp_dir().join(format!("cure-project-{}", std::process::id()));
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
        for file in [".tmux/plugins/x/run.sh", ".vscode-server/code-1a", ".local/bin/tool", "/home/u/apps/draw/draw"] {
            assert!(!is_homemade(file, &repo), "{file}");
        }
        // Dotfiles kept in git do not make everything a project.
        fs::create_dir_all(home.join(".git")).unwrap();
        assert!(!is_project(&home.join("code"), false, &home));
        assert!(!is_project(&home, false, &home));
        assert!(!is_project(Path::new("/"), false, &home));
        fs::remove_dir_all(&tmp).unwrap();
    }
}
