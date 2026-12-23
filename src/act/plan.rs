//! Items -> Plan. Decides everything; `run` only carries it out.

use super::folder;
use crate::model::{
    BuildDir, Item, Key, Kind, Landed, Outcome, Plan, ProcId, Repo, Stays, Step, Stop, Unit, What, World, Worktree,
};
use crate::triage::{self, bytes, count};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct Choices {
    /// Delete the branch together with its worktree.
    pub branches: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Choices { branches: true }
    }
}

/// The plan for clearing `items`. Main checkouts are never removed: asked to
/// clear one, the plan stops what runs in it and deletes its build folders.
///
/// Everything in `items` was asked for by name. So a pinned worktree, or one
/// with somebody in it, is cleared if it is among them. Leaving those out of a
/// sweep is up to the caller.
pub fn clear(world: &World, items: &[&Item], choices: Choices) -> Plan {
    let mut plan = Plan::default();
    let mut making = Making { world, items, choices, stopped: HashSet::new() };
    // Worktrees first, whatever the order: they say which programs are stopped
    // along with them, and those need no step of their own.
    let mut steps: Vec<Option<Result<Step, String>>> = items.iter().map(|_| None).collect();
    for (item, step) in items.iter().zip(&mut steps) {
        if let Key::Worktree(path) = &item.key {
            *step = world.worktree(path).map(|w| making.worktree(item, w));
        }
    }
    for (item, step) in items.iter().zip(&mut steps) {
        match &item.key {
            Key::Worktree(_) => {}
            Key::Unit(id) => *step = making.unit(item, *id).map(Ok),
            Key::Branches(repo) => *step = world.repo(repo).and_then(|r| making.branches(item, r)).map(Ok),
            Key::Builds(path) => {
                let along = items.iter().any(|i| i.key == Key::Worktree(path.clone()));
                let checkout = world.worktree(path).filter(|_| !along);
                *step = checkout.map(|w| builds(world, w, &item.key, &item.name));
            }
        }
    }
    for (item, step) in items.iter().zip(steps) {
        match step {
            Some(Ok(step)) => insert(&mut plan.steps, step),
            Some(Err(why)) => plan.stays.push(Stays { key: item.key.clone(), name: item.name.clone(), why }),
            None => {}
        }
    }
    plan
}

/// The plan for deleting the build folders of a checkout. Stops nothing: if a
/// program may need them, they stay.
pub fn trim(world: &World, checkout: &Path) -> Plan {
    let mut plan = Plan::default();
    let Some(w) = world.worktree(checkout) else { return plan };
    let (key, name) = (Key::Builds(w.path.clone()), triage::name(world, w));
    match builds(world, w, &key, &name) {
        Ok(step) => plan.steps.push(step),
        Err(why) => plan.stays.push(Stays { key, name, why }),
    }
    plan
}

/// At the end, or before the worktree it is inside of.
fn insert(steps: &mut Vec<Step>, step: Step) {
    let outer = |s: &Step| match (&s.what, &step.what) {
        (What::RemoveWorktree { worktree: outer, .. }, What::RemoveWorktree { worktree: inner, .. }) => {
            inner.path != outer.path && inner.path.starts_with(&outer.path)
        }
        _ => false,
    };
    let at = steps.iter().position(outer).unwrap_or(steps.len());
    steps.insert(at, step);
}

struct Making<'a> {
    world: &'a World,
    items: &'a [&'a Item],
    choices: Choices,
    /// Units that are part of a step already.
    stopped: HashSet<ProcId>,
}

impl Making<'_> {
    fn worktree(&mut self, item: &Item, w: &Worktree) -> Result<Step, String> {
        let world = self.world;
        let repo = world.repo(&w.repo).ok_or("its repository could not be read")?;
        // With a bare repo, the checkout of the base branch is what others are made from.
        let is_base = repo.bare && w.exists && w.landed == Landed::Base;
        let is_main = w.is_main || is_base || w.path == repo.main || repo.id.starts_with(&w.path);
        if !is_main {
            self.can_remove(w)?;
        }

        let here: Vec<&Unit> = world
            .units
            .iter()
            .filter(|u| triage::home(world, u).is_some_and(|home| home.path == w.path))
            .collect();
        let mut company = somebody(&here);
        // An agent can work in here and run elsewhere. That is worth a warning,
        // but it is not a program of this row, so it goes on.
        let holds = |u: &&Unit| w.locked_by().is_some_and(|pid| u.members.iter().any(|m| m.id.pid == pid));
        if let Some(agent) = world.units.iter().find(holds).filter(|a| !here.iter().any(|u| u.root == a.root)) {
            company.insert(0, (agent.root, agent.label.clone()));
        }
        let units = here.iter().filter(|u| u.kind != Kind::Shell && self.stopped.insert(u.root));
        let units: Vec<&Unit> = units.copied().collect();
        let mut step = Step {
            key: item.key.clone(),
            name: item.name.clone(),
            what: What::Stop,
            stops: units.iter().map(|u| stop(u)).collect(),
            somebody: company,
            disk: 0,
            memory: units.iter().map(|u| u.memory).sum(),
            keeps: None,
        };
        if is_main {
            match build_dirs(w) {
                Ok(dirs) => {
                    step.disk = dirs.iter().map(|d| d.bytes).sum();
                    step.what = What::DeleteBuilds { root: w.path.clone(), dirs };
                }
                Err(why) if step.stops.is_empty() => {
                    return Err(format!("a main checkout is never removed, and {why}"));
                }
                Err(_) => {}
            }
            return Ok(step);
        }
        let branch = w.branch.clone().filter(|b| self.choices.branches && self.is_free(repo, w, b));
        step.disk = w.disk.as_ref().map_or(0, |d| d.total);
        step.keeps = keeps(w, branch.is_some());
        step.what = What::RemoveWorktree { worktree: Box::new(w.clone()), repo: repo.clone(), branch };
        Ok(step)
    }

    /// Reasons that are known beforehand. `run` finds the others.
    fn can_remove(&self, w: &Worktree) -> Result<(), String> {
        if !w.exists {
            return Ok(());
        }
        if let Some(operation) = &w.midway {
            return Err(format!("git is {} there", triage::in_the_middle(operation)));
        }
        if let Some(repo) = w.disk.as_ref().and_then(|d| d.repos.first()) {
            return Err(folder::has_work(repo.as_ref()));
        }
        let asked = |path: &Path| self.items.iter().any(|i| i.key == Key::Worktree(path.to_owned()));
        let inside = self.world.worktrees.iter().find(|other| {
            other.exists && other.path != w.path && other.path.starts_with(&w.path) && !asked(&other.path)
        });
        match inside {
            Some(other) => Err(format!("the worktree {} is inside it", triage::name(self.world, other))),
            None => Ok(()),
        }
    }

    /// May this branch go together with `w`?
    fn is_free(&self, repo: &Repo, w: &Worktree, branch: &str) -> bool {
        // Without commits there is no branch yet, just its name.
        let exists = !w.head.is_empty() && w.landed != Landed::Unborn;
        // With the folder gone long ago, the branch is where its work lives on.
        // The row says nothing about that work, so it must not be touched.
        let only_there = !w.exists && !w.landed.is_safe();
        // Then the branch is not where HEAD is.
        let is_midway = w.midway.is_some();
        let is_base = branch == repo.base || w.landed == Landed::Base || triage::is_long_lived(branch);
        let is_shared = self.world.worktrees.iter().any(|other| {
            other.repo == w.repo && other.path != w.path && other.branch.as_deref() == Some(branch)
        });
        exists && !only_there && !is_midway && !is_base && !is_shared
    }

    fn unit(&mut self, item: &Item, id: ProcId) -> Option<Step> {
        let unit = self.world.unit(id)?;
        self.stopped.insert(id).then(|| Step {
            key: item.key.clone(),
            name: item.name.clone(),
            what: What::Stop,
            stops: vec![stop(unit)],
            somebody: somebody(&[unit]),
            disk: 0,
            memory: unit.memory,
            keeps: None,
        })
    }

    fn branches(&self, item: &Item, repo: &Repo) -> Option<Step> {
        // The same ones that the row is about.
        let branches = triage::merged_branches(repo, self.world.now);
        let branches: Vec<_> = branches.into_iter().map(|b| (b.name.clone(), b.sha.clone())).collect();
        (!branches.is_empty()).then(|| Step {
            key: item.key.clone(),
            name: item.name.clone(),
            what: What::DeleteBranches { repo: repo.clone(), branches },
            stops: Vec::new(),
            somebody: Vec::new(),
            disk: 0,
            memory: 0,
            keeps: None,
        })
    }
}

fn builds(world: &World, w: &Worktree, key: &Key, name: &str) -> Result<Step, String> {
    let dirs = build_dirs(w)?;
    let here = world.units.iter().filter(|u| triage::home(world, u).is_some_and(|home| home.path == w.path));
    let needs_them = |u: &&Unit| matches!(u.kind, Kind::Server | Kind::Build | Kind::Test | Kind::Other);
    if let Some(unit) = here.clone().find(needs_them) {
        return Err(format!("{} is using its build files", unit.title()));
    }
    Ok(Step {
        key: key.clone(),
        name: name.to_owned(),
        stops: Vec::new(),
        somebody: somebody(&here.collect::<Vec<_>>()),
        disk: dirs.iter().map(|d| d.bytes).sum(),
        memory: 0,
        keeps: None,
        what: What::DeleteBuilds { root: w.path.clone(), dirs },
    })
}

fn build_dirs(w: &Worktree) -> Result<Vec<BuildDir>, String> {
    match &w.disk {
        None => Err("its build files are not measured yet".into()),
        Some(disk) if disk.builds.is_empty() => Err("there are no build files in it".into()),
        Some(disk) => Ok(disk.builds.clone()),
    }
}

fn stop(unit: &Unit) -> Stop {
    Stop {
        root: unit.root,
        title: unit.title(),
        members: unit.members.iter().map(|m| m.id).collect(),
    }
}

fn somebody(units: &[&Unit]) -> Vec<(ProcId, String)> {
    let named = |kind: Kind| units.iter().filter(move |u| u.kind == kind).map(|u| (u.root, u.label.clone()));
    [Kind::Agent, Kind::Editor, Kind::Shell].into_iter().flat_map(named).collect()
}

/// What exists only in this worktree, in words. `with_branch`: its branch is
/// deleted too. If it is not, the commits are safe on it.
fn keeps(w: &Worktree, with_branch: bool) -> Option<String> {
    if w.trouble.is_some() && w.exists {
        // We do not know what there is, so nothing is left out.
        return Some("everything that is only there".into());
    }
    let mut parts = Vec::new();
    if with_branch || w.branch.is_none() {
        match w.landed {
            Landed::Open { ahead } => parts.push(count(ahead, "commit", "commits")),
            Landed::Unknown => parts.push("its commits".into()),
            _ => {}
        }
    }
    if !w.changes.is_empty() {
        parts.push(count(w.changes.len(), "unsaved file", "unsaved files"));
    }
    let mut local = w.local_files.iter().map(|p| p.display().to_string());
    match w.local_files.len() {
        0 => {}
        1 | 2 => parts.extend(local),
        n => {
            parts.extend(local.next());
            parts.push(format!("{} other local files", n - 1));
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

// ------------------------------------------------------------------- in words

/// What a plan comes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub worktrees: usize,
    /// Checkouts whose build folders are deleted.
    pub builds: usize,
    /// Branches deleted by themselves; not those that go with a worktree.
    pub branches: usize,
    /// Programs stopped, wherever they run.
    pub programs: usize,
    pub disk: u64,
    pub memory: u64,
}

impl Step {
    /// The branch of a removed worktree, if it is not deleted with it.
    pub fn branch_that_stays(&self) -> Option<&str> {
        match &self.what {
            What::RemoveWorktree { worktree, branch: None, .. } => worktree.branch.as_deref(),
            _ => None,
        }
    }
}

impl Plan {
    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        for step in &self.steps {
            match &step.what {
                What::RemoveWorktree { .. } => t.worktrees += 1,
                What::DeleteBuilds { .. } => t.builds += 1,
                What::DeleteBranches { branches, .. } => t.branches += branches.len(),
                What::Stop => {}
            }
            t.programs += step.stops.len();
            t.disk += step.disk;
            t.memory += step.memory;
        }
        t
    }

    /// `Clear 5 worktrees and stop 3 programs?`
    pub fn headline(&self) -> String {
        match self.deeds(false).as_str() {
            "" => "There is nothing to clear.".into(),
            deeds => format!("{}?", capital(deeds)),
        }
    }

    /// `clear 5 worktrees and stop 3 programs`, or `cleared 5 worktrees` if it `is_done`.
    pub fn deeds(&self, is_done: bool) -> String {
        let [clear, delete, stop] =
            if is_done { ["cleared", "deleted", "stopped"] } else { ["clear", "delete", "stop"] };
        let mut parts = Vec::new();
        if let Some(what) = name_or_count(&self.worktrees(), "worktrees") {
            parts.push(format!("{clear} {what}"));
        }
        if let Some(whose) = name_or_count(&self.built(), "checkouts") {
            parts.push(format!("{delete} the build files of {whose}"));
        }
        let t = self.totals();
        if t.branches > 0 {
            parts.push(format!("{delete} {}", count(t.branches, "merged branch", "merged branches")));
        }
        // Programs that stopped with their worktree go without saying.
        let goes_along = |s: &Step| matches!(s.what, What::RemoveWorktree { .. });
        let programs = self.programs(|s| !(is_done && goes_along(s)));
        if let Some(what) = name_or_count(&programs, "programs") {
            parts.push(format!("{stop} {what}"));
        }
        and(&parts)
    }

    /// What came of it: `5 worktrees cleared, 460 MB back.`
    pub fn result(&self, outcomes: &[Outcome]) -> String {
        let step_of = |o: &Outcome| self.steps.iter().find(|s| s.key == o.key);
        let mut done = Plan::default();
        let (mut disk, mut memory) = (0, 0);
        let mut failed = Vec::new();
        for outcome in outcomes {
            match &outcome.result {
                Ok(freed) => {
                    disk += freed.disk;
                    memory += freed.memory;
                    done.steps.extend(step_of(outcome).cloned());
                }
                Err(why) => failed.push((outcome, why)),
            }
        }

        let mut parts = Vec::new();
        if let Some(what) = name_or_count(&done.worktrees(), "worktrees") {
            parts.push(format!("{what} cleared"));
        }
        if let Some(whose) = name_or_count(&done.built(), "checkouts") {
            let build = if parts.is_empty() { "Build" } else { "build" };
            parts.push(format!("{build} files of {whose} deleted"));
        }
        let t = done.totals();
        if t.branches > 0 {
            parts.push(format!("{} deleted", count(t.branches, "branch", "branches")));
        }
        // Programs that stopped with their worktree go without saying.
        let programs = done.programs(|s| matches!(s.what, What::Stop));
        if let Some(what) = name_or_count(&programs, "programs") {
            parts.push(format!("{what} stopped"));
        }
        let mut text = and(&parts);
        if !text.is_empty() {
            text += &match triage::amount(disk, memory) {
                None => ".".into(),
                // Disk is what everybody thinks of.
                Some(_) if triage::amount(0, memory).is_none() => format!(", {} back.", bytes(disk)),
                Some(amount) => format!(", {amount} back."),
            };
        }
        let failed = match failed.as_slice() {
            [] => return text,
            [(outcome, why)] => {
                let stop = step_of(outcome).is_some_and(|s| matches!(s.what, What::Stop));
                let verb = if stop { "stopped" } else { "cleared" };
                format!("{} could not be {verb}: {why}.", outcome.name)
            }
            many => format!("{} could not be cleared.", many.len()),
        };
        format!("{text} {failed}").trim_start().to_owned()
    }

    fn worktrees(&self) -> Vec<String> {
        let removed = self.steps.iter().filter(|s| matches!(s.what, What::RemoveWorktree { .. }));
        removed.map(|s| s.name.clone()).collect()
    }

    /// Checkouts whose build folders go.
    fn built(&self) -> Vec<String> {
        let roots = self.steps.iter().filter_map(|s| match &s.what {
            What::DeleteBuilds { root, .. } => root.file_name(),
            _ => None,
        });
        roots.map(|name| name.to_string_lossy().into_owned()).collect()
    }

    fn programs(&self, of: impl Fn(&Step) -> bool) -> Vec<String> {
        self.steps.iter().filter(|s| of(s)).flat_map(|s| &s.stops).map(|s| s.title.clone()).collect()
    }
}

/// One is called by its name, several are counted.
fn name_or_count(names: &[String], what: &str) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(one.clone()),
        many => Some(format!("{} {what}", many.len())),
    }
}

/// `Clear it`
pub fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or(String::new(), |first| format!("{}{}", first.to_uppercase(), letters.as_str()))
}

/// `a, b and c`
fn and(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}
