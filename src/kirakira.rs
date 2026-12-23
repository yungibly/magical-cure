//! Inlined shader math, half-block frame buffer, and glyph overlay primitives from `kirakira`.

#[allow(dead_code)]
pub mod math {
    //! Tiny GLSL-flavoured math kit: vectors, hashing, noise, signed distances.
    use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub};

    pub const TAU: f32 = std::f32::consts::TAU;
    pub const PI: f32 = std::f32::consts::PI;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct V2 {
        pub x: f32,
        pub y: f32,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct V3 {
        pub x: f32,
        pub y: f32,
        pub z: f32,
    }

    #[inline]
    pub const fn v2(x: f32, y: f32) -> V2 {
        V2 { x, y }
    }
    #[inline]
    pub const fn v3(x: f32, y: f32, z: f32) -> V3 {
        V3 { x, y, z }
    }
    #[inline]
    pub const fn gray(v: f32) -> V3 {
        v3(v, v, v)
    }

    macro_rules! vec_ops {
        ($T:ident, $($f:ident),+) => {
            impl Add for $T { type Output = $T; #[inline] fn add(self, o: $T) -> $T { $T { $($f: self.$f + o.$f),+ } } }
            impl Sub for $T { type Output = $T; #[inline] fn sub(self, o: $T) -> $T { $T { $($f: self.$f - o.$f),+ } } }
            impl Mul for $T { type Output = $T; #[inline] fn mul(self, o: $T) -> $T { $T { $($f: self.$f * o.$f),+ } } }
            impl Mul<f32> for $T { type Output = $T; #[inline] fn mul(self, s: f32) -> $T { $T { $($f: self.$f * s),+ } } }
            impl Mul<$T> for f32 { type Output = $T; #[inline] fn mul(self, v: $T) -> $T { $T { $($f: self * v.$f),+ } } }
            impl Div<f32> for $T { type Output = $T; #[inline] fn div(self, s: f32) -> $T { $T { $($f: self.$f / s),+ } } }
            impl Neg for $T { type Output = $T; #[inline] fn neg(self) -> $T { $T { $($f: -self.$f),+ } } }
            impl AddAssign for $T { #[inline] fn add_assign(&mut self, o: $T) { $(self.$f += o.$f;)+ } }
            impl MulAssign<f32> for $T { #[inline] fn mul_assign(&mut self, s: f32) { $(self.$f *= s;)+ } }
            impl $T {
                #[inline] pub fn dot(self, o: $T) -> f32 { 0.0 $(+ self.$f * o.$f)+ }
                #[inline] pub fn len(self) -> f32 { self.dot(self).sqrt() }
                #[inline] pub fn abs(self) -> $T { $T { $($f: self.$f.abs()),+ } }
                #[inline] pub fn floor(self) -> $T { $T { $($f: self.$f.floor()),+ } }
                #[inline] pub fn fract(self) -> $T { $T { $($f: self.$f - self.$f.floor()),+ } }
            }
        };
    }
    vec_ops!(V2, x, y);
    vec_ops!(V3, x, y, z);

    impl V2 {
        #[inline]
        pub fn rot(self, a: f32) -> V2 {
            let (s, c) = a.sin_cos();
            v2(c * self.x - s * self.y, s * self.x + c * self.y)
        }
        #[inline]
        pub fn angle(self) -> f32 {
            self.y.atan2(self.x)
        }
    }

    #[inline]
    pub fn clamp01(x: f32) -> f32 {
        x.clamp(0.0, 1.0)
    }
    #[inline]
    pub fn fract(x: f32) -> f32 {
        x - x.floor()
    }
    #[inline]
    pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
        let t = clamp01((x - e0) / (e1 - e0));
        t * t * (3.0 - 2.0 * t)
    }
    #[inline]
    pub fn mix<T>(a: T, b: T, t: f32) -> T
    where
        T: Copy + Add<Output = T> + Sub<Output = T> + Mul<f32, Output = T>,
    {
        a + (b - a) * t
    }

    /// Inigo Quilez's cosine palette.
    #[inline]
    pub fn palette(t: f32, a: V3, b: V3, c: V3, d: V3) -> V3 {
        a + b * v3(
            (TAU * (c.x * t + d.x)).cos(),
            (TAU * (c.y * t + d.y)).cos(),
            (TAU * (c.z * t + d.z)).cos(),
        )
    }

    #[inline]
    pub fn hash_u(x: i32, y: i32, seed: u32) -> u32 {
        let mut h = (x as u32).wrapping_mul(0x8da6_b343)
            ^ (y as u32).wrapping_mul(0xd816_3841)
            ^ seed.wrapping_mul(0xcb1a_b31f).wrapping_add(0x9e37_79b9);
        h ^= h >> 16;
        h = h.wrapping_mul(0x7feb_352d);
        h ^= h >> 15;
        h = h.wrapping_mul(0x846c_a68b);
        h ^= h >> 16;
        h
    }
    /// Uniform in [0, 1).
    #[inline]
    pub fn hash(x: i32, y: i32, seed: u32) -> f32 {
        (hash_u(x, y, seed) >> 8) as f32 * (1.0 / 16_777_216.0)
    }
    #[inline]
    pub fn hash2(x: i32, y: i32, seed: u32) -> V2 {
        v2(hash(x, y, seed), hash(x, y, seed ^ 0x5bd1_e995))
    }

    pub fn noise(p: V2, seed: u32) -> f32 {
        let i = p.floor();
        let f = p - i;
        let (ix, iy) = (i.x as i32, i.y as i32);
        let ux = f.x * f.x * (3.0 - 2.0 * f.x);
        let uy = f.y * f.y * (3.0 - 2.0 * f.y);
        let a = hash(ix, iy, seed);
        let b = hash(ix + 1, iy, seed);
        let c = hash(ix, iy + 1, seed);
        let d = hash(ix + 1, iy + 1, seed);
        mix(mix(a, b, ux), mix(c, d, ux), uy)
    }

    pub fn fbm(mut p: V2, octaves: u32, seed: u32) -> f32 {
        let (mut sum, mut amp, mut norm) = (0.0, 0.5, 0.0);
        for i in 0..octaves {
            sum += amp * noise(p, seed.wrapping_add(i * 101));
            norm += amp;
            amp *= 0.5;
            p = p.rot(0.6) * 2.03 + v2(1.7, 9.2);
        }
        sum / norm
    }

    /// Returns (nearest distance, second nearest distance, nearest cell id).
    pub fn voronoi(p: V2, seed: u32, t: f32) -> (f32, f32, (i32, i32)) {
        let i = p.floor();
        let f = p - i;
        let (mut f1, mut f2, mut id) = (9.0f32, 9.0f32, (0, 0));
        for y in -1..=1 {
            for x in -1..=1 {
                let cx = i.x as i32 + x;
                let cy = i.y as i32 + y;
                let h = hash2(cx, cy, seed);
                let o = v2(
                    0.5 + 0.38 * (h.x * TAU + t).sin(),
                    0.5 + 0.38 * (h.y * TAU + t * 0.8).sin(),
                );
                let d = (v2(x as f32, y as f32) + o - f).len();
                if d < f1 {
                    f2 = f1;
                    f1 = d;
                    id = (cx, cy);
                } else if d < f2 {
                    f2 = d;
                }
            }
        }
        (f1, f2, id)
    }

    /// Anti-aliased fill of a signed distance (negative inside).
    #[inline]
    pub fn fill(d: f32, aa: f32) -> f32 {
        1.0 - smoothstep(-aa, aa, d)
    }
    /// Anti-aliased stroke of half-width `w` along a distance field.
    #[inline]
    pub fn stroke(d: f32, w: f32, aa: f32) -> f32 {
        1.0 - smoothstep(w - aa, w + aa, d.abs())
    }

    /// IQ's heart: tip at the origin, lobes up to y ~ 1.1, half-width ~ 0.6.
    pub fn sd_heart(p: V2) -> f32 {
        let p = v2(p.x.abs(), p.y);
        if p.y + p.x > 1.0 {
            (p - v2(0.25, 0.75)).len() - std::f32::consts::SQRT_2 / 4.0
        } else {
            let a = p - v2(0.0, 1.0);
            let m = 0.5 * (p.x + p.y).max(0.0);
            let b = p - v2(m, m);
            a.dot(a).min(b.dot(b)).sqrt() * (p.x - p.y).signum()
        }
    }

    /// Four-pointed twinkle centred on the origin. `size` is ray length, `px` the pixel size.
    pub fn sparkle(q: V2, size: f32, px: f32) -> f32 {
        if size <= 0.0 {
            return 0.0;
        }
        let d = q.len();
        if d > size {
            return 0.0;
        }
        let fall = (1.0 - d / size).powi(2);
        let rays = (-(q.x.abs().min(q.y.abs()) / (px * 0.55))).exp() * fall;
        let core = (-(d / (px * 1.1)).powi(2)).exp();
        let halo = (-d / (size * 0.18)).exp() * 0.35;
        rays + core + halo
    }
}

pub mod render {
    //! Pixel buffer and tonemapper for half-block truecolor rendering.
    use super::math::*;

    pub struct Frame {
        pub cols: usize,
        pub rows: usize,
        pub w: usize,
        pub h: usize,
        pub px: Vec<V3>,
    }

    /// Rotated-grid supersampling offsets.
    const RGSS: [(f32, f32); 4] = [(0.375, 0.125), (0.875, 0.375), (0.125, 0.625), (0.625, 0.875)];

    impl Frame {
        pub fn new(cols: usize, rows: usize) -> Self {
            let (cols, rows) = (cols.max(1), rows.max(1));
            Frame {
                cols,
                rows,
                w: cols,
                h: rows * 2,
                px: vec![V3::default(); cols * rows * 2],
            }
        }

        /// Evaluate `f` for every pixel. Coordinates: y in [-1, 1] (up), x scaled to match.
        pub fn shade<F: Fn(V2) -> V3 + Sync>(&mut self, smooth: bool, f: F) {
            let (w, h) = (self.w, self.h);
            let s = 2.0 / h as f32;
            let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
            // Small embedded panels skip thread-pool overhead.
            if w * h < 4096 {
                for (j, out) in self.px.iter_mut().enumerate() {
                    let x = (j % w) as f32;
                    let y = (j / w) as f32;
                    let at = |ox: f32, oy: f32| v2((x + ox - hw) * s, (hh - (y + oy)) * s);
                    *out = if smooth {
                        let mut acc = V3::default();
                        for &(ox, oy) in RGSS.iter() {
                            acc += f(at(ox, oy));
                        }
                        acc * 0.25
                    } else {
                        f(at(0.5, 0.5))
                    };
                }
                return;
            }
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 32);
            let rows_per = h.div_ceil(threads * 2).max(1);
            let f = &f;
            std::thread::scope(|sc| {
                for (ci, chunk) in self.px.chunks_mut(rows_per * w).enumerate() {
                    sc.spawn(move || {
                        let y0 = ci * rows_per;
                        for (j, out) in chunk.iter_mut().enumerate() {
                            let x = (j % w) as f32;
                            let y = (y0 + j / w) as f32;
                            let at = |ox: f32, oy: f32| v2((x + ox - hw) * s, (hh - (y + oy)) * s);
                            *out = if smooth {
                                let mut acc = V3::default();
                                for &(ox, oy) in RGSS.iter() {
                                    acc += f(at(ox, oy));
                                }
                                acc * 0.25
                            } else {
                                f(at(0.5, 0.5))
                            };
                        }
                    });
                }
            });
        }
    }

    /// HDR-ish float colour to 8-bit: hot channels bleed toward white, then a soft shoulder.
    #[inline]
    pub fn tonemap(c: V3) -> [u8; 3] {
        let m = c.x.max(c.y).max(c.z);
        let c = if m > 1.0 { c + gray((m - 1.0) * 0.45) } else { c };
        let ch = |v: f32| -> u8 {
            let v = v.max(0.0);
            let v = if v < 0.8 {
                v
            } else {
                0.8 + 0.2 * (1.0 - (-(v - 0.8) * 5.0).exp())
            };
            (v * 255.0 + 0.5).min(255.0) as u8
        };
        [ch(c.x), ch(c.y), ch(c.z)]
    }
}

pub mod scenes {
    //! Scene coordinate context and text sparkle overlays.
    use super::math::*;

    #[derive(Clone, Copy)]
    pub struct Ctx {
        /// Seconds since animation start.
        pub t: f32,
        /// Size of one pixel in uv units.
        pub px: f32,
        /// Half-width of the screen in uv units (x spans -aspect..aspect, y spans -1..1).
        pub aspect: f32,
        pub cols: usize,
        pub rows: usize,
    }

    impl Ctx {
        pub fn new(cols: usize, rows: usize, t: f32) -> Self {
            let h = (rows * 2) as f32;
            Ctx { t, px: 2.0 / h, aspect: cols as f32 / h, cols, rows }
        }

        pub fn cell_of(&self, p: V2) -> Option<(usize, usize)> {
            let w = self.cols as f32;
            let h = (self.rows * 2) as f32;
            let x = p.x / self.px + w * 0.5;
            let y = h * 0.5 - p.y / self.px;
            if x < 0.0 || y < 0.0 || x >= w || y >= h {
                return None;
            }
            Some((x as usize, (y as usize) / 2))
        }

        pub fn glyph(&self, out: &mut Vec<Glyph>, p: V2, ch: char, color: V3, alpha: f32) {
            if alpha <= 0.02 {
                return;
            }
            if let Some((col, row)) = self.cell_of(p) {
                out.push(Glyph { col, row, ch, color, alpha, shade: 1.0 });
            }
        }
    }

    /// A text character drawn over a cell: fg = mix(background, color, alpha), background scaled by shade.
    #[derive(Clone, Copy)]
    pub struct Glyph {
        pub col: usize,
        pub row: usize,
        pub ch: char,
        pub color: V3,
        pub alpha: f32,
        pub shade: f32,
    }

    pub fn vignette(p: V2, c: &Ctx, k: f32) -> f32 {
        let q = v2(p.x / c.aspect, p.y);
        (1.0 - k * q.dot(q) * 0.5).max(0.0)
    }

    pub const SPARKLE_CHARS: [char; 4] = ['\u{2726}', '\u{2727}', '\u{22c6}', '\u{2736}'];
}
