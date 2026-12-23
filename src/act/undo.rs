//! Keeping what is about to be removed, and bringing it back.

use crate::model::{Repo, Restored, Worktree};

/// Things kept by one run of a plan; undone together.
pub struct Keeping {}

/// What the last clearing was, for the hint next to `u`.
#[derive(Clone, Debug)]
pub struct Last {
    pub names: Vec<String>,
    pub when: crate::model::Epoch,
}

impl Keeping {
    /// Start a new batch.
    pub fn begin() -> Result<Self, String> {
        todo!("act")
    }

    /// Keep commits, uncommitted files and local files of a worktree. After an
    /// Ok, removing it loses nothing but build folders.
    pub fn worktree(&mut self, repo: &Repo, worktree: &Worktree, branch: Option<&str>) -> Result<(), String> {
        let _ = (repo, worktree, branch);
        todo!("act")
    }

    pub fn branches(&mut self, repo: &Repo, branches: &[(String, String)]) -> Result<(), String> {
        let _ = (repo, branches);
        todo!("act")
    }
}

pub fn last() -> Option<Last> {
    todo!("act")
}

/// Bring back the last batch.
pub fn restore() -> Result<Restored, String> {
    todo!("act")
}
