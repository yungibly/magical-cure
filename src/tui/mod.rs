//! The screen.

pub mod app;
pub mod magic;
pub mod surface;
pub mod theme;
pub mod view;

use crate::engine::Backend;
use crate::model::Policy;

pub struct Options {
    pub policy: Policy,
    /// No animation.
    pub calm: bool,
}

/// Run until the user quits.
pub fn run(backend: Box<dyn Backend>, options: Options) -> std::io::Result<()> {
    let _ = (backend, options);
    todo!("tui")
}
