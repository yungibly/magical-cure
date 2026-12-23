//! The heart in the corner, and the second of sparkle when something is cleared.
//!
//! Everything here is a function of what happened and what time it is: no clock
//! and no chance, so that any moment can be drawn again. Effects are drawn last,
//! over a finished screen, and leave nothing behind.

use super::surface::{Cell, Depth, Ink, Style, Surface};
use super::theme::Theme;

/// Where the finish may shine.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// All running effects, and how full the heart is.
pub struct Magic {
    calm: bool,
    rows: Glide,
    beat: Option<f64>,
    clearings: Vec<Clearing>,
    finish: Option<(Area, f64)>,
}

/// How many of its six rows of pixels are full, counted from the tip.
struct Glide {
    from: f32,
    to: f32,
    since: f64,
}

struct Clearing {
    cells: Vec<Cell>,
    x: usize,
    y: usize,
    start: f64,
}

const WHOLE: f32 = 6.0;
const GLIDE: f64 = 0.4;
const BEAT: f64 = 0.7;
/// How long the light needs to cross a row, and how long a letter then lasts.
const CROSS: f64 = 0.26;
const LETTER: f64 = 0.2;
const FINISH: f64 = 1.2;
const TWINKLE: f64 = 0.4;

impl Magic {
    pub fn new(calm: bool) -> Self {
        let rows = Glide { from: -1.0, to: -1.0, since: 0.0 };
        Magic { calm, rows, beat: None, clearings: Vec::new(), finish: None }
    }

    /// How much of the heart is full, 0.0 to 1.0. The first level is simply
    /// there; later ones glide. Becoming whole ends in a beat.
    pub fn set_level(&mut self, level: f32, now: f64) {
        let rows = rows_for(level);
        if rows == self.rows.to {
            return;
        }
        let first = self.rows.to < 0.0;
        let from = if first || self.calm { rows } else { self.rows.at(now) };
        self.rows = Glide { from, to: rows, since: now };
        self.beat = None;
        if rows == WHOLE && !first {
            self.beat(now + GLIDE);
            self.wait_for_ring(now);
        }
    }

    /// One soft beat with a glint.
    pub fn beat(&mut self, now: f64) {
        if !self.calm {
            self.beat = Some(now);
        }
    }

    /// Turn a row into light. `cells` is the row as it was on screen at `x`, `y`,
    /// which the view must leave empty from now on. Returns when the gap can close.
    /// Several rows a few hundredths of a second apart make a wave; a row whose
    /// time has not come yet is drawn as it was.
    pub fn dissolve(&mut self, cells: Vec<Cell>, x: usize, y: usize, now: f64) -> f64 {
        if self.calm {
            return now;
        }
        self.clearings.retain(|c| now < c.start + CROSS + LETTER);
        self.clearings.push(Clearing { cells, x, y, start: now });
        now + CROSS + LETTER
    }

    /// The list has moved: rows on their way out are no longer where they were.
    pub fn forget_rows(&mut self) {
        self.clearings.clear();
    }

    /// The light of a whole sweep, from the middle of `area`. It waits until the
    /// last row is on its way out.
    pub fn finish(&mut self, area: Area, now: f64) {
        if !self.calm {
            let last = self.clearings.iter().map(|c| c.start + CROSS / 2.0).fold(now, f64::max);
            self.finish = Some((area, last));
            self.wait_for_ring(now);
        }
    }

    /// A beat that is still to come happens when the light of the finish arrives.
    fn wait_for_ring(&mut self, now: f64) {
        if let (Some(beat), Some((_, start))) = (self.beat, self.finish) {
            if beat > now {
                self.beat = Some(beat.max(start + 0.5));
            }
        }
    }

    /// Is another frame needed? Draw once more after this turns false.
    pub fn is_moving(&self, now: f64) -> bool {
        !self.calm
            && (now < self.rows.since + GLIDE
                || self.beat.is_some_and(|b| now < b + BEAT)
                || self.clearings.iter().any(|c| now < c.start + CROSS + LETTER)
                || self.finish.is_some_and(|(_, start)| now < start + FINISH))
    }

    /// The mark of a row that is being cleared. That can take a while, so it
    /// twinkles.
    pub fn mark(&self, now: f64) -> char {
        if self.calm || (now / TWINKLE) as i64 % 2 == 0 { '✦' } else { '✧' }
    }

    /// The heart, 7 columns by 3 rows.
    pub fn draw_heart(&self, s: &mut Surface, theme: &Theme, x: usize, y: usize, now: f64) {
        let rows = self.rows.at(now).max(0.0);
        if theme.depth < Depth::Ansi256 {
            return plain_heart(s, theme, x, y, rows as i32);
        }
        let l = Light::of(theme);
        let beat = self.beat.map_or(-1.0, |b| (now - b) as f32);
        let pulse =
            if beat < 0.0 { 0.0 } else { step(0.0, 0.09, beat) * (1.0 - step(0.12, 0.6, beat)) };
        let sheen = mix1(-3.0, 13.0, step(0.05, 0.5, beat));

        let pixel = |px: i32, py: i32| -> Option<Rgb> {
            let tone = tone(px, py);
            if tone == b' ' {
                // Light around the heart while it beats.
                let near = (-1..=1).any(|d| in_heart(px + d, py) || in_heart(px, py + d));
                return (near && pulse > 0.02).then(|| mix(l.ground, l.glow, 0.2 * pulse));
            }
            let wet = (rows - (5 - py) as f32).clamp(0.0, 1.0);
            let empty = mix(l.ground, l.rose, if is_edge(px, py) { 0.42 } else { 0.08 });
            let surface = rows < 5.5 && (6.0 - rows).floor() as i32 == py;
            let color = match tone {
                b'h' => mix(l.rose, l.white, 0.8),
                b'l' => mix(l.rose, l.white, 0.35),
                b'd' => mix(l.rose, l.deep, 0.5),
                _ if surface => mix(l.rose, l.white, 0.3),
                _ => l.rose,
            };
            let mut c = mix(empty, color, wet);
            c = if l.paper { mix(c, l.glow, 0.5 * pulse) } else { mix(c, l.white, 0.22 * pulse) };
            let band = 1.0 - ((px + py) as f32 - sheen).abs() / 1.3;
            if beat > 0.0 && band > 0.0 {
                c = mix(c, l.white, 0.85 * band);
            }
            Some(c)
        };
        if (0.18..0.6).contains(&beat) {
            let a = ((beat - 0.18) / 0.42 * std::f32::consts::PI).sin();
            let ch = if a > 0.55 { '✦' } else { '·' };
            if s.get(x + 7, y).is_some_and(|c| c.ch == ' ') {
                s.put(x + 7, y, ch, Style::fg(ink(l.lit(l.ground, a))));
            }
        }
        for row in -1..=3 {
            for col in -1..=7 {
                let (up, down) = (pixel(col, row * 2), pixel(col, row * 2 + 1));
                let (cx, cy) = (x as i32 + col, y as i32 + row);
                if cx >= 0 && cy >= 0 {
                    half(s, cx as usize, cy as usize, up, down);
                }
            }
        }
    }

    /// Everything that passes: draw it over the finished screen, and over it only
    /// what must not be touched. The finish lights up all of the surface.
    pub fn draw_effects(&self, s: &mut Surface, theme: &Theme, now: f64) {
        for c in &self.clearings {
            let t = now - c.start;
            if t < CROSS + LETTER {
                c.draw(s, theme, t as f32);
            }
        }
        if let Some((area, start)) = self.finish {
            let t = now - start;
            if theme.depth >= Depth::Ansi256 && (0.0..FINISH).contains(&t) {
                draw_finish(s, &Light::of(theme), area, t as f32);
            }
        }
    }
}

impl Glide {
    fn at(&self, now: f64) -> f32 {
        mix1(self.from, self.to, step(0.0, GLIDE as f32, (now - self.since) as f32))
    }
}

// The heart. h, l: light falling in from the upper left; d: shade.
const HEART: [&[u8; 7]; 6] = [
    b" rr rr ", //
    b"rhlrrrd", b"rlrrrrd", b" rrrrd ", b"  rrd  ", b"   d   ",
];

/// Full rows for a level: whole pixels, so that the heart is sharp when it rests.
/// Something left behind never looks like nothing left behind.
fn rows_for(level: f32) -> f32 {
    if level <= 0.0 {
        return 0.0;
    }
    if level >= 1.0 {
        return WHOLE;
    }
    // How much of the heart's area lies in its lowest 1, 2, ... 5 rows.
    let area = [0.04, 0.15, 0.33, 0.59, 0.85f32];
    let off = |i: &usize| (area[*i] - level).abs();
    (0..5).min_by(|a, b| off(a).total_cmp(&off(b))).unwrap_or(0) as f32 + 1.0
}

fn tone(x: i32, y: i32) -> u8 {
    if (0..7).contains(&x) && (0..6).contains(&y) {
        HEART[y as usize][x as usize]
    } else {
        b' '
    }
}

fn in_heart(x: i32, y: i32) -> bool {
    tone(x, y) != b' '
}

fn is_edge(x: i32, y: i32) -> bool {
    !(in_heart(x - 1, y) && in_heart(x + 1, y) && in_heart(x, y - 1) && in_heart(x, y + 1))
}

/// Without enough colours: an outline that fills up.
fn plain_heart(s: &mut Surface, theme: &Theme, x: usize, y: usize, rows: i32) {
    // The rows whose filling cannot be told from the outline are left out.
    let rows = if (1..6).contains(&rows) { rows.clamp(2, 4) } else { rows };
    for row in 0..3 {
        for col in 0..7 {
            let full = |py: i32| in_heart(col, py) && py >= 6 - rows;
            let on = |py: i32| full(py) || (in_heart(col, py) && is_edge(col, py));
            let ch = match (on(row * 2), on(row * 2 + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                _ => continue,
            };
            let style = if full(row * 2) || full(row * 2 + 1) { theme.rose } else { theme.faint };
            s.put(x + col as usize, y + row as usize, ch, style);
        }
    }
}

impl Clearing {
    fn draw(&self, s: &mut Surface, theme: &Theme, t: f32) {
        let Some(first) = self.cells.iter().position(|c| c.ch != ' ') else { return };
        let last = self.cells.iter().rposition(|c| c.ch != ' ').unwrap_or(first);
        if theme.depth < Depth::Ansi256 {
            if t < 0.15 {
                for (i, c) in self.cells.iter().enumerate() {
                    if let Some(cell) = s.get_mut(self.x + i, self.y) {
                        *cell = *c;
                        cell.style.dim |= t >= 0.0;
                    }
                }
            }
            return;
        }
        let l = Light::of(theme);
        let span = (last - first) as f32 + 1.0;
        let since =
            |i: usize| t - ((i as f32 - first as f32) / span).clamp(0.0, 1.0) * CROSS as f32;
        for (i, c) in self.cells.iter().enumerate() {
            let since = since(i);
            let inside = (first..=last).contains(&i);
            // The light: a thin bright line with a short tail, and a little glow.
            let (mut tail, mut glow) = (0.0, 0.0);
            if inside && since >= 0.0 {
                tail = (-since / 0.03).exp();
            }
            if inside && !l.few {
                glow = step(-0.012, 0.012, since) * (-since.max(0.0) / 0.04).exp();
            }
            let own = tone_of(c.style.bg, l.ground);
            let bg = mix(mix(own, l.ground, step(0.0, 0.06, since)), l.glow, 0.2 * glow);
            let plain = c.style.bg == Ink::Default && glow < 0.03 || since > 0.12;
            let mut style = Style::default().on(if plain { Ink::Default } else { ink(bg) });
            let mut ch = c.ch;
            let blank = |i: usize| self.cells.get(i).is_none_or(|c| c.ch == ' ');
            if ch == ' ' && tail > 0.08 && blank(i.wrapping_sub(1)) && blank(i + 1) {
                ch = '─';
                style.fg = ink(l.lit(bg, tail));
            } else if ch != ' ' {
                let own = tone_of(c.style.fg, l.text);
                let own = if c.style.dim { mix(l.ground, own, 0.6) } else { own };
                style.bold = c.style.bold;
                style.fg = ink(mix(
                    mix(own, l.bright, step(-0.02, 0.01, since)),
                    bg,
                    step(0.03, 0.1, since),
                ));
                if since > 0.1 {
                    ch = ' ';
                }
            }
            let x = self.x + i;
            if c.ch == '\0' {
                // The second half of a wide letter goes with the first.
                let first = s.get(x.wrapping_sub(1), self.y).copied();
                let there = first.filter(|f| i > 0 && f.ch == self.cells[i - 1].ch);
                if let (Some(first), Some(cell)) = (there, s.get_mut(x, self.y)) {
                    *cell = Cell { ch: '\0', ..first };
                }
            } else if ch != ' ' || !plain {
                s.put(x, self.y, ch, style);
            }
        }
        // What is left of the letters: one in five, so that each has room.
        for i in (first..=last).step_by(5) {
            let h = hash(i as u32, self.y as u32);
            let i = i + (h * 5.0) as usize;
            let age = (since(i) - 0.04) / (LETTER as f32 - 0.04);
            if !(0.0..1.0).contains(&age) || self.cells.get(i).is_none_or(|c| c.ch == ' ') {
                continue;
            }
            let h = hash(i as u32, 77 + self.y as u32);
            let looks = if h < 0.4 { ['✦', '✧', '·'] } else { ['✧', '·', '˚'] };
            let x = self.x + i + (age * 3.0 * h) as usize;
            let bg = s.get(x, self.y).map_or(Ink::Default, |c| c.style.bg);
            let fg = mix(mix(l.bright, l.rose, age), l.ground, step(0.5, 1.0, age));
            s.put(x, self.y, looks[(age * 3.0) as usize], Style::fg(ink(fg)).on(bg));
        }
    }
}

/// Sparkles around the finish: right and up from its middle, in heart heights,
/// and how far their rays reach. The small ones are characters.
const STARS: [(f32, f32, f32); 4] =
    [(0.88, 0.40, 6.0), (-0.84, -0.33, 5.0), (1.12, -0.32, 3.5), (-1.08, 0.36, 3.5)];
const GLINTS: [(f32, f32); 10] = [
    (-0.68, 0.08),
    (0.70, -0.10),
    (-1.30, -0.04),
    (1.36, 0.12),
    (0.44, -0.46),
    (-0.40, -0.52),
    (0.66, 0.60),
    (-0.62, 0.56),
    (1.55, -0.48),
    (-1.50, 0.52),
];

/// A heart of light opens in the middle of the list, two lights run down its
/// sides, and a ring goes out from it over the whole screen, lighting sparkles on
/// its way.
fn draw_finish(s: &mut Surface, l: &Light, area: Area, t: f32) {
    if area.w < 12 || area.h < 4 {
        return;
    }
    let (w, h) = (area.w as f32, area.h as f32 * 2.0);
    let (cx, cy) = (area.x as f32 + w / 2.0, area.y as f32 * 2.0 + h / 2.0);
    let size = (h * 0.76).min(w * 0.6);
    let open = 1.0 - (1.0 - (t / 0.4).clamp(0.0, 1.0)).powi(3);
    let scale = size * (0.1 + 0.9 * open + 0.05 * t);
    let body = step(0.0, 0.1, t) * (1.0 - step(0.5, 0.95, t));
    let speed = size * 3.0;
    let ring_at = (t - 0.24) * speed;
    let ring = step(0.24, 0.3, t) * (1.0 - step(0.3, 0.95, t));

    let twinkle = |x: f32, y: f32| {
        let born = 0.24 + sd_heart(x, y + 0.55).max(0.0) * size / speed;
        let age = (t - born) / 0.42;
        step(0.0, 0.3, age) * (1.0 - step(0.35, 1.0, age))
    };
    let place = |x: f32, y: f32| ((cx + x * size).floor(), (cy - y * size).floor());
    for (i, (x, y)) in GLINTS.into_iter().enumerate() {
        let a = twinkle(x, y);
        let (px, py) = place(x, y);
        if a < 0.05 || px < 0.0 || py < 0.0 {
            continue;
        }
        let (px, py) = (px as usize, py as usize / 2);
        let free = |x: usize| s.get(x, py).is_some_and(|c| c.ch == ' ');
        if free(px) && free(px + 1) && free(px.wrapping_sub(1)) {
            let ch = if a < 0.4 { '·' } else { ['✦', '✧'][i % 2] };
            s.put(px, py, ch, Style::fg(ink(l.lit(l.ground, a))));
        }
    }
    let stars = STARS.map(|(x, y, len)| {
        let a = twinkle(x, y);
        let (px, py) = place(x, y);
        (px, py, len * size / 32.0 * a, a)
    });

    let soft = if l.few { 0.0 } else { 1.0 };
    let shade = |px: f32, py: f32| -> f32 {
        let (hx, hy) = ((px + 0.5 - cx) / scale, (cy - py - 0.5) / scale);
        let d = sd_heart(hx, hy + 0.55) * scale;
        let mut lit = 0.0;
        if d < size * 0.6 {
            // 0 between the lobes, 1 at the tip.
            let along = hx.abs().atan2(hy) / std::f32::consts::PI;
            let left = 1.0 - step(0.55 + 0.3 * along, 0.8 + 0.3 * along, t);
            let runner = (-((along - (t - 0.12) * 2.2) * 7.0).powi(2)).exp();
            let rim = left * (0.6 + 0.4 * runner);
            let line = (1.05 - d.abs()).clamp(0.0, 1.0);
            lit += rim * line + soft * 0.2 * left * (-d.abs() / (size * 0.09)).exp();
            if d < 0.5 {
                lit += soft * body * (0.2 + 0.16 * hy);
            }
        }
        if d > 0.0 && ring > 0.0 {
            let r = d - ring_at;
            lit += ring * 0.36 * (1.0 - r.abs() / 1.4).max(0.0);
            if r < 0.0 {
                lit += ring * soft * 0.2 * (r / (size * 0.12)).exp();
            }
        }
        for &(sx, sy, len, a) in &stars {
            let (dx, dy) = ((px - sx).abs(), (py - sy).abs());
            if a > 0.0 && (dx == 0.0 || dy == 0.0) {
                lit += a * (1.0 - (dx + dy) / (len + 1.0)).max(0.0).powf(1.4);
            } else if a > 0.0 && dx + dy == 2.0 && len > 2.0 {
                lit += 0.3 * a;
            }
        }
        lit
    };
    let least = if l.few { 0.2 } else { 0.01 };
    for y in 0..s.rows {
        for x in 0..s.cols {
            let a = shade(x as f32, y as f32 * 2.0);
            let b = shade(x as f32, y as f32 * 2.0 + 1.0);
            if a.max(b) < least {
                continue;
            }
            let Some(cell) = s.get_mut(x, y) else { continue };
            let base = tone_of(cell.style.bg, l.ground);
            match cell.ch {
                ' ' => {
                    // In steps too small to see: it halves what has to be sent.
                    let even = |light: f32| (light * 64.0).round() / 64.0;
                    let pixel = |light: f32| (light >= least).then(|| l.lit(base, even(light)));
                    match (pixel(a), pixel(b)) {
                        (Some(a), Some(b)) if a == b => s.put(x, y, ' ', Style::default().on(ink(a))),
                        (a, b) => half(s, x, y, a, b),
                    }
                }
                '▀' | '▄' | '█' => {}
                _ if l.few => {}
                _ => {
                    // Text stays readable: the light behind it is held back, and
                    // shines on the letters instead.
                    let light = (a + b) / 2.0;
                    cell.style.bg = ink(l.lit(base, light.min(0.3)));
                    cell.style.fg =
                        ink(mix(tone_of(cell.style.fg, l.text), l.bright, light.min(0.7)));
                }
            }
        }
    }
}

/// Signed distance to a heart with its tip at the origin, about 1.1 high and 1.2
/// wide. By Inigo Quilez.
fn sd_heart(x: f32, y: f32) -> f32 {
    let x = x.abs();
    if x + y > 1.0 {
        return (x - 0.25).hypot(y - 0.75) - std::f32::consts::SQRT_2 / 4.0;
    }
    let m = 0.5 * (x + y).max(0.0);
    let a = x * x + (y - 1.0) * (y - 1.0);
    let b = (x - m) * (x - m) + (y - m) * (y - m);
    a.min(b).sqrt() * (x - y).signum()
}

type Rgb = [f32; 3];

/// What light looks like here: on a dark ground it glows, on a light one it is
/// watercolour.
struct Light {
    ground: Rgb,
    text: Rgb,
    rose: Rgb,
    deep: Rgb,
    bright: Rgb,
    white: Rgb,
    glow: Rgb,
    paper: bool,
    /// Only 256 colours: no soft light, it would turn into grey bands.
    few: bool,
}

impl Light {
    fn of(theme: &Theme) -> Self {
        let (r, g, b) = theme.ground;
        let ground = [r as f32, g as f32, b as f32];
        let text = tone_of(
            theme.text.fg,
            if theme.light { [40.0, 42.0, 50.0] } else { [220.0, 222.0, 228.0] },
        );
        let rose = match (theme.depth, theme.light) {
            (Depth::True, _) => tone_of(theme.rose.fg, [232.0, 131.0, 155.0]),
            (_, false) => [255.0, 135.0, 175.0],
            (_, true) => [215.0, 95.0, 135.0],
        };
        let deep = [rose[0] * 0.78, rose[1] * 0.62, rose[2] * 0.8];
        let deep = if theme.depth == Depth::True { deep } else { [175.0, 55.0, 95.0] };
        let white = [255.0, 244.0, 240.0];
        let bright = if theme.light { mix(rose, deep, 0.4) } else { mix(rose, white, 0.8) };
        // Mixed into a dark ground, rose turns grey unless it is stronger first.
        let grey = (rose[0] + rose[1] + rose[2]) / 3.0;
        let glow = rose
            .map(|v| (grey + (v - grey) * if theme.light { 1.15 } else { 1.7 }).clamp(0.0, 255.0));
        Light {
            ground,
            text,
            rose,
            deep,
            bright,
            white,
            glow,
            paper: theme.light,
            few: theme.depth < Depth::True,
        }
    }

    /// `base` with this much light on it, 0.0 to about 1.0: first colour, then
    /// brightness.
    fn lit(&self, base: Rgb, light: f32) -> Rgb {
        if self.few {
            // Entries of the 256 that make a clean scale from faint to bright.
            let scale: [Rgb; 4] = if self.paper {
                [
                    [255.0, 215.0, 215.0],
                    [255.0, 175.0, 175.0],
                    [215.0, 95.0, 135.0],
                    [175.0, 0.0, 95.0],
                ]
            } else {
                [
                    [135.0, 0.0, 95.0],
                    [215.0, 95.0, 135.0],
                    [255.0, 135.0, 175.0],
                    [255.0, 215.0, 215.0],
                ]
            };
            return scale[((light - 0.15) * 5.0).clamp(0.0, 3.0) as usize];
        }
        let color = if self.paper { light * light.sqrt() * 0.9 } else { light * 1.3 };
        mix(mix(base, self.glow, color.min(1.0)), self.bright, step(0.5, 1.0, light))
    }
}

/// Two pixels, one above the other, in a cell that has no text.
fn half(s: &mut Surface, x: usize, y: usize, up: Option<Rgb>, down: Option<Rgb>) {
    let Some(under) = s.get(x, y).filter(|c| c.ch == ' ').map(|c| c.style.bg) else { return };
    let (ch, fg, bg) = match (up, down) {
        (Some(a), Some(b)) => ('▀', a, ink(b)),
        (Some(a), None) => ('▀', a, under),
        (None, Some(b)) => ('▄', b, under),
        (None, None) => return,
    };
    s.put(x, y, ch, Style::fg(ink(fg)).on(bg));
}

fn ink(c: Rgb) -> Ink {
    Ink::Rgb(c[0].round() as u8, c[1].round() as u8, c[2].round() as u8)
}

fn tone_of(ink: Ink, default: Rgb) -> Rgb {
    match ink {
        Ink::Rgb(r, g, b) => [r as f32, g as f32, b as f32],
        _ => default,
    }
}

fn mix1(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [mix1(a[0], b[0], t), mix1(a[1], b[1], t), mix1(a[2], b[2], t)]
}

/// 0 before `a`, 1 after `b`, smooth between.
fn step(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The same pair always gives the same number in 0.0..1.0.
fn hash(a: u32, b: u32) -> f32 {
    let mut h = a.wrapping_mul(0x9e37_79b9) ^ b.wrapping_mul(0x85eb_ca6b);
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    (h ^ (h >> 15)) as f32 / 4_294_967_296.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(depth: Depth) -> Theme {
        let plain = Style::default();
        let faint = Style { dim: true, ..plain };
        let rose = match depth {
            Depth::None => plain,
            Depth::Ansi16 => Style::fg(Ink::Ansi(5)),
            _ => Style::fg(Ink::Rgb(232, 131, 155)),
        };
        let row = Ink::Rgb(54, 42, 59);
        let ground = (30, 30, 46);
        Theme {
            depth,
            light: false,
            ground,
            text: plain,
            soft: plain,
            faint,
            rose,
            amber: plain,
            row,
        }
    }

    fn cells(s: &Surface) -> Vec<Cell> {
        (0..s.rows).flat_map(|y| (0..s.cols).map(move |x| *s.get(x, y).unwrap())).collect()
    }

    fn heart(m: &Magic, depth: Depth, now: f64) -> Surface {
        let mut s = Surface::new(9, 5);
        m.draw_heart(&mut s, &theme(depth), 1, 1, now);
        s
    }

    #[test]
    fn a_heart_tells_empty_part_and_whole_apart() {
        let at = |level, depth| {
            let mut m = Magic::new(false);
            m.set_level(level, 0.0);
            assert!(!m.is_moving(1.0));
            heart(&m, depth, 1.0)
        };
        for depth in [Depth::None, Depth::Ansi16, Depth::Ansi256, Depth::True] {
            let looks = [0.0, 0.001, 0.4, 0.999, 1.0].map(|level| cells(&at(level, depth)));
            for i in 1..looks.len() {
                assert_ne!(looks[i - 1], looks[i], "{depth:?} {i}");
            }
        }
        let rows = |s: Surface| [1, 2, 3].map(|y| s.row_text(y));
        assert_eq!(rows(at(0.0, Depth::None)), [" ▄▀▀▄▀▀▄", " ▀▄   ▄▀", "   ▀▄▀"]);
        assert_eq!(rows(at(1.0, Depth::None)), [" ▄██▄██▄", " ▀█████▀", "   ▀█▀"]);
    }

    #[test]
    fn becoming_whole_ends_in_one_beat() {
        let mut m = Magic::new(false);
        m.set_level(1.0, 0.0);
        assert!(!m.is_moving(0.5), "it was whole from the start");
        m.set_level(0.5, 1.0);
        assert!(m.is_moving(1.1) && !m.is_moving(1.5));
        m.set_level(1.0, 2.0);
        assert!(m.is_moving(2.6));
        m.set_level(1.0, 2.7);
        assert!(!m.is_moving(3.2));
        assert_eq!(cells(&heart(&m, Depth::True, 3.2)), cells(&heart(&m, Depth::True, 9.0)));
    }

    #[test]
    fn a_cleared_row_dissolves_and_leaves_nothing() {
        for depth in [Depth::None, Depth::Ansi16, Depth::Ansi256, Depth::True] {
            let theme = theme(depth);
            let mut before = Surface::new(40, 3);
            before.text(2, 1, 38, "日本 fix-cart   storefront    1d", Style::default());
            let row: Vec<Cell> = (0..40).map(|x| *before.get(x, 1).unwrap()).collect();
            let mut m = Magic::new(false);
            let end = m.dissolve(row, 0, 1, 5.0);
            let frame = |now| {
                let mut s = Surface::new(40, 3);
                m.draw_effects(&mut s, &theme, now);
                assert_eq!(s.row_text(0) + &s.row_text(2), "", "it stays in its row");
                s
            };
            assert_eq!(frame(4.9).row_text(1), before.row_text(1));
            for i in 0..50 {
                let s = frame(5.0 + i as f64 / 100.0);
                for x in 0..39 {
                    let wide = "日本".contains(s.get(x, 1).unwrap().ch);
                    assert_eq!(wide, s.get(x + 1, 1).unwrap().ch == '\0');
                }
            }
            assert!(m.is_moving(end - 0.01) && !m.is_moving(end));
            assert_eq!(cells(&frame(end)), cells(&Surface::new(40, 3)));
        }
    }

    #[test]
    fn the_finish_never_covers_text() {
        let mut list = Surface::new(80, 24);
        for y in 6..20 {
            list.text(3, y, 70, "checkout-redesign   storefront   4 commits", Style::default());
        }
        let area = Area { x: 1, y: 5, w: 78, h: 16 };
        for depth in [Depth::Ansi16, Depth::Ansi256, Depth::True] {
            let mut m = Magic::new(false);
            m.finish(area, 0.0);
            let mut lit = false;
            for i in 0..=120 {
                let mut s = list.clone();
                m.draw_effects(&mut s, &theme(depth), i as f64 / 100.0);
                lit |= cells(&s) != cells(&list);
                for (was, is) in cells(&list).iter().zip(cells(&s)) {
                    assert!(was.ch == ' ' || was.ch == is.ch);
                }
                assert!(i < 115 || cells(&s) == cells(&list));
            }
            assert_eq!(lit, depth >= Depth::Ansi256);
        }
        // No room: no light, and no crash.
        let mut m = Magic::new(false);
        m.finish(Area { x: 0, y: 0, w: 0, h: 0 }, 0.0);
        m.draw_effects(&mut list, &theme(Depth::True), 0.3);
    }

    #[test]
    fn calm_means_calm() {
        let mut m = Magic::new(true);
        m.set_level(0.2, 0.0);
        m.set_level(1.0, 1.0);
        m.beat(1.0);
        assert_eq!(m.dissolve(vec![Cell { ch: 'x', ..Cell::default() }], 0, 0, 1.0), 1.0);
        m.finish(Area { x: 0, y: 0, w: 60, h: 20 }, 1.0);
        assert!(!m.is_moving(1.0));
        let mut s = Surface::new(60, 20);
        m.draw_effects(&mut s, &theme(Depth::True), 1.2);
        assert_eq!(cells(&s), cells(&Surface::new(60, 20)));
        assert_eq!(cells(&heart(&m, Depth::True, 1.0)), cells(&heart(&m, Depth::True, 9.0)));
    }
}
