//! How much room a checkout takes, and how much of it can be built again.

use crate::model::{Disk, Machine};
use std::path::{Path, PathBuf};

/// Measure `checkout`, leaving out the worktrees nested in it.
pub fn measure(checkout: &Path, nested: &[PathBuf]) -> Disk {
    let _ = (checkout, nested);
    todo!("scan")
}

/// Fill in the disk part of `Machine` for the filesystem that holds `path`.
pub fn free_space(path: &Path, machine: &mut Machine) {
    let _ = (path, machine);
    todo!("scan")
}
