//! World -> rows. Pure: all judgement lives here, and all of it can be tested.

use crate::model::{
    is_in, BuildDir, Epoch, Group, Item, Key, Kind, Landed, Parent, Policy, ProcId, Repo, Unit, World,
    Worktree,
};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// Branches a project keeps. That everything on them is also in the base branch
/// says nothing about whether they are still needed.
const LONG_LIVED: &[&str] = &[
    "main", "master", "trunk", "develop", "development", "dev", "next", "staging", "stable",
    "production", "prod", "release", "gh-pages",
];

/// A language server this big is worth a mention even in a main checkout.
const HEAVY: u64 = 300 << 20;

// ----------------------------------------------------------------------- rows

/// The rows, in display order.
pub fn items(world: &World, policy: &Policy) -> Vec<Item> {
    Look::at(world, policy).rows(false)
}

/// [`items`] and everything they leave out: main checkouts with nothing to say
/// for themselves, and every program as a row of its own. For looking things up.
pub fn everything(world: &World, policy: &Policy) -> Vec<Item> {
    Look::at(world, policy).rows(true)
}

/// A single program as a row, to stop just that one.
pub fn item_of(world: &World, unit: &Unit) -> Item {
    let policy = Policy { quiet_after: None, ..Policy::default() };
    let look = Look::at(world, &policy);
    look.unit_row(unit, look.alone(unit).unwrap_or_else(|| look.in_use(unit)))
}

/// Merged branches that can be deleted: not checked out anywhere, at rest for a
/// day, and not one that the project keeps. Newest first.
pub fn merged_branches(repo: &Repo, now: Epoch) -> Vec<&crate::model::Branch> {
    let mut all: Vec<_> = repo
        .branches
        .iter()
        .filter(|b| matches!(b.landed, Landed::Merged | Landed::Squashed))
        .filter(|b| b.last_commit > 0 && now - b.last_commit >= DAY)
        .filter(|b| !is_long_lived(&b.name))
        .collect();
    all.sort_by(|a, b| (Reverse(a.last_commit), &a.name).cmp(&(Reverse(b.last_commit), &b.name)));
    all
}

/// Why it might be wrong to remove this worktree although nothing would be lost:
/// `claude is in it`, `a shell is open in it`, `postgres runs in it`.
pub fn company(world: &World, worktree: &Worktree) -> Option<String> {
    Look::at(world, &Policy::default()).company(worktree).map(|c| c.who)
}

/// What a worktree is called on its row.
pub fn name(world: &World, worktree: &Worktree) -> String {
    Look::at(world, &Policy::default()).name(worktree)
}

struct Verdict {
    group: Group,
    reason: String,
    careful: bool,
}

/// Somebody or something that uses a worktree.
struct Company {
    who: String,
    is_agent: bool,
    active: Epoch,
}

/// The world, with who runs where already looked up.
struct Look<'a> {
    world: &'a World,
    policy: &'a Policy,
    at: HashMap<&'a Path, Vec<&'a Unit>>,
    /// The worktree cure was started in.
    here: Option<&'a Path>,
}

impl<'a> Look<'a> {
    fn at(world: &'a World, policy: &'a Policy) -> Self {
        let mut at: HashMap<&Path, Vec<&Unit>> = HashMap::new();
        for unit in &world.units {
            if let Some(home) = home(world, unit) {
                at.entry(&home.path).or_default().push(unit);
            }
        }
        for units in at.values_mut() {
            units.sort_by_key(|u| (telling(u.kind), u.title(), u.root));
        }
        let here = world.worktree_at(&world.here).map(|w| w.path.as_path());
        Look { world, policy, at, here }
    }

    fn rows(&self, all: bool) -> Vec<Item> {
        let mut rows = Vec::new();
        for w in &self.world.worktrees {
            if self.is_checkout(w) {
                rows.extend(self.checkout_rows(w, all));
            } else {
                rows.push(self.worktree_row(w));
            }
        }
        for repo in &self.world.repos {
            rows.extend(self.branches_row(repo));
        }

        // A program is not repeated below a row that says the same or more.
        let homes: HashMap<PathBuf, Group> = rows
            .iter()
            .filter_map(|r| match &r.key {
                Key::Worktree(path) => Some((path.clone(), r.group)),
                _ => None,
            })
            .collect();
        for unit in self.world.units.iter().filter(|u| u.kind != Kind::Shell) {
            let home = home(self.world, unit);
            let around = home.and_then(|w| homes.get(&w.path)).copied();
            // A pin covers what runs in there: the demo needs its server.
            let pinned = home.is_some_and(|w| w.pin().is_some());
            let own = self
                .alone(unit)
                .filter(|v| !pinned && around.is_none_or(|group| v.group < group));
            match own {
                Some(verdict) => rows.push(self.unit_row(unit, verdict)),
                None if all => {
                    let mut verdict = self.in_use(unit);
                    if let (Some(Group::CanGo), Some(w)) = (around, home) {
                        verdict.group = Group::CanGo;
                        verdict.reason = format!("goes with {}", self.name(w));
                    }
                    rows.push(self.unit_row(unit, verdict));
                }
                None => {}
            }
        }
        self.sort(&mut rows);
        rows
    }

    // ------------------------------------------------------------- worktrees

    fn worktree_row(&self, w: &Worktree) -> Item {
        let company = self.company(w);
        let last = w.touched.max(company.as_ref().map_or(0, |c| c.active));
        let verdict = self.judge(w, company, last);
        let running = self.running_in(w);
        Item {
            key: Key::Worktree(w.path.clone()),
            group: verdict.group,
            name: self.name(w),
            repo: self.repo_name(&w.repo),
            reason: verdict.reason,
            careful: verdict.careful,
            memory: running.iter().map(|u| u.memory).sum(),
            running: running.iter().map(|u| u.root).collect(),
            disk: if w.exists { w.disk.as_ref().map(|d| d.total) } else { Some(0) },
            touched: last,
        }
    }

    /// The heart of cure. Everything that could be lost, and every doubt, is
    /// checked before the last line, which is the only way into "Can go".
    fn judge(&self, w: &Worktree, company: Option<Company>, last: Epoch) -> Verdict {
        let still = if self.is_quiet(last) { Group::Quiet } else { Group::InProgress };
        let not_yet = |reason: String, careful: bool| Verdict { group: still, reason, careful };

        if !w.exists {
            return self.judge_missing(w, company, still);
        }
        let work = work(w);
        if let Some(why) = w.pin() {
            // That it is pinned, its group says already.
            let done = finished(&w.landed).unwrap_or("pinned");
            let reason = if why.trim().is_empty() { work.clone().unwrap_or(done.into()) } else { first_line(why) };
            return Verdict { group: Group::Kept, reason, careful: work.is_some() };
        }
        if let Some(work) = work {
            return not_yet(work, true);
        }
        if w.landed == Landed::Unborn {
            return not_yet("no commits yet".into(), false);
        }
        let Some(done) = finished(&w.landed) else {
            let branch = w.branch.as_deref().unwrap_or("the base branch");
            return not_yet(format!("has {branch} checked out"), false);
        };
        if let Some(branch) = w.branch.as_deref().filter(|b| is_long_lived(b)) {
            return not_yet(format!("has {branch} checked out"), false);
        }
        let unused = w.landed == Landed::Nothing;
        if let Some(c) = company {
            return not_yet(
                match still {
                    // An agent that has only been reading so far.
                    Group::InProgress if unused && c.is_agent => "nothing in it yet".into(),
                    Group::Quiet if c.is_agent => {
                        format!("{done}, but {}", c.who.replacen(" is in", " is still in", 1))
                    }
                    _ => format!("{done}, but {}", c.who),
                },
                false,
            );
        }
        if unused && self.world.now - w.touched < HOUR {
            return not_yet("just created".into(), false);
        }
        if let Some(inner) = self.inside(w) {
            return not_yet(format!("{done}, but {inner} is inside it"), false);
        }
        if let Some([repo, more @ ..]) = w.disk.as_ref().map(|d| d.repos.as_slice()) {
            let more = if more.is_empty() { String::new() } else { format!(" and {} more", more.len()) };
            return not_yet(format!("{done}, but has another repo inside: {repo}{more}"), false);
        }
        Verdict { group: Group::CanGo, reason: done.into(), careful: false }
    }

    /// Only git's record is left. Its commits stay with the branch, so they are
    /// in danger only if there is no branch.
    fn judge_missing(&self, w: &Worktree, company: Option<Company>, still: Group) -> Verdict {
        let loose = !w.landed.is_safe() && w.branch.is_none();
        let gone = "folder is gone";
        let (group, reason) = if let Some(why) = w.pin() {
            // Pinning is how git is told that a folder is on a disk that comes and goes.
            let why = first_line(why);
            (Group::Kept, if why.is_empty() { format!("pinned, {gone}") } else { format!("{why}, {gone}") })
        } else if let Some(c) = company {
            (still, format!("{gone}, but {}", c.who))
        } else if loose {
            let what = match w.landed {
                Landed::Open { ahead: 1 } => "1 commit is only here".into(),
                Landed::Open { ahead } => format!("{ahead} commits are only here"),
                _ => "its commits could not be checked".into(),
            };
            (still, format!("{gone}, but {what}"))
        } else {
            (Group::CanGo, gone.into())
        };
        Verdict { group, reason, careful: loose }
    }

    /// Who is in it, most telling first. A dev server that was simply left on is
    /// not company.
    fn company(&self, w: &Worktree) -> Option<Company> {
        let now = self.world.now;
        if self.here == Some(&w.path) {
            return Some(Company { who: "you are here".into(), is_agent: false, active: now });
        }
        if let Some(pid) = w.locked_by() {
            let holds = |u: &&Unit| u.members.iter().any(|m| m.id.pid == pid);
            if let Some(agent) = self.world.units.iter().find(holds) {
                let who = format!("{} is in it", agent.label);
                return Some(Company { who, is_agent: true, active: agent.active });
            }
            // We do not see everything, for example what runs in a container.
            if now - w.touched < HOUR {
                let who = "an agent has locked it".into();
                return Some(Company { who, is_agent: true, active: w.touched });
            }
        }
        let rank = |u: &Unit| match u.kind {
            Kind::Agent => 0,
            Kind::Editor => 1,
            Kind::Shell => 3,
            Kind::Service => 4,
            _ => 2,
        };
        let users = || self.units_in(w).iter().copied().filter(|u| self.is_used(u));
        let unit = users().min_by_key(|u| (rank(u), Reverse(u.active)))?;
        let who = match unit.kind {
            Kind::Agent => format!("{} is in it", unit.label),
            Kind::Editor => format!("{} has it open", unit.label),
            Kind::Lsp if unit.parent == Parent::Somebody => "an editor has it open".into(),
            Kind::Shell => "a shell is open in it".into(),
            Kind::Service => format!("{} runs in it", unit.label),
            _ => format!("{} is in use", unit.title()),
        };
        let active = users().map(|u| u.active).max().unwrap_or(0);
        Some(Company { who, is_agent: unit.kind == Kind::Agent, active })
    }

    /// Whether removing the folder under this program would disturb somebody.
    fn is_used(&self, u: &Unit) -> bool {
        let lately = self.world.now - u.active < HOUR;
        match u.kind {
            Kind::Agent | Kind::Editor | Kind::Shell | Kind::Service => true,
            _ if u.parent == Parent::Service => true,
            Kind::Lsp if u.parent == Parent::Somebody => true,
            // Without an owner these two only wait for requests that do not come.
            Kind::Lsp | Kind::Server => lately && u.parent != Parent::Nobody,
            Kind::Build | Kind::Test | Kind::Other => lately,
        }
    }

    /// A checkout that would be deleted together with the folder it is in.
    fn inside(&self, w: &Worktree) -> Option<String> {
        self.world
            .worktrees
            .iter()
            .find(|o| o.exists && o.path != w.path && is_in(&o.path, &w.path))
            .map(|o| self.name(o))
    }

    // -------------------------------------------------------- main checkouts

    /// The checkout a repo lives in. With a bare repo, that is the worktree that
    /// has the base branch.
    fn is_checkout(&self, w: &Worktree) -> bool {
        w.is_main
            || (w.landed == Landed::Base
                && w.exists
                && w.pin().is_none()
                && work(w).is_none()
                && self.world.repo(&w.repo).is_some_and(|r| r.bare))
    }

    fn checkout_rows(&self, w: &Worktree, all: bool) -> Vec<Item> {
        let mut rows = Vec::new();
        let name = self.name(w);
        let repo = self.repo_name(&w.repo).filter(|r| *r != name);
        let running = self.running_in(w);
        let builds = w.disk.as_ref().map_or(0, |d| d.builds_total());

        let old = self.old_builds(w);
        if let Some(disk) = w.disk.as_ref().filter(|_| old.is_some()) {
            let dirs = &disk.builds;
            let used = if dirs.iter().all(is_dependencies) { "used" } else { "built" };
            let touched = old.unwrap_or(0);
            rows.push(Item {
                key: Key::Builds(w.path.clone()),
                group: Group::Quiet,
                name: match dirs.len() {
                    1 => dirs[0].name.clone(),
                    n => format!("{} and {} more", dirs[0].name, n - 1),
                },
                repo: Some(name.clone()),
                reason: format!("not {used} in {}", span(self.world.now - touched)),
                careful: false,
                running: Vec::new(),
                memory: 0,
                disk: Some(builds),
                touched,
            });
        }

        let worth_it = running.iter().any(|u| {
            self.alone(u).is_none()
                && (matches!(u.kind, Kind::Agent | Kind::Server)
                    || (u.kind == Kind::Lsp && u.memory >= HEAVY))
        });
        if all || worth_it || (old.is_none() && builds >= self.policy.builds_from) {
            let last = running.iter().filter(|u| u.is_somebody()).map(|u| u.active).max();
            rows.push(Item {
                key: Key::Worktree(w.path.clone()),
                group: Group::Kept,
                name,
                repo,
                reason: "main checkout".into(),
                careful: false,
                memory: running.iter().map(|u| u.memory).sum(),
                running: running.iter().map(|u| u.root).collect(),
                // Its files are never removed, only what can be built again. And
                // that only once, if it has a row of its own.
                disk: w.disk.as_ref().map(|_| if old.is_none() { builds } else { 0 }),
                touched: w.touched.max(last.unwrap_or(0)),
            });
        }
        rows
    }

    /// When the build folders of a checkout were last built, if that is long ago
    /// and they are worth a row. All or none, because they are deleted together.
    fn old_builds(&self, w: &Worktree) -> Option<Epoch> {
        let builds = &w.disk.as_ref()?.builds;
        let last = builds.iter().map(|b| b.touched).max()?;
        let sure = builds.iter().all(|b| b.touched > 0);
        if !sure || !self.is_quiet(last) {
            return None;
        }
        if builds.iter().map(|b| b.bytes).sum::<u64>() < self.policy.builds_from {
            return None;
        }
        // Dependencies are installed once and used every day: their age says
        // nothing while somebody works on the project.
        let dependencies = builds.iter().any(is_dependencies);
        if dependencies && !self.is_quiet(w.touched) {
            return None;
        }
        let needs_them = |u: &&Unit| match u.kind {
            Kind::Shell => false,
            Kind::Agent | Kind::Editor | Kind::Lsp => dependencies,
            // Might be running from there.
            Kind::Server | Kind::Build | Kind::Test | Kind::Service | Kind::Other => true,
        };
        if self.units_in(w).iter().any(needs_them) {
            return None;
        }
        Some(last)
    }

    fn branches_row(&self, repo: &Repo) -> Option<Item> {
        let branches = merged_branches(repo, self.world.now);
        let newest = branches.first()?;
        // A few of many names tell nothing; they are all there once it is opened.
        let done = if branches.iter().all(|b| b.landed == Landed::Squashed) { "squash-merged" } else { "merged" };
        let reason = if branches.len() == 1 { format!("{}, {done}", newest.name) } else { done.into() };
        Some(Item {
            key: Key::Branches(repo.id.clone()),
            group: Group::CanGo,
            name: count(branches.len(), "branch", "branches"),
            repo: self.repo_name(&repo.id),
            reason,
            careful: false,
            running: Vec::new(),
            memory: 0,
            disk: Some(0),
            touched: newest.last_commit,
        })
    }

    // -------------------------------------------------------------- programs

    fn unit_row(&self, u: &Unit, verdict: Verdict) -> Item {
        Item {
            key: Key::Unit(u.root),
            group: verdict.group,
            name: u.title(),
            // In a main checkout, the reason names the repo already.
            repo: home(self.world, u).filter(|w| !w.is_main).and_then(|w| self.repo_name(&w.repo)),
            reason: verdict.reason,
            careful: false,
            running: vec![u.root],
            memory: u.memory,
            disk: Some(0),
            touched: u.active,
        }
    }

    /// What can be said against a program, wherever it runs. None if nothing.
    fn alone(&self, u: &Unit) -> Option<Verdict> {
        let idle = self.world.now - u.active;
        let orphan = u.parent == Parent::Nobody;
        let verdict = |group, reason| Some(Verdict { group, reason, careful: false });
        let gone = || String::from("its folder is gone");
        match u.kind {
            Kind::Shell | Kind::Editor | Kind::Service => None,
            _ if u.parent == Parent::Service => None,
            // It holds a conversation, and that may be the only copy.
            Kind::Agent if self.is_quiet(u.active) => {
                verdict(Group::Quiet, if u.cwd_gone { gone() } else { format!("idle in {}", self.place(u)) })
            }
            Kind::Agent => u.cwd_gone.then(|| Verdict {
                group: Group::InProgress,
                reason: gone(),
                careful: false,
            }),
            // Some programs clean up their own folder and carry on.
            Kind::Other if u.cwd_gone && !orphan => None,
            // A test that is about to end the server it tried out.
            _ if u.cwd_gone && !orphan && self.world.now - u.started < 60 => None,
            _ if u.cwd_gone => verdict(Group::CanGo, gone()),
            Kind::Server | Kind::Lsp | Kind::Build | Kind::Test | Kind::Other => {
                let patience = match u.kind {
                    Kind::Lsp => 1,
                    Kind::Build | Kind::Test => 2,
                    Kind::Server => 6,
                    _ => 24,
                };
                if !orphan || idle < patience * HOUR {
                    return None;
                }
                let place = self.place(u);
                verdict(
                    Group::Quiet,
                    if place.is_empty() { "left running".into() } else { format!("left running in {place}") },
                )
            }
        }
    }

    fn in_use(&self, u: &Unit) -> Verdict {
        let place = self.place(u);
        let reason = if place.is_empty() { "running".into() } else { format!("running in {place}") };
        Verdict { group: Group::InProgress, reason, careful: false }
    }

    /// Where a program runs, for the end of a sentence.
    fn place(&self, u: &Unit) -> String {
        match (home(self.world, u), &u.cwd) {
            (Some(w), _) => self.name(w),
            (None, Some(cwd)) => tilde(cwd),
            (None, None) => String::new(),
        }
    }

    // --------------------------------------------------------------- helpers

    fn units_in(&self, w: &Worktree) -> &[&'a Unit] {
        self.at.get(w.path.as_path()).map_or(&[], |units| units.as_slice())
    }

    fn running_in(&self, w: &Worktree) -> Vec<&'a Unit> {
        self.units_in(w).iter().copied().filter(|u| u.kind != Kind::Shell).collect()
    }

    fn is_quiet(&self, last: Epoch) -> bool {
        last > 0 && self.policy.quiet_after.is_some_and(|after| self.world.now - last >= after as i64)
    }

    /// The folder name, unless that says nothing: some agents put the checkouts
    /// of `shop` in `a1f3/shop`, `b207/shop` and so on.
    fn name(&self, w: &Worktree) -> String {
        if w.is_main {
            return self.repo_name(&w.repo).unwrap_or_else(|| w.name.clone());
        }
        let repo = self.world.repo(&w.repo).map_or("", |r| &r.name);
        let is_twin = |name: &str| {
            self.world.worktrees.iter().any(|o| {
                o.repo == w.repo && !o.is_main && o.name == name && o.path != w.path
            })
        };
        // `shop-checkout` next to `shop`: the repo is named on the row already.
        let own = w.name.strip_prefix(repo).and_then(|rest| rest.strip_prefix(['-', '_', '.']));
        if let Some(own) = own.filter(|n| n.starts_with(char::is_alphabetic) && !is_twin(n)) {
            return own.into();
        }
        if w.name != repo && !is_twin(&w.name) {
            return w.name.clone();
        }
        match (&w.branch, w.path.parent().and_then(Path::file_name)) {
            (Some(branch), _) => branch.rsplit('/').next().unwrap_or(branch).into(),
            (None, Some(folder)) => format!("{}/{}", folder.to_string_lossy(), w.name),
            _ => w.name.clone(),
        }
    }

    /// `api`, or `work/api` if there are two of them.
    fn repo_name(&self, id: &Path) -> Option<String> {
        let repo = self.world.repo(id)?;
        let twin = self.world.repos.iter().any(|r| r.name == repo.name && r.id != repo.id);
        let folder = repo.main.parent().and_then(Path::file_name).filter(|_| twin);
        Some(match folder {
            Some(folder) => format!("{}/{}", folder.to_string_lossy(), repo.name),
            None => repo.name.clone(),
        })
    }

    /// Rows must not swap places under the cursor because a server grew by a
    /// megabyte or an agent wrote a line. So size and time only decide in coarse
    /// steps, and names do the rest. Sizes come in one after another at the
    /// start; until the last one is there, "Can go" is ordered by name alone.
    fn sort(&self, rows: &mut [Item]) {
        let measured = rows.iter().all(|r| r.group != Group::CanGo || r.disk.is_some());
        let rank = |r: &Item| -> i64 {
            let age = self.world.now - r.touched;
            match r.group {
                Group::CanGo if measured => -size_step(r.disk.unwrap_or(0) + r.memory),
                Group::CanGo | Group::Kept => 0,
                Group::Quiet if r.touched == 0 => i64::MAX,
                Group::Quiet => r.touched,
                Group::InProgress if r.touched == 0 => i64::MAX,
                Group::InProgress if age < HOUR => 0,
                Group::InProgress if age < 6 * HOUR => 1,
                Group::InProgress => 2 + age / DAY,
            }
        };
        rows.sort_by_cached_key(|r| (r.group, rank(r), r.name.to_lowercase(), r.key.clone()));
    }
}

/// The worktree a program is in. A deleted folder below a main checkout was most
/// likely a worktree of its own, so its programs do not count as the checkout's.
pub fn home<'a>(world: &'a World, unit: &Unit) -> Option<&'a Worktree> {
    world.home_of(unit).filter(|w| !(unit.cwd_gone && w.is_main))
}

/// `in the middle of a rebase`, from [`Worktree::midway`].
pub fn in_the_middle(of: &str) -> String {
    match of {
        "am" => "in the middle of applying patches".into(),
        other => format!("in the middle of a {other}"),
    }
}

/// How the work of a branch has ended. None if it has not.
fn finished(landed: &Landed) -> Option<&'static str> {
    match landed {
        Landed::Merged => Some("merged"),
        Landed::Squashed => Some("squash-merged"),
        Landed::Nothing => Some("never used"),
        _ => None,
    }
}

/// What exists only in this worktree, or a doubt about that. None if it is clean.
fn work(w: &Worktree) -> Option<String> {
    if let Some(trouble) = &w.trouble {
        return Some(format!("could not read it: {}", first_line(trouble)));
    }
    if let Some(midway) = &w.midway {
        return Some(in_the_middle(midway));
    }
    let mut parts = Vec::new();
    match w.landed {
        Landed::Open { ahead } => parts.push(count(ahead, "commit", "commits")),
        Landed::Unknown => parts.push("could not check its commits".into()),
        _ => {}
    }
    if !w.changes.is_empty() {
        parts.push(count(w.changes.len(), "unsaved file", "unsaved files"));
    }
    let local = w.local_files.iter().map(|p| match p.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => p.display().to_string(),
    });
    let local: Vec<String> = local.collect();
    match local.as_slice() {
        [] => {}
        [one] => parts.push(one.clone()),
        [one, two] => parts.push(format!("{one} and {two}")),
        [one, rest @ ..] => parts.push(format!("{one} and {} more", rest.len())),
    }
    if parts.is_empty() {
        return None;
    }
    let only_local = parts.len() == 1 && !local.is_empty();
    let what = match (only_local, local.len()) {
        (true, 1) => format!("{} is only here", parts[0]),
        (true, _) => format!("{} are only here", parts[0]),
        _ => parts.join(", "),
    };
    Some(match w.landed {
        Landed::Merged => format!("merged, but {what}"),
        Landed::Squashed => format!("squash-merged, but {what}"),
        _ => what,
    })
}

/// A branch that a project keeps although it is merged now and then.
pub fn is_long_lived(branch: &str) -> bool {
    LONG_LIVED.contains(&branch) || branch.starts_with("release/") || branch.starts_with("release-")
}

/// Installed, not built.
fn is_dependencies(dir: &BuildDir) -> bool {
    let name = dir.name.rsplit('/').next().unwrap_or(&dir.name);
    matches!(name, "node_modules" | ".venv" | "venv" | "vendor" | "Pods" | ".pnpm-store")
}

/// Who a person would want to hear about first.
fn telling(kind: Kind) -> u8 {
    match kind {
        Kind::Agent => 0,
        Kind::Server => 1,
        Kind::Service => 2,
        Kind::Build | Kind::Test => 3,
        Kind::Other => 4,
        Kind::Editor => 5,
        Kind::Lsp => 6,
        Kind::Shell => 7,
    }
}

/// Up to 64 MB, 256 MB, 1 GB, 4 GB, ...
fn size_step(bytes: u64) -> i64 {
    match bytes >> 26 {
        0 => 0,
        n => 1 + i64::from(n.ilog2() / 2),
    }
}

// ------------------------------------------------------------------ programs

/// A line of the Running view.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: ProcId,
    /// "Left behind" if true, else "In use".
    pub left: bool,
    pub title: String,
    /// Where it runs: a worktree, a repo or a folder.
    pub place: String,
    /// `goes with its worktree`, `left running`, `idle 2h`. Often empty.
    pub remark: String,
    pub memory: u64,
    pub since: Epoch,
}

/// Every program, those left behind first, each group heaviest first. `items`
/// must come from [`items`] with the same world.
pub fn running(world: &World, items: &[Item]) -> Vec<Row> {
    let policy = Policy { quiet_after: None, ..Policy::default() };
    let look = Look::at(world, &policy);
    let groups: HashMap<&Key, Group> = items.iter().map(|i| (&i.key, i.group)).collect();
    let mut rows: Vec<Row> = world
        .units
        .iter()
        .filter(|u| u.kind != Kind::Shell)
        .map(|u| {
            let home = home(world, u);
            let around = home.and_then(|w| groups.get(&Key::Worktree(w.path.clone())));
            let own = groups.get(&Key::Unit(u.root)).filter(|g| **g != Group::InProgress);
            let pinned = home.is_some_and(|w| w.pin().is_some());
            let goes = around == Some(&Group::CanGo);
            let alone = !pinned && u.kind != Kind::Agent && look.alone(u).is_some();
            let left = goes || own.is_some() || alone;
            let idle = world.now - u.active;
            let remark = if goes {
                "goes with its worktree".into()
            } else if u.cwd_gone {
                "its folder is gone".into()
            } else if left && u.kind != Kind::Agent {
                "left running".into()
            } else if u.kind == Kind::Service {
                "a service".into()
            } else {
                let from = match u.parent {
                    Parent::Agent(pid) if u.kind != Kind::Agent => world.units.iter().find(|a| {
                        a.kind == Kind::Agent && a.members.iter().any(|m| m.id.pid == pid)
                    }),
                    _ => None,
                };
                let from = from.map(|agent| format!("started by {}", agent.label));
                let idle = (idle >= 600).then(|| format!("idle {}", ago(idle)));
                from.into_iter().chain(idle).collect::<Vec<_>>().join(", ")
            };
            let place = match (home, &u.cwd) {
                (Some(w), _) => look.name(w),
                // The name of the worktree that was there.
                (None, Some(cwd)) if u.cwd_gone => {
                    cwd.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
                }
                (None, Some(cwd)) => tilde(cwd),
                (None, None) => String::new(),
            };
            Row {
                id: u.root,
                left,
                title: u.title(),
                place,
                remark,
                memory: u.memory,
                since: u.started,
            }
        })
        .collect();
    // Heaviest first, but not to the megabyte: see `Look::sort`.
    let weight = |bytes: u64| ((bytes >> 20) as f64 + 1.0).log(1.5) as u32;
    rows.sort_by_cached_key(|r| (!r.left, Reverse(weight(r.memory)), r.title.clone(), r.id));
    rows
}

// ------------------------------------------------------------------ the heart

/// The line next to the heart.
pub fn sentence(world: &World, items: &[Item]) -> String {
    if world.looking {
        return "Looking around…".into();
    }
    let go: Vec<&Item> = items.iter().filter(|i| i.group == Group::CanGo).collect();
    if !go.is_empty() {
        let disk: u64 = go.iter().filter_map(|i| i.disk).sum();
        let memory: u64 = go.iter().map(|i| i.memory).sum();
        let least = if go.iter().any(|i| i.disk.is_none()) { "at least " } else { "" };
        let back = match amount(disk, memory) {
            Some(back) => format!(" You'd get back {least}{back}."),
            None => String::new(),
        };
        return format!("{} can go.{back}", count(go.len(), "thing", "things"));
    }
    match items.iter().filter(|i| i.group == Group::Quiet).count() {
        0 if world.repos.is_empty() && items.is_empty() => {
            "No repositories found. Start cure in one, or give it a folder.".into()
        }
        // By the day, so that it is not a different one at every redraw.
        0 => ["Nothing left behind.", "All tidy here.", "Nothing to clear today."]
            [world.now.div_euclid(DAY).rem_euclid(3) as usize]
            .into(),
        1 => "Nothing to sweep. 1 thing has gone quiet.".into(),
        n => format!("Nothing to sweep. {n} things have gone quiet."),
    }
}

/// 0.0 = a lot was left behind, 1.0 = nothing can go. Fills the heart.
///
/// Each thing takes the same share of what is left, so that every single one
/// cleared shows, and the last ones the most.
pub fn wellness(items: &[Item]) -> f32 {
    let left = items.iter().filter(|i| i.group == Group::CanGo).count();
    0.87f32.powi(left as i32)
}

// -------------------------------------------------------------------- numbers

/// `460 MB of disk and 1.0 GB of memory`. None if it is not worth a word.
pub fn amount(disk: u64, memory: u64) -> Option<String> {
    let parts: Vec<String> = [(disk, "disk"), (memory, "memory")]
        .into_iter()
        .filter(|(n, _)| *n >= 1 << 20)
        .map(|(n, of)| format!("{} of {of}", bytes(n)))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// `460 MB`, `1.2 GB`, `38 KB`, and `0` for nothing. At most 7 wide.
pub fn bytes(n: u64) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut value = n as f64 / 1024.0;
    let mut unit = "KB";
    for bigger in ["MB", "GB", "TB"] {
        // 1000, not 1024: nobody reads `1019 MB` as less than a gigabyte.
        if value < 999.5 {
            break;
        }
        value /= 1024.0;
        unit = bigger;
    }
    if matches!(unit, "GB" | "TB") && value < 99.95 {
        format!("{value:.1} {unit}")
    } else {
        format!("{:.0} {unit}", value.max(1.0))
    }
}

/// `now`, `12m`, `3h`, `8d`, `5w`
pub fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => "now".into(),
        60..HOUR => format!("{}m", seconds / 60),
        HOUR..DAY => format!("{}h", seconds / HOUR),
        _ => match seconds / DAY {
            days @ ..14 => format!("{days}d"),
            days @ ..365 => format!("{}w", days / 7),
            days => format!("{}y", days / 365),
        },
    }
}

/// `9 days`, `3 weeks`, for the middle of a sentence.
fn span(seconds: i64) -> String {
    match (seconds / DAY).max(0) as usize {
        0 => count((seconds / HOUR).max(1) as usize, "hour", "hours"),
        days @ ..14 => count(days, "day", "days"),
        days @ ..60 => count(days / 7, "week", "weeks"),
        days @ ..730 => count(days / 30, "month", "months"),
        days => count(days / 365, "year", "years"),
    }
}

/// `1 commit`, `3 commits`
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `scratch is`, but `14 branches are`.
pub fn is_or_are(name: &str) -> String {
    format!("{name} {}", if name.ends_with(" branches") { "are" } else { "is" })
}

/// `~/code/shop`
pub fn tilde(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    match home.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn first_line(text: &str) -> String {
    text.trim().lines().next().unwrap_or("").trim_end_matches('.').into()
}

#[cfg(test)]
pub mod tests;
