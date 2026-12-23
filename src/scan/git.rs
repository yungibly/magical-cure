//! What git knows about a repo, its worktrees and its branches.

use crate::model::{Epoch, Repo, Worktree};
use std::path::Path;

/// Read one repo completely (disk sizes excepted). None if it is not one (any more).
pub fn inspect(repo_id: &Path, now: Epoch) -> Option<(Repo, Vec<Worktree>)> {
    let _ = (repo_id, now);
    todo!("scan")
}

/// Read one worktree again, right before acting on it.
pub fn inspect_worktree(repo: &Repo, path: &Path, now: Epoch) -> Option<Worktree> {
    let _ = (repo, path, now);
    todo!("scan")
}
