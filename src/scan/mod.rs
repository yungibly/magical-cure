//! Reads the machine. Nothing in here may write to a repository or to disk.
//!
//! All paths that leave this module are canonical, so that they can be compared
//! with each other and with the folders processes run in.

pub mod disk;
pub mod git;
pub mod procs;
pub mod repos;
