//! A pretend machine: for `cure --demo`, tests and screenshots.

use crate::engine::Backend;
use crate::model::{Plan, Update, World};
use std::path::PathBuf;
use std::time::Duration;

pub struct Demo {}

impl Demo {
    pub fn from_env() -> Self {
        todo!("tui")
    }
}

impl Backend for Demo {
    fn world(&self) -> World {
        todo!("tui")
    }
    fn next(&mut self, _: Duration) -> Option<Update> {
        todo!("tui")
    }
    fn rescan(&mut self) {}
    fn start(&mut self, _: Plan) {}
    fn pin(&mut self, _: PathBuf, _: bool) -> Result<(), String> {
        todo!("tui")
    }
    fn undo(&mut self) {}
    fn undoable(&self) -> Option<Vec<String>> {
        todo!("tui")
    }
}
