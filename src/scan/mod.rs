//! Reads the machine. Nothing in here may write to a repository or to disk.
//!
//! All paths that leave this module are canonical, so that they can be compared
//! with each other and with the folders processes run in.

mod command;
pub mod disk;
mod filters;
pub mod git;
mod landed;
mod local;
pub mod nested;
mod past;
pub mod procs;
pub mod repos;
#[cfg(test)]
mod tests;
mod workbench;

pub use command::{forget_caller, version as git_version};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Do the same with every item, several at a time. Results are in order.
fn each<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8).min(items.len());
    if threads < 2 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((i, item)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, items.get(i)?))) {
                    let result = work(item);
                    results.lock().unwrap()[i] = Some(result);
                }
            });
        }
    });
    results.into_inner().unwrap().into_iter().flatten().collect()
}

/// Is it somebody's home folder, kept in a repo for the sake of a few settings? Then git
/// knows next to nothing about what is in it, and no folder in there is a build of
/// this repo, however much it looks like one: editors and package managers keep
/// their programs in a `node_modules` too.
fn holds_home(checkout: &Path) -> bool {
    std::env::var_os("HOME").is_some_and(|home| canonical(Path::new(&home)).starts_with(checkout))
}

/// Canonical, also for a path whose end does not exist (any more).
pub(crate) fn canonical(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => canonical(parent).join(name),
        // Ends in `..`: nothing sensible to resolve.
        _ => path.to_path_buf(),
    }
}
