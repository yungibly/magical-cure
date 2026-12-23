//! Precure-inspired reactive shader widgets powered by `kirakira`.

use crate::kirakira::math::*;
use crate::kirakira::render::{tonemap, Frame};
use crate::kirakira::scenes::{vignette, Ctx, Glyph, SPARKLE_CHARS};

use crate::canvas::Rgb;

/// Renders the reactive Heart Crystal Brooch inside the sidebar pane.
///
/// - `purity` in `0.0..=1.0`: radiant Cure Pink & Gold when pure; clouded plum when cluttered.
/// - `casting` in `0.0..=1.0`: active background purification charging aura.
/// - `burst` in `0.0..=1.0`: celebratory shockwave + Precure ribbons (1.0 -> 0.0 over time).
pub struct PurityBrooch {
    frame: Frame,
    glyphs: Vec<Glyph>,
}

impl PurityBrooch {
    pub fn new(cols: usize, rows: usize) -> Self {
        PurityBrooch {
            frame: Frame::new(cols, rows),
            glyphs: Vec::new(),
        }
    }

    pub fn render(
        &mut self,
        cols: usize,
        rows: usize,
        t: f32,
        purity: f32,
        casting: f32,
        burst: f32,
    ) -> (&Frame, &[Glyph]) {
        if self.frame.cols != cols || self.frame.rows != rows {
            self.frame = Frame::new(cols, rows);
        }
        self.glyphs.clear();
        let ctx = Ctx::new(cols, rows, t);
        let purity = clamp01(purity);
        let casting = clamp01(casting);
        let burst = clamp01(burst);
        let burst_env = (burst * PI).sin().powf(0.75);
        let burst_prog = 1.0 - burst;

        // 4x RGSS supersampling keeps the brooch crisp and silky-smooth at small TUI sizes.
        self.frame.shade(true, |p| {
            brooch_pixel(p, &ctx, purity, casting, burst, burst_env, burst_prog)
        });
        brooch_glyphs(&ctx, purity, casting, burst, burst_env, &mut self.glyphs);
        (&self.frame, &self.glyphs)
    }
}

fn brooch_pixel(
    p: V2,
    c: &Ctx,
    purity: f32,
    casting: f32,
    burst: f32,
    burst_env: f32,
    burst_prog: f32,
) -> V3 {
    let t = c.t;
    let r = p.len();
    let a = p.angle();
    let aa = c.px * 1.1;
    let energy = burst_env.max(casting * 0.75);

    // Night-plum backdrop matching the airy TUI canvas so the brooch floats organically.
    let pure_bg = mix(v3(0.14, 0.05, 0.24), v3(0.055, 0.035, 0.105), smoothstep(0.0, 1.45, r));
    let gloom_bg = mix(v3(0.08, 0.04, 0.14), v3(0.045, 0.030, 0.085), smoothstep(0.0, 1.45, r));
    let mut col = mix(gloom_bg, pure_bg, purity);

    // Gloom mist swirls around the edges when purity is low.
    let gloom = (1.0 - purity) * (1.0 - casting * 0.6);
    if gloom > 0.05 {
        let mist = fbm(p * 2.2 + v2(t * 0.12, -t * 0.18), 3, 21);
        col += v3(0.24, 0.06, 0.30) * (mist * mist * gloom * 0.50);
    }

    // Starlight rays behind the brooch.
    let ray_speed = 0.25 + purity * 0.35 + energy * 1.4;
    let rays = smoothstep(0.45, 1.0, (a * 8.0 + t * ray_speed).sin()) * 0.6
        + smoothstep(0.65, 1.0, (a * 12.0 - t * ray_speed * 0.7).sin()) * 0.4;
    let ray_col = mix(v3(0.50, 0.25, 0.68), v3(1.0, 0.42, 0.80), purity.max(casting));
    col += ray_col * (rays * (-r * 1.15).exp() * (0.16 + 0.38 * purity + 0.48 * energy));

    // Delicate spinning Precure magic halo ring with 6 orbiting starlight beads.
    let ring_r = 0.84;
    let ring_d = (r - ring_r).abs();
    let ring_col = mix(v3(0.52, 0.34, 0.72), v3(1.0, 0.78, 0.40), purity.max(casting));
    let dashes = smoothstep(0.15, 0.65, (a * 12.0 + t * (0.4 + purity * 0.5 + casting * 2.2)).sin());
    col += ring_col * (stroke(ring_d, aa * 0.55, aa) * (0.28 + 0.50 * purity + 0.35 * casting) * (0.45 + 0.55 * dashes));
    col += ring_col * ((-ring_d * 18.0).exp() * (0.12 + 0.22 * purity + 0.25 * casting));
    if r > 0.68 && r < 1.00 {
        let spin = t * (0.35 + 0.35 * purity + 2.4 * casting + 1.2 * burst_env);
        let ad = a - spin;
        let k = (ad / TAU * 6.0).round();
        let ba = k * TAU / 6.0 + spin;
        let bd = (p - v2(ba.cos(), ba.sin()) * ring_r).len();
        let bead = fill(bd - 0.032, aa) + (-bd * 24.0).exp() * 0.55;
        let bead_col = mix(v3(0.75, 0.58, 0.92), v3(1.0, 0.90, 0.58), purity.max(energy));
        col += bead_col * (bead * (0.38 + 0.58 * purity + 0.55 * energy));
    }

    // Casting charging ripples converging/pulsing while purifying in background!
    if casting > 0.05 {
        let pulse_r = fract(r * 1.1 - t * 1.35);
        let ripple = (-pulse_r * 15.0).exp() * smoothstep(0.15, 0.95, r);
        col += v3(1.0, 0.72, 0.94) * (ripple * casting * 0.55);
    }

    // Henshin-inspired swirling pastel ribbons during a Purification Burst!
    if burst_env > 0.01 {
        let s1 = a * 2.0 - (r + 0.04).ln() * 2.4 + t * 4.5;
        let rib1 = smoothstep(0.72, 0.94, s1.sin()) * smoothstep(0.06, 0.32, r);
        let rib_col1 = mix(v3(1.0, 0.38, 0.74), v3(1.0, 0.92, 0.98), smoothstep(0.90, 1.0, s1.sin()));
        col = mix(col, rib_col1 * 1.15, rib1 * burst_env * 0.85);

        let s2 = a * 3.0 + (r + 0.04).ln() * 1.8 - t * 3.6;
        let rib2 = smoothstep(0.80, 0.96, s2.sin()) * smoothstep(0.08, 0.35, r);
        col = mix(col, v3(0.55, 0.92, 1.0) * 1.08, rib2 * burst_env * 0.65);

        let shock_r = burst_prog * 1.65;
        let sd = (r - shock_r).abs();
        let shock = (-sd * 16.0).exp() * (1.0 - burst_prog);
        col += v3(1.0, 0.82, 0.95) * (shock * 1.35);
    }

    // Floating micro sparkles.
    if purity > 0.2 || energy > 0.05 {
        let sp_strength = (purity + energy).clamp(0.0, 1.3);
        let g = (p + v2(0.0, -t * (0.06 + casting * 0.14))) * 3.8 + v2(3.1, 7.4);
        let id = g.floor();
        let f = g - id;
        let (ix, iy) = (id.x as i32, id.y as i32);
        let h = hash(ix, iy, 121);
        if h < 0.50 {
            let o = v2(0.5, 0.5) + (hash2(ix, iy, 131) - v2(0.5, 0.5)) * 0.5;
            let tw = (t * (1.2 + 2.0 * h) + h * 70.0).sin().max(0.0).powi(5);
            col += v3(1.0, 0.90, 0.96) * (sparkle((f - o) / 3.8, 0.085 * tw, c.px) * sp_strength);
        }
    }

    // Center faceted Heart Crystal Brooch.
    let spin_rate = 0.45 + 0.35 * purity + 1.8 * casting + 1.4 * burst_env;
    let theta = (t * spin_rate).sin() * (0.42 + 0.22 * purity);
    let ct = theta.cos().max(0.38);
    let bob = (0.025 + 0.02 * purity) * (t * 1.5).sin();
    let scale = 0.74 + 0.05 * energy;
    let gp = v2(p.x / ct, p.y - bob + 0.02);
    let hp = gp / scale + v2(0.0, 0.55);
    let d = sd_heart(hp) * scale;
    let frame_w = 0.044;

    // Aura glow hugging the heart setting.
    let aura_col = mix(v3(0.42, 0.18, 0.58), v3(1.0, 0.38, 0.76), purity.max(casting));
    let pulse = 0.36 + 0.14 * (t * (1.6 + purity * 1.2 + casting * 3.5)).sin() + 0.48 * energy;
    col += aura_col * ((-(d - frame_w).max(0.0) * 5.2).exp() * pulse);

    // Gold setting.
    let gold_in = fill(d - frame_w, aa);
    if gold_in > 0.0 {
        let g = clamp01(d / frame_w);
        let bevel = 0.55 + 0.45 * (g * PI).sin();
        let glint = 0.5 + 0.5 * (hp.x * 3.0 + hp.y * 2.0 + theta * 3.0).sin();
        let gold_tint = mix(v3(0.58, 0.46, 0.52), v3(1.0, 0.78, 0.34), purity.max(energy));
        let gold = gold_tint * (0.45 + 0.72 * bevel * glint);
        col = mix(col, gold, gold_in);
    }

    // Faceted inner gem (balanced so sakura-ruby facets stay rich and crisp at small sizes).
    let gem_in = fill(d, aa);
    if gem_in > 0.0 {
        let fq = hp * 3.2 + v2(theta * 1.3, 0.0);
        let (f1, f2, id) = voronoi(fq, 5, t * (0.10 + 0.12 * purity));
        let hid = hash(id.0, id.1, 9);
        let nrm = hash2(id.0, id.1, 19) - v2(0.5, 0.5);
        let ld = v2((t * 0.7).cos(), (t * 0.7).sin());
        let lit = (0.50 + nrm.dot(ld) + theta * nrm.x * 0.55).max(0.0);
        let depth = clamp01(-d / 0.32);

        let pure_gem = palette(
            hid * 0.28 + depth * 0.30 + t * 0.03,
            v3(0.80, 0.28, 0.62),
            v3(0.22, 0.18, 0.26),
            v3(1.0, 1.0, 1.0),
            v3(0.0, 0.14, 0.30),
        );
        let gloomy_gem = palette(
            hid * 0.25 + depth * 0.25,
            v3(0.28, 0.16, 0.42),
            v3(0.14, 0.08, 0.18),
            v3(1.0, 1.0, 1.0),
            v3(0.08, 0.18, 0.35),
        );
        let base = mix(gloomy_gem, pure_gem, purity.max(casting * 0.7));
        let mut g = base * (0.36 + (0.40 + 0.42 * purity) * lit);

        if gloom > 0.1 {
            let cloud = fbm(hp * 3.0 + v2(t * 0.15, -t * 0.1), 3, 41);
            g = mix(g, v3(0.12, 0.06, 0.20), cloud * gloom * 0.55);
        }

        // Subtle facet ridges + rim catchlight + sweeping sheen.
        g += v3(1.0, 0.84, 0.94) * ((1.0 - smoothstep(0.0, 0.07, f2 - f1)) * (0.16 + 0.28 * purity));
        g += v3(1.0, 0.78, 0.92) * ((d / 0.026).exp() * (0.24 + 0.30 * purity));
        let sweep = fract(t * 0.20) * 3.2 - 1.6;
        g += gray((-((p.x * 0.8 + p.y * 0.6 - sweep) * 7.0).powi(2)).exp() * (0.32 + 0.48 * purity));
        if burst > 0.01 || casting > 0.05 {
            g += v3(1.0, 0.58, 0.86) * (energy * 0.35);
        }
        col = mix(col, g, gem_in);
    }

    col * vignette(p, c, 0.32)
}

fn brooch_glyphs(c: &Ctx, purity: f32, casting: f32, burst: f32, burst_env: f32, out: &mut Vec<Glyph>) {
    let energy = burst_env.max(casting * 0.8);
    let count = if energy > 0.1 { 9 } else if purity > 0.45 { 4 } else { 2 };
    for i in 0..count {
        let period = 1.6 + i as f32 * 0.33;
        let tt = c.t + i as f32 * 0.71;
        let k = (tt / period).floor() as i32;
        let ph = fract(tt / period);
        let ang = hash(i, k, 140) * TAU + burst * 1.4 + casting * c.t * 1.2;
        let rr = if burst_env > 0.05 {
            0.28 + (1.0 - burst) * 0.82 + 0.18 * hash(i, k, 141)
        } else {
            0.52 + 0.30 * hash(i, k, 141)
        };
        let pos = v2(ang.cos() * rr * c.aspect.min(1.25), ang.sin() * rr);
        let ch = if energy > 0.25 && i % 3 == 0 {
            '\u{2661}' // ♡
        } else {
            SPARKLE_CHARS[(hash_u(i, k, 142) % 4) as usize]
        };
        let col = mix(v3(1.0, 0.85, 0.96), v3(1.0, 0.92, 0.55), hash(i, k, 143));
        let alpha = (ph * PI).sin().powi(2) * (0.50 + 0.48 * purity.max(energy));
        c.glyph(out, pos, ch, col * 1.25, alpha);
    }
}

/// Pastel Precure ribbon color sampled across `[0, 1]` using `kirakira::math::palette`.
pub fn ribbon_color(u: f32, t: f32, burst: f32) -> Rgb {
    let speed = 0.14 + burst * 0.85;
    let c = palette(
        u * 0.65 - t * speed,
        v3(0.76, 0.48, 0.82),
        v3(0.24, 0.24, 0.18),
        v3(1.0, 1.0, 1.0),
        v3(0.0, 0.28, 0.58),
    );
    let boost = 0.70 + 0.45 * (burst * PI).sin().max(0.0);
    tonemap(c * boost)
}
