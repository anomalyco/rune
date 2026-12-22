//! Lightning tables for `Fx::Electric`: fractal bolts that strike, hold and re-strike down the
//! same channel, their afterimages and forks, and the calm crawling border.

use crate::*;
use std::f32::consts::PI;

use super::{gnoise, hu, push_samples, ss, u01};

const MAX_STRANDS: usize = 3;

#[derive(Default, Debug)]
struct PingPong {
    a: Vec<f32>,
    b: Vec<f32>,
    peak: usize,
}

impl PingPong {
    fn clear(&mut self) {
        self.a = Vec::new();
        self.b = Vec::new();
        self.peak = 0;
    }

    fn shrink_4x(&mut self) {
        shrink_buf(&mut self.a, self.peak);
        shrink_buf(&mut self.b, self.peak);
    }
}

/// Reusable scratch buffers for `Fx::Electric` CPU table generation.
///
/// Starts empty (zero heap allocation) until an electric layer survives culling.
/// Call [`Self::begin_frame`] before packing a frame's layers and [`Self::finish_frame`]
/// (or [`Self::clear`] when no electric layer survived) afterward to drop burst capacity.
#[derive(Default, Debug)]
pub(crate) struct LightningScratch {
    paths: [Vec<f32>; MAX_STRANDS],
    peak_paths: [usize; MAX_STRANDS],
    mpd: PingPong,
    blur: PingPong,
}

impl LightningScratch {
    /// Resets per-frame high-water marks before preparing a frame's layers.
    pub(crate) fn begin_frame(&mut self) {
        self.peak_paths = [0; MAX_STRANDS];
        self.mpd.peak = 0;
        self.blur.peak = 0;
    }

    /// Drops all retained scratch buffers back to zero capacity.
    pub(crate) fn clear(&mut self) {
        for buf in &mut self.paths {
            *buf = Vec::new();
        }
        self.mpd.clear();
        self.blur.clear();
        self.begin_frame();
    }

    /// Shrinks buffers at least 4x larger than the frame's peak, releasing unused ones.
    pub(crate) fn finish_frame(&mut self) {
        for (buf, &peak) in self.paths.iter_mut().zip(&self.peak_paths) {
            shrink_buf(buf, peak);
        }
        self.mpd.shrink_4x();
        self.blur.shrink_4x();
    }
}

#[inline]
fn shrink_buf(buf: &mut Vec<f32>, peak: usize) {
    buf.clear();
    if peak == 0 {
        *buf = Vec::new();
    } else if peak.checked_mul(4).is_some_and(|t| buf.capacity() >= t) {
        buf.shrink_to(peak);
    }
}

/// Multi-octave lateral displacement for bolts, ~[-1.6, 1.6].
fn disp(x0: f32, t0: f32, per0: i32, seed: u32, oct: u32) -> f32 {
    let (mut x, mut t, mut a, mut s, mut n, mut per) = (x0, t0, 1.0f32, 0.0f32, 0.0f32, per0);
    for o in 0..oct {
        s += a * gnoise(x, t, per, seed.wrapping_add(o * 101));
        n += a;
        if per > 0 {
            x *= 2.0;
            per *= 2;
        } else {
            x *= 2.07;
        }
        t *= 1.55;
        a *= 0.5;
    }
    s / n * 1.6
}

/// Approximate Gaussian blur (three box passes) of a sampled path, radius in samples.
/// `wrap`: periodic (border loops) or clamped (arcs).
fn blur3<'a>(v: &'a [f32], radius: f32, wrap: bool, blur: &'a mut PingPong) -> &'a [f32] {
    if v.len() < 4 || !radius.is_finite() || radius <= 0.0 {
        return v;
    }
    let n = v.len() as i64;
    let r = ((radius * 0.58).round() as i64).clamp(0, n / 2 - 1);
    if r == 0 {
        return v;
    }
    blur.peak = blur.peak.max(v.len());
    let (a, b) = (&mut blur.a, &mut blur.b);
    a.clear();
    a.extend_from_slice(v);
    b.clear();
    b.resize(v.len(), 0.0);
    let idx = |i: i64| -> usize {
        if wrap {
            i.rem_euclid(n) as usize
        } else {
            i.clamp(0, n - 1) as usize
        }
    };
    let count = (2 * r + 1) as f64;
    let max_f32 = f64::from(f32::MAX);
    let last = v.len() - 1;
    for _ in 0..3 {
        let mut acc: f64 = (-r..=r).map(|k| f64::from(a[idx(k)])).sum();
        // The window's entering (`hi`, sample `i + r + 1`) and leaving (`lo`, sample `i - r`)
        // indices step by one per output, wrapping or clamping at the ends: the same samples
        // the per-sample `rem_euclid`/`clamp` picked, without an `i64` division per step.
        let (mut lo, mut hi) = (idx(-r), idx(r + 1));
        let mut logical_lo = -r;
        for out in b.iter_mut() {
            let mean = acc / count;
            *out = if mean.is_finite() { mean.clamp(-max_f32, max_f32) as f32 } else { 0.0 };
            acc += f64::from(a[hi]) - f64::from(a[lo]);
            if wrap {
                hi = if hi == last { 0 } else { hi + 1 };
                lo = if lo == last { 0 } else { lo + 1 };
            } else {
                hi = (hi + 1).min(last);
                logical_lo += 1;
                lo = logical_lo.max(0) as usize;
            }
        }
        std::mem::swap(a, b);
    }
    &blur.a
}

fn rrect_total(rect: Rect, r: f32) -> f32 {
    let w = if rect.w.is_finite() { rect.w.max(0.0) } else { 0.0 };
    let h = if rect.h.is_finite() { rect.h.max(0.0) } else { 0.0 };
    let max_r = w.min(h) * 0.5;
    let r = if r.is_finite() { r.clamp(0.0, max_r) } else { 0.0 };
    let b = (w * 0.5 - r, h * 0.5 - r);
    let total = 4.0 * (b.1 + r * PI * 0.5 + b.0);
    if total.is_finite() { total } else { f32::MAX }
}

const FORK_SAMPLES: usize = 16;

/// Roughly unit-variance gaussian from three uniforms.
fn gauss3(h: u32) -> f32 {
    (u01(h) + u01(h.wrapping_add(1)) + u01(h.wrapping_add(2)) - 1.5) * 2.0
}

/// Strike timing. Strike `k` starts at `(k + jitter) * period`, so strikes hold for 0.65 to 1.35
/// periods. `period` = infinity (speed 0) is a single strike that never re-strikes.
struct Strikes {
    period: f32,
    seed: u32,
}

impl Strikes {
    fn new(speed: f32, seed: u32) -> Strikes {
        let period = if speed.is_finite() && speed > 0.0 { (0.55 / speed).clamp(0.05, 4.0) } else { f32::INFINITY };
        Strikes { period, seed: hu(seed, 0x5157) }
    }
    fn start(&self, k: i32) -> f32 {
        if self.period.is_infinite() {
            return if k <= 0 { 0.0 } else { f32::INFINITY };
        }
        (k as f32 + 0.35 * u01(hu(self.seed, k as u32))) * self.period
    }
    /// (current strike, its age, its duration)
    fn at(&self, t: f32) -> (i32, f32, f32) {
        let t = fin(t, 0.0);
        if self.period.is_infinite() {
            return (0, t.max(0.0), f32::INFINITY);
        }
        let mut k = (t / self.period).floor() as i32;
        if t < self.start(k) {
            k = k.saturating_sub(1);
        }
        let s = self.start(k);
        let next = self.start(k.saturating_add(1));
        (k, fin(t - s, 0.0).max(0.0), fin(next - s, self.period).max(0.0))
    }
    /// Re-strikes reuse the channel's coarse shape for a few strikes, then it wanders off.
    fn channel(&self, k: i32) -> u32 {
        let c = (k as f32 / 3.0 + 0.5 * u01(hu(self.seed, 77))).floor() as i32;
        hu(self.seed ^ 0xC4A2, c as u32)
    }
    fn strike_seed(&self, k: i32) -> u32 {
        hu(self.seed ^ 0x3D1F, k as u32)
    }
}

/// Brightness of the live strike: a flash as the channel ionises, sometimes a return stroke down
/// the same channel, then a settle while it holds.
fn strike_env(age: f32, dur: f32, flicker: f32, h: u32) -> f32 {
    let flash = 1.0 + 0.65 * (-age / 0.022).exp();
    let a1 = if dur.is_finite() { dur * (0.3 + 0.4 * u01(h)) } else { f32::INFINITY };
    let ret = if u01(h.wrapping_add(1)) < 0.6 && age > a1 { 0.7 * flicker * (-(age - a1) / 0.03).exp() } else { 0.0 };
    let settle = 0.72 + 0.28 * (-age / 0.12).exp();
    flash * settle + ret
}

/// A single zap: the strike's flash, usually one re-strike down the same channel a few frames
/// later, then the afterimage fades out by `ElectricParams::ZAP_LIFE`.
fn zap_env(age: f32, flicker: f32, reduced: bool, h: u32) -> f32 {
    let out = 1.0 - ss(0.6, 1.0, age / ElectricParams::ZAP_LIFE);
    if reduced {
        return (-age / 0.15).exp() * out;
    }
    let a1 = 0.07 + 0.06 * u01(h);
    let ret = if age > a1 { (0.5 + 0.5 * flicker) * (-(age - a1) / 0.035).exp() } else { 0.0 };
    ((1.0 + 0.65 * (-age / 0.022).exp()) * (-age / 0.11).exp() + ret) * out
}

/// Afterimage of a strike `g` seconds after it was replaced.
fn ghost_env(g: f32) -> f32 {
    0.9 * (-g / 0.07).exp()
}

/// Midpoint displacement in place inside `buf.a` (using `buf.b` as the ping-pong target).
/// `buf.a` holds the coarse points (pinned arc ends, or a loop); every level halves each segment
/// and pushes the new midpoint sideways by `amp(level)` x gaussian. Levels below `memory` follow
/// the channel seed (shared by re-strikes), finer ones the strike's own.
fn mpd(buf: &mut PingPong, periodic: bool, levels: u32, amp: impl Fn(u32) -> f32, channel: u32, strike: u32, memory: u32) {
    let final_cap = if periodic {
        buf.a.len().checked_shl(levels).unwrap_or(buf.a.len())
    } else {
        buf.a.len().saturating_sub(1).checked_shl(levels).map_or(buf.a.len(), |n| n + 1)
    };
    buf.peak = buf.peak.max(final_cap);
    let (pts, next) = (&mut buf.a, &mut buf.b);
    pts.reserve(final_cap.saturating_sub(pts.len()));
    next.clear();
    next.reserve(final_cap);
    for lv in 0..levels {
        let m = pts.len();
        let seg = if periodic { m } else { m - 1 };
        let sd = hu(if lv < memory { channel } else { strike }, lv * 7919 + 1);
        let a = amp(lv);
        next.clear();
        for i in 0..seg {
            let (p0, p1) = (pts[i], pts[(i + 1) % m]);
            next.push(p0);
            next.push((p0 + p1) * 0.5 + a * gauss3(hu(sd, i as u32 * 3)));
        }
        if !periodic {
            next.push(pts[m - 1]);
        }
        std::mem::swap(pts, next);
    }
}

/// Linear resample of control points: keeps the kinks sharp. `limit` soft-clamps the offset (0 flattens it).
fn resample(ctrl: &[f32], out: &mut [f32], periodic: bool, limit: f32) {
    if ctrl.is_empty() || out.is_empty() || !limit.is_finite() || limit <= 0.0 {
        out.fill(0.0);
        return;
    }
    let (m, n) = (ctrl.len(), out.len());
    for (i, v) in out.iter_mut().enumerate() {
        let x = if periodic {
            i as f32 / n as f32 * m as f32
        } else if n > 1 {
            i as f32 / (n - 1) as f32 * (m - 1) as f32
        } else {
            0.0
        };
        let i0 = (x.floor() as usize).min(m - 1);
        let f = x - i0 as f32;
        let i1 = if periodic { (i0 + 1) % m } else { (i0 + 1).min(m - 1) };
        let d = ctrl[i0] + (ctrl[i1] - ctrl[i0]) * f;
        *v = if d.is_nan() { 0.0 } else { limit * (d / limit).tanh() };
    }
}

/// A fork's sideways wander: a clamped random walk, so it kinks like the main bolt.
fn fork_walk(hk: u32, len: f32) -> [f32; FORK_SAMPLES] {
    let mut s = [0.0f32; FORK_SAMPLES];
    if !len.is_finite() || len <= 0.0 {
        return s;
    }
    let mut acc = 0.0f32;
    let bound = len * 0.3;
    for (i, v) in s.iter_mut().enumerate().skip(1) {
        acc = fin(acc + gauss3(hu(hk, 100 + i as u32)) * len * 0.07, acc).clamp(-bound, bound);
        *v = acc;
    }
    s
}

/// Fork envelope: (grow 0..1 as the branch shoots out, brightness, heat 1 -> 0 as it cools).
fn fork_env(age: f32, life: f32) -> (f32, f32, f32) {
    let inv = 1.0 - (age / 0.035).min(1.0);
    let grow = 1.0 - inv * inv * inv;
    let lifee = ss(0.0, 0.01, age) * (-age / (life * 0.4)).exp() * (1.0 - ss(0.75 * life, life, age));
    (grow, lifee, 1.0 - age / life)
}

/// Sideways scale of an arc's main bolt (pt).
fn arc_amp(p: &ElectricParams, l: f32) -> f32 {
    fin(fin(p.amplitude, 0.0).max(0.0) * (fin(l, 0.0).max(0.0) / 100.0).sqrt(), 0.0)
}
fn arc_fork_len(l: f32) -> f32 {
    if l.is_finite() { (l * 0.16).clamp(12.0, 80.0) } else { 12.0 }
}
/// How far an arc's bolt and forks can reach off the A-B line, so bounds never clip them.
pub(crate) fn arc_reach(p: &ElectricParams, l: f32) -> f32 {
    let forks = if p.forks.is_finite() && p.forks > 0.0 { arc_fork_len(l) * 1.1 } else { 0.0 };
    fin(2.0 * arc_amp(p, l) + forks, forks)
}

fn push_blurred(data: &mut Vec<[f32; 4]>, v: &[f32], glow: f32, step: f32, wrap: bool, blur: &mut PingPong) {
    if step.is_finite() && step > 0.0 {
        push_samples(data, blur3(v, fin(glow * 1.2 / step, 0.0), wrap, blur));
    } else {
        push_samples(data, v);
    }
}

/// Convenience wrapper using throwaway scratch buffers for unit tests.
#[cfg(test)]
pub(crate) fn electric(p: &ElectricParams, shape: Shape, t: f32, seed: u32, reduced: bool, data: &mut Vec<[f32; 4]>) -> [f32; 4] {
    electric_with_scratch(p, shape, t, seed, reduced, data, &mut LightningScratch::default())
}

/// Electric tables. Layout at `first`: [N, strands, forks, 0], [strand brightness k0..k2, 0],
/// strands x N/4 displacement vec4s, strands x N/4 blurred displacement (halo path),
/// (border: strands x N/4 crawl vec4s), forks x 6 vec4s.
///
/// Arc and Border are lightning: a fractal (midpoint-displacement) bolt that strikes, holds,
/// and re-strikes, mostly down the same channel. Strand 0 is the live strike; strands 1 and 2
/// are the previous strikes' afterimages. Forks branch off at the strike and die away.
pub(crate) fn electric_with_scratch(
    p: &ElectricParams,
    shape: Shape,
    t: f32,
    seed: u32,
    reduced: bool,
    data: &mut Vec<[f32; 4]>,
    scratch: &mut LightningScratch,
) -> [f32; 4] {
    let first = data.len() as f32;
    let amplitude = fin(p.amplitude, 0.0).max(0.0);
    let freq = fin(p.frequency, 0.0).max(0.0) / 100.0;
    let speed = fin(p.speed, 0.0).max(0.0);
    let glow = fin(p.glow, 0.0).max(0.0);
    let flicker = fin(p.flicker, 0.0).clamp(0.0, 1.0);
    let fork_len = fin(p.fork_len, 0.0).max(0.0);
    let strands = if p.zap.is_some() { 1 } else { p.strands.clamp(1, MAX_STRANDS as u32) as usize };
    let rate = if reduced { 0.0 } else { fin(p.forks, 0.0).max(0.0) };
    let st = Strikes::new(if reduced || p.zap.is_some() { 0.0 } else { speed }, seed);
    let (k, age, dur) = if reduced && p.zap.is_none() { (0, 1.0, f32::INFINITY) } else { st.at(t - p.zap.unwrap_or(0.0)) };
    // When each strike began, on the layer clock (a zap is strike 0 only).
    let start = |ks: i32| match p.zap {
        Some(t0) => if ks == 0 { t0 } else { f32::INFINITY },
        None => st.start(ks),
    };
    let still = reduced || st.period.is_infinite();
    let noise = |j: usize| if reduced { 1.0 } else { 1.0 - flicker * 0.25 * (0.5 + 0.5 * gnoise(t * 14.0, j as f32 * 3.7, 0, seed.wrapping_add(17))) };
    let prev_gap = if still { 0.0 } else { fin(st.start(k) - st.start(k.saturating_sub(1)), 0.0).max(0.0) };
    let bright = match p.zap {
        Some(_) => [zap_env(age, flicker, reduced, st.strike_seed(0)) * noise(0), 0.0, 0.0],
        None => [
            if reduced { 1.0 } else { strike_env(age, dur, flicker, st.strike_seed(k)) * noise(0) },
            if still { 0.0 } else { ghost_env(age) * noise(1) },
            if still { 0.0 } else { ghost_env(age + prev_gap) * noise(2) },
        ],
    };
    let hdr = data.len();
    data.push([0.0; 4]);
    data.push([bright[0], bright[1], bright[2], 0.0]);
    match p.style {
        ElectricStyle::Arc { a, b } => {
            let a = [fin(a[0], 0.0), fin(a[1], 0.0)];
            let b = [fin(b[0], 0.0), fin(b[1], 0.0)];
            let dx = f64::from(b[0]) - f64::from(a[0]);
            let dy = f64::from(b[1]) - f64::from(a[1]);
            let l64 = dx.hypot(dy).max(1.0);
            let l = fin(l64 as f32, f32::MAX);
            let n = (l.ceil() as usize).clamp(32, 1024).next_multiple_of(4);
            let step = l / (n - 1) as f32;
            let amp = arc_amp(p, l);
            let levels = (fin(l * freq * 6.0, 8.0).max(8.0).log2().ceil() as u32).clamp(3, 8);
            // Self-similar roughness: each halving keeps 2^-0.62 of the offset.
            let count = strands.max(2);
            let mpd_cap = (1usize << levels) + 1;
            for j in 0..count {
                let ks = k.saturating_sub(j as i32);
                scratch.mpd.a.clear();
                scratch.mpd.a.reserve(mpd_cap);
                scratch.mpd.a.extend_from_slice(&[0.0, 0.0]);
                mpd(&mut scratch.mpd, false, levels, |lv| amp * 0.65 * 2f32.powf(-0.62 * lv as f32), st.channel(ks), st.strike_seed(ks), 2);
                scratch.peak_paths[j] = scratch.peak_paths[j].max(n);
                let v = &mut scratch.paths[j];
                v.clear();
                v.resize(n, 0.0);
                resample(&scratch.mpd.a, v, false, amp * 2.0);
            }
            for v in &scratch.paths[..strands] {
                push_samples(data, v);
            }
            // The halo follows the blurred path (a real bloom of the line), so it never striates.
            for v in &scratch.paths[..strands] {
                push_blurred(data, v, glow, step, false, &mut scratch.blur);
            }
            let dir = [(dx / l64) as f32, (dy / l64) as f32];
            let nrm = [-dir[1], dir[0]];
            let mut forks = 0;
            'strikes: for j in 0..2 {
                let ks = k.saturating_sub(j);
                let fage = t - start(ks);
                if !fage.is_finite() {
                    continue;
                }
                for c in 0..3u32 {
                    if forks == 4 {
                        break 'strikes;
                    }
                    let hk = hu(st.strike_seed(ks) ^ 0xF04C, c);
                    let life = 0.07 + 0.13 * u01(hk + 2);
                    if u01(hk) > rate || fage > life || fage < 0.0 {
                        continue;
                    }
                    let path = &scratch.paths[j as usize];
                    let u0 = 0.12 + 0.73 * u01(hk + 3);
                    let i0 = ((u0 * (n - 1) as f32) as usize).clamp(2, n - 3);
                    let slope = if step > 0.0 { fin((path[i0 + 2] - path[i0 - 2]) / (4.0 * step), 0.0) } else { 0.0 };
                    let side = if u01(hk + 4) > 0.5 { 1.0 } else { -1.0 };
                    // Branches lean on toward the far electrode, off the local direction of the bolt.
                    let ang = slope.atan() + (0.35 + 0.5 * u01(hk + 5)) * side;
                    let len = arc_fork_len(l) * (0.45 + 0.55 * u01(hk + 6));
                    let o = [
                        fin(a[0] + dir[0] * u0 * l + nrm[0] * path[i0], 0.0),
                        fin(a[1] + dir[1] * u0 * l + nrm[1] * path[i0], 0.0),
                    ];
                    let (sa, ca) = ang.sin_cos();
                    let fd = [dir[0] * ca - dir[1] * sa, dir[0] * sa + dir[1] * ca];
                    let (grow, lifee, heat) = fork_env(fage, life);
                    data.push([o[0], o[1], fd[0], fd[1]]);
                    data.push([len, grow, lifee * bright[0].max(0.6), heat]);
                    push_samples(data, &fork_walk(hk, len));
                    forks += 1;
                }
            }
            data[hdr] = [n as f32, strands as f32, forks as f32, 0.0];
            [first, n as f32, forks as f32, strands as f32]
        }
        ElectricStyle::Border => {
            let total = rrect_total(shape.rect, shape.radius);
            let n = (total.ceil() as usize).clamp(64, 2048).next_multiple_of(4);
            let step = total / n as f32;
            let cells = fin(total * freq, 0.0).round().clamp(3.0, 4096.0) as usize;
            let count = strands.max(2);
            let mpd_cap = cells << 3;
            for j in 0..count {
                let ks = k.saturating_sub(j as i32);
                let ch = st.channel(ks);
                scratch.mpd.a.clear();
                scratch.mpd.a.reserve(mpd_cap);
                scratch.mpd.a.extend((0..cells).map(|i| fin(amplitude * 0.7 * gauss3(hu(ch, i as u32 * 3 + 5)), 0.0)));
                mpd(&mut scratch.mpd, true, 3, |lv| amplitude * 0.7 * 2f32.powf(-0.62 * (lv + 1) as f32), ch, st.strike_seed(ks), 1);
                scratch.peak_paths[j] = scratch.peak_paths[j].max(n);
                let v = &mut scratch.paths[j];
                v.clear();
                v.resize(n, 0.0);
                resample(&scratch.mpd.a, v, true, amplitude * 1.7);
            }
            for v in &scratch.paths[..strands] {
                push_samples(data, v);
            }
            for v in &scratch.paths[..strands] {
                push_blurred(data, v, glow, step, true, &mut scratch.blur);
            }
            scratch.blur.peak = scratch.blur.peak.max(n);
            let buf = &mut scratch.blur.a;
            buf.clear();
            buf.resize(n, 0.0);
            for j in 0..strands {
                crawl(buf, cells, speed, t, seed.wrapping_add(j as u32 * 7919), j as f32, false);
                push_samples(data, buf);
            }
            let mut forks = 0;
            'strikes: for j in 0..2 {
                let ks = k.saturating_sub(j);
                let fage = t - start(ks);
                if !fage.is_finite() {
                    continue;
                }
                for c in 0..3u32 {
                    if forks == 5 {
                        break 'strikes;
                    }
                    let hk = hu(st.strike_seed(ks) ^ 0xF04C, c);
                    let life = 0.07 + 0.13 * u01(hk + 2);
                    if u01(hk) > rate || fage > life || fage < 0.0 {
                        continue;
                    }
                    let i0 = ((u01(hk + 3) * n as f32) as usize).min(n - 1);
                    let len = fin(fork_len * (0.6 + 0.6 * u01(hk + 4)), 0.0);
                    let (grow, lifee, heat) = fork_env(fage, life);
                    data.push([i0 as f32 * step, total, scratch.paths[j as usize][i0], 0.0]);
                    data.push([len, grow, lifee * bright[0].max(0.6), heat]);
                    push_samples(data, &fork_walk(hk, len));
                    forks += 1;
                }
            }
            data[hdr] = [n as f32, strands as f32, forks as f32, 0.0];
            [first, n as f32, forks as f32, strands as f32]
        }
        ElectricStyle::Charged => {
            // The calm UI border keeps a continuously crawling hairline (no strikes).
            data[hdr + 1] = [1.0, 0.0, 0.0, 0.0];
            let total = rrect_total(shape.rect, shape.radius);
            let n = (total.ceil() as usize).clamp(64, 2048).next_multiple_of(4);
            let step = total / n as f32;
            let cells = fin(total * freq, 0.0).round().clamp(3.0, 4096.0) as i32;
            let sp = speed * 0.35;
            let tm = if reduced { 0.0 } else { t };
            scratch.peak_paths[0] = scratch.peak_paths[0].max(n);
            let buf = &mut scratch.paths[0];
            buf.clear();
            buf.resize(n, 0.0);
            for (i, v) in buf.iter_mut().enumerate() {
                let x = i as f32 / n as f32 * cells as f32;
                *v = fin(disp(x, tm * sp, cells, seed, 3) * amplitude, 0.0);
            }
            push_samples(data, buf);
            push_blurred(data, buf, glow, step, true, &mut scratch.blur);
            crawl(buf, cells as usize, speed, tm, seed, 0.0, true);
            push_samples(data, buf);
            let mut forks = 0;
            for j in 0..5u32 {
                let Some(f) = fork_slot(seed, j, t, rate * 0.5, 0.3, 0.25) else { continue };
                let hk = f.hk;
                let len = fin(fork_len * 0.4 * (0.6 + 0.6 * u01(hk + 4)), 0.0);
                let (grow, lifee, heat) = fork_env(f.age, f.life);
                data.push([u01(hk + 3) * total, total, 0.0, 0.0]);
                data.push([len, grow, lifee, heat]);
                push_samples(data, &fork_walk(hk, len));
                forks += 1;
            }
            data[hdr] = [n as f32, 1.0, forks as f32, 0.0];
            [first, n as f32, forks as f32, 1.0]
        }
    }
}

/// Brightness travelling around a border loop, so the current visibly flows.
fn crawl(buf: &mut [f32], cells: usize, speed: f32, t: f32, seed: u32, k: f32, calm: bool) {
    let n = buf.len();
    let cc = (cells as i32 / 3).max(2);
    let sp = if calm { speed * 0.35 } else { speed };
    for (i, v) in buf.iter_mut().enumerate() {
        let cx = i as f32 / n as f32 * cc as f32;
        let c = 0.5 + 0.5 * gnoise(cx - t * sp * 0.08 * cc as f32, t * 0.35 + k * 5.0, cc, seed.wrapping_add(3));
        *v = if calm { 0.45 + 0.55 * ss(0.2, 0.8, c) } else { 0.3 + 0.7 * ss(0.25, 0.75, c) };
    }
}

struct ForkSlot {
    hk: u32,
    age: f32,
    life: f32,
}

fn fork_slot(seed: u32, j: u32, t: f32, rate: f32, base_p: f32, var_p: f32) -> Option<ForkSlot> {
    if !t.is_finite() || !rate.is_finite() || rate <= 0.0 || !base_p.is_finite() || !var_p.is_finite() {
        return None;
    }
    let hj = hu(seed, j * 977 + 13);
    let p = base_p + var_p * u01(hj);
    if !p.is_finite() || p <= 0.0 {
        return None;
    }
    let tau = t / p + u01(hj + 1);
    if !tau.is_finite() {
        return None;
    }
    let kk = tau.floor();
    let age = (tau - kk) * p;
    let hk = hu(hj, kk as i32 as u32);
    if u01(hk) > rate {
        return None;
    }
    let life = 0.15 + 0.1 * u01(hk + 2);
    if !age.is_finite() || age < 0.0 || age > life {
        return None;
    }
    Some(ForkSlot { hk, age, life })
}

#[cfg(test)]
#[path = "lightning_tests.rs"]
mod lightning_tests;
