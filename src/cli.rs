//! `cure ls`, `sweep`, `clear`, `stop`, `undo`: for scripts and agents.
//!
//! Whoever calls this cannot see the screen and may act on the answer without a
//! second look. So a word that fits two things is an error, `-y` does not cover
//! work that is only here, and every refusal says what to do instead.

use crate::act;
use crate::act::plan::Choices;
use crate::engine::{now, Backend, Engine};
use crate::model::{Freed, Group, Item, Key, Kind, Landed, Plan, Policy, Repo, Unit, Update, What, World};
use crate::scan::procs::Sampler;
use crate::scan::repos::Scope;
use crate::triage::{self, ago, amount, bytes, count, tilde};
use crate::tui;
use crate::tui::surface::{fit, width};
use serde::Serialize;
use std::collections::HashSet;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const HELP: &str = "\
cure - clears up what coding agents leave behind: finished git worktrees,
forgotten dev servers, merged branches, old build folders

COMMANDS
  cure [PATH...]            the screen, for people. Without a terminal: cure ls
  cure ls [PATH...]         what is there, and why it can go or not
  cure sweep [PATH...]      clear everything in \"Can go\", nothing else
  cure clear WHAT...        clear particular things, whatever group they are in
  cure stop WHAT...         only stop programs
  cure undo                 bring back what was cleared last
  cure pin NAME             leave this worktree alone, until: cure unpin NAME

  PATH  only the repos in or around these folders. Otherwise the whole machine.
  WHAT  NAME                as in the list: a worktree, its branch, a program
        REPO/NAME           if two repos have one; REPO/branches, REPO/builds
        PATH                a worktree by its folder; . is the one you are in
        :PORT or PID        a program
        If a word fits two things, nothing is done and you are told which.

OPTIONS
  -n, --dry-run     print exactly what would be done, and do nothing
  -y, --yes         do not ask; needed when there is no terminal
  -f, --force       do not ask, and also clear what -y refuses: work that is
                    only here, a worktree with somebody in it, an agent
  --keep-branch     remove worktrees but not their branches
  --json            ls: one array of flat objects, for programs
  --all             ls: also programs in use and checkouts not worth a mention
  --quiet-after 7d  untouched this long is \"Gone quiet\": 12h, 7d, 2w, never
  --calm            the screen without animation (or CURE_CALM=1)
  --demo            the screen on a pretend machine

WHAT THE GROUPS MEAN
  Can go        nothing would be lost: all commits are in the base branch,
                nothing unsaved, no .env that is only here, nobody in it
  Gone quiet    nobody touched it for a week, but there is something in it
  In progress   recent work, or somebody is in there
  Kept          pinned worktrees, and main checkouts

WHAT CLEARING DOES
  worktree      stops what runs in it, removes the folder and the branch. Its
                commits, unsaved files and files like .env are kept for 30 days
                and `cure undo` brings them back; build folders are not kept.
  branches      deletes them. `cure undo` brings them back.
  build files   deletes the folders. The next build makes them again.
  program       stops it, first politely.
  main checkout is never removed: stops what runs in it, deletes build folders.
  Everything is checked again right before it is touched. What has changed since
  you looked is left alone and reported.

JSON, one object for each row of ls
  group     can-go, quiet, in-progress, kept
  kind      worktree, checkout, branches, builds, program
  name repo path branch reason       text, or null
  careful   true if there is work that is only here
  running   names of the programs in it, with their ports and pids
  memory disk                        bytes that clearing it would free
  touched   last sign of life, in seconds since 1970, or null

Exit codes: 0 done, 1 something could not be done, 2 wrong usage or it needs -y
or --force, 3 nothing fits.
";

type Fail = (i32, String);

fn usage(message: impl Into<String>) -> Fail {
    (2, format!("{} See `cure help`.", message.into()))
}

pub fn main(args: Vec<String>) -> i32 {
    match run(args) {
        Ok(code) => code,
        Err((code, message)) => {
            // Where the answer would have been: agents often read only one of the two.
            let _ = writeln!(std::io::stderr(), "cure: {message}");
            code
        }
    }
}

fn run(args: Vec<String>) -> Result<i32, Fail> {
    let args = Args::parse(args)?;
    // Most of what we know hangs on it: where the repos are, where copies go, and
    // which folder is everybody's.
    let has_home = std::env::var_os("HOME").is_some_and(|h| Path::new(&h).is_absolute());
    if !has_home && !matches!(args.command, "help" | "version") {
        return Err((1, "HOME is not set, so cure does not know where to look.".into()));
    }
    // Without git, nothing to be found would look like nothing to clear.
    let is_pretend = args.demo || matches!(args.command, "help" | "version" | "stop");
    if !is_pretend && crate::scan::git_version() == (0, 0) {
        return Err((1, "git does not run here, and cure asks it about everything.".into()));
    }
    match args.command {
        "help" => print(HELP),
        "version" => print(&format!("cure {}\n", env!("CARGO_PKG_VERSION"))),
        "screen" => return screen(&args),
        "ls" => return list(&args),
        "sweep" => return sweep(&args),
        "clear" => return clear(&args),
        "stop" => return stop(&args),
        "undo" => return undo(),
        "pin" => return pin(&args, true),
        "unpin" => return pin(&args, false),
        other => unreachable!("{other}"),
    }
    Ok(0)
}

// ------------------------------------------------------------------ arguments

const COMMANDS: &[&str] =
    &["ls", "sweep", "clear", "stop", "undo", "pin", "unpin", "help", "version"];

/// A command line, sorted. Strict: an option that is not used would otherwise be
/// lost without a word.
#[derive(Debug, Default)]
struct Args {
    command: &'static str,
    words: Vec<String>,
    dry_run: bool,
    yes: bool,
    force: bool,
    keep_branch: bool,
    json: bool,
    all: bool,
    calm: bool,
    demo: bool,
    policy: Policy,
}

fn options(command: &str) -> &'static [&'static str] {
    match command {
        "screen" => &["--calm", "--demo", "--quiet-after"],
        "ls" => &["--json", "--all", "--quiet-after"],
        "sweep" => &["-n", "--dry-run", "-y", "--yes", "--keep-branch"],
        "clear" => &["-n", "--dry-run", "-y", "--yes", "-f", "--force", "--keep-branch"],
        "stop" => &["-n", "--dry-run", "-y", "--yes", "-f", "--force"],
        _ => &[],
    }
}

impl Args {
    fn parse(args: Vec<String>) -> Result<Args, Fail> {
        let mut all = Args { command: "screen", ..Args::default() };
        let mut args = args.into_iter().peekable();
        match args.peek().map(String::as_str) {
            Some("-V" | "--version") => return Ok(Args { command: "version", ..all }),
            Some("-h" | "--help") => return Ok(Args { command: "help", ..all }),
            Some(first) => {
                if let Some(command) = COMMANDS.iter().find(|c| **c == first) {
                    all.command = command;
                    args.next();
                }
            }
            None => {}
        }
        let known = options(all.command);
        let mut only_words = false;
        while let Some(arg) = args.next() {
            if only_words || !arg.starts_with('-') || arg == "-" {
                all.words.push(arg);
                continue;
            }
            if arg == "--" {
                only_words = true;
                continue;
            }
            if arg == "-h" || arg == "--help" {
                return Ok(Args { command: "help", ..all });
            }
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (arg.clone(), None),
            };
            if !known.contains(&name.as_str()) {
                return Err(unknown_option(&name, all.command));
            }
            if name == "--quiet-after" {
                let value = value.or_else(|| args.next()).unwrap_or_default();
                all.policy.quiet_after = span(&value).ok_or_else(|| {
                    usage(format!("--quiet-after needs a time such as 12h, 7d, 2w or never, not \"{value}\"."))
                })?;
                continue;
            }
            if value.is_some() {
                return Err(usage(format!("{name} takes no value.")));
            }
            match name.as_str() {
                "-n" | "--dry-run" => all.dry_run = true,
                "-y" | "--yes" => all.yes = true,
                "-f" | "--force" => all.force = true,
                "--keep-branch" => all.keep_branch = true,
                "--json" => all.json = true,
                "--all" => all.all = true,
                "--calm" => all.calm = true,
                "--demo" => all.demo = true,
                other => unreachable!("{other}"),
            }
        }
        all.check()
    }

    fn check(self) -> Result<Args, Fail> {
        let words = self.words.len();
        match self.command {
            "clear" | "stop" if words == 0 => Err(usage(format!(
                "cure {} needs to know what: a name, a path, :PORT or a pid.",
                self.command
            ))),
            "pin" | "unpin" if words != 1 => {
                Err(usage(format!("cure {} needs the name of one worktree.", self.command)))
            }
            "undo" | "version" if words > 0 => {
                Err(usage(format!("cure {} takes no words.", self.command)))
            }
            "screen" => match self.words.iter().find(|w| !untilde(w).is_dir()) {
                Some(word) => {
                    let hint = nearest(word, COMMANDS.iter().copied());
                    let hint = hint.map_or(String::new(), |c| format!(" Did you mean `cure {c}`?"));
                    Err(usage(format!("There is no command and no folder called \"{word}\".{hint}")))
                }
                None => Ok(self),
            },
            _ => Ok(self),
        }
    }

    fn choices(&self) -> Choices {
        Choices { branches: !self.keep_branch }
    }

    /// The folders to look in. Fails if one is not there: a typo must not turn
    /// into "nothing to clear".
    fn scope(&self) -> Result<Scope, Fail> {
        if self.words.is_empty() {
            return Ok(Scope::Everywhere);
        }
        let folder = |word: &String| match untilde(word).canonicalize() {
            Ok(path) if path.is_dir() => Ok(path),
            _ => Err(usage(format!("There is no folder {word}."))),
        };
        Ok(Scope::Only(self.words.iter().map(folder).collect::<Result<_, _>>()?))
    }
}

fn unknown_option(name: &str, command: &str) -> Fail {
    let called = if command == "screen" { "cure".into() } else { format!("cure {command}") };
    let hint = if let Some(near) = nearest(name, options(command).iter().copied()) {
        format!(" Did you mean {near}?")
    } else if let Some(other) =
        ["screen", "ls", "sweep", "clear", "stop"].iter().find(|c| options(c).contains(&name))
    {
        let other = if *other == "screen" { "the screen".into() } else { format!("cure {other}") };
        format!(" It belongs to {other}.")
    } else {
        String::new()
    };
    usage(format!("{called} has no option {name}.{hint}"))
}

/// The one most like `word`, if any is close enough to be what was meant.
fn nearest<'a>(word: &str, all: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    all.map(|w| (distance(word, w), w))
        .filter(|(d, w)| *d <= w.chars().count().max(word.chars().count()) / 3)
        .min_by_key(|(d, _)| *d)
        .map(|(_, w)| w)
}

/// How many letters have to be changed, added or removed.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let change = before + usize::from(x != *y);
            before = row[j + 1];
            row[j + 1] = change.min(before + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// `7d` in seconds; the inner None is `never`.
fn span(text: &str) -> Option<Option<u64>> {
    if text == "never" {
        return Some(None);
    }
    let unit = match text.chars().last()? {
        'h' => 3600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => return None,
    };
    let n: u64 = text[..text.len() - 1].parse().ok()?;
    Some(Some(n.checked_mul(unit)?))
}

fn untilde(word: &str) -> PathBuf {
    match (word.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => word.into(),
    }
}

// ------------------------------------------------------------------- printing

/// The three strengths of the foreground and amber, only on a terminal.
#[derive(Clone, Copy)]
struct Paint(bool);

impl Paint {
    fn here() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
        Paint(std::io::stdout().is_terminal() && !no_color && !dumb)
    }
    fn on(self, code: &str, text: &str) -> String {
        if self.0 && !text.is_empty() { format!("\x1b[{code}m{text}\x1b[0m") } else { text.into() }
    }
    fn strong(self, text: &str) -> String {
        self.on("1", text)
    }
    fn faint(self, text: &str) -> String {
        self.on("2", text)
    }
    fn amber(self, text: &str) -> String {
        self.on("33", text)
    }
}

fn print(text: &str) {
    let mut out = std::io::stdout();
    // A closed pipe (`| head`) is not worth a crash.
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// Names of files and branches come from outside; no escape codes from there.
fn clean(text: &str) -> String {
    fit(text, usize::MAX)
}

fn heading(group: Group) -> &'static str {
    match group {
        Group::CanGo => "Can go",
        Group::Quiet => "Gone quiet",
        Group::InProgress => "In progress",
        Group::Kept => "Kept",
    }
}

/// Collect, and say so if somebody is watching.
fn looking<T>(collect: impl FnOnce() -> T) -> T {
    let mut err = std::io::stderr();
    let watched = err.is_terminal() && std::io::stdout().is_terminal();
    if watched {
        let _ = write!(err, "Looking around…").and_then(|()| err.flush());
    }
    let result = collect();
    if watched {
        let _ = write!(err, "\r\x1b[K").and_then(|()| err.flush());
    }
    result
}

/// The rows as aligned text, at most `room` columns wide.
fn table(world: &World, items: &[Item], room: usize, paint: Paint) -> String {
    const NAME: usize = 0;
    const REPO: usize = 1;
    const REASON: usize = 2;
    const RUNNING: usize = 3;
    const GAP: usize = 2;
    let several = items.iter().filter_map(|i| i.repo.as_ref()).collect::<HashSet<_>>().len() > 1;
    let size = |n: u64| if n < 1 << 20 { String::new() } else { bytes(n) };
    let cells: Vec<[String; 7]> = items
        .iter()
        .map(|i| {
            let units = i.running.iter().filter_map(|id| world.unit(*id));
            // Its name says it already.
            let units: Vec<&Unit> = if matches!(i.key, Key::Unit(_)) { vec![] } else { units.collect() };
            [
                clean(&i.name),
                i.repo.as_deref().filter(|_| several).map(clean).unwrap_or_default(),
                clean(&i.reason),
                programs(&units),
                size(i.memory),
                size(i.disk.unwrap_or(0)),
                if i.touched > 0 { ago(world.now - i.touched) } else { String::new() },
            ]
        })
        .collect();
    let heads = ["", "", "", "", "memory", "disk", "idle"];
    let mut wide: Vec<usize> = (0..7)
        .map(|c| cells.iter().map(|row| width(&row[c])).max().unwrap_or(0))
        .map(|w| if w == 0 { 0 } else { w.max(4) })
        .collect();
    for c in 4..7 {
        wide[c] = if wide[c] == 0 { 0 } else { wide[c].max(width(heads[c])) };
    }
    // The name gives way last.
    for (column, least) in [(RUNNING, 10), (REPO, 0), (RUNNING, 0), (REASON, 12), (NAME, 10)] {
        let total: usize = GAP + wide.iter().filter(|w| **w > 0).map(|w| w + GAP).sum::<usize>() - GAP;
        wide[column] = wide[column].saturating_sub(total.saturating_sub(room)).max(least.min(wide[column]));
        if column == REPO && total > room {
            wide[REPO] = 0;
        }
    }

    let line = |cells: &[String; 7], style: &dyn Fn(usize, &str) -> String| {
        let mut out = String::new();
        for (c, cell) in cells.iter().enumerate().filter(|(c, _)| wide[*c] > 0) {
            let text = fit(cell, wide[c]);
            let pad = " ".repeat(wide[c] - width(&text));
            let text = style(c, &text);
            out += &if c >= 4 { format!("{pad}{text}  ") } else { format!("{text}{pad}  ") };
        }
        out.trim_end().to_string()
    };
    let mut out = String::new();
    let mut group = None;
    for (item, cells) in items.iter().zip(&cells) {
        if group != Some(item.group) {
            let title = heading(item.group);
            if group.is_none() {
                // Its numbers need names once; further down they speak for themselves.
                let names = line(&heads.map(String::from), &|_, t| paint.faint(t));
                let rest: String = names.chars().skip(title.len().saturating_sub(GAP)).collect();
                out += &format!("{}{rest}\n", paint.strong(title));
            } else {
                out += &format!("\n{}\n", paint.strong(title));
            }
            group = Some(item.group);
        }
        let kept = item.group == Group::Kept
            && matches!(&item.key, Key::Worktree(p) if world.worktree(p).is_some_and(|w| w.pin().is_some()));
        out += if kept { "♡ " } else { "  " };
        out += &line(cells, &|c, t| match c {
            NAME | RUNNING => t.into(),
            REASON if item.careful && item.group != Group::Kept => paint.amber(t),
            REASON => t.into(),
            _ => paint.faint(t),
        });
        out.push('\n');
    }
    out
}

/// `● claude, vite :5173, tsserver +2`
fn programs(units: &[&Unit]) -> String {
    let name = |u: &&Unit| match u.kind {
        Kind::Agent => format!("● {}", clean(&u.label)),
        _ => clean(&u.title()),
    };
    let mut out = units.iter().take(3).map(name).collect::<Vec<_>>().join(", ");
    if units.len() > 3 {
        out += &format!(" +{}", units.len() - 3);
    }
    out
}

#[derive(Serialize)]
struct Line {
    group: Group,
    kind: &'static str,
    name: String,
    repo: Option<String>,
    path: Option<String>,
    branch: Option<String>,
    reason: String,
    careful: bool,
    running: Vec<String>,
    ports: Vec<u16>,
    pids: Vec<u32>,
    memory: u64,
    disk: Option<u64>,
    touched: Option<i64>,
}

fn json(world: &World, items: &[Item]) -> String {
    let line = |i: &Item| {
        let units: Vec<&Unit> = i.running.iter().filter_map(|id| world.unit(*id)).collect();
        let (kind, path, branch) = match &i.key {
            Key::Worktree(path) => {
                let w = world.worktree(path);
                let kind = if w.is_some_and(|w| w.is_main) { "checkout" } else { "worktree" };
                (kind, Some(path.clone()), w.and_then(|w| w.branch.clone()))
            }
            Key::Builds(path) => ("builds", Some(path.clone()), None),
            Key::Branches(id) => ("branches", world.repo(id).map(|r| r.main.clone()), None),
            Key::Unit(id) => ("program", world.unit(*id).and_then(|u| u.cwd.clone()), None),
        };
        let line = Line {
            group: i.group,
            kind,
            name: i.name.clone(),
            repo: i.repo.clone().or_else(|| repo_of(world, i).map(|r| r.name.clone())),
            path: path.map(|p| p.display().to_string()),
            branch,
            reason: i.reason.clone(),
            careful: i.careful,
            running: units.iter().map(|u| u.title()).collect(),
            ports: units.iter().flat_map(|u| u.ports.iter().copied()).collect(),
            pids: units.iter().map(|u| u.root.pid).collect(),
            memory: i.memory,
            disk: i.disk,
            touched: (i.touched > 0).then_some(i.touched),
        };
        serde_json::to_string(&line).expect("plain data")
    };
    let lines: Vec<String> = items.iter().map(line).collect();
    if lines.is_empty() { "[]\n".into() } else { format!("[\n{}\n]\n", lines.join(",\n")) }
}

/// The repo of a row, also where the row does not mention it.
fn repo_of<'a>(world: &'a World, item: &Item) -> Option<&'a Repo> {
    let checkout = match &item.key {
        Key::Branches(id) => return world.repo(id),
        Key::Worktree(path) | Key::Builds(path) => world.worktree(path),
        Key::Unit(id) => world.unit(*id).and_then(|u| world.home_of(u)),
    };
    world.repo(&checkout?.repo)
}

/// Every step of a plan, in the order it happens.
fn describe(plan: &Plan, paint: Paint) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        let repo = match &step.what {
            What::RemoveWorktree { repo, .. } | What::DeleteBranches { repo, .. } => {
                format!("  {}", clean(&repo.name))
            }
            _ => String::new(),
        };
        out += &format!("{}{}\n", paint.strong(&clean(&step.name)), paint.faint(&repo));
        let mut say = |verb: &str, what: String| out += &format!("  {verb:<7} {}\n", clean(&what));
        for stop in &step.stops {
            say("stop", format!("{} (pid {})", stop.title, stop.root.pid));
        }
        if let Some(keeps) = &step.keeps {
            say("keep", format!("{keeps}, for cure undo"));
        }
        match &step.what {
            What::RemoveWorktree { worktree, branch, .. } => {
                let gone = if worktree.exists { "" } else { " (folder is gone)" };
                say("remove", format!("{}{gone}", tilde(&worktree.path)));
                match (branch, &worktree.branch) {
                    (Some(branch), _) => say("delete", format!("branch {branch}")),
                    (None, Some(branch)) => say("leave", format!("branch {branch}")),
                    (None, None) => {}
                }
            }
            What::DeleteBranches { branches, .. } => {
                branches.iter().for_each(|(name, _)| say("delete", format!("branch {name}")));
            }
            What::DeleteBuilds { dirs, .. } => {
                dirs.iter().for_each(|d| say("delete", format!("{} ({})", tilde(&d.path), bytes(d.bytes))));
            }
            What::Stop => {}
        }
    }
    for stays in &plan.stays {
        out += &format!("{}\n  stays   {}\n", paint.strong(&clean(&stays.name)), clean(&stays.why));
    }
    out
}

// ----------------------------------------------------------- the screen and ls

fn screen(args: &Args) -> Result<i32, Fail> {
    // Agents often have a terminal that can show nothing but lines.
    let is_dumb = std::env::var_os("TERM").is_none_or(|v| v.is_empty() || v == "dumb");
    if is_dumb || !(std::io::stdout().is_terminal() && std::io::stdin().is_terminal()) {
        if args.demo {
            return Err((2, "The demo needs a terminal.".into()));
        }
        return list(args);
    }
    let is_set = |name: &str| std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0");
    let backend: Box<dyn Backend> = if args.demo {
        Box::new(crate::demo::Demo::from_env())
    } else {
        Box::new(Engine::new(args.scope()?))
    };
    let calm = args.calm || is_set("CURE_CALM") || is_set("NO_COLOR");
    let options = tui::Options { policy: args.policy.clone(), calm };
    tui::run(backend, options).map_err(|e| (1, format!("The screen could not be shown: {e}.")))?;
    Ok(0)
}

fn list(args: &Args) -> Result<i32, Fail> {
    let scope = args.scope()?;
    let world = looking(|| Engine::collect(scope));
    let items = triage::items(&world, &args.policy);
    let shown = if args.all { triage::everything(&world, &args.policy) } else { items.clone() };
    if args.json {
        print(&json(&world, &shown));
        return Ok(0);
    }
    let room = if std::io::stdout().is_terminal() {
        crossterm::terminal::size().map_or(100, |(cols, _)| cols as usize)
    } else {
        usize::MAX
    };
    let mut out = table(&world, &shown, room, Paint::here());
    if !out.is_empty() {
        out.push('\n');
    }
    out += &triage::sentence(&world, &items);
    if items.iter().any(|i| i.group == Group::CanGo) {
        out += " `cure sweep` clears them.";
    }
    print(&format!("{out}\n"));
    Ok(0)
}

// ------------------------------------------------------------------- clearing

fn sweep(args: &Args) -> Result<i32, Fail> {
    let scope = args.scope()?;
    let mut world = looking(|| Engine::collect_quick(scope));
    let go = |world: &World| -> Vec<Item> {
        let mut items = triage::items(world, &args.policy);
        items.retain(|i| i.group == Group::CanGo);
        items
    };
    let items = go(&world);
    if items.is_empty() {
        print(&format!("{}\n", triage::sentence(&world, &triage::items(&world, &args.policy))));
        return Ok(0);
    }
    measure(&mut world, &items);
    let items = go(&world);
    let plan = act::plan::clear(&world, &items.iter().collect::<Vec<_>>(), args.choices());
    carry_out(plan, args, &[])
}

fn clear(args: &Args) -> Result<i32, Fail> {
    // Rows for build folders exist only once their size is known.
    let sizes = args.words.iter().any(|w| w.ends_with("/builds"));
    let mut world = look_for(&args.words, sizes);
    let rows = triage::everything(&world, &args.policy);
    let mut chosen: Vec<&Item> = Vec::new();
    for word in &args.words {
        let item = only_one(word, find(&world, &rows, word), &world, &rows)?;
        if !chosen.iter().any(|c| c.key == item.key) {
            chosen.push(item);
        }
    }
    // A program that goes with its worktree is not a step of its own.
    let goes_along: HashSet<_> = chosen
        .iter()
        .filter(|i| matches!(i.key, Key::Worktree(_)))
        .flat_map(|i| i.running.iter().copied())
        .collect();
    chosen.retain(|i| !matches!(i.key, Key::Unit(id) if goes_along.contains(&id)));

    if let Some(refusal) = chosen.iter().find_map(|i| pinned(&world, i)) {
        return Err((2, refusal));
    }
    let doubts: Vec<String> = chosen.iter().flat_map(|i| doubts(&world, i, args.keep_branch)).collect();
    let keys: Vec<Key> = chosen.iter().map(|i| i.key.clone()).collect();
    let chosen: Vec<Item> = chosen.into_iter().cloned().collect();
    measure(&mut world, &chosen);
    let rows = triage::everything(&world, &args.policy);
    let items: Vec<&Item> = keys.iter().filter_map(|k| rows.iter().find(|r| r.key == *k)).collect();
    carry_out(act::plan::clear(&world, &items, args.choices()), args, &doubts)
}

fn stop(args: &Args) -> Result<i32, Fail> {
    // A port can only be a program, so nobody has to wait for all repos.
    let world = if args.words.iter().all(|w| w.starts_with(':')) {
        let (units, machine) = Sampler::new().sample();
        World { now: now(), units, machine, ..World::default() }
    } else {
        look_for(&args.words, false)
    };
    let rows = triage::everything(&world, &args.policy);
    let mut units: Vec<&Unit> = Vec::new();
    for word in &args.words {
        let found = find(&world, &rows, word);
        // The name of a worktree stands for what was started in it.
        let places: Vec<&Item> =
            found.iter().copied().filter(|i| matches!(i.key, Key::Worktree(_))).collect();
        let programs: Vec<&Item> =
            found.into_iter().filter(|i| matches!(i.key, Key::Unit(_))).collect();
        let ids = if programs.is_empty() && !places.is_empty() {
            let place = only_one(word, places, &world, &rows)?;
            let theirs = place.running.iter().filter_map(|id| world.unit(*id));
            let ours: Vec<_> = theirs
                .filter(|u| !u.is_somebody() && u.kind != Kind::Service)
                .map(|u| u.root)
                .collect();
            if ours.is_empty() {
                return Err((3, format!("Nothing runs in {} that could be stopped.", place.name)));
            }
            ours
        } else {
            only_one(word, programs, &world, &rows)?.running.clone()
        };
        for unit in ids.iter().filter_map(|id| world.unit(*id)) {
            if !units.iter().any(|u| u.root == unit.root) {
                units.push(unit);
            }
        }
    }
    let items: Vec<Item> = units.iter().map(|u| triage::item_of(&world, u)).collect();
    let doubts: Vec<String> = items.iter().flat_map(|i| doubts(&world, i, false)).collect();
    let plan = act::plan::clear(&world, &items.iter().collect::<Vec<_>>(), args.choices());
    carry_out(plan, args, &doubts)
}

/// Show, ask, do, report. `doubts` are what `-y` does not cover.
fn carry_out(plan: Plan, args: &Args, doubts: &[String]) -> Result<i32, Fail> {
    let paint = Paint::here();
    let own = ancestors();
    let mut members = plan.steps.iter().flat_map(|s| &s.stops).flat_map(|s| {
        s.members.iter().chain([&s.root]).map(move |m| (m.pid, s.title.as_str()))
    });
    if let Some((_, title)) = members.find(|(pid, _)| own.contains(pid)) {
        return Err((2, format!(
            "This would stop {title}, which is where this command came from. Do it from another place."
        )));
    }
    let (disk, memory) = plan.steps.iter().fold((0, 0), |(d, m), s| (d + s.disk, m + s.memory));
    let frees = |verb: &str| amount(disk, memory).map_or(String::new(), |a| format!(" It {verb} {a}."));
    let warnings: String =
        doubts.iter().map(|d| format!("{}\n", paint.amber(&clean(d)))).collect();

    if args.dry_run {
        let needs = if doubts.is_empty() { "" } else { " It needs --force." };
        print(&format!("{}\n{warnings}Nothing was done.{}{needs}\n", describe(&plan, paint), frees("would free")));
        return Ok(0);
    }
    if plan.steps.is_empty() {
        print(&describe(&plan, paint));
        return Err((1, "Nothing was done.".into()));
    }
    if !args.force && !(args.yes && doubts.is_empty()) {
        let can_ask = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        if args.yes || !can_ask {
            print(&format!("{}\n{warnings}", describe(&plan, paint)));
            let (option, effect) = match (doubts.is_empty(), args.command) {
                (true, _) => ("-y", "do it"),
                (false, "stop") => ("--force", "stop it anyway"),
                (false, _) => ("--force", "clear it anyway; `cure undo` can bring it back"),
            };
            return Err((2, format!("Nothing was done. Add {option} to {effect}.")));
        }
        print(&format!("{}\n{warnings}{}{} [y/N] ", describe(&plan, paint), clean(&plan.headline()), frees("frees")));
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            return Err((1, "Nothing was done.".into()));
        }
    }

    let mut done: Vec<Freed> = Vec::new();
    let mut failed = false;
    finish_the_step_first();
    act::run::run(&plan, &mut |update| {
        if matches!(update, Update::Clearing(_)) && ENDING.load(Ordering::Relaxed) {
            print(&format!("{} The rest was not begun.\n", summary(&plan, &done)));
            std::process::exit(1);
        }
        let Update::Cleared(outcome) = update else { return };
        let name = clean(&outcome.name);
        match outcome.result {
            Ok(freed) => {
                if plan.steps.len() > 1 {
                    print(&format!("{} {name}\n", if is_stop(&plan) { "stopped" } else { "cleared" }));
                }
                done.push(freed);
            }
            Err(why) => {
                failed = true;
                print(&format!("{name} is still there: {}\n", clean(&why)));
            }
        }
    });
    for stays in &plan.stays {
        failed = true;
        print(&format!("{} stays: {}\n", clean(&stays.name), clean(&stays.why)));
    }
    print(&format!("{}\n", summary(&plan, &done)));
    Ok(i32::from(failed))
}

static ENDING: AtomicBool = AtomicBool::new(false);

/// ctrl+c, or an agent whose patience is over, must not cut a removal in the
/// middle. Whoever insists gets it the second time.
fn finish_the_step_first() {
    extern "C" fn on_signal(signal: libc::c_int) {
        ENDING.store(true, Ordering::Relaxed);
        // SAFETY: may be called in here.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic and changes itself.
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

fn is_stop(plan: &Plan) -> bool {
    plan.steps.iter().all(|s| matches!(s.what, What::Stop))
}

/// `Cleared 3 things, which frees 1.2 GB of disk. cure undo brings them back.`
fn summary(plan: &Plan, done: &[Freed]) -> String {
    let what = match (plan.steps.as_slice(), done.len()) {
        (_, 0) => return "Nothing was cleared.".into(),
        ([step], 1) => clean(&step.name),
        (_, n) if is_stop(plan) => count(n, "program", "programs"),
        (_, n) => count(n, "thing", "things"),
    };
    let verb = if is_stop(plan) { "Stopped" } else { "Cleared" };
    let (disk, memory) = done.iter().fold((0, 0), |(d, m), f| (d + f.disk, m + f.memory));
    let frees = amount(disk, memory).map_or(String::new(), |a| format!(", which frees {a}"));
    let undo = match done.iter().filter(|f| f.undoable).count() {
        0 => "",
        1 if done.len() == 1 => " `cure undo` brings it back.",
        n if n == done.len() => " `cure undo` brings them back.",
        _ => " `cure undo` brings back the worktrees and branches.",
    };
    format!("{verb} {what}{frees}.{undo}")
}

/// Pids of the programs this one was started from.
fn ancestors() -> HashSet<u32> {
    let parent = |pid: u32| -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name in brackets can contain anything, brackets too.
        stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
    };
    let mut all = HashSet::new();
    let mut pid = std::process::id();
    while pid > 1 && all.insert(pid) {
        pid = parent(pid).unwrap_or(0);
    }
    all
}

fn pinned(world: &World, item: &Item) -> Option<String> {
    let Key::Worktree(path) = &item.key else { return None };
    let why = world.worktree(path)?.pin()?;
    let why = clean(why.trim());
    let why = if why.is_empty() { String::new() } else { format!(" ({why})") };
    Some(format!("{} is pinned{why}. `cure unpin {}` first.", item.name, item.name))
}

/// What would have to be known before saying yes to this one.
fn doubts(world: &World, item: &Item, keep_branch: bool) -> Vec<String> {
    let mut out = Vec::new();
    match &item.key {
        Key::Worktree(path) => {
            let Some(w) = world.worktree(path) else { return out };
            if w.is_main {
                // It stays where it is. Only those who would be stopped matter.
                let running = item.running.iter().filter_map(|id| world.unit(*id));
                out.extend(running.filter_map(disturbs));
                return out;
            }
            // Commits are safe on a branch that stays.
            let stays = keep_branch
                && w.branch.is_some()
                && matches!(w.landed, Landed::Open { .. })
                && w.changes.is_empty()
                && w.local_files.is_empty()
                && w.midway.is_none()
                && w.trouble.is_none();
            if item.careful && !stays {
                out.push(format!("{} has work that is only here: {}.", item.name, item.reason));
            }
            if let Some(who) = triage::company(world, w) {
                out.push(format!("Somebody uses {}: {who}.", item.name));
            }
        }
        Key::Unit(id) => out.extend(world.unit(*id).and_then(disturbs)),
        Key::Branches(_) | Key::Builds(_) => {}
    }
    out
}

/// Why stopping this one needs a second thought.
fn disturbs(unit: &Unit) -> Option<String> {
    let why = match unit.kind {
        Kind::Agent => "an agent. Stopping it ends its conversation",
        Kind::Editor => "an editor. It may hold unsaved text",
        Kind::Service => "a service. Others may be using it",
        _ => return None,
    };
    Some(format!("{} is {why}.", unit.title()))
}

fn measure(world: &mut World, items: &[Item]) {
    let paths: Vec<PathBuf> = items
        .iter()
        .filter_map(|i| match &i.key {
            Key::Worktree(path) | Key::Builds(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    looking(|| Engine::measure(world, &paths));
}

// ------------------------------------------------------------ finding by name

/// Look only as far as the words need: a folder says where to look, a name does not.
fn look_for(words: &[String], sizes: bool) -> World {
    let folders: Option<Vec<PathBuf>> = words
        .iter()
        .map(|w| is_path(w).then(|| untilde(w).canonicalize().ok()).flatten().filter(|p| p.is_dir()))
        .collect();
    let scope = folders.map_or(Scope::Everywhere, Scope::Only);
    looking(|| if sizes { Engine::collect(scope) } else { Engine::collect_quick(scope) })
}

fn is_path(word: &str) -> bool {
    matches!(word, "." | ".." | "~") || ["/", "./", "../", "~/"].iter().any(|p| word.starts_with(p))
}

/// Everything that `word` could mean.
fn find<'a>(world: &World, rows: &'a [Item], word: &str) -> Vec<&'a Item> {
    if let Some(port) = word.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) {
        return units(world, rows, |u| u.ports.contains(&port));
    }
    let path = untilde(word);
    let path = path.canonicalize().unwrap_or_else(|_| {
        // A folder that is gone still has a name.
        let path = std::env::current_dir().unwrap_or_default().join(&path);
        path.components().collect()
    });
    let at = |path: &Path| -> Vec<&'a Item> {
        rows.iter().filter(|r| matches!(&r.key, Key::Worktree(p) if p == path)).collect()
    };
    if word == "." {
        return world.worktree_at(&path).map_or(vec![], |w| at(&w.path));
    }
    if is_path(word) {
        return at(&path);
    }
    let mut found: Vec<&Item> = rows.iter().filter(|r| is_called(world, r, word)).collect();
    if word.contains('/') {
        found.extend(at(&path));
    }
    if let Ok(pid) = word.parse::<u32>() {
        found.extend(units(world, rows, |u| u.members.iter().any(|m| m.id.pid == pid)));
    }
    found.sort_by(|a, b| a.key.cmp(&b.key));
    found.dedup_by(|a, b| a.key == b.key);
    found
}

fn units<'a>(world: &World, rows: &'a [Item], fits: impl Fn(&Unit) -> bool) -> Vec<&'a Item> {
    rows.iter()
        .filter(|r| matches!(r.key, Key::Unit(id) if world.unit(id).is_some_and(&fits)))
        .collect()
}

fn is_called(world: &World, row: &Item, word: &str) -> bool {
    let mut names: Vec<String> = Vec::new();
    match &row.key {
        Key::Worktree(path) => {
            names.push(row.name.clone());
            // A main checkout goes by the name of the repo only: `main` could be
            // any of them.
            if let Some(w) = world.worktree(path).filter(|w| !w.is_main) {
                names.push(w.name.clone());
                names.extend(w.branch.clone());
            }
        }
        Key::Unit(id) => {
            names.push(row.name.clone());
            names.extend(world.unit(*id).map(|u| u.label.clone()));
        }
        Key::Branches(_) => names.push("branches".into()),
        Key::Builds(_) => names.push("builds".into()),
    }
    let repos = [row.repo.clone(), repo_of(world, row).map(|r| r.name.clone())];
    let with_repo = |name: &String| {
        repos.iter().flatten().any(|r| {
            word.strip_prefix(r.as_str()).and_then(|rest| rest.strip_prefix('/')) == Some(name)
        })
    };
    names.iter().any(|n| n == word || with_repo(n))
}

/// What to type to mean exactly this one.
fn exactly(world: &World, item: &Item) -> String {
    let repo = item.repo.as_deref().unwrap_or(&item.name);
    match &item.key {
        Key::Worktree(path) => tilde(path),
        Key::Branches(_) => format!("{repo}/branches"),
        Key::Builds(_) => format!("{repo}/builds"),
        Key::Unit(id) => match world.unit(*id).and_then(|u| u.ports.first()) {
            Some(port) => format!(":{port}"),
            None => id.pid.to_string(),
        },
    }
}

/// The one thing that was meant, or an error that helps to say it better.
fn only_one<'a>(
    word: &str,
    found: Vec<&'a Item>,
    world: &World,
    rows: &[Item],
) -> Result<&'a Item, Fail> {
    match found.as_slice() {
        [one] => Ok(one),
        [] => {
            let around = is_path(word)
                .then(|| untilde(word).canonicalize().ok())
                .flatten()
                .and_then(|p| world.worktree_at(&p).map(|w| tilde(&w.path)));
            let names = rows.iter().map(|r| r.name.as_str());
            let hint = match (around, nearest(word, names)) {
                (Some(path), _) => format!(" It is inside {path}."),
                (None, Some(name)) => format!(" Did you mean {name}?"),
                (None, None) => " `cure ls --all` shows what there is.".into(),
            };
            Err((3, format!("Nothing fits \"{word}\".{hint}")))
        }
        many => {
            let lines: Vec<[String; 3]> =
                many.iter().map(|i| [exactly(world, i), clean(&i.name), clean(&i.reason)]).collect();
            let wide = |c: usize| lines.iter().map(|l| width(&l[c])).max().unwrap_or(0);
            let list: String = lines
                .iter()
                .map(|[exact, name, reason]| {
                    format!("\n  {exact:<a$}  {name:<b$}  {reason}", a = wide(0), b = wide(1))
                })
                .collect();
            Err((2, format!("\"{word}\" fits {}. Say which one:{list}", many.len())))
        }
    }
}

// ---------------------------------------------------------------- undo and pin

fn undo() -> Result<i32, Fail> {
    if act::undo::last().is_none() {
        return Err((3, "There is nothing to undo.".into()));
    }
    let back = act::undo::restore()
        .map_err(|why| (1, format!("Nothing came back: {}.", why.trim_end_matches('.'))))?;
    let names: Vec<String> = back.names.iter().map(|n| clean(n)).collect();
    print(&match names.as_slice() {
        [] => String::new(),
        [one] => format!("{} back.\n", triage::is_or_are(one)),
        [most @ .., last] => format!("{} and {last} are back.\n", most.join(", ")),
    });
    for problem in &back.problems {
        print(&format!("{}\n", clean(problem)));
    }
    Ok(i32::from(!back.problems.is_empty()))
}

fn pin(args: &Args, on: bool) -> Result<i32, Fail> {
    let word = &args.words[0];
    let world = look_for(&args.words, false);
    let rows = triage::everything(&world, &args.policy);
    let mut found = find(&world, &rows, word);
    found.retain(|i| matches!(i.key, Key::Worktree(_)));
    let item = only_one(word, found, &world, &rows)?;
    let Key::Worktree(path) = &item.key else { unreachable!() };
    let w = world.worktree(path).ok_or((3, format!("{} is gone.", item.name)))?;
    let name = clean(&item.name);
    if w.is_main {
        return Err((2, format!("{name} is a main checkout. cure never removes those.")));
    }
    if w.pin().is_some() == on {
        print(&format!("{name} is {}.\n", if on { "pinned already" } else { "not pinned" }));
        return Ok(0);
    }
    let repo = world.repo(&w.repo).ok_or((1, format!("The repo of {name} is gone.")))?;
    crate::engine::pin(repo, w, on).map_err(|why| (1, format!("That did not work: {why}")))?;
    print(&if on {
        format!("{name} is pinned. cure leaves it alone until `cure unpin {name}`.\n")
    } else {
        format!("{name} is not pinned any more.\n")
    });
    Ok(0)
}

#[cfg(test)]
mod tests;
