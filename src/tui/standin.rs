//! Temporary: until triage and act are joined.
#![allow(clippy::all)]
use crate::model::*;
use std::path::Path;

#[derive(Clone, Copy)]
pub struct Choices { pub branches: bool }

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

pub fn items(world: &World, _policy: &Policy) -> Vec<Item> {
    let mut out = Vec::new();
    let repo_name = |id: &Path| world.repo(id).map(|r| r.name.clone());
    for w in &world.worktrees {
        let mut inside: Vec<&Unit> = world.units.iter().filter(|u| world.home_of(u).map(|h| &h.path) == Some(&w.path)).collect();
        inside.sort_by_key(|u| (u.kind != Kind::Agent, u.kind != Kind::Server, std::cmp::Reverse(u.memory)));
        let agent = inside.iter().any(|u| u.is_somebody());
        let old = world.now - w.touched > 7 * 86_400;
        let mut careful = false;
        let (group, reason) = if w.is_main {
            if inside.is_empty() { continue; }
            (Group::Kept, "main checkout".to_string())
        } else if let Some(r) = &w.pinned {
            (Group::Kept, if r.is_empty() { "pinned".into() } else { r.clone() })
        } else if !w.exists {
            (Group::CanGo, "folder is gone".into())
        } else {
            let mut parts = vec![];
            if let Landed::Open { ahead } = w.landed { parts.push(plural(ahead, "commit")); }
            if !w.changes.is_empty() { parts.push(plural(w.changes.len(), "unsaved file")); }
            if !w.local_files.is_empty() && parts.is_empty() { parts.push(format!("{} is only here", w.local_files[0].display())); }
            careful = !parts.is_empty();
            let word = if careful { parts.join(", ") } else { match w.landed { Landed::Merged => "merged", Landed::Squashed => "squash-merged", _ => "nothing in it" }.to_string() };
            (if !careful && !agent { Group::CanGo } else if old && !agent { Group::Quiet } else { Group::InProgress }, word)
        };
        out.push(Item {
            key: Key::Worktree(w.path.clone()), group, name: w.name.clone(),
            repo: if w.is_main { None } else { repo_name(&w.repo) }, reason, careful,
            running: inside.iter().map(|u| u.root).collect(), memory: inside.iter().map(|u| u.memory).sum(),
            disk: w.disk.as_ref().map(|d| if w.is_main { d.builds_total() } else { d.total }), touched: w.touched,
        });
    }
    for r in &world.repos {
        let n = r.branches.iter().filter(|b| b.landed.is_safe()).count();
        if n > 0 {
            out.push(Item { key: Key::Branches(r.id.clone()), group: Group::CanGo, name: format!("{n} merged branches"), repo: Some(r.name.clone()),
                reason: "not checked out".into(), careful: false, running: vec![], memory: 0, disk: Some(0), touched: r.branches.iter().map(|b| b.last_commit).max().unwrap_or(0) });
        }
        if let Some(d) = world.worktree(&r.main).and_then(|w| w.disk.as_ref()) {
            let newest = d.builds.iter().map(|b| b.touched).max().unwrap_or(0);
            if d.builds_total() > 1 << 30 && world.now - newest > 14 * 86400 {
                out.push(Item { key: Key::Builds(r.main.clone()), group: Group::CanGo, name: format!("{}/{}", r.name, d.builds[0].name), repo: None,
                    reason: "build files".into(), careful: false, running: vec![], memory: 0, disk: Some(d.builds_total()), touched: newest });
            }
        }
    }
    for u in &world.units {
        if world.home_of(u).is_some() || u.kind == Kind::Service { continue; }
        out.push(Item { key: Key::Unit(u.root), group: Group::CanGo, name: u.title(), repo: None, reason: "its folder is gone".into(), careful: false,
            running: vec![u.root], memory: u.memory, disk: Some(0), touched: u.active });
    }
    out.sort_by(|a, b| a.group.cmp(&b.group).then((b.memory + b.disk.unwrap_or(0)).cmp(&(a.memory + a.disk.unwrap_or(0)))).then(a.name.cmp(&b.name)));
    out
}

pub fn sentence(world: &World, items: &[Item]) -> String {
    let go: Vec<&Item> = items.iter().filter(|i| i.group == Group::CanGo).collect();
    if go.is_empty() { return if world.looking { "Looking around.".into() } else { "Nothing left behind.".into() }; }
    let disk: u64 = go.iter().filter_map(|i| i.disk).sum();
    let mem: u64 = go.iter().map(|i| i.memory).sum();
    let what = match (disk > 0, mem > 0) {
        (true, true) => format!("{} of disk and {} of memory", bytes(disk), bytes(mem)),
        (true, false) => format!("{} of disk", bytes(disk)), (false, true) => format!("{} of memory", bytes(mem)), _ => String::new() };
    let head = if go.len() == 1 { "1 thing can go.".to_string() } else { format!("{} things can go.", go.len()) };
    if what.is_empty() { head } else { format!("{head} You'd get back {what}.") }
}

pub fn wellness(items: &[Item]) -> f32 {
    1.0 - (items.iter().filter(|i| i.group == Group::CanGo).count() as f32 / 10.0).min(1.0)
}

pub fn bytes(n: u64) -> String {
    let (kb, mb, gb) = (1u64 << 10, 1u64 << 20, 1u64 << 30);
    if n >= 10 * gb { format!("{} GB", (n + gb / 2) / gb) } else if n >= gb { format!("{:.1} GB", n as f64 / gb as f64) }
    else if n >= mb { format!("{} MB", (n + mb / 2) / mb) } else { format!("{} KB", (n + kb - 1) / kb) }
}

pub fn ago(s: i64) -> String {
    match s { i64::MIN..=59 => "now".into(), 60..=3599 => format!("{}m", s / 60), 3600..=86_399 => format!("{}h", s / 3600), 86_400..=5_184_000 => format!("{}d", s / 86400), _ => format!("{}w", s / 604_800) }
}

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
            Key::Branches(id) => { let Some(r) = world.repo(id) else { continue }; (What::DeleteBranches { repo: r.clone(), branches: r.branches.iter().filter(|b| b.landed.is_safe()).map(|b| (b.name.clone(), b.sha.clone())).collect() }, None) }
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
