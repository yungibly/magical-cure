//! Lightweight truecolor cell canvas with kirakira half-block shader blitting.

use crate::kirakira::math::mix;
use crate::kirakira::render::{tonemap, Frame};
use crate::kirakira::scenes::Glyph;

pub type Rgb = [u8; 3];

pub mod theme {
    use super::Rgb;

    pub const BG_DEEP: Rgb = [17, 12, 29];
    pub const BG_PANEL: Rgb = [25, 18, 43];
    pub const BG_HEADER: Rgb = [22, 15, 38];
    pub const BG_SEL: Rgb = [56, 30, 84];
    pub const BG_PILL: Rgb = [42, 28, 66];
    pub const BG_MODAL: Rgb = [28, 19, 48];

    pub const BORDER: Rgb = [104, 72, 148];
    pub const BORDER_SOFT: Rgb = [64, 46, 98];
    pub const BORDER_FOCUS: Rgb = [255, 128, 202];
    pub const BORDER_WARN: Rgb = [255, 196, 108];

    pub const TEXT: Rgb = [247, 240, 255];
    pub const TEXT_SUB: Rgb = [188, 172, 218];
    pub const TEXT_DIM: Rgb = [118, 104, 150];

    pub const PINK: Rgb = [255, 126, 200];
    pub const HOT_PINK: Rgb = [255, 82, 164];
    pub const GOLD: Rgb = [255, 214, 114];
    pub const PEACH: Rgb = [255, 174, 126];
    pub const MINT: Rgb = [120, 242, 198];
    pub const SKY: Rgb = [136, 214, 255];
    pub const LILAC: Rgb = [196, 152, 255];
    pub const CORAL: Rgb = [255, 126, 138];
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub dim: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            ch: ' ',
            fg: theme::TEXT,
            bg: theme::BG_DEEP,
            bold: false,
            dim: false,
        }
    }
}

pub struct Canvas {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
}

impl Canvas {
    pub fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Canvas {
            cols,
            rows,
            cells: vec![Cell::default(); cols * rows],
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if self.cols != cols || self.rows != rows {
            self.cols = cols;
            self.rows = rows;
            self.cells = vec![Cell::default(); cols * rows];
        }
    }

    pub fn clear(&mut self, bg: Rgb) {
        for c in &mut self.cells {
            *c = Cell {
                ch: ' ',
                fg: theme::TEXT,
                bg,
                bold: false,
                dim: false,
            };
        }
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, ch: char, fg: Rgb, bg: Rgb, bold: bool, dim: bool) {
        if x < self.cols && y < self.rows {
            self.cells[y * self.cols + x] = Cell { ch, fg, bg, bold, dim };
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, bg: Rgb) {
        let x1 = (x + w).min(self.cols);
        let y1 = (y + h).min(self.rows);
        for row in y..y1 {
            let base = row * self.cols;
            for col in x..x1 {
                self.cells[base + col] = Cell {
                    ch: ' ',
                    fg: theme::TEXT,
                    bg,
                    bold: false,
                    dim: false,
                };
            }
        }
    }

    pub fn hline(&mut self, x: usize, y: usize, w: usize, fg: Rgb, bg: Rgb) {
        let x1 = (x + w).min(self.cols);
        for col in x..x1 {
            self.put(col, y, '\u{2500}', fg, bg, false, false); // ─
        }
    }

    /// Draw single-line text clipped cleanly to `max_w` cells with ellipsis if truncated.
    pub fn text(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        s: &str,
        fg: Rgb,
        bg: Rgb,
        bold: bool,
        dim: bool,
    ) -> usize {
        if max_w == 0 || y >= self.rows || x >= self.cols {
            return 0;
        }
        let max_w = max_w.min(self.cols - x);
        let chars: Vec<char> = s.chars().collect();
        let len = chars.len();
        if len <= max_w {
            for (i, ch) in chars.into_iter().enumerate() {
                let ch = if ch.is_control() { ' ' } else { ch };
                self.put(x + i, y, ch, fg, bg, bold, dim);
            }
            len
        } else {
            let keep = max_w.saturating_sub(1);
            for (i, &ch) in chars.iter().take(keep).enumerate() {
                let ch = if ch.is_control() { ' ' } else { ch };
                self.put(x + i, y, ch, fg, bg, bold, dim);
            }
            self.put(x + keep, y, '\u{2026}', fg, bg, bold, dim); // …
            max_w
        }
    }

    /// Right-aligned single-line text inside a `w`-wide span starting at `x`.
    pub fn text_right(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        s: &str,
        fg: Rgb,
        bg: Rgb,
        bold: bool,
        dim: bool,
    ) {
        let len = s.chars().count();
        if len >= w {
            self.text(x, y, w, s, fg, bg, bold, dim);
        } else {
            self.text(x + (w - len), y, len, s, fg, bg, bold, dim);
        }
    }

    /// Draw a subtle rounded box (used for Cure Brooch card & floating Modals).
    pub fn draw_box(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        title: &str,
        right_title: &str,
        border_fg: Rgb,
        title_fg: Rgb,
        bg: Rgb,
    ) {
        if w < 2 || h < 2 {
            return;
        }
        self.fill_rect(x, y, w, h, bg);
        let x1 = x + w - 1;
        let y1 = y + h - 1;

        self.put(x, y, '\u{256d}', border_fg, bg, false, false);  // ╭
        self.put(x1, y, '\u{256e}', border_fg, bg, false, false); // ╮
        self.put(x, y1, '\u{2570}', border_fg, bg, false, false); // ╰
        self.put(x1, y1, '\u{256f}', border_fg, bg, false, false); // ╯

        for col in (x + 1)..x1 {
            self.put(col, y, '\u{2500}', border_fg, bg, false, false);  // ─
            self.put(col, y1, '\u{2500}', border_fg, bg, false, false); // ─
        }
        for row in (y + 1)..y1 {
            self.put(x, row, '\u{2502}', border_fg, bg, false, false);  // │
            self.put(x1, row, '\u{2502}', border_fg, bg, false, false); // │
        }

        if !title.is_empty() && w > 4 {
            let label = format!(" {title} ");
            self.text(x + 2, y, w - 4, &label, title_fg, bg, true, false);
        }
        if !right_title.is_empty() && w > 6 {
            let label = format!(" {right_title} ");
            let rlen = label.chars().count();
            let avail = w.saturating_sub(4);
            if rlen < avail {
                self.text(x1 - 1 - rlen, y, rlen, &label, theme::TEXT_SUB, bg, false, false);
            }
        }
    }

    /// Draw a sleek horizontal gauge bar (`━` filled, `─` unfilled).
    pub fn draw_bar(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        ratio: f32,
        fill_fg: Rgb,
        empty_fg: Rgb,
        bg: Rgb,
    ) {
        if w == 0 {
            return;
        }
        let ratio = ratio.clamp(0.0, 1.0);
        let filled = (ratio * w as f32).round() as usize;
        for i in 0..w {
            if i < filled {
                self.put(x + i, y, '\u{2501}', fill_fg, bg, true, false); // ━
            } else {
                self.put(x + i, y, '\u{2500}', empty_fg, bg, false, false); // ─
            }
        }
    }

    /// Draw a solid progress bar for active background purification.
    pub fn draw_progress(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        ratio: f32,
        fill_fg: Rgb,
        empty_fg: Rgb,
        bg: Rgb,
    ) {
        if w == 0 {
            return;
        }
        let ratio = ratio.clamp(0.0, 1.0);
        let filled = (ratio * w as f32).round() as usize;
        for i in 0..w {
            if i < filled {
                self.put(x + i, y, '\u{2588}', fill_fg, bg, false, false); // █
            } else {
                self.put(x + i, y, '\u{2591}', empty_fg, bg, false, false); // ░
            }
        }
    }

    /// Draw a miniature RAM growth sparkline (left-filled with subtle dots for short histories).
    pub fn draw_sparkline(&mut self, x: usize, y: usize, w: usize, data: &[u64], fg: Rgb, bg: Rgb) {
        const BLOCKS: [char; 8] = [
            '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}', '\u{2587}', '\u{2588}',
        ];
        if w == 0 || data.is_empty() {
            return;
        }
        let slice = if data.len() > w {
            &data[data.len() - w..]
        } else {
            data
        };
        let min_v = slice.iter().copied().min().unwrap_or(0);
        let max_v = slice.iter().copied().max().unwrap_or(1);
        let span = max_v.saturating_sub(min_v);
        for i in 0..w {
            if i < slice.len() {
                let val = slice[i];
                let idx = if span == 0 {
                    2
                } else {
                    (((val - min_v) as f64 / span as f64) * 7.0).round() as usize
                };
                self.put(x + i, y, BLOCKS[idx.min(7)], fg, bg, false, false);
            } else {
                self.put(x + i, y, '\u{00b7}', theme::BORDER_SOFT, bg, false, false); // ·
            }
        }
    }

    /// Blit a kirakira shader `Frame` and overlay `Glyph`s into a sub-rectangle of the canvas.
    pub fn blit_shader(&mut self, ox: usize, oy: usize, frame: &Frame, glyphs: &[Glyph]) {
        let (cols, rows) = (frame.cols, frame.rows);
        let mut gmap: Vec<Option<&Glyph>> = vec![None; cols * rows];
        for g in glyphs {
            if g.col < cols && g.row < rows {
                gmap[g.row * cols + g.col] = Some(g);
            }
        }
        for r in 0..rows {
            if oy + r >= self.rows {
                break;
            }
            for c in 0..cols {
                if ox + c >= self.cols {
                    break;
                }
                let top = frame.px[(2 * r) * cols + c];
                let bot = frame.px[(2 * r + 1) * cols + c];
                if let Some(g) = gmap[r * cols + c] {
                    let back = (top + bot) * (0.5 * g.shade);
                    let bg = tonemap(back);
                    let fg = tonemap(mix(back, g.color, g.alpha));
                    self.put(ox + c, oy + r, g.ch, fg, bg, true, false);
                } else {
                    let (t8, b8) = (tonemap(top), tonemap(bot));
                    if t8 == b8 {
                        self.put(ox + c, oy + r, ' ', t8, b8, false, false);
                    } else {
                        self.put(ox + c, oy + r, '\u{2580}', t8, b8, false, false); // ▀
                    }
                }
            }
        }
    }

    /// Dim background behind a floating modal so the modal pops cleanly.
    pub fn dim_backdrop(&mut self) {
        for cell in &mut self.cells {
            cell.fg = [cell.fg[0] / 2, cell.fg[1] / 2, cell.fg[2] / 2];
            cell.bg = [
                (cell.bg[0] as u16 * 6 / 10) as u8,
                (cell.bg[1] as u16 * 6 / 10) as u8,
                (cell.bg[2] as u16 * 6 / 10) as u8,
            ];
            cell.bold = false;
        }
    }

    /// Encode the full canvas into a synchronized-update truecolor ANSI stream.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(b"\x1b[?2026h\x1b[0m");
        let mut cur_fg: Option<Rgb> = None;
        let mut cur_bg: Option<Rgb> = None;
        let mut cur_bold = false;
        let mut cur_dim = false;
        let mut utf = [0u8; 4];

        for r in 0..self.rows {
            out.extend_from_slice(b"\x1b[");
            push_num(out, r + 1);
            out.extend_from_slice(b";1H");
            let base = r * self.cols;
            for c in 0..self.cols {
                let cell = self.cells[base + c];
                if cell.bold != cur_bold || cell.dim != cur_dim {
                    out.extend_from_slice(b"\x1b[0m");
                    cur_fg = None;
                    cur_bg = None;
                    if cell.bold {
                        out.extend_from_slice(b"\x1b[1m");
                    }
                    if cell.dim {
                        out.extend_from_slice(b"\x1b[2m");
                    }
                    cur_bold = cell.bold;
                    cur_dim = cell.dim;
                }
                if cur_fg != Some(cell.fg) {
                    push_rgb(out, b"\x1b[38;2;", cell.fg);
                    cur_fg = Some(cell.fg);
                }
                if cur_bg != Some(cell.bg) {
                    push_rgb(out, b"\x1b[48;2;", cell.bg);
                    cur_bg = Some(cell.bg);
                }
                out.extend_from_slice(cell.ch.encode_utf8(&mut utf).as_bytes());
            }
        }
        out.extend_from_slice(b"\x1b[0m\x1b[?2026l");
    }
}

#[inline]
fn push_rgb(out: &mut Vec<u8>, prefix: &[u8], c: Rgb) {
    out.extend_from_slice(prefix);
    push_num(out, c[0] as usize);
    out.push(b';');
    push_num(out, c[1] as usize);
    out.push(b';');
    push_num(out, c[2] as usize);
    out.push(b'm');
}

#[inline]
fn push_num(out: &mut Vec<u8>, mut n: usize) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}
