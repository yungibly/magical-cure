//! Keeps the world up to date in the background and carries out plans.
//!
//! A handful of plain threads share one [`State`]. Everything they find goes
//! through the lock around it and from there into the channel, so updates arrive
//! in the order they became true.

use crate::act;
use crate::model::{Disk, Epoch, Key, Landed, Machine, Plan, Repo, Unit, Update, What, World, Worktree};
use crate::scan;
use crate::scan::repos::Scope;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What the screen talks to. The real one is [`Engine`], the pretend one
/// `demo::Demo`.
pub trait Backend {
    /// An empty world to start from.
    fn world(&self) -> World;
    /// The next update, waiting at most `patience`.
    fn next(&mut self, patience: Duration) -> Option<Update>;
    /// Look at everything again.
    fn rescan(&mut self);
    /// Carry out a plan. Reports with `Clearing`, `Cleared` and `Done`.
    fn start(&mut self, plan: Plan);
    /// Pin or unpin a worktree. Followed by a fresh `Repo` update.
    fn pin(&mut self, worktree: PathBuf, on: bool) -> Result<(), String>;
    /// Bring back what was cleared last. Reports with `Undone`.
    fn undo(&mut self);
    /// What `undo` would bring back.
    fn undoable(&self) -> Option<Vec<String>>;
}

/// Repos read at the same time.
const READERS: usize = 3;
/// Between two samples of the processes: while something is being cleared, as a
/// rule, and when nothing has happened for a while.
const BEATS: (Duration, Duration, Duration) =
    (Duration::from_millis(500), Duration::from_secs(2), Duration::from_secs(4));
/// Between two looks for changes in the repos.
const GLANCE: Duration = Duration::from_secs(10);
/// Edited files leave no trace that is cheap to find, so every repo is read
/// again after this long even if it seems unchanged: with somebody at work in it,
/// and without.
const FRESH_FOR: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(600));
/// A checkout that is being worked in is not measured again before this.
const SIZE_GOOD_FOR: Duration = Duration::from_secs(300);
/// For judging the branches of one repo, in several goes.
const LONG_ENOUGH: Duration = Duration::from_secs(15);
/// If quitting takes longer than this, the user is told why.
const MOMENT: Duration = Duration::from_millis(300);

pub struct Engine {
    shared: Arc<Shared>,
    updates: Receiver<Update>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn new(scope: Scope) -> Self {
        Engine::with(Box::new(ThisMachine), scope, false)
    }

    /// Look at everything once and return what was found. The disk sizes take the
    /// longest.
    pub fn collect(scope: Scope, sizes: bool) -> World {
        Engine::with(Box::new(ThisMachine), scope, true).settle(sizes)
    }

    /// Fill in the sizes of these checkouts in a world that was collected quickly.
    pub fn measure(world: &mut World, checkouts: &[PathBuf]) {
        let all: Vec<PathBuf> = world.worktrees.iter().map(|w| w.path.clone()).collect();
        for w in &mut world.worktrees {
            if w.exists && w.disk.is_none() && checkouts.contains(&w.path) {
                w.disk = Some(ThisMachine.measure(&w.path, &all));
            }
        }
    }

    /// `hurry` is for when somebody waits for the last disk size.
    fn with(eyes: Box<dyn Eyes>, scope: Scope, hurry: bool) -> Self {
        let (shared, updates) = Shared::new(eyes, scope);
        let shared = Arc::new(shared);
        let mut jobs: Vec<fn(&Shared)> = vec![Shared::watch, Shared::look];
        if hurry {
            jobs.extend([Shared::measure as fn(&Shared); 4]);
        } else {
            jobs.extend([Shared::measure_in_the_background as fn(&Shared); 2]);
        }
        let start = |job: fn(&Shared)| {
            let shared = shared.clone();
            thread::spawn(move || job(&shared))
        };
        Engine { threads: jobs.into_iter().map(start).collect(), shared, updates }
    }

    fn settle(mut self, sizes: bool) -> World {
        let mut world = self.world();
        let is_open = |world: &World| {
            world.looking
                || (sizes && world.worktrees.iter().any(|w| w.exists && w.disk.is_none()))
        };
        while is_open(&world) {
            if let Some(update) = self.next(Duration::from_millis(500)) {
                world.apply(&update);
            }
        }
        while let Some(update) = self.next(Duration::ZERO) {
            world.apply(&update);
        }
        world.now = now();
        world
    }
}

impl Backend for Engine {
    fn world(&self) -> World {
        let here = std::env::current_dir().unwrap_or_default();
        World {
            now: now(),
            looking: true,
            here: here.canonicalize().unwrap_or(here),
            ..World::default()
        }
    }

    fn next(&mut self, patience: Duration) -> Option<Update> {
        // They only end when we do. An old picture that looks like a new one
        // would be worse than none.
        assert!(!self.threads.iter().any(JoinHandle::is_finished), "a part of cure has stopped working");
        self.updates.recv_timeout(patience).ok()
    }

    fn rescan(&mut self) {
        let mut state = self.shared.lock();
        state.passes += 1;
        for size in state.sizes.values_mut() {
            size.stale = true;
        }
        self.shared.changed.notify_all();
    }

    fn start(&mut self, plan: Plan) {
        self.act(move |shared| {
            shared.eyes.run(&plan, &mut |update| shared.pass_on(&plan, update));
            let mut repos: Vec<&Path> = plan.steps.iter().filter_map(|s| repo_of(&s.what)).collect();
            repos.sort();
            repos.dedup();
            for id in repos {
                if !shared.lock().quit {
                    shared.read(id, false);
                }
            }
        });
    }

    fn pin(&mut self, worktree: PathBuf, on: bool) -> Result<(), String> {
        let found = {
            let state = self.shared.lock();
            let mut all = state.repos.values().flat_map(|k| k.worktrees.iter().map(|w| (&k.repo, w)));
            all.find(|(_, w)| w.path == worktree).map(|(repo, w)| (repo.clone(), w.clone()))
        };
        let (repo, worktree) = found.ok_or("it is not there any more")?;
        pin(&repo, &worktree, on)?;
        let shared = self.shared.clone();
        thread::spawn(move || shared.read(&repo.id, true));
        Ok(())
    }

    fn undo(&mut self) {
        self.act(|shared| {
            let result = act::undo::restore();
            shared.lock().tell(Update::Undone(result));
            // It does not say where, but it leaves traces.
            shared.glance(true);
        });
    }

    fn undoable(&self) -> Option<Vec<String>> {
        act::undo::last().map(|last| last.names)
    }
}

impl Engine {
    /// Change something, on a thread of its own, one after the other.
    fn act(&self, work: impl FnOnce(&Shared) + Send + 'static) {
        let shared = self.shared.clone();
        shared.lock().acting += 1;
        shared.changed.notify_all();
        thread::spawn(move || {
            let turn = shared.acting.lock().unwrap_or_else(PoisonError::into_inner);
            let stumbled = catch_unwind(AssertUnwindSafe(|| work(&shared))).is_err();
            drop(turn);
            let mut state = shared.lock();
            if stumbled {
                state.tell(Update::Done);
            }
            state.acting -= 1;
            state.sample_now = true;
            shared.changed.notify_all();
        });
    }
}

impl Drop for Engine {
    /// The threads see `quit` when they next look up. Nobody waits for them, but
    /// a removal is not cut off in the middle, however long it takes.
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.quit = true;
        self.shared.changed.notify_all();
        let wait = self.shared.changed.wait_timeout_while(state, MOMENT, |s| s.acting > 0);
        let (state, _) = wait.unwrap_or_else(PoisonError::into_inner);
        if state.acting > 0 {
            // The screen is gone by now, and perhaps the terminal as well.
            let _ = writeln!(std::io::stderr(), "Finishing what has begun…");
        }
        drop(self.shared.changed.wait_while(state, |s| s.acting > 0));
    }
}

// ---------------------------------------------------------------------- state

struct Shared {
    eyes: Box<dyn Eyes>,
    scope: Scope,
    state: Mutex<State>,
    /// Notified whenever something in `state` changes that a thread may wait for.
    changed: Condvar,
    /// Held while something is being changed.
    acting: Mutex<()>,
}

struct State {
    send: Sender<Update>,
    quit: bool,
    /// How many passes over all repos have been asked for.
    passes: u64,
    /// The first one has ended.
    looked: bool,
    /// Plans running or waiting.
    acting: usize,
    sample_now: bool,
    /// The last sample, unfiltered. None before the first one.
    units: Option<(Vec<Unit>, Machine)>,
    repos: HashMap<PathBuf, Known>,
    /// Counts readings, so that the result of an old one never replaces that of
    /// a newer one.
    readings: u64,
    /// By repo: the newest reading whose result is known.
    newest: HashMap<PathBuf, u64>,
    sizes: HashMap<PathBuf, Size>,
    measuring: HashSet<PathBuf>,
    /// Folders with a `.git` in which programs run, whose repo has been looked for.
    tried: HashSet<PathBuf>,
}

struct Known {
    repo: Repo,
    worktrees: Vec<Worktree>,
    /// Of the files in the git folder, taken just before reading.
    traces: u64,
    read: Instant,
    took: Duration,
}

struct Size {
    disk: Disk,
    /// [`Worktree::touched`] when it was measured.
    touched: Epoch,
    measured: Instant,
    took: Duration,
    stale: bool,
}

impl State {
    fn new(send: Sender<Update>) -> Self {
        State {
            send,
            quit: false,
            passes: 1,
            looked: false,
            acting: 0,
            sample_now: false,
            units: None,
            repos: HashMap::new(),
            readings: 0,
            newest: HashMap::new(),
            sizes: HashMap::new(),
            measuring: HashSet::new(),
            tried: HashSet::new(),
        }
    }

    fn tell(&self, update: Update) {
        // Nobody listens any more: we are about to end anyway.
        let _ = self.send.send(update);
    }

    fn tell_repo(&self, id: &Path) {
        if let Some(known) = self.repos.get(id) {
            let mut worktrees = known.worktrees.clone();
            for w in &mut worktrees {
                w.disk = self.sizes.get(&w.path).map(|s| s.disk.clone());
            }
            self.tell(Update::Repo(known.repo.clone(), worktrees));
        }
    }

    fn worktrees(&self) -> impl Iterator<Item = &Worktree> {
        self.repos.values().flat_map(|k| &k.worktrees)
    }

    /// Programs outside of the folders cure was told to look at are not its business.
    fn tell_units(&self, scope: &Scope) {
        let Some((units, machine)) = &self.units else { return };
        let units = match scope {
            Scope::Everywhere => units.clone(),
            Scope::Only(folders) => {
                let is_ours = |cwd: &Path| {
                    folders.iter().any(|f| cwd.starts_with(f))
                        || self.worktrees().any(|w| cwd.starts_with(&w.path))
                };
                // An agent may work in there from elsewhere.
                let works_here = |u: &Unit| {
                    let mut locks = self.worktrees().filter_map(Worktree::locked_by);
                    locks.any(|pid| u.has(pid))
                };
                let ours = |u: &&Unit| u.cwd.as_deref().is_some_and(is_ours) || works_here(u);
                units.iter().filter(ours).cloned().collect()
            }
        };
        self.tell(Update::Running(units, *machine));
    }

    /// The checkout to measure next: those never measured first, and among them
    /// the ones that can probably go, because the list waits for their sizes.
    fn next_to_measure(&self) -> Option<Worktree> {
        let due = |w: &&Worktree| {
            w.exists
                && !self.measuring.contains(&w.path)
                && match self.sizes.get(&w.path) {
                    None => true,
                    Some(size) => {
                        let rest = SIZE_GOOD_FOR.max(size.took * 50);
                        size.stale || (size.touched != w.touched && size.measured.elapsed() > rest)
                    }
                }
        };
        let rank = |w: &&Worktree| {
            (self.sizes.contains_key(&w.path), w.is_main, !w.landed.is_safe(), w.path.clone())
        };
        self.worktrees().filter(due).min_by_key(rank).cloned()
    }
}

// -------------------------------------------------------------------- threads

impl Shared {
    fn new(eyes: Box<dyn Eyes>, scope: Scope) -> (Self, Receiver<Update>) {
        let (send, updates) = channel();
        let shared = Shared {
            eyes,
            scope,
            state: Mutex::new(State::new(send)),
            changed: Condvar::new(),
            acting: Mutex::new(()),
        };
        (shared, updates)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until `ready`, at most for `patience`. None if it is time to stop.
    fn wait(&self, patience: Duration, ready: impl Fn(&State) -> bool) -> Option<MutexGuard<'_, State>> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), patience, |s| !s.quit && !ready(s))
            .unwrap_or_else(PoisonError::into_inner);
        (!state.quit).then_some(state)
    }

    /// The programs, again and again.
    fn watch(&self) {
        let mut sample = self.eyes.sampler();
        let folder = match &self.scope {
            Scope::Only(folders) => folders.first().cloned(),
            Scope::Everywhere => std::env::var_os("HOME").map(PathBuf::from),
        };
        let folder = folder.filter(|f| f.exists()).unwrap_or_else(|| "/".into());
        let mut uneventful = 0;
        loop {
            let (units, mut machine) = sample();
            self.eyes.free_space(&folder, &mut machine);

            let mut state = self.lock();
            if state.quit {
                return;
            }
            let roots = |units: &[Unit]| units.iter().map(|u| u.root).collect::<HashSet<_>>();
            let same = state.units.as_ref().is_some_and(|(old, _)| roots(old) == roots(&units));
            uneventful = if same && units.iter().all(|u| u.cpu < 2.0) { uneventful + 1 } else { 0 };
            state.units = Some((units, machine));
            state.sample_now = false;
            state.tell_units(&self.scope);
            self.changed.notify_all();
            let pause = match (state.acting, uneventful) {
                (1.., _) => BEATS.0,
                (0, ..15) => BEATS.1,
                (0, _) => BEATS.2,
            };
            let acting = state.acting;
            drop(state);
            if self.wait(pause, |s| s.sample_now || s.acting > acting).is_none() {
                return;
            }
        }
    }

    /// The repos: all of them once, then those that change.
    fn look(&self) {
        let mut done = 0;
        loop {
            let wanted = match self.wait(GLANCE, |s| s.passes != done) {
                Some(state) => state.passes,
                None => return,
            };
            if wanted != done {
                self.pass(wanted);
                done = wanted;
            } else {
                self.glance(false);
            }
        }
    }

    /// Find all repos and read them. Gives up when another pass is asked for.
    fn pass(&self, number: u64) {
        // Whoever is in a worktree must be known before the worktree is shown:
        // without that it might look as if it can go.
        let hints = loop {
            let Some(state) = self.wait(GLANCE, |s| s.units.is_some()) else { return };
            let Some((units, _)) = &state.units else { continue };
            let mut folders: Vec<PathBuf> = units.iter().filter_map(|u| u.cwd.clone()).collect();
            folders.sort();
            folders.dedup();
            break folders;
        };
        let is_over = || {
            let state = self.lock();
            state.quit || state.passes != number
        };
        let mut found = HashSet::new();
        // Whose branches take longer to judge must not keep the others waiting.
        let unfinished = Mutex::new(vec![]);
        let (send, queue) = channel::<PathBuf>();
        let queue = Mutex::new(queue);
        thread::scope(|scope| {
            for _ in 0..READERS {
                scope.spawn(|| loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(id) = next else { return };
                    if !is_over() && self.read_once(&id, false).is_some_and(|unknown| unknown > 0) {
                        unfinished.lock().unwrap_or_else(PoisonError::into_inner).push(id);
                    }
                });
            }
            self.eyes.discover(&self.scope, &hints, &mut |id| {
                if found.insert(id.clone()) {
                    let _ = send.send(id);
                }
            });
            drop(send);
        });
        // Known from before but not found: perhaps deleted, perhaps only found
        // because of a program that has ended.
        let missing: Vec<PathBuf> =
            self.lock().repos.keys().filter(|id| !found.contains(*id)).cloned().collect();
        for id in unfinished.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().chain(missing) {
            if !is_over() {
                self.read(&id, false);
            }
        }
        if !is_over() {
            let ids: Vec<PathBuf> = {
                let mut state = self.lock();
                state.looked = true;
                state.tell(Update::Looked);
                self.changed.notify_all();
                state.repos.keys().cloned().collect()
            };
            self.eyes.remember(&ids);
        }
    }

    /// Read a repo and tell if anything about it is new, or in any case. With very
    /// many branches it takes more than one go to judge them all.
    fn read(&self, id: &Path, tell_anyway: bool) {
        let start = Instant::now();
        let mut left = usize::MAX;
        while let Some(unknown) = self.read_once(id, tell_anyway).filter(|n| (1..left).contains(n)) {
            left = unknown;
            // The others have to wait for the next time something happens there.
            if start.elapsed() > LONG_ENOUGH {
                return;
            }
        }
    }

    /// Returns how many branches are still unknown. None if there is no use in
    /// going on.
    fn read_once(&self, id: &Path, tell_anyway: bool) -> Option<usize> {
        let reading = {
            let mut state = self.lock();
            state.readings += 1;
            state.readings
        };
        let traces = traces(id);
        let start = Instant::now();
        // Trouble in one repo must not cost us the others.
        let seen = catch_unwind(AssertUnwindSafe(|| self.eyes.inspect(id, now()))).ok()?;

        let mut state = self.lock();
        let newest = state.newest.entry(id.into()).or_default();
        if *newest > reading {
            return None;
        }
        *newest = reading;
        let Some((repo, worktrees)) = seen else {
            if state.repos.remove(id).is_some() {
                state.tell(Update::RepoGone(id.into()));
            }
            return None;
        };
        let unknown = repo.branches.iter().filter(|b| b.landed == Landed::Unknown).count();
        let known = Known { repo, worktrees, traces, read: Instant::now(), took: start.elapsed() };
        let old = state.repos.get(id);
        let is_news = tell_anyway
            || old.is_none_or(|old| old.repo != known.repo || old.worktrees != known.worktrees);
        // A folder that comes back has to be measured again.
        if let Some(old) = state.repos.insert(id.into(), known) {
            let now = &state.repos[id].worktrees;
            let gone: Vec<PathBuf> = old
                .worktrees
                .into_iter()
                .map(|w| w.path)
                .filter(|path| !now.iter().any(|w| w.exists && w.path == *path))
                .collect();
            for path in gone {
                state.sizes.remove(&path);
            }
        }
        if is_news {
            if let Scope::Only(_) = self.scope {
                // These worktrees may be elsewhere, with somebody in them.
                state.tell_units(&self.scope);
            }
            state.tell_repo(id);
            self.changed.notify_all();
        }
        (!state.quit).then_some(unknown)
    }

    /// Read again what has changed, or probably has. Costs next to nothing if
    /// nothing did. `now` leaves out the rest between two readings.
    fn glance(&self, now: bool) {
        self.look_for_new_repos();
        let ids: Vec<PathBuf> = self.lock().repos.keys().cloned().collect();
        for id in ids {
            let (old, lively, age, rest) = {
                let state = self.lock();
                if state.quit {
                    return;
                }
                let Some(known) = state.repos.get(&id) else { continue };
                let lively = state.units.iter().flat_map(|(units, _)| units).any(|u| {
                    let lately = self::now() - u.active < 60;
                    lately && u.cwd.as_ref().is_some_and(|c| {
                        known.worktrees.iter().any(|w| c.starts_with(&w.path))
                    })
                });
                // A repo that takes long to read is read less often: 1% of the time if
                // only something may have changed, 5% if it has.
                (known.traces, lively, known.read.elapsed(), known.took * 20)
            };
            let old_after = if lively { FRESH_FOR.0 } else { FRESH_FOR.1 };
            let due = if now { lively } else { age > old_after.max(rest * 5) };
            if due || ((now || age > rest) && traces(&id) != old) {
                self.read(&id, false);
            }
        }
    }

    /// A program may have brought a repo with it, or have made one where it is.
    fn look_for_new_repos(&self) {
        if !matches!(self.scope, Scope::Everywhere) {
            return;
        }
        let folders: HashSet<PathBuf> = {
            let state = self.lock();
            let units = state.units.as_ref().map_or(&[][..], |(units, _)| units);
            units.iter().filter_map(|u| u.cwd.clone()).collect()
        };
        for folder in folders {
            let Some(root) = folder.ancestors().find(|a| a.join(".git").exists()) else { continue };
            let is_new = {
                let mut state = self.lock();
                !state.worktrees().any(|w| w.path == root) && state.tried.insert(root.into())
            };
            if is_new {
                let mut found = Vec::new();
                self.eyes.discover(&Scope::Only(vec![root.into()]), &[], &mut |id| found.push(id));
                for id in found {
                    self.read(&id, false);
                }
            }
        }
    }

    fn measure_in_the_background(&self) {
        step_back();
        self.measure();
    }

    /// The sizes of all checkouts, one after another.
    fn measure(&self) {
        loop {
            let ready = |s: &State| s.looked && s.acting == 0 && s.next_to_measure().is_some();
            let (checkout, all) = {
                let Some(mut state) = self.wait(Duration::from_secs(60), ready) else { return };
                if !ready(&state) {
                    continue;
                }
                let Some(checkout) = state.next_to_measure() else { continue };
                state.measuring.insert(checkout.path.clone());
                let all: Vec<PathBuf> = state.worktrees().map(|w| w.path.clone()).collect();
                (checkout, all)
            };
            let start = Instant::now();
            let measure = || self.eyes.measure(&checkout.path, &all);
            let disk = catch_unwind(AssertUnwindSafe(measure)).unwrap_or_default();

            let mut state = self.lock();
            // Not if it was removed, or its builds deleted, in the meantime.
            let still_true = state.measuring.remove(&checkout.path)
                && state.worktrees().any(|w| w.exists && w.path == checkout.path);
            if still_true {
                let size = Size {
                    disk: disk.clone(),
                    touched: checkout.touched,
                    measured: Instant::now(),
                    took: start.elapsed(),
                    stale: false,
                };
                let old = state.sizes.insert(checkout.path.clone(), size);
                if old.is_none_or(|old| old.disk != disk) {
                    state.tell(Update::Disk(checkout.path, disk));
                }
            }
        }
    }

    /// Pass on what a plan reports, and what follows from it without looking.
    fn pass_on(&self, plan: &Plan, update: Update) {
        let mut state = self.lock();
        if state.quit && matches!(update, Update::Clearing(_)) {
            // The step before is complete, and this one must not begin any more.
            state.acting = 0;
            self.changed.notify_all();
            drop(state);
            loop {
                thread::park();
            }
        }
        let done = match &update {
            Update::Cleared(outcome) if outcome.result.is_ok() => Some(outcome.key.clone()),
            _ => None,
        };
        state.tell(update);
        let steps = plan.steps.iter().filter(|s| done.as_ref() == Some(&s.key));
        for step in steps {
            self.is_cleared(&mut state, &step.what);
        }
        if let Some(Key::Unit(_) | Key::Worktree(_)) = done {
            state.sample_now = true;
            self.changed.notify_all();
        }
    }

    fn is_cleared(&self, state: &mut State, what: &What) {
        // Any reading that started before this is out of date.
        if let Some(id) = repo_of(what) {
            state.readings += 1;
            let reading = state.readings;
            state.newest.insert(id.into(), reading);
        }
        match what {
            What::RemoveWorktree { worktree, repo, .. } => {
                state.measuring.remove(&worktree.path);
                state.sizes.remove(&worktree.path);
                if let Some(known) = state.repos.get_mut(&repo.id) {
                    known.worktrees.retain(|w| w.path != worktree.path);
                    state.tell_repo(&repo.id);
                }
            }
            What::DeleteBranches { repo, branches } => {
                if let Some(known) = state.repos.get_mut(&repo.id) {
                    known.repo.branches.retain(|b| !branches.iter().any(|(name, _)| *name == b.name));
                    state.tell_repo(&repo.id);
                }
            }
            What::DeleteBuilds { root, dirs } => {
                state.measuring.remove(root);
                if let Some(size) = state.sizes.get_mut(root) {
                    size.stale = true;
                    size.disk.builds.retain(|b| !dirs.iter().any(|d| d.path == b.path));
                    let freed = dirs.iter().map(|d| d.bytes).sum();
                    size.disk.total = size.disk.total.saturating_sub(freed);
                    let disk = size.disk.clone();
                    state.tell(Update::Disk(root.clone(), disk));
                }
            }
            What::Stop => {}
        }
    }
}

/// Pin or unpin. The lock of an agent has to make way for that of a person.
pub fn pin(repo: &Repo, worktree: &Worktree, on: bool) -> Result<(), String> {
    if on && worktree.locked_by().is_some() {
        act::run::pin(&repo.main, &worktree.path, false)?;
    }
    act::run::pin(&repo.main, &worktree.path, on)
}

fn repo_of(what: &What) -> Option<&Path> {
    match what {
        What::RemoveWorktree { repo, .. } | What::DeleteBranches { repo, .. } => Some(&repo.id),
        What::DeleteBuilds { .. } | What::Stop => None,
    }
}

/// A number that changes when somebody commits, switches branches, stages,
/// fetches, or adds or removes a worktree. Only looks at file times.
fn traces(id: &Path) -> u64 {
    fn add(path: &Path, depth: usize, hash: &mut DefaultHasher) {
        let Ok(meta) = path.symlink_metadata() else { return };
        (path, meta.modified().ok(), meta.len()).hash(hash);
        if depth > 0 && meta.is_dir() {
            let mut inside: Vec<PathBuf> =
                std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| e.path()).collect();
            inside.sort();
            for path in inside {
                add(&path, depth - 1, hash);
            }
        }
    }
    let mut hash = DefaultHasher::new();
    // `worktrees/NAME/HEAD`, `index`, `locked`, ...; branch names can be nested.
    for (name, depth) in [("", 0), ("HEAD", 0), ("index", 0), ("packed-refs", 0), ("refs", 8), ("worktrees", 2)] {
        add(&id.join(name), depth, &mut hash);
    }
    hash.finish()
}

/// Let everything else on the machine go first: the processor and the disk. Not
/// all the way back: with three agents building, that would mean never.
pub(crate) fn step_back() {
    #[cfg(target_os = "linux")]
    {
        const WHO_PROCESS: libc::c_int = 1;
        const LAST_IN_LINE: libc::c_int = 2 << 13 | 7;
        // On Linux both mean this thread only, and those it starts.
        unsafe {
            let me = libc::syscall(libc::SYS_gettid) as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS, me, 10);
            libc::syscall(libc::SYS_ioprio_set, WHO_PROCESS, 0, LAST_IN_LINE);
        }
    }
    #[cfg(target_os = "macos")]
    {
        const QOS_CLASS_UTILITY: libc::c_uint = 0x11;
        const IOPOL_TYPE_DISK: libc::c_int = 0;
        const IOPOL_SCOPE_THREAD: libc::c_int = 1;
        const IOPOL_THROTTLE: libc::c_int = 3;
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: libc::c_uint, relative_priority: libc::c_int) -> libc::c_int;
            fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
        }
        // SAFETY: both affect the calling thread only and touch no memory.
        unsafe {
            pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
            setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE);
        }
    }
}

pub fn now() -> Epoch {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as Epoch)
}

// ----------------------------------------------------------------- the machine

type Sample = Box<dyn FnMut() -> (Vec<Unit>, Machine)>;

/// What the engine looks and acts with. A trait only so that the tests can give
/// it a machine that they control.
trait Eyes: Send + Sync {
    fn sampler(&self) -> Sample;
    fn free_space(&self, path: &Path, machine: &mut Machine);
    fn discover(&self, scope: &Scope, hints: &[PathBuf], found: &mut dyn FnMut(PathBuf));
    /// Repos to find right away next time.
    fn remember(&self, _ids: &[PathBuf]) {}
    fn inspect(&self, id: &Path, now: Epoch) -> Option<(Repo, Vec<Worktree>)>;
    /// Leaves out other `worktrees` inside it.
    fn measure(&self, checkout: &Path, worktrees: &[PathBuf]) -> Disk;
    fn run(&self, plan: &Plan, send: &mut dyn FnMut(Update));
}

struct ThisMachine;

impl Eyes for ThisMachine {
    fn sampler(&self) -> Sample {
        let mut sampler = scan::procs::Sampler::new();
        Box::new(move || sampler.sample())
    }
    fn free_space(&self, path: &Path, machine: &mut Machine) {
        scan::disk::free_space(path, machine)
    }
    fn discover(&self, scope: &Scope, hints: &[PathBuf], found: &mut dyn FnMut(PathBuf)) {
        scan::repos::discover(scope, hints, found)
    }
    fn remember(&self, ids: &[PathBuf]) {
        scan::repos::remember(ids)
    }
    fn inspect(&self, id: &Path, now: Epoch) -> Option<(Repo, Vec<Worktree>)> {
        scan::git::inspect(id, now)
    }
    fn measure(&self, checkout: &Path, worktrees: &[PathBuf]) -> Disk {
        scan::disk::measure(checkout, worktrees)
    }
    fn run(&self, plan: &Plan, send: &mut dyn FnMut(Update)) {
        act::run::run(plan, send)
    }
}

#[cfg(test)]
mod tests;
