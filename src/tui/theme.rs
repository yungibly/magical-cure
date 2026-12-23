//! Roles, and the colours they get on different terminals.
//!
//! Two hues with a meaning (rose, amber), three strengths of the foreground.
//! See "Character" in DESIGN.md before adding anything here.

use super::surface::{to_256, Depth, Ink, Style};

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub depth: Depth,
    pub light: bool,
    /// The terminal's real background, as far as known. For blending.
    pub ground: Rgb,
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

const ROSE_DARK: Rgb = (226, 139, 160);
const ROSE_LIGHT: Rgb = (188, 58, 102);
/// The nearest of 256 colours would be salmon. The first is what the heart uses,
/// the second a darker one of the same kind: keys have to be readable on white.
const ROSE_256: [Rgb; 2] = [(255, 135, 175), (175, 0, 95)];
const AMBER_DARK: Rgb = (214, 170, 104);
const AMBER_LIGHT: Rgb = (142, 88, 8);

impl Theme {
    /// For a terminal that did not say what its colours are.
    pub fn new(depth: Depth, light: bool) -> Self {
        // The usual backgrounds that are hardest to read on, so that the result
        // is readable on all the others too.
        if light {
            Theme::on(depth, (239, 236, 226), (60, 60, 66))
        } else {
            Theme::on(depth, (40, 44, 52), (214, 214, 220))
        }
    }

    /// For a terminal with this background and foreground.
    pub fn on(depth: Depth, ground: Rgb, fg: Rgb) -> Self {
        let light = luminance(ground) > 0.4;
        let plain = Style::default();
        let (text, bold) = (plain, plain.bold());
        let dim = Style { dim: true, ..plain };
        let base = Theme { depth, light, ground, text, soft: text, faint: dim, rose: bold, amber: bold, row: Ink::Default };
        match depth {
            Depth::None => base,
            Depth::Ansi16 => Theme {
                rose: Style::fg(Ink::Ansi(if light { 5 } else { 13 })),
                amber: Style::fg(Ink::Ansi(if light { 1 } else { 11 })),
                ..base
            },
            Depth::Ansi256 | Depth::True => {
                let (mut rose, amber) = if light { (ROSE_LIGHT, AMBER_LIGHT) } else { (ROSE_DARK, AMBER_DARK) };
                if depth == Depth::Ansi256 {
                    rose = ROSE_256[usize::from(light)];
                }
                // A little of the rose in the row under the cursor; just enough
                // to be a different surface.
                let row = snap(blend(blend(ground, fg, 0.075), rose, 0.05), depth);
                let ink = |c: Rgb, least: f32| {
                    let c = readable(c, ground, row, least, depth);
                    Style::fg(Ink::Rgb(c.0, c.1, c.2))
                };
                Theme {
                    soft: ink(blend(ground, fg, 0.72), 4.6),
                    faint: ink(blend(ground, fg, 0.42), 3.1),
                    rose: ink(rose, 4.6),
                    amber: ink(amber, 4.6),
                    row: Ink::Rgb(row.0, row.1, row.2),
                    ..base
                }
            }
        }
    }
}

/// `t` of the way from `a` to `b`.
pub fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// `c`, moved away from `ground` until its contrast is at least `least`, and
/// nearly that on the row under the cursor.
fn readable(c: Rgb, ground: Rgb, row: Rgb, least: f32, depth: Depth) -> Rgb {
    let far = if luminance(ground) > 0.4 { (0, 0, 0) } else { (255, 255, 255) };
    (0..=20)
        .map(|i| snap(blend(c, far, i as f32 / 20.0), depth))
        .find(|&c| contrast(c, ground) >= least && contrast(c, row) >= least * 0.9)
        .unwrap_or(far)
}

/// What the terminal will really show.
fn snap(c: Rgb, depth: Depth) -> Rgb {
    if depth == Depth::Ansi256 { from_256(to_256(c.0, c.1, c.2)) } else { c }
}

fn from_256(n: u8) -> Rgb {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if n >= 232 {
        let v = 8 + (n - 232) * 10;
        return (v, v, v);
    }
    let n = n.saturating_sub(16) as usize;
    (STEPS[n / 36], STEPS[n / 6 % 6], STEPS[n % 6])
}

fn luminance(c: Rgb) -> f32 {
    let part = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * part(c.0) + 0.7152 * part(c.1) + 0.0722 * part(c.2)
}

/// From 1 (the same) to 21 (black on white), as in WCAG.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// What the environment says about colours.
pub fn depth_from(var: impl Fn(&str) -> Option<String>) -> Depth {
    let get = |name: &str| var(name).unwrap_or_default();
    let term = get("TERM");
    if !get("NO_COLOR").is_empty() || term == "dumb" {
        return Depth::None;
    }
    let true_terms = ["kitty", "ghostty", "alacritty", "foot", "wezterm", "direct"];
    if matches!(get("COLORTERM").as_str(), "truecolor" | "24bit") || true_terms.iter().any(|t| term.contains(t)) {
        Depth::True
    } else if term.contains("256") {
        Depth::Ansi256
    } else {
        Depth::Ansi16
    }
}

/// `COLORFGBG` is `15;0`: foreground, then background.
pub fn light_from(colorfgbg: &str) -> Option<bool> {
    let bg: u8 = colorfgbg.rsplit(';').next()?.parse().ok()?;
    Some(matches!(bg, 7 | 9..=15))
}

#[cfg(test)]
mod tests {
    use super::*;

    const USUAL: [(Rgb, Rgb); 6] = [
        ((0, 0, 0), (229, 229, 229)),
        ((0x1e, 0x1e, 0x2e), (0xcd, 0xd6, 0xf4)),
        ((0x28, 0x2c, 0x34), (0xab, 0xb2, 0xbf)),
        ((0x00, 0x2b, 0x36), (0x83, 0x94, 0x96)),
        ((255, 255, 255), (0, 0, 0)),
        ((0xfd, 0xf6, 0xe3), (0x65, 0x7b, 0x83)),
    ];

    fn rgb(ink: Ink) -> Rgb {
        match ink {
            Ink::Rgb(r, g, b) => (r, g, b),
            other => panic!("{other:?}"),
        }
    }

    fn check(t: &Theme, ground: Rgb) {
        for (style, least) in [(t.soft, 4.5), (t.rose, 4.5), (t.amber, 4.5), (t.faint, 3.0)] {
            let c = snap(rgb(style.fg), t.depth);
            assert!(contrast(c, ground) >= least, "{c:?} on {ground:?}: {}", contrast(c, ground));
            assert!(contrast(c, rgb(t.row)) >= least * 0.9, "{c:?} on the row: {}", contrast(c, rgb(t.row)));
        }
    }

    #[test]
    fn everything_is_readable_on_known_backgrounds() {
        for depth in [Depth::True, Depth::Ansi256] {
            for (ground, fg) in USUAL {
                check(&Theme::on(depth, ground, fg), ground);
            }
        }
    }

    #[test]
    fn everything_is_readable_when_the_terminal_does_not_answer() {
        for depth in [Depth::True, Depth::Ansi256] {
            for (ground, _) in USUAL {
                check(&Theme::new(depth, luminance(ground) > 0.4), ground);
            }
        }
    }

    #[test]
    fn colours_from_the_environment() {
        let env = |pairs: &'static [(&str, &str)]| {
            depth_from(|name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
        };
        assert_eq!(env(&[("TERM", "xterm-256color")]), Depth::Ansi256);
        assert_eq!(env(&[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")]), Depth::True);
        assert_eq!(env(&[("TERM", "xterm-kitty")]), Depth::True);
        assert_eq!(env(&[("TERM", "xterm")]), Depth::Ansi16);
        assert_eq!(env(&[("TERM", "xterm-kitty"), ("NO_COLOR", "1")]), Depth::None);
        assert_eq!(light_from("0;15"), Some(true));
        assert_eq!(light_from("15;default;0"), Some(false));
        assert_eq!(light_from("default"), None);
    }
}
