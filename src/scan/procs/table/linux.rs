//! Reading `/proc` on Linux. Pure parsers stay here so their tests can run anywhere.

use super::{parse_args, parse_environ, Hints, Identity, Slice, Stat};
use crate::model::{Epoch, ProcId};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

/// One process, from `/proc/PID/stat`.
pub fn parse_stat(text: &[u8]) -> Option<Stat> {
    const KERNEL_THREAD: u64 = 0x0020_0000;
    let open = text.iter().position(|b| *b == b'(')?;
    let close = text.iter().rposition(|b| *b == b')')?;
    let pid = std::str::from_utf8(&text[..open]).ok()?.trim().parse().ok()?;
    let comm = String::from_utf8_lossy(text.get(open + 1..close)?).into_owned();
    let rest = std::str::from_utf8(&text[close + 1..]).ok()?;
    // By their numbers in proc(5), where the state is the third.
    let mut fields = [""; 49];
    for (field, text) in fields[3..].iter_mut().zip(rest.split_ascii_whitespace()) {
        *field = text;
    }
    let (state, number) = (fields[3], |n: usize| fields[n].parse().unwrap_or(0u64));
    if fields[22].is_empty() {
        return None;
    }
    Some(Stat {
        id: ProcId { pid, start: number(22) },
        ppid: number(4) as u32,
        sid: number(6) as u32,
        on_tty: fields[7] != "0",
        comm,
        ticks: number(14) + number(15),
        args_at: number(48),
        started: None,
        footprint: None,
        // The first thread can end before the others do; that is not the end.
        ended: matches!(state, "X" | "x") || (state == "Z" && number(20) <= 1),
        paused: matches!(state, "T" | "t"),
        kernel: number(9) & KERNEL_THREAD != 0,
    })
}

/// `(inode, port)` of each listening socket. The kernel lists these first.
pub fn parse_listening(lines: impl Iterator<Item = String>) -> Vec<(u64, u16)> {
    let mut found = Vec::new();
    for line in lines.skip(1) {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        if fields.get(3) != Some(&"0A") {
            break;
        }
        let port = fields[1].rsplit(':').next().and_then(|p| u16::from_str_radix(p, 16).ok());
        let inode = fields.get(9).and_then(|i| i.parse().ok());
        found.extend(inode.zip(port));
    }
    found
}

/// Sizes in bytes, from `/proc/PID/status`: its own memory, swapped out or not, and
/// what it shares, e.g. the buffers of a database.
pub fn parse_memory(status: &str) -> (u64, u64) {
    let (mut own, mut shared) = (0, 0);
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("RssAnon:").or_else(|| line.strip_prefix("VmSwap:")) {
            own += kilobytes(v);
        } else if let Some(v) = line.strip_prefix("RssShmem:") {
            shared = kilobytes(v);
        }
    }
    (own, shared)
}

/// The part of `/proc/PID/smaps_rollup` that no other process has mapped.
pub fn parse_private(rollup: &str) -> u64 {
    rollup
        .lines()
        .filter_map(|l| l.strip_prefix("Private_Dirty:").or_else(|| l.strip_prefix("SwapPss:")))
        .map(kilobytes)
        .sum()
}

/// `(total, in use)` in bytes, from `/proc/meminfo`.
pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map_or(0, kilobytes);
    let total = get("MemTotal:");
    (total, total.saturating_sub(get("MemAvailable:")))
}

fn kilobytes(value: &str) -> u64 {
    let n: u64 = value.split_ascii_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
    n * 1024
}

/// Which part of the system a process belongs to, from `/proc/PID/cgroup`.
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
        Some(name) if !super::is_app(name) => Slice::Service,
        _ => Slice::Other,
    }
}

fn is_container(part: &str) -> bool {
    let id = part.trim_end_matches(".scope").rsplit(['-', ':']).next().unwrap_or("");
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A file of a process.
pub fn read(pid: u32, file: &str) -> Option<Vec<u8>> {
    let file = File::open(format!("/proc/{pid}/{file}")).ok()?;
    let mut bytes = Vec::with_capacity(8192);
    // `take` also keeps the standard library from asking for the size first,
    // which /proc does not know.
    file.take(4 << 20).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

pub fn text(pid: u32, file: &str) -> Option<String> {
    // Making it lossy straight away would take several times as long.
    Some(String::from_utf8(read(pid, file)?).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// All live processes of this user, sorted by pid. None if `/proc` cannot be read.
pub fn read_table() -> Option<Vec<Stat>> {
    let me = super::my_uid();
    let entries = fs::read_dir("/proc").ok()?;
    let mut table: Vec<Stat> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        // Asking for the owner is several times cheaper than reading a file.
        .filter(|pid| owner(*pid) == Some(me))
        .filter_map(stat)
        .filter(|s| !s.kernel && !s.ended)
        .collect();
    table.sort_unstable_by_key(|s| s.id.pid);
    Some(table)
}

/// Read for every process each time, so it is worth doing without the extra
/// call that finds the end of a file: a line is never longer than this.
pub fn stat(pid: u32) -> Option<Stat> {
    let mut line = [0u8; 1024];
    let len = File::open(format!("/proc/{pid}/stat")).ok()?.read(&mut line).ok()?;
    parse_stat(&line[..len])
}

/// Command line arguments of `pid`.
pub fn args_of(pid: u32) -> Vec<String> {
    parse_args(&read(pid, "cmdline").unwrap_or_default())
}

/// Environment hints and system slice of `pid`.
pub fn origin_of(pid: u32) -> (Hints, Slice) {
    let hints = parse_environ(&read(pid, "environ").unwrap_or_default());
    (hints, slice_of(pid))
}

pub fn slice_of(pid: u32) -> Slice {
    parse_cgroup(&text(pid, "cgroup").unwrap_or_default())
}

/// `(its own, shared)` bytes that would come free if `pid` ended.
pub fn memory_of(pid: u32, is_fork: bool, private_cache: &mut Option<(u64, u64)>) -> (u64, u64) {
    let (own, shared) = parse_memory(&text(pid, "status").unwrap_or_default());
    if !is_fork || own < 1 << 20 {
        return (own, shared);
    }
    if let Some((_, private)) = private_cache.filter(|(size, _)| own.abs_diff(*size) <= size / 8) {
        return (private, shared);
    }
    let private = text(pid, "smaps_rollup").map_or(own, |t| parse_private(&t)).min(own);
    *private_cache = Some((own, private));
    (private, shared)
}

pub fn system_memory() -> (u64, u64) {
    parse_meminfo(&fs::read_to_string("/proc/meminfo").unwrap_or_default())
}

/// The time its log or terminal was last written to. 0 if it has none.
pub fn last_output(pid: u32) -> Epoch {
    let output = fs::metadata(format!("/proc/{pid}/fd/1")).ok().filter(|m| {
        let is_terminal = m.file_type().is_char_device() && libc::major(m.rdev()) != 1; // 1 = /dev/null
        m.is_file() || is_terminal
    });
    output.map_or(0, |m| m.mtime())
}

/// `(inode, port)` of all listening TCP sockets, sorted.
///
/// After the listening ones the kernel walks its whole table of connections,
/// which takes about a millisecond on a machine with a lot of memory. Reading
/// in small pieces and leaving early saves most of that.
pub fn listening() -> Vec<(u64, u16)> {
    let files = ["/proc/net/tcp", "/proc/net/tcp6"].into_iter().filter_map(|p| File::open(p).ok());
    let lines = files.map(|f| BufReader::with_capacity(2048, f).lines().map_while(Result::ok));
    let mut found: Vec<_> = lines.flat_map(parse_listening).collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The inodes of the sockets a process has open that are also in `wanted`.
pub fn sockets_of(pid: u32, wanted: &[(u64, u16)]) -> Vec<u64> {
    let inode = |link: PathBuf| link.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok();
    let files = fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten();
    files
        .filter_map(|f| inode(fs::read_link(f.path()).ok()?))
        .filter(|inode| wanted.binary_search_by_key(inode, |w| w.0).is_ok())
        .collect()
}

/// Per-sampler state for matching listening TCP ports to processes.
#[derive(Default)]
pub struct PortIndex {
    /// `(inode, port)` of the listening sockets.
    listening: Vec<(u64, u16)>,
    /// Those that we asked everybody about in vain.
    foreign: Vec<u64>,
}

/// Per-process cached port state.
#[derive(Default)]
pub struct ProcPorts {
    /// Listening socket inodes. None = not looked yet.
    sockets: Option<Vec<u64>>,
}

impl ProcPorts {
    pub fn is_empty_and_checked(&self) -> bool {
        self.sockets.as_ref().is_some_and(Vec::is_empty)
    }
}

impl PortIndex {
    pub fn begin(&mut self, all: &[&ProcPorts]) -> Vec<u64> {
        self.listening = listening();
        let mut missing = self.ownerless(all);
        missing.retain(|s| !self.foreign.contains(s));
        missing
    }

    pub fn update(&self, pid: u32, cache: &mut ProcPorts, missing: &mut Vec<u64>) {
        if cache.sockets.is_none() || !missing.is_empty() {
            let found = sockets_of(pid, &self.listening);
            missing.retain(|m| !found.contains(m));
            cache.sockets = Some(found);
        }
    }

    pub fn finish(&mut self, all: &[&ProcPorts]) {
        self.foreign = self.ownerless(all);
    }

    pub fn ports<'a>(&'a self, cache: &'a ProcPorts) -> Vec<u16> {
        let sockets = cache.sockets.as_deref().unwrap_or_default();
        sockets
            .iter()
            .filter_map(|s| self.listening.binary_search_by_key(s, |l| l.0).ok())
            .map(|i| self.listening[i].1)
            .collect()
    }

    fn ownerless(&self, all: &[&ProcPorts]) -> Vec<u64> {
        let owned: Vec<u64> = all.iter().flat_map(|k| k.sockets.iter().flatten().copied()).collect();
        self.listening.iter().map(|l| l.0).filter(|s| !owned.contains(s)).collect()
    }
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

pub fn owner(pid: u32) -> Option<u32> {
    fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid())
}

/// Verify pid, start time, and effective ownership together.
pub fn identity(id: ProcId) -> Identity {
    let dir = format!("/proc/{}", id.pid);
    let uid = match fs::metadata(&dir) {
        Ok(m) => m.uid(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Identity::Gone,
        Err(_) => return Identity::Unknown,
    };
    let mut line = [0u8; 1024];
    let len = match File::open(format!("{dir}/stat")).and_then(|mut f| f.read(&mut line)) {
        Ok(n) => n,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Identity::Gone,
        Err(_) => return Identity::Unknown,
    };
    let Some(s) = parse_stat(&line[..len]) else {
        return Identity::Unknown;
    };
    if s.id != id || s.ended {
        return Identity::Gone;
    }
    if uid == super::my_uid() { Identity::Mine } else { Identity::OtherUser }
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

pub fn started(stat: &Stat, now: Epoch, uptime: f64, tick_rate: f64) -> Epoch {
    now - (uptime - stat.id.start as f64 / tick_rate) as Epoch
}

pub fn is_same_image(before: &Stat, now: &Stat) -> bool {
    before.comm == now.comm && before.args_at == now.args_at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_an_awkward_name() {
        let line = b"4242 (a) b (c) S 17 4242 4240 34817 4242 4194304 85 0 0 0 7 5 0 0 20 0 1 0 125310 2928640 365 \
            18446744073709551615 1 2 140727567120096 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0 3 4 5 140727567126426 6 7 8 0\n";
        let s = parse_stat(line).unwrap();
        assert_eq!(s.id, ProcId { pid: 4242, start: 125310 });
        assert_eq!((s.ppid, s.sid, s.on_tty, s.comm.as_str()), (17, 4240, true, "a) b (c"));
        assert_eq!((s.ticks, s.args_at), (12, 140727567126426));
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
        assert_eq!(parse_listening(text.lines().map(String::from)), [(31337, 5173), (77, 3000)]);
    }

    #[test]
    fn memory() {
        let status = "Name:\tnode\nVmRSS:\t 900 kB\nRssAnon:\t     100 kB\nRssFile:\t 700 kB\nRssShmem:\t 7 kB\nVmSwap:\t 20 kB\n";
        assert_eq!(parse_memory(status), (120 * 1024, 7 * 1024));
        assert_eq!(parse_private("Rss: 900 kB\nPrivate_Clean: 5 kB\nPrivate_Dirty: 3 kB\nSwapPss: 1 kB\n"), 4096);
        assert_eq!(parse_meminfo("MemTotal: 10 kB\nMemFree: 1 kB\nMemAvailable: 4 kB\n"), (10240, 6144));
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
}
