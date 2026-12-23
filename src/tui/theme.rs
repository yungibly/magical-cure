//! Roles, and the colours they get on different terminals.
//!
//! Two hues with a meaning (rose, amber), three strengths of the foreground.
//! See "Character" in DESIGN.md before adding anything here.

use super::surface::{Depth, Ink, Style};

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub depth: Depth,
    pub light: bool,
    /// The terminal's real background, as far as known. For blending.
    pub ground: (u8, u8, u8),
    /// Names, titles: the terminal's foreground.
    pub text: Style,
    /// Reasons, numbers.
    pub soft: Style,
    /// Repo names, captions, what is only there if you look for it.
    pub faint: Style,
    /// cure's own colour: cursor, marks, heart, keys.
    pub rose: Style,
    /// Work that exists only here.
    pub amber: Style,
    /// Background of the row under the cursor.
    pub row: Ink,
}

impl Theme {
    pub fn new(depth: Depth, light: bool) -> Self {
        let _ = (depth, light);
        todo!("tui")
    }
}
