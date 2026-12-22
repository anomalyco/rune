//! Per-frame CPU tables: anything that is a 1D function of (time, seed) or a particle list is
//! evaluated here once per frame instead of once per pixel (bolt paths, forks, embers, sparkles,
//! aurora curtains). Same integer hashes as common.wgsl, so CPU and GPU noise agree.

use crate::*;
use std::f32::consts::{PI, SQRT_2, TAU};

mod lightning;

pub(crate) use lightning::{LightningScratch, arc_reach, electric_with_scratch};
#[cfg(test)]
pub(crate) use lightning::electric;

#[inline]
fn pcg(v: u32) -> u32 {
    let s = v.wrapping_mul(747796405).wrapping_add(2891336453);
    let w = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277803737);
    (w >> 22) ^ w
}
#[inline]
pub(crate) fn hu(a: u32, b: u32) -> u32 {
    pcg(a ^ pcg(b.wrapping_add(0x9E3779B9)))
}
#[inline]
fn u01(n: u32) -> f32 {
    (pcg(n) >> 8) as f32 * (1.0 / 16777216.0)
}
#[inline]
fn hcell_seeded(cx: i32, cy: i32, seed_hash: u32) -> f32 {
    (pcg((cx as u32) ^ pcg((cy as u32) ^ seed_hash)) >> 8) as f32 * (1.0 / 16777216.0)
}
#[inline]
fn grad_seeded(cx: i32, cy: i32, seed_hash: u32) -> (f32, f32) {
    let (s, c) = (hcell_seeded(cx, cy, seed_hash) * TAU).sin_cos();
    (c, s)
}
#[inline]
fn fade(f: f32) -> f32 {
    f * f * f * (f * (f * 6.0 - 15.0) + 10.0)
}
#[inline]
fn cell_x(ix: i32, per: i32) -> (i32, i32) {
    if per > 0 {
        let a = ix.rem_euclid(per);
        (a, (a + 1) % per)
    } else {
        (ix, ix.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug)]
struct CachedCell {
    x0: i32,
    x1: i32,
    iy: i32,
    g00: (f32, f32),
    g10: (f32, f32),
    g01: (f32, f32),
    g11: (f32, f32),
}

#[inline]
fn resolve_corner(prev: Option<CachedCell>, cx: i32, cy: i32, eval_grad: &mut impl FnMut(i32, i32) -> (f32, f32)) -> (f32, f32) {
    if let Some(old) = prev {
        if cy == old.iy {
            if cx == old.x0 {
                return old.g00;
            }
            if cx == old.x1 {
                return old.g10;
            }
        } else if cy == old.iy.wrapping_add(1) {
            if cx == old.x0 {
                return old.g01;
            }
            if cx == old.x1 {
                return old.g11;
            }
        }
    }
    eval_grad(cx, cy)
}

#[inline]
fn interp_cell(cell: CachedCell, fx: f32, fy: f32) -> f32 {
    let a = cell.g00.0 * fx + cell.g00.1 * fy;
    let b = cell.g10.0 * (fx - 1.0) + cell.g10.1 * fy;
    let c = cell.g01.0 * fx + cell.g01.1 * (fy - 1.0);
    let d = cell.g11.0 * (fx - 1.0) + cell.g11.1 * (fy - 1.0);
    let (ux, uy) = (fade(fx), fade(fy));
    let ab = a + (b - a) * ux;
    let cd = c + (d - c) * ux;
    (ab + (cd - ab) * uy) * SQRT_2
}

/// One-cell gradient cache for sequential [`gnoise`] scans sharing a `seed`.
///
/// Reuses all four corner `sin_cos` gradients while `(x, y)` stays inside the same lattice cell
/// and carries matching edge or corner gradients across adjacent crossings (including periodic `x`
/// wraps), keeping outputs bit-identical to uncached [`gnoise`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct GnoiseCell {
    seed_hash: u32,
    cached: Option<CachedCell>,
}

impl GnoiseCell {
    /// Creates an empty gradient cache bound to `seed`.
    #[inline]
    pub(crate) fn new(seed: u32) -> Self {
        Self { seed_hash: pcg(seed), cached: None }
    }

    /// Evaluates 2D gradient noise at `(x, y)` using the cached cell gradients.
    #[inline]
    pub(crate) fn sample(&mut self, x: f32, y: f32, per: i32) -> f32 {
        let seed_hash = self.seed_hash;
        self.sample_with_grad(x, y, per, |cx, cy| grad_seeded(cx, cy, seed_hash))
    }

    /// Evaluates 2D gradient noise at `(x, y)`, invoking `eval_grad` only for uncached corners.
    #[inline]
    pub(crate) fn sample_with_grad(&mut self, x: f32, y: f32, per: i32, mut eval_grad: impl FnMut(i32, i32) -> (f32, f32)) -> f32 {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        let (flx, fly) = (x.floor(), y.floor());
        let (ix, iy) = (flx as i32, fly as i32);
        let (fx, fy) = (x - flx, y - fly);
        let (x0, x1) = cell_x(ix, per);
        let prev = self.cached;
        if let Some(old) = prev
            && old.x0 == x0
            && old.x1 == x1
            && old.iy == iy
        {
            return interp_cell(old, fx, fy);
        }
        let iy1 = iy.wrapping_add(1);
        let g00 = resolve_corner(prev, x0, iy, &mut eval_grad);
        let g10 = if x1 == x0 { g00 } else { resolve_corner(prev, x1, iy, &mut eval_grad) };
        let g01 = resolve_corner(prev, x0, iy1, &mut eval_grad);
        let g11 = if x1 == x0 { g01 } else { resolve_corner(prev, x1, iy1, &mut eval_grad) };
        let next = CachedCell { x0, x1, iy, g00, g10, g01, g11 };
        self.cached = Some(next);
        interp_cell(next, fx, fy)
    }
}

/// Gradient noise, ~[-1, 1]; `per` > 0 makes it periodic in x.
pub(crate) fn gnoise(x: f32, y: f32, per: i32, seed: u32) -> f32 {
    GnoiseCell::new(seed).sample(x, y, per)
}

fn push_samples(data: &mut Vec<[f32; 4]>, v: &[f32]) {
    data.reserve(v.len().div_ceil(4));
    let mut chunks = v.chunks_exact(4);
    for c in &mut chunks {
        data.push([c[0], c[1], c[2], c[3]]);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut q = [0.0; 4];
        q[..rem.len()].copy_from_slice(rem);
        data.push(q);
    }
}

fn ss(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Ember drag (1/s): flung out of the flame fast, they slow to a buoyant drift.
pub(crate) const EMBER_DRAG: f32 = 2.4;

/// Embers: two vec4 per live ember: (pos, streak), (size, temperature, 0, 0). Returns (first, count).
/// Each is flung up out of the flame, slows under drag toward a buoyant drift, sways in the
/// turbulence and cools (white -> orange -> red) until it vanishes.
pub(crate) fn embers(p: &FireParams, rect: Rect, radius: f32, t: f32, seed: u32, data: &mut Vec<[f32; 4]>) -> (f32, f32) {
    let first = data.len() as f32;
    if !t.is_finite() {
        return (first, 0.0);
    }
    let mut count = 0;
    let life0 = fin(p.ember_life, 0.1).max(0.1);
    let (rx, ry, rw) = (fin(rect.x, 0.0), fin(rect.y, 0.0), fin(rect.w, 0.0).max(0.0));
    let radius = fin(radius, 0.0).max(0.0);
    let height = fin(p.height, 0.0);
    let rise = fin(p.ember_rise, 0.0);
    let size0 = fin(p.ember_size, 0.0).max(0.0);
    let k = EMBER_DRAG;
    for e in 0..p.embers.min(40) {
        let hk0 = hu(seed.wrapping_add(991), e * 7 + 3);
        let life = life0 * (0.6 + 0.8 * u01(hk0));
        if !life.is_finite() || life <= 0.0 {
            continue;
        }
        let tau = t / life + u01(hk0.wrapping_add(1));
        if !tau.is_finite() {
            continue;
        }
        let kk = tau.floor();
        let a = tau - kk;
        let hk = hu(hk0, kk as i32 as u32);
        let age = a * life;
        let x0 = rx + radius * 0.6 + (rw - radius * 1.2) * u01(hk.wrapping_add(2));
        let y0 = ry - height * (0.1 + 0.45 * u01(hk.wrapping_add(3)));
        let v0 = -rise * (1.0 + 0.8 * u01(hk.wrapping_add(4)));
        let vt = -rise * 0.32;
        let ek = (-k * age).exp();
        let y = y0 + vt * age + (v0 - vt) * (1.0 - ek) / k;
        let vy = vt + (v0 - vt) * ek;
        let sway = 2.5 + 5.0 * u01(hk.wrapping_add(5));
        let fq = 3.0 + 4.0 * u01(hk.wrapping_add(6));
        let ph = TAU * u01(hk.wrapping_add(7));
        let drift = (u01(hk.wrapping_add(8)) - 0.5) * 14.0;
        let settle = (-age * 3.0).exp();
        let grow = 1.0 - settle;
        let (sin, cos) = (age * fq + ph).sin_cos();
        let x = x0 + drift * age + sway * sin * grow;
        let vx = drift + sway * (cos * fq * grow + sin * 3.0 * settle);
        let sz = size0 * (0.5 + 0.8 * u01(hk.wrapping_add(9))) * (1.0 - 0.4 * a);
        let attack = (age / 0.05).clamp(0.0, 1.0);
        let temp = (-age / (life * 0.42)).exp() * (1.0 - a * a) * (0.8 + 0.3 * u01(hk.wrapping_add(10))) * attack;
        if !temp.is_finite() || temp < 0.004 {
            continue;
        }
        let k_shutter = 0.6 / 60.0;
        let q0 = [x, y, vx * k_shutter, vy * k_shutter];
        let q1 = [sz, temp, 0.0, 0.0];
        if !q0.into_iter().chain(q1).all(f32::is_finite) {
            continue;
        }
        data.push(q0);
        data.push(q1);
        count += 1;
    }
    (first, count as f32)
}

/// Burst stars start within this many seconds of each other.
pub(crate) const SPARKLE_STAGGER: f32 = 0.16;
/// A burst star lives this fraction of `SparkleParams::life`.
pub(crate) const BURST_LIFE: f32 = 0.55;
/// Peak of a star's pop (overshoot before it settles), as a multiple of its size.
pub(crate) const SPARKLE_MAX_SCALE: f32 = 1.16 * 1.35;

/// A star's size over its life `a` (0..1): it pops in with a little overshoot, settles, holds,
/// then shrinks away.
fn star_scale(a: f32) -> f32 {
    let x = (a / 0.22).min(1.0);
    let c = 2.2;
    let u = x - 1.0;
    let u2 = u * u;
    let back = 1.0 + (c + 1.0) * (u2 * u) + c * u2;
    back * (1.0 - ss(0.55, 1.0, a))
}

/// Sparkles: two vec4 each: (pos, size, brightness), (cos, sin, 0, 0).
/// A few four-point stars around the shape, each with its own size (mostly small, a few large),
/// twinkle rate and spin. Continuous stars rest between appearances so only some are lit at once;
/// a burst (`SparkleParams::burst`) pops every star once and flings it out a little.
pub(crate) fn sparkles(p: &SparkleParams, rect: Rect, t: f32, seed: u32, reduced: bool, data: &mut Vec<[f32; 4]>) -> (f32, f32) {
    let first = data.len() as f32;
    if !t.is_finite() || !p.life.is_finite() || p.life <= 0.0 {
        return (first, 0.0);
    }
    if let Some(t0) = p.burst && !t0.is_finite() {
        return (first, 0.0);
    }
    let (rx, ry) = (fin(rect.x, 0.0), fin(rect.y, 0.0));
    let (rw, rh) = (fin(rect.w, 0.0).max(0.0), fin(rect.h, 0.0).max(0.0));
    let margin = fin(p.margin, 0.0);
    let size0 = fin(p.size, 0.0).max(0.0);
    let mut count = 0;
    let (cx, cy, hw, hh) = (rx + rw * 0.5, ry + rh * 0.5, rw * 0.5, rh * 0.5);
    for k in 0..p.count.min(64) {
        let h0 = hu(seed.wrapping_add(313), k * 11 + 1);
        // (instance hash, age within its life, life)
        let (hk, age, life) = match p.burst {
            Some(t0) => {
                let life = p.life * BURST_LIFE * (0.7 + 0.6 * u01(h0));
                (h0, t - t0 - SPARKLE_STAGGER * u01(h0.wrapping_add(1)), life)
            }
            None if reduced => {
                // Still: a fixed handful, lit at rest.
                if u01(h0.wrapping_add(9)) > 0.6 {
                    continue;
                }
                (h0, 0.5, 1.0)
            }
            None => {
                // Each cycle: lit for `life`, then dark for a while, so the stars take turns.
                let life = p.life * (0.7 + 0.6 * u01(h0));
                let cycle = life * (1.5 + 0.8 * u01(h0.wrapping_add(2)));
                if !cycle.is_finite() || cycle <= 0.0 {
                    continue;
                }
                let tau = t / cycle + u01(h0.wrapping_add(1));
                if !tau.is_finite() {
                    continue;
                }
                let kk = tau.floor();
                (hu(h0, kk as i32 as u32), (tau - kk) * cycle, life)
            }
        };
        if !life.is_finite() || life <= 0.0 || !age.is_finite() || age < 0.0 || age > life {
            continue;
        }
        let a = (age / life).clamp(0.0, 1.0);
        // Around the shape: a point on its outline, pushed out into the margin.
        let th = TAU * u01(hk.wrapping_add(2));
        let (dy, dx) = th.sin_cos();
        let edge = 1.0 / (dx.abs() / hw.max(1.0)).max(dy.abs() / hh.max(1.0));
        let mut out = margin * (0.15 + 0.85 * u01(hk.wrapping_add(3)));
        if p.burst.is_some() && !reduced {
            out *= 0.35 + 0.65 * (1.0 - (-age * 5.0).exp());
        }
        let pos = [cx + dx * (edge + out), cy + dy * (edge + out)];
        let v = u01(hk.wrapping_add(4));
        let size = size0 * (0.45 + 0.9 * v * v);
        let (sc, env) = if reduced {
            (1.0, (PI * a).sin() * 0.7)
        } else {
            let fq = 5.0 + 4.0 * u01(hk.wrapping_add(5));
            let tw = 0.5 + 0.5 * (TAU * fq * age + TAU * u01(hk.wrapping_add(6))).sin();
            (star_scale(a), 1.0 - 0.3 * tw * tw)
        };
        if !(sc * env).is_finite() || sc * env < 0.01 {
            continue;
        }
        let spin = if reduced { 0.0 } else { (u01(hk.wrapping_add(7)) - 0.5) * 1.2 * age };
        let ang = (u01(hk.wrapping_add(8)) - 0.5) * 0.35 + spin;
        let (sa, ca) = ang.sin_cos();
        let q0 = [pos[0], pos[1], size * sc, env];
        let q1 = [ca, sa, 0.0, 0.0];
        if !q0.into_iter().chain(q1).all(f32::is_finite) {
            continue;
        }
        data.push(q0);
        data.push(q1);
        count += 1;
    }
    (first, count as f32)
}

pub(crate) const AURORA_SAMPLES: usize = 64;

/// Aurora curtains: for k in 0..3, AURORA_SAMPLES heights then AURORA_SAMPLES warps, across the rect width.
pub(crate) fn aurora(p: &AuroraParams, rect: Rect, t: f32, seed: u32, data: &mut Vec<[f32; 4]>) -> f32 {
    let first = data.len() as f32;
    let tt = if t.is_finite() && p.speed.is_finite() { fold_t(t * p.speed) } else { 0.0 };
    let rx = fin(rect.x, 0.0);
    let rw = fin(rect.w, 0.0).max(0.0);
    let scale = fin(p.scale, 1.0).max(1.0);
    let mut ys = [0.0f32; AURORA_SAMPLES];
    let mut ws = [0.0f32; AURORA_SAMPLES];
    data.reserve(3 * 2 * AURORA_SAMPLES.div_ceil(4));
    for k in 0..3u32 {
        let fk = k as f32;
        let base_seed = seed.wrapping_add(k);
        let mut cells = [
            GnoiseCell::new(base_seed),
            GnoiseCell::new(base_seed.wrapping_add(131)),
            GnoiseCell::new(base_seed.wrapping_add(262)),
        ];
        let tx = tt * (0.25 + 0.12 * fk);
        let py0 = fk * 3.1 + tt * 0.07;
        let y0 = 0.3 + 0.2 * fk;
        for i in 0..AURORA_SAMPLES {
            let x = rx + rw * i as f32 / (AURORA_SAMPLES - 1) as f32;
            let qx = x / scale;
            let mut s = 0.0;
            let mut a = 0.5;
            let (mut px, mut py) = (qx * 0.55 + tx, py0);
            for cell in &mut cells {
                s += a * cell.sample(px, py, 0);
                let (nx, ny) = (0.8 * px - 0.6 * py, 0.6 * px + 0.8 * py);
                px = nx * 2.02;
                py = ny * 2.02;
                a *= 0.5;
            }
            let wv = s / 0.875;
            ws[i] = wv;
            ys[i] = y0 + 0.22 * wv;
        }
        push_samples(data, &ys);
        push_samples(data, &ws);
    }
    first
}

/// Fold unbounded time into `0..=512` s with a continuous triangle wave (exact identity on
/// `0..=512`), so spatial noise coordinates keep full `f32` precision after hours of uptime.
pub(crate) fn fold_t(t: f32) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let u = (t as f64 * (1.0 / 1024.0)).rem_euclid(1.0);
    (if u <= 0.5 { u * 1024.0 } else { (1.0 - u) * 1024.0 }) as f32
}

/// Mesh gradient control points at time `t`: each wanders from its rest point by up to `drift`.
pub(crate) fn mesh_points(p: &MeshGradientParams, t: f32, seed: u32) -> [[f32; 2]; MAX_STOPS] {
    let tt = fold_t(t * p.speed * 0.5);
    let drift = if p.drift.is_finite() { p.drift } else { 0.0 };
    let mut out = p.points;
    for (k, q) in out.iter_mut().enumerate() {
        let s = seed.wrapping_add(k as u32 * 31);
        let x = tt + k as f32 * 13.1;
        q[0] = fin(fin(q[0], 0.0) + drift * 1.4 * gnoise(x, 0.5, 0, s), 0.0);
        q[1] = fin(fin(q[1], 0.0) + drift * 1.4 * gnoise(x, 7.5, 0, s.wrapping_add(97)), 0.0);
    }
    out
}

/// Metaball centres (pt), radii (pt) and colour index: one vec4 per ball.
pub(crate) fn metaballs(p: &MetaballParams, rect: Rect, t: f32, seed: u32, data: &mut Vec<[f32; 4]>) {
    let n = p.count.clamp(1, 8);
    let (rx, ry) = (fin(rect.x, 0.0), fin(rect.y, 0.0));
    let (rw, rh) = (fin(rect.w, 0.0).max(0.0), fin(rect.h, 0.0).max(0.0));
    let short = rw.min(rh);
    let tt = fold_t(t * p.speed * 0.5);
    let size = fin(p.size, 0.0).max(0.0);
    let colors = p.colors.len() as u32;
    for k in 0..n {
        let h = hu(seed, k + 1);
        let a = (k as f32 + u01(h) * 0.6) / n as f32 * TAU;
        let (sa, ca) = a.sin_cos();
        let base = [0.5 + 0.24 * ca, 0.5 + 0.24 * sa];
        let x = tt + k as f32 * 7.3;
        let wx = gnoise(x, 1.5, 0, h) * 0.5;
        let wy = gnoise(x, 4.5, 0, h.wrapping_add(5)) * 0.5;
        let r = fin(size * short * (0.7 + 0.6 * u01(h.wrapping_add(2))), 0.0);
        data.push([fin(rx + rw * (base[0] + wx), 0.0), fin(ry + rh * (base[1] + wy), 0.0), r, (k % colors) as f32]);
    }
}

/// Side of the blue-noise tile.
pub(crate) const BLUE_N: usize = 32;

/// A BLUE_N × BLUE_N blue-noise threshold tile (ranks 0..1, row-major, 4 per vec4), built once by
/// void-and-cluster: Gaussian energy on a torus, relax an initial pattern, then rank every pixel
/// by removing tightest clusters and filling largest voids.
pub(crate) fn blue_noise() -> &'static [[f32; 4]] {
    static TILE: std::sync::OnceLock<Box<[[f32; 4]]>> = std::sync::OnceLock::new();
    TILE.get_or_init(|| {
        const N: usize = BLUE_N;
        const M: usize = N * N;
        let sigma = 1.5f32;
        let mut kern = [0.0f32; M];
        for y in 0..N {
            for x in 0..N {
                let dx = x.min(N - x) as f32;
                let dy = y.min(N - y) as f32;
                kern[y * N + x] = (-(dx * dx + dy * dy) / (2.0 * sigma * sigma)).exp();
            }
        }
        let mut on = [false; M];
        let mut energy = [0.0f32; M];
        let splat = |energy: &mut [f32; M], i: usize, sign: f32| {
            let (ix, iy) = (i % N, i / N);
            for y in 0..N {
                for x in 0..N {
                    let k = ((y + N - iy) % N) * N + (x + N - ix) % N;
                    energy[y * N + x] += sign * kern[k];
                }
            }
        };
        let tightest = |on: &[bool; M], energy: &[f32; M]| (0..M).filter(|&i| on[i]).max_by(|&a, &b| energy[a].total_cmp(&energy[b])).unwrap();
        let voidest = |on: &[bool; M], energy: &[f32; M]| (0..M).filter(|&i| !on[i]).min_by(|&a, &b| energy[a].total_cmp(&energy[b])).unwrap();
        // Initial pattern: about a tenth of the pixels, from the shared hash.
        let mut ones = 0;
        for (i, o) in on.iter_mut().enumerate() {
            if u01(hu(i as u32, 0xb10e)) < 0.1 {
                *o = true;
                ones += 1;
            }
        }
        for (i, &lit) in on.iter().enumerate() {
            if lit {
                splat(&mut energy, i, 1.0);
            }
        }
        for _ in 0..M {
            let c = tightest(&on, &energy);
            on[c] = false;
            splat(&mut energy, c, -1.0);
            let v = voidest(&on, &energy);
            on[v] = true;
            splat(&mut energy, v, 1.0);
            if v == c {
                break;
            }
        }
        let mut rank = [0u16; M];
        let (proto_on, proto_e) = (on, energy);
        for r in (0..ones).rev() {
            let c = tightest(&on, &energy);
            on[c] = false;
            splat(&mut energy, c, -1.0);
            rank[c] = r as u16;
        }
        on = proto_on;
        energy = proto_e;
        for r in ones..M {
            let v = voidest(&on, &energy);
            on[v] = true;
            splat(&mut energy, v, 1.0);
            rank[v] = r as u16;
        }
        let inv_m = 1.0 / M as f32;
        let norm = |r: u16| (f32::from(r) + 0.5) * inv_m;
        rank.chunks_exact(4).map(|c| [norm(c[0]), norm(c[1]), norm(c[2]), norm(c[3])]).collect()
    })
}

#[cfg(test)]
#[path = "cpu_fast_tests.rs"]
mod fast_tests;
