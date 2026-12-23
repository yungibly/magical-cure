//! The words the screen puts together itself. See "Voice" in DESIGN.md.

use crate::triage::{self, ago, bytes, tilde};
use crate::model::{
    Group, Item, Key, Kind, Landed, Outcome, Parent, Plan, Restored, Step, Unit, What, World,
};

/// How strongly a piece of text is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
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
                say("trouble", format!("git is {}", triage::in_the_middle(m)), Tone::Amber);
            }
            let mut branch = w.branch.clone().unwrap_or_else(|| "none, a commit is checked out".into());
            if w.behind > 0 && !base.is_empty() {
                branch += &format!(", {} behind {base}", count(w.behind, "commit"));
            }
            say("branch", branch, Tone::Soft);
            say("folder", tilde(path), Tone::Soft);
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
            let done = triage::merged_branches(r, world.now);
            let names: Vec<_> = done.iter().map(|b| b.name.clone()).collect();
            listing("branches", names.len(), names.into_iter(), room.clamp(1, 16), &mut say);
        }
        Key::Builds(path) => {
            let Some(w) = world.worktree(path) else { return out };
            say("folder", tilde(path), Tone::Soft);
            for (i, b) in w.disk.iter().flat_map(|d| &d.builds).take(room.max(2) - 1).enumerate() {
                let age = if b.touched > 0 { format!(", last built {}", since(world.now - b.touched)) } else { String::new() };
                say(if i == 0 { "builds" } else { "" }, format!("{}, {}{age}", b.name, bytes(b.bytes)), Tone::Soft);
            }
        }
        Key::Unit(id) => {
            let Some(u) = world.unit(*id) else { return out };
            if let Some(c) = &u.cwd {
                let gone = if u.cwd_gone { ", deleted" } else { "" };
                say("folder", format!("{}{gone}", tilde(c)), Tone::Soft);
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
            say("started", format!("{}{by}", since(world.now - u.started)), Tone::Soft);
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
    if room < 2 {
        let all: Vec<_> = names.collect();
        if !all.is_empty() {
            say(label, all.join(", "), Tone::Soft);
        }
        return;
    }
    let shown = if total > room { room - 1 } else { names.len() };
    let mut label = label;
    for name in names.take(shown) {
        say(label, name, Tone::Soft);
        label = "";
    }
    if total > shown {
        say(label, format!("and {} more", total - shown), Tone::Faint);
    }
}

/// A line of the other view, in the form the list knows. `left` programs make up
/// the first group.
pub fn program(row: triage::Row) -> Item {
    Item {
        key: Key::Unit(row.id),
        group: if row.left { Group::CanGo } else { Group::InProgress },
        name: row.title,
        repo: Some(row.place),
        reason: row.remark,
        careful: false,
        running: vec![row.id],
        memory: row.memory,
        disk: None,
        touched: row.since,
    }
}

// ------------------------------------------------------------------- plans

/// `3h ago`, or `just now`.
fn since(seconds: i64) -> String {
    match ago(seconds).as_str() {
        "now" => "just now".into(),
        some => format!("{some} ago"),
    }
}

/// `Clear 7 things?` What they are is told below it.
pub fn question(plan: &Plan) -> String {
    let all = |f: fn(&What) -> bool| plan.steps.iter().all(|s| f(&s.what));
    let n = plan.steps.len();
    if let [step] = plan.steps.as_slice() {
        return match &step.what {
            What::Stop if matches!(step.key, Key::Worktree(_)) => format!("Stop what runs in {}?", step.name),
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

/// Exactly what a plan does. Names what it touches, once: if all of it is
/// `in_sight`, the list has done so.
pub fn deeds(plan: &Plan, world: &World, in_sight: bool) -> Vec<Fact> {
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
            without += usize::from(step.branch_that_stays().is_some());
        }
    }
    let removes = match (one, with, without) {
        _ if trees.is_empty() => String::new(),
        (true, 0, 0) => "the worktree".into(),
        (true, 0, _) => format!("the worktree; the branch {own} stays"),
        (true, ..) => format!("the worktree and its branch {own}"),
        (false, 0, 0) => count(trees.len(), "worktree"),
        (false, 0, _) => format!("{}; the branches stay", count(trees.len(), "worktree")),
        (false, 1.., 1..) => format!("{} and {with} of their branches", count(trees.len(), "worktree")),
        (false, ..) => format!("{} and their branches", count(trees.len(), "worktree")),
    };
    say("removes", removes, Tone::Soft);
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
        say(label, format!("{}, {}{}", s.title, doing(world, u), place(world, u)), Tone::Amber);
        label = "";
    }
    let others: Vec<_> = all().filter(|s| !world.unit(s.root).is_some_and(|u| u.is_somebody())).map(|s| s.title.as_str()).collect();
    match plan.steps.as_slice() {
        // The question has its name.
        [Step { key: Key::Unit(id), .. }] => {
            if let Some(u) = world.unit(*id).filter(|u| !u.is_somebody()) {
                say(label, format!("{}{}", count(u.members.len(), "process"), place(world, u)), Tone::Soft);
            }
        }
        _ => say(label, others.join(", "), Tone::Soft),
    }
    let mut label = "careful";
    for step in &plan.steps {
        let What::RemoveWorktree { worktree, .. } = &step.what else { continue };
        // Agents and editors have been named above.
        let is_named = step.stops.iter().any(|s| world.unit(s.root).is_some_and(|u| u.is_somebody()));
        if let Some(who) = triage::company(world, worktree).filter(|_| !is_named) {
            say(label, if one { who } else { format!("{}: {who}", step.name) }, Tone::Amber);
            label = "";
        }
    }
    let mut label = "only here";
    for step in &plan.steps {
        if let Some(k) = &step.keeps {
            say(label, if one { k.clone() } else { format!("{}: {k}", step.name) }, Tone::Amber);
            label = "";
        }
    }
    let mut label = "stays";
    if with > 0 && without > 0 {
        for branch in plan.steps.iter().filter_map(Step::branch_that_stays) {
            say(label, format!("the branch {branch}, for its commits"), Tone::Soft);
            label = "";
        }
    }
    for stays in &plan.stays {
        say(label, format!("{}: {}", stays.name, stays.why), Tone::Soft);
        label = "";
    }
    // Those with something in them have been named.
    let rest: Vec<&str> = plan
        .steps
        .iter()
        .filter(|s| s.keeps.is_none() && matches!(s.what, What::RemoveWorktree { .. }))
        .map(|s| s.name.as_str())
        .collect();
    if !one && !in_sight {
        say(if rest.len() == trees.len() { "worktrees" } else { "others" }, rest.join(", "), Tone::Faint);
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

/// ` in checkout-redesign`
fn place(world: &World, unit: &Unit) -> String {
    match (triage::home(world, unit), &unit.cwd) {
        (Some(w), _) => format!(" in {}", triage::name(world, w)),
        (None, Some(_)) if unit.cwd_gone => " in a folder that is gone".into(),
        (None, Some(cwd)) => format!(" in {}", tilde(cwd)),
        (None, None) => String::new(),
    }
}

/// What makes saying yes easy. Programs and build files do not come back, but
/// then they are no work.
pub fn comfort(plan: &Plan) -> &'static str {
    let undoable = |s: &Step| matches!(s.what, What::RemoveWorktree { .. } | What::DeleteBranches { .. });
    if plan.steps.iter().any(undoable) { "All work is kept for 30 days. u brings it back." } else { "" }
}

/// `5 worktrees cleared. 460 MB of disk back.`, or what could not be done; why not is
/// on the rows.
pub fn result(plan: &Plan, outcomes: &[Outcome]) -> String {
    let failed: Vec<_> = outcomes.iter().filter(|o| o.result.is_err()).collect();
    let all = plan.result(outcomes);
    let back = |text: &str| Some(text.split_once(" back.")?.0.rsplit_once(", ")?.1.to_string());
    let good = outcomes.len() - failed.len();
    match failed.as_slice() {
        [] => {
            // Of a mixture, `7 things` that could go, `7 things` are cleared.
            let t = plan.totals();
            let alone = plan.steps.iter().filter(|s| matches!(s.what, What::Stop)).count();
            let kinds = [t.worktrees, t.builds, t.branches, alone].iter().filter(|n| **n > 0).count();
            match back(&all) {
                Some(amount) if kinds > 1 => format!("{good} things cleared. {amount} back."),
                None if kinds > 1 => format!("{good} things cleared."),
                // What came of it is one thing, what it was good for another.
                Some(amount) => all.replacen(&format!(", {amount}"), &format!(". {amount}"), 1),
                None => all,
            }
        }
        [..] if good == 0 && failed.len() > 1 => "None of them could be cleared. The rows say why.".into(),
        [one] if good == 0 => format!("{} could not be cleared. Its row says why.", one.name),
        few => {
            let who = if let [one] = few { one.name.clone() } else { format!("{} things", few.len()) };
            let amount = back(&all).map(|a| format!(", {a} back")).unwrap_or_default();
            let rest = if good == 1 { "The other one is gone".into() } else { format!("The other {good} are gone") };
            format!("{who} could not be cleared. {rest}{amount}.")
        }
    }
}

pub fn back_again(restored: &Restored) -> String {
    let mut out = match restored.names.as_slice() {
        [] => String::new(),
        [one] => format!("{} back.", triage::is_or_are(one)),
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
pub fn about_program(world: &World, unit: &Unit) -> Vec<String> {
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
    parts.push(format!("started {}", since(world.now - unit.started)));
    parts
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
    let between = if rows.len() > 1 { " between them" } else { "" };
    format!("{who}. {} of memory{between}.", bytes(memory))
}
