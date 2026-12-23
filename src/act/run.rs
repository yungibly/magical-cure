//! Carries out a plan, step by step, checking each thing again first.

use crate::model::{Plan, Update};

/// Sends `Clearing` and `Cleared` for each step, then `Done`. Blocking.
pub fn run(plan: &Plan, send: &mut dyn FnMut(Update)) {
    let _ = (plan, send);
    todo!("act")
}

/// `git worktree lock` / `unlock`.
pub fn pin(repo_main: &std::path::Path, worktree: &std::path::Path, on: bool) -> Result<(), String> {
    let _ = (repo_main, worktree, on);
    todo!("act")
}
