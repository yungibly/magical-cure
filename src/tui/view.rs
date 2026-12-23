//! App -> Surface. Pure.

use super::app::{App, Hit, Line, Press, Shown, Spot, View};
use super::magic::Area;
use super::standin::{ago, bytes};
use super::surface::{fit, width, Style, Surface};
use super::theme::Theme;
use super::words::{self, Tone};
use crate::model::{Group, Item, Key, Kind, Unit, What};
use crossterm::event::KeyCode;

/// The smallest screen the list makes sense on.
pub const LEAST: (usize, usize) = (60, 16);

/// Everything starts here: heart, names, titles, keys. Signs hang in the margin.
const LEFT: usize = 3;
const WIDEST: usize = 124;

// ------------------------------------------------------------------ the frame

/// Where things go.
struct Frame {
    /// Width of the content, margins not included.
    w: usize,
    head: usize,
    list: usize,
    list_h: usize,
    /// First line of the keys or of the sheet.
    foot: usize,
    roomy: bool,
}

fn frame(app: &App) -> Frame {
    let (cols, rows) = app.size;
    let roomy = rows >= 24;
    let w = (cols - LEFT - if cols >= 80 { 3 } else { 1 }).min(WIDEST - 2 * LEFT);
    let head = usize::from(rows >= 16);
    let list = head + 3 + 1;
    let end = rows - usize::from(roomy);
    let foot_h = match &app.sheet {
        Some(_) => sheet_height(app, w, roomy),
        None => 1,
    };
    let foot = end.saturating_sub(foot_h);
    let gap = 1 + usize::from(roomy && app.sheet.is_none());
    let list_h = foot.saturating_sub(list + gap);
    Frame { w, head, list, list_h, foot, roomy }
}

/// Lines of the list, its title line included.
pub fn list_height(app: &App) -> usize {
    if too_small(app) { 1 } else { frame(app).list_h }
}

fn too_small(app: &App) -> bool {
    app.size.0 < LEAST.0 || app.size.1 < LEAST.1
}

pub fn draw(app: &App, theme: &Theme) -> Shown {
    let mut c = Canvas {
        s: Surface::new(app.size.0, app.size.1),
        t: theme,
        hits: Vec::new(),
    };
    if too_small(app) {
        c.too_small(app);
        return Shown { hits: c.hits, list: None, sheet_y: None, surface: Some(c.s) };
    }
    let f = frame(app);
    c.header(app, &f);
    if app.help {
        c.help(&f);
    } else {
        c.list(app, &f);
    }
    if app.sheet.is_some() {
        c.sheet(app, &f);
    } else {
        c.keys(app, &f);
    }
    let list = Area { x: 0, y: f.list, w: (LEFT + f.w + 3).min(app.size.0), h: f.list_h };
    app.magic.draw_effects(&mut c.s, theme, app.time);
    Shown {
        hits: c.hits,
        list: Some(list),
        sheet_y: app.sheet.is_some().then_some(f.foot),
        surface: Some(c.s),
    }
}

struct Canvas<'a> {
    s: Surface,
    t: &'a Theme,
    hits: Vec<Hit>,
}

impl Canvas<'_> {
    fn tone(&self, tone: Tone) -> Style {
        match tone {
            Tone::Text => self.t.text,
            Tone::Soft => self.t.soft,
            Tone::Faint => self.t.faint,
            Tone::Amber => self.t.amber,
        }
    }

    fn too_small(&mut self, app: &App) {
        let (cols, rows) = app.size;
        let lines = ["cure needs a little more room,".to_string(), format!("{} by {} at least.", LEAST.0, LEAST.1)];
        for (i, l) in lines.iter().enumerate() {
            let x = cols.saturating_sub(width(l)) / 2;
            self.s.text(x, (rows / 2 + i).saturating_sub(1), cols, l, self.t.soft);
        }
    }

    // ------------------------------------------------------------- the header

    fn header(&mut self, app: &App, f: &Frame) {
        app.magic.draw_heart(&mut self.s, self.t, LEFT, f.head, app.time);
        let x = LEFT + 7 + 3;
        let right = LEFT + f.w;
        let m = &app.world.machine;
        let mut w = right - x;
        if f.w >= 90 && m.mem_total > 0 {
            let used = bytes(m.mem_used).replace(" GB", "");
            let lines = [
                format!("{used} of {} memory", bytes(m.mem_total)),
                format!("{} disk free", bytes(m.disk_free)),
            ];
            let wide = lines.iter().map(|l| width(l)).max().unwrap_or(0);
            for (i, l) in lines.iter().enumerate() {
                self.s.text_right(right - wide, f.head + i, wide, l, self.t.faint);
            }
            w -= wide + 3;
        }
        // The first sentence is what matters; the rest explains it.
        let sentence = app.sentence();
        let (first, rest) = match sentence.split_once(". ") {
            Some((a, b)) => (a.to_string() + ".", b.to_string()),
            None => (sentence, String::new()),
        };
        let mut y = f.head;
        for line in wrap(&first, w).into_iter().take(2) {
            self.s.text(x, y, w, &line, self.t.text.bold());
            y += 1;
        }
        for line in wrap(&rest, w).into_iter().take(f.head + 3 - y) {
            self.sentence_line(x, y, w, &line);
            y += 1;
        }
    }

    /// Text in which a lone `u` or `p` is a key.
    fn sentence_line(&mut self, x: usize, y: usize, w: usize, line: &str) {
        let mut at = x;
        for (i, word) in line.split(' ').enumerate() {
            if i > 0 {
                at += 1;
            }
            let is_key = matches!(word, "u" | "p");
            let style = if is_key { self.t.rose } else { self.t.soft };
            if is_key {
                let code = KeyCode::Char(word.chars().next().unwrap_or(' '));
                self.hits.push(Hit { x: at, y, w: 1, press: Press::Key(code) });
            }
            at += self.s.text(at, y, (x + w).saturating_sub(at), word, style);
        }
    }

    // --------------------------------------------------------------- the list

    fn list(&mut self, app: &App, f: &Frame) {
        if app.rows.is_empty() {
            self.nothing(app, f);
            return;
        }
        let cols = Cols::for_rows(app, f.w);
        self.title(app, &cols, f.list);
        for (i, line) in app.lines.iter().enumerate().skip(app.top).take(f.list_h - 1) {
            let y = f.list + 1 + i - app.top;
            match line {
                Line::Gap => {}
                // Not as the last thing on the screen, with nothing below it.
                Line::Title(_) if i + 1 == app.top + f.list_h - 1 => {}
                Line::Title(g) => {
                    let style = if app.sheet.is_some() { self.t.faint } else { self.t.text };
                    self.s.text(LEFT, y, f.w, title_of(*g), style.bold());
                }
                Line::Row(r) => {
                    if let Some(item) = app.rows.get(*r) {
                        self.row(app, f, &cols, item, y);
                    }
                }
                Line::Fact(_, fact) => {
                    let (x, at) = (LEFT + 2, cols.facts);
                    self.s.text(x, y, at - x, fact.label, self.t.faint);
                    let style = self.tone(fact.tone);
                    let room = LEFT + f.w - at;
                    let text = if fact.label == "folder" { fit_path(&fact.text, room) } else { fact.text.clone() };
                    self.s.text(at, y, room, &text, style);
                }
                Line::Program(r, id) => {
                    if let (Some(item), Some(u)) = (app.rows.get(*r), app.world.unit(*id)) {
                        let first = !matches!(app.lines.get(i.wrapping_sub(1)), Some(Line::Program(..)));
                        self.program(app, f, &cols, &item.key, u, first, y);
                    }
                }
            }
        }
        let below = app.lines.iter().skip(app.top + f.list_h - 1).filter(|l| matches!(l, Line::Row(_))).count();
        if below > 0 && app.sheet.is_none() {
            let text = format!("{below} more below");
            self.s.text(LEFT, f.list + f.list_h, f.w, &text, self.t.faint);
        }
    }

    /// The first line: the group that the topmost row is in, and what the columns are.
    fn title(&mut self, app: &App, cols: &Cols, y: usize) {
        let above = app.lines[..(app.top + 1).min(app.lines.len())].iter().rev();
        let group = above.filter_map(|l| if let Line::Title(g) = l { Some(*g) } else { None }).next();
        let title = match app.view {
            View::Left => group.map_or("", title_of),
            View::Running => "Running",
        };
        let style = if app.sheet.is_some() { self.t.faint } else { self.t.text };
        self.s.text(LEFT, y, 20, title, style.bold());
        let faint = self.t.faint;
        if let Some((x, w)) = cols.running.filter(|_| app.rows.iter().any(|r| !r.running.is_empty())) {
            self.s.text(x, y, w, "running", faint);
        }
        for (col, name) in [(cols.cpu, "cpu"), (cols.memory, "memory"), (cols.disk, "disk"), (cols.age, cols.age_name)] {
            if let Some((x, w)) = col {
                self.s.text_right(x, y, w, name, faint);
            }
        }
    }

    fn cursor(&mut self, f: &Frame, y: usize) {
        let end = (LEFT + f.w + 1).min(self.s.cols);
        self.s.tint(0, y, end, self.t.row);
        let mut style = self.t.rose;
        style.bg = self.t.row;
        self.s.put(0, y, '▌', style);
    }

    fn row(&mut self, app: &App, f: &Frame, cols: &Cols, item: &Item, y: usize) {
        if app.is_leaving(&item.key) {
            return;
        }
        let end = (LEFT + f.w + 1).min(self.s.cols);
        self.hits.push(Hit { x: 0, y, w: end, press: Press::On(Spot::Row(item.key.clone())) });
        let on = app.is_on(&item.key);
        if on {
            self.cursor(f, y);
        }
        let t = self.t;
        let chosen = app.marks.contains(&item.key) || is_chosen(app, &item.key);
        let now = app.run.as_ref().is_some_and(|r| r.now.as_ref() == Some(&item.key));
        // With a question open, only what it is about is lit.
        let aside = app.sheet.is_some() && !chosen;
        let or_faint = |s: Style| if aside { t.faint } else { s };
        if chosen || now {
            self.s.text(1, y, 1, "✦", t.rose);
        } else if is_pinned(app, &item.key) {
            self.s.text(1, y, 1, "♡", t.faint);
        } else if let Some(u) = own_unit(app, item).filter(|u| u.kind == Kind::Agent) {
            self.s.text(1, y, 1, "●", self.agent(app, u, aside));
        }
        let name = or_faint(t.text);
        self.s.text(cols.name.0, y, cols.name.1, &item.name, if on { name.bold() } else { name });
        if let (Some((x, w)), Some(repo)) = (cols.repo, &item.repo) {
            self.s.text(x, y, w, repo, t.faint);
        }
        let (x, w) = cols.reason;
        if let Some(why) = app.failures.get(&item.key) {
            // Long, and more important than what else is on the row.
            self.s.text(x, y, LEFT + f.w - x, why, t.amber);
            return;
        }
        if now {
            self.s.text(x, y, w, "clearing", t.rose);
        } else {
            let style = if item.careful && item.group == Group::Quiet { t.amber } else { t.soft };
            self.s.text(x, y, w, &cols.shorten(&item.reason), or_faint(style));
        }
        if let Some((x, w)) = cols.running {
            self.running(app, item, x, y, w, aside);
        }
        if let Some((x, w)) = cols.cpu {
            let cpu = item.running.first().and_then(|id| app.world.unit(*id)).map_or(0.0, |u| u.cpu);
            if cpu >= 0.95 {
                self.s.text_right(x, y, w, &format!("{cpu:.0}%"), or_faint(t.soft));
            }
        }
        if let Some((x, w)) = cols.memory.filter(|_| item.memory > 0) {
            self.number(x, y, w, &bytes(item.memory), aside);
        }
        if let Some((x, w)) = cols.disk {
            match item.disk {
                Some(0) => {}
                Some(d) => self.number(x, y, w, &bytes(d), aside),
                None if is_measurable(app, &item.key) => self.s.text_right(x, y, w, "…", t.faint),
                None => {}
            }
        }
        if let Some((x, w)) = cols.age.filter(|_| item.touched > 0) {
            self.s.text_right(x, y, w, &ago(app.world.now - item.touched), t.faint);
        }
    }

    /// `393 MB`, the unit quieter than the number.
    fn number(&mut self, x: usize, y: usize, w: usize, text: &str, aside: bool) {
        let start = x + w.saturating_sub(width(text));
        let (n, unit) = text.split_once(' ').unwrap_or((text, ""));
        let style = if aside { self.t.faint } else { self.t.soft };
        let used = self.s.text(start, y, w, n, style);
        self.s.text(start + used + 1, y, w, unit, self.t.faint);
    }

    fn running(&mut self, app: &App, item: &Item, x: usize, y: usize, w: usize, aside: bool) {
        let units: Vec<&Unit> = item.running.iter().filter_map(|id| app.world.unit(*id)).collect();
        let mut at = x;
        for (i, u) in units.iter().enumerate() {
            let rest = units.len() - i;
            let more = if rest > 1 { width(&format!(" +{}", rest - 1)) } else { 0 };
            let title = title_with_sign(u);
            let gap = if i > 0 { 2 } else { 0 };
            if i > 0 && at + gap + width(&title) + more > x + w {
                self.s.text(at, y, x + w - at, &format!(" +{rest}"), self.t.faint);
                return;
            }
            if i > 0 {
                self.s.text(at, y, 1, ",", self.t.faint);
                at += gap;
            }
            let style = if aside { self.t.faint } else { self.t.soft };
            let room = (x + w).saturating_sub(at + more);
            let used = self.s.text(at, y, room, &title, style);
            if u.kind == Kind::Agent {
                self.s.text(at, y, 1, "●", self.agent(app, u, aside));
            }
            at += used;
        }
    }

    /// A working agent is bright, one that waits is not.
    fn agent(&self, app: &App, u: &Unit, aside: bool) -> Style {
        if app.world.now - u.active < 300 && !aside { self.t.text } else { self.t.faint }
    }

    #[allow(clippy::too_many_arguments)]
    fn program(&mut self, app: &App, f: &Frame, cols: &Cols, row: &Key, u: &Unit, first: bool, y: usize) {
        let spot = Spot::Program(row.clone(), u.root);
        let end = (LEFT + f.w + 1).min(self.s.cols);
        self.hits.push(Hit { x: 0, y, w: end, press: Press::On(spot.clone()) });
        let on = app.spot.as_ref() == Some(&spot);
        if on {
            self.cursor(f, y);
        }
        let t = self.t;
        let key = Key::Unit(u.root);
        if app.marks.contains(&key) || is_chosen(app, &key) {
            self.s.text(1, y, 1, "✦", t.rose);
        }
        if first {
            self.s.text(LEFT + 2, y, 10, "running", t.faint);
        }
        let x = cols.facts;
        let right = cols.memory.map_or(LEFT + f.w, |(x, _)| x);
        let title = title_with_sign(u);
        let used = self.s.text(x, y, right - x, &title, if on { t.text.bold() } else { t.text });
        if u.kind == Kind::Agent {
            self.s.text(x, y, 1, "●", self.agent(app, u, false));
        }
        let what = words::about_program(&app.world, u);
        let from = x + used.max(16) + 2;
        self.s.text(from, y, right.saturating_sub(from + 1), &what, t.faint);
        if let Some((x, w)) = cols.memory {
            self.number(x, y, w, &bytes(u.memory), false);
        }
        if let Some((x, w)) = cols.age {
            self.s.text_right(x, y, w, &ago(app.world.now - u.active), t.faint);
        }
    }

    fn nothing(&mut self, app: &App, f: &Frame) {
        let (first, second) = if let Some(s) = app.search.as_ref().filter(|s| !s.text.is_empty()) {
            (format!("Nothing matches \u{201c}{}\u{201d}.", s.text), "esc shows everything again.")
        } else if app.world.looking {
            return;
        } else if app.view == View::Running {
            ("No dev servers, no agents.".to_string(), "")
        } else if app.world.worktrees.iter().all(|w| w.is_main) {
            ("There are no worktrees on this machine yet.".to_string(), "Once an agent makes some, they turn up here.")
        } else {
            return;
        };
        self.s.text(LEFT, f.list + 1, f.w, &first, self.t.soft);
        self.s.text(LEFT, f.list + 2, f.w, second, self.t.faint);
    }

    // --------------------------------------------------------------- the foot

    fn keys(&mut self, app: &App, f: &Frame) {
        if let Some(s) = &app.search {
            let n = app.rows.len();
            let mut x = LEFT;
            x += self.s.text(x, f.foot, 1, "/", self.t.rose) + 1;
            x += self.s.text(x, f.foot, f.w / 2, &s.text, self.t.text);
            if s.typing {
                self.s.text(x, f.foot, 1, "▏", self.t.rose);
            }
            let found = if s.text.is_empty() { String::new() } else { words::count(n, "match") };
            self.s.text(x + 2, f.foot, 14, &found, self.t.faint);
            let hints: Vec<Hint> = if s.typing {
                vec![Hint("enter", "done", KeyCode::Enter), Hint("esc", "everything", KeyCode::Esc)]
            } else {
                hints(app).into_iter().filter(|h| matches!(h.0, "space" | "x" | "s")).chain([Hint("esc", "everything", KeyCode::Esc)]).collect()
            };
            let wide: usize = hints.iter().map(|h| h.width() + 3).sum::<usize>() - 3;
            let start = (LEFT + f.w).saturating_sub(wide).max(x + 16);
            self.hint_line(&hints, start, f.foot, LEFT + f.w - start);
            return;
        }
        self.hint_line(&hints(app), LEFT, f.foot, f.w);
    }

    /// As many as fit; the last one always does.
    fn hint_line(&mut self, hints: &[Hint], x: usize, y: usize, w: usize) {
        let Some((last, others)) = hints.split_last() else { return };
        let mut at = x;
        for h in others {
            if at + h.width() + 3 + last.width() <= x + w {
                at = self.hint(h, at, y) + 3;
            }
        }
        self.hint(last, at, y);
    }

    fn hint(&mut self, h: &Hint, x: usize, y: usize) -> usize {
        self.hits.push(Hit { x, y, w: h.width(), press: Press::Key(h.2) });
        let used = self.s.text(x, y, width(h.0), h.0, self.t.rose);
        x + used + 1 + self.s.text(x + used + 1, y, width(h.1), h.1, self.t.soft)
    }

    fn sheet(&mut self, app: &App, f: &Frame) {
        let Some(sheet) = &app.sheet else { return };
        let (x, t) = (LEFT, self.t);
        let gap = usize::from(f.roomy);
        let mut y = f.foot;
        for col in 0..self.s.cols {
            self.s.put(col, y, '─', t.faint);
        }
        y += 1 + gap;
        let plan = &sheet.plan;
        let used = self.s.text(x, y, f.w, &words::question(plan), t.text.bold());
        let disk = plan.steps.iter().map(|s| s.disk).sum();
        let memory = plan.steps.iter().map(|s| s.memory).sum();
        let mut back = words::amount(disk, memory);
        if used + width(&back) + 3 > f.w {
            back = back.replace(" of disk", "").replace(" of memory", "");
        }
        self.s.text_right(x, y, f.w, &back, t.soft);
        y += 1 + gap;
        let lines = sheet_lines(app, f.w);
        let room = sheet_room(app);
        for (label, text, tone) in lines.iter().skip(sheet.top).take(room) {
            self.s.text(x, y, LABEL, label, t.faint);
            let style = self.tone(*tone);
            self.s.text(x + LABEL, y, f.w - LABEL, text, style);
            y += 1;
        }
        let below = lines.len().saturating_sub(sheet.top + room);
        if below > 0 {
            self.s.text_right(x, y - 1, f.w, &format!("{below} more below"), t.faint);
        }
        let comfort = words::comfort(plan);
        if !comfort.is_empty() {
            y += gap;
            self.sentence_line(x, y, f.w, comfort);
            y += 1;
        }
        y += gap;
        let go = if plan.steps.iter().all(|s| matches!(s.what, What::Stop)) { "stop" } else { "clear" };
        let mut hints = vec![Hint("enter", go, KeyCode::Enter)];
        if sheet.has_branches() {
            let many = plan.steps.len() > 1;
            let word = match (sheet.choices.branches, many) {
                (true, true) => "keep the branches",
                (true, false) => "keep the branch",
                (false, true) => "delete the branches too",
                (false, false) => "delete the branch too",
            };
            hints.push(Hint("b", word, KeyCode::Char('b')));
        }
        hints.push(Hint("esc", "leave it", KeyCode::Esc));
        self.hint_line(&hints, x, y, f.w);
    }

    fn help(&mut self, f: &Frame) {
        const KEYS: [(&str, &str); 18] = [
            ("up down", "move, also j k"),
            ("enter", "open or close a row"),
            ("space", "mark"),
            ("x", "clear what is marked, or this"),
            ("s", "sweep everything that can go"),
            ("u", "undo the last clearing"),
            ("t", "delete the build files in it"),
            ("p", "keep a worktree, or let it go"),
            ("d", "show its diff"),
            ("y", "copy its path"),
            ("/", "search"),
            ("tab", "what is running"),
            ("r", "look again"),
            ("q", "quit"),
            ("", ""),
            ("✦", "marked, will be cleared"),
            ("♡", "kept, never swept"),
            ("●", "a live agent"),
        ];
        let half = KEYS.len().div_ceil(2);
        let col = (f.w / 2).min(48);
        for (i, (key, what)) in KEYS.iter().enumerate() {
            let (x, y) = (LEFT + i / half * col, f.list + i % half);
            if y < f.list + f.list_h {
                self.s.text(x, y, 8, key, self.t.rose);
                self.s.text(x + 9, y, col - 10, what, self.t.soft);
            }
        }
    }
}

// ------------------------------------------------------------------ the sheet

/// Width of the captions in front of facts.
const LABEL: usize = 11;

/// What the plan does, broken into lines.
fn sheet_lines(app: &App, w: usize) -> Vec<(&'static str, String, Tone)> {
    let Some(sheet) = &app.sheet else { return Vec::new() };
    let mut out = Vec::new();
    for fact in words::deeds(&sheet.plan, &app.world) {
        for (i, line) in wrap(&fact.text, w - LABEL).into_iter().enumerate() {
            out.push((if i == 0 { fact.label } else { "" }, line, fact.tone));
        }
    }
    out
}

/// Lines of the sheet apart from those.
fn sheet_rest(app: &App, roomy: bool) -> usize {
    let comfort = app.sheet.as_ref().is_some_and(|s| !words::comfort(&s.plan).is_empty());
    3 + usize::from(comfort) + if roomy { 3 + usize::from(comfort) } else { 0 }
}

fn sheet_height(app: &App, w: usize, roomy: bool) -> usize {
    // Something of the list stays in sight, more if there is room.
    let most = app.size.1 - 5 - if roomy { 7 } else { 4 };
    (sheet_rest(app, roomy) + sheet_lines(app, w).len()).min(most)
}

/// How many of the lines are seen at once.
fn sheet_room(app: &App) -> usize {
    let f = frame(app);
    let end = app.size.1 - usize::from(f.roomy);
    (end - f.foot).saturating_sub(sheet_rest(app, f.roomy))
}

/// How far the sheet can be scrolled.
pub fn sheet_slack(app: &App) -> usize {
    sheet_lines(app, frame(app).w).len().saturating_sub(sheet_room(app))
}

// ------------------------------------------------------------------- the keys

/// Key, what it does, and what a click on it presses.
struct Hint(&'static str, &'static str, KeyCode);

impl Hint {
    fn width(&self) -> usize {
        width(self.0) + 1 + width(self.1)
    }
}

/// What can be done here, most useful first. The last one is always shown.
fn hints(app: &App) -> Vec<Hint> {
    let ch = KeyCode::Char;
    if app.help {
        return vec![Hint("esc", "back", KeyCode::Esc)];
    }
    let mut out = Vec::new();
    let marked = !app.marks.is_empty();
    if let Some(item) = app.current() {
        let pinned = is_pinned(app, &item.key);
        let open = matches!(&app.spot, Some(Spot::Row(k)) if app.is_open(k));
        if !pinned {
            out.push(Hint("space", "mark", ch(' ')));
        }
        if marked {
            out.push(Hint("x", "clear marked", ch('x')));
        } else if !pinned {
            let word = if matches!(item.key, Key::Unit(_)) { "stop" } else { "clear" };
            out.push(Hint("x", word, ch('x')));
        }
        if app.view == View::Left && app.sweepable() > 0 && !marked {
            out.push(Hint("s", "sweep", ch('s')));
        }
        out.push(Hint("enter", if open { "close" } else { "open" }, KeyCode::Enter));
        if pinned {
            out.push(Hint("p", "let it go", ch('p')));
        }
    }
    out.push(Hint("tab", if app.view == View::Left { "running" } else { "worktrees" }, KeyCode::Tab));
    if app.undoable.as_ref().is_some_and(|u| !u.is_empty()) {
        out.push(Hint("u", "undo", ch('u')));
    }
    if app.view == View::Left && app.has_diff() {
        out.push(Hint("d", "diff", ch('d')));
    }
    if app.pinned() == Some(false) {
        out.push(Hint("p", "keep", ch('p')));
    }
    if app.has_builds() {
        out.push(Hint("t", "trim", ch('t')));
    }
    out.push(Hint("?", "keys", ch('?')));
    out
}

// ---------------------------------------------------------------- the columns

/// (x, width) of each column; None if there is no room for it.
struct Cols {
    name: (usize, usize),
    repo: Option<(usize, usize)>,
    reason: (usize, usize),
    running: Option<(usize, usize)>,
    cpu: Option<(usize, usize)>,
    memory: Option<(usize, usize)>,
    disk: Option<(usize, usize)>,
    age: Option<(usize, usize)>,
    age_name: &'static str,
    /// Where the text of an opened row starts.
    facts: usize,
    short: bool,
}

/// Names longer than this do not push the other columns away.
const NAME: usize = 32;

impl Cols {
    fn for_rows(app: &App, w: usize) -> Cols {
        let rows = &app.rows;
        let longest = |f: &dyn Fn(&Item) -> usize| rows.iter().map(f).max().unwrap_or(0);
        let left = app.view == View::Left;
        let full_name = longest(&|i| width(&i.name)).max(12);
        let mut name = full_name.min(NAME);
        let mut repo = longest(&|i| i.repo.as_deref().map_or(0, width)).min(20);
        if left && app.world.repos.len() < 2 {
            repo = 0;
        }
        let mut short = false;
        let mut reason = longest(&|i| width(&i.reason)).min(34);
        let mut running = if left { longest(&|i| running_width(app, i)).min(30) } else { 0 };
        let (mut cpu, mut memory, mut disk, mut age) = (if left { 0 } else { 4 }, 7, if left { 7 } else { 0 }, 4);
        let mut gap = 3;
        let need = |name, repo, reason, running, cpu, memory, disk, age, gap| {
            let texts = [name, repo, reason, running];
            let numbers = [cpu, memory, disk, age];
            let all: usize = texts.iter().sum::<usize>() + numbers.iter().sum::<usize>();
            let text_gaps = texts.iter().filter(|w| **w > 0).count().saturating_sub(1) * gap;
            all + text_gaps + numbers.iter().filter(|w| **w > 0).count() * 2
        };
        // What gives way, in this order, until everything fits.
        for concession in 0.. {
            let over = need(name, repo, reason, running, cpu, memory, disk, age, gap).saturating_sub(w);
            if over == 0 {
                break;
            }
            match concession {
                0 => running -= over.min(running.saturating_sub(20)),
                1 => gap = 2,
                2 => {
                    short = true;
                    reason = longest(&|i| width(shorter(&i.reason))).min(34);
                }
                3 => running -= over.min(running.saturating_sub(15)),
                4 => reason -= over.min(reason.saturating_sub(18)),
                5 => repo = 0,
                6 => age = 0,
                7 => running = 0,
                8 => cpu = 0,
                9 => disk = 0,
                10 => memory = 0,
                _ => {
                    name = name.saturating_sub(over);
                    break;
                }
            }
        }
        // What is left over goes to long names first, then between the columns.
        let mut spare = w.saturating_sub(need(name, repo, reason, running, cpu, memory, disk, age, gap));
        let more = spare.min(full_name - full_name.min(name));
        name += more;
        spare -= more;
        let texts = 1 + usize::from(repo > 0) + usize::from(running > 0);
        let gap = gap + (spare / texts).min(4);
        let mut x = LEFT;
        let mut text = |w: usize| {
            let at = (x, w);
            x += if w > 0 { w + gap } else { 0 };
            (w > 0).then_some(at)
        };
        let name = text(name).unwrap_or((LEFT, 0));
        let repo = text(repo);
        let reason = text(reason).unwrap_or((LEFT, 0));
        let running = text(running);
        // Numbers stand at the right edge.
        let mut end = LEFT + w;
        let mut number = |w: usize| {
            end -= w;
            let at = (end, w);
            end -= if w > 0 { 2 } else { 0 };
            (w > 0).then_some(at)
        };
        let age = number(age);
        let disk = number(disk);
        let memory = number(memory);
        let cpu = number(cpu);
        let facts = repo.map_or(LEFT + 13, |(x, _)| x).clamp(LEFT + 13, LEFT + 30);
        Cols { name, repo, reason, running, cpu, memory, disk, age, age_name: if left { "idle" } else { "age" }, facts, short }
    }

    fn shorten<'a>(&self, reason: &'a str) -> &'a str {
        if self.short { shorter(reason) } else { reason }
    }
}

/// `4 commits, 2 unsaved files` says the same without its last word.
fn shorter(reason: &str) -> &str {
    match reason.rsplit_once(' ') {
        Some((head, "file" | "files")) if head.ends_with("unsaved") => head,
        _ => reason,
    }
}

fn running_width(app: &App, item: &Item) -> usize {
    let titles = item.running.iter().filter_map(|id| app.world.unit(*id)).map(|u| width(&title_with_sign(u)) + 2);
    titles.sum::<usize>().saturating_sub(2)
}

// --------------------------------------------------------------------- pieces

fn title_of(group: Group) -> &'static str {
    match group {
        Group::CanGo => "Can go",
        Group::Quiet => "Gone quiet",
        Group::InProgress => "In progress",
        Group::Kept => "Kept",
    }
}

fn title_with_sign(u: &Unit) -> String {
    if u.kind == Kind::Agent { format!("● {}", u.title()) } else { u.title() }
}

fn is_pinned(app: &App, key: &Key) -> bool {
    matches!(key, Key::Worktree(p) if app.world.worktree(p).is_some_and(|w| w.pinned.is_some()))
}

/// In the plan that is being asked about, or waiting in the one that runs.
fn is_chosen(app: &App, key: &Key) -> bool {
    let asked = app.sheet.as_ref().is_some_and(|s| {
        s.plan.steps.iter().any(|step| {
            &step.key == key || matches!(key, Key::Unit(id) if step.stops.iter().any(|s| s.root == *id))
        })
    });
    asked || app.run.as_ref().is_some_and(|r| r.is_waiting(key))
}

/// The program that this row is about, if it is about one.
fn own_unit<'a>(app: &'a App, item: &Item) -> Option<&'a Unit> {
    if let Key::Unit(id) = item.key { app.world.unit(id) } else { None }
}

fn is_measurable(app: &App, key: &Key) -> bool {
    matches!(key, Key::Worktree(p) if app.world.worktree(p).is_some_and(|w| w.exists))
}

/// The end of a path says more than its start.
fn fit_path(path: &str, max: usize) -> String {
    if width(path) <= max {
        return fit(path, max);
    }
    let mut from = path.len();
    for (i, _) in path.match_indices('/') {
        if width(&path[i..]) < max {
            from = i;
            break;
        }
    }
    if from == path.len() { fit(path, max) } else { format!("…{}", fit(&path[from..], max - 1)) }
}

/// Break at spaces.
fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(' ').filter(|s| !s.is_empty()) {
        match out.last_mut() {
            Some(line) if width(line) + 1 + width(word) <= w => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_string()),
        }
    }
    out
}
