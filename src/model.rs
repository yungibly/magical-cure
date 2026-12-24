//! What there is. Shared by every part; see DESIGN.md for the reasoning.
//!
//! `scan` fills a [`World`], `triage` turns it into [`Item`]s, `act` turns
//! chosen items into a [`Plan`] and carries it out. Nothing here does I/O.

use serde::Serialize;
use std::path::{Path, PathBuf};

/// Seconds since 1970. 0 = unknown.
pub type Epoch = i64;

// ---------------------------------------------------------------- the machine

#[derive(Clone, Debug, Default)]
pub struct World {
    pub now: Epoch,
    pub repos: Vec<Repo>,
    pub worktrees: Vec<Worktree>,
    pub units: Vec<Unit>,
    pub machine: Machine,
    /// True until the first complete pass over all repos is done.
    pub looking: bool,
    /// The directory cure was started in.
    pub here: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Machine {
    pub mem_total: u64,
    pub mem_used: u64,
    pub disk_total: u64,
    pub disk_free: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Repo {
    /// Canonical common git dir. Identifies the repo everywhere.
    pub id: PathBuf,
    /// Folder name of the main checkout.
    pub name: String,
    /// Main checkout (or the bare repo itself).
    pub main: PathBuf,
    pub bare: bool,
    /// Branch that finished work ends up in, e.g. `main`. Empty if none was found.
    pub base: String,
    /// Local branches that are not checked out anywhere.
    pub branches: Vec<Branch>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub name: String,
    pub sha: String,
    pub landed: Landed,
    pub last_commit: Epoch,
}

/// Where the commits of a branch or worktree are, seen from the base branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Landed {
    /// This *is* the base branch.
    Base,
    /// Never had a commit of its own.
    Nothing,
    /// All commits are reachable from the base branch.
    Merged,
    /// The commits are not, but their changes are: squash merge, rebase or cherry-pick.
    Squashed,
    /// `ahead` commits whose changes are only here.
    Open { ahead: usize },
    /// The branch has no commits at all.
    Unborn,
    /// Could not be determined. Treat as work that would be lost.
    #[default]
    Unknown,
}

impl Landed {
    /// True if removing this loses no commits.
    pub fn is_safe(&self) -> bool {
        matches!(self, Landed::Nothing | Landed::Merged | Landed::Squashed)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Worktree {
    pub path: PathBuf,
    /// [`Repo::id`].
    pub repo: PathBuf,
    /// Folder name.
    pub name: String,
    pub branch: Option<String>,
    pub head: String,
    pub is_main: bool,
    /// False if the folder is gone and only git's record of it is left.
    pub exists: bool,
    /// It is gone, but so is everything else on the disk that it was on.
    pub unplugged: bool,
    /// `git worktree lock`, with its reason (may be empty).
    pub pinned: Option<String>,
    pub landed: Landed,
    pub behind: usize,
    /// Uncommitted changes, untracked files included. Complete: never truncated.
    pub changes: Vec<Change>,
    /// Newest first, at most 20: the commits that are only here.
    pub commits: Vec<Commit>,
    /// Hand-made files git ignores (`.env`, `dev.db`), relative to `path`, that
    /// the main checkout does not have in the same form. An entry can be a folder:
    /// a repo of its own, or one with too many files to list. Tracked files that
    /// git was told not to look at (`--skip-worktree`) are here too if changed, and
    /// those that a filter like nbstripout hides a change in.
    pub local_files: Vec<PathBuf>,
    /// Newest sign of life: commit, edited file, agent transcript, checkout.
    pub touched: Epoch,
    /// None until measured.
    pub disk: Option<Disk>,
    /// An operation git is in the middle of: "rebase", "merge", ...
    pub midway: Option<String>,
    /// Something could not be read, so nothing here is certain.
    pub trouble: Option<String>,
}

impl Worktree {
    /// The reason, if a person has pinned it.
    pub fn pin(&self) -> Option<&str> {
        self.pinned.as_deref().filter(|_| self.locked_by().is_none())
    }

    /// Claude Code locks a worktree while an agent works in it, which need not
    /// be the folder that it runs in: `claude agent a1b2 (pid 4711)`. If it is
    /// killed, the lock stays. So this is no pin, but the pid of somebody who is
    /// in there, if still alive.
    pub fn locked_by(&self) -> Option<u32> {
        let why = self.pinned.as_deref()?;
        if !(why.starts_with("claude agent ") || why.starts_with("claude session ")) {
            return None;
        }
        let pid = why.rsplit_once("(pid ")?.1;
        pid.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The two status letters of `git status --porcelain`, e.g. `" M"`, `"??"`.
    pub code: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Disk {
    /// Bytes on disk of the checkout, nested worktrees not included.
    pub total: u64,
    /// Folders that can be built again, largest first.
    pub builds: Vec<BuildDir>,
    /// Other repos in it that may hold work, submodules aside, relative to the
    /// checkout: `vendor/foo`. They would go with it, and cannot be kept.
    pub repos: Vec<String>,
}

impl Disk {
    pub fn builds_total(&self) -> u64 {
        self.builds.iter().map(|b| b.bytes).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildDir {
    pub path: PathBuf,
    /// Relative to the checkout: `target`, `web/node_modules`.
    pub name: String,
    pub bytes: u64,
    /// Newest modification found near its top; a hint for "not built since".
    pub touched: Epoch,
}

// ------------------------------------------------------------ what is running

/// A program the way a person thinks of it. `npm run dev` -> `sh` -> `node vite`
/// -> `esbuild` is one unit called `vite`.
#[derive(Clone, Debug)]
pub struct Unit {
    /// The topmost process of the unit. With `start`, identifies it.
    pub root: ProcId,
    /// `vite`, `next`, `tsserver`, `claude`. Without the port.
    pub label: String,
    pub kind: Kind,
    /// TCP ports it listens on, lowest first.
    pub ports: Vec<u16>,
    /// All processes in it, the root included.
    pub members: Vec<Member>,
    /// Memory that would come free, in bytes.
    pub memory: u64,
    /// Percent of one core since the last sample.
    pub cpu: f32,
    pub started: Epoch,
    /// Last time it was seen doing something. At start-up: a best guess, or `started`.
    pub active: Epoch,
    pub cwd: Option<PathBuf>,
    /// The folder it runs in has been deleted.
    pub cwd_gone: bool,
    pub parent: Parent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcId {
    pub pid: u32,
    /// Start time in clock ticks since boot (field 22 of /proc/PID/stat). Pids
    /// are reused; this pair is not.
    pub start: u64,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub id: ProcId,
    pub name: String,
    pub cmdline: String,
    pub memory: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// claude, codex, opencode, ...
    Agent,
    /// Serves something: vite, next, uvicorn, anything of ours that listens.
    Server,
    /// Language server.
    Lsp,
    Build,
    Test,
    /// postgres, redis, docker: shared by nature, never called left behind.
    Service,
    Editor,
    /// An interactive shell sitting in a worktree. Not shown, but it counts as "somebody is here".
    Shell,
    Other,
}

/// Who started a unit, if they are still around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parent {
    /// A live agent; its pid.
    Agent(u32),
    /// An editor, a terminal or some other program that is still there.
    Somebody,
    /// The service manager runs it on purpose.
    Service,
    /// Whoever started it is gone.
    Nobody,
}

impl Unit {
    /// `vite :5173`
    pub fn title(&self) -> String {
        match self.ports.first() {
            Some(p) if self.kind != Kind::Agent => format!("{} :{p}", self.label),
            _ => self.label.clone(),
        }
    }

    pub fn has(&self, pid: u32) -> bool {
        self.members.iter().any(|m| m.id.pid == pid)
    }

    pub fn is_somebody(&self) -> bool {
        matches!(self.kind, Kind::Agent | Kind::Editor)
    }

    pub fn is_service(&self) -> bool {
        self.kind == Kind::Service || self.parent == Parent::Service
    }
}

// ------------------------------------------------------------------ judgement

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    CanGo,
    Quiet,
    InProgress,
    Kept,
}

/// Identifies a row across rescans.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    Worktree(PathBuf),
    Unit(ProcId),
    /// The merged branches of a repo.
    Branches(PathBuf),
    /// The build folders of a checkout.
    Builds(PathBuf),
}

/// One row of the list.
#[derive(Clone, Debug)]
pub struct Item {
    pub key: Key,
    pub group: Group,
    pub name: String,
    /// Name of the repo, where it is not already the name.
    pub repo: Option<String>,
    /// Why it is in this group. A few plain words, no full stop.
    pub reason: String,
    /// The reason is about work that exists only here (shown in amber).
    pub careful: bool,
    /// What runs in it, most telling first: agents, servers, then the rest.
    pub running: Vec<ProcId>,
    /// Memory that clearing it brings back.
    pub memory: u64,
    /// Disk that clearing it brings back. None = not measured yet.
    pub disk: Option<u64>,
    pub touched: Epoch,
}

#[derive(Clone, Debug)]
pub struct Policy {
    /// Untouched for this long = quiet. None = never.
    pub quiet_after: Option<u64>,
    /// Build folders of an otherwise kept checkout are only mentioned above this size.
    pub builds_from: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            quiet_after: Some(7 * 86_400),
            builds_from: 500 * 1024 * 1024,
        }
    }
}

// --------------------------------------------------------------------- acting

/// Exactly what is going to happen. Shown, then done.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// What was asked for but is not going to happen.
    pub stays: Vec<Stays>,
}

/// Something that cannot be cleared as things are, and why, in a few plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stays {
    pub key: Key,
    pub name: String,
    pub why: String,
}

/// One thing that is cleared; succeeds or fails as a whole.
#[derive(Clone, Debug)]
pub struct Step {
    pub key: Key,
    pub name: String,
    pub what: What,
    /// Units stopped first. If one refuses to stop, the step fails.
    pub stops: Vec<Stop>,
    /// Who is in there right now, by [`Unit::root`] and [`Unit::label`], agents
    /// first. Worth a warning. Agents and editors are in `stops` too, unless they
    /// only have a lock on it and run elsewhere; a shell is left alone.
    pub somebody: Vec<(ProcId, String)>,
    pub disk: u64,
    pub memory: u64,
    /// What is only here and will be kept for undo, in words: `2 commits, 3 unsaved files`.
    pub keeps: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Stop {
    pub root: ProcId,
    pub title: String,
    pub members: Vec<ProcId>,
}

#[derive(Clone, Debug)]
pub enum What {
    RemoveWorktree {
        worktree: Box<Worktree>,
        repo: Repo,
        /// Also delete the branch.
        branch: Option<String>,
    },
    DeleteBranches {
        repo: Repo,
        /// (name, sha it must still have)
        branches: Vec<(String, String)>,
    },
    DeleteBuilds {
        root: PathBuf,
        dirs: Vec<BuildDir>,
    },
    /// Only the stops.
    Stop,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub key: Key,
    pub name: String,
    pub result: Result<Freed, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Freed {
    pub disk: u64,
    pub memory: u64,
    /// True if undo can bring it back.
    pub undoable: bool,
}

/// What undo brought back, or could not.
#[derive(Clone, Debug, Default)]
pub struct Restored {
    pub names: Vec<String>,
    pub problems: Vec<String>,
}

// -------------------------------------------------------------------- updates

/// Sent by the engine; applied with [`World::apply`] except for the last three,
/// which are for whoever started the action.
#[derive(Clone, Debug)]
pub enum Update {
    /// Everything about one repo, replacing what was known of it.
    Repo(Repo, Vec<Worktree>),
    /// The repo is gone, or has nothing left to say.
    RepoGone(PathBuf),
    /// A complete pass over all repos has ended.
    Looked,
    Disk(PathBuf, Disk),
    Running(Vec<Unit>, Machine),
    /// About to work on this one.
    Clearing(Key),
    Cleared(Outcome),
    /// The plan is finished.
    Done,
    Undone(Result<Restored, String>),
}

/// True if `path` is `folder` or somewhere in it. Both have to be canonical. Then
/// this says the same as [`Path::starts_with`], but on a machine with hundreds of
/// worktrees it is asked a hundred thousand times for each picture, and that one
/// takes the paths apart every time.
pub fn is_in(path: &Path, folder: &Path) -> bool {
    let (path, folder) = (path.as_os_str().as_encoded_bytes(), folder.as_os_str().as_encoded_bytes());
    path.strip_prefix(folder).is_some_and(|rest| matches!(rest.first(), None | Some(b'/')) || folder == b"/")
}

impl World {
    pub fn apply(&mut self, update: &Update) {
        match update {
            Update::Repo(repo, worktrees) => {
                let mut fresh = worktrees.clone();
                for w in &mut fresh {
                    if w.disk.is_none() {
                        w.disk = self.worktree(&w.path).and_then(|old| old.disk.clone());
                    }
                }
                self.worktrees.retain(|w| w.repo != repo.id);
                self.worktrees.append(&mut fresh);
                match self.repos.iter_mut().find(|r| r.id == repo.id) {
                    Some(r) => *r = repo.clone(),
                    None => self.repos.push(repo.clone()),
                }
            }
            Update::RepoGone(id) => {
                self.repos.retain(|r| &r.id != id);
                self.worktrees.retain(|w| &w.repo != id);
            }
            Update::Looked => self.looking = false,
            Update::Disk(path, disk) => {
                if let Some(w) = self.worktrees.iter_mut().find(|w| &w.path == path) {
                    w.disk = Some(disk.clone());
                }
            }
            Update::Running(units, machine) => {
                self.units = units.clone();
                self.machine = *machine;
            }
            Update::Clearing(_) | Update::Cleared(_) | Update::Done | Update::Undone(_) => {}
        }
    }

    pub fn repo(&self, id: &Path) -> Option<&Repo> {
        self.repos.iter().find(|r| r.id == id)
    }

    pub fn worktree(&self, path: &Path) -> Option<&Worktree> {
        self.worktrees.iter().find(|w| w.path == path)
    }

    pub fn unit(&self, id: ProcId) -> Option<&Unit> {
        self.units.iter().find(|u| u.root == id)
    }

    /// The innermost worktree that contains `path`.
    pub fn worktree_at(&self, path: &Path) -> Option<&Worktree> {
        self.worktrees
            .iter()
            .filter(|w| is_in(path, &w.path))
            .max_by_key(|w| w.path.as_os_str().len())
    }

    /// The worktree a unit runs in, by its folder.
    pub fn home_of(&self, unit: &Unit) -> Option<&Worktree> {
        unit.cwd.as_deref().and_then(|c| self.worktree_at(c))
    }
}
