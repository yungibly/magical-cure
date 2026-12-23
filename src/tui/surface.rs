//! A grid of styled cells that writes only what changed.

use std::io::{self, Write};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Ink {
    /// The terminal's own foreground or background.
    #[default]
    Default,
    Rgb(u8, u8, u8),
    /// One of the 16 terminal colours.
    Ansi(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Ink,
    pub bg: Ink,
    pub bold: bool,
    pub dim: bool,
    pub reverse: bool,
}

impl Style {
    pub fn fg(ink: Ink) -> Self {
        Style { fg: ink, ..Default::default() }
    }
    pub fn on(mut self, ink: Ink) -> Self {
        self.bg = ink;
        self
    }
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// `'\0'` marks the second half of a wide character.
    pub ch: char,
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { ch: ' ', style: Style::default() }
    }
}

/// How many colours to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    None,
    Ansi16,
    Ansi256,
    True,
}

#[derive(Clone, Debug)]
pub struct Surface {
    pub cols: usize,
    pub rows: usize,
    cells: Vec<Cell>,
}

impl Surface {
    pub fn new(cols: usize, rows: usize) -> Self {
        Surface { cols, rows, cells: vec![Cell::default(); cols * rows] }
    }

    pub fn get(&self, x: usize, y: usize) -> Option<&Cell> {
        (x < self.cols && y < self.rows).then(|| &self.cells[y * self.cols + x])
    }

    pub fn get_mut(&mut self, x: usize, y: usize) -> Option<&mut Cell> {
        (x < self.cols && y < self.rows).then(|| &mut self.cells[y * self.cols + x])
    }

    /// Put one narrow character. Outside the surface: nothing happens.
    pub fn put(&mut self, x: usize, y: usize, ch: char, style: Style) {
        if x >= self.cols || y >= self.rows {
            return;
        }
        // Never leave half a wide character behind.
        if self.cells[y * self.cols + x].ch == '\0' && x > 0 {
            self.cells[y * self.cols + x - 1].ch = ' ';
        }
        if x + 1 < self.cols && self.cells[y * self.cols + x + 1].ch == '\0' {
            self.cells[y * self.cols + x + 1].ch = ' ';
        }
        self.cells[y * self.cols + x] = Cell { ch, style };
    }

    /// Write text into at most `max` columns; ends in `…` if it did not fit.
    /// Returns the columns used. A style without background keeps the one below.
    pub fn text(&mut self, x: usize, y: usize, max: usize, s: &str, style: Style) -> usize {
        if y >= self.rows || x >= self.cols {
            return 0;
        }
        let max = max.min(self.cols - x);
        let cut = fit(s, max);
        let mut col = x;
        for ch in cut.chars() {
            let w = ch.width().unwrap_or(0);
            if w == 0 {
                continue;
            }
            let mut st = style;
            if st.bg == Ink::Default {
                st.bg = self.cells[y * self.cols + col].style.bg;
            }
            self.put(col, y, ch, st);
            if w == 2 && col + 1 < self.cols {
                self.put(col + 1, y, ' ', st);
                self.cells[y * self.cols + col + 1].ch = '\0';
                // put() above blanked the first half; set it again.
                self.cells[y * self.cols + col].ch = ch;
            }
            col += w;
        }
        col - x
    }

    /// Same, ending at column `x + w`.
    pub fn text_right(&mut self, x: usize, y: usize, w: usize, s: &str, style: Style) {
        let len = width(s).min(w);
        self.text(x + w - len, y, len, s, style);
    }

    /// Set the background of a stretch of cells, keeping what is written there.
    pub fn tint(&mut self, x: usize, y: usize, w: usize, bg: Ink) {
        for col in x..(x + w).min(self.cols) {
            if let Some(c) = self.get_mut(col, y) {
                c.style.bg = bg;
            }
        }
    }

    pub fn wipe(&mut self, x: usize, y: usize, w: usize, h: usize) {
        for row in y..(y + h).min(self.rows) {
            for col in x..(x + w).min(self.cols) {
                self.put(col, row, ' ', Style::default());
            }
        }
    }

    /// The text of a row.
    #[cfg(test)]
    pub fn row_text(&self, y: usize) -> String {
        (0..self.cols)
            .filter_map(|x| self.get(x, y).map(|c| c.ch))
            .filter(|&c| c != '\0')
            .collect::<String>()
            .trim_end()
            .to_string()
    }
}

/// Columns a string takes.
pub fn width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// `s`, or as much of it as fits in `max` columns with a `…` at the end.
/// Control characters are dropped: file and branch names come from outside.
pub fn fit(s: &str, max: usize) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if width(&clean) <= max {
        return clean;
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in clean.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > max - 1 {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

/// Sends surfaces to the terminal, only the cells that differ from the last one.
pub struct Painter {
    shown: Option<Surface>,
    depth: Depth,
    buf: Vec<u8>,
}

impl Painter {
    pub fn new(depth: Depth) -> Self {
        Painter { shown: None, depth, buf: Vec::new() }
    }

    /// Send everything next time: after a resize, or when something else drew.
    pub fn forget(&mut self) {
        self.shown = None;
    }

    /// Returns how many bytes it took.
    pub fn paint(&mut self, next: &Surface, out: &mut impl Write) -> io::Result<usize> {
        self.buf.clear();
        let prev = self.shown.as_ref().filter(|p| p.cols == next.cols && p.rows == next.rows);
        if prev.is_none() {
            self.buf.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        let mut style: Option<Style> = None;
        for y in 0..next.rows {
            let mut at: Option<usize> = None;
            for x in 0..next.cols {
                let cell = next.cells[y * next.cols + x];
                let same = match prev {
                    Some(p) => p.cells[y * next.cols + x] == cell,
                    None => cell == Cell::default(),
                };
                if same || cell.ch == '\0' {
                    continue;
                }
                if at != Some(x) {
                    let _ = write!(self.buf, "\x1b[{};{}H", y + 1, x + 1);
                }
                let mut wanted = cell.style;
                if let Some(now) = style.filter(|_| cell.ch == ' ' && !wanted.reverse) {
                    // Of a blank, only its ground is seen.
                    wanted = Style { bg: wanted.bg, reverse: false, ..now };
                }
                change_style(&mut self.buf, style, wanted, self.depth);
                style = Some(wanted);
                let mut utf = [0u8; 4];
                self.buf.extend_from_slice(cell.ch.encode_utf8(&mut utf).as_bytes());
                at = Some(x + cell.ch.width().unwrap_or(1).max(1));
            }
        }
        if !self.buf.is_empty() {
            out.write_all(b"\x1b[?2026h")?;
            out.write_all(&self.buf)?;
            out.write_all(b"\x1b[0m\x1b[?2026l")?;
            out.flush()?;
        }
        self.shown = Some(next.clone());
        Ok(self.buf.len())
    }
}

/// Go from one style to another, saying only what is different: a screen full of
/// light is mostly this.
fn change_style(buf: &mut Vec<u8>, from: Option<Style>, to: Style, depth: Depth) {
    let known = from.filter(|f| (f.bold, f.dim, f.reverse) == (to.bold, to.dim, to.reverse));
    let mut codes = String::new();
    if known.is_none() {
        codes.push('0');
        for (on, code) in [(to.bold, ";1"), (to.dim, ";2"), (to.reverse, ";7")] {
            codes += if on { code } else { "" };
        }
    }
    let (fg, bg) = known.map_or((Ink::Default, Ink::Default), |f| (f.fg, f.bg));
    for (from, to, base) in [(fg, to.fg, 38), (bg, to.bg, 48)] {
        if from != to && depth > Depth::None {
            codes += if codes.is_empty() { "" } else { ";" };
            codes += &code(to, depth, base);
        }
    }
    if !codes.is_empty() {
        let _ = write!(buf, "\x1b[{codes}m");
    }
}

fn code(ink: Ink, depth: Depth, base: u8) -> String {
    match (ink, depth) {
        (Ink::Ansi(n), _) if n < 8 => format!("{}", base - 8 + n),
        (Ink::Ansi(n), _) => format!("{}", base + 52 + (n & 7)),
        (Ink::Rgb(r, g, b), Depth::True) => format!("{base};2;{r};{g};{b}"),
        (Ink::Rgb(r, g, b), Depth::Ansi256) => format!("{base};5;{}", to_256(r, g, b)),
        // The theme picks from the 16 itself; a stray Rgb is left plain.
        _ => format!("{}", base + 1),
    }
}

/// Nearest entry of the 256-colour cube or its grey ramp.
pub fn to_256(r: u8, g: u8, b: u8) -> u8 {
    const STEPS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| (0..6).min_by_key(|&i| (STEPS[i] - v as i32).abs()).unwrap_or(0);
    let dist = |x: [i32; 3]| {
        (x[0] - r as i32).pow(2) + (x[1] - g as i32).pow(2) + (x[2] - b as i32).pow(2)
    };
    let (ri, gi, bi) = (near(r), near(g), near(b));
    let cube = [STEPS[ri], STEPS[gi], STEPS[bi]];
    let avg = (r as i32 + g as i32 + b as i32) / 3;
    let gray_i = ((avg - 8) / 10).clamp(0, 23);
    let gray = [8 + gray_i * 10; 3];
    if dist(gray) < dist(cube) {
        232 + gray_i as u8
    } else {
        (16 + 36 * ri + 6 * gi + bi) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_counts_columns_and_drops_escapes() {
        assert_eq!(fit("checkout", 8), "checkout");
        assert_eq!(fit("checkout", 5), "chec…");
        assert_eq!(fit("日本語", 5), "日本…");
        assert_eq!(fit("a\x1b[31mb", 10), "a[31mb");
    }

    #[test]
    fn paint_sends_only_the_difference() {
        let mut p = Painter::new(Depth::True);
        let mut a = Surface::new(20, 3);
        a.text(0, 0, 20, "hello", Style::default());
        p.paint(&a, &mut Vec::new()).unwrap();
        let mut out = Vec::new();
        p.paint(&a, &mut out).unwrap();
        assert!(out.is_empty());
        a.text(1, 0, 1, "a", Style::default());
        p.paint(&a, &mut out).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("\x1b[1;2H") && s.contains('a') && !s.contains("ello"));
    }

    #[test]
    fn wide_characters_keep_both_halves() {
        let mut s = Surface::new(6, 1);
        s.text(0, 0, 6, "日本", Style::default());
        assert_eq!(s.row_text(0), "日本");
        s.put(1, 0, 'x', Style::default());
        assert_eq!(s.row_text(0), " x本");
    }
}
