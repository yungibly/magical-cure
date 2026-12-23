//! The screen, driven like a user would: events in, picture out.

use super::app::{App, Effect, Spot, View};
use super::surface::{Depth, Painter};
use super::theme::Theme;
use crate::demo::{Demo, Scene};
use crate::model::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

struct Stage {
    app: App,
    theme: Theme,
}

impl Stage {
    fn new(world: World, size: (usize, usize)) -> Self {
        let app = App::new(world, Policy::default(), false, size);
        let mut stage = Stage { app, theme: Theme::new(Depth::True, false) };
        stage.draw();
        stage
    }

    fn usual() -> Self {
        Stage::new(Demo::settled(Scene::Usual), (100, 40))
    }

    fn draw(&mut self) {
        self.app.draw(&self.theme);
    }

    /// `j`, `enter`, `esc`, `tab`, `space`: several at once, separated by spaces.
    fn press(&mut self, keys: &str) -> Vec<Effect> {
        let mut out = Vec::new();
        for k in keys.split(' ') {
            let code = match k {
                "enter" => KeyCode::Enter,
                "esc" => KeyCode::Esc,
                "tab" => KeyCode::Tab,
                "space" => KeyCode::Char(' '),
                _ => KeyCode::Char(k.chars().next().unwrap()),
            };
            out.extend(self.app.key(KeyEvent::new(code, KeyModifiers::NONE)));
            self.draw();
        }
        out
    }

    fn click(&mut self, x: usize, y: usize) -> Vec<Effect> {
        let kind = MouseEventKind::Down(MouseButton::Left);
        let out = self.app.mouse(MouseEvent { kind, column: x as u16, row: y as u16, modifiers: KeyModifiers::NONE });
        self.draw();
        out
    }

    fn wait(&mut self, seconds: f64) {
        self.app.tick(self.app.time + seconds, self.app.world.now);
        self.draw();
    }

    fn update(&mut self, update: Update) {
        self.app.update(update);
        self.draw();
    }

    fn screen(&self) -> String {
        let s = self.app.shown.surface.as_ref().unwrap();
        (0..s.rows).map(|y| s.row_text(y) + "\n").collect()
    }

    fn find(&self, text: &str) -> (usize, usize) {
        let screen = self.screen();
        let (y, line) = screen.lines().enumerate().find(|(_, l)| l.contains(text)).unwrap_or_else(|| panic!("no {text:?} in\n{screen}"));
        (line[..line.find(text).unwrap()].chars().count(), y)
    }

    fn under_cursor(&self) -> String {
        self.app.current().map(|i| i.name).unwrap_or_default()
    }

    fn names(&self) -> Vec<&str> {
        self.app.rows.iter().map(|r| r.name.as_str()).collect()
    }

    fn go_to(&mut self, name: &str) {
        self.press("g");
        for _ in 0..60 {
            if self.under_cursor() == name {
                return;
            }
            self.press("j");
        }
        panic!("{name} is not in\n{}", self.screen());
    }

    /// Accept the question and carry the plan out; `fail` are the names that stay.
    fn carry_out(&mut self, fail: &[&str]) -> Plan {
        let mut effects = self.press("enter");
        let Some(Effect::Start(plan)) = effects.pop() else { panic!("{effects:?}\n{}", self.screen()) };
        for step in &plan.steps {
            self.update(Update::Clearing(step.key.clone()));
            self.end(step, !fail.contains(&step.name.as_str()));
            self.wait(0.3);
        }
        self.update(Update::Done);
        self.wait(0.1);
        plan
    }

    fn end(&mut self, step: &Step, well: bool) {
        let freed = Freed { disk: step.disk, memory: step.memory, undoable: true };
        let result = if well { Ok(freed) } else { Err("it does not stop".to_string()) };
        self.update(Update::Cleared(Outcome { key: step.key.clone(), name: step.name.clone(), result }));
    }
}

fn repo_update(world: &World, name: &str) -> Update {
    let repo = world.repos.iter().find(|r| r.name == name).unwrap().clone();
    let trees = world.worktrees.iter().filter(|w| w.repo == repo.id).cloned().collect();
    Update::Repo(repo, trees)
}

#[test]
fn the_cursor_stays_on_top_until_it_is_moved_and_then_on_its_row() {
    let world = Demo::settled(Scene::Usual);
    let mut s = Stage::new(World { looking: true, repos: vec![], worktrees: vec![], units: vec![], ..world.clone() }, (100, 40));
    assert!(s.screen().contains("Looking around"));
    s.update(repo_update(&world, "notes"));
    s.update(repo_update(&world, "billing-api"));
    assert_eq!(s.under_cursor(), s.names()[0]);
    s.go_to("offline-sync");
    s.update(repo_update(&world, "storefront"));
    s.update(Update::Looked);
    assert_eq!(s.under_cursor(), "offline-sync");
}

#[test]
fn a_row_that_goes_hands_the_cursor_to_its_neighbour() {
    let mut s = Stage::usual();
    s.go_to("idempotency-keys");
    let next = s.names().iter().position(|n| *n == "idempotency-keys").map(|i| s.names()[i + 1].to_string()).unwrap();
    let mut world = s.app.world.clone();
    world.worktrees.retain(|w| w.name != "idempotency-keys");
    s.update(repo_update(&world, "billing-api"));
    assert_eq!(s.under_cursor(), next);
}

#[test]
fn a_question_survives_what_it_is_about() {
    let mut s = Stage::usual();
    s.go_to("vite :5199");
    s.press("x");
    let mut units = s.app.world.units.clone();
    units.retain(|u| u.ports != [5199]);
    let machine = s.app.world.machine;
    s.update(Update::Running(units, machine));
    assert!(s.app.sheet.is_some());
    s.press("esc");
    assert!(!s.screen().contains("vite :5199"), "{}", s.screen());
}

#[test]
fn marks_survive_a_new_look_and_are_cleared_together() {
    let mut s = Stage::usual();
    s.go_to("scratch");
    s.press("space");
    s.go_to("search-facets");
    s.press("space r");
    let world = s.app.world.clone();
    s.update(repo_update(&world, "storefront"));
    s.update(Update::Looked);
    s.press("x");
    assert!(s.screen().contains("Clear 2 worktrees?"), "{}", s.screen());
    assert!(s.screen().contains("search-facets: 6 commits, 6 unsaved files"));
    let plan = s.carry_out(&[]);
    assert_eq!(plan.steps.len(), 2);
    assert!(s.app.marks.is_empty());
}

#[test]
fn sweeping_takes_what_can_go_and_is_seen() {
    let mut s = Stage::usual();
    let all = s.app.rows.iter().filter(|r| r.group == Group::CanGo).count();
    s.press("s");
    assert_eq!(s.app.sheet.as_ref().unwrap().plan.steps.len(), all);
    s.press("esc / n o t e s enter s");
    let plan = s.carry_out(&[]);
    let names: Vec<_> = plan.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["ghosty", "offline-sync"]);
}

#[test]
fn a_question_lights_only_what_it_is_about() {
    let mut s = Stage::usual();
    s.go_to("search-facets");
    s.press("space");
    let row = |s: &Stage| s.screen().lines().nth(s.find("search-facets ").1).unwrap().to_string();
    assert!(row(&s).contains('✦'));
    s.press("s");
    assert!(!row(&s).contains('✦'), "{}", s.screen());
}

#[test]
fn the_question_names_worktrees_only_if_some_are_out_of_sight() {
    let mut s = Stage::usual();
    s.press("s");
    assert!(!s.screen().contains("worktrees  "), "{}", s.screen());
    s.app.resize(80, 24);
    s.draw();
    assert!(s.screen().contains("worktrees  "), "{}", s.screen());
}

#[test]
fn what_is_said_yes_to_during_a_plan_comes_after_it() {
    let mut s = Stage::usual();
    s.go_to("scratch");
    s.press("x");
    let Some(Effect::Start(first)) = s.press("enter").pop() else { panic!() };
    s.go_to("offline-sync");
    s.press("x");
    assert!(s.press("enter").is_empty());
    // Neither of them is asked about again, and a sweep takes the rest.
    s.go_to("offline-sync");
    s.press("x");
    assert!(s.app.sheet.is_none());
    s.press("s");
    let names: Vec<_> = s.app.sheet.as_ref().unwrap().plan.steps.iter().map(|s| s.name.clone()).collect();
    assert!(names.len() == 6 && !names.contains(&"scratch".into()) && !names.contains(&"offline-sync".into()), "{names:?}");
    s.press("esc");
    let step = &first.steps[0];
    assert!(s.app.next_plan().is_none());
    s.end(step, true);
    s.update(Update::Done);
    let Some(Effect::Start(second)) = s.app.next_plan() else { panic!() };
    assert_eq!(second.steps[0].name, "offline-sync");
    assert!(s.app.next_plan().is_none());
}

#[test]
fn a_search_ends_when_all_it_found_is_cleared() {
    let mut s = Stage::usual();
    s.press("/ p y r i enter x");
    s.carry_out(&[]);
    s.wait(1.0);
    assert!(s.app.search.is_none() && s.app.rows.len() > 5, "{}", s.screen());
}

#[test]
fn the_keys_stay_the_same_from_row_to_row() {
    let mut s = Stage::usual();
    let keys = |s: &Stage| s.screen().lines().rev().find(|l| l.contains("? keys")).unwrap().to_string();
    let first = keys(&s);
    for name in ["ghosty", "14 branches", "invoice-pdf", "checkout-redesign"] {
        s.go_to(name);
        assert_eq!(keys(&s), first);
    }
    s.press("enter");
    for key in ["d diff", "p keep", "t trim"] {
        assert!(keys(&s).contains(key), "{}", keys(&s));
    }
}

#[test]
fn escape_leaves_everything_but_cure() {
    let mut s = Stage::usual();
    for open in ["?", "s", "x", "/ a b", "enter", "space", "/ v i t e enter", "tab /"] {
        let mut effects = s.press(open);
        for _ in 0..5 {
            effects.extend(s.press("esc"));
        }
        assert!(effects.is_empty());
        assert!(s.app.sheet.is_none() && s.app.search.is_none() && !s.app.help && s.app.marks.is_empty());
    }
    assert!(matches!(s.press("q").as_slice(), [Effect::Quit]));
}

#[test]
fn search_finds_branches_programs_and_ports() {
    let mut s = Stage::usual();
    for (text, name) in [(": 3 0 0 0", "search-facets"), ("s r c s e t", "perf-images"), ("w i s h l", "14 branches"), ("p y r i", "idempotency-keys")] {
        s.press(&format!("/ {text}"));
        assert_eq!(s.names(), [name]);
        s.press("esc");
    }
    s.press("/ c l a u d e");
    assert_eq!(s.names(), ["checkout-redesign", "webhooks-retry"]);
    s.press("/");
    assert!(s.app.rows.len() > 5, "branches that begin with claude/");
    s.press("esc");
    s.press("/ z z z");
    assert!(s.screen().contains("Nothing matches"));
}

#[test]
fn what_is_kept_is_not_cleared_by_accident() {
    let mut s = Stage::usual();
    s.go_to("a11y-pass");
    s.press("space x");
    assert!(s.app.marks.is_empty() && s.app.sheet.is_none());
    assert!(s.screen().contains("a11y-pass is kept."));
    assert!(matches!(s.press("p").as_slice(), [Effect::Pin(_, false)]));
}

#[test]
fn a_failure_stays_on_its_row_with_the_reason() {
    let mut s = Stage::usual();
    s.press("s");
    s.carry_out(&["fix-cart-rounding"]);
    s.wait(60.0);
    assert!(s.screen().contains("fix-cart-rounding could not be cleared."), "{}", s.screen());
    s.press("j");
    let (_, y) = s.find("fix-cart-rounding");
    assert!(s.screen().lines().nth(y).unwrap().contains("it does not stop"));
}

#[test]
fn what_was_stopped_does_not_come_up_again() {
    let mut s = Stage::new(Demo::settled(Scene::Usual), (100, 24));
    s.go_to("fix-cart-rounding");
    s.press("x");
    let Some(Effect::Start(plan)) = s.press("enter").pop() else { panic!() };
    // Out of sight, so nothing keeps the row.
    s.press("G");
    s.end(&plan.steps[0], true);
    let mut world = s.app.world.clone();
    world.worktrees.retain(|w| w.name != "fix-cart-rounding");
    s.update(repo_update(&world, "storefront"));
    s.wait(0.1);
    // What runs has not been read again yet.
    assert!(!s.names().contains(&"vite :5174"), "{}", s.screen());
}

#[test]
fn a_cleared_row_leaves_a_gap_that_closes_once() {
    let mut s = Stage::usual();
    s.go_to("fix-cart-rounding");
    s.press("x");
    let (_, before) = s.find("scratch");
    let Some(Effect::Start(plan)) = s.press("enter").pop() else { panic!() };
    let step = &plan.steps[0];
    s.update(Update::Clearing(step.key.clone()));
    assert!(s.screen().contains("clearing"));
    let (_, before_sheet) = s.find("scratch");
    assert_eq!(before, before_sheet);
    s.end(step, true);
    let mut world = s.app.world.clone();
    world.worktrees.retain(|w| w.name != "fix-cart-rounding");
    s.update(repo_update(&world, "storefront"));
    s.wait(0.2);
    assert_eq!(s.find("scratch").1, before);
    s.wait(0.5);
    assert_eq!(s.find("scratch").1, before - 1);
    assert!(!s.screen().contains("fix-cart-rounding   storefront"));
}

#[test]
fn an_agent_in_the_way_is_named() {
    let mut s = Stage::usual();
    s.go_to("checkout-redesign");
    s.press("x");
    assert!(s.screen().contains("claude, working in checkout-redesign"), "{}", s.screen());
    assert!(s.screen().contains("4 commits, 4 unsaved files"));
}

#[test]
fn one_program_can_be_stopped_alone() {
    let mut s = Stage::usual();
    s.go_to("checkout-redesign");
    s.press("enter j j");
    assert_eq!(s.under_cursor(), "vite :5173");
    s.press("x");
    assert!(s.screen().contains("Stop vite :5173?"), "{}", s.screen());
    let plan = &s.app.sheet.as_ref().unwrap().plan;
    assert!(matches!(plan.steps[0].what, What::Stop) && plan.steps[0].stops.len() == 1);
    s.press("esc h");
    assert_eq!(s.under_cursor(), "checkout-redesign");
}

#[test]
fn a_program_is_stopped_even_if_its_worktree_has_to_stay() {
    let mut world = Demo::settled(Scene::Usual);
    world.worktrees.iter_mut().find(|w| w.name == "search-facets").unwrap().midway = Some("rebase".into());
    let mut s = Stage::new(world, (100, 40));
    s.go_to("search-facets");
    s.press("space");
    s.go_to("search-facets");
    s.press("tab space x");
    let plan = &s.app.sheet.as_ref().unwrap().plan;
    assert_eq!((plan.steps[0].name.as_str(), plan.stays[0].name.as_str()), ("next :3000", "search-facets"));
}

#[test]
fn the_branch_can_stay() {
    let mut s = Stage::usual();
    s.go_to("scratch");
    s.press("x b");
    assert!(s.screen().contains("the branch claude/scratch stays"), "{}", s.screen());
    let plan = s.carry_out(&[]);
    assert!(matches!(&plan.steps[0].what, What::RemoveWorktree { branch: None, .. }));
}

#[test]
fn the_mouse_selects_opens_presses_and_cancels() {
    let mut s = Stage::usual();
    let (x, y) = s.find("search-facets");
    s.click(x, y);
    assert_eq!(s.under_cursor(), "search-facets");
    assert!(!s.screen().contains("branch     "));
    s.click(x, y);
    assert!(s.screen().contains("codex/search-facets"));
    let (x, y) = s.find("s sweep");
    s.click(x + 3, y);
    assert!(s.app.sheet.is_some());
    s.click(5, 8);
    assert!(s.app.sheet.is_none());
}

#[test]
fn the_other_view_keeps_the_place() {
    let mut s = Stage::usual();
    s.go_to("search-facets");
    s.press("tab");
    assert_eq!((s.app.view, s.under_cursor().as_str()), (View::Running, "next :3000"));
    s.press("tab");
    assert_eq!(s.under_cursor(), "search-facets");
}

#[test]
fn text_that_is_pasted_presses_no_keys() {
    let mut s = Stage::usual();
    s.app.paste("sweep\n");
    assert!(s.app.sheet.is_none());
    s.press("/");
    s.app.paste("scratch\nx");
    assert_eq!(s.app.rows.len(), 1);
}

/// Every size, every state, with names nobody would choose.
#[test]
fn nothing_breaks_at_any_size() {
    let mut world = Demo::settled(Scene::Usual);
    world.worktrees[4].name = "支払い画面のやり直し".into();
    world.worktrees[5].name = "a-branch-name-that-somebody-let-an-agent-choose-and-nobody-ever-looked-at-again".into();
    world.worktrees[6].name = "evil\x1b[31m\nname".into();
    for keys in ["g", "enter", "s", "tab", "tab enter", "?", "/ s", "G enter", "j j x", "G k k k x"] {
        let mut s = Stage::new(world.clone(), (100, 40));
        s.press(keys);
        for cols in (1..=20).chain((58..=130).step_by(3)).chain([200, 300]) {
            for rows in [1, 2, 5, 10, 15, 16, 17, 20, 23, 24, 25, 31, 50] {
                s.app.resize(cols, rows);
                s.draw();
                let screen = s.screen();
                assert!(!screen.contains('\x1b'));
                if cols >= 60 && rows >= 16 && s.app.sheet.is_none() && !s.app.help {
                    assert!(s.app.shown.hits.iter().any(|h| matches!(&h.press, super::app::Press::On(spot) if Some(spot) == s.app.spot.as_ref())), "no cursor at {cols}x{rows} after {keys}\n{screen}");
                }
            }
        }
    }
}

#[test]
fn a_name_is_cut_last() {
    let mut s = Stage::usual();
    for cols in 60..130 {
        s.app.resize(cols, 40);
        s.draw();
        for name in s.names() {
            assert!(s.screen().contains(name), "{name} at {cols}\n{}", s.screen());
        }
    }
}

#[test]
fn small_movements_do_not_reach_the_terminal() {
    let mut s = Stage::usual();
    let mut painter = Painter::new(Depth::True);
    painter.paint(s.app.shown.surface.as_ref().unwrap(), &mut Vec::new()).unwrap();
    let mut units = s.app.world.units.clone();
    for u in &mut units {
        u.memory += u.memory / 200;
        u.cpu += 0.1;
    }
    let machine = s.app.world.machine;
    s.update(Update::Running(units, machine));
    let mut out = Vec::new();
    painter.paint(s.app.shown.surface.as_ref().unwrap(), &mut out).unwrap();
    assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
}

#[test]
fn an_open_row_shows_its_programs_in_reach_of_the_cursor() {
    let mut s = Stage::new(Demo::settled(Scene::Usual), (60, 16));
    s.go_to("checkout-redesign");
    s.press("enter j");
    assert!(matches!(s.app.spot, Some(Spot::Program(..))));
    assert!(s.screen().contains("● claude"), "{}", s.screen());
}

#[test]
fn what_runs_for_seconds_is_not_shown() {
    let mut s = Stage::usual();
    let mut units = s.app.world.units.clone();
    let mut check = units.iter().find(|u| u.label == "tsserver").unwrap().clone();
    let now = s.app.world.now;
    check.root.pid = 99_999;
    check.label = "cargo check".into();
    check.kind = Kind::Build;
    check.started = now - 3;
    check.cwd = units.iter().find(|u| u.kind == Kind::Agent).unwrap().cwd.clone();
    units.push(check.clone());
    s.app.resize(140, 45);
    let machine = s.app.world.machine;
    s.update(Update::Running(units.clone(), machine));
    assert!(!s.screen().contains("cargo check"));
    s.press("tab");
    assert!(!s.screen().contains("cargo check"));
    s.app.tick(s.app.time + 8.0, now + 8);
    s.update(Update::Running(units, machine));
    assert!(s.screen().contains("cargo check"), "{}", s.screen());
}

#[test]
fn a_shell_in_the_way_is_named_and_left_alone() {
    let mut world = Demo::settled(Scene::Usual);
    let cwd = world.worktrees.iter().find(|w| w.name == "invoice-pdf").map(|w| w.path.clone());
    let mut shell = world.units[0].clone();
    shell.root.pid = 99_999;
    shell.kind = Kind::Shell;
    shell.label = "zsh".into();
    shell.cwd = cwd;
    shell.ports.clear();
    world.units.push(shell);
    let mut s = Stage::new(world, (100, 40));
    s.go_to("invoice-pdf");
    s.press("x");
    let screen = s.screen();
    assert!(screen.contains("careful") && screen.contains("shell"), "{screen}");
    assert!(!screen.contains("stops"), "{screen}");
}

#[test]
fn nothing_is_claimed_before_all_repos_are_known() {
    let ready = Demo::settled(Scene::Usual);
    let (repo, all) = (ready.repos[0].clone(), ready.worktrees.clone());
    let mut s = Stage::new(World { looking: true, repos: Vec::new(), worktrees: Vec::new(), ..ready.clone() }, (100, 40));
    assert!(s.screen().contains("Looking around"));
    assert!(s.screen().contains("vite :5199") && !s.screen().contains("pyright"), "{}", s.screen());
    let bare = |w: &Worktree| Worktree { disk: None, ..w.clone() };
    let mine: Vec<_> = all.iter().filter(|w| w.repo == repo.id).map(bare).collect();
    s.update(Update::Repo(repo.clone(), mine.clone()));
    s.update(Update::Looked);
    let before = s.names().join(" ");
    s.update(Update::Disk(mine[1].path.clone(), Disk { total: 9 << 30, builds: Vec::new(), repos: vec![] }));
    assert_eq!(s.names().join(" "), before);
}

#[test]
fn a_program_is_not_named_twice_on_a_row() {
    let mut world = Demo::settled(Scene::Usual);
    let now = world.now;
    for u in world.units.iter_mut().filter(|u| u.ports == [5174]) {
        (u.active, u.started, u.parent) = (now, now - 60, Parent::Somebody);
    }
    let s = Stage::new(world, (140, 45));
    let row = |s: &Stage| s.screen().lines().find(|l| l.contains("fix-cart-rounding")).unwrap().to_string();
    assert!(row(&s).contains("merged, in use"), "{}", s.screen());
    assert_eq!(row(&s).matches("vite").count(), 1);
}

#[test]
fn a_lock_an_agent_left_is_no_pin() {
    let mut world = Demo::settled(Scene::Usual);
    let w = world.worktrees.iter_mut().find(|w| w.name == "invoice-pdf").unwrap();
    w.pinned = Some("claude agent a1b2 (pid 999999)".into());
    let mut s = Stage::new(world, (100, 40));
    s.go_to("invoice-pdf");
    assert!(s.app.keepable().is_some_and(|w| w.pin().is_none()));
    s.press("x");
    assert!(s.screen().contains("Clear invoice-pdf?"), "{}", s.screen());
}

#[test]
fn a_row_dissolves_where_it_was_and_the_list_stands_still() {
    let mut s = Stage::new(Demo::settled(Scene::Usual), (100, 24));
    s.press("j x");
    let Some(Effect::Start(plan)) = s.press("enter").pop() else { panic!("no plan") };
    let others: Vec<String> = s.screen().lines().skip(9).map(str::to_string).collect();
    let step = &plan.steps[0];
    s.update(Update::Clearing(step.key.clone()));
    s.end(step, true);
    s.wait(0.05);
    let now = s.screen();
    assert_eq!(now.matches('▌').count(), 1);
    assert!(now.contains("fix-cart-rounding") && now.contains("upgrade-react-20"), "{now}");
    assert!(now.lines().skip(9).take(10).eq(others.iter().take(10)), "{now}");
    s.wait(2.0);
    assert!(!s.screen().contains("idempotency-keys  "), "{}", s.screen());
}

#[test]
fn the_wheel_and_the_sheet_leave_the_list_where_it_was() {
    let mut s = Stage::new(Demo::settled(Scene::Usual), (80, 20));
    let wheel = |s: &mut Stage, kind| {
        s.app.mouse(MouseEvent { kind, column: 5, row: 9, modifiers: KeyModifiers::NONE });
        s.draw();
    };
    wheel(&mut s, MouseEventKind::ScrollDown);
    let there = s.screen();
    assert!(!there.contains("fix-cart-rounding"));
    let again = repo_update(&s.app.world.clone(), "notes");
    s.update(again);
    assert_eq!(s.screen(), there);
    s.press("s");
    s.press("esc");
    assert_eq!(s.screen(), there);
    for _ in 0..9 {
        wheel(&mut s, MouseEventKind::ScrollDown);
    }
    assert!(s.screen().contains("storybook"));
    for _ in 0..9 {
        wheel(&mut s, MouseEventKind::ScrollUp);
    }
    assert!(s.screen().contains("fix-cart-rounding"));
}
