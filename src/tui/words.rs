//! The words the screen puts together itself. See "Voice" in DESIGN.md.

use super::standin::{ago, bytes};
use crate::model::{
    Group, Item, Key, Kind, Landed, Outcome, Parent, Plan, Restored, Step, Unit, What, World, Worktree,
};
use std::path::Path;

/// How strongly a piece of text is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Text,
    Soft,
    Faint,
    Amber,
}

/// A line in an opened row: `branch   claude/fix-cart-rounding`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    /// Empty if it continues the one above.
    pub label: &'static str,
    pub text: String,
    pub tone: Tone,
}

pub fn count(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        _ if one.ends_with("ch") || one.ends_with("ss") => format!("{n} {one}es"),
        _ => format!("{n} {one}s"),
    }
}

/// `~/code/storefront`
pub fn short_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|h| h.len() > 1);
    match home.and_then(|h| path.strip_prefix(h).ok().map(|p| p.to_path_buf())) {
        Some(p) => format!("~/{}", p.display()),
        None => path.display().to_string(),
    }
}

/// `460 MB of disk and 1.0 GB of memory`. Empty if both are nothing.
pub fn amount(disk: u64, memory: u64) -> String {
    match (disk, memory) {
        (0, 0) => String::new(),
        (d, 0) => format!("{} of disk", bytes(d)),
        (0, m) => format!("{} of memory", bytes(m)),
        (d, m) => format!("{} of disk and {} of memory", bytes(d), bytes(m)),
    }
}

// ------------------------------------------------------------- opened rows

/// What to say about a row when it is opened, in at most `room` lines.
pub fn facts(world: &World, item: &Item, room: usize) -> Vec<Fact> {
    let mut out = Vec::new();
    let mut say = |label, text: String, tone| out.push(Fact { label, text, tone });
    match &item.key {
        Key::Worktree(path) => {
            let Some(w) = world.worktree(path) else { return out };
            let base = world.repo(&w.repo).map(|r| r.base.as_str()).unwrap_or("");
            if let Some(t) = &w.trouble {
                say("trouble", t.clone(), Tone::Amber);
            }
            if let Some(m) = &w.midway {
                say("trouble", format!("git is in the middle of a {m}"), Tone::Amber);
            }
            let mut branch = w.branch.clone().unwrap_or_else(|| "none, a commit is checked out".into());
            if w.behind > 0 && !base.is_empty() {
                branch += &format!(", {} behind {base}", count(w.behind, "commit"));
            }
            say("branch", branch, Tone::Soft);
            say("folder", short_path(path), Tone::Soft);
            // What is left after the fixed lines is shared between commits and files.
            let lists = [!w.commits.is_empty(), !w.changes.is_empty()].iter().filter(|b| **b).count();
            let used = 2 + w.trouble.is_some() as usize + w.midway.is_some() as usize + !w.local_files.is_empty() as usize;
            let each = (room.saturating_sub(used) / lists.max(1)).clamp(1, 5);
            let ahead = match w.landed {
                Landed::Open { ahead } => ahead,
                _ => w.commits.len(),
            };
            listing("commits", ahead, w.commits.iter().map(|c| c.subject.clone()), each, &mut say);
            listing("unsaved", w.changes.len(), w.changes.iter().map(|c| c.path.clone()), each, &mut say);
            if !w.local_files.is_empty() {
                let names: Vec<_> = w.local_files.iter().map(|p| p.display().to_string()).collect();
                say("only here", names.join(", "), Tone::Amber);
            }
        }
        Key::Branches(id) => {
            let Some(r) = world.repo(id) else { return out };
            let done = r.branches.iter().filter(|b| b.landed.is_safe());
            let names: Vec<_> = done.map(|b| b.name.clone()).collect();
            listing("branches", names.len(), names.into_iter(), room.clamp(1, 16), &mut say);
        }
        Key::Builds(path) => {
            let Some(w) = world.worktree(path) else { return out };
            say("folder", short_path(path), Tone::Soft);
            for (i, b) in w.disk.iter().flat_map(|d| &d.builds).take(room.max(2) - 1).enumerate() {
                let age = if b.touched > 0 { format!(", last built {} ago", ago(world.now - b.touched)) } else { String::new() };
                say(if i == 0 { "builds" } else { "" }, format!("{}, {}{age}", b.name, bytes(b.bytes)), Tone::Soft);
            }
        }
        Key::Unit(id) => {
            let Some(u) = world.unit(*id) else { return out };
            if let Some(c) = &u.cwd {
                let gone = if u.cwd_gone { ", deleted" } else { "" };
                say("folder", format!("{}{gone}", short_path(c)), Tone::Soft);
            }
            if let Some(m) = u.members.first() {
                say("command", m.cmdline.clone(), Tone::Soft);
            }
            let by = match &u.parent {
                Parent::Agent(pid) => {
                    let agent = world.units.iter().find(|a| a.root.pid == *pid);
                    format!(", by {}", agent.map_or("an agent", |a| a.label.as_str()))
                }
                Parent::Service => ", as a service".into(),
                Parent::Nobody => ", by something that has ended".into(),
                Parent::Somebody => String::new(),
            };
            say("started", format!("{} ago{by}", ago(world.now - u.started)), Tone::Soft);
            if u.ports.len() > 1 {
                let ports: Vec<_> = u.ports.iter().map(|p| format!(":{p}")).collect();
                say("ports", ports.join(" "), Tone::Soft);
            }
            let pids: Vec<_> = u.members.iter().map(|m| format!("{} {}", m.id.pid, m.name)).collect();
            listing("processes", pids.len(), pids.into_iter(), room.saturating_sub(4).clamp(1, 5), &mut say);
        }
    }
    out.truncate(room.max(1));
    out
}

/// Names below each other, the last line saying how many more there are.
fn listing(
    label: &'static str,
    total: usize,
    names: impl ExactSizeIterator<Item = String>,
    room: usize,
    say: &mut impl FnMut(&'static str, String, Tone),
) {
    let known = names.len();
    let shown = if total > room { room - 1 } else { known };
    let mut label = label;
    for name in names.take(shown) {
        say(label, name, Tone::Soft);
        label = "";
    }
    if total > shown {
        let text = if shown == 0 { total.to_string() } else { format!("and {} more", total - shown) };
        say(label, text, if shown == 0 { Tone::Soft } else { Tone::Faint });
    }
}

/// A running program as a row, for the other view and for stopping one alone.
pub fn program(world: &World, unit: &Unit, items: &[Item]) -> Item {
    let home = home_of(world, unit);
    let key = home.map(|w| Key::Worktree(w.path.clone()));
    let around = key.and_then(|k| items.iter().find(|i| i.key == k));
    let reason = if unit.cwd_gone {
        "its folder is gone".into()
    } else if unit.kind == Kind::Agent {
        doing(world, unit)
    } else if unit.kind == Kind::Service || unit.parent == Parent::Service {
        "a service".into()
    } else if around.is_some_and(|i| i.group == Group::CanGo) {
        "its worktree can go".into()
    } else if let Parent::Agent(pid) = unit.parent {
        let agent = world.units.iter().find(|a| a.root.pid == pid);
        format!("started by {}", agent.map_or("an agent", |a| a.label.as_str()))
    } else if unit.parent == Parent::Nobody {
        "left running".into()
    } else {
        String::new()
    };
    Item {
        key: Key::Unit(unit.root),
        group: Group::InProgress,
        name: unit.title(),
        repo: home.map(|w| w.name.clone()).or_else(|| {
            unit.cwd.as_ref().and_then(|c| c.file_name()).map(|n| n.to_string_lossy().into_owned())
        }),
        reason,
        careful: false,
        running: vec![unit.root],
        memory: unit.memory,
        disk: None,
        touched: unit.started,
    }
}

// ------------------------------------------------------------------- plans

/// `Clear 7 things?`
pub fn question(plan: &Plan) -> String {
    let all = |f: fn(&What) -> bool| plan.steps.iter().all(|s| f(&s.what));
    let n = plan.steps.len();
    if let [step] = plan.steps.as_slice() {
        return match &step.what {
            What::Stop => format!("Stop {}?", step.name),
            What::DeleteBranches { branches, repo } => {
                format!("Delete {} in {}?", count(branches.len(), "merged branch"), repo.name)
            }
            What::DeleteBuilds { dirs, .. } if dirs.is_empty() => format!("Stop what runs in {}?", step.name),
            What::DeleteBuilds { .. } => format!("Delete the build files of {}?", step.name),
            What::RemoveWorktree { .. } => format!("Clear {}?", step.name),
        };
    }
    if all(|w| matches!(w, What::Stop)) {
        format!("Stop {n} programs?")
    } else if all(|w| matches!(w, What::RemoveWorktree { .. })) {
        format!("Clear {n} worktrees?")
    } else {
        format!("Clear {n} things?")
    }
}

/// Exactly what a plan does. Names what it touches, once.
pub fn deeds(plan: &Plan, world: &World) -> Vec<Fact> {
    let mut out = Vec::new();
    let mut say = |label, text: String, tone| {
        if !text.is_empty() {
            out.push(Fact { label, text, tone });
        }
    };
    let one = plan.steps.len() == 1;
    let mut trees: Vec<&str> = Vec::new();
    let (mut with, mut without) = (0, 0);
    let mut own = String::new();
    for step in &plan.steps {
        if let What::RemoveWorktree { worktree, branch, .. } = &step.what {
            trees.push(&step.name);
            own = branch.clone().or(worktree.branch.clone()).unwrap_or_default();
            with += usize::from(branch.is_some());
            without += usize::from(branch.is_none() && worktree.branch.is_some());
        }
    }
    let removes = match (one, with, without) {
        _ if trees.is_empty() => String::new(),
        (true, 0, 0) => "the worktree".into(),
        (true, 0, _) => format!("the worktree; the branch {own} stays"),
        (true, ..) => format!("the worktree and its branch {own}"),
        (false, 0, 0) => count(trees.len(), "worktree"),
        (false, 0, _) => format!("{}; the branches stay", count(trees.len(), "worktree")),
        (false, 1, _) => format!("{} and its branch", count(trees.len(), "worktree")),
        (false, ..) => format!("{} and their branches", count(trees.len(), "worktree")),
    };
    say("removes", removes, Tone::Soft);
    if !one {
        say("", trees.join(", "), Tone::Faint);
    }
    let mut label = "deletes";
    for step in &plan.steps {
        match &step.what {
            What::DeleteBranches { repo, branches } => {
                let names: Vec<_> = branches.iter().map(|(n, _)| n.as_str()).collect();
                if one {
                    say(label, names.join(", "), Tone::Soft);
                } else {
                    say(label, format!("{} in {}", count(names.len(), "merged branch"), repo.name), Tone::Soft);
                }
                label = "";
            }
            What::DeleteBuilds { root, dirs } => {
                let place = root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                for d in dirs {
                    say(label, format!("{place}/{}, {} that can be built again", d.name, bytes(d.bytes)), Tone::Soft);
                    label = "";
                }
            }
            _ => {}
        }
    }
    // Whoever is in there comes first, and by name.
    let mut label = "stops";
    let all = || plan.steps.iter().flat_map(|s| &s.stops);
    for s in all() {
        let Some(u) = world.unit(s.root).filter(|u| u.is_somebody()) else { continue };
        let place = home_of(world, u).map(|w| format!(" in {}", w.name)).unwrap_or_default();
        say(label, format!("{}, {}{place}", s.title, doing(world, u)), Tone::Amber);
        label = "";
    }
    let others: Vec<_> = all().filter(|s| !world.unit(s.root).is_some_and(|u| u.is_somebody())).map(|s| s.title.as_str()).collect();
    if !(one && matches!(plan.steps[0].what, What::Stop)) {
        say(label, others.join(", "), Tone::Soft);
    } else if let Some(u) = all().next().and_then(|s| world.unit(s.root)) {
        let place = u.cwd.as_ref().map(|c| format!(" in {}", short_path(c))).unwrap_or_default();
        say(label, format!("{}{place}", count(u.members.len(), "process")), Tone::Soft);
    }
    let mut label = "only here";
    for step in &plan.steps {
        if let Some(k) = &step.keeps {
            say(label, if one { k.clone() } else { format!("{}: {k}", step.name) }, Tone::Amber);
            label = "";
        }
    }
    out
}

/// `working`, `idle for 3h`
fn doing(world: &World, unit: &Unit) -> String {
    match ago(world.now - unit.active).as_str() {
        "now" => "working".into(),
        t => format!("idle for {t}"),
    }
}

fn home_of<'a>(world: &'a World, unit: &Unit) -> Option<&'a Worktree> {
    world.home_of(unit).filter(|_| !unit.cwd_gone)
}

/// What makes saying yes easy.
pub fn comfort(plan: &Plan) -> &'static str {
    let undoable = |s: &Step| matches!(s.what, What::RemoveWorktree { .. } | What::DeleteBranches { .. });
    let kept = plan.steps.iter().any(|s| s.keeps.is_some());
    match plan.steps.iter().filter(|s| undoable(s)).count() {
        0 => "",
        _ if kept => "What is only here is kept for 30 days. u brings it back.",
        _ => "u brings it back, for 30 days.",
    }
}

/// `5 worktrees cleared, 460 MB back. u undoes it.`
pub fn result(outcomes: &[Outcome], plan: &Plan) -> String {
    let done: Vec<_> = outcomes.iter().filter(|o| o.result.is_ok()).collect();
    let failed: Vec<_> = outcomes.iter().filter(|o| o.result.is_err()).collect();
    let (mut disk, mut memory, mut undoable) = (0, 0, false);
    for freed in done.iter().filter_map(|o| o.result.as_ref().ok()) {
        disk += freed.disk;
        memory += freed.memory;
        undoable |= freed.undoable;
    }
    let mut out = String::new();
    if !done.is_empty() {
        let all = |f: fn(&Key) -> bool| done.iter().all(|o| f(&o.key));
        let one = done.len() == 1;
        let branches = plan.steps.iter().find_map(|s| match &s.what {
            What::DeleteBranches { branches, .. } => Some(branches.len()),
            _ => None,
        });
        out = if all(|k| matches!(k, Key::Unit(_))) {
            if one { format!("{} stopped", done[0].name) } else { format!("{} programs stopped", done.len()) }
        } else if let (true, Some(n)) = (all(|k| matches!(k, Key::Branches(_))), branches) {
            format!("{} deleted", count(n, "branch"))
        } else if one {
            format!("{} cleared", done[0].name)
        } else if all(|k| matches!(k, Key::Worktree(_))) {
            format!("{} worktrees cleared", done.len())
        } else {
            format!("{} things cleared", done.len())
        };
        let back = match (disk, memory) {
            (d, 0) if d > 0 => bytes(d),
            (d, m) => amount(d, m),
        };
        if !back.is_empty() {
            out += &format!(", {back} back");
        }
        out += ".";
    }
    match failed.as_slice() {
        [] if undoable => out += " u undoes it.",
        [] => {}
        [one] => {
            let why = one.result.as_ref().err().map(String::as_str).unwrap_or("");
            out += &format!(" {} is still here: {}.", one.name, why.trim_end_matches('.'));
        }
        many => out += &format!(" {} are still here; the rows say why.", many.len()),
    }
    out.trim_start().to_string()
}

pub fn back_again(restored: &Restored) -> String {
    let mut out = match restored.names.as_slice() {
        [] => String::new(),
        [one] => format!("{one} is back."),
        many => format!("{} things are back.", many.len()),
    };
    if let Some(p) = restored.problems.first() {
        out += &format!(" {}.", p.trim_end_matches('.'));
        if restored.problems.len() > 1 {
            out += &format!(" And {} more like it.", restored.problems.len() - 1);
        }
    }
    if out.is_empty() { "There was nothing to bring back.".into() } else { out.trim_start().to_string() }
}

/// Behind the name of a program in an opened row.
pub fn about_program(world: &World, unit: &Unit) -> String {
    let mut parts = Vec::new();
    if unit.kind == Kind::Agent {
        parts.push(doing(world, unit));
    }
    if unit.ports.len() > 1 {
        parts.push(unit.ports[1..].iter().map(|p| format!("also :{p}")).collect::<Vec<_>>().join(" "));
    }
    if unit.members.len() > 1 {
        parts.push(count(unit.members.len(), "process"));
    }
    parts.push(format!("started {} ago", ago(world.now - unit.started)));
    parts.join(", ")
}

/// Next to the heart while looking at what is running.
pub fn running_sentence(rows: &[Item], world: &World) -> String {
    let units = || rows.iter().filter_map(|r| r.running.first()).filter_map(|id| world.unit(*id));
    let agents = units().filter(|u| u.kind == Kind::Agent).count();
    let memory: u64 = rows.iter().map(|r| r.memory).sum();
    let programs = rows.len() - agents;
    let who = match (agents, programs) {
        (0, 0) => return "Nothing is running.".into(),
        (0, n) => format!("{} running", count(n, "program")),
        (a, 0) => format!("{} running", count(a, "agent")),
        (a, n) => format!("{} and {} running", count(a, "agent"), count(n, "program")),
    };
    format!("{who}. {} of memory between them.", bytes(memory))
}
