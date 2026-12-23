//! App -> Surface. Pure.

use super::app::{is_about, App, Hit, Line, Press, Shown, Spot, View};
use super::magic::Area;
use super::surface::{fit, width, Style, Surface};
use super::theme::Theme;
use super::words::{self, Tone};
use crate::model::{Group, Item, Key, Kind, Unit, What};
use crate::triage::{ago, amount, bytes};
use crossterm::event::KeyCode;
use std::borrow::Cow;

/// The smallest screen the list makes sense on.
pub const LEAST: (usize, usize) = (60, 16);

/// Everything starts here: heart, names, titles, keys. Signs hang in the margin.
const LEFT: usize = 3;
const WIDEST: usize = 124;
/// The first line of the list, below the heart.
const LIST: usize = 5;
/// From this many rows up there are blank lines around things.
const ROOMY: usize = 24;
const MB: u64 = 1 << 20;

// ------------------------------------------------------------------ the frame

/// Where things go.
struct Frame {
    /// Where the content begins, and how wide it is, margins not included.
    x: usize,
    w: usize,
    head: usize,
    list: usize,
    list_h: usize,
    /// First line of the keys or of the sheet.
    foot: usize,
    /// Room for blank lines around the list, and in the sheet.
    roomy: bool,
    airy: bool,
}

impl Frame {
    /// Where a row begins on the left: with the bar of the cursor.
    fn edge(&self) -> usize {
        self.x - LEFT
    }

    /// How wide a row is, one column more than what is written in it.
    fn reach(&self) -> usize {
        LEFT + self.w + 1
    }
}

fn frame(app: &App) -> Frame {
    let (cols, rows) = app.size;
    let roomy = rows >= ROOMY;
    let w = (cols - LEFT - if cols >= 80 { 3 } else { 1 }).min(WIDEST - 2 * LEFT);
    // On a wide screen, a page in the middle.
    let x = LEFT + cols.saturating_sub(WIDEST) / 2;
    let end = rows - usize::from(roomy);
    let (foot_h, airy) = match &app.sheet {
        Some(_) => sheet_height(app, sheet_lines(app, w).len(), roomy),
        None => (1, roomy),
    };
    let foot = end.saturating_sub(foot_h);
    let gap = 1 + usize::from(roomy && app.sheet.is_none());
    let list_h = foot.saturating_sub(LIST + gap);
    Frame { x, w, head: 1, list: LIST, list_h, foot, roomy, airy }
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
    if app.sheet.is_none() {
        c.keys(app, &f);
    }
    // Light falls on everything but a question.
    app.magic.draw_effects(&mut c.s, theme, app.time);
    if app.sheet.is_some() {
        c.sheet(app, &f);
    }
    let list = Area { x: f.edge(), y: f.list, w: (f.w + 2 * LEFT).min(app.size.0), h: f.list_h };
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
        app.magic.draw_heart(&mut self.s, self.t, f.x, f.head, app.time);
        let x = f.x + 7 + 3;
        let right = f.x + f.w;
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
        let (first, rest) = app.sentence();
        let first = wrap(&first, w);
        let rest = wrap(&rest, w);
        // A single line stands in the middle of the heart.
        let mut y = f.head + usize::from(first.len() + rest.len() == 1);
        for line in first.iter().take(2) {
            self.s.text(x, y, w, line, self.t.text.bold());
            y += 1;
        }
        for line in rest.iter().take((f.head + 3).saturating_sub(y)) {
            self.sentence_line(x, y, w, line);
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
        let cols = Cols::for_rows(app, f);
        self.title(app, f, &cols);
        for (i, line) in app.lines.iter().enumerate().skip(app.top).take(f.list_h - 1) {
            let y = f.list + 1 + i - app.top;
            match line {
                Line::Gap => {}
                // Not as the last thing on the screen, with nothing below it.
                Line::Title(_) if i + 1 == app.top + f.list_h - 1 => {}
                Line::Title(g) => {
                    let style = if app.sheet.is_some() { self.t.faint } else { self.t.text };
                    self.s.text(f.x, y, f.w, title_of(app.view, *g), style.bold());
                }
                Line::Row(r) => {
                    if let Some(item) = app.rows.get(*r) {
                        self.row(app, f, &cols, item, y);
                    }
                }
                Line::Fact(_, fact) => {
                    let (x, at) = (f.x + 2, cols.facts);
                    self.s.text(x, y, at - x, fact.label, self.t.faint);
                    let style = self.tone(fact.tone);
                    let room = f.x + f.w - at;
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
            // At the right edge, or it would look like one of the rows.
            self.s.text_right(f.x, f.list + f.list_h, f.w, &format!("{below} more below"), self.t.faint);
        }
    }

    /// The first line: the group that the topmost row is in, and what the columns are.
    fn title(&mut self, app: &App, f: &Frame, cols: &Cols) {
        let y = f.list;
        let above = app.lines[..(app.top + 1).min(app.lines.len())].iter().rev();
        let group = above.filter_map(|l| if let Line::Title(g) = l { Some(*g) } else { None }).next();
        let title = group.map_or("", |g| title_of(app.view, g));
        let style = if app.sheet.is_some() { self.t.faint } else { self.t.text };
        self.s.text(f.x, y, 20, title, style.bold());
        let faint = self.t.faint;
        if let Some((x, w)) = cols.running {
            self.s.text(x, y, w, "running", faint);
        }
        for (col, name) in [(cols.cpu, "cpu"), (cols.memory, "memory"), (cols.disk, "disk"), (cols.age, cols.age_name)] {
            if let Some((x, w)) = col {
                self.s.text_right(x, y, w, name, faint);
            }
        }
    }

    fn cursor(&mut self, f: &Frame, y: usize) {
        self.s.tint(f.edge(), y, f.reach(), self.t.row);
        let mut style = self.t.rose;
        style.bg = self.t.row;
        self.s.put(f.edge(), y, '▌', style);
    }

    fn row(&mut self, app: &App, f: &Frame, cols: &Cols, item: &Item, y: usize) {
        if app.is_leaving(&item.key) {
            return;
        }
        self.hits.push(Hit { x: f.edge(), y, w: f.reach(), press: Press::On(Spot::Row(item.key.clone())) });
        let on = app.is_on(&item.key);
        if on {
            self.cursor(f, y);
        }
        let t = self.t;
        let chosen = app.is_chosen(&item.key);
        let now = app.run.as_ref().and_then(|r| r.now.as_ref()).is_some_and(|k| is_about(k, &item.key));
        // With a question open, only what it is about is lit.
        let aside = app.sheet.is_some() && !app.is_asked(&item.key);
        let or_faint = |s: Style| if aside { t.faint } else { s };
        if now {
            self.s.put(f.x - 2, y, app.magic.mark(app.time), if on { t.rose.on(t.row) } else { t.rose });
        } else if chosen {
            self.s.text(f.x - 2, y, 1, "✦", t.rose);
        } else if is_pinned(app, &item.key) {
            self.s.text(f.x - 2, y, 1, "♡", t.faint);
        } else if let Some(u) = agent_of(app, item).filter(|_| cols.running.is_none()) {
            self.s.text(f.x - 2, y, 1, "●", self.agent(app, u, aside));
        }
        let name = or_faint(t.text);
        self.s.text(cols.name.0, y, cols.name.1, &item.name, if on { name.bold() } else { name });
        if let (Some((x, w)), Some(repo)) = (cols.repo, &item.repo) {
            self.s.text(x, y, w, repo, t.faint);
        }
        let (x, w) = cols.reason;
        // A program does not say again that it runs.
        let has_running = !item.running.is_empty() && !matches!(item.key, Key::Unit(_));
        if let Some(why) = app.failure(&item.key) {
            // Long, and more important than what else is on the row.
            self.s.text(x, y, f.x + f.w - x, why, t.amber);
            return;
        }
        if now {
            self.s.text(x, y, w, "clearing", t.rose);
        } else {
            let style = if item.careful && item.group == Group::Quiet { t.amber } else { t.soft };
            // With nothing running, there is room for more words.
            let end = cols.running.filter(|_| !has_running).map(|(x, w)| x + w);
            let reason = if has_running && cols.running.is_some() { without_name(&item.reason) } else { Cow::from(&item.reason) };
            let text = if end.is_none() && cols.short { shorter(&reason) } else { &reason };
            self.s.text(x, y, end.map_or(w, |end| end - x), text, or_faint(style));
        }
        if let Some((x, w)) = cols.running.filter(|_| has_running) {
            self.running(app, item, x, y, w, aside);
        }
        if let Some((x, w)) = cols.cpu {
            let cpu = item.running.first().and_then(|id| app.world.unit(*id)).map_or(0.0, |u| u.cpu);
            if cpu >= 0.95 {
                self.s.text_right(x, y, w, &format!("{cpu:.0}%"), or_faint(t.soft));
            }
        }
        if let Some((x, w)) = cols.memory.filter(|_| item.memory >= MB) {
            self.number(x, y, w, &bytes(item.memory), aside);
        }
        if let Some((x, w)) = cols.disk {
            match item.disk {
                // Nothing that anybody would clear it for.
                Some(..MB) => {}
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
        self.hits.push(Hit { x: f.edge(), y, w: f.reach(), press: Press::On(spot.clone()) });
        let on = app.spot.as_ref() == Some(&spot);
        if on {
            self.cursor(f, y);
        }
        let t = self.t;
        let key = Key::Unit(u.root);
        if app.is_chosen(&key) {
            self.s.text(f.x - 2, y, 1, "✦", t.rose);
        }
        if first {
            self.s.text(f.x + 2, y, 10, "running", t.faint);
        }
        let x = cols.facts;
        let right = cols.memory.map_or(f.x + f.w, |(x, _)| x);
        let title = title_with_sign(u);
        let used = self.s.text(x, y, right - x, &title, if on { t.text.bold() } else { t.text });
        if u.kind == Kind::Agent {
            self.s.text(x, y, 1, "●", self.agent(app, u, false));
        }
        // As much as fits, in whole pieces.
        let mut at = x + if right > x + 60 { used.max(16) } else { used } + 2;
        for (i, part) in words::about_program(&app.world, u).iter().enumerate() {
            let text = if i > 0 { format!(", {part}") } else { part.clone() };
            if at + width(&text) + 1 < right {
                at += self.s.text(at, y, right - at, &text, t.faint);
            }
        }
        if let Some((x, w)) = cols.memory {
            self.number(x, y, w, &bytes(u.memory), false);
        }
        if let Some((x, w)) = cols.age {
            self.s.text_right(x, y, w, &ago(app.world.now - u.active), t.faint);
        }
    }

    fn nothing(&mut self, app: &App, f: &Frame) {
        let (first, second) = if let Some(s) = app.search.as_ref().filter(|s| !s.text.is_empty()) {
            (format!("Nothing matches \u{201c}{}\u{201d}.", s.text), "")
        } else if app.world.looking {
            return;
        } else if app.view == View::Running {
            ("No dev servers, no agents.".to_string(), "")
        } else if app.world.worktrees.iter().all(|w| w.is_main) {
            ("There are no worktrees on this machine yet.".to_string(), "Once an agent makes some, they turn up here.")
        } else {
            return;
        };
        self.s.text(f.x, f.list + 1, f.w, &first, self.t.soft);
        self.s.text(f.x, f.list + 2, f.w, second, self.t.faint);
    }

    // --------------------------------------------------------------- the foot

    fn keys(&mut self, app: &App, f: &Frame) {
        if let Some(s) = &app.search {
            let n = app.rows.len();
            let mut x = f.x;
            x += self.s.text(x, f.foot, 1, "/", self.t.rose) + 1;
            x += self.s.text(x, f.foot, f.w / 2, &s.text, self.t.text);
            if s.typing {
                self.s.text(x, f.foot, 1, "▏", self.t.rose);
            }
            let found = if s.text.is_empty() || n == 0 { String::new() } else { words::count(n, "match") };
            self.s.text(x + 2, f.foot, 14, &found, self.t.faint);
            let hints: Vec<Hint> = if s.typing {
                vec![Hint::new("enter", "done", KeyCode::Enter), Hint::new("esc", "show all", KeyCode::Esc)]
            } else {
                hints(app).into_iter().filter(|h| matches!(h.0, "space" | "x" | "s")).chain([Hint::new("esc", "show all", KeyCode::Esc)]).collect()
            };
            let wide: usize = hints.iter().map(|h| h.width() + 3).sum::<usize>() - 3;
            let start = (f.x + f.w).saturating_sub(wide).max(x + 16);
            self.hint_line(&hints, start, f.foot, f.x + f.w - start);
            return;
        }
        self.hint_line(&hints(app), f.x, f.foot, f.w);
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
        x + used + 1 + self.s.text(x + used + 1, y, width(&h.1), &h.1, self.t.soft)
    }

    fn sheet(&mut self, app: &App, f: &Frame) {
        let Some(sheet) = &app.sheet else { return };
        let (x, t) = (f.x, self.t);
        let gap = usize::from(f.airy);
        let mut y = f.foot;
        self.s.wipe(0, y, self.s.cols, self.s.rows - y);
        for col in 0..self.s.cols {
            self.s.put(col, y, '─', t.faint);
        }
        y += 1 + gap;
        let plan = &sheet.plan;
        let used = self.s.text(x, y, f.w, &words::question(plan), t.text.bold());
        let disk = plan.steps.iter().map(|s| s.disk).sum();
        let memory = plan.steps.iter().map(|s| s.memory).sum();
        let mut back = amount(disk, memory).unwrap_or_default();
        if used + width(&back) + 3 > f.w {
            back = back.replace(" of disk", "").replace(" of memory", "");
        }
        self.s.text_right(x, y, f.w, &back, t.soft);
        y += 1 + gap;
        let lines = sheet_lines(app, f.w);
        let room = sheet_room(app);
        let below = lines.len().saturating_sub(sheet.top + room);
        let shown = room - usize::from(below > 0).min(room);
        for (label, text, tone) in lines.iter().skip(sheet.top).take(shown) {
            self.s.text(x, y, LABEL, label, t.faint);
            let style = self.tone(*tone);
            self.s.text(x + LABEL, y, f.w - LABEL, text, style);
            y += 1;
        }
        if below > 0 {
            self.s.text(x + LABEL, y, f.w - LABEL, &format!("{} more below", below + 1), t.faint);
            y += 1;
        }
        let comfort = words::comfort(plan);
        if !comfort.is_empty() {
            y += gap;
            self.sentence_line(x, y, f.w, comfort);
            y += 1;
        }
        y += gap;
        let all = |is: fn(&What) -> bool| plan.steps.iter().all(|s| is(&s.what));
        let go = match () {
            _ if all(|w| matches!(w, What::Stop)) => "stop",
            _ if all(|w| matches!(w, What::DeleteBuilds { .. } | What::DeleteBranches { .. })) => "delete",
            _ => "clear",
        };
        let mut hints = vec![Hint::new("enter", go, KeyCode::Enter)];
        if sheet.has_branches() {
            let many = plan.steps.len() > 1;
            let word = match (sheet.choices.branches, many) {
                (true, true) => "keep the branches",
                (true, false) => "keep the branch",
                (false, true) => "delete the branches too",
                (false, false) => "delete the branch too",
            };
            hints.push(Hint::new("b", word, KeyCode::Char('b')));
        }
        hints.push(Hint::new("esc", "leave it", KeyCode::Esc));
        self.hint_line(&hints, x, y, f.w);
    }

    fn help(&mut self, f: &Frame) {
        // The first half, then the second. Short enough for the smallest screen.
        const KEYS: [(&str, &str); 18] = [
            ("↑ ↓", "move, also j k"),
            ("enter", "open or close"),
            ("space", "mark"),
            ("x", "clear this, or the marked"),
            ("s", "sweep all that can go"),
            ("u", "undo the last clearing"),
            ("t", "delete its build files"),
            ("p", "keep it, or stop that"),
            ("d", "show its diff"),
            ("y", "copy its path"),
            ("/", "search"),
            ("tab", "what is running"),
            ("r", "look again"),
            ("q", "quit"),
            ("", ""),
            ("✦", "marked"),
            ("♡", "kept"),
            ("●", "a live agent"),
        ];
        const GROUPS: [(Group, &str); 4] = [
            (Group::CanGo, "Nothing would be lost, and nobody is in there."),
            (Group::Quiet, "Not touched for a week, but there is something in it."),
            (Group::InProgress, "Recent work, or somebody is in there right now."),
            (Group::Kept, "Pinned by you, and main checkouts. Never swept."),
        ];
        let half = KEYS.len() / 2;
        let col = (f.w / 2).clamp(34, 46);
        for (i, (key, what)) in KEYS.iter().enumerate() {
            let (x, y) = (f.x + i / half * col, f.list + i % half);
            if y < f.list + f.list_h {
                self.s.text(x, y, 6, key, self.t.rose);
                self.s.text(x + 7, y, col - 8, what, self.t.soft);
            }
        }
        let y = f.list + half + 1;
        if y + GROUPS.len() <= f.list + f.list_h {
            for (i, (group, what)) in GROUPS.iter().enumerate() {
                self.s.text(f.x, y + i, 14, title_of(View::Left, *group), self.t.text.bold());
                self.s.text(f.x + 14, y + i, f.w - 14, what, self.t.soft);
            }
        }
    }
}

// ------------------------------------------------------------------ the sheet

/// Width of the captions in front of facts.
const LABEL: usize = 11;

/// What the plan does, broken into lines. The names of the worktrees are among
/// them unless all of them are in sight above.
fn sheet_lines(app: &App, w: usize) -> Vec<(&'static str, String, Tone)> {
    let Some(sheet) = &app.sheet else { return Vec::new() };
    let lines = |in_sight: bool| {
        let mut out = Vec::new();
        for fact in words::deeds(&sheet.plan, &app.world, in_sight) {
            for (i, line) in wrap(&fact.text, w - LABEL).into_iter().enumerate() {
                out.push((if i == 0 { fact.label } else { "" }, line, fact.tone));
            }
        }
        out
    };
    let short = lines(true);
    let roomy = app.size.1 >= ROOMY;
    let below = sheet_height(app, short.len(), roomy).0 + usize::from(roomy);
    let list_h = app.size.1.saturating_sub(below + LIST + 1);
    if app.asked_about().is_some_and(|lines| lines.len() < list_h) { short } else { lines(false) }
}

/// Lines of the sheet apart from those.
fn sheet_rest(app: &App, airy: bool) -> usize {
    let comfort = app.sheet.as_ref().is_some_and(|s| !words::comfort(&s.plan).is_empty());
    3 + usize::from(comfort) + if airy { 3 + usize::from(comfort) } else { 0 }
}

/// The height of the sheet, and whether there is room for blank lines in it.
fn sheet_height(app: &App, lines: usize, roomy: bool) -> (usize, bool) {
    // Something of the list stays in sight, more if there is room.
    let most = app.size.1 - LIST - if roomy { 6 } else { 4 };
    let full = sheet_rest(app, true) + lines;
    if roomy && full <= most { (full, true) } else { ((sheet_rest(app, false) + lines).min(most), false) }
}

/// How many of the lines are seen at once.
fn sheet_room(app: &App) -> usize {
    let f = frame(app);
    let end = app.size.1 - usize::from(f.roomy);
    (end - f.foot).saturating_sub(sheet_rest(app, f.airy))
}

/// How far the sheet can be scrolled.
pub fn sheet_slack(app: &App) -> usize {
    sheet_lines(app, frame(app).w).len().saturating_sub(sheet_room(app))
}

// ------------------------------------------------------------------- the keys

/// Key, what it does, and what a click on it presses.
struct Hint(&'static str, Cow<'static, str>, KeyCode);

impl Hint {
    fn new(key: &'static str, what: impl Into<Cow<'static, str>>, code: KeyCode) -> Hint {
        Hint(key, what.into(), code)
    }

    fn width(&self) -> usize {
        width(self.0) + 1 + width(&self.1)
    }
}

/// What can be done here, most useful first. The last one is always shown.
fn hints(app: &App) -> Vec<Hint> {
    let ch = KeyCode::Char;
    if app.help {
        return vec![Hint::new("esc", "back", KeyCode::Esc)];
    }
    // The line stays the same from row to row. What only some rows can do is
    // there once one of them is open; until then `?` tells.
    let mut out = Vec::new();
    let marked = app.marks.len();
    if let Some(item) = app.current() {
        let pinned = is_pinned(app, &item.key);
        let open = matches!(&app.spot, Some(Spot::Row(k)) if app.is_open(k));
        if !pinned {
            out.push(Hint::new("space", "mark", ch(' ')));
        }
        if marked > 0 {
            out.push(Hint::new("x", format!("clear {marked} marked"), ch('x')));
        } else if !pinned {
            out.push(Hint::new("x", if app.only_stops(&item.key) { "stop" } else { "clear" }, ch('x')));
        }
        if app.view == View::Left && app.sweepable() > 0 && marked == 0 {
            out.push(Hint::new("s", "sweep", ch('s')));
        }
        out.push(Hint::new("enter", if open { "close" } else { "open" }, KeyCode::Enter));
        if open && app.view == View::Left && app.has_diff() {
            out.push(Hint::new("d", "diff", ch('d')));
        }
        if pinned {
            out.push(Hint::new("p", "stop keeping", ch('p')));
        } else if open && app.pinned().is_some() {
            out.push(Hint::new("p", "keep", ch('p')));
        }
        if open && app.has_builds() {
            out.push(Hint::new("t", "trim", ch('t')));
        }
    }
    out.push(Hint::new("tab", if app.view == View::Left { "running" } else { "worktrees" }, KeyCode::Tab));
    if app.can_undo() {
        out.push(Hint::new("u", "undo", ch('u')));
    }
    out.push(Hint::new("?", "keys", ch('?')));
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
    fn for_rows(app: &App, f: &Frame) -> Cols {
        let Frame { x: left_edge, w, .. } = *f;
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
        // A row where nothing runs can write on into the next column.
        let reasons = |beside: usize, f: &dyn Fn(&str) -> usize| {
            let rows = rows.iter().filter(|i| beside == 0 || running_width(app, i) > 0);
            let reason = |i: &Item| f(&if beside > 0 { without_name(&i.reason) } else { Cow::from(&i.reason) });
            rows.map(reason).max().unwrap_or(0).clamp(16, 34)
        };
        let full_running = if left { longest(&|i| running_width(app, i)).min(30) } else { 0 };
        let full_reason = reasons(full_running, &width);
        let mut reason = full_reason;
        let mut running = full_running;
        let mut cpu = if left { 0 } else { 4 };
        let mut memory = longest(&|i| width(&bytes(i.memory))).max(6);
        let mut disk = if left { longest(&|i| width(&bytes(i.disk.unwrap_or(0)))).max(6) } else { 0 };
        let mut age = 4;
        let mut gap = 3;
        let need = |name, repo, reason, running, cpu, memory, disk, age, gap| {
            let texts = [name, repo, reason, running];
            let numbers = [cpu, memory, disk, age];
            let all: usize = texts.iter().sum::<usize>() + numbers.iter().sum::<usize>();
            let text_gaps = texts.iter().filter(|w| **w > 0).count().saturating_sub(1) * gap;
            all + text_gaps + numbers.iter().filter(|w| **w > 0).count() * 2
        };
        // A few long names do not take the room of everything else.
        let few_longer = |than: usize| rows.iter().filter(|i| width(&i.name) > than).count() * 4 <= rows.len();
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
                    reason = reasons(running, &|r| width(shorter(r)));
                }
                3 => running -= over.min(running.saturating_sub(15)),
                4 if few_longer(22) => name -= over.min(name.saturating_sub(22)),
                5 => reason -= over.min(reason.saturating_sub(20)),
                // Which of two agents it is depends on where it runs.
                6 if left => repo = 0,
                6 => age = 0,
                7 if left => age = 0,
                7 => repo = 0,
                8 => running = 0,
                9 => cpu = 0,
                10 if few_longer(20) => name -= over.min(name.saturating_sub(20)),
                11 => disk = 0,
                12 => memory = 0,
                4 | 10 => {}
                _ => {
                    name = name.saturating_sub(over);
                    break;
                }
            }
        }
        // What is left over goes back to the texts first, then between the columns.
        let mut spare = w.saturating_sub(need(name, repo, reason, running, cpu, memory, disk, age, gap));
        let mut grow = |col: &mut usize, full: usize| {
            let more = spare.min(full.saturating_sub(*col));
            *col += more;
            spare -= more;
        };
        grow(&mut reason, reasons(running, &|r| width(shorter(r))));
        if running > 0 {
            grow(&mut running, full_running);
        }
        let full_reason = reasons(running, &width);
        grow(&mut reason, full_reason);
        short &= reason < full_reason;
        grow(&mut name, full_name);
        let texts = 1 + usize::from(repo > 0) + usize::from(running > 0);
        let gap = gap + (spare / texts).min(4);
        let mut x = left_edge;
        let mut text = |w: usize| {
            let at = (x, w);
            x += if w > 0 { w + gap } else { 0 };
            (w > 0).then_some(at)
        };
        let name = text(name).unwrap_or((left_edge, 0));
        let repo = text(repo);
        let reason = text(reason).unwrap_or((left_edge, 0));
        let running = text(running);
        // Numbers stand at the right edge.
        let mut end = left_edge + w;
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
        let facts = repo.map_or(left_edge + 13, |(x, _)| x).clamp(left_edge + 13, left_edge + 30);
        Cols { name, repo, reason, running, cpu, memory, disk, age, age_name: if left { "idle" } else { "age" }, facts, short }
    }
}

/// `merged, but vite :5174 is in use`: with the program in the next column, its
/// name is not said twice.
fn without_name(reason: &str) -> Cow<'_, str> {
    let named = [" is in use", " is in it"].iter().find_map(|end| reason.strip_suffix(end)).and_then(|r| r.split_once(", but "));
    named.map_or(reason.into(), |(state, _)| format!("{state}, in use").into())
}

/// `4 commits, 2 unsaved files` says the same without its last word, and `merged,
/// but .env is only here` says what matters without its first two.
fn shorter(reason: &str) -> &str {
    let reason = reason.strip_prefix("merged, but ").unwrap_or(reason);
    match reason.rsplit_once(' ') {
        Some((head, "file" | "files")) if head.ends_with("unsaved") => head,
        _ => reason,
    }
}

fn running_width(app: &App, item: &Item) -> usize {
    if matches!(item.key, Key::Unit(_)) {
        return 0;
    }
    let titles = item.running.iter().filter_map(|id| app.world.unit(*id)).map(|u| width(&title_with_sign(u)) + 2);
    titles.sum::<usize>().saturating_sub(2)
}

// --------------------------------------------------------------------- pieces

fn title_of(view: View, group: Group) -> &'static str {
    match (view, group) {
        (View::Running, Group::CanGo) => "Left behind",
        (View::Running, _) => "In use",
        (_, Group::CanGo) => "Can go",
        (_, Group::Quiet) => "Gone quiet",
        (_, Group::InProgress) => "In progress",
        (_, Group::Kept) => "Kept",
    }
}

fn title_with_sign(u: &Unit) -> String {
    if u.kind == Kind::Agent { format!("● {}", u.title()) } else { u.title() }
}

fn is_pinned(app: &App, key: &Key) -> bool {
    matches!(key, Key::Worktree(p) if app.world.worktree(p).is_some_and(|w| w.pin().is_some()))
}

fn agent_of<'a>(app: &'a App, item: &Item) -> Option<&'a Unit> {
    item.running.iter().filter_map(|id| app.world.unit(*id)).find(|u| u.kind == Kind::Agent)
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

/// Break at spaces. A key stays with what it does: `u undoes it`.
fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(' ').filter(|s| !s.is_empty()) {
        match out.last_mut() {
            Some(line) if width(line) + 1 + width(word) <= w => {
                line.push(' ');
                line.push_str(word);
            }
            Some(line) if line.ends_with(" u") || line.ends_with(" p") => {
                let key = line.split_off(line.len() - 1);
                line.pop();
                out.push(format!("{key} {word}"));
            }
            _ => out.push(word.to_string()),
        }
    }
    out
}
