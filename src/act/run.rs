//! Carries out a plan, step by step, checking each thing again first.
//!
//! The order within a step is what makes it safe: look again, keep a copy,
//! stop the programs, look once more, and only then remove. Up to the last of
//! these a step can fail and nothing is lost.

use super::folder;
use super::git::{self, Git};
use super::undo::{self, Keeping};
use crate::model::{BuildDir, Freed, Outcome, Plan, ProcId, Repo, Step, Stop, Update, What, Worktree};
use crate::triage::count;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a program may take to end by itself.
const PATIENCE: Duration = Duration::from_secs(5);

/// Sends `Clearing` and `Cleared` for each step, then `Done`. Blocking.
pub fn run(plan: &Plan, send: &mut dyn FnMut(Update)) {
    let world = Around {
        inspect: &|repo, path| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            crate::scan::git::inspect_worktree(repo, path, now.as_secs() as i64)
        },
        somebody: &crate::scan::procs::somebody_in,
        stop: &|what| super::stop::stop(what, PATIENCE),
        undo: undo::state_dir(),
    };
    run_in(&world, plan, send);
}

/// What a run needs from the other parts of cure. Tests bring their own.
pub(super) struct Around<'a> {
    /// Read a worktree again.
    pub inspect: &'a dyn Fn(&Repo, &Path) -> Option<Worktree>,
    /// The name of an agent, an editor or a shell in a folder, leaving out these
    /// units.
    pub somebody: &'a dyn Fn(&Path, &[ProcId]) -> Option<String>,
    pub stop: &'a dyn Fn(&Stop) -> Result<(), String>,
    /// Where copies are kept.
    pub undo: Result<PathBuf, String>,
}

pub(super) fn run_in(around: &Around, plan: &Plan, send: &mut dyn FnMut(Update)) {
    let mut run = Run { around, keeping: None };
    for step in &plan.steps {
        send(Update::Clearing(step.key.clone()));
        let result = run.step(step);
        send(Update::Cleared(Outcome { key: step.key.clone(), name: step.name.clone(), result }));
    }
    drop(run);
    send(Update::Done);
}

/// `git worktree lock` / `unlock`.
pub fn pin(repo_main: &Path, worktree: &Path, on: bool) -> Result<(), String> {
    let word = if on { "lock" } else { "unlock" };
    let done = Git::at(repo_main).args(["worktree", word]).arg(worktree).run();
    match done {
        // It may be as wanted already.
        Err(e) if e.contains("already locked") || e.contains("is not locked") => Ok(()),
        other => other.map(drop),
    }
}

struct Run<'a> {
    around: &'a Around<'a>,
    /// Begins with the first step that has something to keep.
    keeping: Option<Keeping>,
}

impl Run<'_> {
    fn step(&mut self, step: &Step) -> Result<Freed, String> {
        let freed = Freed { disk: step.disk, memory: step.memory, undoable: false };
        match &step.what {
            What::Stop => self.stop_all(step).map(|()| freed),
            What::DeleteBuilds { root, dirs } => self.delete_builds(step, root, dirs),
            What::DeleteBranches { repo, branches } => {
                self.delete_branches(step, repo, branches)?;
                Ok(Freed { undoable: true, ..freed })
            }
            What::RemoveWorktree { worktree, repo, branch } => {
                let trash = Removal { step, known: worktree, repo, branch: branch.as_deref() }.run(self)?;
                if let Some(trash) = trash {
                    folder::delete(&trash).map_err(|e| {
                        format!("the rest of it is in {} and could not be deleted: {e}", trash.display())
                    })?;
                }
                Ok(Freed { undoable: true, ..freed })
            }
        }
    }

    fn stop_all(&self, step: &Step) -> Result<(), String> {
        step.stops.iter().try_for_each(|s| (self.around.stop)(s))
    }

    fn keeping(&mut self) -> Result<&mut Keeping, String> {
        if self.keeping.is_none() {
            self.keeping = Some(Keeping::begin_in(self.around.undo.as_ref().map_err(String::clone)?)?);
        }
        Ok(self.keeping.as_mut().expect("just made"))
    }

    fn delete_branches(&mut self, step: &Step, repo: &Repo, branches: &[(String, String)]) -> Result<(), String> {
        for (name, sha) in branches {
            check_branch(repo, name, sha, None)?;
        }
        self.keeping()?.branches(repo, branches)?;
        let done = self.stop_all(step).and_then(|()| git::delete_branches(&repo.id, branches));
        match done {
            Ok(()) => self.keeping()?.removed_last(),
            Err(_) => self.keeping()?.forget_last(),
        }
        done
    }

    fn delete_builds(&self, step: &Step, root: &Path, dirs: &[BuildDir]) -> Result<Freed, String> {
        let check = || -> Result<Vec<&BuildDir>, String> {
            let mut there = Vec::new();
            for dir in dirs {
                if self.check_build(root, dir)? {
                    there.push(dir);
                }
            }
            Ok(there)
        };
        check()?;
        self.stop_all(step)?;
        let there = check()?;
        for dir in &there {
            folder::delete(&dir.path).map_err(|e| format!("{} could not be deleted: {e}", dir.name))?;
        }
        let disk = there.iter().map(|d| d.bytes).sum();
        Ok(Freed { disk, memory: step.memory, undoable: false })
    }

    /// Is this still a build folder that can go? False if it is gone already.
    fn check_build(&self, root: &Path, dir: &BuildDir) -> Result<bool, String> {
        let name = &dir.name;
        match fs::symlink_metadata(&dir.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("{name} cannot be read: {e}")),
            Ok(about) if !about.is_dir() => return Err(format!("{name} is not a folder any more")),
            Ok(_) => {}
        }
        // No link on the way there, and no way out.
        let real = |p: &Path| fs::canonicalize(p).is_ok_and(|r| r == p);
        if dir.path == root || !dir.path.starts_with(root) || !real(root) || !real(&dir.path) {
            return Err(format!("{name} is not inside the checkout"));
        }
        let git = |args: &[&str]| Git::at(root).args(args).arg(&dir.path);
        if !git(&["ls-files", "-z", "--"]).run()?.is_empty() {
            return Err(format!("git keeps track of files in {name}"));
        }
        // Relative to where we ask.
        let repo = root.join(Git::at(root).args(["rev-parse", "--git-common-dir"]).path()?);
        let linked = git::linked(&repo).map_err(|e| format!("{}: {e}", repo.display()))?;
        let inside = linked.iter().any(|l| l.path.starts_with(&dir.path));
        if inside || repo.starts_with(&dir.path) {
            return Err(format!("there is a worktree in {name}"));
        }
        if dir.path.join(".git").exists() || !folder::nested_git(&dir.path)?.is_empty() {
            return Err(format!("there is a git repository in {name}"));
        }
        if let Some(who) = (self.around.somebody)(&dir.path, &[]) {
            return Err(format!("{who} is in {name}"));
        }
        match folder::obstacle(&dir.path) {
            Some(why) => Err(why),
            None => Ok(true),
        }
    }
}

/// A branch that is about to be deleted: still where it was, and nobody on it.
/// `except` is the worktree that goes with it.
fn check_branch(repo: &Repo, name: &str, sha: &str, except: Option<&Path>) -> Result<(), String> {
    if name == repo.base {
        return Err(format!("{name} is what everything is merged into"));
    }
    match git::sha(&repo.id, &git::full(name)) {
        None => return Err(format!("the branch {name} is gone since you looked")),
        Some(now) if now != sha => {
            return Err(format!("the branch {name} has moved since you looked"));
        }
        Some(_) => {}
    }
    match git::users_of(&repo.id, name)?.iter().find(|u| except != Some(u.as_path())) {
        Some(user) => Err(format!("the branch {name} is in use in {}", user.display())),
        None => Ok(()),
    }
}

/// Removing one worktree.
struct Removal<'a> {
    step: &'a Step,
    /// What was known when the plan was made.
    known: &'a Worktree,
    repo: &'a Repo,
    /// Goes with it.
    branch: Option<&'a str>,
}

impl Removal<'_> {
    /// Returns where the folder is now, for deleting. On an error everything is
    /// as it was, except for programs that have been stopped.
    fn run(&self, run: &mut Run) -> Result<Option<PathBuf>, String> {
        let around = run.around;
        // It need not exist yet.
        let undo = around.undo.as_ref().ok().and_then(|u| u.ancestors().find_map(|a| a.canonicalize().ok()));
        if undo.is_some_and(|undo| undo.starts_with(&self.known.path)) {
            return Err("cure keeps its copies in it".into());
        }
        let now = self.look(around)?;
        self.meet(around)?;
        if let Some(why) = folder::obstacle(&self.known.path).filter(|_| self.known.exists) {
            return Err(why);
        }
        let keeping = run.keeping()?;
        keeping.worktree(self.repo, &now, self.branch)?;
        let done = self.stop_and_take_away(run);
        match done {
            Ok(_) => run.keeping()?.removed_last(),
            Err(_) => run.keeping()?.forget_last(),
        }
        done
    }

    fn stop_and_take_away(&self, run: &mut Run) -> Result<Option<PathBuf>, String> {
        run.stop_all(self.step)?;
        // A server may write on its way out, and somebody may have been busy
        // while we made our copy. Go on when the copy is what is there.
        for _ in 0..3 {
            let since = folder::clock();
            let now = self.look(run.around)?;
            let keeping = run.keeping()?;
            if !keeping.is_current(self.repo, &now, self.branch)? {
                keeping.worktree(self.repo, &now, self.branch)?;
                continue;
            }
            self.meet(run.around)?;
            let trash = run.keeping()?.trash().filter(|_| self.known.exists);
            if self.take_away(trash.as_deref(), since)? {
                return Ok(trash);
            }
        }
        Err("something keeps writing to it".into())
    }

    /// Is it still what it was when the plan was made? Returns it as it is now.
    fn look(&self, around: &Around) -> Result<Worktree, String> {
        let (known, repo) = (self.known, self.repo);
        let path = &known.path;
        if known.is_main || *path == repo.main || repo.id.starts_with(path) {
            return Err("it is the main checkout".into());
        }
        match (known.exists, fs::symlink_metadata(path)) {
            (true, Err(_)) => return Err("its folder is gone since you looked".into()),
            (false, Ok(_)) => return Err("its folder is back since you looked".into()),
            (true, Ok(_)) if !fs::canonicalize(path).is_ok_and(|real| real == *path) => {
                return Err("a link has appeared in its path since you looked".into());
            }
            _ => {}
        }
        undo::admin_of(repo, path)?;
        let linked = git::linked(&repo.id).map_err(|e| format!("its repository cannot be read: {e}"))?;
        let inside = linked.iter().find(|l| l.path != *path && l.path.starts_with(path) && l.path.exists());
        if let Some(other) = inside {
            return Err(format!("the worktree {} is inside it", folder::within(path, &other.path)));
        }

        let mut now = (around.inspect)(repo, path).ok_or("it cannot be read any more")?;
        // If it was like this before, it was in the plan like this. Then more
        // than usual is kept.
        if let Some(trouble) = now.trouble.as_ref().filter(|_| known.trouble.is_none()) {
            return Err(format!("it cannot be read right now: {trouble}"));
        }
        if let Some(operation) = now.midway.as_ref().filter(|_| now.exists) {
            return Err(format!("git is in the middle of a {operation} there"));
        }
        if now.exists != known.exists || now.branch != known.branch {
            return Err("it has changed to another branch since you looked".into());
        }
        if now.head != known.head {
            return Err("its last commit is a new one since you looked".into());
        }
        if known.landed.is_safe() && !now.landed.is_safe() {
            return Err("its commits are not in the base branch any more".into());
        }
        if now.pinned.is_some() && now.pinned != known.pinned {
            return Err(match now.locked_by() {
                Some(_) => "an agent has locked it since you looked".into(),
                None => "it was pinned since you looked".into(),
            });
        }
        let before: HashSet<&str> = known.changes.iter().map(|c| c.path.as_str()).collect();
        let new = now.changes.iter().filter(|c| !before.contains(c.path.as_str())).count()
            + now.local_files.iter().filter(|f| !known.local_files.contains(f)).count();
        if new > 0 {
            return Err(format!("{} since you looked", count(new, "new file", "new files")));
        }
        if let Some(branch) = self.branch {
            check_branch(repo, branch, &known.head, Some(path))?;
        }
        // Measured before, and still where not to look for work.
        now.disk = known.disk.clone();
        Ok(now)
    }

    /// Is somebody in there whom the plan did not know about?
    fn meet(&self, around: &Around) -> Result<(), String> {
        let stopped = self.step.stops.iter().map(|s| s.root);
        let known: Vec<ProcId> = stopped.chain(self.step.somebody.iter().map(|(id, _)| *id)).collect();
        match (around.somebody)(&self.known.path, &known) {
            Some(who) => Err(format!("{who} is in it now")),
            None => Ok(()),
        }
    }

    /// Everything here can be taken back until the last thing is done. False if it
    /// was, because somebody has written to it since we looked.
    fn take_away(&self, trash: Option<&Path>, since: Duration) -> Result<bool, String> {
        let (path, repo) = (&self.known.path, &self.repo.id);
        if let Some(trash) = trash {
            // Takes no time, and leaves no half-deleted worktree behind.
            rename_new(path, trash).map_err(|e| format!("its folder cannot be moved: {e}"))?;
        }
        let back = || match trash.map(|trash| (trash, fs::rename(trash, path))) {
            Some((trash, Err(e))) => Err(format!("its folder is in {} now: {e}", trash.display())),
            _ => Ok(()),
        };
        let back_because = |why: String| match back() {
            Ok(()) => why,
            Err(e) => format!("{why}. And {e}"),
        };
        if let Some(trash) = trash {
            // Nobody finds it here. So once those are done who have just opened
            // a file in it, this is the last word.
            std::thread::sleep(Duration::from_millis(30));
            if self.is_written_since(trash, since).map_err(back_because)? {
                return back().map(|()| false);
            }
        }
        let branch = self.branch.map(|b| [(b.to_owned(), self.known.head.clone())]);
        let settings = self.branch.map(|b| git::branch_settings(repo, b));
        if let Some(branch) = &branch {
            git::delete_branches(repo, branch).map_err(back_because)?;
        }
        if let Err(why) = undo::forget_worktree(repo, path) {
            if let (Some([(name, sha)]), Some(settings)) = (&branch, &settings) {
                let _ = git::make_branch(repo, name, sha, settings);
            }
            return Err(back_because(why));
        }
        Ok(true)
    }

    /// The folder, which is in the trash by now, or what git has on record.
    fn is_written_since(&self, trash: &Path, since: Duration) -> Result<bool, String> {
        let builds = self.known.disk.iter().flat_map(|d| &d.builds);
        let builds: Vec<PathBuf> =
            builds.filter_map(|b| Some(trash.join(b.path.strip_prefix(&self.known.path).ok()?))).collect();
        let admin = undo::admin_of(self.repo, &self.known.path)?;
        let record = ["HEAD", "index", "logs/HEAD", "locked"].map(|file| admin.join(file));
        Ok(record.iter().any(|file| folder::is_written(file, since)) || folder::is_any_written(trash, since, &builds)?)
    }
}

/// Rename, but never onto something.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match fs::symlink_metadata(to) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(e) => Err(e),
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
    }
}
