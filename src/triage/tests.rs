//! One line per situation: what is there, then what cure says about it.

use super::*;
use crate::model::{Branch, Change, Disk, Machine, Member};

pub const NOW: Epoch = 20_000 * DAY;
const MB: u64 = 1 << 20;

pub fn repo(name: &str) -> Repo {
    let main = PathBuf::from("/code").join(name);
    Repo {
        id: main.join(".git"),
        name: name.into(),
        main,
        base: "main".into(),
        ..Repo::default()
    }
}

/// A clean, merged worktree of `shop` that nobody has touched for two days.
pub fn worktree(name: &str) -> Worktree {
    Worktree {
        path: PathBuf::from("/code/shop/.claude/worktrees").join(name),
        repo: "/code/shop/.git".into(),
        name: name.into(),
        branch: Some(format!("claude/{name}")),
        head: "a1b2c3".into(),
        exists: true,
        landed: Landed::Merged,
        touched: NOW - 2 * DAY,
        disk: Some(Disk { total: 50 * MB, ..Disk::default() }),
        ..Worktree::default()
    }
}

pub fn main_checkout(name: &str) -> Worktree {
    let path = PathBuf::from("/code").join(name);
    Worktree {
        repo: path.join(".git"),
        path,
        branch: Some("main".into()),
        is_main: true,
        landed: Landed::Base,
        ..worktree(name)
    }
}

/// A program without an owner that was last busy `idle` seconds ago.
pub fn unit(pid: u32, label: &str, kind: Kind, cwd: &str, idle: i64) -> Unit {
    let root = ProcId { pid, start: 1 };
    Unit {
        root,
        label: label.into(),
        kind,
        ports: vec![],
        members: vec![Member { id: root, name: label.into(), cmdline: label.into(), memory: 100 * MB }],
        memory: 100 * MB,
        cpu: 0.0,
        started: NOW - 3 * DAY,
        active: NOW - idle,
        cwd: Some(cwd.into()),
        cwd_gone: false,
        parent: Parent::Nobody,
    }
}

pub fn world(worktrees: Vec<Worktree>, units: Vec<Unit>) -> World {
    World {
        now: NOW,
        repos: vec![repo("shop")],
        worktrees,
        units,
        machine: Machine::default(),
        looking: false,
        here: "/elsewhere".into(),
    }
}

fn changes(n: usize) -> Vec<Change> {
    (0..n).map(|i| Change { code: "??".into(), path: format!("f{i}") }).collect()
}

pub fn with(name: &str, edit: impl FnOnce(&mut Worktree)) -> Worktree {
    let mut w = worktree(name);
    edit(&mut w);
    w
}

/// `can go: merged`; `!` in front of the reason if it is about work only here.
fn say(item: &Item) -> String {
    let group = match item.group {
        Group::CanGo => "can go",
        Group::Quiet => "quiet",
        Group::InProgress => "in progress",
        Group::Kept => "kept",
    };
    format!("{group}: {}{}", if item.careful { "!" } else { "" }, item.reason)
}

fn all(world: &World) -> Vec<String> {
    items(world, &Policy::default()).iter().map(|i| format!("{} | {}", i.name, say(i))).collect()
}

/// What is said about the worktree `x`, with these programs around.
fn about(edit: impl FnOnce(&mut Worktree), units: Vec<Unit>) -> String {
    let world = world(vec![main_checkout("shop"), with("x", edit)], units);
    let rows = items(&world, &Policy::default());
    say(rows.iter().find(|i| i.name == "x").expect("no row for x"))
}

const X: &str = "/code/shop/.claude/worktrees/x";

#[test]
fn worktrees() {
    let cases: Vec<(String, &str)> = vec![
        // Nothing would be lost.
        (about(|_| {}, vec![]), "can go: merged"),
        (about(|w| w.landed = Landed::Squashed, vec![]), "can go: squash-merged"),
        (about(|w| w.landed = Landed::Nothing, vec![]), "can go: never used"),
        (about(|w| w.branch = None, vec![]), "can go: merged"),
        (about(|w| w.touched = NOW - 60, vec![]), "can go: merged"),
        (about(|w| w.touched = 0, vec![]), "can go: merged"),
        (about(|w| w.touched = NOW - 90 * DAY, vec![]), "can go: merged"),
        // Work that is only here.
        (about(|w| w.landed = Landed::Open { ahead: 1 }, vec![]), "in progress: !1 commit"),
        (
            about(|w| (w.landed, w.changes) = (Landed::Open { ahead: 2 }, changes(3)), vec![]),
            "in progress: !2 commits, 3 unsaved files",
        ),
        (about(|w| w.changes = changes(1), vec![]), "in progress: !merged, but 1 unsaved file"),
        (
            about(|w| (w.landed, w.changes) = (Landed::Nothing, changes(3)), vec![]),
            "in progress: !3 unsaved files",
        ),
        (
            about(|w| w.local_files = vec!["web/.env".into()], vec![]),
            "in progress: !merged, but .env is only here",
        ),
        (
            about(
                |w| {
                    w.landed = Landed::Nothing;
                    w.local_files = vec![".env".into(), "dev.db".into()];
                },
                vec![],
            ),
            "in progress: !.env and dev.db are only here",
        ),
        (
            about(
                |w| {
                    w.landed = Landed::Open { ahead: 4 };
                    w.changes = changes(2);
                    w.local_files = vec![".env".into(), "dev.db".into(), "x.pem".into()];
                },
                vec![],
            ),
            "in progress: !4 commits, 2 unsaved files, .env and 2 more",
        ),
        // The same, a week later.
        (
            about(|w| (w.landed, w.touched) = (Landed::Open { ahead: 6 }, NOW - 7 * DAY), vec![]),
            "quiet: !6 commits",
        ),
        (
            about(|w| (w.changes, w.touched) = (changes(1), NOW - 7 * DAY + 1), vec![]),
            "in progress: !merged, but 1 unsaved file",
        ),
        (
            about(|w| (w.landed, w.touched) = (Landed::Open { ahead: 6 }, 0), vec![]),
            "in progress: !6 commits",
        ),
        // Doubts.
        (
            about(|w| w.trouble = Some("bad object HEAD.\nmore".into()), vec![]),
            "in progress: !could not read it: bad object HEAD",
        ),
        (
            about(|w| w.midway = Some("rebase".into()), vec![]),
            "in progress: !in the middle of a rebase",
        ),
        (
            about(|w| w.landed = Landed::Unknown, vec![]),
            "in progress: !could not check its commits",
        ),
        (about(|w| w.landed = Landed::Unborn, vec![]), "in progress: no commits yet"),
        (
            about(|w| (w.landed, w.branch) = (Landed::Base, Some("main".into())), vec![]),
            "in progress: has main checked out",
        ),
        (
            about(|w| w.branch = Some("develop".into()), vec![]),
            "in progress: has develop checked out",
        ),
        // Made a moment ago, about to be used.
        (
            about(|w| (w.landed, w.touched) = (Landed::Nothing, NOW - 600), vec![]),
            "in progress: just created",
        ),
        (
            about(|w| (w.landed, w.touched) = (Landed::Nothing, NOW - HOUR), vec![]),
            "can go: never used",
        ),
        // Pinned.
        (about(|w| w.pinned = Some("".into()), vec![]), "kept: merged"),
        (about(|w| (w.pinned, w.landed) = (Some("".into()), Landed::Open { ahead: 2 }), vec![]), "kept: !2 commits"),
        (about(|w| w.pinned = Some("demo for friday\n".into()), vec![]), "kept: demo for friday"),
        (
            about(|w| (w.pinned, w.changes) = (Some("demo".into()), changes(1)), vec![]),
            "kept: !demo",
        ),
        // The folder is gone. The commits stay with the branch, if there is one.
        (about(|w| w.exists = false, vec![]), "can go: folder is gone"),
        (
            about(|w| (w.exists, w.landed) = (false, Landed::Open { ahead: 1 }), vec![]),
            "can go: folder is gone",
        ),
        (
            about(
                |w| (w.exists, w.landed, w.branch) = (false, Landed::Open { ahead: 1 }, None),
                vec![],
            ),
            "in progress: !folder is gone, but 1 commit is only here",
        ),
        (
            about(|w| (w.exists, w.landed, w.branch) = (false, Landed::Unknown, None), vec![]),
            "in progress: !folder is gone, but its commits could not be checked",
        ),
        // Or perhaps it is not.
        (about(|w| (w.exists, w.unplugged) = (false, true), vec![]), "in progress: !its disk may not be connected"),
        (
            about(|w| (w.exists, w.unplugged, w.pinned) = (false, true, Some("on the usb disk".into())), vec![]),
            "kept: !on the usb disk",
        ),
        (
            about(|w| (w.exists, w.pinned) = (false, Some("on the usb disk".into())), vec![]),
            "kept: on the usb disk, folder is gone",
        ),
        (
            about(|w| (w.exists, w.pinned) = (false, Some("".into())), vec![]),
            "kept: pinned, folder is gone",
        ),
    ];
    for (i, (is, should)) in cases.iter().enumerate() {
        assert_eq!(is, should, "case {i}");
    }
}

#[test]
fn a_worktree_with_somebody_in_it_never_can_go() {
    let agent = |idle| unit(7, "claude", Kind::Agent, X, idle);
    let owned = |mut u: Unit, parent| {
        u.parent = parent;
        u
    };
    let server = |idle| {
        let mut u = unit(8, "vite", Kind::Server, X, idle);
        u.ports = vec![5174];
        u
    };
    let cases: Vec<(String, &str)> = vec![
        (about(|_| {}, vec![agent(60)]), "in progress: merged, but claude is in it"),
        (
            about(|w| w.landed = Landed::Nothing, vec![agent(60)]),
            "in progress: nothing in it yet",
        ),
        (
            about(|w| w.landed = Landed::Open { ahead: 4 }, vec![agent(60)]),
            "in progress: !4 commits",
        ),
        // It works in a subfolder, or its folder is gone.
        (
            about(|_| {}, vec![unit(7, "codex", Kind::Agent, &format!("{X}/web/src"), 60)]),
            "in progress: merged, but codex is in it",
        ),
        (
            about(|w| w.exists = false, vec![agent(60)]),
            "in progress: folder is gone, but claude is in it",
        ),
        // Fresh work by an agent wakes up an old worktree, a sleeping agent does not.
        (
            about(
                |w| (w.landed, w.touched) = (Landed::Open { ahead: 1 }, NOW - 30 * DAY),
                vec![agent(60)],
            ),
            "in progress: !1 commit",
        ),
        (
            about(|w| w.touched = NOW - 9 * DAY, vec![agent(8 * DAY)]),
            "quiet: merged, but claude is still in it",
        ),
        (
            about(
                |w| (w.landed, w.touched) = (Landed::Open { ahead: 1 }, NOW - 9 * DAY),
                vec![agent(8 * DAY)],
            ),
            "quiet: !1 commit",
        ),
        // Editors and shells.
        (
            about(|_| {}, vec![unit(7, "nvim", Kind::Editor, X, 8 * HOUR)]),
            "in progress: merged, but nvim has it open",
        ),
        (
            about(|_| {}, vec![owned(unit(7, "tsserver", Kind::Lsp, X, 8 * HOUR), Parent::Somebody)]),
            "in progress: merged, but an editor has it open",
        ),
        (
            about(|_| {}, vec![owned(unit(7, "gopls", Kind::Lsp, X, 60), Parent::Agent(99))]),
            "in progress: merged, but gopls is in use",
        ),
        (
            about(|_| {}, vec![unit(7, "zsh", Kind::Shell, X, 8 * HOUR)]),
            "in progress: merged, but a shell is open in it",
        ),
        (
            about(|w| w.touched = NOW - 9 * DAY, vec![unit(7, "zsh", Kind::Shell, X, 8 * DAY)]),
            "quiet: merged, but a shell is open in it",
        ),
        // Programs that somebody is using, or that are not ours to judge.
        (
            about(|_| {}, vec![unit(7, "postgres", Kind::Service, X, 8 * HOUR)]),
            "in progress: merged, but postgres runs in it",
        ),
        (
            about(|_| {}, vec![unit(7, "cargo", Kind::Build, X, 5)]),
            "in progress: merged, but cargo is in use",
        ),
        (
            about(|_| {}, vec![owned(server(600), Parent::Agent(99))]),
            "in progress: merged, but vite :5174 is in use",
        ),
        (
            about(|_| {}, vec![owned(server(9 * HOUR), Parent::Service)]),
            "in progress: merged, but vite :5174 is in use",
        ),
        // An unknown program of an agent that has ended gets as long as a build.
        (
            about(|_| {}, vec![unit(7, "worker.py", Kind::Other, X, 59 * 60)]),
            "in progress: merged, but worker.py is in use",
        ),
        (about(|_| {}, vec![unit(7, "worker.py", Kind::Other, X, HOUR)]), "can go: merged"),
        // Programs that were simply left on go with it.
        (about(|_| {}, vec![server(5)]), "can go: merged"),
        (about(|_| {}, vec![owned(server(2 * HOUR), Parent::Agent(99))]), "can go: merged"),
        (about(|_| {}, vec![unit(7, "rust-analyzer", Kind::Lsp, X, 5)]), "can go: merged"),
        // An agent elsewhere that has locked it to work here; one that was killed.
        (
            about(
                |w| w.pinned = Some("claude agent a1b2 (pid 7)".into()),
                vec![unit(7, "claude", Kind::Agent, "/code/shop", 60)],
            ),
            "in progress: merged, but claude is in it",
        ),
        (
            about(
                |w| w.pinned = Some("claude session x (pid 8 start 12:03)".into()),
                vec![unit(7, "claude", Kind::Agent, "/code/shop", 60)],
            ),
            "can go: merged",
        ),
        (
            about(
                |w| (w.pinned, w.touched) = (Some("claude agent a1b2 (pid 8)".into()), NOW - 600),
                vec![],
            ),
            "in progress: merged, but an agent has locked it",
        ),
        (about(|w| w.pinned = Some("claude likes it (pid 7)".into()), vec![]), "kept: claude likes it (pid 7)"),
        // Somebody next door is not somebody in here.
        (about(|_| {}, vec![unit(7, "claude", Kind::Agent, "/code/shop", 5)]), "can go: merged"),
        (
            about(|_| {}, vec![unit(7, "claude", Kind::Agent, &format!("{X}-2"), 5)]),
            "can go: merged",
        ),
    ];
    for (i, (is, should)) in cases.iter().enumerate() {
        assert_eq!(is, should, "case {i}");
    }
}

#[test]
fn the_folder_cure_was_started_in_is_not_swept() {
    let mut world = world(vec![main_checkout("shop"), worktree("x")], vec![]);
    world.here = format!("{X}/src").into();
    assert_eq!(all(&world), ["x | in progress: merged, but you are here"]);
    world.here = "/code/shop".into();
    assert_eq!(all(&world), ["x | can go: merged"]);
}

#[test]
fn a_worktree_with_another_repo_in_it_waits() {
    let holding = |repos: &[&str]| {
        with("x", |w| w.disk.as_mut().unwrap().repos = repos.iter().map(|r| r.to_string()).collect())
    };
    let says = |repos: &[&str]| all(&world(vec![holding(repos)], vec![]));
    assert_eq!(says(&["vendor/foo"]), ["x | in progress: merged, but has another repo inside: vendor/foo"]);
    assert_eq!(says(&["a", "b", "c"]), ["x | in progress: merged, but has another repo inside: a and 2 more"]);
}

#[test]
fn a_worktree_around_another_one_waits() {
    let inner = with("inner", |w| {
        w.path = format!("{X}/.claude/worktrees/inner").into();
        w.landed = Landed::Open { ahead: 1 };
    });
    let mut world = world(vec![worktree("x"), inner], vec![]);
    assert_eq!(
        all(&world),
        ["inner | in progress: !1 commit", "x | in progress: merged, but inner is inside it"]
    );
    world.worktrees[1].exists = false;
    world.worktrees[1].pinned = Some("".into());
    assert_eq!(all(&world)[0], "x | can go: merged");
}

#[test]
fn quiet_can_be_turned_off_or_changed() {
    let world = world(vec![with("x", |w| w.changes = changes(1))], vec![]);
    let group = |quiet_after| items(&world, &Policy { quiet_after, ..Policy::default() })[0].group;
    assert_eq!(group(Some(DAY as u64)), Group::Quiet);
    assert_eq!(group(Some(3 * DAY as u64)), Group::InProgress);
    assert_eq!(group(None), Group::InProgress);
}

#[test]
fn programs() {
    let gone = |mut u: Unit| {
        u.cwd_gone = true;
        u
    };
    let owned = |mut u: Unit| {
        u.parent = Parent::Agent(1);
        u
    };
    let managed = |mut u: Unit| {
        u.parent = Parent::Service;
        u
    };
    let new = |mut u: Unit| {
        u.started = NOW - 30;
        u
    };
    let busy = || with("busy", |w| w.landed = Landed::Open { ahead: 1 });
    let old = || with("old", |w| (w.landed, w.touched) = (Landed::Open { ahead: 1 }, NOW - 9 * DAY));
    let done = || worktree("done");
    let at = |name: &str| format!("/code/shop/.claude/worktrees/{name}");
    let vite = |cwd: &str, idle| {
        let mut u = unit(5, "vite", Kind::Server, cwd, idle);
        u.ports = vec![5199];
        u
    };
    // What there is besides the main checkout; what is said beyond the worktrees.
    let cases: Vec<(&str, Vec<Worktree>, Unit, Option<&str>)> = vec![
        ("no folder", vec![], gone(vite("/tmp/x", 5)), Some("can go: its folder is gone")),
        ("no folder, owned", vec![], gone(owned(vite("/tmp/x", 5))), Some("can go: its folder is gone")),
        ("no folder, new", vec![], gone(new(owned(vite("/tmp/x", 5)))), None),
        ("no folder, new, no owner", vec![], gone(new(vite("/tmp/x", 5))), Some("can go: its folder is gone")),
        ("was a worktree", vec![], gone(vite(&at("y"), 5)), Some("can go: its folder is gone")),
        ("subfolder gone", vec![busy()], gone(vite(&format!("{}/web", at("busy")), 5)), Some("can go: its folder is gone")),
        ("goes with it", vec![with("gone", |w| w.exists = false)], gone(vite(&at("gone"), 5)), None),
        ("own cleanup", vec![], gone(owned(unit(5, "tool", Kind::Other, "/tmp/x", 5))), None),
        ("left on", vec![busy()], vite(&at("busy"), 6 * HOUR), Some("quiet: left running in busy")),
        ("not long", vec![busy()], vite(&at("busy"), 5 * HOUR), None),
        ("owned", vec![busy()], owned(vite(&at("busy"), 60 * HOUR)), None),
        ("said by its row", vec![done()], vite(&at("done"), 60 * HOUR), None),
        ("said by a quiet row", vec![old()], vite(&at("old"), 60 * HOUR), None),
        ("pinned", vec![with("p", |w| w.pinned = Some("".into()))], vite(&at("p"), 60 * HOUR), None),
        ("in main", vec![], vite("/code/shop/web", 6 * HOUR), Some("quiet: left running in shop")),
        ("elsewhere", vec![], vite("/srv/x", 6 * HOUR), Some("quiet: left running in /srv/x")),
        ("language server", vec![busy()], unit(5, "gopls", Kind::Lsp, &at("busy"), HOUR), Some("quiet: left running in busy")),
        ("watcher", vec![busy()], unit(5, "vitest", Kind::Test, &at("busy"), 2 * HOUR), Some("quiet: left running in busy")),
        ("script", vec![], unit(5, "python3", Kind::Other, "/srv/x", 23 * HOUR), None),
        ("old script", vec![], unit(5, "python3", Kind::Other, "/srv/x", DAY), Some("quiet: left running in /srv/x")),
        ("script, no folder", vec![], gone(unit(5, "python3", Kind::Other, &at("y"), 5)), Some("can go: its folder is gone")),
        // Never called left behind.
        ("service", vec![], unit(5, "postgres", Kind::Service, "/srv/x", 90 * DAY), None),
        ("service, no folder", vec![], gone(unit(5, "docker", Kind::Service, "/srv/x", 90 * DAY)), None),
        ("run by the service manager", vec![], gone(managed(vite("/srv/x", 90 * DAY))), None),
        ("shell", vec![], gone(unit(5, "zsh", Kind::Shell, "/srv/x", 90 * DAY)), None),
        ("editor", vec![], gone(unit(5, "nvim", Kind::Editor, "/srv/x", 90 * DAY)), None),
        // An agent is never swept, only mentioned.
        ("agent, no folder", vec![], gone(unit(5, "claude", Kind::Agent, "/srv/x", 5)), Some("in progress: its folder is gone")),
        ("old agent, no folder", vec![], gone(unit(5, "claude", Kind::Agent, "/srv/x", 9 * DAY)), Some("quiet: its folder is gone")),
        ("old agent", vec![], unit(5, "claude", Kind::Agent, "/code/shop", 9 * DAY), Some("quiet: idle in shop")),
        ("agent elsewhere", vec![], unit(5, "claude", Kind::Agent, "/srv/x", 5), None),
    ];
    for (what, mut worktrees, unit, should) in cases {
        worktrees.push(main_checkout("shop"));
        let world = world(worktrees, vec![unit]);
        let rows = items(&world, &Policy::default());
        let row = rows.iter().find(|i| matches!(i.key, Key::Unit(_))).map(say);
        assert_eq!(row.as_deref(), should, "{what}");
    }
}

#[test]
fn what_runs_in_a_worktree_counts_for_it() {
    let mut vite = unit(5, "vite", Kind::Server, X, 9 * HOUR);
    vite.memory = 200 * MB;
    let units = vec![
        unit(3, "tsserver", Kind::Lsp, X, 9 * HOUR),
        vite,
        unit(4, "claude", Kind::Agent, X, 60),
        unit(6, "zsh", Kind::Shell, X, 60),
    ];
    let world = world(vec![with("x", |w| w.landed = Landed::Open { ahead: 1 })], units);
    let rows = items(&world, &Policy::default());
    let x = rows.iter().find(|i| i.name == "x").unwrap();
    // The shell is not shown and not stopped.
    assert_eq!(x.running.iter().map(|id| id.pid).collect::<Vec<_>>(), [4, 5, 3]);
    assert_eq!((x.memory, x.disk), (400 * MB, Some(50 * MB)));
    assert_eq!(x.touched, NOW - 60);
}

fn builds(dirs: &[(&str, u64, i64)]) -> Option<Disk> {
    let builds: Vec<BuildDir> = dirs
        .iter()
        .map(|(name, mb, days)| BuildDir {
            path: PathBuf::from("/code/shop").join(name),
            name: name.to_string(),
            bytes: mb * MB,
            touched: NOW - days * DAY,
        })
        .collect();
    Some(Disk { total: 9000 * MB, builds, repos: vec![] })
}

#[test]
fn main_checkouts() {
    let shop = |touched: i64, disk| {
        let mut w = main_checkout("shop");
        w.touched = NOW - touched * DAY;
        w.disk = disk;
        w.changes = changes(9);
        w
    };
    let run = |label, kind, idle| {
        let mut u = unit(5, label, kind, "/code/shop", idle);
        u.parent = Parent::Somebody;
        u
    };
    let big = || builds(&[("target", 900, 22), (".next", 80, 30), ("dist", 20, 30)]);
    let modules = || builds(&[("node_modules", 900, 22)]);
    let cases: Vec<(&str, Worktree, Vec<Unit>, &[&str])> = vec![
        ("nothing to say", shop(0, None), vec![], &[]),
        ("agent", shop(0, None), vec![run("claude", Kind::Agent, 5)], &["shop | kept: main checkout"]),
        ("server", shop(0, None), vec![run("vite", Kind::Server, 5)], &["shop | kept: main checkout"]),
        ("editor", shop(0, None), vec![run("nvim", Kind::Editor, 5)], &[]),
        ("service", shop(0, None), vec![run("redis", Kind::Service, 5)], &[]),
        ("small builds", shop(0, builds(&[("target", 499, 1)])), vec![], &[]),
        ("fresh builds", shop(0, builds(&[("target", 500, 1)])), vec![], &["shop | kept: main checkout"]),
        ("old builds", shop(0, big()), vec![], &["target and 2 more | quiet: not built in 3 weeks"]),
        ("one of them fresh", shop(0, builds(&[("target", 900, 22), ("dist", 1, 1)])), vec![], &["shop | kept: main checkout"]),
        ("age unknown", shop(0, builds(&[("target", 900, 20_000)])), vec![], &["shop | kept: main checkout"]),
        ("might run from there", shop(0, big()), vec![run("api", Kind::Other, 5)], &["shop | kept: main checkout"]),
        ("an agent does not", shop(0, big()), vec![run("claude", Kind::Agent, 5)],
            &["target and 2 more | quiet: not built in 3 weeks", "shop | kept: main checkout"]),
        ("installed long ago, used today", shop(0, modules()), vec![], &["shop | kept: main checkout"]),
        ("project at rest", shop(40, modules()), vec![], &["node_modules | quiet: not used in 3 weeks"]),
    ];
    for (what, w, units, should) in cases {
        assert_eq!(all(&world(vec![w], units)), should, "{what}");
    }
}

#[test]
fn builds_are_counted_once() {
    let mut main = main_checkout("shop");
    main.disk = builds(&[("target", 900, 22)]);
    let mut agent = unit(5, "claude", Kind::Agent, "/code/shop", 5);
    agent.parent = Parent::Somebody;
    let rows = items(&world(vec![main], vec![agent]), &Policy::default());
    assert_eq!(rows[0].key, Key::Builds("/code/shop".into()));
    assert_eq!((rows[0].disk, rows[0].repo.as_deref()), (Some(900 * MB), Some("shop")));
    assert_eq!((rows[1].disk, rows[1].repo.as_deref()), (Some(0), None));
}

#[test]
fn in_a_bare_repo_the_base_worktree_is_the_main_checkout() {
    let mut world = world(
        vec![with("trunk", |w| (w.landed, w.branch) = (Landed::Base, Some("main".into())))],
        vec![],
    );
    world.repos[0].bare = true;
    assert!(all(&world).is_empty());
    world.worktrees[0].changes = changes(2);
    assert_eq!(all(&world), ["trunk | in progress: !2 unsaved files"]);
}

#[test]
fn branches() {
    let branch = |name: &str, landed, days: i64| Branch {
        name: name.into(),
        sha: "c0ffee".into(),
        landed,
        last_commit: if days == 0 { 0 } else { NOW - days * DAY },
    };
    let cases: Vec<(Vec<Branch>, Option<&str>)> = vec![
        (vec![], None),
        (vec![branch("a", Landed::Merged, 2)], Some("1 branch | can go: a, merged")),
        (
            vec![branch("a", Landed::Merged, 3), branch("b", Landed::Squashed, 2)],
            Some("2 branches | can go: merged"),
        ),
        (
            vec![branch("a", Landed::Squashed, 3), branch("b", Landed::Squashed, 2)],
            Some("2 branches | can go: squash-merged"),
        ),
        // Not worth a word, or a doubt.
        (
            vec![
                branch("open", Landed::Open { ahead: 1 }, 90),
                branch("unknown", Landed::Unknown, 90),
                branch("even", Landed::Nothing, 90),
                branch("unborn", Landed::Unborn, 90),
                branch("main", Landed::Base, 90),
                branch("production", Landed::Merged, 90),
                branch("release/1.2", Landed::Merged, 90),
                branch("no-date", Landed::Merged, 0),
            ],
            None,
        ),
    ];
    for (branches, should) in cases {
        let mut world = world(vec![], vec![]);
        world.repos[0].branches = branches;
        assert_eq!(all(&world).first().map(String::as_str), should);
    }
    let mut world = world(vec![], vec![]);
    world.repos[0].branches = vec![branch("new", Landed::Merged, 1)];
    assert_eq!(all(&world).len(), 1);
    world.repos[0].branches[0].last_commit += 1;
    assert!(all(&world).is_empty(), "younger than a day");
}

#[test]
fn names_tell_rows_apart() {
    let codex = |folder: &str, branch: Option<&str>| {
        with("shop", |w| {
            w.path = PathBuf::from("/home/me/.codex/worktrees").join(folder).join("shop");
            w.branch = branch.map(Into::into);
        })
    };
    let mut world =
        world(vec![codex("a1", Some("codex/fix-cart")), codex("b2", None), worktree("x")], vec![]);
    let names = |world: &World| -> Vec<String> {
        items(world, &Policy::default()).into_iter().map(|i| i.name).collect()
    };
    assert_eq!(names(&world), ["b2/shop", "fix-cart", "x"]);
    // The repo stands next to it. But two rows must not have the same name.
    let mut beside = self::world(vec![worktree("shop-refunds"), worktree("shop-x"), worktree("x"), worktree("shop-2")], vec![]);
    assert_eq!(names(&beside), ["refunds", "shop-2", "shop-x", "x"]);
    beside.worktrees.retain(|w| w.name != "x");
    assert_eq!(names(&beside), ["refunds", "shop-2", "x"]);
    // Two repos with the same name.
    let mut other = repo("shop");
    (other.id, other.main) = ("/old/shop/.git".into(), "/old/shop".into());
    world.repos.push(other);
    assert_eq!(items(&world, &Policy::default())[2].repo.as_deref(), Some("code/shop"));
}

#[test]
fn order() {
    let sized = |name: &str, mb: u64| with(name, |w| w.disk = Some(Disk { total: mb * MB, builds: vec![], repos: vec![] }));
    let quiet = |name: &str, days| with(name, |w| {
        (w.landed, w.touched) = (Landed::Open { ahead: 1 }, NOW - days * DAY)
    });
    let names = |worktrees| -> Vec<String> {
        items(&world(worktrees, vec![]), &Policy::default()).into_iter().map(|i| i.name).collect()
    };
    // By what it brings back, in coarse steps; then by name.
    assert_eq!(
        names(vec![sized("c", 300), sized("tiny", 1), sized("a", 900), sized("big", 9000), sized("b", 400)]),
        ["big", "a", "b", "c", "tiny"]
    );
    // By name until everything is measured.
    assert_eq!(names(vec![sized("c", 9000), with("a", |w| w.disk = None), sized("b", 1)]), ["a", "b", "c"]);
    // Newest first, except for differences that do not matter; then oldest first.
    assert_eq!(
        names(vec![
            quiet("old", 30),
            quiet("older", 90),
            quiet("three-days", 3),
            with("busy-b", |w| (w.changes, w.touched) = (changes(1), NOW - 1)),
            with("busy-a", |w| (w.changes, w.touched) = (changes(1), NOW - 900)),
            with("pinned-b", |w| w.pinned = Some("".into())),
            with("Pinned-a", |w| w.pinned = Some("".into())),
        ]),
        ["older", "old", "busy-a", "busy-b", "three-days", "Pinned-a", "pinned-b"]
    );
}

#[test]
fn sentences() {
    let say = |world: &World| sentence(world, &items(world, &Policy::default()));
    let mut w = world(vec![worktree("x")], vec![unit(5, "vite", Kind::Server, X, HOUR)]);
    assert_eq!(say(&w), "1 thing can go. You'd get back 50 MB of disk and 100 MB of memory.");
    w.units.clear();
    assert_eq!(say(&w), "1 thing can go. You'd get back 50 MB of disk.");
    w.worktrees.push(with("y", |w| w.disk = None));
    assert_eq!(say(&w), "2 things can go. You'd get back at least 50 MB of disk.");
    w.worktrees = vec![with("y", |w| w.exists = false)];
    assert_eq!(say(&w), "1 thing can go.");
    w.looking = true;
    assert_eq!(say(&w), "Looking around…");
    w.looking = false;
    w.worktrees = vec![with("x", |w| (w.changes, w.touched) = (changes(1), NOW - 9 * DAY))];
    assert_eq!(say(&w), "Nothing to sweep. 1 thing has gone quiet.");
    w.worktrees.push(with("y", |w| (w.changes, w.touched) = (changes(1), NOW - 9 * DAY)));
    assert_eq!(say(&w), "Nothing to sweep. 2 things have gone quiet.");
    w.worktrees.clear();
    let calm = say(&w);
    for later in 0..100 {
        w.now = NOW + later * 600;
        assert!(w.now >= NOW + DAY || say(&w) == calm, "changed while looking at it");
        assert!(say(&w).chars().count() < 30);
    }
    w.repos.clear();
    assert!(say(&w).starts_with("No repositories found."));
}

#[test]
fn the_heart_fills_with_every_thing_cleared() {
    let go = |n: usize| {
        let mut row = items(&world(vec![worktree("x")], vec![]), &Policy::default()).remove(0);
        let mut rows = vec![row.clone(); n];
        row.group = Group::Quiet;
        rows.push(row);
        wellness(&rows)
    };
    assert_eq!(go(0), 1.0);
    for n in 0..12 {
        assert!(go(n) - go(n + 1) > 0.02, "{n}");
    }
    assert!(go(12) < 0.2);
}

#[test]
fn the_running_view() {
    let at = |name: &str| format!("/code/shop/.claude/worktrees/{name}");
    let mut claude = unit(1, "claude", Kind::Agent, "/code/shop", 5);
    claude.memory = 900 * MB;
    let mut vite = unit(2, "vite", Kind::Server, &at("busy"), 2 * HOUR);
    (vite.ports, vite.parent) = (vec![5173], Parent::Agent(1));
    let mut gone = unit(3, "next", Kind::Server, &at("deleted"), 60);
    gone.cwd_gone = true;
    gone.memory = 300 * MB;
    let units = vec![
        claude,
        vite,
        gone,
        unit(4, "tsserver", Kind::Lsp, &at("done"), 60),
        unit(5, "storybook", Kind::Server, "/code/shop", 9 * HOUR),
        unit(6, "postgres", Kind::Service, "/srv/pg", 60 * HOUR),
        unit(7, "zsh", Kind::Shell, "/srv", 60),
        unit(8, "codex", Kind::Agent, "/srv/tool", 9 * DAY),
        unit(9, "gopls", Kind::Lsp, &at("old"), 9 * DAY),
        unit(10, "worker.py", Kind::Other, &at("busy"), 2 * DAY),
        unit(11, "watch.sh", Kind::Other, &at("busy"), 23 * HOUR),
        unit(12, "crawler", Kind::Other, &at("done"), 2 * HOUR),
    ];
    let worktrees = vec![
        main_checkout("shop"),
        worktree("done"),
        with("busy", |w| w.changes = changes(1)),
        with("old", |w| (w.changes, w.touched) = (changes(1), NOW - 9 * DAY)),
    ];
    let world = world(worktrees, units);
    let rows = running(&world, &items(&world, &Policy::default()));
    let lines: Vec<String> = rows
        .iter()
        .map(|r| format!("{} {} | {} | {}", if r.left { "left" } else { "used" }, r.title, r.place, r.remark))
        .collect();
    assert_eq!(
        lines,
        [
            "left next | deleted | its folder is gone",
            "left codex | /srv/tool | idle 9d",
            "left crawler | done | goes with its worktree",
            "left gopls | old | left running",
            "left storybook | shop | left running",
            "left tsserver | done | goes with its worktree",
            "left worker.py | busy | left running",
            "used claude | shop | ",
            "used postgres | /srv/pg | a service",
            "used vite :5173 | busy | started by claude, idle 2h",
            "used watch.sh | busy | idle 23h",
        ]
    );
}

#[test]
fn everything_leaves_nothing_out() {
    let units = vec![
        unit(5, "vite", Kind::Server, X, 60),
        unit(6, "postgres", Kind::Service, "/srv/pg", 60),
        unit(7, "zsh", Kind::Shell, "/srv", 60),
    ];
    let world = world(vec![main_checkout("shop"), worktree("x")], units);
    let mut rows: Vec<String> = everything(&world, &Policy::default())
        .iter()
        .map(|i| format!("{} | {}", i.name, say(i)))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            "postgres | in progress: running in /srv/pg",
            "shop | kept: main checkout",
            "vite | can go: goes with x",
            "x | can go: merged",
        ]
    );
    assert_eq!(item_of(&world, &world.units[0]).reason, "running in x");
}

#[test]
fn numbers() {
    let cases = [
        (0, "0"),
        (1, "1 KB"),
        (38 * 1024, "38 KB"),
        (MB - 1, "1 MB"),
        (460 * MB, "460 MB"),
        (999 * MB, "999 MB"),
        (1000 * MB, "1.0 GB"),
        (1229 * MB, "1.2 GB"),
        (99 * 1024 * MB, "99.0 GB"),
        (212 * 1024 * MB, "212 GB"),
        (1536 * 1024 * MB, "1.5 TB"),
    ];
    for (n, should) in cases {
        assert_eq!(bytes(n), should);
    }
    let cases = [
        (-5, "now"),
        (59, "now"),
        (60, "1m"),
        (12 * 60 + 59, "12m"),
        (3 * HOUR, "3h"),
        (DAY, "1d"),
        (8 * DAY, "8d"),
        (13 * DAY, "13d"),
        (14 * DAY, "2w"),
        (35 * DAY, "5w"),
        (800 * DAY, "2y"),
    ];
    for (n, should) in cases {
        assert_eq!(ago(n), should);
    }
    for (days, should) in [(1, "1 day"), (9, "9 days"), (22, "3 weeks"), (61, "2 months")] {
        assert_eq!(span(days * DAY), should);
    }
}
