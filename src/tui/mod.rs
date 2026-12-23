//! The screen.

pub mod app;
pub mod magic;
mod pager;
mod standin;
pub mod surface;
mod terminal;
#[cfg(test)]
mod tests;
pub mod theme;
pub mod view;
mod words;

use crate::engine::Backend;
use crate::model::{Epoch, Policy};
use app::{App, Effect};
use crossterm::event::{self, Event, KeyModifiers};
use std::io::{self, Write};
use std::time::{Duration, Instant, SystemTime};
use surface::Painter;
use terminal::{Signal, Terminal};

pub struct Options {
    pub policy: Policy,
    /// No animation.
    pub calm: bool,
}

/// How often to look for updates. A key is seen at once, whatever this says.
const QUIET: Duration = Duration::from_millis(200);
const BUSY: Duration = Duration::from_millis(40);

/// Run until the user quits.
pub fn run(mut backend: Box<dyn Backend>, options: Options) -> io::Result<()> {
    let mut term = Terminal::open()?;
    let theme = term.theme();
    let calm = options.calm || theme.depth < surface::Depth::Ansi256;
    let mut painter = Painter::new(theme.depth);
    let mut out = io::stdout().lock();
    let start = Instant::now();
    let world = backend.world();
    // The pretend machine has its own calendar.
    let ahead = world.now - seconds_now();
    let mut app = App::new(world, options.policy, calm, terminal::size());
    app.undoable = backend.undoable();
    let mut effects: Vec<Effect> = Vec::new();
    for key in term.typed() {
        effects.extend(app.key(key));
    }

    loop {
        for effect in effects.drain(..) {
            match effect {
                Effect::Quit => return Ok(()),
                Effect::Start(plan) => backend.start(plan),
                Effect::Undo => backend.undo(),
                Effect::Rescan => backend.rescan(),
                Effect::Pin(path, on) => {
                    if let Err(why) = backend.pin(path, on) {
                        app.say(format!("That did not work: {}.", why.trim_end_matches('.')), f64::INFINITY);
                    }
                }
                Effect::Copy(text) => {
                    out.write_all(terminal::copy(&text).as_bytes())?;
                    out.flush()?;
                }
                Effect::Suspend => {
                    term.leave();
                    terminal::suspend();
                    term.enter()?;
                    painter.forget();
                    app.dirty = true;
                }
                Effect::Diff { worktree, base } => {
                    term.leave();
                    let result = pager::show_diff(&worktree, &base);
                    term.enter()?;
                    painter.forget();
                    app.dirty = true;
                    if let Err(why) = result {
                        app.say(why, f64::INFINITY);
                    }
                }
            }
        }

        app.tick(start.elapsed().as_secs_f64(), seconds_now() + ahead);
        if app.dirty {
            app.dirty = false;
            app.shown = view::draw(&app, &theme);
            if let Some(s) = &app.shown.surface {
                painter.paint(s, &mut out)?;
            }
        }

        let look = if app.is_busy() { BUSY } else { QUIET };
        let wait = app.next_frame().map_or(look, |s| look.min(Duration::from_secs_f64(s.min(60.0))));
        if event::poll(wait)? {
            app.tick(start.elapsed().as_secs_f64(), seconds_now() + ahead);
            while event::poll(Duration::ZERO)? {
                match event::read()? {
                    Event::Key(k) if !term.is_stray(&k) => effects.extend(app.key(k)),
                    Event::Mouse(m) if m.modifiers == KeyModifiers::NONE => effects.extend(app.mouse(m)),
                    Event::Paste(text) => app.paste(&text),
                    Event::Resize(cols, rows) => app.resize(cols as usize, rows as usize),
                    _ => {}
                }
            }
        }
        for _ in 0..200 {
            let Some(update) = backend.next(Duration::ZERO) else { break };
            let ended = matches!(update, crate::model::Update::Done | crate::model::Update::Undone(_));
            app.update(update);
            if ended {
                app.undoable = backend.undoable();
            }
        }
        match terminal::signal() {
            Some(Signal::End) => return Ok(()),
            // Something else may have drawn here while we were stopped.
            Some(Signal::Continued) => {
                term.enter()?;
                painter.forget();
                app.dirty = true;
            }
            None => {}
        }
    }
}

fn seconds_now() -> Epoch {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as Epoch)
}
