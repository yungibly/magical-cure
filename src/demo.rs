//! A pretend machine: for `cure --demo`, tests and screenshots.
//!
//! It behaves like the real one, only that nothing exists: repos come in one by
//! one, numbers wobble, clearing takes a moment and undo brings things back.
//! Every run is the same; `CURE_DEMO_SEED` gives another one.

use crate::engine::Backend;
use crate::model::*;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What kind of day it is on the pretend machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// Three weeks of agents, never cleaned up.
    Usual,
    /// Only work in progress.
    Tidy,
    /// No worktrees at all.
    Empty,
    /// As usual, but one program does not want to end.
    Stubborn,
}

pub struct Demo {
    begun: Instant,
    now: Epoch,
    scene: Scene,
    /// How everything really is; the screen gets to know it bit by bit.
    truth: World,
    coming: VecDeque<(f64, Event)>,
    next_sample: f64,
    kept: Vec<Kept>,
    names: Vec<String>,
    dice: u64,
}

enum Event {
    Send(Update),
    Begin(Key),
    Clear(Box<Step>),
    Restore,
}

enum Kept {
    Worktree(Box<Worktree>),
    Branches(PathBuf, Vec<Branch>),
}

const MB: u64 = 1024 * 1024;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const SAMPLE: f64 = 2.0;

impl Demo {
    /// `CURE_DEMO_SCENE` is `tidy`, `empty` or `stubborn`; anything else is the usual mess.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let scene = match var("CURE_DEMO_SCENE").as_str() {
            "tidy" => Scene::Tidy,
            "empty" => Scene::Empty,
            "stubborn" => Scene::Stubborn,
            _ => Scene::Usual,
        };
        Demo::new(scene, var("CURE_DEMO_SEED").parse().unwrap_or(7))
    }

    pub fn new(scene: Scene, seed: u64) -> Self {
        // A Tuesday afternoon.
        let now = 1_766_502_000;
        let mut demo = Demo {
            begun: Instant::now(),
            now,
            scene,
            truth: machine(scene, now),
            coming: VecDeque::new(),
            next_sample: 0.12,
            kept: Vec::new(),
            names: Vec::new(),
            dice: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
        };
        demo.look(0.18);
        demo
    }

    /// Everything as it will be once the first look is over. For tests.
    #[cfg(test)]
    pub fn settled(scene: Scene) -> World {
        let now = 1_766_502_000;
        World { looking: false, ..machine(scene, now) }
    }

    fn time(&self) -> f64 {
        self.begun.elapsed().as_secs_f64()
    }

    fn roll(&mut self) -> f64 {
        self.dice ^= self.dice << 13;
        self.dice ^= self.dice >> 7;
        self.dice ^= self.dice << 17;
        (self.dice % 10_000) as f64 / 10_000.0
    }

    fn plan_in(&mut self, delay: f64, event: Event) {
        let at = self.time() + delay;
        let place = self.coming.iter().position(|(t, _)| *t > at).unwrap_or(self.coming.len());
        self.coming.insert(place, (at, event));
    }

    /// Send all repos, one by one, then the sizes.
    fn look(&mut self, pace: f64) {
        let mut at = pace;
        for id in self.truth.repos.iter().map(|r| r.id.clone()).collect::<Vec<_>>() {
            let update = self.repo(&id, false);
            self.plan_in(at, Event::Send(update));
            at += pace * (0.6 + self.roll());
        }
        self.plan_in(at, Event::Send(Update::Looked));
        for w in self.truth.worktrees.clone() {
            if let Some(d) = w.disk {
                at += pace * 0.4 * self.roll();
                self.plan_in(at + pace, Event::Send(Update::Disk(w.path, d)));
            }
        }
    }

    fn repo(&self, id: &Path, measured: bool) -> Update {
        let Some(repo) = self.truth.repo(id) else { return Update::RepoGone(id.into()) };
        let mut trees: Vec<_> = self.truth.worktrees.iter().filter(|w| w.repo == id).cloned().collect();
        if !measured {
            trees.iter_mut().for_each(|w| w.disk = None);
        }
        Update::Repo(repo.clone(), trees)
    }

    fn sample(&mut self) -> Update {
        let now = self.now + self.time() as i64;
        for i in 0..self.truth.units.len() {
            let (a, b) = (self.roll(), self.roll());
            let u = &mut self.truth.units[i];
            let busy = now - u.active < 300;
            u.memory = (u.memory as f64 * (0.995 + 0.01 * a)) as u64;
            u.cpu = match u.kind {
                Kind::Agent if busy => 4.0 + 14.0 * b as f32,
                Kind::Server | Kind::Lsp if busy => 1.0 + 3.0 * b as f32,
                _ => 0.2 * b as f32,
            };
            if busy {
                u.active = now;
            }
        }
        let used: u64 = self.truth.units.iter().map(|u| u.memory).sum();
        self.truth.machine.mem_used = 4_300 * MB + used;
        Update::Running(self.truth.units.clone(), self.truth.machine)
    }

    fn clear(&mut self, step: &Step) -> Result<Freed, String> {
        if self.scene == Scene::Stubborn && step.stops.iter().any(|s| s.title.starts_with("pyright")) {
            return Err("pyright does not stop".into());
        }
        let stopped = |u: &Unit| step.stops.iter().any(|s| s.root == u.root);
        self.truth.units.retain(|u| !stopped(u));
        match &step.what {
            What::RemoveWorktree { worktree, .. } => {
                if let Some(i) = self.truth.worktrees.iter().position(|w| w.path == worktree.path) {
                    let mut w = self.truth.worktrees.remove(i);
                    // Build files do not come back.
                    if let Some(d) = &mut w.disk {
                        d.total -= d.builds_total();
                        d.builds.clear();
                    }
                    self.kept.push(Kept::Worktree(Box::new(w)));
                }
            }
            What::DeleteBranches { repo, branches } => {
                if let Some(r) = self.truth.repos.iter_mut().find(|r| r.id == repo.id) {
                    let all = std::mem::take(&mut r.branches);
                    let named = |b: &Branch| branches.iter().any(|(n, _)| n == &b.name);
                    let (gone, stay) = all.into_iter().partition(named);
                    r.branches = stay;
                    self.kept.push(Kept::Branches(repo.id.clone(), gone));
                }
            }
            What::DeleteBuilds { root, .. } => {
                if let Some(d) = self.truth.worktrees.iter_mut().find(|w| &w.path == root).and_then(|w| w.disk.as_mut()) {
                    d.total -= d.builds_total();
                    d.builds.clear();
                }
            }
            What::Stop => {}
        }
        self.truth.machine.disk_free += step.disk;
        let undoable = matches!(step.what, What::RemoveWorktree { .. } | What::DeleteBranches { .. });
        if undoable {
            self.names.push(step.name.clone());
        }
        Ok(Freed { disk: step.disk, memory: step.memory, undoable })
    }

    fn restore(&mut self) -> Update {
        let mut repos = Vec::new();
        for kept in std::mem::take(&mut self.kept) {
            match kept {
                Kept::Worktree(w) => {
                    repos.push(w.repo.clone());
                    self.truth.worktrees.push(*w);
                }
                Kept::Branches(id, mut branches) => {
                    if let Some(r) = self.truth.repos.iter_mut().find(|r| r.id == id) {
                        r.branches.append(&mut branches);
                    }
                    repos.push(id);
                }
            }
        }
        repos.sort();
        repos.dedup();
        for id in repos {
            let update = self.repo(&id, true);
            self.plan_in(0.0, Event::Send(update));
        }
        Update::Undone(Ok(Restored { names: std::mem::take(&mut self.names), problems: Vec::new() }))
    }

    fn happen(&mut self, event: Event) -> Update {
        match event {
            Event::Send(u) => u,
            Event::Begin(key) => Update::Clearing(key),
            Event::Restore => self.restore(),
            Event::Clear(step) => {
                let result = self.clear(&step);
                let repo = match &step.what {
                    What::RemoveWorktree { repo, .. } | What::DeleteBranches { repo, .. } => Some(repo.id.clone()),
                    What::DeleteBuilds { root, .. } => self.truth.worktree(root).map(|w| w.repo.clone()),
                    What::Stop => None,
                };
                if let Some(update) = repo.map(|id| self.repo(&id, true)) {
                    self.plan_in(0.0, Event::Send(update));
                }
                self.next_sample = self.time() + 0.05;
                Update::Cleared(Outcome { key: step.key.clone(), name: step.name.clone(), result })
            }
        }
    }
}

impl Backend for Demo {
    fn world(&self) -> World {
        World { now: self.now, looking: true, here: self.truth.here.clone(), machine: self.truth.machine, ..World::default() }
    }

    fn next(&mut self, patience: Duration) -> Option<Update> {
        let until = self.time() + patience.as_secs_f64();
        let next = self.coming.front().map_or(f64::INFINITY, |(t, _)| *t).min(self.next_sample);
        let wait = next.min(until) - self.time();
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        let time = self.time();
        if self.coming.front().is_some_and(|(t, _)| *t <= time) {
            let (_, event) = self.coming.pop_front()?;
            return Some(self.happen(event));
        }
        if self.next_sample <= time {
            self.next_sample = time + SAMPLE;
            return Some(self.sample());
        }
        None
    }

    fn rescan(&mut self) {
        self.look(0.12);
    }

    fn start(&mut self, plan: Plan) {
        self.kept.clear();
        self.names.clear();
        let mut at = 0.0;
        for step in plan.steps {
            self.plan_in(at, Event::Begin(step.key.clone()));
            at += 0.25 + 0.25 * self.roll() + if step.stops.is_empty() { 0.0 } else { 0.2 };
            self.plan_in(at, Event::Clear(Box::new(step)));
        }
        self.plan_in(at + 0.02, Event::Send(Update::Done));
    }

    fn pin(&mut self, worktree: PathBuf, on: bool) -> Result<(), String> {
        let found = self.truth.worktrees.iter_mut().find(|w| w.path == worktree);
        let w = found.ok_or("that worktree is gone")?;
        w.pinned = on.then(String::new);
        let id = w.repo.clone();
        let update = self.repo(&id, true);
        self.plan_in(0.03, Event::Send(update));
        Ok(())
    }

    fn undo(&mut self) {
        self.plan_in(0.7, Event::Restore);
    }

    fn undoable(&self) -> Option<Vec<String>> {
        (!self.names.is_empty()).then(|| self.names.clone())
    }
}

// ----------------------------------------------------------- what there is

fn home() -> PathBuf {
    std::env::var_os("HOME").filter(|h| h.len() > 1).map_or("/home/you".into(), PathBuf::from)
}

fn machine(scene: Scene, now: Epoch) -> World {
    let mut m = Maker { world: World { now, looking: true, here: home().join("code/storefront"), ..World::default() }, pid: 4100 };
    m.world.machine = Machine {
        mem_total: 31_900 * MB,
        mem_used: 7_100 * MB,
        disk_total: 994 * 1024 * MB,
        disk_free: 212 * 1024 * MB,
    };
    m.repo("storefront", 130);
    m.repo("billing-api", 41);
    m.repo("lantern", 210);
    m.repo("notes", 2);
    if scene != Scene::Empty {
        m.in_progress();
    }
    if matches!(scene, Scene::Usual | Scene::Stubborn) {
        m.left_behind();
    }
    m.world
}

struct Maker {
    world: World,
    pid: u32,
}

impl Maker {
    fn in_progress(&mut self) {
        let at = self.tree("storefront", "checkout-redesign", "claude/checkout-redesign", 0, 212);
        at.landed = Landed::Open { ahead: 4 };
        at.behind = 3;
        at.commits = commits(&["Move the address form into its own step", "Show delivery dates before payment", "Keep the cart open while paying", "Start on the new checkout"]);
        at.changes = changes(&[" M src/checkout/steps.tsx", " M src/checkout/address.tsx", "?? src/checkout/summary.tsx", "?? src/checkout/summary.test.tsx"]);
        let at = at.path.clone();
        let claude = self.unit("claude", Kind::Agent, &[], 412, &at, 2 * HOUR, 0).root.pid;
        self.unit("vite", Kind::Server, &[5173, 24678], 193, &at, 95 * 60, 0).parent = Parent::Agent(claude);
        self.unit("tsserver", Kind::Lsp, &[], 273, &at, 95 * 60, 0).parent = Parent::Agent(claude);

        let at = self.tree("billing-api", "webhooks-retry", "claude/webhooks-retry", 3 * HOUR, 64);
        at.landed = Landed::Open { ahead: 2 };
        at.commits = commits(&["Retry failed webhooks with a growing delay", "Store each delivery attempt"]);
        at.changes = changes(&[" M app/webhooks/queue.py"]);
        let at = at.path.clone();
        self.unit("claude", Kind::Agent, &[], 367, &at, 9 * HOUR, 3 * HOUR);
        self.unit("uvicorn", Kind::Server, &[8000], 103, &at, 4 * HOUR, 3 * HOUR).parent = Parent::Nobody;

        let at = self.tree("storefront", "perf-images", "claude/perf-images-lazy-loading-and-srcset", 5 * HOUR, 148);
        at.landed = Landed::Open { ahead: 1 };
        at.commits = commits(&["Load product images when they come into view"]);

        let at = self.tree("storefront", "a11y-pass", "claude/a11y-pass", 12 * DAY, 131);
        at.landed = Landed::Open { ahead: 1 };
        at.commits = commits(&["Label every form field"]);
        at.pinned = Some("demo for friday".into());

        let main = home().join("code/storefront");
        self.unit("storybook", Kind::Server, &[6006], 163, &main, 2 * DAY, 26 * HOUR);
        let nowhere = PathBuf::from("/var/lib/postgresql");
        self.unit("postgres", Kind::Service, &[5432], 88, &nowhere, 19 * DAY, 40).parent = Parent::Service;
    }

    fn left_behind(&mut self) {
        let at = self.tree("storefront", "fix-cart-rounding", "claude/fix-cart-rounding", 26 * HOUR, 188);
        at.landed = Landed::Merged;
        let at = at.path.clone();
        self.unit("vite", Kind::Server, &[5174], 223, &at, 27 * HOUR, 25 * HOUR).parent = Parent::Nobody;

        let at = self.tree("storefront", "upgrade-react-20", "claude/upgrade-react-20", 3 * DAY, 236);
        at.landed = Landed::Squashed;
        at.behind = 9;
        let at = at.path.clone();
        self.unit("tsserver", Kind::Lsp, &[], 253, &at, 3 * DAY, 3 * DAY).parent = Parent::Nobody;

        let at = self.tree("billing-api", "idempotency-keys", "claude/idempotency-keys", 4 * DAY, 97);
        at.landed = Landed::Merged;
        at.behind = 6;
        let at = at.path.clone();
        self.unit("pyright", Kind::Lsp, &[], 393, &at, 4 * DAY, 4 * DAY).parent = Parent::Nobody;

        self.tree("storefront", "scratch", "claude/scratch", 2 * DAY, 41).landed = Landed::Nothing;
        self.tree("notes", "offline-sync", "claude/offline-sync", 30 * HOUR, 6).landed = Landed::Merged;
        let at = self.tree("notes", "ghosty", "claude/ghosty", 8 * DAY, 0);
        at.landed = Landed::Merged;
        at.exists = false;
        at.disk = None;

        let at = self.tree("storefront", "search-facets", "codex/search-facets", 16 * DAY, 176);
        at.landed = Landed::Open { ahead: 6 };
        at.behind = 31;
        at.commits = commits(&["Remember the chosen facets in the address", "Count products per facet", "Collapse long facet lists", "Facets for size and colour", "Read facets from the index", "Sketch the facet panel"]);
        at.changes = changes(&[" M src/api/search.ts", " M src/search/facets.tsx", " M src/search/panel.tsx", "?? src/search/chips.tsx", "?? src/search/chips.css", "?? notes.md"]);
        let at = at.path.clone();
        self.unit("next", Kind::Server, &[3000], 333, &at, 16 * DAY, 15 * DAY).parent = Parent::Nobody;

        let at = self.tree("billing-api", "invoice-pdf", "invoice-pdf", 29 * DAY, 48);
        at.landed = Landed::Open { ahead: 2 };
        at.behind = 44;
        at.commits = commits(&["Page breaks between line items", "First invoice as a PDF"]);
        at.changes = changes(&[" M app/invoices/pdf.py", "?? app/invoices/fonts.py", "?? sample.pdf"]);

        let at = self.tree("billing-api", "stripe-sandbox", "claude/stripe-sandbox", 9 * DAY, 52);
        at.landed = Landed::Merged;
        at.behind = 12;
        at.local_files = vec![".env".into()];

        let gone = home().join("code/storefront/.claude/worktrees/hero-banner");
        let u = self.unit("vite", Kind::Server, &[5199], 153, &gone, 2 * DAY, 2 * DAY);
        u.parent = Parent::Nobody;
        u.cwd_gone = true;

        let done = [
            "claude/header-sticky", "claude/fix-login-loop", "claude/product-zoom", "claude/coupon-field", "claude/remove-moment",
            "claude/seo-titles", "claude/fix-flaky-cart-test", "claude/wishlist", "claude/lazy-routes", "codex/price-format",
            "codex/empty-cart", "claude/order-emails", "claude/dark-footer", "claude/bump-node",
        ];
        let now = self.world.now;
        if let Some(r) = self.world.repos.iter_mut().find(|r| r.name == "storefront") {
            for (i, name) in done.iter().enumerate() {
                r.branches.push(Branch {
                    name: name.to_string(),
                    sha: sha(name),
                    landed: if i % 3 == 0 { Landed::Squashed } else { Landed::Merged },
                    last_commit: now - (i as i64 + 6) * 2 * DAY,
                });
            }
        }
        let lantern = home().join("code/lantern");
        if let Some(w) = self.world.worktrees.iter_mut().find(|w| w.path == lantern) {
            let target = BuildDir { path: lantern.join("target"), name: "target".into(), bytes: 8_310 * MB, touched: now - 23 * DAY };
            w.touched = now - 23 * DAY;
            w.disk = Some(Disk { total: 8_352 * MB, builds: vec![target], repos: vec![] });
        }
    }

    fn repo(&mut self, name: &str, source_mb: u64) {
        let main = home().join("code").join(name);
        let id = main.join(".git");
        self.world.repos.push(Repo { id: id.clone(), name: name.into(), main: main.clone(), bare: false, base: "main".into(), branches: Vec::new() });
        self.world.worktrees.push(Worktree {
            path: main,
            repo: id,
            name: name.into(),
            branch: Some("main".into()),
            head: sha(name),
            is_main: true,
            exists: true,
            pinned: None,
            landed: Landed::Base,
            behind: 0,
            changes: Vec::new(),
            commits: Vec::new(),
            local_files: Vec::new(),
            touched: self.world.now - 5 * HOUR,
            disk: Some(Disk { total: source_mb * MB, builds: Vec::new(), repos: vec![] }),
            midway: None,
            trouble: None,
        });
    }

    fn tree(&mut self, repo: &str, name: &str, branch: &str, age: i64, disk_mb: u64) -> &mut Worktree {
        let main = home().join("code").join(repo);
        let path = main.join(".claude/worktrees").join(name);
        let builds = if disk_mb > 30 {
            vec![BuildDir { path: path.join("node_modules"), name: "node_modules".into(), bytes: disk_mb * MB * 4 / 5, touched: self.world.now - age }]
        } else {
            Vec::new()
        };
        self.world.worktrees.push(Worktree {
            path,
            repo: main.join(".git"),
            name: name.into(),
            branch: Some(branch.into()),
            head: sha(branch),
            is_main: false,
            exists: true,
            pinned: None,
            landed: Landed::Nothing,
            behind: 0,
            changes: Vec::new(),
            commits: Vec::new(),
            local_files: Vec::new(),
            touched: self.world.now - age,
            disk: Some(Disk { total: disk_mb * MB, builds, repos: vec![] }),
            midway: None,
            trouble: None,
        });
        self.world.worktrees.last_mut().expect("just added")
    }

    #[allow(clippy::too_many_arguments)]
    fn unit(&mut self, label: &str, kind: Kind, ports: &[u16], mb: u64, cwd: &Path, up: i64, idle: i64) -> &mut Unit {
        self.pid += 17;
        let id = |n: u32| ProcId { pid: self.pid + n, start: 90_000 + self.pid as u64 };
        let cmdline = match label {
            "vite" => format!("node node_modules/.bin/vite --port {}", ports[0]),
            "next" => format!("next dev --port {}", ports[0]),
            "uvicorn" => format!("python -m uvicorn app.main:app --reload --port {}", ports[0]),
            "storybook" => format!("node node_modules/.bin/storybook dev -p {}", ports[0]),
            "tsserver" => "node node_modules/typescript/lib/tsserver.js --stdio".into(),
            "pyright" => "node pyright/langserver.index.js --stdio".into(),
            "postgres" => "postgres -D /var/lib/postgresql/17/main".into(),
            other => other.into(),
        };
        let member = |n: u32, name: &str, memory: u64| Member { id: id(n), name: name.into(), cmdline: cmdline.clone(), memory };
        let mut members = vec![member(0, label, mb * MB)];
        if matches!(label, "vite" | "next" | "storybook") {
            members = vec![member(0, "npm", mb * MB / 5), member(1, "node", mb * MB * 3 / 5), member(2, "esbuild", mb * MB / 5)];
        }
        self.world.units.push(Unit {
            root: id(0),
            label: label.into(),
            kind,
            ports: ports.to_vec(),
            members,
            memory: mb * MB,
            cpu: 0.0,
            started: self.world.now - up,
            active: self.world.now - idle,
            cwd: Some(cwd.into()),
            cwd_gone: false,
            parent: Parent::Somebody,
        });
        self.world.units.last_mut().expect("just added")
    }
}

fn commits(subjects: &[&str]) -> Vec<Commit> {
    subjects.iter().map(|s| Commit { sha: sha(s), subject: s.to_string() }).collect()
}

fn changes(lines: &[&str]) -> Vec<Change> {
    lines.iter().map(|l| Change { code: l[..2].into(), path: l[3..].into() }).collect()
}

fn sha(of: &str) -> String {
    let h = of.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}{:016x}{:08x}", h.rotate_left(17), h as u32)
}
