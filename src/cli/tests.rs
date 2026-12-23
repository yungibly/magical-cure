use super::*;
use crate::model::{BuildDir, Disk, Parent, ProcId, Stays, Step, Stop};
use crate::triage::tests::{main_checkout, repo, unit, with, world, worktree, NOW};

const WAIT: i64 = 9 * 3600;

fn parse(line: &str) -> Result<Args, Fail> {
    Args::parse(line.split_whitespace().map(String::from).collect())
}

/// `code: message`
fn refused(line: &str) -> String {
    let (code, message) = parse(line).expect_err(line);
    format!("{code}: {}", message.replace(" See `cure help`.", ""))
}

#[test]
fn command_lines() {
    let args = parse("sweep -n .").unwrap();
    assert_eq!((args.command, args.dry_run, args.yes, args.words), ("sweep", true, false, vec![".".into()]));
    let args = parse("clear a b --yes --keep-branch").unwrap();
    assert_eq!((args.command, args.yes, args.force, args.words.len()), ("clear", true, false, 2));
    assert!(!args.choices().branches);
    assert_eq!(parse("clear -- --odd-name").unwrap().words, ["--odd-name"]);
    for (line, command) in [
        ("", "screen"), ("/", "screen"), ("--calm", "screen"), ("--demo", "screen"),
        ("help", "help"), ("--help", "help"), ("-h", "help"), ("ls --help", "help"), ("--version", "version"),
        ("ls --json --all", "ls"), ("undo", "undo"), ("pin a", "pin"), ("unpin a", "unpin"),
    ] {
        assert_eq!(parse(line).unwrap().command, command, "{line}");
    }
    for (line, seconds) in [("7d", Some(604_800)), ("12h", Some(43_200)), ("2w", Some(1_209_600)), ("never", None)] {
        assert_eq!(parse(&format!("ls --quiet-after {line}")).unwrap().policy.quiet_after, seconds);
        assert_eq!(parse(&format!("--quiet-after={line}")).unwrap().policy.quiet_after, seconds);
    }
}

#[test]
fn a_wrong_command_line_says_what_was_meant() {
    for (line, answer) in [
        ("swep", "2: There is no command and no folder called \"swep\". Did you mean `cure sweep`?"),
        ("/no/such/folder", "2: There is no command and no folder called \"/no/such/folder\"."),
        ("sweep --dryrun", "2: cure sweep has no option --dryrun. Did you mean --dry-run?"),
        ("sweep --force", "2: cure sweep has no option --force. It belongs to cure clear."),
        ("ls -n", "2: cure ls has no option -n. It belongs to cure sweep."),
        ("--json", "2: cure has no option --json. It belongs to cure ls."),
        ("clear --colour x", "2: cure clear has no option --colour."),
        ("ls --json=yes", "2: --json takes no value."),
        ("ls --quiet-after 7", "2: --quiet-after needs a time such as 12h, 7d, 2w or never, not \"7\"."),
        ("clear -y", "2: cure clear needs to know what: a name, a path, :PORT or a pid."),
        ("pin a b", "2: cure pin needs the name of one worktree."),
        ("undo a", "2: cure undo takes no words."),
    ] {
        assert_eq!(refused(line), answer, "{line}");
    }
    let wrong = parse("ls /no/such/folder").unwrap().scope().unwrap_err();
    assert_eq!(wrong.0, 2);
}

#[test]
fn the_help_fits_a_page_and_names_every_option() {
    assert!(HELP.lines().count() <= 75, "{}", HELP.lines().count());
    assert!(HELP.lines().all(|l| width(l) <= 80));
    for command in COMMANDS.iter().filter(|c| !["help", "version"].contains(*c)) {
        assert!(HELP.contains(&format!("cure {command}")), "{command}");
        for option in options(command) {
            assert!(HELP.contains(option), "{option}");
        }
    }
}

/// Two repos, five worktrees, some programs.
fn machine() -> World {
    let vite = |pid, cwd: &str, port| {
        let mut u = unit(pid, "vite", Kind::Server, cwd, 60);
        u.ports = vec![port];
        u.parent = Parent::Somebody;
        u
    };
    let mut other = with("fix-cart", |w| {
        w.path = "/code/billing/.claude/worktrees/fix-cart".into();
        w.repo = "/code/billing/.git".into();
        w.landed = Landed::Open { ahead: 2 };
        w.disk = Some(Disk { total: 5 << 20, ..Disk::default() });
    });
    other.branch = Some("fix-cart".into());
    let at = |name: &str| format!("/code/shop/.claude/worktrees/{name}");
    let mut idle = vite(12, &at("fix-cart"), 5174);
    idle.parent = Parent::Nobody;
    let mut world = world(
        vec![
            main_checkout("shop"),
            worktree("fix-cart"),
            with("redesign", |w| w.landed = Landed::Open { ahead: 4 }),
            with("demo", |w| w.pinned = Some("for friday".into())),
            with("4711", |w| w.landed = Landed::Nothing),
            other,
        ],
        vec![
            idle,
            vite(13, &at("redesign"), 5173),
            unit(14, "claude", Kind::Agent, &at("redesign"), 60),
            unit(15, "postgres", Kind::Service, "/code/shop", WAIT),
            unit(16, "next", Kind::Server, "/code/shop", WAIT),
        ],
    );
    world.repos.push(repo("billing"));
    world
}

fn found(world: &World, word: &str) -> String {
    let rows = triage::everything(world, &Policy::default());
    let found = find(world, &rows, word);
    match only_one(word, found, world, &rows) {
        Ok(item) => exactly(world, item),
        Err((code, message)) => format!("{code}: {message}"),
    }
}

#[test]
fn words_that_fit_one_thing() {
    let mut world = machine();
    world.repos[0].branches = vec![crate::model::Branch {
        name: "old".into(),
        sha: "1".into(),
        landed: Landed::Merged,
        last_commit: NOW - 9 * 86_400,
    }];
    for (word, is) in [
        ("redesign", "/code/shop/.claude/worktrees/redesign"),
        ("claude/redesign", "/code/shop/.claude/worktrees/redesign"),
        ("shop/redesign", "/code/shop/.claude/worktrees/redesign"),
        ("shop/fix-cart", "/code/shop/.claude/worktrees/fix-cart"),
        ("claude/fix-cart", "/code/shop/.claude/worktrees/fix-cart"),
        ("billing/fix-cart", "/code/billing/.claude/worktrees/fix-cart"),
        ("/code/billing/.claude/worktrees/fix-cart/", "/code/billing/.claude/worktrees/fix-cart"),
        ("shop", "/code/shop"),
        ("/code/shop", "/code/shop"),
        (":5173", ":5173"),
        ("13", ":5173"),
        ("14", "14"),
        ("claude", "14"),
        ("next", "16"),
        ("shop/next", "16"),
        ("vite :5174", ":5174"),
        ("4711", "/code/shop/.claude/worktrees/4711"),
        ("shop/branches", "shop/branches"),
        ("branches", "shop/branches"),
    ] {
        assert_eq!(found(&world, word), is, "{word}");
    }
}

#[test]
fn words_that_do_not() {
    let world = machine();
    assert_eq!(
        found(&world, "vite"),
        "2: \"vite\" fits 2. Say which one:
  :5174  vite :5174  goes with fix-cart
  :5173  vite :5173  running in redesign"
    );
    assert_eq!(
        found(&world, "fix-cart"),
        "2: \"fix-cart\" fits 2. Say which one:
  /code/billing/.claude/worktrees/fix-cart  fix-cart  2 commits
  /code/shop/.claude/worktrees/fix-cart     fix-cart  merged"
    );
    assert_eq!(found(&world, "redesing"), "3: Nothing fits \"redesing\". Did you mean redesign?");
    assert_eq!(found(&world, ":99"), "3: Nothing fits \":99\". `cure ls --all` shows what there is.");
    assert_eq!(found(&world, "main"), "3: Nothing fits \"main\". `cure ls --all` shows what there is.");
}

#[test]
fn what_yes_does_not_cover() {
    let mut world = machine();
    let said = |world: &World, word: &str, keep_branch| -> Vec<String> {
        let rows = triage::everything(world, &Policy::default());
        let items = find(world, &rows, word);
        items.iter().flat_map(|i| pinned(world, i).into_iter().chain(doubts(world, i, keep_branch))).collect()
    };
    let none: [&str; 0] = [];
    assert_eq!(said(&world, "shop/fix-cart", false), none);
    assert_eq!(said(&world, "4711", false), none);
    assert_eq!(said(&world, ":5173", false), none);
    assert_eq!(
        said(&world, "redesign", false),
        ["redesign has work that is only here: 4 commits.", "Somebody uses redesign: claude is in it."]
    );
    // What is on a disk that is not there cannot be checked.
    let there = world.worktrees[4].clone();
    (world.worktrees[4].exists, world.worktrees[4].unplugged) = (false, true);
    for keep_branch in [false, true] {
        assert_eq!(said(&world, "4711", keep_branch), ["4711 has work that is only here: its disk may not be connected."]);
    }
    world.worktrees[4] = there;
    // The commits stay on the branch; claude is still there.
    assert_eq!(said(&world, "redesign", true), ["Somebody uses redesign: claude is in it."]);
    world.worktrees[2].local_files = vec![".env".into()];
    assert_eq!(said(&world, "redesign", true).len(), 2);
    assert_eq!(said(&world, "claude", false), ["claude is an agent. Stopping it ends its conversation."]);
    assert_eq!(said(&world, "postgres", false), ["postgres is a service. Others may be using it."]);
    assert_eq!(said(&world, "demo", false), ["demo is pinned (for friday). `cure unpin demo` first."]);
    // A main checkout stays, but what runs in it does not.
    world.here = "/code/shop".into();
    assert_eq!(said(&world, "shop", false), ["postgres is a service. Others may be using it."]);
    world.here = "/code/shop/.claude/worktrees/4711/src".into();
    assert_eq!(said(&world, "4711", false), ["Somebody uses 4711: you are here."]);
}

#[test]
fn the_list_as_text() {
    let world = machine();
    let items = triage::items(&world, &Policy::default());
    assert_eq!(
        table(&world, &items, usize::MAX, Paint(false)),
        "\
Can go                                                           memory   disk  idle
  fix-cart  shop     merged                vite :5174            100 MB  50 MB    2d
  4711      shop     never used                                          50 MB    2d

Gone quiet
  next               left running in shop                        100 MB           9h

In progress
  redesign  shop     4 commits             ● claude, vite :5173  200 MB  50 MB    1m
  fix-cart  billing  2 commits                                            5 MB    2d

Kept
♡ demo      shop     for friday                                          50 MB    2d
"
    );
    // Whatever the room, nothing sticks out and the names are whole.
    for room in [100, 80, 60, 50] {
        let text = table(&world, &items, room, Paint(false));
        assert!(text.lines().all(|l| width(l) <= room), "{room}\n{text}");
        assert!(text.contains("redesign") && text.contains("fix-cart"), "{room}\n{text}");
    }
    // Colours only where they were asked for, and no escape codes from outside.
    assert!(!table(&world, &items, 80, Paint(false)).contains('\x1b'));
    assert!(table(&world, &items, 80, Paint(true)).contains("\x1b[33m4 commits\x1b[0m"));
}

#[test]
fn json_is_one_flat_object_a_line() {
    let world = machine();
    let items = triage::items(&world, &Policy::default());
    let text = json(&world, &items);
    let all: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    assert_eq!((all.len(), text.lines().count()), (items.len(), items.len() + 2));
    let redesign = all.iter().find(|v| v["name"] == "redesign").unwrap();
    assert_eq!(
        redesign.to_string(),
        serde_json::json!({
            "group": "in-progress", "kind": "worktree", "name": "redesign", "repo": "shop",
            "path": "/code/shop/.claude/worktrees/redesign", "branch": "claude/redesign",
            "reason": "4 commits", "careful": true, "running": ["claude", "vite :5173"],
            "ports": [5173], "pids": [14, 13], "memory": 200 << 20, "disk": 50 << 20,
            "touched": NOW - 60,
        })
        .to_string()
    );
    assert_eq!(json(&world, &[]), "[]\n");
}

fn step(name: &str, what: What, stops: Vec<Stop>) -> Step {
    Step {
        key: Key::Unit(ProcId { pid: 1, start: 1 }),
        name: name.into(),
        what,
        stops,
        somebody: vec![],
        disk: 0,
        memory: 0,
        keeps: None,
    }
}

#[test]
fn a_plan_is_printed_step_by_step() {
    let root = ProcId { pid: 13, start: 1 };
    let stop = || vec![Stop { root, title: "vite :5173".into(), members: vec![root] }];
    let removal = |branch: Option<&str>| What::RemoveWorktree {
        worktree: Box::new(worktree("a")),
        repo: repo("shop"),
        branch: branch.map(Into::into),
    };
    let mut first = step("a", removal(Some("claude/a")), stop());
    first.keeps = Some("2 commits, 3 unsaved files".into());
    let target =
        BuildDir { path: "/code/shop/target".into(), name: "target".into(), bytes: 3 << 30, touched: 0 };
    let plan = Plan {
        steps: vec![
            first,
            step("b", removal(None), vec![]),
            step(
                "2 branches",
                What::DeleteBranches {
                    repo: repo("shop"),
                    branches: vec![("x".into(), "1".into()), ("y".into(), "2".into())],
                },
                vec![],
            ),
            step("target", What::DeleteBuilds { root: "/code/shop".into(), dirs: vec![target] }, vec![]),
            step("vite :5173", What::Stop, stop()),
        ],
        stays: vec![Stays { key: Key::Unit(root), name: "c".into(), why: "it is pinned".into() }],
    };
    assert_eq!(
        describe(&plan, Paint(false)),
        "\
a  shop
  stop    vite :5173 (pid 13)
  keep    2 commits, 3 unsaved files, for cure undo
  remove  /code/shop/.claude/worktrees/a
  delete  branch claude/a
b  shop
  remove  /code/shop/.claude/worktrees/a
  leave   branch claude/a
2 branches  shop
  delete  branch x
  delete  branch y
target
  delete  /code/shop/target (3.0 GB)
vite :5173
  stop    vite :5173 (pid 13)
c
  stays   it is pinned
"
    );
}

#[test]
fn what_is_said_afterwards() {
    let done = |steps: Vec<(&str, What)>| {
        let stop = Stop { root: ProcId { pid: 13, start: 1 }, title: "vite :5173".into(), members: vec![] };
        let sized = |(name, what)| Step { disk: 60 << 20, ..step(name, what, vec![stop.clone()]) };
        summary(&Plan { steps: steps.into_iter().map(sized).collect(), stays: vec![] })
    };
    let removal = || What::RemoveWorktree { worktree: Box::new(worktree("a")), repo: repo("shop"), branch: None };
    let builds = || What::DeleteBuilds { root: "/code/app".into(), dirs: vec![] };
    for (steps, said) in [
        (vec![], "Nothing was cleared."),
        (vec![("a", removal())], "Cleared a, which frees 60 MB of disk. `cure undo` brings it back."),
        (vec![("a", removal()), ("b", removal())], "Cleared 2 worktrees, which frees 120 MB of disk. `cure undo` brings them back."),
        // It is still there.
        (vec![("app", builds())], "Deleted the build files of app and stopped vite :5173, which frees 60 MB of disk."),
        (vec![("a", removal()), ("vite :5173", What::Stop)],
            "Cleared a and stopped vite :5173, which frees 120 MB of disk. `cure undo` brings back the worktrees and branches."),
        (vec![("vite :5173", What::Stop); 2], "Stopped 2 programs, which frees 120 MB of disk."),
    ] {
        assert_eq!(done(steps), said);
    }
}

#[test]
fn it_knows_where_it_was_started() {
    let all = ancestors();
    assert!(all.contains(&std::process::id()));
    assert!(all.contains(&std::os::unix::process::parent_id()));
}
