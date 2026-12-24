//! Clearing and bringing back, on real repositories. One test per hazard.

use super::plan::{self, Choices};
use super::run::{pin, run_in, Around};
use super::undo::{self, last_in, restore_in, Keeping};
use super::{folder, git};
use crate::model::*;
use crate::triage;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};

const NOW: Epoch = 1_800_000_000;
const DAY: Epoch = 86_400;

// -------------------------------------------------------------------- helpers

type Reader<'a> = dyn Fn(&Repo, &Path) -> Option<Worktree> + 'a;

/// A repo with worktrees and a state directory, all inside one folder.
struct Lab {
    dir: PathBuf,
    /// Main checkout.
    main: PathBuf,
    undo: PathBuf,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = folder::delete(&self.dir);
    }
}

impl Lab {
    fn new() -> Lab {
        static ENV: Once = Once::new();
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let top = fs::canonicalize(std::env::temp_dir()).unwrap();
        let dir = top.join(format!("cure-act-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        ENV.call_once(|| std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null"));

        let lab = Lab { main: dir.join("shop"), undo: dir.join("state/cure/undo"), dir };
        fs::create_dir_all(&lab.main).unwrap();
        lab.git(&["init", "-q", "-b", "main"]);
        write(&lab.main.join(".gitignore"), ".env*\n*.db\ntarget\nnode_modules\nvendored\n");
        for name in ["a", "b", "c", "d"] {
            write(&lab.main.join(format!("src/{name}.rs")), &format!("fn {name}() {{}}\n").repeat(20));
        }
        write(&lab.main.join("run.sh"), "#!/bin/sh\n");
        symlink("src/a.rs", lab.main.join("link")).unwrap();
        lab.git(&["add", "-A"]);
        lab.git(&["commit", "-q", "-m", "first"]);
        lab
    }

    /// In the main checkout.
    fn git(&self, args: &[&str]) -> String {
        git_at(&self.main, args)
    }

    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.dir.join(name);
        self.git(&["worktree", "add", "-q", "-b", &format!("wip/{name}"), path.to_str().unwrap()]);
        path
    }

    fn repo(&self) -> Repo {
        let branches = self.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"]);
        let used = self.git(&["worktree", "list", "--porcelain"]);
        let free = branches
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(name, _)| !used.lines().any(|l| l == format!("branch {name}")));
        Repo {
            id: self.main.join(".git"),
            name: "shop".into(),
            main: self.main.clone(),
            bare: false,
            base: "main".into(),
            branches: free
                .map(|(name, sha)| branch(name.strip_prefix("refs/heads/").unwrap(), sha))
                .collect(),
        }
    }

    fn world(&self) -> World {
        let repo = self.repo();
        let mut worktrees = vec![inspect(&repo, &self.main).unwrap()];
        for linked in git::linked(&repo.id).unwrap() {
            worktrees.push(inspect(&repo, &linked.path).unwrap());
        }
        World { now: NOW, repos: vec![repo], worktrees, ..World::default() }
    }

    fn plan_for(&self, paths: &[&Path]) -> Plan {
        plan_of(&self.world(), &paths.iter().map(at).collect::<Vec<_>>())
    }

    fn plan_for_branches(&self) -> Plan {
        plan_of(&self.world(), &[self.branches()])
    }

    fn branches(&self) -> Key {
        Key::Branches(self.main.join(".git"))
    }

    fn run(&self, plan: &Plan) -> Vec<Result<Freed, String>> {
        self.run_with(plan, &|_, _| None, &|_| Ok(()))
    }

    /// With a reader that sees more or less than the plain one.
    fn run_seen_by(&self, inspect: &Reader, plan: &Plan) -> Vec<Result<Freed, String>> {
        let undo = Ok(self.undo.clone());
        run_around(&Around { inspect, somebody: &|_, _| None, stop: &|_| Ok(()), undo }, plan)
    }

    /// A plan for this worktree, as that reader sees it.
    fn plan_seen_by(&self, inspect: &Reader, w: &Path) -> Plan {
        let mut world = self.world();
        world.worktrees = vec![inspect(&world.repos[0], w).unwrap()];
        plan_of(&world, &[at(w)])
    }

    /// Kept by a run that was then cut short.
    fn keep(&self, w: &Path, branch: &str) -> Keeping {
        let repo = self.repo();
        let mut keeping = Keeping::begin_in(&self.undo).unwrap();
        keeping.worktree(&repo, &inspect(&repo, w).unwrap(), Some(branch)).unwrap();
        keeping
    }

    /// The power goes out while the programs of a step are being stopped.
    fn crash(&self, plan: &Plan) {
        let run = || self.run_with(plan, &|_, _| None, &|_| panic!("crash, on purpose"));
        std::panic::catch_unwind(AssertUnwindSafe(run)).unwrap_err();
    }

    fn run_with(
        &self,
        plan: &Plan,
        somebody: &dyn Fn(&Path, &[ProcId]) -> Option<String>,
        stop: &dyn Fn(&Stop) -> Result<(), String>,
    ) -> Vec<Result<Freed, String>> {
        run_around(&Around { inspect: &inspect, somebody, stop, undo: Ok(self.undo.clone()) }, plan)
    }

    /// Clear these worktrees; all of it must work.
    fn clear(&self, paths: &[&Path]) {
        let plan = self.plan_for(paths);
        assert_eq!(plan.stays, []);
        for (result, step) in self.run(&plan).iter().zip(&plan.steps) {
            result.as_ref().unwrap_or_else(|e| panic!("{}: {e}", step.name));
        }
    }

    fn restore(&self) -> Restored {
        restore_in(&self.undo).unwrap()
    }

    fn sha(&self, branch: &str) -> Option<String> {
        git::sha(&self.main.join(".git"), &git::full(branch))
    }

    /// Nothing of ours is left: no refs, no copies, no trash.
    fn assert_no_traces(&self) {
        assert_eq!(self.git(&["for-each-ref", "refs/cure"]), "");
        assert_eq!(self.batches(), Vec::<PathBuf>::new());
        self.assert_no_trash();
    }

    fn assert_no_trash(&self) {
        let trash: Vec<_> = entries(&self.dir).into_iter().filter(|e| e.contains("trash")).collect();
        assert_eq!(trash, Vec::<String>::new());
    }

    /// What is in the undo directory, oldest first.
    fn batches(&self) -> Vec<PathBuf> {
        let names = entries(&self.undo).into_iter().filter(|e| e != "lock");
        let mut all: Vec<PathBuf> = names.map(|e| self.undo.join(e)).collect();
        all.sort();
        all
    }
}

fn run_around(around: &Around, plan: &Plan) -> Vec<Result<Freed, String>> {
    let mut results = Vec::new();
    let mut order = Vec::new();
    run_in(around, plan, &mut |update| match update {
        Update::Clearing(key) => order.push(key),
        Update::Cleared(outcome) => {
            assert_eq!(order.last(), Some(&outcome.key));
            results.push(outcome.result);
        }
        Update::Done => assert_eq!(order.len(), plan.steps.len()),
        other => panic!("{other:?}"),
    });
    results
}

fn git_at(dir: &Path, args: &[&str]) -> String {
    try_git(dir, args).unwrap_or_else(|e| panic!("git {args:?}: {e}"))
}

fn try_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "protocol.file.allow=always", "-c", "commit.gpgSign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "somebody")
        .env("GIT_AUTHOR_EMAIL", "somebody@example.test")
        .env("GIT_COMMITTER_NAME", "somebody")
        .env("GIT_COMMITTER_EMAIL", "somebody@example.test")
        .output()
        .unwrap();
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned()),
        false => Err(String::from_utf8_lossy(&out.stderr).into_owned()),
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn entries(dir: &Path) -> Vec<String> {
    let list = fs::read_dir(dir).into_iter().flatten().flatten();
    list.map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

fn commit(path: &Path, file: &str) {
    write(&path.join(file), file);
    git_at(path, &["add", "-A"]);
    git_at(path, &["commit", "-q", "-m", file]);
}

/// Merged, and at rest for a while.
fn branch(name: &str, sha: &str) -> Branch {
    Branch { name: name.into(), sha: sha.into(), landed: Landed::Merged, last_commit: NOW - 9 * DAY }
}

fn item(key: &Key) -> Item {
    let name = match key {
        Key::Worktree(p) | Key::Builds(p) | Key::Branches(p) => p.file_name().unwrap().to_string_lossy().into(),
        Key::Unit(id) => format!("unit {}", id.pid),
    };
    Item {
        key: key.clone(),
        group: Group::CanGo,
        name,
        repo: None,
        reason: String::new(),
        careful: false,
        running: Vec::new(),
        memory: 0,
        disk: None,
        touched: 0,
    }
}

/// A plain reader, so that these tests stand on their own.
fn inspect(repo: &Repo, path: &Path) -> Option<Worktree> {
    let exists = path.exists();
    let admin = git::linked(&repo.id).ok()?.into_iter().find(|l| l.path == path).map(|l| l.admin);
    let git_dir = admin.clone().unwrap_or(repo.id.clone());
    let ask = |args: &[&str]| {
        let git = if exists { git::Git::at(path) } else { git::Git::inside(&git_dir) };
        git.args(["--no-optional-locks"]).args(args).run().unwrap_or_default()
    };
    let line = |args: &[&str]| String::from_utf8_lossy(&ask(args)).trim_end().to_owned();
    let mut changes = Vec::new();
    let mut local_files = Vec::new();
    if exists {
        let status = ask(&["status", "--porcelain", "-z", "-uall", "--no-renames"]);
        for entry in String::from_utf8_lossy(&status).split_terminator('\0') {
            changes.push(Change { code: entry[..2].into(), path: entry[3..].into() });
        }
        for ignored in ask(&["ls-files", "-z", "-o", "-i", "--exclude-standard"]).split(|b| *b == 0) {
            let file = git::path(ignored);
            let name = file.file_name().unwrap_or_default().as_bytes();
            if name.starts_with(b".env") || name.ends_with(b".db") {
                local_files.push(file);
            }
        }
    }
    let build = path.join("target");
    let builds = match build.is_dir() {
        true => vec![BuildDir { path: build, name: "target".into(), bytes: 1000, touched: 0 }],
        false => vec![],
    };
    let lock = admin.as_ref().and_then(|a| fs::read_to_string(a.join("locked")).ok());
    let midway = git_dir.join("MERGE_HEAD").exists().then(|| "merge".to_owned());
    let head = line(&["rev-parse", "-q", "--verify", "HEAD"]);
    let landed = match line(&["rev-list", "--count", "HEAD", "--not", &git::full(&repo.base)]).parse() {
        _ if head.is_empty() => Landed::Unborn,
        Ok(0) => Landed::Merged,
        Ok(ahead) => Landed::Open { ahead },
        Err(_) => Landed::Unknown,
    };
    Some(Worktree {
        path: path.into(),
        repo: repo.id.clone(),
        name: path.file_name()?.to_string_lossy().into(),
        branch: line(&["symbolic-ref", "-q", "HEAD"]).strip_prefix("refs/heads/").map(str::to_owned),
        head,
        is_main: admin.is_none(),
        exists,
        pinned: lock.map(|l| l.trim_end().to_owned()),
        landed,
        changes,
        local_files,
        touched: NOW - 2 * DAY,
        disk: Some(Disk { total: 5000, builds, repos: vec![] }),
        midway,
        ..Worktree::default()
    })
}

/// A reader that has found these local files.
fn that_names(files: &'static [&'static str]) -> impl Fn(&Repo, &Path) -> Option<Worktree> {
    let files = || files.iter().map(PathBuf::from).collect();
    move |repo, path| inspect(repo, path).map(|w| Worktree { local_files: files(), ..w })
}

/// Everything about a worktree that has to be the same after undo.
#[derive(Debug, PartialEq)]
struct State {
    status: String,
    staged: String,
    branch: Result<String, String>,
    head: Option<String>,
    marks: String,
    files: BTreeMap<PathBuf, (u32, Vec<u8>)>,
}

fn state(path: &Path) -> State {
    let mut files = BTreeMap::new();
    let mut todo = vec![path.to_owned()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let (path, kind) = (entry.path(), entry.file_type().unwrap());
            if entry.file_name() == ".git" {
                continue;
            }
            let content = if kind.is_dir() {
                todo.push(path.clone());
                Vec::new()
            } else if kind.is_symlink() {
                fs::read_link(&path).unwrap().as_os_str().as_bytes().to_vec()
            } else {
                fs::read(&path).unwrap()
            };
            files.insert(path, (entry.metadata().unwrap().permissions().mode(), content));
        }
    }
    State {
        status: git_at(path, &["status", "--porcelain=v2", "-z", "-uall", "--ignored"]),
        staged: git_at(path, &["ls-files", "-z", "--stage"]),
        branch: try_git(path, &["symbolic-ref", "HEAD"]),
        head: try_git(path, &["rev-parse", "HEAD"]).ok(),
        marks: git_at(path, &["ls-files", "-z", "-v"]),
        files,
    }
}

/// Like `assert_eq`, but says what is different.
fn assert_same(now: &State, before: &State) {
    for (path, file) in &before.files {
        assert_eq!(now.files.get(path), Some(file), "{}", path.display());
    }
    assert_eq!(now, before);
}

/// Clear it, have git clean up, bring it back, compare.
fn there_and_back(lab: &Lab, path: &Path) {
    there_and_back_seen_by(&inspect, lab, path);
}

fn there_and_back_seen_by(inspect: &Reader, lab: &Lab, path: &Path) {
    let before = state(path);
    lab.run_seen_by(inspect, &lab.plan_seen_by(inspect, path))[0].as_ref().unwrap();
    lab.git(&["reflog", "expire", "--expire=now", "--all"]);
    lab.git(&["gc", "-q", "--prune=now"]);
    assert!(!path.exists());
    assert_eq!(git::linked(&lab.main.join(".git")).unwrap(), []);
    let restored = lab.restore();
    assert_eq!(restored.problems, Vec::<String>::new());
    assert_eq!(restored.names, [path.file_name().unwrap().to_string_lossy()]);
    assert_same(&state(path), &before);
    lab.assert_no_traces();
    git_at(path, &["fsck", "--no-dangling"]);
}

/// The one step failed, for a reason that contains `why`, and all is as before.
fn assert_left_alone(lab: &Lab, path: &Path, before: &State, results: &[Result<Freed, String>], why: &str) {
    match results {
        [Err(e)] if e.contains(why) => {}
        other => panic!("expected {why:?}, got {other:?}"),
    }
    assert_same(&state(path), before);
    lab.assert_no_traces();
}

// ------------------------------------------------------------------- planning

/// A made-up machine: a repo with a main checkout and these worktrees.
fn pretend(names: &[&str]) -> World {
    let repo = Repo { id: "/shop/.git".into(), name: "shop".into(), main: "/shop".into(), base: "main".into(), ..Repo::default() };
    let worktree = |path: &str, is_main: bool| Worktree {
        path: path.into(),
        repo: repo.id.clone(),
        name: path.rsplit('/').next().unwrap().into(),
        branch: Some(if is_main { "main".into() } else { format!("wip{path}") }),
        head: "abc".into(),
        is_main,
        exists: true,
        landed: if is_main { Landed::Base } else { Landed::Merged },
        disk: Some(Disk { total: 100 << 20, ..Disk::default() }),
        ..Worktree::default()
    };
    let mut worktrees = vec![worktree("/shop", true)];
    worktrees.extend(names.iter().map(|n| worktree(n, false)));
    World { now: NOW, repos: vec![repo], worktrees, ..World::default() }
}

fn plan_of(world: &World, keys: &[Key]) -> Plan {
    let items: Vec<Item> = keys.iter().map(item).collect();
    plan::clear(world, &items.iter().collect::<Vec<_>>(), Choices::default())
}

fn at(path: impl AsRef<Path>) -> Key {
    Key::Worktree(path.as_ref().into())
}

fn build(path: &str) -> BuildDir {
    BuildDir { path: path.into(), name: "target".into(), bytes: 30 << 20, touched: 0 }
}

#[test]
fn steps_come_in_the_order_of_the_rows_but_inner_ones_first() {
    let world = pretend(&["/a", "/a/in", "/a/in/most", "/b"]);
    let plan = plan_of(&world, &[at("/b"), at("/a"), at("/a/in"), at("/a/in/most")]);
    let names: Vec<&str> = plan.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["b", "most", "in", "a"]);
    let plan = plan_of(&world, &[at("/a/in/most"), at("/a"), at("/b")]);
    assert_eq!(plan.steps.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["most", "b"]);
    assert_eq!(plan.stays, [Stays { key: at("/a"), name: "a".into(), why: "the worktree in is inside it".into() }]);
}

#[test]
fn a_program_is_stopped_once() {
    let mut world = pretend(&["/a"]);
    world.units = vec![
        unit(1, "vite", Kind::Server, Path::new("/a/web")),
        unit(2, "vite", Kind::Server, Path::new("/shop")),
        unit(3, "zsh", Kind::Shell, Path::new("/a")),
    ];
    let row = |pid| Key::Unit(ProcId { pid, start: 1 });
    let plan = plan_of(&world, &[row(1), at("/a"), row(2), row(2), row(9)]);
    assert_eq!(plan.steps.iter().map(|s| &s.key).collect::<Vec<_>>(), [&at("/a"), &row(2)]);
    assert_eq!(plan.steps.iter().map(|s| s.stops[0].root.pid).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(plan.steps[0].memory, 10);
    assert_eq!(plan.headline(), "Clear a and stop 2 programs?");
}

#[test]
fn a_main_checkout_is_never_removed() {
    let mut world = pretend(&["/base"]);
    let plan = plan_of(&world, &[at("/shop")]);
    assert!(plan.steps.is_empty());
    assert_eq!(plan.stays[0].why, "a main checkout is never removed, and there are no build files in it");
    assert_eq!(plan.headline(), "There is nothing to clear.");

    world.worktrees[0].disk = Some(Disk { total: 100, builds: vec![build("/shop/target")], repos: vec![] });
    world.units = vec![unit(1, "vite", Kind::Server, Path::new("/shop"))];
    // Its build folders have a row of their own too.
    let plan = plan_of(&world, &[at("/shop"), Key::Builds("/shop".into())]);
    let [Step { what: What::DeleteBuilds { dirs, .. }, stops, disk, .. }] = &plan.steps[..] else { panic!("{plan:?}") };
    assert_eq!((dirs.len(), stops.len(), *disk), (1, 1, 30 << 20));
    assert_eq!(plan.headline(), "Delete the build files of shop and stop vite :5173?");
    assert_eq!(plan.deeds(true), "deleted the build files of shop and stopped vite :5173");

    // In a bare repo, that is the checkout of the base branch.
    world.repos[0].bare = true;
    world.worktrees[1].landed = Landed::Base;
    world.units.clear();
    assert!(plan_of(&world, &[at("/base")]).steps.is_empty());
}

/// A deleted folder below a main checkout was a worktree. What still runs there
/// is not in the row of the main checkout.
#[test]
fn a_main_checkout_does_not_answer_for_worktrees_that_are_gone() {
    let mut world = pretend(&[]);
    world.worktrees[0].disk = Some(Disk { total: 100, builds: vec![build("/shop/target")], repos: vec![] });
    let mut orphan = unit(1, "vite", Kind::Server, Path::new("/shop/.claude/worktrees/old"));
    orphan.cwd_gone = true;
    world.units = vec![orphan, unit(2, "next", Kind::Server, Path::new("/shop/web"))];
    let plan = plan_of(&world, &[at("/shop")]);
    assert_eq!(plan.steps[0].stops.iter().map(|s| s.root.pid).collect::<Vec<_>>(), [2]);
    assert_eq!(plan.steps[0].memory, 10);

    let row = Key::Unit(ProcId { pid: 1, start: 1 });
    let plan = plan_of(&world, &[at("/shop"), row.clone()]);
    assert_eq!((plan.steps[1].key.clone(), plan.steps[1].stops[0].root.pid), (row, 1));

    // Nor does it need the build folders.
    world.units.pop();
    assert_eq!(plan::trim(&world, Path::new("/shop")).steps.len(), 1);
}

#[test]
fn build_folders_that_are_in_use_stay() {
    let mut world = pretend(&[]);
    world.worktrees[0].disk = None;
    assert_eq!(plan::trim(&world, Path::new("/shop")).stays[0].why, "its build files are not measured yet");
    world.worktrees[0].disk = Some(Disk { total: 100, builds: vec![build("/shop/target")], repos: vec![] });
    world.units = vec![unit(1, "claude", Kind::Agent, Path::new("/shop"))];
    let plan = plan::trim(&world, Path::new("/shop"));
    assert!(plan.steps[0].stops.is_empty());
    assert_eq!(plan.headline(), "Delete the build files of shop?");
    world.units.push(unit(2, "storybook", Kind::Server, Path::new("/shop/web")));
    let plan = plan::trim(&world, Path::new("/shop"));
    assert!(plan.steps.is_empty());
    assert_eq!(plan.stays[0].why, "storybook :5173 is using its build files");
    *world.units.last_mut().unwrap() = unit(3, "crawler", Kind::Other, Path::new("/shop"));
    assert_eq!(plan::trim(&world, Path::new("/shop")).stays[0].why, "crawler is using its build files");
}

#[test]
fn a_plan_says_what_is_only_there() {
    let mut world = pretend(&["/a"]);
    let keeps = |world: &World, branches: bool| {
        let row = item(&at("/a"));
        plan::clear(world, &[&row], Choices { branches }).steps[0].keeps.clone()
    };
    assert_eq!(keeps(&world, true), None);
    let w = &mut world.worktrees[1];
    w.landed = Landed::Open { ahead: 2 };
    w.changes = vec![Change { code: "??".into(), path: "x".into() }];
    w.local_files = vec![".env".into()];
    assert_eq!(keeps(&world, true).as_deref(), Some("2 commits, 1 unsaved file, .env"));
    // Its commits are safe on the branch.
    assert_eq!(keeps(&world, false).as_deref(), Some("1 unsaved file, .env"));
    world.worktrees[1].local_files.extend(["dev.db".into(), "notes".into()]);
    assert_eq!(keeps(&world, false).as_deref(), Some("1 unsaved file, .env, 2 other local files"));
}

#[test]
fn a_branch_that_others_need_stays() {
    let mut world = pretend(&["/a", "/b"]);
    let stays = |world: &World| plan_of(world, &[at("/a")]).steps[0].branch_that_stays().map(str::to_owned);
    assert_eq!(stays(&world), None);
    world.worktrees[2].branch = Some("wip/a".into());
    assert_eq!(stays(&world).as_deref(), Some("wip/a"));
    world.worktrees[1].branch = Some("main".into());
    assert_eq!(stays(&world).as_deref(), Some("main"));
    // A pin does not matter if it was asked for by name.
    world.worktrees[1].pinned = Some("demo".into());
    assert_eq!(plan_of(&world, &[at("/a")]).steps.len(), 1);
}

#[test]
fn plans_and_results_in_words() {
    let mut world = pretend(&["/a", "/b", "/c"]);
    world.repos[0].branches = vec![branch("done", "abc")];
    world.units = vec![unit(1, "vite", Kind::Server, Path::new("/a")), unit(2, "next", Kind::Server, Path::new("/"))];
    world.units[1].memory = 150 << 20;
    let next = Key::Unit(ProcId { pid: 2, start: 1 });
    let plan = plan_of(&world, &[at("/a"), at("/b"), at("/c"), Key::Branches("/shop/.git".into()), next.clone()]);
    assert_eq!(plan.headline(), "Clear 3 worktrees, delete 1 merged branch and stop 2 programs?");
    // One of them goes with its worktree.
    assert_eq!(plan.deeds(true), "cleared 3 worktrees, deleted 1 merged branch and stopped next :5173");
    let totals = plan.totals();
    assert_eq!((totals.worktrees, totals.branches, totals.programs, totals.builds), (3, 1, 2, 0));
    assert_eq!((totals.disk, totals.memory), (300 << 20, (150 << 20) + 10));

    let outcome = |step: &Step, result| Outcome { key: step.key.clone(), name: step.name.clone(), result };
    let fine = |step: &Step| outcome(step, Ok(Freed { disk: step.disk, memory: step.memory, undoable: false }));
    let failed = |step: &Step| outcome(step, Err("2 new files since you looked".into()));
    let s = &plan.steps;
    let says = |outcomes: &[Outcome]| plan.result(outcomes);
    assert_eq!(says(&[fine(&s[1])]), "b cleared, 100 MB back.");
    assert_eq!(says(&[fine(&s[0]), fine(&s[1]), fine(&s[3])]), "2 worktrees cleared and 1 branch deleted, 200 MB back.");
    assert_eq!(says(&[fine(&s[4])]), "next :5173 stopped, 150 MB of memory back.");
    assert_eq!(
        says(&[fine(&s[1]), fine(&s[2]), fine(&s[4])]),
        "2 worktrees cleared and next :5173 stopped, 200 MB of disk and 150 MB of memory back."
    );
    assert_eq!(says(&[fine(&s[3])]), "1 branch deleted.");
    assert_eq!(
        says(&[fine(&s[1]), failed(&s[2])]),
        "b cleared, 100 MB back. c could not be cleared: 2 new files since you looked."
    );
    assert_eq!(says(&[failed(&s[1]), failed(&s[2])]), "2 could not be cleared.");
}

// ---------------------------------------------------------- there and back again

#[test]
fn all_kinds_of_changes_come_back() {
    let lab = Lab::new();
    let w = lab.worktree("fix-cart");
    commit(&w, "one.rs");
    commit(&w, "two.rs");
    lab.git(&["config", "branch.wip/fix-cart.remote", "origin"]);
    lab.git(&["config", "branch.wip/fix-cart.merge", "refs/heads/wip/fix-cart"]);

    write(&w.join("src/a.rs"), "staged\n");
    git_at(&w, &["add", "src/a.rs"]);
    write(&w.join("src/a.rs"), "staged, then edited again\n");
    write(&w.join("src/b.rs"), "only edited\n");
    fs::remove_file(w.join("src/c.rs")).unwrap();
    git_at(&w, &["mv", "src/d.rs", "src/moved.rs"]);
    git_at(&w, &["rm", "-q", "one.rs"]);
    chmod(&w.join("run.sh"), 0o755);
    fs::remove_file(w.join("link")).unwrap();
    write(&w.join("link"), "a file where a link was");
    // A folder where a file was.
    fs::remove_file(w.join("two.rs")).unwrap();
    write(&w.join("two.rs/inside.rs"), "");
    write(&w.join("new/deep/er.rs"), "new\n");
    write(&w.join("new/tool"), "#!/bin/sh\n");
    chmod(&w.join("new/tool"), 0o755);
    write(&w.join("new/private"), "for me only");
    chmod(&w.join("new/private"), 0o600);
    symlink("/etc/passwd", w.join("new/abroad")).unwrap();
    symlink("nowhere", w.join("new/broken")).unwrap();
    write(&w.join("announced.rs"), "git add -N");
    git_at(&w, &["add", "-N", "announced.rs"]);
    write(&w.join("-dash and\nline break"), "x");
    write(&w.join("über 🌿"), "x");
    #[cfg(target_os = "linux")]
    fs::write(w.join(std::ffi::OsStr::from_bytes(b"latin \xe9")), b"\x00\xff").unwrap();
    write(&w.join(".env"), "SECRET=1");
    chmod(&w.join(".env"), 0o600);
    symlink("../shop/.env", w.join(".env.shared")).unwrap();
    write(&w.join("web/dev.db"), "rows");

    there_and_back(&lab, &w);
    assert_eq!(lab.git(&["config", "branch.wip/fix-cart.remote"]), "origin");
    assert_eq!(lab.git(&["config", "branch.wip/fix-cart.merge"]), "refs/heads/wip/fix-cart");
}

#[test]
fn a_file_where_a_folder_was_comes_back() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    fs::remove_dir_all(w.join("src")).unwrap();
    write(&w.join("src"), "now a file");
    there_and_back(&lab, &w);
}

#[test]
fn what_only_sounds_generated_comes_back_if_it_is_little() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    // A plain reader of names takes none of these for work.
    write(&w.join("node_modules/notes.md"), "written by hand");
    write(&w.join("web/node_modules/run.sh"), "too");
    there_and_back(&lab, &w);
    write(&w.join("vendored/big"), &"x".repeat(17 << 20));
    lab.clear(&[&w]);
    lab.restore();
    assert!(!w.join("vendored").exists() && !w.join("node_modules").exists());
}

#[test]
fn commits_that_only_the_log_remembers_come_back() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    commit(&w, "one.rs");
    commit(&w, "two.rs");
    let two = git_at(&w, &["rev-parse", "HEAD"]);
    git_at(&w, &["reset", "-q", "--hard", "main"]);
    git_at(&w, &["checkout", "-q", "--detach"]);
    commit(&w, "three.rs");
    git_at(&w, &["checkout", "-q", "wip/w"]);
    let log = git_at(&w, &["reflog"]);
    lab.clear(&[&w]);
    lab.git(&["gc", "-q", "--prune=now"]);
    lab.restore();
    assert_eq!(git_at(&w, &["reflog"]), log);
    assert_eq!(git_at(&w, &["show", &format!("{two}:one.rs")]), "one.rs");
    lab.git(&["gc", "-q", "--prune=now"]);
    git_at(&w, &["reset", "-q", "--hard", &two]);
    lab.assert_no_traces();
}

#[test]
fn a_detached_head_comes_back() {
    let lab = Lab::new();
    let w = lab.dir.join("w");
    lab.git(&["worktree", "add", "-q", "--detach", w.to_str().unwrap()]);
    commit(&w, "only-here.rs");
    write(&w.join("more.rs"), "x");
    there_and_back(&lab, &w);
}

#[test]
fn a_branch_without_commits_comes_back() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    git_at(&w, &["checkout", "-q", "--orphan", "fresh"]);
    write(&w.join("src/a.rs"), "edited");
    there_and_back(&lab, &w);
}

#[test]
fn a_pin_comes_back() {
    let lab = Lab::new();
    let (w, v) = (lab.worktree("w"), lab.worktree("v"));
    lab.git(&["worktree", "lock", "--reason", "demo for friday", w.to_str().unwrap()]);
    lab.git(&["worktree", "lock", v.to_str().unwrap()]);
    lab.clear(&[&w, &v]);
    lab.restore();
    let repo = lab.repo();
    assert_eq!(inspect(&repo, &w).unwrap().pinned.as_deref(), Some("demo for friday"));
    assert_eq!(inspect(&repo, &v).unwrap().pinned.as_deref(), Some(""));
}

/// `--skip-worktree` and `--assume-unchanged` hide a change from `git status`.
#[test]
fn hidden_changes_come_back_and_stay_hidden() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    git_at(&w, &["update-index", "--skip-worktree", "src/a.rs", "src/b.rs"]);
    git_at(&w, &["update-index", "--assume-unchanged", "src/c.rs", "src/d.rs"]);
    write(&w.join("src/a.rs"), "my own settings");
    write(&w.join("src/c.rs"), "my own settings too");
    there_and_back(&lab, &w);
    // The real reader names them as local files, since git does not mention them.
    there_and_back_seen_by(&that_names(&["src/a.rs", "src/c.rs"]), &lab, &w);
}

#[test]
fn a_sparse_checkout_stays_sparse() {
    let lab = Lab::new();
    commit(&lab.main, "docs/index.md");
    let w = lab.worktree("w");
    git_at(&w, &["sparse-checkout", "set", "--no-cone", "/docs/", "/src/a.rs"]);
    assert!(!w.join("src/b.rs").exists());
    write(&w.join("docs/index.md"), "edited");
    write(&w.join("src/new.rs"), "outside of what is checked out");
    there_and_back(&lab, &w);
    assert_eq!(git_at(&w, &["sparse-checkout", "list"]), "/docs/\n/src/a.rs");
}

/// The main checkout has the same `.env`, so it would not be lost. But the
/// worktree needs it to run.
#[test]
fn local_files_that_are_not_unique_come_back_too() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    for checkout in [&lab.main, &w] {
        write(&checkout.join(".env"), "PORT=1");
        write(&checkout.join("src/.env.local"), "PORT=2");
        write(&checkout.join("target/x"), "built");
    }
    symlink("../shop/node_modules", w.join("node_modules")).unwrap();
    lab.run_seen_by(&that_names(&[]), &lab.plan_for(&[&w]))[0].as_ref().unwrap();
    lab.restore();
    assert_eq!(fs::read_to_string(w.join(".env")).unwrap(), "PORT=1");
    assert_eq!(fs::read_to_string(w.join("src/.env.local")).unwrap(), "PORT=2");
    assert_eq!(fs::read_link(w.join("node_modules")).unwrap(), Path::new("../shop/node_modules"));
    assert!(!w.join("target").exists());
}

/// The reader names a folder if there are too many files in it to list.
#[test]
fn a_local_folder_comes_back() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("vendored/data/one"), "1");
    write(&w.join("vendored/data/two"), "2");
    symlink("one", w.join("vendored/data/link")).unwrap();
    there_and_back_seen_by(&that_names(&["vendored"]), &lab, &w);
}

/// Asked for all the same, everything is kept that is not a build folder.
#[test]
fn a_worktree_that_could_not_be_read_keeps_all_ignored_files() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("vendored/notes"), "x");
    write(&w.join(".env"), "x");
    let before = state(&w);
    write(&w.join("target/x"), "built");
    let blind = |repo: &Repo, path: &Path| {
        let trouble = Some("git took too long to answer".to_owned());
        inspect(repo, path).map(|w| Worktree { local_files: vec![], trouble, landed: Landed::Unknown, ..w })
    };
    // Not if it was fine when the plan was made.
    let results = lab.run_seen_by(&blind, &lab.plan_for(&[&w]));
    assert_eq!(results, [Err("it cannot be read right now: git took too long to answer".into())]);

    let plan = lab.plan_seen_by(&blind, &w);
    assert_eq!(plan.steps[0].keeps.as_deref(), Some("everything that is only there"));
    lab.run_seen_by(&blind, &plan)[0].as_ref().unwrap();
    lab.restore();
    assert_same(&state(&w), &before);
}

/// What `git add` would store is not always what is in the file.
#[test]
fn contents_come_back_byte_for_byte() {
    let lab = Lab::new();
    write(&lab.main.join(".gitattributes"), "*.txt text eol=crlf\n*.nb filter=strip\n*.id ident\n");
    write(&lab.main.join("book.nb"), "code\n");
    write(&lab.main.join("lines.txt"), "a\nb\n");
    lab.git(&["add", "-A"]);
    lab.git(&["commit", "-q", "-m", "attributes"]);
    lab.git(&["config", "filter.strip.clean", "grep -v output"]);
    lab.git(&["config", "filter.strip.smudge", "cat"]);
    let w = lab.worktree("w");
    write(&w.join("book.nb"), "more code\noutput that took an hour\n");
    write(&w.join("lines.txt"), "mixed\r\nline\nendings\r\n");
    write(&w.join("new.txt"), "unix\n");
    write(&w.join("new.id"), "$Id: by hand $\n");
    there_and_back(&lab, &w);
}

#[test]
fn the_settings_of_a_repo_do_not_get_in_the_way() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("new.rs"), "x");
    let hooks = lab.dir.join("hooks");
    for hook in ["reference-transaction", "post-checkout", "post-index-change", "pre-commit"] {
        write(&hooks.join(hook), "#!/bin/sh\ntouch \"$(dirname \"$0\")/ran\"\nexit 1\n");
        chmod(&hooks.join(hook), 0o755);
    }
    let before = state(&w);
    let plan = lab.plan_for(&[&w]);
    let config = lab.main.join(".git/config");
    let plain = fs::read(&config).unwrap();
    for (name, value) in [
        ("core.fsmonitor", "/nonexistent"),
        ("commit.gpgSign", "true"),
        ("gpg.program", "/bin/false"),
        ("core.splitIndex", "true"),
        ("core.untrackedCache", "true"),
        ("core.logAllRefUpdates", "always"),
        ("status.showUntrackedFiles", "no"),
        ("status.branch", "true"),
        ("status.renames", "copies"),
        ("diff.external", "/bin/false"),
        ("add.ignoreErrors", "true"),
        ("user.useConfigOnly", "true"),
        ("safe.bareRepository", "explicit"),
        ("core.safecrlf", "true"),
        ("worktree.guessRemote", "true"),
        ("index.version", "4"),
        ("core.hooksPath", hooks.to_str().unwrap()),
    ] {
        lab.git(&["config", name, value]);
    }
    let odd = fs::read(&config).unwrap();
    lab.run(&plan)[0].as_ref().unwrap();
    assert!(!w.exists());
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert!(!hooks.join("ran").exists());
    assert_eq!(fs::read(&config).unwrap(), odd);
    fs::write(&config, plain).unwrap();
    assert_same(&state(&w), &before);
    lab.assert_no_traces();
}

/// A split index keeps half of what is staged in a file of its own.
#[test]
fn a_split_index_is_read_whole() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    git_at(&w, &["update-index", "--split-index"]);
    write(&w.join("new.rs"), "x");
    git_at(&w, &["add", "new.rs"]);
    there_and_back(&lab, &w);
}

#[test]
fn names_can_be_anything() {
    let lab = Lab::new();
    let names = [
        ("-rf", "über/🌿"),
        ("with space", "a.b"),
        ("über 🌿", "it's"),
        ("it's \"quoted\"", "x$y;z"),
        ("$HOME;ls", "\"q\""),
        ("main", "HEAD-x"),
    ];
    let mut worktrees = Vec::new();
    for (folder, branch) in names {
        let path = lab.dir.join("w t").join(folder);
        lab.git(&["worktree", "add", "-q", "-b", branch, path.to_str().unwrap()]);
        lab.git(&["config", &format!("branch.{branch}.merge"), "refs/heads/x"]);
        write(&path.join("-n"), "x");
        write(&path.join(".env"), "x");
        worktrees.push(path);
    }
    // Only plumbing can make this one. And a tag may be called like a branch.
    let head = lab.sha("main").unwrap();
    lab.git(&["update-ref", "refs/heads/-D", &head]);
    git_at(&worktrees[0], &["symbolic-ref", "HEAD", "refs/heads/-D"]);
    lab.git(&["tag", "a.b", &head]);

    let before: Vec<State> = worktrees.iter().map(|w| state(w)).collect();
    let refs = lab.git(&["for-each-ref"]);
    lab.clear(&worktrees.iter().map(|w| w.as_path()).collect::<Vec<_>>());
    let left = lab.git(&["for-each-ref", "--format=%(refname)", "refs/heads"]);
    assert_eq!(left, "refs/heads/main\nrefs/heads/über/🌿");
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert_eq!(worktrees.iter().map(|w| state(w)).collect::<Vec<_>>(), before);
    assert_eq!(lab.git(&["for-each-ref"]), refs);
    lab.assert_no_traces();
}

#[test]
fn a_worktree_inside_another_goes_first_and_comes_back_last() {
    let lab = Lab::new();
    let outer = lab.worktree("outer");
    let inner = outer.join("target/inner");
    lab.git(&["worktree", "add", "-q", "-b", "inner", inner.to_str().unwrap()]);
    write(&inner.join("x.rs"), "x");

    // Alone, the outer one has to stay.
    let plan = lab.plan_for(&[&outer]);
    assert!(plan.steps.is_empty());
    assert_eq!(plan.stays[0].why, "the worktree inner is inside it");

    // Nor is it removed if the plan did not know.
    let mut world = lab.world();
    world.worktrees.retain(|w| w.path != inner);
    let plan = plan_of(&world, &[at(&outer)]);
    assert_eq!(lab.run(&plan), [Err("the worktree target/inner is inside it".into())]);

    let before = state(&inner);
    lab.clear(&[&outer, &inner]);
    assert!(!outer.exists());
    assert_eq!(lab.restore().names, ["inner", "outer"]);
    assert_same(&state(&inner), &before);
}

// ------------------------------------------------------------ what cannot be kept

/// A filter took something out before git compared, or before it encrypted. That
/// comes back, and is never in the repo.
#[test]
fn what_a_filter_hides_comes_back_and_stays_out_of_the_repo() {
    let lab = Lab::new();
    write(&lab.main.join(".gitattributes"), "*.nb filter=strip\n*.key filter=crypt\n");
    lab.git(&["config", "filter.strip.clean", "grep -v output"]);
    lab.git(&["config", "filter.crypt.clean", "tr a-z b-za"]);
    lab.git(&["config", "filter.crypt.smudge", "tr b-za a-z"]);
    for file in ["book.nb", "same.key", "changed.key"] {
        write(&lab.main.join(file), "code\n");
    }
    lab.git(&["add", "-A"]);
    lab.git(&["commit", "-q", "-m", "filters"]);
    let w = lab.worktree("w");
    write(&w.join("book.nb"), "code\noutput that took an hour\n");
    git_at(&w, &["add", "book.nb"]);
    write(&w.join("changed.key"), "hunter2\n");
    write(&w.join("new.key"), "hunter3\n");
    write(&w.join("announced.key"), "hunter4\n");
    git_at(&w, &["add", "-N", "announced.key"]);
    chmod(&w.join("new.key"), 0o600);
    let before = state(&w);

    let real = |repo: &Repo, path: &Path| {
        let worktree = crate::scan::git::inspect_worktree(repo, path, NOW)?;
        Some(Worktree { disk: Some(Disk::default()), ..worktree })
    };
    let plan = lab.plan_seen_by(&real, &w);
    assert_eq!(plan.steps[0].keeps.as_deref(), Some("3 unsaved files, book.nb"));
    lab.run_seen_by(&real, &plan)[0].as_ref().unwrap();
    let all = lab.git(&["cat-file", "--batch-all-objects", "--batch"]);
    assert!(!all.contains("hunter") && !all.contains("output that"));
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert_same(&state(&w), &before);
    lab.assert_no_traces();
}

#[test]
fn a_repository_inside_is_never_removed() {
    // Build folders are measured long before: somebody may have been there since.
    for place in ["clone", "vendored/deep/clone", "target/clone"] {
        let lab = Lab::new();
        let w = lab.worktree("w");
        write(&w.join(place).join("x"), "work of its own");
        git_at(&w.join(place), &["init", "-q"]);
        let before = state(&w);
        let results = lab.run(&lab.plan_for(&[&w]));
        let why = format!("{place} is a git repository with work that may be only there. Push it or move it elsewhere");
        assert_left_alone(&lab, &w, &before, &results, &why);
        // Once it is measured, it is known before.
        let mut world = lab.world();
        world.worktrees[1].disk.as_mut().unwrap().repos = vec![place.into()];
        assert_eq!(plan_of(&world, &[at(&w)]).stays[0].why, why);
    }
}

#[test]
fn what_a_tool_has_cloned_goes_with_its_folder() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("new.rs"), "x");
    let before = state(&w);
    // One that git ignores, one that it does not, and one in a build folder.
    for place in ["vendored/lib", "clone", "target/_deps/lib"] {
        lab.git(&["clone", "-q", ".", w.join(place).to_str().unwrap()]);
    }
    lab.clear(&[&w]);
    assert!(!w.exists());
    let restored = lab.restore();
    assert_eq!(restored.problems, Vec::<String>::new());
    let _ = fs::remove_dir_all(w.join("vendored"));
    assert_same(&state(&w), &before);

    // The build folder alone.
    let target = lab.main.join("target");
    lab.git(&["clone", "-q", ".", "target/_deps/lib"]);
    lab.run(&delete_builds(&lab, &[&target])).remove(0).unwrap();
    assert!(!target.exists());
}

#[test]
fn submodules_go_only_if_nothing_is_only_there() {
    let lab = Lab::new();
    let library = lab.dir.join("library");
    git_at(&lab.dir, &["init", "-q", "-b", "main", "library"]);
    write(&library.join(".gitignore"), ".env\n");
    commit(&library, "lib.rs");
    lab.git(&["submodule", "--quiet", "add", library.to_str().unwrap(), "lib"]);
    lab.git(&["commit", "-q", "-m", "submodule"]);
    let w = lab.worktree("w");
    git_at(&w, &["submodule", "--quiet", "update", "--init"]);
    let lib = w.join("lib");

    let clean = state(&w);
    write(&lib.join("lib.rs"), "edited");
    let before = state(&w);
    let results = lab.run(&lab.plan_for(&[&w]));
    assert_left_alone(&lab, &w, &before, &results, "the submodule lib has changes of its own");

    // Ignored there, which only somebody who asks the submodule can know.
    git_at(&lib, &["checkout", "-q", "lib.rs"]);
    write(&lib.join(".env"), "KEY=1");
    let before = state(&w);
    let named = that_names(&["lib/.env"]);
    let results = lab.run_seen_by(&named, &lab.plan_seen_by(&named, &w));
    assert_left_alone(&lab, &w, &before, &results, "lib/.env is in a submodule");
    fs::remove_file(lib.join(".env")).unwrap();
    write(&lib.join("lib.rs"), "edited");

    // Committed on both sides: `git status` has nothing to say.
    git_at(&lib, &["commit", "-q", "-am", "only here"]);
    git_at(&w, &["commit", "-q", "-am", "use it"]);
    let before = state(&w);
    let results = lab.run(&lab.plan_for(&[&w]));
    assert_left_alone(&lab, &w, &before, &results, "the submodule lib has commits of its own");

    git_at(&w, &["reset", "-q", "--hard", "HEAD~"]);
    git_at(&lib, &["checkout", "-q", "--detach", "origin/main"]);
    git_at(&lib, &["branch", "-q", "-f", "main"]);
    lab.clear(&[&w]);
    let restored = lab.restore();
    assert_eq!(restored.names, ["w"]);
    assert!(restored.problems[0].starts_with("Submodules of w are empty: lib."), "{:?}", restored.problems);
    git_at(&w, &["submodule", "--quiet", "update", "--init"]);
    assert_eq!(state(&w).files, clean.files);

    // A submodule can have submodules. They can have a clone in them.
    git_at(&lib, &["submodule", "--quiet", "add", library.to_str().unwrap(), "deep/lib"]);
    git_at(&lib, &["commit", "-q", "-m", "a submodule"]);
    git_at(&lib, &["push", "-q", "origin", "HEAD:refs/heads/deep"]);
    git_at(&w, &["commit", "-q", "-am", "use it"]);
    let clean = state(&w);
    git_at(&lib, &["init", "-q", "deep/lib/vendored"]);
    write(&lib.join("deep/lib/vendored/x"), "x");
    fs::write(lab.main.join(".git/worktrees/w/modules/lib/modules/deep/lib/info/exclude"), "vendored\n").unwrap();
    let before = state(&w);
    let results = lab.run(&lab.plan_for(&[&w]));
    assert_left_alone(&lab, &w, &before, &results, "lib/deep/lib/vendored is a git repository with work");
    fs::remove_dir_all(lib.join("deep/lib/vendored")).unwrap();
    lab.clear(&[&w]);
    lab.restore();
    git_at(&w, &["submodule", "--quiet", "update", "--init", "--recursive"]);
    assert_eq!(state(&w).files, clean.files);
}

#[test]
fn a_merge_that_is_not_finished_stays() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    commit(&w, "src/a.rs");
    write(&lab.main.join("src/a.rs"), "different");
    lab.git(&["commit", "-q", "-am", "different"]);
    try_git(&w, &["merge", "main"]).unwrap_err();
    let plan = lab.plan_for(&[&w]);
    assert!(plan.steps.is_empty());
    assert_eq!(plan.stays[0].why, "git is in the middle of a merge there");

    // Also if it began since.
    git_at(&w, &["merge", "--abort"]);
    let plan = lab.plan_for(&[&w]);
    try_git(&w, &["merge", "main"]).unwrap_err();
    let before = state(&w);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, "git is in the middle of a merge there");
}

#[test]
fn too_much_is_not_kept() {
    let lab = Lab::new();
    for name in ["huge.bin", "huge.db"] {
        let w = lab.worktree("w");
        // Takes no room, and nobody may try to read it.
        fs::File::create(w.join(name)).unwrap().set_len((1 << 30) + 1).unwrap();
        let results = lab.run(&lab.plan_for(&[&w]));
        assert_eq!(results, [Err("it has over 1 GB of unsaved files, too much to keep a copy of".into())]);
        fs::remove_file(w.join(name)).unwrap();
        lab.clear(&[&w]);
    }
}

#[test]
fn without_a_place_for_copies_nothing_is_removed() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    lab.git(&["branch", "done"]);
    write(&lab.dir.join("state"), "a file where the folder should be");
    let before = state(&w);
    let plan = plan_of(&lab.world(), &[at(&w), lab.branches()]);
    let results = lab.run(&plan);
    assert_eq!(results.len(), 2);
    for result in results {
        assert!(result.unwrap_err().starts_with("nothing can be kept in "));
    }
    let around =
        Around { inspect: &inspect, somebody: &|_, _| None, stop: &|_| Ok(()), undo: Err("no home".into()) };
    assert_eq!(run_around(&around, &plan), [Err("no home".into()), Err("no home".into())]);
    assert_same(&state(&w), &before);
    assert!(lab.sha("done").is_some());
}

#[test]
fn a_worktree_that_holds_the_copies_stays() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let undo = Ok(w.join(".local/state/cure/undo"));
    let around = Around { inspect: &inspect, somebody: &|_, _| None, stop: &|_| Ok(()), undo };
    let plan = lab.plan_for(&[&w]);
    assert_eq!(run_around(&around, &plan), [Err("cure keeps its copies in it".into())]);
    assert!(w.exists());
}

#[test]
fn ignored_files_are_copied_for_nobody_else_to_see() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join(".env"), "SECRET=hunter2");
    chmod(&w.join(".env"), 0o644);
    let blob = git_at(&w, &["hash-object", ".env"]);
    lab.clear(&[&w]);
    try_git(&lab.main, &["cat-file", "-e", &blob]).unwrap_err();

    let mut found = false;
    let mut todo = vec![lab.undo.clone()];
    while let Some(dir) = todo.pop() {
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                todo.push(entry.path());
                continue;
            }
            assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            found |= fs::read_to_string(entry.path()).unwrap() == "SECRET=hunter2";
        }
    }
    assert!(found);
    lab.restore();
    assert_eq!(fs::metadata(w.join(".env")).unwrap().permissions().mode() & 0o777, 0o644);
}

// ---------------------------------------------------- changed since you looked

/// Make a plan, let something happen, run it.
fn meanwhile(why: &str, happens: impl Fn(&Lab, &Path)) {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("known.rs"), "x");
    let plan = lab.plan_for(&[&w]);
    happens(&lab, &w);
    let before = state(&w);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, why);
    assert!(lab.sha("wip/w").is_some());
}

#[test]
fn new_files_stop_the_step() {
    meanwhile("2 new files since you looked", |_, w| {
        write(&w.join("new.rs"), "x");
        write(&w.join("src/a.rs"), "edited");
    });
    meanwhile("1 new file since you looked", |_, w| write(&w.join(".env"), "x"));
}

#[test]
fn new_commits_stop_the_step() {
    meanwhile("its last commit is a new one since you looked", |_, w| {
        git_at(w, &["commit", "-q", "--allow-empty", "-m", "more"]);
    });
}

#[test]
fn a_merge_that_was_taken_back_stops_the_step() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    commit(&w, "own.rs");
    lab.git(&["merge", "-q", "--ff-only", "wip/w"]);
    let plan = lab.plan_for(&[&w]);
    lab.git(&["reset", "-q", "--hard", "HEAD~"]);
    let before = state(&w);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, "its commits are not in the base branch any more");
}

#[test]
fn another_branch_stops_the_step() {
    meanwhile("it has changed to another branch since you looked", |_, w| {
        git_at(w, &["checkout", "-q", "-b", "other"]);
    });
    meanwhile("it has changed to another branch since you looked", |_, w| {
        git_at(w, &["checkout", "-q", "--detach"]);
    });
}

#[test]
fn a_new_pin_stops_the_step() {
    meanwhile("it was pinned since you looked", |lab, w| pin(&lab.main, w, true).unwrap());
}

/// Claude Code locks the worktrees its agents are in, and may leave the lock.
#[test]
fn a_lock_of_an_agent_is_not_a_pin() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let lock = |pid: u32| {
        let _ = try_git(&lab.main, &["worktree", "unlock", w.to_str().unwrap()]);
        lab.git(&["worktree", "lock", "--reason", &format!("claude agent a1 (pid {pid})"), w.to_str().unwrap()]);
    };
    lock(1);
    // The agent runs in the main checkout.
    let mut world = lab.world();
    world.units = vec![unit(1, "claude", Kind::Agent, &lab.main)];
    let plan = plan_of(&world, &[at(&w)]);
    assert!(plan.steps[0].stops.is_empty());
    assert_eq!(plan.steps[0].somebody, [(ProcId { pid: 1, start: 1 }, "claude".into())]);

    let before = state(&w);
    lock(2);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, "an agent has locked it since you looked");

    lab.clear(&[&w]);
    lab.restore();
    assert_eq!(inspect(&lab.repo(), &w).unwrap().pinned, None);
}

#[test]
fn a_branch_used_somewhere_else_stops_the_step() {
    meanwhile("the branch wip/w is in use in", |lab, _| {
        let path = lab.dir.join("second");
        lab.git(&["worktree", "add", "-q", "-f", path.to_str().unwrap(), "wip/w"]);
    });
}

#[test]
fn a_link_in_the_path_stops_the_step() {
    let lab = Lab::new();
    let w = lab.dir.join("group/w");
    lab.git(&["worktree", "add", "-q", w.to_str().unwrap()]);
    let plan = lab.plan_for(&[&w]);
    fs::rename(lab.dir.join("group"), lab.dir.join("elsewhere")).unwrap();
    symlink("elsewhere", lab.dir.join("group")).unwrap();
    assert_eq!(lab.run(&plan), [Err("a link has appeared in its path since you looked".into())]);
    assert!(lab.dir.join("elsewhere/w/src/a.rs").exists());
}

#[test]
fn a_folder_that_came_back_or_went_stops_the_step() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let aside = lab.dir.join("aside");
    fs::rename(&w, &aside).unwrap();
    let plan = lab.plan_for(&[&w]);
    fs::rename(&aside, &w).unwrap();
    let before = state(&w);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, "its folder is back since you looked");

    let plan = lab.plan_for(&[&w]);
    fs::rename(&w, &aside).unwrap();
    assert_eq!(lab.run(&plan), [Err("its folder is gone since you looked".into())]);
    // Another worktree in its place.
    lab.git(&["worktree", "add", "-q", "--detach", "-f", w.to_str().unwrap()]);
    let before = state(&w);
    let results = lab.run(&plan);
    assert_left_alone(&lab, &w, &before, &results, "it has changed to another branch since you looked");
}

#[test]
fn somebody_new_stops_the_step() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let before = state(&w);
    let plan = lab.plan_for(&[&w]);
    let results = lab.run_with(&plan, &|_, _| Some("claude".into()), &|_| panic!("nobody to stop"));
    assert_left_alone(&lab, &w, &before, &results, "claude is in it now");
}

fn unit(pid: u32, label: &str, kind: Kind, cwd: &Path) -> Unit {
    let root = ProcId { pid, start: 1 };
    Unit {
        root,
        label: label.into(),
        kind,
        ports: if kind == Kind::Server { vec![5173] } else { vec![] },
        members: vec![Member { id: root, name: label.into(), cmdline: label.into(), memory: 10 }],
        memory: 10,
        cpu: 0.0,
        started: 0,
        active: 0,
        cwd: Some(cwd.into()),
        cwd_gone: false,
        parent: Parent::Nobody,
    }
}

/// A plan for a worktree in which these run.
fn plan_with(lab: &Lab, w: &Path, units: &[(&str, Kind)]) -> Plan {
    let mut world = lab.world();
    world.units = units.iter().zip(1..).map(|((label, kind), pid)| unit(pid, label, *kind, w)).collect();
    plan_of(&world, &[at(w)])
}

#[test]
fn an_agent_in_the_plan_is_stopped_but_a_second_one_is_not() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let plan = plan_with(&lab, &w, &[("claude", Kind::Agent), ("zsh", Kind::Shell)]);
    let (claude, zsh) = (ProcId { pid: 1, start: 1 }, ProcId { pid: 2, start: 1 });
    assert_eq!(plan.steps[0].somebody, [(claude, "claude".into()), (zsh, "zsh".into())]);

    // It moves in while the first one is being stopped.
    let before = state(&w);
    let second = Cell::new(false);
    let stop = |s: &Stop| {
        assert_eq!(s.root, claude);
        second.set(true);
        Ok(())
    };
    let who = |_: &Path, known: &[ProcId]| {
        assert_eq!(known, [claude, claude, zsh]);
        second.get().then(|| "claude".to_owned())
    };
    let results = lab.run_with(&plan, &who, &stop);
    assert_left_alone(&lab, &w, &before, &results, "claude is in it now");

    let results = lab.run_with(&plan, &|_, _| None, &stop);
    assert_eq!(results, [Ok(Freed { disk: 5000, memory: 10, undoable: true })]);
}

#[test]
fn a_program_that_does_not_stop_stops_the_step() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let before = state(&w);
    let plan = plan_with(&lab, &w, &[("vite", Kind::Server)]);
    let results = lab.run_with(&plan, &|_, _| None, &|_| Err("vite :5173 did not stop".into()));
    assert_left_alone(&lab, &w, &before, &results, "vite :5173 did not stop");
}

#[test]
fn what_a_program_writes_on_its_way_out_is_kept() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("log.txt"), "running");
    write(&w.join("dev.db"), "rows");
    write(&w.join("wal.db"), "more rows");
    let plan = plan_with(&lab, &w, &[("vite", Kind::Server)]);
    let results = lab.run_with(&plan, &|_, _| None, &|_| {
        write(&w.join("log.txt"), "stopped");
        write(&w.join("dev.db"), "rows, more rows");
        fs::remove_file(w.join("wal.db")).unwrap();
        Ok(())
    });
    results[0].as_ref().unwrap();
    lab.restore();
    assert_eq!(fs::read_to_string(w.join("log.txt")).unwrap(), "stopped");
    assert_eq!(fs::read_to_string(w.join("dev.db")).unwrap(), "rows, more rows");
    assert!(!w.join("wal.db").exists());
    lab.assert_no_traces();
}

#[test]
fn a_new_file_from_a_stopped_program_is_not_removed() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let plan = plan_with(&lab, &w, &[("vite", Kind::Server)]);
    let results = lab.run_with(&plan, &|_, _| None, &|_| {
        write(&w.join("crash-report.txt"), "read me");
        Ok(())
    });
    assert_eq!(results, [Err("1 new file since you looked".into())]);
    assert!(w.join("crash-report.txt").exists());
    lab.assert_no_traces();
}

#[test]
fn a_file_that_is_still_being_written_stops_the_step() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("log.txt"), "");
    let plan = lab.plan_for(&[&w]);
    let lines = RefCell::new(String::new());
    let busy = |repo: &Repo, path: &Path| {
        lines.borrow_mut().push_str("line\n");
        write(&w.join("log.txt"), &lines.borrow());
        inspect(repo, path)
    };
    assert_eq!(lab.run_seen_by(&busy, &plan), [Err("something keeps writing to it".into())]);
    assert_eq!(fs::read_to_string(w.join("log.txt")).unwrap(), *lines.borrow());
    lab.assert_no_traces();
}

/// Nobody can be kept from writing between the last look and the removal.
#[test]
fn what_is_written_at_the_very_last_moment_is_not_lost() {
    let at_last = |file: &str, times: usize| {
        let lab = Lab::new();
        let w = lab.worktree("w");
        write(&w.join("log.txt"), "0");
        lab.git(&["clone", "-q", ".", w.join("target/lib").to_str().unwrap()]);
        let plan = lab.plan_for(&[&w]);
        // Who is in there is asked once at the start, and then right before removing.
        let asked = Cell::new(0);
        let somebody = |_: &Path, _: &[ProcId]| {
            asked.set(asked.get() + 1);
            if (2..2 + times).contains(&asked.get()) {
                write(&w.join(file), &asked.get().to_string());
            }
            None
        };
        let results = lab.run_with(&plan, &somebody, &|_| Ok(()));
        let result = results[0].clone().map(drop);
        if result.is_ok() {
            lab.restore();
        }
        lab.assert_no_traces();
        (result, fs::read_to_string(w.join(file)).unwrap())
    };
    assert_eq!(at_last("log.txt", 1), (Ok(()), "2".into()));
    assert_eq!(at_last("log.txt", 9), (Err("something keeps writing to it".into()), "3".into()));
    assert_eq!(at_last("src/new.rs", 1), (Err("1 new file since you looked".into()), "2".into()));
    // Build folders are left out, but not what somebody begins to change in a clone there.
    let (result, written) = at_last("target/lib/src/a.rs", 1);
    assert!(result.unwrap_err().starts_with("target/lib is a git repository with work") && written == "2");
}

/// Copying again what has changed since fails if the disk is full by then.
#[test]
fn a_copy_that_fails_does_not_take_that_of_another_worktree_along() {
    let lab = Lab::new();
    let (a, b) = (lab.worktree("a"), lab.worktree("b"));
    write(&a.join(".env"), "KEY=1");
    write(&b.join("log.txt"), "running");
    let before = state(&a);
    let mut world = lab.world();
    world.units = vec![unit(1, "vite", Kind::Server, &b)];
    let plan = plan_of(&world, &[at(&a), at(&b)]);
    let results = lab.run_with(&plan, &|_, _| None, &|_| {
        write(&b.join("log.txt"), "stopped");
        fs::create_dir(lab.batches()[0].join("record.new")).unwrap();
        Ok(())
    });
    assert!(results[0].is_ok() && results[1].is_err() && b.join("log.txt").exists());
    fs::remove_dir(lab.batches().remove(0).join("record.new")).unwrap();
    let restored = lab.restore();
    assert_eq!((restored.names, restored.problems), (vec!["a".to_owned()], vec![]));
    assert_same(&state(&a), &before);
}

#[test]
fn one_failure_does_not_stop_the_others() {
    let lab = Lab::new();
    let (a, b, c) = (lab.worktree("a"), lab.worktree("b"), lab.worktree("c"));
    let plan = lab.plan_for(&[&a, &b, &c]);
    write(&b.join("new.rs"), "x");
    let results = lab.run(&plan);
    assert!(results[0].is_ok() && results[1].is_err() && results[2].is_ok());
    assert!(!a.exists() && b.exists() && !c.exists());
    assert_eq!(last_in(&lab.undo).unwrap().names, ["a", "c"]);
    assert_eq!(lab.restore().names, ["a", "c"]);
    lab.assert_no_traces();
}

// ------------------------------------------------------------------- removing

#[test]
fn only_this_worktree_is_forgotten() {
    let lab = Lab::new();
    let (ghost, other, w) = (lab.worktree("ghost"), lab.worktree("other"), lab.worktree("w"));
    fs::remove_dir_all(&ghost).unwrap();
    lab.git(&["worktree", "lock", w.to_str().unwrap()]);
    lab.clear(&[&w]);
    let left = git::linked(&lab.main.join(".git")).unwrap();
    let mut left: Vec<PathBuf> = left.into_iter().map(|l| l.path).collect();
    left.sort();
    assert_eq!(left, [ghost, other]);
    lab.assert_no_trash();
}

#[test]
fn a_worktree_whose_folder_is_gone_can_be_cleared() {
    let lab = Lab::new();
    let w = lab.worktree("group/w");
    write(&w.join("two.rs"), "staged");
    git_at(&w, &["add", "-A"]);
    let before = state(&w);
    fs::remove_dir_all(lab.dir.join("group")).unwrap();
    lab.clear(&[&w]);
    assert_eq!(git::linked(&lab.main.join(".git")).unwrap(), []);
    assert_eq!(lab.sha("wip/group/w"), None);
    // It comes back with a folder, since that is the use of it.
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert_same(&state(&w), &before);
}

/// Its row is in "Can go" because the commits stay with the branch.
#[test]
fn sweeping_a_worktree_without_a_folder_leaves_the_branch_with_its_commits() {
    let lab = Lab::new();
    let w = lab.worktree("ghosty");
    commit(&w, "only-here.rs");
    let sha = lab.sha("wip/ghosty");
    fs::remove_dir_all(&w).unwrap();

    let world = lab.world();
    let rows = triage::items(&world, &Policy::default());
    let sweep: Vec<&Item> = rows.iter().filter(|i| i.group == Group::CanGo).collect();
    assert_eq!(sweep.iter().map(|i| &i.key).collect::<Vec<_>>(), [&at(&w)]);
    let plan = plan::clear(&world, &sweep, Choices::default());
    assert_eq!(plan.steps[0].branch_that_stays(), Some("wip/ghosty"));
    assert_eq!(plan.steps[0].keeps, None);

    lab.run(&plan)[0].as_ref().unwrap();
    assert_eq!(git::linked(&lab.main.join(".git")).unwrap(), []);
    assert_eq!(lab.sha("wip/ghosty"), sha);
    assert!(sha.is_some());
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert_eq!(git_at(&w, &["symbolic-ref", "HEAD"]), "refs/heads/wip/ghosty");
}

#[test]
fn links_are_not_followed() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let precious = lab.dir.join("precious");
    write(&precious.join("work"), "x");
    symlink(&precious, w.join("node_modules")).unwrap();
    fs::create_dir(w.join("target")).unwrap();
    symlink(&precious, w.join("target/out")).unwrap();
    symlink("..", w.join("up")).unwrap();
    lab.clear(&[&w]);
    assert_eq!(fs::read_to_string(precious.join("work")).unwrap(), "x");
    assert!(lab.main.join("src/a.rs").exists());
}

fn is_root() -> bool {
    // SAFETY: a plain system call.
    unsafe { libc::geteuid() == 0 }
}

fn give_to(path: &Path, user: &str) {
    if is_root() {
        assert!(Command::new("chown").args(["-R", user]).arg(path).status().unwrap().success());
    }
}

/// Do something without the rights of root, for whom no folder is closed.
fn as_nobody<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let root = is_root();
    let thread = std::thread::spawn(move || {
        #[cfg(target_os = "linux")]
        if root {
            // SAFETY: no pointers. Called like this, and not through libc's own
            // function, it is about this thread only.
            assert_eq!(unsafe { libc::syscall(libc::SYS_setresuid, -1, 65534, -1) }, 0);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = root;
        work()
    });
    thread.join().unwrap()
}

#[test]
fn read_only_folders_are_deleted() {
    let lab = Lab::new();
    let top = lab.dir.join("open/mod");
    write(&top.join("cache/pkg@v1/file.go"), "x");
    give_to(&lab.dir.join("open"), "65534");
    chmod(&top.join("cache/pkg@v1/file.go"), 0o444);
    chmod(&top.join("cache/pkg@v1"), 0o555);
    chmod(&top.join("cache"), 0o000);
    let here = top.clone();
    let gone = as_nobody(move || {
        fs::remove_dir_all(&here).expect_err("this is what the test is about");
        (folder::obstacle(&here), folder::delete(&here).map_err(|e| e.to_string()))
    });
    assert_eq!(gone, (None, Ok(())));
    assert!(!top.exists());
}

/// Docker leaves such files behind.
#[test]
fn files_of_another_user_are_noticed_before_anything_is_deleted() {
    if !is_root() {
        return;
    }
    let lab = Lab::new();
    let top = lab.dir.join("open/w");
    write(&top.join("data/pg/base"), "x");
    write(&top.join("data/empty/x"), "x");
    give_to(&lab.dir.join("open"), "65534");
    give_to(&top.join("data/pg"), "0");
    fs::remove_file(top.join("data/empty/x")).unwrap();
    give_to(&top.join("data/empty"), "0");
    let here = top.clone();
    let why = as_nobody(move || folder::obstacle(&here));
    assert_eq!(why.as_deref(), Some("data/pg belongs to another user"));
    // An empty one is no obstacle: it only takes the folder it is in.
    give_to(&top.join("data/pg"), "65534");
    let here = top.clone();
    assert_eq!(as_nobody(move || (folder::obstacle(&here), folder::delete(&here).is_err())), (None, false));
}

#[test]
fn a_leftover_from_a_crash_is_cleaned_up_and_nothing_else() {
    let lab = Lab::new();
    let (w, v) = (lab.worktree("w"), lab.worktree("v"));
    write(&w.join("new.rs"), "x");
    let before = state(&w);
    // The power goes out right after the folder was moved.
    let trash = lab.keep(&w, "wip/w").trash().unwrap();
    fs::rename(&w, &trash).unwrap();
    let mut similar = trash.clone().into_os_string();
    similar.push("0");
    let not_ours = [PathBuf::from(similar), lab.dir.join(".cure-trash-mine")];
    not_ours.iter().for_each(|dir| write(&dir.join("x"), "x"));

    lab.clear(&[&v]);
    assert!(!trash.exists());
    assert_eq!(git::linked(&lab.main.join(".git")).unwrap(), []);
    assert!(not_ours.iter().all(|dir| dir.join("x").exists()));
    assert_eq!(lab.restore().names, ["v"]);
    let restored = lab.restore();
    assert_eq!((restored.names, restored.problems), (vec!["w".to_owned()], vec![]));
    assert_same(&state(&w), &before);
}

/// Whatever is offered comes back, and nothing else does.
fn assert_offers(lab: &Lab, names: &[&str]) {
    let offered = last_in(&lab.undo).map(|l| l.names).unwrap_or_default();
    assert_eq!(offered, names);
    match restore_in(&lab.undo) {
        Ok(restored) => assert_eq!((restored.names, restored.problems), (offered, vec![])),
        Err(why) => assert_eq!((names.len(), why.as_str()), (0, "There is nothing to bring back.")),
    }
}

#[test]
fn after_a_crash_undo_offers_what_was_removed() {
    let lab = Lab::new();
    let (a, b) = (lab.worktree("a"), lab.worktree("b"));
    write(&a.join("new"), "x");
    write(&b.join("new"), "x");
    let (state_a, state_b) = (state(&a), state(&b));
    let mut world = lab.world();
    world.units = vec![unit(1, "vite", Kind::Server, &b)];
    lab.crash(&plan_of(&world, &[at(&a), at(&b)]));
    assert!(!a.exists() && b.exists());

    assert_offers(&lab, &["a"]);
    assert_same(&state(&a), &state_a);
    assert_same(&state(&b), &state_b);
    assert_offers(&lab, &[]);
    lab.assert_no_traces();
}

/// What was not removed is not brought back a second time, even if it is not as
/// it was any more.
#[test]
fn work_goes_on_after_a_crash() {
    let lab = Lab::new();
    let (a, b) = (lab.worktree("a"), lab.worktree("b"));
    lab.clear(&[&a]);
    lab.crash(&plan_with(&lab, &b, &[("vite", Kind::Server)]));
    commit(&b, "more");
    write(&b.join("new"), "x");
    let before = state(&b);

    assert_offers(&lab, &["a"]);
    assert_same(&state(&b), &before);
    assert_eq!(entries(b.parent().unwrap()).iter().filter(|n| n.starts_with('b')).count(), 1);
    assert_offers(&lab, &[]);
    lab.assert_no_traces();
}

/// The end can come between any two of the things that removing a worktree takes.
#[test]
fn a_crash_while_removing_can_be_undone() {
    for done in 0..=3 {
        let lab = Lab::new();
        let w = lab.worktree("w");
        write(&w.join("new"), "x");
        let (before, sha) = (state(&w), lab.sha("wip/w").unwrap());
        let (repo, keeping) = (lab.repo(), lab.keep(&w, "wip/w"));
        if done > 0 {
            fs::rename(&w, keeping.trash().unwrap()).unwrap();
        }
        if done > 1 {
            super::git::delete_branches(&repo.id, &[("wip/w".into(), sha.clone())]).unwrap();
        }
        if done > 2 {
            undo::forget_worktree(&repo.id, &w).unwrap();
        }
        drop(keeping);

        assert_offers(&lab, if done > 0 { &["w"] } else { &[] });
        assert_same(&state(&w), &before);
        assert_eq!(lab.sha("wip/w"), Some(sha));
        assert_offers(&lab, &[]);
    }
}

#[test]
fn a_crash_before_deleting_branches_offers_nothing() {
    let lab = Lab::new();
    lab.git(&["branch", "one"]);
    lab.git(&["branch", "two"]);
    let sha = lab.sha("one").unwrap();
    let branches = [("one".to_owned(), sha.clone()), ("two".to_owned(), sha.clone())];
    let keep = || Keeping::begin_in(&lab.undo).unwrap().branches(&lab.repo(), &branches).unwrap();
    keep();
    commit(&lab.main, "more");
    lab.git(&["branch", "-f", "two"]);
    let moved = lab.sha("two");
    assert_offers(&lab, &[]);
    assert_eq!((lab.sha("one"), lab.sha("two"), lab.sha("two-restored")), (Some(sha.clone()), moved, None));

    // Git deletes them together, but not at the same moment.
    lab.git(&["branch", "-f", "two", &sha]);
    keep();
    lab.git(&["branch", "-D", "one"]);
    assert_offers(&lab, &["2 branches of shop"]);
    assert_eq!((lab.sha("one"), lab.sha("two")), (Some(sha.clone()), Some(sha)));
}

/// Cleaning up takes the folder away that shows how far the run got.
#[test]
fn what_a_crash_left_is_offered_after_cleaning_up_too() {
    let lab = Lab::new();
    let (w, v) = (lab.worktree("w"), lab.worktree("v"));
    write(&w.join("new"), "x");
    fs::rename(&w, lab.keep(&w, "wip/w").trash().unwrap()).unwrap();
    undo::forget_worktree(&lab.main.join(".git"), &w).unwrap();
    lab.git(&["worktree", "add", "-q", w.to_str().unwrap(), "wip/w"]);
    lab.clear(&[&v]);
    lab.assert_no_trash();
    assert_offers(&lab, &["v"]);
    assert_eq!(last_in(&lab.undo).unwrap().names, ["w"]);
    lab.restore();
    assert!(w.with_file_name("w-restored").join("new").exists());
}

/// An agent likes to use the same name again.
#[test]
fn a_new_worktree_in_the_old_place_does_not_hide_what_was_cleared() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    write(&w.join("new"), "x");
    lab.clear(&[&w]);
    lab.worktree("w");
    assert_eq!(last_in(&lab.undo).unwrap().names, ["w"]);
    let restored = lab.restore();
    assert_eq!((restored.names, restored.problems.len()), (vec!["w".to_owned()], 2));
    let new = w.with_file_name("w-restored");
    assert!(new.join("new").exists() && !w.join("new").exists());
    // Its branch is where it was, but somebody else is on it.
    assert_eq!(git_at(&new, &["symbolic-ref", "HEAD"]), "refs/heads/wip/w-restored");
}

// ------------------------------------------------------------------- branches

/// The row counts and names them. What is deleted is exactly that.
#[test]
fn only_the_branches_of_the_row_are_deleted() {
    let old = |name: &str, landed: Landed, days: i64| Branch {
        landed,
        last_commit: NOW - days * DAY,
        ..branch(name, name)
    };
    let repo = Repo {
        id: "/shop/.git".into(),
        name: "shop".into(),
        main: "/shop".into(),
        base: "main".into(),
        branches: vec![
            old("fix-cart", Landed::Merged, 9),
            old("search", Landed::Squashed, 12),
            old("this-morning", Landed::Merged, 0),
            old("not-begun", Landed::Nothing, 9),
            old("half-done", Landed::Open { ahead: 2 }, 90),
            old("unclear", Landed::Unknown, 90),
            old("develop", Landed::Merged, 9),
            old("release/1.0", Landed::Merged, 90),
        ],
        ..Repo::default()
    };
    let world = World { now: NOW, repos: vec![repo], ..World::default() };
    let rows = triage::items(&world, &Policy::default());
    let [row] = rows.as_slice() else { panic!("{rows:?}") };
    let plan = plan::clear(&world, &[row], Choices::default());
    let What::DeleteBranches { branches, .. } = &plan.steps[0].what else { panic!("{plan:?}") };
    let names: Vec<&str> = branches.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["fix-cart", "search"]);
    assert_eq!(row.name, format!("{} branches", names.len()));
    assert_eq!(plan.headline(), "Delete 2 merged branches?");
}

#[test]
fn branches_are_deleted_and_come_back() {
    let lab = Lab::new();
    for name in ["one", "two/three", "über"] {
        lab.git(&["branch", name]);
        lab.git(&["config", &format!("branch.{name}.remote"), "origin"]);
    }
    lab.git(&["config", "branch.one.two.remote", "of another branch"]);
    let settings = || {
        let all = lab.git(&["config", "--local", "--list"]);
        let mut lines: Vec<String> = all.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    };
    let before = (lab.git(&["for-each-ref"]), settings());
    let results = lab.run(&lab.plan_for_branches());
    assert_eq!(results, [Ok(Freed { disk: 0, memory: 0, undoable: true })]);
    assert_eq!(lab.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"]), "main");
    try_git(&lab.main, &["config", "branch.one.remote"]).unwrap_err();
    lab.git(&["config", "branch.one.two.remote"]);
    assert_eq!(last_in(&lab.undo).unwrap().names, ["3 branches of shop"]);
    assert_eq!(lab.restore().problems, Vec::<String>::new());
    assert_eq!((lab.git(&["for-each-ref"]), settings()), before);
    lab.assert_no_traces();
}

#[test]
fn a_branch_that_moved_is_kept_and_so_are_its_neighbours() {
    let lab = Lab::new();
    lab.git(&["branch", "done"]);
    lab.git(&["branch", "moving"]);
    let plan = lab.plan_for_branches();
    commit(&lab.main, "new.rs");
    lab.git(&["branch", "-f", "moving"]);
    let results = lab.run(&plan);
    assert_eq!(results, [Err("the branch moving has moved since you looked".into())]);
    assert!(lab.sha("done").is_some() && lab.sha("moving") == lab.sha("main"));
    lab.assert_no_traces();
    // Also if it moves at the last moment: git itself refuses, all or nothing.
    let old = lab.sha("done").unwrap();
    let both = [("done".to_owned(), old.clone()), ("moving".to_owned(), old)];
    git::delete_branches(&lab.main.join(".git"), &both).unwrap_err();
    assert!(lab.sha("done").is_some() && lab.sha("moving").is_some());
}

#[test]
fn a_branch_in_use_is_never_deleted() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    commit(&w, "src/a.rs");
    commit(&lab.main, "other.rs");
    let only = |name: &str| {
        let mut world = lab.world();
        world.repos[0].branches = vec![branch(name, &lab.sha(name).unwrap())];
        plan_of(&world, &[lab.branches()])
    };
    let in_use = Err(format!("the branch wip/w is in use in {}", w.display()));
    // Checked out in a worktree that has appeared since.
    assert_eq!(lab.run(&only("wip/w")), std::slice::from_ref(&in_use));
    // Being rebased: HEAD is on no branch then.
    git_at(&w, &["-c", "sequence.editor=echo break >", "rebase", "-q", "-i", "main"]);
    try_git(&w, &["symbolic-ref", "-q", "HEAD"]).unwrap_err();
    assert_eq!(lab.run(&only("wip/w")), [in_use]);
    // The base branch, should it ever get into a plan.
    lab.git(&["checkout", "-q", "--detach"]);
    let mut plan = only("wip/w");
    if let What::DeleteBranches { branches, .. } = &mut plan.steps[0].what {
        *branches = vec![("main".into(), lab.sha("main").unwrap())];
    }
    assert_eq!(lab.run(&plan), [Err("main is what everything is merged into".into())]);
    lab.assert_no_traces();
}

#[test]
fn a_worktree_does_not_take_a_long_lived_branch_with_it() {
    let lab = Lab::new();
    let w = lab.dir.join("w");
    lab.git(&["worktree", "add", "-q", "-b", "develop", w.to_str().unwrap()]);
    let plan = lab.plan_for(&[&w]);
    assert_eq!(plan.steps[0].branch_that_stays(), Some("develop"));
    lab.clear(&[&w]);
    assert!(!w.exists() && lab.sha("develop").is_some());
    lab.restore();
    assert_eq!(git_at(&w, &["symbolic-ref", "HEAD"]), "refs/heads/develop");
}

#[test]
fn a_bare_repo_keeps_its_own_branch() {
    let lab = Lab::new();
    lab.git(&["branch", "other"]);
    let bare = lab.dir.join("bare.git");
    git_at(&lab.dir, &["clone", "-q", "--bare", "shop", "bare.git"]);
    assert_eq!(git::users_of(&bare, "main").unwrap(), std::slice::from_ref(&bare));
    assert_eq!(git::users_of(&bare, "other").unwrap(), Vec::<PathBuf>::new());

    let w = lab.dir.join("w");
    git_at(&bare, &["worktree", "add", "-q", w.to_str().unwrap(), "other"]);
    write(&w.join("new.rs"), "x");
    let repo = Repo { id: bare.clone(), main: bare, bare: true, base: "main".into(), ..Repo::default() };
    let world = World { worktrees: vec![inspect(&repo, &w).unwrap()], repos: vec![repo], ..World::default() };
    let before = state(&w);
    let plan = plan_of(&world, &[at(&w)]);
    lab.run(&plan)[0].as_ref().unwrap();
    assert!(!w.exists());
    lab.restore();
    assert_same(&state(&w), &before);
}

// --------------------------------------------------------------- build folders

fn delete_builds(lab: &Lab, dirs: &[&Path]) -> Plan {
    let dirs = dirs.iter().map(|path| BuildDir {
        path: path.to_path_buf(),
        name: path.strip_prefix(&lab.main).unwrap_or(path).display().to_string(),
        bytes: 1000,
        touched: 0,
    });
    let what = What::DeleteBuilds { root: lab.main.clone(), dirs: dirs.collect() };
    let step = Step { disk: 3000, ..plan::step(&Key::Builds(lab.main.clone()), "shop", what) };
    Plan { steps: vec![step], stays: vec![] }
}

#[test]
fn build_folders_are_deleted_and_the_checkout_stays() {
    let lab = Lab::new();
    let (target, modules) = (lab.main.join("target"), lab.main.join("web/node_modules"));
    write(&target.join("debug/x"), "x");
    write(&modules.join("y"), "y");
    write(&lab.main.join("new.rs"), "x");
    // The one that is gone already brings nothing back.
    let results = lab.run(&delete_builds(&lab, &[&target, &modules, &lab.main.join("dist")]));
    assert_eq!(results, [Ok(Freed { disk: 2000, memory: 0, undoable: false })]);
    assert!(!target.exists() && !modules.exists());
    assert!(lab.main.join("new.rs").exists() && lab.main.join("web").exists());
    assert!(last_in(&lab.undo).is_none());
}

#[test]
fn a_build_folder_has_to_be_one() {
    let lab = Lab::new();
    let target = lab.main.join("target");
    write(&target.join("x"), "x");
    let fails = |dir: &Path, why: &str| {
        let results = lab.run(&delete_builds(&lab, &[&target, dir]));
        assert!(matches!(&results[..], [Err(e)] if e.contains(why)), "{results:?}");
        assert!(target.join("x").exists() && dir.exists());
    };
    let precious = lab.dir.join("precious");
    write(&precious.join("dist/x"), "x");
    symlink(&precious, lab.main.join("node_modules")).unwrap();
    symlink(&precious, lab.main.join("web")).unwrap();
    fails(&lab.main.join("node_modules"), "is not a folder any more");
    fails(&lab.main.join("web/dist"), "is not inside the checkout");
    fails(&precious, "is not inside the checkout");
    fails(&lab.main, "is not inside the checkout");
    fails(&lab.main.join("src/../../precious"), "is not inside the checkout");
    fails(&lab.main.join("src"), "git keeps track of files in src");
    fails(&lab.main.join(".git"), "there is a git repository in .git");
    let inner = lab.main.join("vendored/w");
    lab.git(&["worktree", "add", "-q", inner.to_str().unwrap()]);
    fails(&lab.main.join("vendored"), "vendored/w is a git repository with work");
    let results = lab.run_with(&delete_builds(&lab, &[&target]), &|_, _| Some("zsh".into()), &|_| Ok(()));
    assert_eq!(results, [Err("zsh is in target".into())]);
    lab.git(&["init", "-q", "build"]);
    fails(&lab.main.join("build"), "there is a git repository in build");
    lab.git(&["init", "-q", "out/clone"]);
    fails(&lab.main.join("out"), "out/clone is a git repository with work");
}

#[test]
fn a_build_folder_with_other_case_tracked_file_is_kept() {
    let lab = Lab::new();
    write(&lab.main.join("Target/user.txt"), "keep me");
    lab.git(&["add", "-f", "--", "Target/user.txt"]);
    lab.git(&["commit", "-q", "-m", "track Target"]);
    if fs::symlink_metadata(lab.main.join("target")).is_err() {
        // Case-sensitive filesystem: verify exact tracked folder is still refused.
        let results = lab.run(&delete_builds(&lab, &[&lab.main.join("Target")]));
        assert!(matches!(&results[..], [Err(e)] if e.contains("git keeps track of files")), "{results:?}");
        return;
    }
    fs::rename(lab.main.join("Target"), lab.main.join("target-tmp")).unwrap();
    fs::rename(lab.main.join("target-tmp"), lab.main.join("target")).unwrap();
    let target = lab.main.join("target");
    let results = lab.run(&delete_builds(&lab, &[&target]));
    assert!(matches!(&results[..], [Err(e)] if e.contains("git keeps track of files")), "{results:?}");
    assert_eq!(fs::read_to_string(target.join("user.txt")).unwrap(), "keep me");
}

#[test]
fn symlinked_worktree_gitdir_matches_canonical_and_forgets_cleanly() {
    let lab = Lab::new();
    let real = lab.dir.join("real");
    let alias = lab.dir.join("alias");
    fs::create_dir(&real).unwrap();
    symlink(&real, &alias).unwrap();

    let via_alias = alias.join("w");
    let canonical = real.join("w");
    lab.git(&["worktree", "add", "-q", "-b", "wip/via-link", canonical.to_str().unwrap()]);
    let repo_id = lab.main.join(".git");
    // Simulate a repo whose `gitdir` recorded a symlinked path (such as `/tmp/...` on macOS).
    write(&repo_id.join("worktrees/w/gitdir"), &format!("{}\n", via_alias.join(".git").display()));

    let linked = git::linked(&repo_id).unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].path, canonical);
    assert_eq!(linked[0].recorded, via_alias);
    assert_eq!(git::users_of(&repo_id, "wip/via-link").unwrap(), std::slice::from_ref(&canonical));

    // After the folder is moved to trash, `forget_worktree` still removes git's record.
    let trash = real.join(".cure-trash-test");
    fs::rename(&canonical, &trash).unwrap();
    undo::forget_worktree(&repo_id, &canonical).unwrap();
    assert_eq!(git::linked(&repo_id).unwrap(), []);
    let _ = fs::remove_dir_all(&trash);

    // Full clear + restore flow through `Lab`.
    let via_alias2 = alias.join("w2");
    let canonical2 = real.join("w2");
    lab.git(&["worktree", "add", "-q", "-b", "wip/via-link2", canonical2.to_str().unwrap()]);
    write(&repo_id.join("worktrees/w2/gitdir"), &format!("{}\n", via_alias2.join(".git").display()));
    write(&canonical2.join("note.txt"), "kept");
    lab.clear(&[&canonical2]);
    assert!(!canonical2.exists());
    assert_eq!(git::linked(&repo_id).unwrap(), []);
    lab.restore();
    assert_eq!(fs::read_to_string(canonical2.join("note.txt")).unwrap(), "kept");
}

#[test]
fn forget_worktree_refuses_symlink_to_another_worktree_and_duplicates() {
    let lab = Lab::new();
    let w1 = lab.worktree("w1");
    let w2 = lab.worktree("w2");
    write(&w2.join("precious.txt"), "keep me");

    let repo_id = lab.main.join(".git");
    let linked_w1 = undo::admin_of(&lab.repo(), &w1).unwrap();

    // Move w1 to trash, then replace w1's old path with a symlink to w2.
    let trash = lab.dir.join(".cure-trash-w1");
    fs::rename(&w1, &trash).unwrap();
    symlink(&w2, &w1).unwrap();

    // Neither forget path may follow the symlink or touch w2.
    undo::forget_worktree(&repo_id, &w1).unwrap_err();
    undo::forget_worktree_recorded(&repo_id, &linked_w1).unwrap_err();
    assert_eq!(fs::read_to_string(w2.join("precious.txt")).unwrap(), "keep me");
    assert!(git::linked(&repo_id).unwrap().iter().any(|l| l.path == w2));

    // Once the symlink is gone, forgetting w1 succeeds and leaves w2 intact.
    fs::remove_file(&w1).unwrap();
    undo::forget_worktree_recorded(&repo_id, &linked_w1).unwrap();
    assert_eq!(fs::read_to_string(w2.join("precious.txt")).unwrap(), "keep me");
    assert_eq!(
        git::linked(&repo_id).unwrap().into_iter().map(|l| l.path).collect::<Vec<_>>(),
        vec![w2.clone()]
    );

    // Duplicate worktree records for the same path are rejected.
    write(&repo_id.join("worktrees/dup/gitdir"), &format!("{}\n", w2.join(".git").display()));
    undo::admin_of(&lab.repo(), &w2).unwrap_err();
    let _ = fs::remove_dir_all(&trash);
}

// --------------------------------------------------------------- bringing back

#[test]
fn a_place_that_is_taken_is_left_alone() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    commit(&w, "one.rs");
    write(&w.join("two.rs"), "x");
    let (sha, before) = (lab.sha("wip/w").unwrap(), state(&w));
    lab.clear(&[&w]);
    write(&w.join("somebody"), "moved in");
    lab.git(&["branch", "wip/w"]);
    let restored = lab.restore();
    let new = lab.dir.join("w-restored");
    let expected = [
        format!("w is at {} now. Its old place is taken.", new.display()),
        "w is on the branch wip/w-restored now. wip/w is taken.".into(),
    ];
    assert_eq!(restored.problems, expected);
    assert_eq!(fs::read_to_string(w.join("somebody")).unwrap(), "moved in");
    assert_eq!(lab.sha("wip/w"), lab.sha("main"));
    assert_eq!(lab.sha("wip/w-restored"), Some(sha));
    assert_eq!(state(&new).status, before.status);
    lab.assert_no_traces();
}

/// Somebody makes a worktree just when undo is about to do so in the same place.
#[test]
fn a_worktree_that_appears_in_the_old_place_is_left_alone() {
    let is_first = || {
        let lab = Lab::new();
        let w = lab.worktree("w");
        lab.clear(&[&w]);
        let branch = lab.main.join(".git/refs/heads/wip/w");
        let begun = Instant::now();
        let appears = || {
            while !branch.exists() {
                assert!(begun.elapsed() < Duration::from_secs(10), "undo has not begun");
            }
            let first = fs::create_dir(&w).is_ok();
            if first {
                write(&w.join(".git"), "gitdir: elsewhere");
                write(&w.join("work"), "x");
            }
            first
        };
        let first = std::thread::scope(|s| {
            let other = s.spawn(appears);
            let restored = restore_in(&lab.undo);
            other.join().unwrap() && restored.is_err()
        });
        if first {
            assert!(w.join("work").exists());
            assert_eq!(last_in(&lab.undo).unwrap().names, ["w"]);
        }
        first
    };
    assert!((0..50).any(|_| is_first()), "git was always faster");
}

#[test]
fn branches_whose_names_are_taken_come_back_under_another() {
    let lab = Lab::new();
    for name in ["topic", "same", "group"] {
        lab.git(&["branch", name]);
    }
    let old = lab.sha("topic");
    lab.run(&lab.plan_for_branches())[0].as_ref().unwrap();
    commit(&lab.main, "new.rs");
    lab.git(&["branch", "topic"]);
    lab.git(&["branch", "same", "HEAD~"]);
    // While this exists, there cannot be a branch `group`.
    lab.git(&["branch", "group/one"]);
    let mut problems = lab.restore().problems;
    problems.sort();
    let expected =
        ["group came back as group-restored. group is taken.", "topic came back as topic-restored. topic is taken."];
    assert_eq!(problems, expected);
    assert_eq!(lab.sha("topic"), lab.sha("main"));
    for name in ["topic-restored", "group-restored", "same"] {
        assert_eq!(lab.sha(name), old, "{name}");
    }
    assert_eq!(lab.sha("same-restored"), None);
}

#[test]
fn undo_goes_back_one_clearing_at_a_time() {
    let lab = Lab::new();
    let (a, b) = (lab.worktree("a"), lab.worktree("b"));
    const NOTHING: &str = "There is nothing to bring back.";
    assert!(last_in(&lab.undo).is_none());
    assert_eq!(restore_in(&lab.undo).unwrap_err(), NOTHING);
    assert!(!lab.undo.exists());
    lab.clear(&[&a]);
    lab.clear(&[&b]);
    assert_eq!(last_in(&lab.undo).unwrap().names, ["b"]);
    assert_eq!(lab.restore().names, ["b"]);
    assert_eq!(last_in(&lab.undo).unwrap().names, ["a"]);
    assert_eq!(lab.restore().names, ["a"]);
    assert_eq!(restore_in(&lab.undo).unwrap_err(), NOTHING);
    lab.assert_no_traces();
}

#[test]
fn a_failed_undo_can_be_tried_again() {
    let lab = Lab::new();
    let (a, b) = (lab.worktree("group/a"), lab.worktree("b"));
    write(&a.join("new.rs"), "x");
    write(&a.join(".env"), "x");
    let before = (state(&a), state(&b));
    lab.clear(&[&a, &b]);
    fs::remove_dir_all(lab.dir.join("group")).unwrap();
    write(&lab.dir.join("group"), "a file in the way");
    let restored = lab.restore();
    assert_eq!(restored.names, ["b"]);
    assert!(restored.problems[0].starts_with("a did not come back: "), "{:?}", restored.problems);
    assert_eq!(lab.sha("wip/group/a"), None);
    assert_eq!(last_in(&lab.undo).unwrap().names, ["a"]);
    restore_in(&lab.undo).unwrap_err();

    // Filling it fails half way.
    fs::remove_file(lab.dir.join("group")).unwrap();
    let batch = lab.batches().pop().unwrap();
    let (copy, aside) = (batch.join("0/files/.env"), batch.join("aside"));
    fs::rename(&copy, &aside).unwrap();
    let why = restore_in(&lab.undo).unwrap_err();
    assert!(why.contains(".env"), "{why}");
    assert!(!a.exists());
    assert_eq!(git::linked(&lab.main.join(".git")).unwrap().len(), 1);
    assert_eq!(lab.sha("wip/group/a"), None);

    fs::rename(&aside, &copy).unwrap();
    assert_eq!(lab.restore().names, ["a"]);
    assert_eq!((state(&a), state(&b)), before);
    lab.assert_no_traces();
}

#[test]
fn only_old_batches_are_let_go() {
    let lab = Lab::new();
    let (old, recent, new) = (lab.worktree("old"), lab.worktree("recent"), lab.worktree("new"));
    let age_last = |days: i64| {
        let file = lab.batches().pop().unwrap().join("record.json");
        let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        record["when"] = (record["when"].as_i64().unwrap() - days * DAY).into();
        fs::write(file, record.to_string()).unwrap();
    };
    lab.clear(&[&old]);
    age_last(31);
    lab.clear(&[&recent]);
    assert_eq!(lab.batches().len(), 1);
    age_last(29);
    // Neither is a batch. The second one is what a crash can leave.
    fs::create_dir(lab.undo.join("notes")).unwrap();
    fs::create_dir(lab.undo.join("1700000000000-1")).unwrap();
    lab.clear(&[&new]);
    assert_eq!(lab.batches().len(), 3);
    assert!(lab.undo.join("notes").exists() && !lab.undo.join("1700000000000-1").exists());
    assert_eq!(lab.git(&["for-each-ref", "refs/cure"]).lines().count(), 2);
    assert_eq!(lab.restore().names, ["new"]);
    assert_eq!(lab.restore().names, ["recent"]);
}

#[test]
fn a_repo_that_is_not_there_does_not_block_undo() {
    let (lab, other) = (Lab::new(), Lab::new());
    let (w, v) = (lab.worktree("w"), other.worktree("v"));
    lab.clear(&[&w]);
    let plan = other.plan_for(&[&v]);
    lab.run(&plan)[0].as_ref().unwrap();
    let away = other.dir.join("away");
    fs::rename(&other.main, &away).unwrap();
    assert_eq!(last_in(&lab.undo).unwrap().names, ["w"]);
    assert_eq!(lab.restore().names, ["w"]);
    // Its disk is attached again.
    fs::rename(&away, &other.main).unwrap();
    assert_eq!(lab.restore().names, ["v"]);
    assert!(v.exists());
}

#[test]
fn undo_waits_for_a_clearing_to_end() {
    let lab = Lab::new();
    let w = lab.worktree("w");
    let keeping = Keeping::begin_in(&lab.undo).unwrap();
    assert!(restore_in(&lab.undo).unwrap_err().starts_with("Something is being cleared"));
    // Two at a time are fine.
    lab.clear(&[&w]);
    drop(keeping);
    assert_eq!(lab.restore().names, ["w"]);
}

#[test]
fn pinning() {
    let lab = Lab::new();
    let w = lab.worktree("-w");
    let pinned = || inspect(&lab.repo(), &w).unwrap().pinned;
    for _ in 0..2 {
        pin(&lab.main, &w, true).unwrap();
        assert_eq!(pinned().as_deref(), Some(""));
    }
    for _ in 0..2 {
        pin(&lab.main, &w, false).unwrap();
        assert_eq!(pinned(), None);
    }
    pin(&lab.main, &lab.dir.join("nope"), true).unwrap_err();
}

#[test]
fn copies_are_kept_in_the_state_folder() {
    // Only how it ends: the environment belongs to all tests at once.
    assert!(undo::state_dir().unwrap().ends_with("cure/undo"));
}
