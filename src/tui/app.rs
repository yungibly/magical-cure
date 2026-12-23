//! State and keys. No I/O: what has to happen outside comes back as [`Effect`]s,
//! and the time is told, so everything can be tested by feeding events.

use super::magic::{Area, Magic};
use super::surface::Surface;
use super::theme::Theme;
use super::view;
use super::words::{self, Fact};
use crate::act::plan::{self, Choices};
use crate::model::{
    Epoch, Group, Item, Key, Kind, Outcome, Plan, Policy, ProcId, Restored, Step, Unit, Update, What, World,
};
use crate::triage;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

/// Something only the outside can do.
#[derive(Debug)]
pub enum Effect {
    Start(Plan),
    Pin(PathBuf, bool),
    Undo,
    Rescan,
    /// Show what is in this worktree and not in `base`, in the user's pager.
    Diff { worktree: PathBuf, base: String },
    Copy(String),
    Suspend,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Left,
    Running,
}

/// What the cursor can be on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    Row(Key),
    /// A program inside an opened row.
    Program(Key, ProcId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Gap,
    Title(Group),
    /// Index into [`App::rows`].
    Row(usize),
    Fact(usize, Fact),
    Program(usize, ProcId),
}

pub struct Sheet {
    pub plan: Plan,
    /// What it was made from, to make it again with other choices.
    keys: Vec<Key>,
    pub choices: Choices,
    pub top: usize,
    /// Where the list was before the sheet took some of its room.
    list_top: usize,
}

pub struct Search {
    pub text: String,
    pub typing: bool,
}

/// Takes the place of the sentence for a while.
pub struct Notice {
    pub text: String,
    since: f64,
    until: f64,
}

/// A plan being carried out.
pub struct Run {
    plan: Plan,
    /// Not reached yet.
    pub waiting: BTreeSet<Key>,
    pub now: Option<Key>,
    outcomes: Vec<Outcome>,
}

/// What a click on some place of the screen does.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    On(Spot),
    Key(KeyCode),
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub press: Press,
}

/// What the last frame looked like, for the mouse and for the row that leaves.
#[derive(Default)]
pub struct Shown {
    pub hits: Vec<Hit>,
    pub list: Option<Area>,
    pub sheet_y: Option<usize>,
    pub surface: Option<Surface>,
}

pub struct App {
    pub world: World,
    pub policy: Policy,
    pub size: (usize, usize),
    /// Have all sizes been there once?
    measured: bool,
    /// Now. The world is told once a minute, so that `3m` stands still.
    date: Epoch,
    pub view: View,
    /// Everything left behind, whatever is searched for.
    pub items: Vec<Item>,
    /// What the list shows now.
    pub rows: Vec<Item>,
    pub lines: Vec<Line>,
    /// First line of the list below its title.
    pub top: usize,
    pub spot: Option<Spot>,
    /// False until the user moves: the cursor stays at the top while rows come in.
    settled: bool,
    pub marks: BTreeSet<Key>,
    opened: BTreeSet<Key>,
    pub sheet: Option<Sheet>,
    pub search: Option<Search>,
    pub help: bool,
    notice: Option<Notice>,
    pub run: Option<Run>,
    /// Said yes to while another one was being carried out.
    queue: VecDeque<Plan>,
    /// What came of the last plan: is there something to bring back, and was
    /// something stopped that does not come back?
    cleared_here: bool,
    stopped_here: bool,
    pub failures: BTreeMap<Key, String>,
    /// Cleared rows that are turning into light.
    leaving: Vec<Key>,
    /// When the last of them began, and when their gaps close. All at once: a
    /// list that jumps at every step cannot be looked at.
    last_start: f64,
    closes: f64,
    /// Cleared, but the world has not been read again yet.
    gone: BTreeSet<Key>,
    held: VecDeque<Update>,
    pub undoable: Option<Vec<String>>,
    looking_again: bool,
    pub magic: Magic,
    /// Seconds since the start.
    pub time: f64,
    pub shown: Shown,
    drawn: Option<Placing>,
    /// Something changed since the last frame.
    pub dirty: bool,
}

/// How long the outcome stays next to the heart.
const NOTICE: f64 = 9.0;
/// Keys pressed right after it came up do not take it away.
const NOTICE_LEAST: f64 = 1.2;
/// Between two rows that turn into light.
const WAVE: f64 = 0.07;
/// What decides where on the screen a row is.
#[derive(Clone, Copy, PartialEq)]
struct Placing {
    view: View,
    top: usize,
    lines: usize,
    size: (usize, usize),
    help: bool,
}

/// How long a gap stays open for the next row to follow.
const PAUSE: f64 = 0.6;
/// After so many seconds, rows are put in order even if some sizes are missing.
const MEASURING: f64 = 10.0;
/// Seconds a program has to run before it is shown.
const BRIEF: Epoch = 10;

impl App {
    pub fn new(world: World, policy: Policy, calm: bool, size: (usize, usize)) -> Self {
        let mut app = App {
            date: world.now,
            measured: false,
            world,
            policy,
            size,
            view: View::Left,
            items: Vec::new(),
            rows: Vec::new(),
            lines: Vec::new(),
            top: 0,
            spot: None,
            settled: false,
            marks: BTreeSet::new(),
            opened: BTreeSet::new(),
            sheet: None,
            search: None,
            help: false,
            notice: None,
            run: None,
            queue: VecDeque::new(),
            cleared_here: false,
            stopped_here: false,
            failures: BTreeMap::new(),
            leaving: Vec::new(),
            last_start: 0.0,
            closes: 0.0,
            gone: BTreeSet::new(),
            held: VecDeque::new(),
            undoable: None,
            looking_again: false,
            magic: Magic::new(calm),
            time: 0.0,
            shown: Shown::default(),
            drawn: None,
            dirty: true,
        };
        app.refresh();
        app
    }

    // ------------------------------------------------------------ for the view

    /// What stands next to the heart: the point of it, and the rest.
    pub fn sentence(&self) -> (String, String) {
        let text = if self.help {
            let name = format!("cure {}", env!("CARGO_PKG_VERSION"));
            return (name, "Clears up what coding agents leave behind.".into());
        } else if let Some(n) = &self.notice {
            n.text.clone()
        } else if self.looking_again {
            "Looking again…".into()
        } else if self.view == View::Running && self.sheet.is_none() {
            words::running_sentence(&self.programs(), &self.world)
        } else {
            triage::sentence(&self.world, &self.still_here())
        };
        in_two(&text)
    }

    /// What was cleared no longer counts, even while its light is still there.
    fn still_here(&self) -> Vec<Item> {
        self.items.iter().filter(|i| !self.is_leaving(&i.key)).cloned().collect()
    }

    pub fn is_open(&self, key: &Key) -> bool {
        self.opened.contains(key)
    }

    pub fn is_leaving(&self, key: &Key) -> bool {
        self.leaving.contains(key)
    }

    /// Is it in the plan that is being asked about?
    pub fn is_asked(&self, key: &Key) -> bool {
        self.sheet.as_ref().is_some_and(|s| {
            s.plan.steps.iter().any(|step| {
                is_about(&step.key, key) || matches!(key, Key::Unit(id) if step.stops.iter().any(|s| s.root == *id))
            })
        })
    }

    /// Has it got the sign of being cleared? A mark on what a question is not
    /// about says nothing while it is open.
    pub fn is_chosen(&self, key: &Key) -> bool {
        self.is_asked(key) || self.is_under_way(key) || self.sheet.is_none() && self.marks.contains(key)
    }

    /// Is it waiting for its turn?
    fn is_under_way(&self, key: &Key) -> bool {
        let queued = || self.queue.iter().flat_map(|p| &p.steps).map(|s| &s.key);
        let run = || self.run.iter().flat_map(|r| r.waiting.iter().chain(&r.now));
        run().chain(queued()).any(|k| is_about(k, key))
    }

    /// Why it could not be cleared.
    pub fn failure(&self, key: &Key) -> Option<&String> {
        self.failures.iter().find(|(k, _)| is_about(k, key)).map(|(_, why)| why)
    }

    pub fn is_on(&self, key: &Key) -> bool {
        matches!(&self.spot, Some(Spot::Row(k)) if k == key)
    }

    /// The thing under the cursor.
    pub fn current(&self) -> Option<Item> {
        match self.spot.as_ref()? {
            Spot::Row(key) => self.item(key),
            Spot::Program(_, id) => self.item(&Key::Unit(*id)),
        }
    }

    /// How many things `s` would clear.
    pub fn sweepable(&self) -> usize {
        self.swept().len()
    }

    fn swept(&self) -> Vec<Key> {
        self.rows.iter().filter(|i| i.group == Group::CanGo && !self.is_leaving(&i.key) && !self.is_under_way(&i.key)).map(|i| i.key.clone()).collect()
    }

    /// The checkout the cursor is in or on.
    fn checkout(&self) -> Option<PathBuf> {
        match self.spot.as_ref()? {
            Spot::Row(Key::Worktree(p) | Key::Builds(p)) | Spot::Program(Key::Worktree(p), _) => Some(p.clone()),
            Spot::Row(Key::Unit(id)) => {
                let unit = self.world.unit(*id)?;
                self.world.home_of(unit).map(|w| w.path.clone())
            }
            _ => None,
        }
    }

    /// Does the worktree under the cursor hold anything that is not in the base branch?
    pub fn has_diff(&self) -> bool {
        let tree = self.checkout().and_then(|p| self.world.worktree(&p).cloned());
        tree.is_some_and(|w| w.exists && !(w.commits.is_empty() && w.changes.is_empty()))
    }

    /// None: cannot be pinned. Some(true): is pinned.
    pub fn pinned(&self) -> Option<bool> {
        let Some(Spot::Row(Key::Worktree(p))) = &self.spot else { return None };
        self.world.worktree(p).filter(|w| !w.is_main && w.exists).map(|w| w.pin().is_some())
    }

    pub fn has_builds(&self) -> bool {
        matches!(&self.spot, Some(Spot::Row(Key::Worktree(_))))
            && self
                .checkout()
                .and_then(|p| self.world.worktree(&p).and_then(|w| w.disk.as_ref()).map(|d| !d.builds.is_empty()))
                .unwrap_or(false)
    }

    /// Does clearing it do no more than stop what runs in it?
    pub fn only_stops(&self, key: &Key) -> bool {
        match key {
            Key::Unit(_) => true,
            Key::Worktree(p) => self.world.worktree(p).is_some_and(|w| {
                w.is_main && w.disk.as_ref().is_some_and(|d| d.builds.is_empty())
            }),
            _ => false,
        }
    }

    /// When the screen needs to be drawn again although nothing happens, in
    /// seconds from now.
    pub fn next_frame(&self) -> Option<f64> {
        if self.magic.is_moving(self.time) {
            return Some(0.03);
        }
        let closes = (!self.leaving.is_empty()).then_some(self.closes);
        let next = self.notice.as_ref().map(|n| n.until).into_iter().chain(closes).reduce(f64::min);
        next.map(|t| (t - self.time).max(0.0))
    }

    /// Something is going on, so updates will come soon.
    pub fn is_busy(&self) -> bool {
        self.run.is_some() || self.world.looking || self.looking_again
    }

    // -------------------------------------------------------------- time, size

    /// Tell the time: seconds since the start, and the date.
    pub fn tick(&mut self, time: f64, date: Epoch) {
        let moving = self.magic.is_moving(self.time);
        let is_clearing = self.run.as_ref().is_some_and(|r| r.now.is_some());
        let twinkles = is_clearing && self.magic.mark(self.time) != self.magic.mark(time);
        self.time = time;
        if moving || twinkles {
            self.dirty = true;
        }
        if self.notice.as_ref().is_some_and(|n| time >= n.until) {
            self.notice = None;
            self.dirty = true;
        }
        // The list tells time in minutes.
        self.date = date;
        if date - self.world.now >= 60 || date < self.world.now {
            self.world.now = date;
            self.refresh();
        }
        if !self.leaving.is_empty() && time >= self.closes {
            self.gone.extend(std::mem::take(&mut self.leaving));
            for u in std::mem::take(&mut self.held) {
                self.update(u);
            }
            // What was searched for has been cleared.
            if !self.is_typing() && self.rows.iter().all(|r| self.gone.contains(&r.key)) {
                self.search = None;
            }
            self.refresh();
        }
    }

    pub fn draw(&mut self, theme: &Theme) {
        let list = Placing { view: self.view, top: self.top, lines: self.lines.len(), size: self.size, help: self.help };
        // Rows that dissolve do so at a place on the screen, not in the list.
        if self.drawn.replace(list).is_some_and(|before| before != list) {
            self.magic.forget_rows();
        }
        self.dirty = false;
        self.shown = view::draw(self, theme);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.size = (cols, rows);
        self.refresh();
    }

    // ----------------------------------------------------------------- updates

    pub fn update(&mut self, update: Update) {
        self.dirty = true;
        match update {
            Update::Clearing(key) => {
                if let Some(run) = &mut self.run {
                    run.waiting.remove(&key);
                    run.now = Some(key);
                }
            }
            Update::Cleared(outcome) => self.cleared(outcome),
            Update::Done => self.done(),
            Update::Undone(result) => self.undone(result),
            // A row that is turning into light must not be pulled away early.
            u if !self.leaving.is_empty() => self.held.push_back(u),
            Update::Running(units, machine) => {
                let units = units.into_iter().map(|u| self.steady(u)).collect();
                self.world.apply(&Update::Running(units, machine));
                self.refresh();
            }
            u => {
                if matches!(u, Update::Looked) {
                    self.looking_again = false;
                    self.gone.clear();
                }
                self.world.apply(&u);
                self.refresh();
            }
        }
    }

    /// Memory always moves a little. A number that flickers says nothing, so it
    /// only changes when it matters.
    fn steady(&self, mut unit: Unit) -> Unit {
        if let Some(old) = self.world.unit(unit.root) {
            if old.memory.abs_diff(unit.memory) < old.memory / 25 && old.members.len() == unit.members.len() {
                unit.memory = old.memory;
            }
        }
        unit
    }

    fn cleared(&mut self, outcome: Outcome) {
        let key = outcome.key.clone();
        self.marks.remove(&key);
        match &outcome.result {
            Ok(_) => {
                self.failures.remove(&key);
                if self.run.as_ref().is_none_or(|r| r.removes(&key)) {
                    self.opened.remove(&key);
                    self.dissolve(&key);
                    self.leaving.push(key);
                }
            }
            Err(why) => {
                self.failures.insert(key, why.clone());
            }
        }
        if let Some(run) = &mut self.run {
            run.now = None;
            run.outcomes.push(outcome);
        }
        self.refresh();
    }

    /// Hand the row, as it is on screen, to the magic.
    fn dissolve(&mut self, key: &Key) {
        self.closes = self.closes.max(self.time);
        let spot = Press::On(Spot::Row(key.clone()));
        let Some(hit) = self.shown.hits.iter().find(|h| h.press == spot) else { return };
        let Some(s) = &self.shown.surface else { return };
        // Without the bar of the cursor, which goes on to another row.
        let cells = (hit.x + 1..hit.x + hit.w).filter_map(|x| s.get(x, hit.y).copied()).collect();
        // What ends at the same moment goes one after the other.
        let start = self.time.max(self.last_start + WAVE);
        let gone = self.magic.dissolve(cells, hit.x + 1, hit.y, start);
        if gone > start {
            self.last_start = start;
            // Wait a little for the next one if there is one.
            let more = self.run.as_ref().is_some_and(|r| !r.waiting.is_empty());
            self.closes = gone + if more { PAUSE } else { 0.0 };
        }
    }

    fn done(&mut self) {
        let Some(run) = self.run.take() else { return };
        let good = run.outcomes.iter().filter(|o| o.result.is_ok()).count();
        let failed = run.outcomes.len() - good;
        if failed == 0 && good >= 3 {
            if let Some(area) = self.shown.list {
                self.magic.finish(area, self.time);
            }
        }
        self.cleared_here = run.outcomes.iter().any(|o| o.result.as_ref().is_ok_and(|f| f.undoable));
        self.stopped_here = run.plan.steps.iter().any(|s| !s.stops.is_empty());
        let hint = if self.cleared_here { " u undoes it." } else { "" };
        let text = words::result(&run.plan, &run.outcomes) + hint;
        self.say(text, if failed > 0 { f64::INFINITY } else { NOTICE });
        self.refresh();
    }

    fn undone(&mut self, result: Result<Restored, String>) {
        // What came back may be what was just cleared.
        self.gone.clear();
        self.cleared_here = false;
        match result {
            Ok(r) => {
                let long = if r.problems.is_empty() { NOTICE } else { f64::INFINITY };
                let but = if self.stopped_here && r.problems.is_empty() { " What was running stays off." } else { "" };
                self.say(words::back_again(&r) + but, long);
            }
            Err(why) => self.say(format!("Nothing came back: {}.", why.trim_end_matches('.')), f64::INFINITY),
        }
        self.refresh();
    }

    /// `u` always works. The line of keys only has it when it is about something
    /// that has just happened.
    pub fn can_undo(&self) -> bool {
        self.cleared_here && self.run.is_none() && self.undoable.as_ref().is_some_and(|u| !u.is_empty())
    }

    pub fn say(&mut self, text: impl Into<String>, seconds: f64) {
        self.notice = Some(Notice { text: text.into(), since: self.time, until: self.time + seconds });
        self.dirty = true;
    }

    // -------------------------------------------------------------------- list

    /// Work out everything that follows from the world and the state.
    fn refresh(&mut self) {
        self.dirty = true;
        let before: Vec<Spot> = self.stops().map(|(_, s)| s).collect();
        let line = |app: &App| app.spot.as_ref().and_then(|s| app.line_of(s));
        let height_on_screen = line(self).map(|n| n as isize - self.top as isize);
        let old = self.spot.clone();
        self.items = self.items_to_show();
        if !self.world.looking {
            let world = &self.world;
            let items = &self.items;
            let exists = |k: &Key| items.iter().any(|i| &i.key == k) || matches!(k, Key::Unit(id) if world.unit(*id).is_some());
            self.marks.retain(|k| exists(k));
            self.opened.retain(|k| exists(k));
            self.failures.retain(|k, _| exists(k) || matches!(k, Key::Builds(path) if world.worktree(path).is_some()));
        }
        if !self.world.looking {
            self.magic.set_level(triage::wellness(&self.still_here()), self.time);
        }
        self.rows = match self.view {
            View::Left => self.items.clone(),
            View::Running => self.programs(),
        };
        if let Some(search) = &self.search {
            let words: Vec<String> = search.text.to_lowercase().split_whitespace().map(str::to_string).collect();
            let rows = std::mem::take(&mut self.rows);
            self.rows = rows.into_iter().filter(|i| self.matches(i, &words)).collect();
        }
        self.lay_out();
        self.find_spot(&before);
        // Rows that come and go above the cursor do not move it.
        let same = self.settled && self.spot == old;
        if let (Some(line), Some(from_top), true) = (line(self), height_on_screen, same) {
            self.top = line.saturating_add_signed(-from_top);
        }
        self.keep_in_sight();
    }

    /// What triage says, without what is not to be seen yet or any more.
    fn items_to_show(&mut self) -> Vec<Item> {
        let mut items = triage::items(&self.world, &self.policy);
        // Once the world agrees that it is gone, it may come back as something new.
        self.gone.retain(|k| items.iter().any(|i| &i.key == k));
        // The repo of a program that seems to be on its own may not be here yet.
        let is_early = |k: &Key| {
            self.world.looking && matches!(k, Key::Unit(id) if self.world.unit(*id).is_some_and(|u| !u.cwd_gone))
        };
        items.retain(|i| !self.gone.contains(&i.key) && !self.is_brief(&i.key) && !is_early(&i.key));
        for item in &mut items {
            item.running.retain(|id| !self.is_brief(&Key::Unit(*id)));
        }
        // Triage puts what weighs most first. While the sizes come in, that would
        // be a new order with each of them.
        let missing = || self.world.worktrees.iter().any(|w| w.exists && w.disk.is_none());
        self.measured |= self.time > MEASURING || !self.world.looking && !missing();
        if !self.measured {
            items.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.name.cmp(&b.name)));
        }
        items
    }

    fn programs(&self) -> Vec<Item> {
        let rows = triage::running(&self.world, &self.items).into_iter().map(words::program);
        rows.filter(|i| !self.gone.contains(&i.key) && !self.is_brief(&i.key)).collect()
    }

    /// Has it only just been started? Agents run a check here and a build there;
    /// showing each for the seconds it takes would make the rows flicker. Its
    /// memory counts all the same.
    fn is_brief(&self, key: &Key) -> bool {
        let Key::Unit(id) = key else { return false };
        self.world.unit(*id).is_some_and(|u| {
            u.kind != Kind::Agent && u.ports.is_empty() && self.date - u.started < BRIEF
        })
    }

    fn matches(&self, item: &Item, words: &[String]) -> bool {
        // Agents put their own name before the branch. Who looks for one wants to
        // see where it runs, not all it ever made.
        let with_prefix = words.iter().any(|w| w.contains('/'));
        let plain = |b: &str| if with_prefix { b.into() } else { b.rsplit('/').next().unwrap_or(b).to_string() };
        let mut text = format!("{} {}", item.name, item.repo.as_deref().unwrap_or(""));
        match &item.key {
            Key::Worktree(p) => {
                if let Some(b) = self.world.worktree(p).and_then(|w| w.branch.as_ref()) {
                    text += &format!(" {}", plain(b));
                }
            }
            Key::Branches(id) => {
                for b in self.world.repo(id).iter().flat_map(|r| &r.branches) {
                    text += &format!(" {}", plain(&b.name));
                }
            }
            _ => {}
        }
        for u in item.running.iter().filter_map(|id| self.world.unit(*id)) {
            text += &format!(" {}", u.label);
            for p in &u.ports {
                text += &format!(" :{p}");
            }
        }
        let text = text.to_lowercase();
        words.iter().all(|w| text.contains(w))
    }

    fn lay_out(&mut self) {
        let height = view::list_height(self);
        let mut lines = Vec::new();
        let mut group = None;
        for (i, row) in self.rows.iter().enumerate() {
            if group != Some(row.group) {
                if group.is_some() {
                    lines.push(Line::Gap);
                }
                lines.push(Line::Title(row.group));
                group = Some(row.group);
            }
            lines.push(Line::Row(i));
            if self.opened.contains(&row.key) && !self.is_leaving(&row.key) {
                let programs: Vec<ProcId> = match row.key {
                    Key::Worktree(_) => row.running.clone(),
                    _ => Vec::new(),
                };
                // Everything about one row fits on the screen together with it.
                let room = height.saturating_sub(3 + programs.len()).max(2);
                lines.extend(words::facts(&self.world, row, room).into_iter().map(|f| Line::Fact(i, f)));
                lines.extend(programs.into_iter().map(|p| Line::Program(i, p)));
                let last = self.rows.get(i + 1).is_none_or(|n| n.group != row.group);
                if !last {
                    lines.push(Line::Gap);
                }
            }
        }
        self.lines = lines;
    }

    fn spot_at(&self, line: usize) -> Option<Spot> {
        match self.lines.get(line)? {
            Line::Row(i) => Some(Spot::Row(self.rows.get(*i)?.key.clone())),
            Line::Program(i, id) => Some(Spot::Program(self.rows.get(*i)?.key.clone(), *id)),
            _ => None,
        }
    }

    /// Lines the cursor can be on.
    fn stops(&self) -> impl DoubleEndedIterator<Item = (usize, Spot)> + '_ {
        (0..self.lines.len()).filter_map(|n| self.spot_at(n).map(|s| (n, s)))
    }

    fn line_of(&self, spot: &Spot) -> Option<usize> {
        self.stops().find(|(_, s)| s == spot).map(|(n, _)| n)
    }

    /// Keep the cursor on what it was on, or go to what is nearest.
    fn find_spot(&mut self, before: &[Spot]) {
        let first = self.stops().next().map(|(_, s)| s);
        let Some(old) = self.spot.clone().filter(|_| self.settled) else {
            self.spot = first;
            return;
        };
        let here = |s: &Spot| self.line_of(s).is_some() && !matches!(s, Spot::Row(k) if self.is_leaving(k));
        if here(&old) {
            return;
        }
        if let Spot::Program(key, _) = &old {
            let row = Spot::Row(key.clone());
            if here(&row) {
                self.spot = Some(row);
                return;
            }
        }
        let at = before.iter().position(|s| s == &old).unwrap_or(0);
        let (above, below) = before.split_at(at.min(before.len()));
        let near = below.iter().find(|s| here(s)).or_else(|| above.iter().rev().find(|s| here(s)));
        self.spot = near.cloned().or(first);
    }

    /// The line that has to be in sight: that of the cursor. While a question is
    /// open, that of something it is about.
    fn anchor(&self) -> usize {
        let at = self.spot.as_ref().and_then(|s| self.line_of(s)).unwrap_or(0);
        let on = |line: &Line| matches!(line, Line::Row(i) if self.is_asked(&self.rows[*i].key));
        if self.sheet.is_none() || self.lines.get(at).is_some_and(on) {
            return at;
        }
        let above = self.lines.iter().take(at).rposition(on);
        above.or_else(|| self.lines.iter().position(on)).unwrap_or(at)
    }

    /// The lines from the first to the last thing that is asked about. None if one
    /// of them has no row here.
    pub fn asked_about(&self) -> Option<std::ops::Range<usize>> {
        let plan = &self.sheet.as_ref()?.plan;
        // The lines may still be those of before, when there were more rows.
        let is_on = |l: &Line, key: &Key| matches!(l, Line::Row(i) if self.rows.get(*i).is_some_and(|r| is_about(key, &r.key)));
        let line = |s: &Step| self.lines.iter().position(|l| is_on(l, &s.key));
        let lines: Vec<usize> = plan.steps.iter().map(line).collect::<Option<_>>()?;
        Some(*lines.iter().min()?..lines.iter().max()? + 1)
    }

    /// The lines `[top, top + height - 1)` are shown below the title line.
    fn scroll_to_spot(&mut self) {
        let height = view::list_height(self).saturating_sub(1).max(1);
        let line = self.anchor();
        // An opened row brings what belongs to it.
        let mut end = line;
        if let Some(Line::Row(i)) = self.lines.get(line) {
            while matches!(self.lines.get(end + 1), Some(Line::Fact(j, _) | Line::Program(j, _)) if j == i) {
                end += 1;
            }
        }
        let room = usize::from(height > 6);
        if end + room >= self.top + height {
            self.top = (end + room + 1).saturating_sub(height);
        }
        if line < self.top + room {
            self.top = line.saturating_sub(room);
        }
        self.clamp_top(height);
    }

    /// The same, but moves as little as possible.
    fn keep_in_sight(&mut self) {
        let height = view::list_height(self).saturating_sub(1).max(1);
        let line = self.anchor();
        self.top = self.top.clamp((line + 1).saturating_sub(height), line);
        if let Some(lines) = self.asked_about().filter(|l| l.len() <= height) {
            self.top = self.top.clamp(lines.end.saturating_sub(height), lines.start);
        }
        self.clamp_top(height);
    }

    fn clamp_top(&mut self, height: usize) {
        self.top = self.top.min(self.lines.len().saturating_sub(height));
        // The title of the topmost group is in the line above.
        match self.lines.get(self.top) {
            Some(Line::Title(_)) => self.top += 1,
            Some(Line::Gap) if matches!(self.lines.get(self.top + 1), Some(Line::Title(_))) => self.top += 2,
            _ => {}
        }
    }

    fn step(&mut self, by: isize) {
        self.settled = true;
        let stops: Vec<(usize, Spot)> = self.stops().filter(|(_, s)| !matches!(s, Spot::Row(k) if self.is_leaving(k))).collect();
        let at = stops.iter().position(|(_, s)| Some(s) == self.spot.as_ref()).unwrap_or(0);
        let to = at.saturating_add_signed(by).min(stops.len().saturating_sub(1));
        self.spot = stops.get(to).map(|(_, s)| s.clone());
        self.scroll_to_spot();
    }

    // -------------------------------------------------------------------- keys

    pub fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        self.dirty = true;
        if self.notice.as_ref().is_some_and(|n| self.time - n.since > NOTICE_LEAST) {
            self.notice = None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => return vec![Effect::Quit],
                KeyCode::Char('z') => return vec![Effect::Suspend],
                KeyCode::Char('u') if self.is_typing() => self.search_for(String::new()),
                _ => {}
            }
            return Vec::new();
        }
        if self.help {
            self.help = matches!(key.code, KeyCode::Up | KeyCode::Down);
            return Vec::new();
        }
        if self.sheet.is_some() {
            return self.sheet_key(key.code);
        }
        if self.is_typing() {
            self.search_key(key.code);
            return Vec::new();
        }
        self.list_key(key.code)
    }

    fn is_typing(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.typing) && self.sheet.is_none()
    }

    fn list_key(&mut self, code: KeyCode) -> Vec<Effect> {
        let page = view::list_height(self).saturating_sub(2).max(1) as isize;
        match code {
            KeyCode::Char('q') => return vec![Effect::Quit],
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::PageUp => self.step(-page),
            KeyCode::PageDown => self.step(page),
            KeyCode::Home | KeyCode::Char('g') => self.step(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => self.step(isize::MAX / 2),
            KeyCode::Enter => self.toggle(),
            KeyCode::Right | KeyCode::Char('l') => self.open(),
            KeyCode::Left | KeyCode::Char('h') => self.close(),
            KeyCode::Char(' ') => self.mark(),
            KeyCode::Char('x') | KeyCode::Delete => self.ask_clear(),
            KeyCode::Char('s') => self.ask_sweep(),
            KeyCode::Char('t') => self.ask_trim(),
            KeyCode::Char('p') => return self.pin(),
            KeyCode::Char('d') => return self.diff(),
            KeyCode::Char('y') => return self.copy(),
            KeyCode::Char('u') => return self.undo(),
            KeyCode::Char('r') => {
                self.looking_again = true;
                return vec![Effect::Rescan];
            }
            KeyCode::Char('/') => {
                let text = self.search.take().map(|s| s.text).unwrap_or_default();
                self.search = Some(Search { text, typing: true });
                self.refresh();
            }
            KeyCode::Tab | KeyCode::BackTab => self.switch(),
            KeyCode::Char('?') => self.help = true,
            KeyCode::Esc => self.step_back(),
            _ => {}
        }
        Vec::new()
    }

    fn step_back(&mut self) {
        if self.search.take().is_none() && !self.close_open() {
            self.marks.clear();
        }
        self.refresh();
    }

    /// Close the row the cursor is in, or else all of them.
    fn close_open(&mut self) -> bool {
        if self.opened.is_empty() {
            return false;
        }
        match self.spot.clone() {
            Some(Spot::Row(k) | Spot::Program(k, _)) if self.opened.remove(&k) => self.spot = Some(Spot::Row(k)),
            _ => self.opened.clear(),
        }
        true
    }

    fn switch(&mut self) {
        self.view = if self.view == View::Left { View::Running } else { View::Left };
        // To the same thing if it is there too, else to the top.
        let there = match (&self.spot, self.view) {
            (Some(Spot::Program(_, id)), View::Running) => Some(Key::Unit(*id)),
            (Some(Spot::Row(k)), View::Running) => {
                self.item(k).and_then(|i| i.running.first().copied()).map(Key::Unit)
            }
            (Some(Spot::Row(Key::Unit(id))), View::Left) => {
                let home = self.world.unit(*id).and_then(|u| self.world.home_of(u));
                Some(home.map_or(Key::Unit(*id), |w| Key::Worktree(w.path.clone())))
            }
            _ => None,
        };
        self.spot = there.map(Spot::Row);
        self.top = 0;
        self.settled = self.spot.is_some();
        self.refresh();
    }

    fn toggle(&mut self) {
        match &self.spot {
            Some(Spot::Row(k)) if self.opened.contains(k) => self.close(),
            _ => self.open(),
        }
    }

    fn open(&mut self) {
        if let Some(Spot::Row(k)) = self.spot.clone() {
            self.settled = true;
            self.opened.insert(k);
            self.refresh();
            self.scroll_to_spot();
        }
    }

    fn close(&mut self) {
        if let Some(Spot::Row(k) | Spot::Program(k, _)) = self.spot.clone() {
            self.opened.remove(&k);
            self.spot = Some(Spot::Row(k));
            self.refresh();
        }
    }

    fn item(&self, key: &Key) -> Option<Item> {
        if let Some(i) = self.rows.iter().chain(&self.items).find(|i| &i.key == key) {
            return Some(i.clone());
        }
        match key {
            Key::Unit(id) => self.world.unit(*id).map(|u| triage::item_of(&self.world, u)),
            _ => None,
        }
    }

    fn mark(&mut self) {
        let Some(item) = self.current() else { return };
        if self.is_kept(&item) {
            return;
        }
        if !self.marks.remove(&item.key) {
            self.marks.insert(item.key);
        }
        self.step(1);
    }

    /// Pinned: says so and returns true.
    fn is_kept(&mut self, item: &Item) -> bool {
        let Key::Worktree(p) = &item.key else { return false };
        let kept = self.world.worktree(p).is_some_and(|w| w.pin().is_some());
        if kept {
            self.say(format!("{} is kept. p changes that.", item.name), NOTICE);
        }
        kept
    }

    // ----------------------------------------------------------------- actions

    fn ask_clear(&mut self) {
        let keys: Vec<Key> = if self.marks.is_empty() {
            let Some(item) = self.current() else { return };
            if self.is_kept(&item) {
                return;
            }
            vec![item.key]
        } else {
            self.marks.iter().cloned().collect()
        };
        self.ask(keys);
    }

    fn ask_sweep(&mut self) {
        // The question belongs next to what it is about.
        if self.view == View::Running {
            self.switch();
        }
        let keys = self.swept();
        if keys.is_empty() {
            self.say(if self.run.is_some() { "All of it is on its way out." } else { "Nothing can go right now." }, NOTICE);
        } else {
            self.ask(keys);
        }
    }

    fn ask(&mut self, mut keys: Vec<Key>) {
        keys.retain(|k| !self.is_under_way(k) && !self.is_leaving(k));
        if keys.is_empty() {
            self.say("It is on its way out.", NOTICE);
            return;
        }
        let plan = self.plan(&keys, Choices::default());
        if plan.steps.is_empty() {
            self.say_stays(&plan);
            return;
        }
        self.open_sheet(plan, keys);
    }

    fn open_sheet(&mut self, plan: Plan, keys: Vec<Key>) {
        self.sheet = Some(Sheet { plan, keys, choices: Choices::default(), top: 0, list_top: self.top });
        self.refresh();
        self.scroll_to_spot();
        self.keep_in_sight();
    }

    fn close_sheet(&mut self) -> Plan {
        let Some(sheet) = self.sheet.take() else { return Plan::default() };
        self.refresh();
        self.top = sheet.list_top;
        self.keep_in_sight();
        sheet.plan
    }

    /// Nothing of a plan can be done; this is why.
    fn say_stays(&mut self, plan: &Plan) {
        let text = match plan.stays.first() {
            Some(s) => format!("{} stays: {}.", s.name, s.why.trim_end_matches('.')),
            None => "There is nothing here to clear.".into(),
        };
        self.say(text, NOTICE);
    }

    fn plan(&self, keys: &[Key], choices: Choices) -> Plan {
        // In the order of the list, whatever they were marked in.
        let mut items: Vec<Item> = keys.iter().filter_map(|k| self.item(k)).collect();
        items.sort_by_key(|i| self.rows.iter().position(|r| r.key == i.key).unwrap_or(usize::MAX));
        // A program goes together with the worktree it runs in.
        let stopped: BTreeSet<ProcId> =
            items.iter().filter(|i| matches!(i.key, Key::Worktree(_))).flat_map(|i| i.running.clone()).collect();
        items.retain(|i| !matches!(i.key, Key::Unit(id) if stopped.contains(&id)));
        plan::clear(&self.world, &items.iter().collect::<Vec<_>>(), choices)
    }

    fn ask_trim(&mut self) {
        let Some(path) = self.checkout().filter(|p| !self.is_under_way(&Key::Worktree(p.clone()))) else { return };
        let plan = plan::trim(&self.world, &path);
        if let Some(s) = plan.stays.first() {
            self.say(format!("{} stays as it is: {}.", s.name, s.why), NOTICE);
        }
        if plan.steps.is_empty() {
            return;
        }
        self.open_sheet(plan, Vec::new());
    }

    /// The next plan to carry out, if none is under way. One at a time, so that
    /// `u` is about the last one.
    pub fn next_plan(&mut self) -> Option<Effect> {
        if self.run.is_some() {
            return None;
        }
        let plan = self.queue.pop_front()?;
        let waiting = plan.steps.iter().map(|s| s.key.clone()).collect();
        self.run = Some(Run { plan: plan.clone(), waiting, now: None, outcomes: Vec::new() });
        self.dirty = true;
        Some(Effect::Start(plan))
    }

    fn sheet_key(&mut self, code: KeyCode) -> Vec<Effect> {
        let Some(sheet) = &mut self.sheet else { return Vec::new() };
        match code {
            KeyCode::Enter => {
                let plan = self.close_sheet();
                let waiting: BTreeSet<Key> = plan.steps.iter().map(|s| s.key.clone()).collect();
                self.failures.retain(|k, _| !waiting.contains(k));
                self.marks.retain(|k| !waiting.contains(k));
                self.opened.retain(|k| !waiting.contains(k));
                self.queue.push_back(plan);
                self.settled = true;
                self.refresh();
                return self.next_plan().into_iter().collect();
            }
            KeyCode::Char('b') if sheet.has_branches() => {
                let choices = Choices { branches: !sheet.choices.branches };
                let keys = sheet.keys.clone();
                let plan = self.plan(&keys, choices);
                if let Some(sheet) = &mut self.sheet {
                    sheet.plan = plan;
                    sheet.choices = choices;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => sheet.top += 1,
            KeyCode::Up | KeyCode::Char('k') => sheet.top = sheet.top.saturating_sub(1),
            KeyCode::PageDown => sheet.top += 5,
            KeyCode::PageUp => sheet.top = sheet.top.saturating_sub(5),
            KeyCode::Esc | KeyCode::Char('q' | 'n') | KeyCode::Left => {
                self.close_sheet();
            }
            _ => {}
        }
        let last = view::sheet_slack(self);
        if let Some(sheet) = &mut self.sheet {
            sheet.top = sheet.top.min(last);
        }
        Vec::new()
    }

    fn pin(&mut self) -> Vec<Effect> {
        let (Some(pinned), Some(path)) = (self.pinned(), self.checkout()) else {
            self.say("Only worktrees can be kept.", NOTICE);
            return Vec::new();
        };
        if let Some(item) = self.current() {
            self.marks.remove(&item.key);
            // It goes to another group, so say that it was meant to.
            self.say(format!("{} is {}.", item.name, if pinned { "no longer kept" } else { "kept" }), NOTICE);
        }
        vec![Effect::Pin(path, !pinned)]
    }

    fn diff(&mut self) -> Vec<Effect> {
        let tree = self.checkout().and_then(|p| self.world.worktree(&p).cloned());
        let Some(w) = tree.filter(|w| w.exists) else {
            self.say("There is no worktree here to look into.", NOTICE);
            return Vec::new();
        };
        let base = self.world.repo(&w.repo).map(|r| r.base.clone()).unwrap_or_default();
        if !self.has_diff() {
            let than = if base.is_empty() { "The last commit".into() } else { base };
            self.say(format!("No diff. {than} has all of its changes already."), NOTICE);
            return Vec::new();
        }
        vec![Effect::Diff { worktree: w.path, base }]
    }

    fn copy(&mut self) -> Vec<Effect> {
        let path = self.checkout().or_else(|| match self.spot.as_ref()? {
            Spot::Row(Key::Branches(id)) => self.world.repo(id).map(|r| r.main.clone()),
            Spot::Row(Key::Unit(id)) | Spot::Program(_, id) => self.world.unit(*id)?.cwd.clone(),
            _ => None,
        });
        let Some(path) = path else { return Vec::new() };
        self.say("Path copied.", 3.0);
        vec![Effect::Copy(path.display().to_string())]
    }

    fn undo(&mut self) -> Vec<Effect> {
        if self.run.is_some() {
            self.say("Still clearing. One moment.", NOTICE);
            return Vec::new();
        }
        match self.undoable.as_deref() {
            None | Some([]) => {
                self.say("Nothing to undo.", NOTICE);
                Vec::new()
            }
            Some(names) => {
                let text = match names {
                    [one] => format!("Bringing back {one}…"),
                    many => format!("Bringing back {} things…", many.len()),
                };
                self.say(text, 60.0);
                vec![Effect::Undo]
            }
        }
    }

    // ------------------------------------------------------------------ search

    fn search_key(&mut self, code: KeyCode) {
        let text = self.search.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        match code {
            KeyCode::Esc => {
                self.search = None;
                self.refresh();
            }
            KeyCode::Enter => {
                if let Some(s) = &mut self.search {
                    s.typing = false;
                }
                if text.is_empty() {
                    self.search = None;
                }
                self.refresh();
            }
            KeyCode::Backspace if text.is_empty() => {
                self.search = None;
                self.refresh();
            }
            KeyCode::Backspace => {
                let mut text = text;
                text.pop();
                self.search_for(text);
            }
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::Tab => self.switch(),
            KeyCode::Char(c) => self.search_for(format!("{text}{c}")),
            _ => {}
        }
    }

    /// Pasted text is only text: in the list it must not press keys.
    pub fn paste(&mut self, text: &str) {
        if self.is_typing() {
            let old = self.search.as_ref().map(|s| s.text.clone()).unwrap_or_default();
            let line = text.lines().next().unwrap_or("");
            self.search_for(old + line);
        }
    }

    fn search_for(&mut self, text: String) {
        if let Some(s) = &mut self.search {
            s.text = text;
        }
        self.top = 0;
        self.refresh();
    }

    // ------------------------------------------------------------------- mouse

    pub fn mouse(&mut self, m: MouseEvent) -> Vec<Effect> {
        let (x, y) = (m.column as usize, m.row as usize);
        match m.kind {
            MouseEventKind::ScrollDown => self.wheel(3),
            MouseEventKind::ScrollUp => self.wheel(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self.shown.hits.iter().find(|h| h.y == y && (h.x..h.x + h.w).contains(&x));
                match hit.map(|h| h.press.clone()) {
                    Some(Press::Key(code)) => return self.key(KeyEvent::new(code, KeyModifiers::NONE)),
                    _ if self.help => return self.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                    _ if self.sheet.is_some() => {
                        if self.shown.sheet_y.is_some_and(|top| y < top) {
                            return self.sheet_key(KeyCode::Esc);
                        }
                    }
                    Some(Press::On(spot)) => {
                        self.dirty = true;
                        self.settled = true;
                        if self.spot.as_ref() == Some(&spot) {
                            self.toggle();
                        } else {
                            self.spot = Some(spot);
                            self.scroll_to_spot();
                        }
                    }
                    None => {}
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// Moves what is seen; the cursor comes along only if it has to.
    fn wheel(&mut self, by: isize) {
        self.dirty = true;
        if self.help {
            return;
        }
        if self.sheet.is_some() {
            for _ in 0..by.unsigned_abs().min(2) {
                self.sheet_key(if by > 0 { KeyCode::Down } else { KeyCode::Up });
            }
            return;
        }
        let height = view::list_height(self).saturating_sub(1).max(1);
        let old = self.top;
        self.top = self.top.saturating_add_signed(by);
        self.clamp_top(height);
        if self.top == old {
            return;
        }
        self.settled = true;
        let line = self.spot.as_ref().and_then(|s| self.line_of(s)).unwrap_or(0);
        let window = self.top..self.top + height;
        if !window.contains(&line) {
            let visible = self.stops().filter(|(n, _)| window.contains(n));
            let near = visible.min_by_key(|(n, _)| n.abs_diff(line)).map(|(_, s)| s);
            self.spot = near.or(self.spot.take());
        }
    }
}

impl Sheet {
    /// Is there a branch that could stay?
    pub fn has_branches(&self) -> bool {
        self.plan
            .steps
            .iter()
            .any(|s| matches!(&s.what, What::RemoveWorktree { worktree, .. } if worktree.branch.is_some()))
    }
}

impl Run {
    /// Will nothing be left of it? A main checkout only gets lighter.
    fn removes(&self, key: &Key) -> bool {
        let is_kept = |s: &Step| &s.key == key && matches!(s.what, What::DeleteBuilds { .. } | What::Stop);
        !(matches!(key, Key::Worktree(_)) && self.plan.steps.iter().any(is_kept))
    }
}

/// Does a step for `step` happen on the row of `row`? Build folders have a row of
/// their own only if they are worth one, else it is that of their checkout.
pub fn is_about(step: &Key, row: &Key) -> bool {
    step == row || matches!((step, row), (Key::Builds(a), Key::Worktree(b)) if a == b)
}

/// The first sentence, which is what matters, and the rest. Or what did not work,
/// and why.
fn in_two(text: &str) -> (String, String) {
    for end in [".", ":"] {
        if let Some((first, rest)) = text.split_once(&format!("{end} ")) {
            return (format!("{first}{end}"), rest.into());
        }
    }
    (text.into(), String::new())
}
