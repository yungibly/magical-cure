//! Finding repositories.

use std::path::PathBuf;

/// Where to look.
#[derive(Clone, Debug)]
pub enum Scope {
    /// The whole machine: repos seen before, the one we are in, those that
    /// running programs are in, and a shallow walk of the home folder.
    Everywhere,
    /// Only these folders, and the repos below them.
    Only(Vec<PathBuf>),
}

/// Call `found` with the common git dir (see [`crate::model::Repo::id`]) of each
/// repo, once each, likeliest first. `hints` are folders that programs run in.
pub fn discover(scope: &Scope, hints: &[PathBuf], found: &mut dyn FnMut(PathBuf)) {
    let _ = (scope, hints, found);
    todo!("scan")
}
