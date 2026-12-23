//! Keeps the world up to date in the background and carries out plans.

use crate::model::{Plan, Update, World};
use std::path::PathBuf;
use std::time::Duration;

/// What the screen talks to. The real one is [`Engine`], the pretend one
/// `demo::Demo`.
pub trait Backend {
    /// An empty world to start from.
    fn world(&self) -> World;
    /// The next update, waiting at most `patience`.
    fn next(&mut self, patience: Duration) -> Option<Update>;
    /// Look at everything again.
    fn rescan(&mut self);
    /// Carry out a plan. Reports with `Clearing`, `Cleared` and `Done`.
    fn start(&mut self, plan: Plan);
    /// Pin or unpin a worktree. Followed by a fresh `Repo` update.
    fn pin(&mut self, worktree: PathBuf, on: bool) -> Result<(), String>;
    /// Bring back what was cleared last. Reports with `Undone`.
    fn undo(&mut self);
    /// What `undo` would bring back.
    fn undoable(&self) -> Option<Vec<String>>;
}

pub struct Engine {}
