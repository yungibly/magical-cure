//! The engine on a made-up machine. The gates make the bad moments happen on purpose.

use super::*;
use crate::model::{Branch, BuildDir, Freed, Kind, Landed, Outcome, Step};
use crate::triage::tests::{main_checkout, repo, unit, worktree};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// Lets nobody through until it is opened, and tells how many have come.
#[derive(Default)]
struct Gate {
    state: Mutex<(usize, bool)>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        self.changed.notify_all();
        drop(self.changed.wait_while(state, |s| !s.1).unwrap());
    }
    fn wait_for_somebody(&self) {
        let state = self.state.lock().unwrap();
        drop(self.changed.wait_while(state, |s| s.0 == 0).unwrap());
    }
    fn open(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

#[derive(Default)]
struct Made {
    repos: Mutex<Vec<(Repo, Vec<Worktree>)>>,
    units: Mutex<Vec<Unit>>,
    inspected: AtomicUsize,
    discovering: AtomicUsize,
    discovered: AtomicUsize,
    /// Holds up a result that has already been read.
    inspect_gate: Mutex<Option<Arc<Gate>>>,
    discover_gate: Mutex<Option<Arc<Gate>>>,
    measure_gate: Mutex<Option<Arc<Gate>>>,
    step_gate: Mutex<Option<Arc<Gate>>>,
}

impl Eyes for Arc<Made> {
    fn sampler(&self) -> Sample {
        let made = self.clone();
        Box::new(move || (made.units.lock().unwrap().clone(), Machine::default()))
    }
    fn free_space(&self, _: &Path, machine: &mut Machine) {
        machine.disk_total = 100;
    }
    fn discover(&self, scope: &Scope, _: &[PathBuf], found: &mut dyn FnMut(PathBuf)) {
        assert_eq!(self.discovering.fetch_add(1, SeqCst), 0, "two passes at once");
        self.discovered.fetch_add(1, SeqCst);
        let ids: Vec<PathBuf> = self.repos.lock().unwrap().iter().map(|(r, _)| r.id.clone()).collect();
        for id in ids {
            if match scope {
                Scope::Everywhere => true,
                Scope::Only(folders) => folders.iter().any(|f| id.starts_with(f)),
            } {
                found(id);
            }
        }
        let gate = self.discover_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.pass();
        }
        self.discovering.fetch_sub(1, SeqCst);
    }
    fn inspect(&self, id: &Path, _: Epoch) -> Option<(Repo, Vec<Worktree>)> {
        self.inspected.fetch_add(1, SeqCst);
        assert!(!id.starts_with("/code/cursed"), "on purpose");
        let seen = self.repos.lock().unwrap().iter().find(|(r, _)| r.id == id).cloned();
        let gate = self.inspect_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.pass();
        }
        seen.map(|(repo, mut worktrees)| {
            worktrees.iter_mut().for_each(|w| w.disk = None);
            // Each time it gets to know one more branch.
            for (repo, _) in self.repos.lock().unwrap().iter_mut().filter(|(r, _)| r.id == id) {
                if let Some(b) = repo.branches.iter_mut().find(|b| b.landed == Landed::Unknown && b.last_commit > 0) {
                    b.landed = Landed::Merged;
                }
            }
            (repo, worktrees)
        })
    }
    fn measure(&self, checkout: &Path, worktrees: &[PathBuf]) -> Disk {
        assert!(!checkout.ends_with("b") || self.repos.lock().unwrap().len() == 1, "on purpose");
        let gate = self.measure_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.pass();
        }
        let build = BuildDir { path: checkout.join("target"), name: "target".into(), bytes: 30, touched: 1 };
        let nested = worktrees.iter().filter(|w| *w != checkout && w.starts_with(checkout)).count();
        Disk { total: 100 + nested as u64, builds: vec![build], repos: vec![] }
    }
    fn run(&self, plan: &Plan, send: &mut dyn FnMut(Update)) {
        for step in &plan.steps {
            send(Update::Clearing(step.key.clone()));
            let gate = self.step_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.pass();
            }
            if let What::RemoveWorktree { worktree, .. } = &step.what {
                for (_, worktrees) in self.repos.lock().unwrap().iter_mut() {
                    worktrees.retain(|w| w.path != worktree.path);
                }
            }
            send(Update::Cleared(Outcome {
                key: step.key.clone(),
                name: step.name.clone(),
                result: Ok(Freed::default()),
            }));
        }
        send(Update::Done);
    }
}

fn shop() -> Arc<Made> {
    let made = Arc::new(Made::default());
    made.repos.lock().unwrap().push((
        repo("shop"),
        vec![main_checkout("shop"), worktree("a"), worktree("b")],
    ));
    made
}

fn engine(made: &Arc<Made>, scope: Scope) -> Engine {
    Engine::with(Box::new(made.clone()), scope, true)
}

/// Only the shared part: nothing happens unless the test does it.
fn bare(made: &Arc<Made>) -> (Arc<Shared>, Receiver<Update>) {
    let (shared, updates) = Shared::new(Box::new(made.clone()), Scope::Everywhere);
    (Arc::new(shared), updates)
}

fn say(update: &Update) -> String {
    match update {
        Update::Repo(repo, worktrees) => {
            let names: Vec<&str> = worktrees.iter().map(|w| w.name.as_str()).collect();
            format!("repo {}: {}", repo.name, names.join(" "))
        }
        Update::RepoGone(_) => "repo gone".into(),
        Update::Looked => "looked".into(),
        Update::Disk(path, disk) => {
            format!("disk {}: {}", path.file_name().unwrap().to_string_lossy(), disk.total)
        }
        Update::Running(units, _) => format!("running {}", units.len()),
        Update::Clearing(_) => "clearing".into(),
        Update::Cleared(o) => format!("cleared {}", o.name),
        Update::Done => "done".into(),
        Update::Undone(_) => "undone".into(),
    }
}

fn all(updates: &Receiver<Update>) -> Vec<String> {
    updates.try_iter().map(|u| say(&u)).collect()
}

/// Everything until (and with) the first update that reads like this.
fn until(engine: &mut Engine, last: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let start = Instant::now();
    while seen.last().is_none_or(|l| l != last) {
        assert!(start.elapsed() < Duration::from_secs(10), "no {last:?} after {seen:?}");
        seen.extend(engine.next(Duration::from_millis(100)).map(|u| say(&u)));
    }
    seen
}

fn plan(steps: Vec<(Key, What)>) -> Plan {
    let step = |(key, what)| Step {
        key,
        name: "x".into(),
        what,
        stops: vec![],
        somebody: vec![],
        disk: 0,
        memory: 0,
        keeps: None,
    };
    Plan { steps: steps.into_iter().map(step).collect(), stays: vec![] }
}

fn remove(w: &Worktree) -> Plan {
    plan(vec![(
        Key::Worktree(w.path.clone()),
        What::RemoveWorktree { worktree: Box::new(w.clone()), repo: repo("shop"), branch: None },
    )])
}

#[test]
fn collect_waits_for_everything() {
    let made = shop();
    made.units.lock().unwrap().push(unit(5, "vite", Kind::Server, "/code/shop", 5));
    let world = engine(&made, Scope::Everywhere).settle(true);
    assert!(!world.looking);
    assert_eq!((world.repos.len(), world.worktrees.len(), world.units.len()), (1, 3, 1));
    assert_eq!(world.machine.disk_total, 100);
    // The main checkout is measured without the two worktrees inside it.
    let sizes: Vec<u64> = world.worktrees.iter().map(|w| w.disk.as_ref().unwrap().total).collect();
    assert_eq!(sizes, [102, 100, 100]);
}

#[test]
fn who_is_there_is_known_before_the_first_repo_shows_up() {
    let made = shop();
    let mut engine = engine(&made, Scope::Everywhere);
    let seen = until(&mut engine, "looked");
    assert_eq!(seen.first().map(String::as_str), Some("running 0"));
    assert!(seen.contains(&"repo shop: shop a b".into()), "{seen:?}");
}

#[test]
fn an_old_reading_never_replaces_a_newer_one() {
    let made = shop();
    let (shared, updates) = bare(&made);
    let gate = Arc::new(Gate::default());
    *made.inspect_gate.lock().unwrap() = Some(gate.clone());
    let id = repo("shop").id;
    let slow = {
        let (shared, id) = (shared.clone(), id.clone());
        thread::spawn(move || shared.read(&id, false))
    };
    gate.wait_for_somebody();
    // The slow one has already seen `a` and `b`. Now `b` goes.
    made.repos.lock().unwrap()[0].1.pop();
    shared.read(&id, false);
    gate.open();
    slow.join().unwrap();
    assert_eq!(all(&updates), ["repo shop: shop a"]);
}

#[test]
fn what_was_cleared_does_not_come_back() {
    let made = shop();
    let (shared, updates) = bare(&made);
    let id = repo("shop").id;
    shared.read(&id, false);
    let gate = Arc::new(Gate::default());
    *made.inspect_gate.lock().unwrap() = Some(gate.clone());
    let slow = {
        let (shared, id) = (shared.clone(), id.clone());
        thread::spawn(move || shared.read(&id, true))
    };
    gate.wait_for_somebody();
    let plan = remove(&worktree("b"));
    shared.eyes.run(&plan, &mut |update| shared.pass_on(&plan, update));
    gate.open();
    slow.join().unwrap();
    assert_eq!(
        all(&updates),
        ["repo shop: shop a b", "clearing", "cleared x", "repo shop: shop a", "done"]
    );
}

#[test]
fn deleted_builds_are_gone_at_once_and_measured_again() {
    let made = shop();
    let (shared, updates) = bare(&made);
    shared.read(&repo("shop").id, false);
    shared.lock().looked = true;
    let main = main_checkout("shop").path;
    let size = |stale| Size {
        disk: made.measure(&main, &[]),
        touched: worktree("a").touched,
        measured: Instant::now(),
        took: Duration::ZERO,
        stale,
    };
    for name in ["a", "b"] {
        shared.lock().sizes.insert(worktree(name).path, size(false));
    }
    shared.lock().sizes.insert(main.clone(), size(false));
    assert!(shared.lock().next_to_measure().is_none());
    let dirs = made.measure(&main, &[]).builds;
    let plan = plan(vec![(Key::Builds(main.clone()), What::DeleteBuilds { root: main.clone(), dirs })]);
    all(&updates);
    shared.eyes.run(&plan, &mut |update| shared.pass_on(&plan, update));
    assert_eq!(all(&updates), ["clearing", "cleared x", "disk shop: 70", "done"]);
    assert_eq!(shared.lock().next_to_measure().map(|w| w.path), Some(main));
}

#[test]
fn what_can_go_is_measured_first() {
    let made = shop();
    made.repos.lock().unwrap()[0].1[1].landed = Landed::Open { ahead: 1 };
    let (shared, _updates) = bare(&made);
    shared.read(&repo("shop").id, false);
    let mut order = Vec::new();
    loop {
        let next = shared.lock().next_to_measure();
        let Some(w) = next else { break };
        order.push(w.name.clone());
        shared.lock().measuring.insert(w.path);
    }
    assert_eq!(order, ["b", "a", "shop"]);
}

#[test]
fn a_rescan_replaces_the_one_that_is_running() {
    let made = shop();
    let gate = Arc::new(Gate::default());
    *made.discover_gate.lock().unwrap() = Some(gate.clone());
    let mut engine = engine(&made, Scope::Everywhere);
    gate.wait_for_somebody();
    engine.rescan();
    engine.rescan();
    engine.rescan();
    *made.discover_gate.lock().unwrap() = None;
    gate.open();
    let seen = until(&mut engine, "looked");
    assert_eq!(seen.iter().filter(|s| *s == "repo shop: shop a b").count(), 1, "{seen:?}");
    // One that was given up, one instead of the three.
    assert_eq!(made.discovered.load(SeqCst), 2);
    made.repos.lock().unwrap().clear();
    engine.rescan();
    let seen = until(&mut engine, "looked");
    assert!(seen.contains(&"repo gone".into()), "{seen:?}");
}

#[test]
fn dropping_it_does_not_wait_for_anybody_who_looks() {
    for which in 0..3 {
        let made = shop();
        let gate = Arc::new(Gate::default());
        let hold = [&made.inspect_gate, &made.discover_gate, &made.measure_gate][which];
        *hold.lock().unwrap() = Some(gate.clone());
        let engine = engine(&made, Scope::Everywhere);
        gate.wait_for_somebody();
        let start = Instant::now();
        drop(engine);
        assert!(start.elapsed() < Duration::from_secs(1));
        gate.open();
    }
}

#[test]
fn trouble_in_one_repo_stays_there() {
    let made = shop();
    let mut cursed = repo("cursed");
    cursed.id = "/code/cursed/.git".into();
    made.repos.lock().unwrap().insert(0, (cursed, vec![main_checkout("cursed")]));
    let world = engine(&made, Scope::Everywhere).settle(true);
    assert_eq!((world.repos.len(), world.worktrees.len()), (1, 3));
    // This one could not be measured.
    assert_eq!(world.worktrees[2].disk, Some(Disk::default()));
}

#[test]
fn branches_are_judged_until_there_is_no_progress() {
    let made = shop();
    let branch = |name: &str, last_commit| Branch { name: name.into(), sha: "1".into(), landed: Landed::Unknown, last_commit };
    made.repos.lock().unwrap()[0].0.branches = vec![branch("a", 1), branch("b", 1), branch("broken", 0)];
    let world = engine(&made, Scope::Everywhere).settle(false);
    let known = world.repos[0].branches.iter().filter(|b| b.landed == Landed::Merged).count();
    assert_eq!((known, made.inspected.load(SeqCst)), (2, 4));
}

#[test]
fn quitting_waits_for_the_step_but_not_for_the_plan() {
    let made = shop();
    let gate = Arc::new(Gate::default());
    *made.step_gate.lock().unwrap() = Some(gate.clone());
    let mut engine = engine(&made, Scope::Everywhere);
    until(&mut engine, "looked");
    let mut both = remove(&worktree("a"));
    both.steps.extend(remove(&worktree("b")).steps);
    engine.start(both);
    gate.wait_for_somebody();
    engine.start(remove(&main_checkout("shop")));
    let quitting = thread::spawn(move || drop(engine));
    thread::sleep(MOMENT * 2);
    assert!(!quitting.is_finished());
    gate.open();
    quitting.join().unwrap();
    let left: Vec<String> = made.repos.lock().unwrap()[0].1.iter().map(|w| w.name.clone()).collect();
    assert_eq!(left, ["shop", "b"]);
}

#[test]
fn a_plan_is_reported_and_followed_by_what_is_left() {
    let made = shop();
    let mut engine = engine(&made, Scope::Everywhere);
    until(&mut engine, "looked");
    engine.start(remove(&worktree("a")));
    let mut seen = until(&mut engine, "done");
    seen.retain(|s| !s.starts_with("running") && !s.starts_with("disk"));
    assert_eq!(seen, ["clearing", "cleared x", "repo shop: shop b", "done"]);
}

#[test]
fn a_glance_reads_only_what_has_changed() {
    let folder = std::env::temp_dir().join(format!("cure-engine-{}", std::process::id()));
    let id = folder.join("shop/.git");
    std::fs::create_dir_all(id.join("refs/heads/claude")).unwrap();
    std::fs::create_dir_all(id.join("worktrees/a")).unwrap();
    let made = shop();
    made.repos.lock().unwrap()[0].0.id = id.clone();
    let (shared, updates) = bare(&made);
    shared.read(&id, false);
    let glance = || {
        let before = made.inspected.load(SeqCst);
        shared.glance(true);
        made.inspected.load(SeqCst) - before
    };
    assert_eq!(glance(), 0);
    for file in ["HEAD", "refs/heads/claude/fix", "worktrees/a/index", "worktrees/a/locked"] {
        std::fs::write(id.join(file), "x").unwrap();
        assert_eq!((file, glance(), glance()), (file, 1, 0));
    }
    std::fs::remove_file(id.join("worktrees/a/locked")).unwrap();
    assert_eq!(glance(), 1);
    // Nothing about it was new.
    assert_eq!(all(&updates), ["repo shop: shop a b"]);
    // Somebody is at work in there.
    let mut agent = unit(7, "claude", Kind::Agent, "/code/shop/.claude/worktrees/a", 0);
    agent.active = now();
    shared.lock().units = Some((vec![agent], Machine::default()));
    assert_eq!(glance(), 1);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_repo_that_a_program_has_made() {
    let folder = std::env::temp_dir().join(format!("cure-engine-new-{}", std::process::id()));
    // Inside of a checkout that is known, as with a home folder that is a repo.
    let (outer, inner) = (folder.join("outer"), folder.join("outer/inner"));
    std::fs::create_dir_all(outer.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join("src")).unwrap();
    let made = shop();
    let repo_in = |path: &Path| {
        let mut repo = repo(path.file_name().unwrap().to_str().unwrap());
        repo.id = path.join(".git");
        let mut checkout = main_checkout("x");
        checkout.path = path.into();
        (repo, vec![checkout])
    };
    *made.repos.lock().unwrap() = vec![repo_in(&outer), repo_in(&inner)];
    let (shared, updates) = bare(&made);
    shared.read(&outer.join(".git"), false);
    let agent = unit(7, "claude", Kind::Agent, inner.join("src").to_str().unwrap(), 0);
    shared.lock().units = Some((vec![agent], Machine::default()));
    shared.glance(false);
    assert_eq!(all(&updates), ["repo outer: x"]);
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    shared.glance(false);
    shared.glance(false);
    assert_eq!(all(&updates), ["repo inner: x"]);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn programs_outside_of_the_scope_are_left_out() {
    let made = shop();
    let mut elsewhere = worktree("elsewhere");
    elsewhere.path = "/tmp/elsewhere".into();
    let mut locked = worktree("locked");
    locked.pinned = Some("claude agent x (pid 8)".into());
    made.repos.lock().unwrap()[0].1.extend([elsewhere, locked]);
    *made.units.lock().unwrap() = vec![
        unit(5, "vite", Kind::Server, "/code/shop/web", 5),
        unit(6, "next", Kind::Server, "/code/other", 5),
        unit(7, "claude", Kind::Agent, "/tmp/elsewhere/src", 5),
        unit(8, "claude", Kind::Agent, "/code/other", 5),
    ];
    let mut engine = engine(&made, Scope::Only(vec!["/code/shop".into()]));
    let seen = until(&mut engine, "looked");
    // Those who work in the far worktree and the locked one are there before the repo.
    assert_eq!(seen[..3], ["running 1", "running 3", "repo shop: shop a b elsewhere locked"]);
}
