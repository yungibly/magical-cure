//! What is running, folded into units a person would recognise. Linux only.
//!
//! `table` reads /proc, `names` says what a command line is, `fold` makes units
//! of it. This file keeps what is needed between samples and adds the facts.

mod fold;
#[cfg(test)]
pub mod live;
mod names;
mod table;

use crate::model::{Epoch, Kind, Machine, Member, Parent, ProcId, Unit};
use fold::{Draft, Node, Tie};
use names::{Class, Role};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use table::{Hints, Proc, Slice, Stat};

/// What only work adds up to, in seconds of cpu time. See [`work`].
const WORK: f32 = 0.5;

/// Keeps what is needed between samples: cpu times, last activity.
#[derive(Default)]
pub struct Sampler {
    proc: Proc,
    /// This user's processes as of the last look, by pid.
    table: Vec<Stat>,
    known: HashMap<u32, Known>,
    /// (inode, port) of the listening sockets.
    listening: Vec<(u64, u16)>,
    last: Option<Instant>,
    looks: u64,
}

/// What we remember of a process, so that most of /proc is read only once.
struct Known {
    start: u64,
    comm: table::Comm,
    args_at: u64,
    class: Class,
    cmdline: String,
    cwd: Option<PathBuf>,
    cwd_gone: bool,
    in_project: bool,
    homemade: bool,
    /// For an editor: the folder of what it was told to open. Says more than the
    /// folder it was started in.
    opened: Option<PathBuf>,
    /// Its listening sockets. None = not looked yet.
    sockets: Option<Vec<u64>>,
    port: Option<u16>,
    /// Cpu time at the last sample.
    ticks: Option<u64>,
    started: Epoch,
    active: Option<Epoch>,
    /// What its unit has done lately, in seconds of cpu time. Wears off.
    work: f32,
    origin: Option<(Hints, Slice)>,
    /// For a fork: what it had to itself when it was this large.
    private: Option<(u64, u64)>,
    seen: u64,
}

impl Sampler {
    pub fn new() -> Self {
        Sampler::default()
    }

    /// Look at all processes of this user. Leaves out cure itself and the
    /// programs it was started from, except that an agent or editor among them is kept.
    pub fn sample(&mut self) -> (Vec<Unit>, Machine) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as Epoch);
        let drafts = self.look(now);

        let elapsed = self.last.map(|t| t.elapsed().as_secs_f32().max(0.001));
        self.last = Some(Instant::now());
        let mut units = Vec::with_capacity(drafts.len());
        for draft in &drafts {
            if self.is_contained(draft.root) {
                continue;
            }
            let parent = self.parent(draft, &drafts);
            if !draft.unknown || parent == Parent::Nobody {
                units.push(self.unit(draft, &drafts, parent, now, elapsed));
            }
        }
        for stat in &self.table {
            if let Some(known) = self.known.get_mut(&stat.pid) {
                known.ticks = Some(stat.ticks);
            }
        }

        let (mem_total, mem_used) = self.proc.meminfo();
        (units, Machine { mem_total, mem_used, ..Machine::default() })
    }

    /// Read the process table and fold it. The drafts refer to each other by
    /// their place in the list.
    fn look(&mut self, now: Epoch) -> Vec<Draft> {
        self.looks += 1;
        self.read_table();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let (uptime, tick_rate) = (table::uptime(), table::tick_rate() as f64);
        for i in 0..self.table.len() {
            let stat = self.table[i];
            self.recognise(&stat, &home, now - (uptime - stat.start as f64 / tick_rate) as Epoch);
        }
        let looks = self.looks;
        self.known.retain(|_, k| k.seen == looks);
        self.find_ports(&home);

        let me = std::process::id();
        let above = table::above(&mut self.proc, me);
        let nodes: Vec<Node> = self
            .table
            .iter()
            .map(|stat| {
                let known = &self.known[&stat.pid];
                Node {
                    pid: stat.pid,
                    ppid: stat.ppid,
                    start: stat.start,
                    class: &known.class,
                    on_tty: stat.tty != 0,
                    port: known.port,
                    cwd: known.cwd.as_deref(),
                    in_project: known.in_project,
                    homemade: known.homemade,
                    tie: match stat.pid {
                        pid if pid == me => Tie::Cure,
                        pid if above.contains(&pid) => Tie::Above,
                        _ => Tie::None,
                    },
                }
            })
            .collect();
        fold::fold(&nodes)
    }

    fn read_table(&mut self) {
        self.table.clear();
        let me = table::my_uid();
        let Ok(dir) = std::fs::read_dir("/proc") else { return };
        for entry in dir.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            // Asking for the owner is several times cheaper than reading a file.
            if table::owner(pid) != Some(me) {
                continue;
            }
            if let Some(stat) = self.proc.stat(pid).filter(|s| !s.kernel && !s.ended) {
                self.table.push(stat);
            }
        }
        self.table.sort_unstable_by_key(|s| s.pid);
    }

    /// Fill in or refresh what is known about a process.
    fn recognise(&mut self, stat: &Stat, home: &Path, started: Epoch) {
        let same = |k: &&mut Known| k.start == stat.start;
        // A program that starts another in its place keeps its pid and start time.
        let current = |k: &Known| k.comm == stat.comm && k.args_at == stat.args_at;
        if !self.known.get_mut(&stat.pid).filter(same).is_some_and(|k| current(k)) {
            let args = table::parse_args(self.proc.read(stat.pid, "cmdline").unwrap_or(b""));
            let class = names::classify(stat.comm.as_str(), &table::exe_of(stat.pid), &args);
            let before = self.known.remove(&stat.pid).filter(|k| k.start == stat.start);
            let opened = if class.role == Role::Editor { opened(stat.pid, &args) } else { None };
            let known = Known {
                start: stat.start,
                comm: stat.comm,
                args_at: stat.args_at,
                class,
                cmdline: table::printable(&args),
                cwd: None,
                cwd_gone: false,
                in_project: false,
                homemade: false,
                opened,
                sockets: None,
                port: None,
                ticks: before.as_ref().and_then(|k| k.ticks),
                started: before.as_ref().map_or(started, |k| k.started),
                active: before.as_ref().and_then(|k| k.active),
                work: before.as_ref().map_or(0.0, |k| k.work),
                origin: None,
                private: None,
                seen: 0,
            };
            self.known.insert(stat.pid, known);
        }
        let Some(known) = self.known.get_mut(&stat.pid) else { return };
        known.seen = self.looks;
        // Of the many programs that are nothing of ours, once is enough.
        let settled = known.class.role == Role::Unknown && known.sockets.is_some() && known.port.is_none();
        if !settled && !matches!(known.class.role, Role::Outside | Role::Part) {
            let (cwd, gone) = match &known.opened {
                Some(folder) => (Some(folder.clone()), false),
                None => table::cwd_of(stat.pid),
            };
            if cwd != known.cwd || gone != known.cwd_gone {
                known.in_project = cwd.as_deref().is_some_and(|c| table::is_project(c, gone, home));
                let file = known.class.file.as_deref().map(Path::new);
                known.homemade = known.in_project
                    && matches!(known.class.role, Role::Program | Role::Script)
                    && file.is_none_or(|f| cwd.as_deref().is_some_and(|c| table::is_homemade(f, c, gone, home)));
                (known.cwd, known.cwd_gone) = (cwd, gone);
            }
        }
    }

    /// Match the listening sockets to processes. Going through the open files of
    /// a process is the most expensive thing here, so each is asked once, and
    /// again only while there is a new socket whose owner has not been found.
    fn find_ports(&mut self, home: &Path) {
        let before = std::mem::take(&mut self.listening);
        self.proc.listening(&mut self.listening);
        let mut missing: Vec<u64> =
            self.listening.iter().filter(|s| before.binary_search(s).is_err()).map(|s| s.0).collect();
        // A new socket most likely belongs to a new process.
        let mut newest_first: Vec<(u64, u32)> = self.table.iter().map(|s| (s.start, s.pid)).collect();
        newest_first.sort_unstable_by(|a, b| b.cmp(a));
        for (_, pid) in newest_first {
            let Some(known) = self.known.get_mut(&pid) else { continue };
            let at_rest = known.cwd.as_deref().is_none_or(|c| c == home || c == Path::new("/"));
            let matters = match known.class.role {
                Role::Outside | Role::Part | Role::Script | Role::Wrapper | Role::Shell | Role::Editor => false,
                Role::Unknown | Role::Program => !at_rest,
                _ => true,
            };
            if matters && (known.sockets.is_none() || !missing.is_empty()) {
                let found = known.sockets.get_or_insert_default();
                table::sockets_of(pid, &self.listening, found);
                missing.retain(|m| !found.contains(m));
            }
            known.port = ports(known, &self.listening).min();
        }
    }

    /// From the table, or fresh if it belongs to somebody else.
    fn stat(&mut self, pid: u32) -> Option<Stat> {
        match self.table.binary_search_by_key(&pid, |s| s.pid) {
            Ok(i) => Some(self.table[i]),
            Err(_) => self.proc.stat(pid).filter(|s| !s.ended),
        }
    }

    fn origin(&mut self, pid: u32) -> (Hints, Slice) {
        if let Some(origin) = self.known.get(&pid).and_then(|k| k.origin.clone()) {
            return origin;
        }
        let hints = self.proc.read(pid, "environ").map(table::parse_environ).unwrap_or_default();
        let slice = self.proc.text(pid, "cgroup").map_or(Slice::Other, table::parse_cgroup);
        if let Some(known) = self.known.get_mut(&pid) {
            known.origin = Some((hints, slice.clone()));
        }
        (hints, slice)
    }

    /// Is it inside a container we are not in ourselves? Its folder is not one of
    /// ours then, whatever its name, and stopping it is the container's business.
    fn is_contained(&mut self, root: usize) -> bool {
        let pid = self.table[root].pid;
        match self.origin(pid).1 {
            Slice::Container(theirs) => {
                let own = self.proc.text(std::process::id(), "cgroup").map(table::parse_cgroup);
                own != Some(Slice::Container(theirs))
            }
            _ => false,
        }
    }

    fn unit(&mut self, draft: &Draft, all: &[Draft], parent: Parent, now: Epoch, elapsed: Option<f32>) -> Unit {
        let (root, lead) = (self.table[draft.root], self.table[draft.lead]);

        let mut members = Vec::with_capacity(draft.members.len());
        let mut ports = Vec::new();
        let (mut ticks, mut shared) = (0, 0);
        for m in &draft.members {
            let stat = self.table[*m];
            let (own, all_shared) = self.memory(&stat);
            // Shared memory comes free once, however many processes use it.
            shared = all_shared.max(shared);
            let known = &self.known[&stat.pid];
            // One that is new since the last sample did all of its work since then.
            ticks += stat.ticks - known.ticks.unwrap_or(0).min(stat.ticks);
            ports.extend(self::ports(known, &self.listening));
            members.push(Member {
                id: ProcId { pid: stat.pid, start: stat.start },
                name: known.class.label.to_string(),
                cmdline: known.cmdline.clone(),
                memory: own,
            });
        }
        if let Some(first) = members.first_mut() {
            first.memory += shared;
        }
        ports.sort_unstable();
        ports.dedup();

        let spent = ticks as f32 / table::tick_rate() as f32;
        let cpu = elapsed.map_or(0.0, |e| spent / e * 100.0);
        let lead_known = &self.known[&lead.pid];
        // Some tools go to a folder of their own (pyright does). What was called
        // is then still where the work is, or else the agent that uses it.
        let user = draft.agent.filter(|_| draft.kind == Kind::Lsp).map(|a| self.table[all[a].lead].pid);
        let place = [Some(lead.pid), Some(root.pid), user].into_iter().flatten().map(|p| &self.known[&p]);
        let place = place.into_iter().find(|k| k.in_project).unwrap_or(lead_known);
        let started = self.known[&root.pid].started;
        // Kept with every member: the root can end before the rest does.
        let before = || draft.members.iter().map(|m| &self.known[&self.table[*m].pid]);
        let work = before().map(|k| k.work).fold(0.0, f32::max);
        // "No jobs, waiting" every few seconds does not mean that anybody needs
        // an unknown program. But it may be computing something, so at first sight
        // look at all it has done so far.
        let elapsed = elapsed.or(draft.unknown.then(|| (now - started).max(1) as f32));
        let work = elapsed.map_or(0.0, |e| self::work(work, spent, e));
        let active = match before().filter_map(|k| k.active).max() {
            _ if work > WORK => now,
            active if draft.unknown => active.unwrap_or(started),
            Some(active) => active.max(last_output(lead.pid)),
            None => first_active(lead.pid, lead_known),
        };
        let unit = Unit {
            root: ProcId { pid: root.pid, start: root.start },
            label: lead_known.class.label.to_string(),
            kind: draft.kind,
            ports,
            memory: members.iter().map(|m| m.memory).sum(),
            members,
            cpu,
            started,
            active: active.min(now).max(started),
            cwd: place.cwd.clone(),
            cwd_gone: place.cwd_gone,
            parent,
        };
        for m in &draft.members {
            if let Some(known) = self.known.get_mut(&self.table[*m].pid) {
                known.active = Some(unit.active);
                known.work = work;
            }
        }
        unit
    }

    /// (its own, shared) bytes that would come free if it ended.
    ///
    /// The sum of resident sizes would count the program file and libraries once
    /// per process, and they stay cached anyway. What the kernel can tell exactly
    /// (smaps_rollup) takes a millisecond or more per process, 200 times what
    /// `status` takes. So: anonymous memory and swap from `status`. That is only
    /// wrong for forks that have not started another program, which share most of
    /// it with their parent. For those the exact number is read, and read again
    /// only when their size has changed by an eighth.
    fn memory(&mut self, stat: &Stat) -> (u64, u64) {
        let memory = self.proc.text(stat.pid, "status").map(table::parse_memory).unwrap_or_default();
        let parent = self.table.binary_search_by_key(&stat.ppid, |s| s.pid).map(|i| self.table[i]);
        let is_fork = stat.args_at != 0 && parent.is_ok_and(|p| p.args_at == stat.args_at);
        if !is_fork || memory.own < 1 << 20 {
            return (memory.own, memory.shared);
        }
        let before = self.known.get(&stat.pid).and_then(|k| k.private);
        if let Some((_, private)) = before.filter(|(size, _)| memory.own.abs_diff(*size) <= size / 8) {
            return (private, memory.shared);
        }
        let private = self.proc.text(stat.pid, "smaps_rollup").map_or(memory.own, table::parse_private).min(memory.own);
        if let Some(known) = self.known.get_mut(&stat.pid) {
            known.private = Some((memory.own, private));
        }
        (private, memory.shared)
    }

    /// Who started it, and are they still there? In doubt they are.
    fn parent(&mut self, draft: &Draft, all: &[Draft]) -> Parent {
        if let Some(agent) = draft.agent {
            return Parent::Agent(self.table[all[agent].root].pid);
        }
        // An agent, an editor or a shell is somebody in its own right.
        if draft.host.is_some() || matches!(draft.kind, Kind::Agent | Kind::Editor | Kind::Shell) {
            return Parent::Somebody;
        }
        let root = self.table[draft.root];
        let Some(above) = self.stat(root.ppid).filter(|_| root.ppid != 0) else { return Parent::Somebody };
        let (hints, slice) = self.origin(root.pid);
        let is_adopted = is_adopted(&root, &above);
        // Agents also start things in a tmux of their own, which outlives them. But
        // what was typed into a shell there is somebody's.
        let in_a_shell = self.known.get(&above.pid).is_some_and(|k| k.class.role == Role::Shell);
        if !is_adopted && (in_a_shell || !hints.by_agent) {
            return Parent::Somebody;
        }
        if hints.service == Some(root.pid) || slice == Slice::Service || draft.kind == Kind::Service {
            return Parent::Service;
        }
        // The shell it was started from is still open, or it holds a terminal of
        // its own.
        let leader = if root.sid == root.pid { root.tty != 0 } else { root.sid != 0 && self.stat(root.sid).is_some() };
        if is_adopted && leader {
            return Parent::Somebody;
        }
        match self.starter(draft, all, hints) {
            Some(agent) => Parent::Agent(agent),
            None => Parent::Nobody,
        }
    }

    /// Agents start servers in the background through a shell that ends at once,
    /// which cuts the tie between the two. Find the agent, if it still runs.
    fn starter(&self, draft: &Draft, all: &[Draft], hints: Hints) -> Option<u32> {
        let root = &self.table[draft.root];
        let cwd = |d: &Draft| self.known[&self.table[d.lead].pid].cwd.as_deref();
        all.iter()
            .filter(|d| d.kind == Kind::Agent && self.table[d.root].start <= root.start)
            .find(|d| match hints.agent {
                // One that is younger has only come by the same number.
                Some(pid) => d.members.iter().any(|m| self.table[*m].pid == pid && self.table[*m].start <= root.start),
                // It did not leave its number. One that runs in the same folder
                // or above it may well be the one.
                None => {
                    hints.by_agent && matches!((cwd(draft), cwd(d)), (Some(ours), Some(its)) if ours.starts_with(its))
                }
            })
            .map(|d| self.table[d.root].pid)
    }
}

fn ports<'a>(known: &'a Known, listening: &'a [(u64, u16)]) -> impl Iterator<Item = u16> + 'a {
    let sockets = known.sockets.as_deref().unwrap_or_default();
    sockets.iter().filter_map(|s| listening.binary_search_by_key(s, |l| l.0).ok()).map(|i| listening[i].1)
}

/// Has `child` been handed over to `parent` after whoever started it ended?
///
/// A process begins in the session of the one that starts it. If it is in
/// another one now and did not make its own, its parent did not start it. If it
/// did make its own, only a parent that is known to take in orphans says so.
fn is_adopted(child: &Stat, parent: &Stat) -> bool {
    if child.sid == parent.sid {
        return false;
    }
    let takes_in = parent.pid == 1
        || matches!(parent.comm.as_str(), "systemd" | "init" | "tini" | "dumb-init" | "docker-init" | "catatonit");
    takes_in || (child.sid != child.pid && child.sid != 0 && parent.sid != 0)
}

/// The folder of the first file or folder in the arguments of an editor.
fn opened(pid: u32, args: &[String]) -> Option<PathBuf> {
    let cwd = table::cwd_of(pid).0?;
    let mut paths = args.iter().skip(1).filter(|a| !a.starts_with(['-', '+']));
    let path = paths.find_map(|a| cwd.join(a).canonicalize().ok())?;
    if path.is_dir() {
        Some(path)
    } else {
        path.parent().map(Path::to_path_buf)
    }
}

/// Tells work from waiting: seconds of cpu time beyond what a server takes for
/// just being there, up to now. Watchers poll the whole time, and everything
/// collects garbage now and then. Neither may look as if somebody were using it.
fn work(before: f32, spent: f32, elapsed: f32) -> f32 {
    const WAITING: f32 = 0.02;
    (before + spent - elapsed * WAITING).clamp(0.0, 2.0 * WORK)
}

/// When did a process we see for the first time last do something? The kernel
/// does not say, but its output does. Agents are quiet there; Claude Code writes
/// a transcript.
fn first_active(pid: u32, known: &Known) -> Epoch {
    let transcript = match (&known.cwd, known.class.role, known.class.label.as_ref()) {
        (Some(cwd), Role::Agent, "claude") => newest_transcript(cwd),
        _ => 0,
    };
    last_output(pid).max(transcript)
}

/// The time its log or terminal was last written to. 0 if it has none.
fn last_output(pid: u32) -> Epoch {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let output = std::fs::metadata(format!("/proc/{pid}/fd/1")).ok().filter(|m| {
        let is_terminal = m.file_type().is_char_device() && libc::major(m.rdev()) != 1; // 1 = /dev/null
        m.is_file() || is_terminal
    });
    output.map_or(0, |m| m.mtime())
}

fn newest_transcript(cwd: &Path) -> Epoch {
    use std::os::unix::fs::MetadataExt;
    let Some(home) = std::env::var_os("HOME") else { return 0 };
    let folder: String =
        cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let Ok(dir) = std::fs::read_dir(Path::new(&home).join(".claude/projects").join(folder)) else { return 0 };
    dir.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.mtime())
        .max()
        .unwrap_or(0)
}

// ------------------------------------------------------- one question at a time

/// The process as it is now, if it is still the same one.
pub fn stat_of(id: ProcId) -> Option<Stat> {
    Proc::default().stat(id.pid).filter(|s| s.start == id.start && !s.ended)
}

/// Still the same process as when it was sampled?
pub fn is_alive(id: ProcId) -> bool {
    stat_of(id).is_some()
}

pub fn is_mine(id: ProcId) -> bool {
    table::owner(id.pid) == Some(table::my_uid())
}

/// cure itself and everything it was started from.
pub fn own_line() -> Vec<u32> {
    let me = std::process::id();
    let mut line = table::above(&mut Proc::default(), me);
    line.insert(0, me);
    line
}

/// Who is in a folder right now, or below it: the [`Unit::label`] of an agent,
/// an editor or a shell, in this order. A fresh look, for right before acting.
///
/// The shell that cure was started from is not among them, just as it is not in
/// a sample: whoever asks knows where cure was started. Nor are the units with
/// these roots, whom a plan knows about.
pub fn somebody_in(folder: &Path, known_already: &[ProcId]) -> Option<String> {
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
    let mut sampler = Sampler::new();
    let mut drafts = sampler.look(0);
    drafts.retain(|d| {
        let root = &sampler.table[d.root];
        let id = ProcId { pid: root.pid, start: root.start };
        !known_already.contains(&id) && !sampler.is_contained(d.root)
    });
    let known = |i: usize| &sampler.known[&sampler.table[i].pid];
    let inside = |i: usize| known(i).cwd.as_deref().is_some_and(|c| c.starts_with(&folder));
    let of = |kind: Kind| {
        // An agent that sits in the main checkout may be running a command in a
        // worktree, so all of its processes count.
        let is_in = |d: &&Draft| inside(d.lead) || (kind == Kind::Agent && d.members.iter().any(|m| inside(*m)));
        drafts.iter().filter(|d| d.kind == kind).find(is_in)
    };
    let who = of(Kind::Agent).or_else(|| of(Kind::Editor)).or_else(|| of(Kind::Shell))?;
    Some(known(who.lead).class.label.to_string())
}

/// Processes that `members` have started and that belong with them, but are not
/// among them. Leaves out what is a unit of its own by now: stopping an agent
/// does not stop the server it started.
pub fn joined_since(members: &[ProcId]) -> Vec<ProcId> {
    let mut sampler = Sampler::new();
    sampler.read_table();
    if sampler.below(members, |_, _| true).is_empty() {
        return Vec::new(); // the usual case, and much cheaper
    }
    let drafts = sampler.look(0);
    let mut unit_of = HashMap::new();
    for (i, draft) in drafts.iter().enumerate() {
        unit_of.extend(draft.members.iter().map(|m| (sampler.table[*m].pid, i)));
    }
    let own = own_line();
    sampler.below(members, |child, parent| {
        let role = sampler.known.get(&child).map(|k| k.class.role);
        let apart = matches!(role, None | Some(Role::Outside | Role::Agent | Role::Editor | Role::Shell));
        !own.contains(&child) && unit_of.get(&child) == unit_of.get(&parent) && (!apart || unit_of.contains_key(&child))
    })
}

impl Sampler {
    /// Children of `members`, their children and so on, as far as `belongs(child,
    /// parent)` goes along. Only those not in `members`.
    fn below(&self, members: &[ProcId], belongs: impl Fn(u32, u32) -> bool) -> Vec<ProcId> {
        let mut all = members.to_vec();
        let mut i = 0;
        while i < all.len() {
            let parent = all[i];
            i += 1;
            if self.table.binary_search_by_key(&parent.pid, |s| s.pid).map(|p| self.table[p].start) != Ok(parent.start)
            {
                continue;
            }
            for stat in self.table.iter().filter(|s| s.ppid == parent.pid) {
                let id = ProcId { pid: stat.pid, start: stat.start };
                if !all.contains(&id) && belongs(id.pid, parent.pid) {
                    all.push(id);
                }
            }
        }
        all.split_off(members.len())
    }
}

#[cfg(test)]
pub fn start_of(pid: u32) -> Option<u64> {
    Proc::default().stat(pid).map(|s| s.start)
}

#[cfg(test)]
mod tests {
    use super::live::{until, Stage};
    use super::*;
    use std::time::Duration;

    /// Tests may themselves run in something systemd started.
    fn left_alone() -> Parent {
        match table::parse_cgroup(&std::fs::read_to_string("/proc/self/cgroup").unwrap()) {
            Slice::Service => Parent::Service,
            _ => Parent::Nobody,
        }
    }

    /// Also one that has nothing to do with what was started first any more.
    #[test]
    fn a_stage_leaves_nothing_behind() {
        let stage = Stage::new();
        let web = stage.folder("web");
        stage.detach(&web, "(python3 @/serve.py &)");
        stage.port(&web);
        let (units, _) = Sampler::new().sample();
        let id = units.iter().find(|u| u.cwd.as_deref() == Some(&web)).unwrap().root;
        std::fs::remove_dir_all(&web).unwrap();
        drop(stage);
        assert!(!is_alive(id));
    }

    #[test]
    fn a_dev_server_whose_owner_is_gone() {
        let stage = Stage::new();
        let web = stage.folder("web");
        let id = stage.detach(
            &web,
            "bash -c '(exec -a esbuild python3 @/wait.py --service=1) & exec -a vite python3 @/serve.py'; true",
        );
        let port = stage.port(&web);
        let mut sampler = Sampler::new();
        let unit = stage.unit(&mut sampler, id, |u| u.members.len() == 3 && !u.ports.is_empty());
        assert_eq!((unit.title(), unit.kind), (format!("vite :{port}"), Kind::Server));
        assert_eq!(unit.root, id);
        assert_eq!(unit.parent, left_alone());
        assert_eq!((unit.cwd.as_deref(), unit.cwd_gone), (Some(web.as_path()), false));
        // Two Pythons, with the memory of their shared libraries left out.
        assert!((4 << 20..60 << 20).contains(&unit.memory), "{} bytes", unit.memory);
        assert_eq!(unit.memory, unit.members.iter().map(|m| m.memory).sum::<u64>());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as Epoch;
        assert!((now - 15..=now + 1).contains(&unit.started), "{} at {now}", unit.started);
        assert!(is_alive(id) && !is_alive(ProcId { start: id.start + 1, ..id }));
    }

    /// git deletes and makes folders again when it switches branches.
    #[test]
    fn a_folder_that_is_deleted_and_made_again() {
        let stage = Stage::new();
        let web = stage.folder("web");
        let id = stage.detach(&web, "exec -a vite python3 @/serve.py");
        stage.port(&web);
        let mut sampler = Sampler::new();
        assert!(!stage.unit(&mut sampler, id, |u| u.label == "vite").cwd_gone);
        std::fs::remove_dir_all(&web).unwrap();
        let (units, _) = sampler.sample();
        let unit = units.iter().find(|u| u.root == id).unwrap();
        assert_eq!((unit.cwd.as_deref(), unit.cwd_gone), (Some(web.as_path()), true));
        std::fs::create_dir(&web).unwrap();
        let (units, _) = sampler.sample();
        let unit = units.iter().find(|u| u.root == id).unwrap();
        assert_eq!((unit.cwd.as_deref(), unit.cwd_gone), (Some(web.as_path()), false));
    }

    #[test]
    fn a_folder_that_is_really_called_deleted() {
        let stage = Stage::new();
        let odd = stage.folder("old (deleted)");
        let id = stage.detach(&odd, "exec -a vite python3 @/serve.py");
        stage.port(&odd);
        let unit = stage.unit(&mut Sampler::new(), id, |u| u.label == "vite");
        assert_eq!((unit.cwd.as_deref(), unit.cwd_gone), (Some(odd.as_path()), false));
        std::fs::remove_dir_all(&odd).unwrap();
        let unit = stage.unit(&mut Sampler::new(), id, |_| true);
        assert_eq!((unit.cwd.as_deref(), unit.cwd_gone), (Some(odd.as_path()), true));
    }

    #[test]
    fn an_agent_and_the_server_it_started() {
        let stage = Stage::new();
        let (main, tree) = (stage.folder("main"), stage.folder("tree"));
        let line = "exec -a claude python3 -c \"import subprocess, time
subprocess.Popen(['bash', '-c', 'cd @/tree; exec -a vite python3 @/serve.py; true'])
subprocess.Popen(['bash', '-c', 'cd @/tree/deep; sleep 100; true'])
time.sleep(100)\"";
        std::fs::create_dir(tree.join("deep")).unwrap();
        let id = stage.detach(&main, line);
        stage.port(&tree);
        let mut sampler = Sampler::new();
        let agent = stage.unit(&mut sampler, id, |u| u.kind == Kind::Agent && u.members.len() == 3);
        assert_eq!((agent.label.as_str(), &agent.parent), ("claude", &Parent::Somebody));
        let (units, _) = sampler.sample();
        let vite = units.iter().find(|u| u.cwd.as_deref() == Some(&tree) && u.label == "vite").unwrap();
        assert_eq!(vite.parent, Parent::Agent(id.pid));
        // It sits in main, but one of its commands runs in tree/deep.
        assert_eq!(somebody_in(&main, &[]).as_deref(), Some("claude"));
        assert_eq!(somebody_in(&tree, &[]).as_deref(), Some("claude"));
        assert_eq!(somebody_in(&tree, &[id]), None);
        assert_eq!(somebody_in(&stage.folder("empty"), &[]), None);
        // What the agent started for itself goes with it, the server does not.
        assert_eq!(joined_since(&[id]).len(), 2);
    }

    /// pyright works from the folder it is installed in, and worktrees often
    /// share that with the main checkout.
    #[test]
    fn a_language_server_is_where_its_user_is() {
        let stage = Stage::new();
        let tree = stage.folder("tree");
        stage.folder("main/node_modules/pyright/dist");
        for line in [
            "(cd @/main/node_modules/pyright/dist; exec -a pyright python3 @/wait.py); true",
            "exec -a claude python3 -c \"import subprocess
subprocess.run(['pyright', '@/wait.py'], executable='python3', cwd='@/main/node_modules/pyright/dist')\"",
        ] {
            let id = stage.detach(&tree, line);
            let unit = until(|| {
                let (units, _) = Sampler::new().sample();
                let ours = |u: &Unit| u.root == id || u.parent == Parent::Agent(id.pid);
                units.into_iter().find(|u| u.label == "pyright" && ours(u))
            });
            assert_eq!(unit.cwd.as_deref(), Some(tree.as_path()), "{line}");
        }
    }

    #[test]
    fn an_agent_that_left_its_number() {
        let stage = Stage::new();
        let agent = stage.detach(&stage.folder("a"), "exec -a claude python3 @/wait.py");
        stage.unit(&mut Sampler::new(), agent, |u| u.kind == Kind::Agent);
        let with = |pid: u32| format!("CLAUDE_PID={pid} exec -a vite python3 @/wait.py");
        let known = stage.detach(&stage.folder("b"), &with(agent.pid));
        let gone = stage.detach(&stage.folder("c"), &with(4_194_303));
        let mut sampler = Sampler::new();
        assert_eq!(stage.unit(&mut sampler, known, |u| u.label == "vite").parent, Parent::Agent(agent.pid));
        assert_eq!(stage.unit(&mut sampler, gone, |u| u.label == "vite").parent, left_alone());
        // The same for what it has put into a tmux.
        let tmux = "exec -a tmux python3 -c \"import subprocess
subprocess.run(['vite', '@/wait.py'], executable='python3', start_new_session=True)\"";
        for (folder, pid, parent) in [("d", agent.pid, Parent::Agent(agent.pid)), ("e", 4_194_303, left_alone())] {
            let folder = stage.folder(folder);
            stage.detach(&folder, &format!("export CLAUDE_PID={pid}; {tmux}"));
            let found = until(|| {
                let (units, _) = Sampler::new().sample();
                units.into_iter().find(|u| u.label == "vite" && u.cwd.as_deref() == Some(&folder))
            });
            assert_eq!(found.parent, parent);
        }
    }

    #[test]
    fn an_agent_whose_number_went_to_another_one() {
        let stage = Stage::new();
        let wait = "until [ -s pid ]; do sleep .02; done; CLAUDE_PID=$(<pid) exec -a vite python3 @/wait.py";
        let server = stage.detach(&stage.dir, wait);
        std::thread::sleep(Duration::from_millis(50));
        let agent = stage.detach(&stage.dir, "exec -a claude python3 @/wait.py");
        assert!(agent.start > server.start);
        stage.unit(&mut Sampler::new(), agent, |u| u.kind == Kind::Agent);
        std::fs::write(stage.dir.join("pid"), agent.pid.to_string()).unwrap();
        assert_eq!(stage.unit(&mut Sampler::new(), server, |u| u.label == "vite").parent, left_alone());
    }

    /// `kitty` holds a terminal with a shell in it, in which `line` is typed.
    fn in_a_terminal(stage: &Stage, line: &str) -> ProcId {
        let script = "import os, pty, sys, time
pid, fd = pty.fork()
if pid == 0: os.execvp('bash', ['bash', '--norc', '-i'])
os.write(fd, sys.argv[1].encode() + b'\\n')
while True: os.read(fd, 4096)";
        std::fs::write(stage.dir.join("kitty.py"), script).unwrap();
        stage.detach(&stage.dir, &format!("exec -a kitty python3 @/kitty.py '{line}'"))
    }

    #[test]
    fn servers_in_a_terminal_belong_to_somebody() {
        // As usual, and cut off from the shell by another one in between.
        for line in ["exec -a vite python3 serve.py", "(exec -a vite python3 serve.py &)"] {
            let stage = Stage::new();
            let line = line.replace("exec -a", "bash -c \"exec -a").replace("serve.py", "serve.py\"");
            in_a_terminal(&stage, &line);
            stage.port(&stage.dir);
            let (units, _) = Sampler::new().sample();
            let here = |k: Kind| units.iter().find(|u| u.kind == k && u.cwd.as_deref() == Some(&stage.dir));
            assert_eq!(
                here(Kind::Server).map(|u| (u.label.as_str(), &u.parent)),
                Some(("vite", &Parent::Somebody)),
                "{line}"
            );
            assert_eq!(here(Kind::Shell).map(|u| u.members.len()), Some(1));
            assert_eq!(somebody_in(&stage.dir, &[]).as_deref(), Some("bash"));
        }
    }

    #[test]
    fn work_is_told_from_waiting() {
        // Cpu time in each of the samples taken every two seconds, over and over.
        let is_busy = |spent: &[f32]| {
            let all = spent.iter().cycle().take(1000);
            all.scan(0.0, |before, s| { *before = work(*before, *s, 2.0); Some(*before) }).any(|w| w > WORK)
        };
        assert!(!is_busy(&[0.03]), "wrangler, which nobody uses");
        assert!(!is_busy(&[0.0, 0.1, 0.1, 0.0, 0.0, 0.0, 0.0, 0.0]), "flask --debug, now and then");
        assert!(is_busy(&[0.06]) && is_busy(&[0.0, 0.4, 0.3]), "one that is used");

        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 -c 'while True: pass'");
        let idle = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py");
        let mut sampler = Sampler::new();
        stage.unit(&mut sampler, id, |u| u.label == "vite");
        stage.unit(&mut sampler, idle, |u| u.label == "vite");
        let first = stage.unit(&mut sampler, idle, |_| true).active;
        std::thread::sleep(Duration::from_millis(1100));
        let busy = stage.unit(&mut sampler, id, |u| u.active > u.started);
        assert!(busy.cpu > 10.0, "{}", busy.cpu);
        assert_eq!(stage.unit(&mut sampler, idle, |_| true).active, first);
    }

    /// Also while cure is open.
    #[test]
    fn output_is_a_sign_of_life() {
        let stage = Stage::new();
        let id = stage.detach(&stage.dir, "exec -a vite python3 @/wait.py > log");
        let mut sampler = Sampler::new();
        let first = stage.unit(&mut sampler, id, |u| u.label == "vite").active;
        let log = std::fs::File::options().append(true).open(stage.dir.join("log")).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        log.set_modified(later).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let active = stage.unit(&mut sampler, id, |_| true).active;
        let later = later.duration_since(UNIX_EPOCH).unwrap().as_secs() as Epoch;
        assert!(first < active && active < later, "{first} {active} {later}");
    }

    #[test]
    fn an_unknown_program_shows_once_it_is_left_alone() {
        let stage = Stage::new();
        std::fs::copy(stage.dir.join("wait.py"), stage.dir.join("worker.py")).unwrap();
        std::fs::write(stage.dir.join("watch.sh"), "while true; do sleep 1; done").unwrap();
        std::fs::copy("/bin/bash", stage.dir.join("crawler")).unwrap();
        let agent = stage.detach(&stage.folder("agent"), "exec -a claude python3 @/wait.py");
        let env = format!("CLAUDE_PID={}", agent.pid);
        let mut sampler = Sampler::new();
        stage.unit(&mut sampler, agent, |u| u.kind == Kind::Agent);

        let tree = stage.folder("tree");
        let mut start = |line: &str, label: &str| {
            let owned = stage.detach(&tree, &format!("{env} {line}"));
            let left = stage.detach(&tree, line);
            let unit = stage.unit(&mut sampler, left, |u| u.label == label);
            assert_eq!((unit.kind, unit.parent, unit.cwd.as_ref()), (Kind::Other, left_alone(), Some(&tree)));
            (owned, left)
        };
        let all = [
            start("python3 @/worker.py", "worker.py"),
            start("bash ../watch.sh", "watch.sh"),
            start("../crawler -c 'sleep 100; true'", "crawler"),
            start("bash -c 'until false; do sleep 1; done'", "bash -c"),
        ];
        let installed = stage.detach(&tree, "exec sleep 100");
        let is_in = |units: &[Unit], id: ProcId| units.iter().any(|u| u.members.iter().any(|m| m.id == id));
        let (units, _) = sampler.sample();
        assert!(all.iter().all(|(owned, left)| is_in(&units, *left) && !is_in(&units, *owned)));
        // SAFETY: a process this test started.
        unsafe { libc::kill(agent.pid as i32, libc::SIGKILL) };
        for (owned, _) in all {
            assert_eq!(stage.unit(&mut sampler, owned, |_| true).parent, left_alone());
        }
        assert!(!is_in(&sampler.sample().0, installed));

        std::fs::remove_dir_all(&tree).unwrap();
        let unit = stage.unit(&mut sampler, all[0].1, |u| u.cwd_gone);
        assert_eq!(unit.label, "worker.py");
    }

    /// Nobody needs a worker for its log. But it may have been computing for days.
    #[test]
    fn an_unknown_program_is_in_use_while_it_works() {
        let stage = Stage::new();
        std::fs::write(stage.dir.join("chatty.py"), "import time\nwhile True: print('no jobs', flush=True); time.sleep(.1)")
            .unwrap();
        std::fs::write(stage.dir.join("busy.py"), "while True: pass").unwrap();
        let chatty = stage.detach(&stage.dir, "exec python3 chatty.py > log");
        let busy = stage.detach(&stage.dir, "exec python3 busy.py");
        // cure ls takes a single look.
        until(|| {
            let unit = stage.unit(&mut Sampler::new(), busy, |_| true);
            (unit.active > unit.started + 1).then_some(())
        });
        let mut sampler = Sampler::new();
        for _ in 0..2 {
            let unit = stage.unit(&mut sampler, chatty, |_| true);
            assert_eq!(unit.active, unit.started);
        }
    }

    #[test]
    fn forks_do_not_count_their_memory_twice() {
        let stage = Stage::new();
        let line = "exec -a gunicorn python3 -c \"import os, time
b = bytearray(64 << 20)
for i in range(0, len(b), 4096): b[i] = 1
os.fork() and os.fork() and os.fork()
time.sleep(100)\"";
        let id = stage.detach(&stage.dir, line);
        let unit = stage.unit(&mut Sampler::new(), id, |u| u.members.len() == 4);
        assert!((64 << 20..90 << 20).contains(&unit.memory), "{} MB", unit.memory >> 20);
    }

    #[test]
    fn cure_does_not_show_itself() {
        let (units, machine) = Sampler::new().sample();
        let own = own_line();
        let me = std::process::id();
        assert_eq!(own[0], me);
        for unit in &units {
            for member in unit.members.iter().filter(|m| own.contains(&m.id.pid)) {
                assert!(unit.is_somebody() && member.id.pid != me, "{unit:?}");
            }
        }
        assert!(machine.mem_total > machine.mem_used && machine.mem_used > 0);
    }

    /// For people: `cargo test -- --ignored --nocapture everything`
    #[test]
    #[ignore = "prints what runs on this machine"]
    fn everything() {
        let mut sampler = Sampler::new();
        for _ in 0..2 {
            let start = Instant::now();
            sampler.sample();
            println!("{} processes in {:?}", sampler.table.len(), start.elapsed());
            std::thread::sleep(Duration::from_secs(1));
        }
        for u in sampler.sample().0 {
            let cwd = u.cwd.as_deref().unwrap_or(Path::new("?")).display();
            let gone = if u.cwd_gone { " (gone)" } else { "" };
            println!(
                "\n{} {:?} {:?}, {} MB, {:.1}%, in {cwd}{gone}",
                u.title(),
                u.kind,
                u.parent,
                u.memory >> 20,
                u.cpu
            );
            for m in u.members {
                println!("  {:>7} {:>5} MB  {}  {:.100}", m.id.pid, m.memory >> 20, m.name, m.cmdline);
            }
        }
    }

    /// For people: `cargo test --release -- --ignored --nocapture cost`
    #[test]
    #[ignore = "starts hundreds of processes and measures"]
    fn cost() {
        let stage = Stage::new();
        let web = stage.folder("web");
        // Not in the project, or they would be a unit of 500.
        stage.detach(&stage.folder("node_modules"), "for i in $(seq 500); do sleep 90 & done; wait");
        for _ in 0..40 {
            stage.detach(&web, "exec -a vite python3 @/serve.py");
        }
        std::thread::sleep(Duration::from_secs(4));
        let mut sampler = Sampler::new();
        // Cpu time, so that it means something on a busy machine too.
        let spent = || {
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: `t` is valid for writing for the length of the call.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
            Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
        };
        let mut time = |what: &str| {
            let (start, cpu) = (Instant::now(), spent());
            let units = sampler.sample().0.len();
            let (wall, cpu) = (start.elapsed(), spent() - cpu);
            println!("{what}: {cpu:?} of cpu, {wall:?} in all, {} processes, {units} units", sampler.table.len());
        };
        time("first");
        for _ in 0..5 {
            time("again");
        }
        stage.detach(&web, "exec -a vite python3 @/serve.py");
        std::thread::sleep(Duration::from_millis(300));
        time("with a new port");
        let start = Instant::now();
        somebody_in(&web, &[]);
        println!("somebody_in: {:?}", start.elapsed());
    }
}
