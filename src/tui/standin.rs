//! Temporary: until triage and act are joined.
#![allow(clippy::all)]
use crate::model::*;
use std::path::Path;

#[derive(Clone, Copy)]
pub struct Choices { pub branches: bool }

pub fn clear(world: &World, items: &[&Item], choices: Choices) -> Plan {
    let stop = |id: &ProcId| world.unit(*id).map(|u| Stop { root: u.root, title: u.title(), members: u.members.iter().map(|m| m.id).collect() });
    let mut steps = vec![];
    for i in items {
        let stops: Vec<Stop> = i.running.iter().filter_map(stop).collect();
        let (what, keeps) = match &i.key {
            Key::Worktree(p) => {
                let Some(w) = world.worktree(p) else { continue };
                let Some(r) = world.repo(&w.repo) else { continue };
                if w.is_main { (What::DeleteBuilds { root: p.clone(), dirs: w.disk.clone().unwrap_or_default().builds }, None) } else {
                    (What::RemoveWorktree { worktree: Box::new(w.clone()), repo: r.clone(), branch: w.branch.clone().filter(|_| choices.branches) }, i.careful.then(|| i.reason.clone())) }
            }
            Key::Unit(_) => (What::Stop, None),
            Key::Branches(id) => { let Some(r) = world.repo(id) else { continue }; (What::DeleteBranches { repo: r.clone(), branches: crate::triage::merged_branches(r, world.now).into_iter().map(|b| (b.name.clone(), b.sha.clone())).collect() }, None) }
            Key::Builds(p) => { if let Some(s) = trim(world, p).steps.pop() { steps.push(s); } continue; }
        };
        steps.push(Step { key: i.key.clone(), name: i.name.clone(), what, stops, disk: i.disk.unwrap_or(0), memory: i.memory, keeps });
    }
    Plan { steps }
}

pub fn trim(world: &World, checkout: &Path) -> Plan {
    let Some(w) = world.worktree(checkout) else { return Plan::default() };
    let d = w.disk.clone().unwrap_or_default();
    if d.builds.is_empty() { return Plan::default(); }
    Plan { steps: vec![Step { key: Key::Builds(checkout.into()), name: w.name.clone(), disk: d.builds_total(), what: What::DeleteBuilds { root: checkout.into(), dirs: d.builds }, stops: vec![], memory: 0, keeps: None }] }
}
