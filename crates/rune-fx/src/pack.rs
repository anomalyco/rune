//! Per-layer state over time and packing into GPU instances.

use crate::*;

impl FxLayer {
    pub fn at(mut self, t: f32) -> Self { self.time = t; self }
    pub fn seed(mut self, s: u32) -> Self { self.seed = s; self }
    pub fn over(mut self) -> Self { self.place = Place::Over; self }
    pub fn under(mut self) -> Self { self.place = Place::Under; self }
    pub fn reduced(mut self, on: bool) -> Self { self.reduced_motion = on; self }
    pub fn source(mut self, slot: u32, rect: Rect) -> Self { self.source = Some(Source { slot, rect }); self }
    pub fn opacity(mut self, k: f32) -> Self { self.opacity = k; self }

    /// Whether this layer still changes over time (the frame loop may stop ticking when false).
    /// A layer that draws nothing at any time (zero opacity or amplitude) is not animating.
    pub fn is_animating(&self) -> bool {
        if self.silent() {
            return false;
        }
        let t = self.time;
        let rm = self.reduced_motion;
        match &self.fx {
            Fx::Glow(p) => (p.breathe > 0.0 && !rm) || p.style == GlowStyle::Aura && p.aura_speed > 0.0 && !rm,
            Fx::Pulse(p) => match p.style {
                PulseStyle::Ping { .. } => {
                    (p.repeat.is_finite() && p.repeat > 0.0) || before_end(t, p.t0, p.duration * PING_LIFE)
                }
                PulseStyle::Ripple { .. } => before_end(t, p.t0, p.duration),
                _ => !rm,
            },
            Fx::Distort(DistortParams::Shockwave { t0, duration, .. }) => before_end(t, *t0, *duration),
            Fx::Distort(DistortParams::Lens(_)) => false,
            Fx::Distort(DistortParams::ChromaSplit { glitch, .. }) => *glitch > 0.0 && !rm,
            Fx::MotionBlur(_, s) => s.is_moving(),
            Fx::Grain(g) => g.fps > 0.0 && !rm,
            Fx::Fill(p) => p.animates() && !rm,
            Fx::Electric(ElectricParams { zap: Some(t0), .. }) => before_end(t, *t0, ElectricParams::ZAP_LIFE),
            Fx::Sparkles(p @ SparkleParams { burst: Some(t0), .. }) => {
                p.life.is_finite() && p.life > 0.0 && before_end(t, *t0, p.burst_life())
            }
            _ => !rm,
        }
    }

    /// Whether the layer draws nothing whatever the time: no opacity, or an amplitude of zero.
    pub(crate) fn silent(&self) -> bool {
        if empty(self.opacity) {
            return true;
        }
        match &self.fx {
            Fx::Glow(p) => empty(p.intensity) || empty(p.heat),
            Fx::Pulse(p) => empty(p.intensity),
            Fx::Electric(p) => empty(p.intensity),
            Fx::Fire(p) => empty(p.intensity),
            Fx::Distort(DistortParams::HeatHaze { amount, .. } | DistortParams::Shockwave { amount, .. }) => empty(*amount),
            Fx::Distort(DistortParams::ChromaSplit { offset, glitch, .. }) => {
                empty(offset[0].abs()) && empty(offset[1].abs()) && empty(*glitch)
            }
            Fx::Distort(DistortParams::Lens(_) | DistortParams::Crt { .. }) => false,
            Fx::MotionBlur(..) => self.source.is_none(),
            Fx::Shimmer(p) => empty(p.intensity) && empty(p.base_alpha),
            Fx::Sparkles(p) => empty(p.intensity) || p.count == 0,
            Fx::Aurora(p) => empty(p.intensity),
            Fx::Grain(p) => empty(p.amount),
            Fx::Fill(p) => p.draws_nothing(self.shape.rect),
        }
    }
}

/// Return `x` when finite, otherwise `default`.
#[inline]
pub(crate) fn fin(x: f32, default: f32) -> f32 {
    if x.is_finite() { x } else { default }
}

/// Equivalent to `!(x > 0.0)` so NaN amplitudes are treated as zero without tripping clippy.
#[inline]
fn empty(x: f32) -> bool {
    x.is_nan() || x <= 0.0
}

/// Inclusive end `t0 + len` of a finite, positive-length one-shot window, or `None` if invalid.
#[inline]
fn window_end(t0: f32, len: f32) -> Option<f32> {
    if !t0.is_finite() || !len.is_finite() || len <= 0.0 {
        return None;
    }
    let end = t0 + len;
    end.is_finite().then_some(end)
}

/// Whether `t` lies inside a finite, positive-length one-shot window `[t0, t0 + len]`.
#[inline]
fn in_window(t: f32, t0: f32, len: f32) -> bool {
    t.is_finite() && window_end(t0, len).is_some_and(|end| t >= t0 && t <= end)
}

/// Whether a finite, positive-length one-shot window has not yet ended at finite time `t`.
#[inline]
fn before_end(t: f32, t0: f32, len: f32) -> bool {
    t.is_finite() && window_end(t0, len).is_some_and(|end| t < end)
}

/// A ping's life in multiples of its duration: the head arrives at 1, then blooms and cools.
/// `pulse.wgsl` stops drawing a shot at the same age.
const PING_LIFE: f32 = 2.2;

// ---------------------------------------------------------------- packing

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct InstRaw {
    pub rect: [f32; 4],
    pub shape: [f32; 4],
    pub bounds: [f32; 4],
    pub c0: [f32; 4],
    pub c1: [f32; 4],
    pub c2: [f32; 4],
    pub p0: [f32; 4],
    pub p1: [f32; 4],
    pub p2: [f32; 4],
    pub p3: [f32; 4],
    pub t: [f32; 4],
    pub aux: [f32; 4],
    pub aux2: [f32; 4],
    pub xf: [f32; 4],
    pub clip: [f32; 4],
    pub fade: [u32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<InstRaw>() == 256);
    assert!(std::mem::offset_of!(InstRaw, rect) == 0);
    assert!(std::mem::offset_of!(InstRaw, shape) == 16);
    assert!(std::mem::offset_of!(InstRaw, bounds) == 32);
    assert!(std::mem::offset_of!(InstRaw, c0) == 48);
    assert!(std::mem::offset_of!(InstRaw, c1) == 64);
    assert!(std::mem::offset_of!(InstRaw, c2) == 80);
    assert!(std::mem::offset_of!(InstRaw, p0) == 96);
    assert!(std::mem::offset_of!(InstRaw, p1) == 112);
    assert!(std::mem::offset_of!(InstRaw, p2) == 128);
    assert!(std::mem::offset_of!(InstRaw, p3) == 144);
    assert!(std::mem::offset_of!(InstRaw, t) == 160);
    assert!(std::mem::offset_of!(InstRaw, aux) == 176);
    assert!(std::mem::offset_of!(InstRaw, aux2) == 192);
    assert!(std::mem::offset_of!(InstRaw, xf) == 208);
    assert!(std::mem::offset_of!(InstRaw, clip) == 224);
    assert!(std::mem::offset_of!(InstRaw, fade) == 240);
};

impl InstRaw {
    #[inline]
    pub(crate) const fn to_words(&self) -> [u32; 64] {
        [
            self.rect[0].to_bits(), self.rect[1].to_bits(), self.rect[2].to_bits(), self.rect[3].to_bits(),
            self.shape[0].to_bits(), self.shape[1].to_bits(), self.shape[2].to_bits(), self.shape[3].to_bits(),
            self.bounds[0].to_bits(), self.bounds[1].to_bits(), self.bounds[2].to_bits(), self.bounds[3].to_bits(),
            self.c0[0].to_bits(), self.c0[1].to_bits(), self.c0[2].to_bits(), self.c0[3].to_bits(),
            self.c1[0].to_bits(), self.c1[1].to_bits(), self.c1[2].to_bits(), self.c1[3].to_bits(),
            self.c2[0].to_bits(), self.c2[1].to_bits(), self.c2[2].to_bits(), self.c2[3].to_bits(),
            self.p0[0].to_bits(), self.p0[1].to_bits(), self.p0[2].to_bits(), self.p0[3].to_bits(),
            self.p1[0].to_bits(), self.p1[1].to_bits(), self.p1[2].to_bits(), self.p1[3].to_bits(),
            self.p2[0].to_bits(), self.p2[1].to_bits(), self.p2[2].to_bits(), self.p2[3].to_bits(),
            self.p3[0].to_bits(), self.p3[1].to_bits(), self.p3[2].to_bits(), self.p3[3].to_bits(),
            self.t[0].to_bits(), self.t[1].to_bits(), self.t[2].to_bits(), self.t[3].to_bits(),
            self.aux[0].to_bits(), self.aux[1].to_bits(), self.aux[2].to_bits(), self.aux[3].to_bits(),
            self.aux2[0].to_bits(), self.aux2[1].to_bits(), self.aux2[2].to_bits(), self.aux2[3].to_bits(),
            self.xf[0].to_bits(), self.xf[1].to_bits(), self.xf[2].to_bits(), self.xf[3].to_bits(),
            self.clip[0].to_bits(), self.clip[1].to_bits(), self.clip[2].to_bits(), self.clip[3].to_bits(),
            self.fade[0], self.fade[1], self.fade[2], self.fade[3],
        ]
    }
}

const KIND_GLOW: usize = 0;
const KIND_PULSE: usize = 1;
const KIND_ELECTRIC: usize = 2;
const KIND_FIRE: usize = 3;
const KIND_DISTORT: usize = 4;
const KIND_MOTION: usize = 5;
const KIND_EXTRAS: usize = 6;
pub(crate) const KIND_FILL: usize = 7;
pub(crate) const KINDS: usize = 8;

/// Default blur sigma (pt) of a fully frosted lens (`LensParams::frost = 1`) and fluted glass.
pub(crate) const LENS_FROST_SIGMA: f32 = LensParams::DEFAULT_FROST_SIGMA;

/// Calm pose for looping noise effects under reduced motion: frozen at a fixed, pleasant time.
pub(crate) const CALM_T: f32 = 2.37;

impl FxLayer {
    /// Pack into an instance; `None` when the layer is idle (intensity 0, finished one-shot).
    /// Returns (kind, instance without bounds, bounds in pt).
    pub(crate) fn pack(&self) -> Option<(usize, InstRaw, Rect)> {
        if self.silent() {
            return None;
        }
        let s = self.shape;
        let r = s.rect;
        let time = fin(self.time, 0.0);
        let opacity = fin(self.opacity, 0.0).clamp(0.0, 1.0);
        let radius = if r.w.is_finite() && r.h.is_finite() {
            fin(s.radius, 0.0).min(r.w * 0.5).min(r.h * 0.5).max(0.0)
        } else {
            0.0
        };
        let mut i = InstRaw {
            rect: [fin(r.x, 0.0), fin(r.y, 0.0), fin(r.w, 0.0), fin(r.h, 0.0)],
            shape: [radius, 1.0, opacity, 0.0],
            bounds: [0.0; 4],
            c0: [0.0; 4],
            c1: [0.0; 4],
            c2: [0.0; 4],
            p0: [0.0; 4],
            p1: [0.0; 4],
            p2: [0.0; 4],
            p3: [0.0; 4],
            t: [time, (self.seed % 65_536) as f32, 0.0, if self.reduced_motion { 1.0 } else { 0.0 }],
            aux: [0.0; 4],
            aux2: self.source.map_or([0.0, 0.0, 1.0, 1.0], |s| {
                [fin(s.rect.x, 0.0), fin(s.rect.y, 0.0), fin(s.rect.w, 1.0), fin(s.rect.h, 1.0)]
            }),
            xf: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let rm = self.reduced_motion;
        let looped_t = if rm { CALM_T } else { time };
        let (kind, bounds) = match &self.fx {
            Fx::Glow(p) => {
                i.t[2] = match p.style { GlowStyle::Soft => 0.0, GlowStyle::Neon => 1.0, GlowStyle::Aura => 2.0, GlowStyle::Mask => 3.0 };
                i.c0 = p.color.v4();
                i.c1 = p.core.v4();
                i.c2 = p.third.v4();
                i.p0 = [fin(p.radius, 0.0), fin(p.intensity, 0.0), fin(p.inner, 0.0), fin(p.occlusion, 0.0)];
                i.p1 = [fin(p.breathe, 0.0), fin(p.breathe_period, 2.6), fin(p.heat, 0.0).clamp(0.0, 1.0), fin(p.hot, 0.0)];
                i.p2 = [fin(p.aura_speed, 0.0), fin(p.rim_width, 0.6), fin(p.reach, 0.0), 0.0];
                (KIND_GLOW, r.inflate(fin(i.p0[0] * i.p2[2] * (1.0 + 0.22 * i.p1[0]), 0.0)))
            }
            Fx::Pulse(p) => {
                let repeat = fin(p.repeat, 0.0);
                i.c0 = p.color.v4();
                i.c1 = p.core.v4();
                i.p0 = [p.count as f32, fin(p.period, 2.4), fin(p.reach, 0.0), fin(p.width, 0.0)];
                i.p1 = [fin(p.intensity, 0.0), fin(p.t0, 0.0), fin(p.duration, 0.75), repeat];
                i.p2 = [0.0, fin(p.lag, 0.16), fin(p.head_radius, 0.0), fin(p.occlusion, 0.0)];
                let (v, b) = match p.style {
                    PulseStyle::Radar => (0.0, r.inflate(fin(i.p0[2] + i.p0[3] * 3.2 * 4.0, 0.0))),
                    PulseStyle::Breathe => (1.0, r.inflate(fin(i.p0[2] * 5.0, 0.0))),
                    PulseStyle::Heartbeat => (2.0, r.inflate(fin(i.p0[2] + i.p0[3] * 16.0 + 2.0, 0.0))),
                    PulseStyle::Ping { from, dir, travel } => {
                        if repeat <= 0.0 && !in_window(self.time, p.t0, p.duration * PING_LIFE) {
                            return None;
                        }
                        // A zero direction points right rather than nowhere (the shader would normalise it to NaN).
                        let from_p = [fin(from[0], 0.0), fin(from[1], 0.0)];
                        let (dx, dy) = (f64::from(fin(dir[0], 0.0)), f64::from(fin(dir[1], 0.0)));
                        let l = dx.hypot(dy);
                        let d = if l > 1e-6 { [(dx / l) as f32, (dy / l) as f32] } else { [1.0, 0.0] };
                        let travel_v = fin(travel, 0.0);
                        i.aux = [from_p[0], from_p[1], d[0], d[1]];
                        i.p2[0] = travel_v;
                        let to = [from[0] + d[0] * travel_v, from[1] + d[1] * travel_v];
                        let back = [from[0] - d[0] * travel_v * 0.06, from[1] - d[1] * travel_v * 0.06];
                        (3.0, Rect::from_points(back, to).inflate(fin(i.p2[2] * 10.0 + 30.0, 30.0)))
                    }
                    PulseStyle::Ripple { at } => {
                        if !in_window(self.time, p.t0, p.duration) {
                            return None;
                        }
                        let at_p = [fin(at[0], 0.0), fin(at[1], 0.0)];
                        i.aux = [at_p[0], at_p[1], 0.0, 0.0];
                        if i.p0[2] <= 0.0 {
                            let far = corners(r)
                                .iter()
                                .map(|c| {
                                    (f64::from(fin(c[0], 0.0)) - f64::from(at_p[0]))
                                        .hypot(f64::from(fin(c[1], 0.0)) - f64::from(at_p[1]))
                                })
                                .fold(0.0f64, f64::max) as f32;
                            i.p0[2] = fin(far, f32::MAX);
                        }
                        (4.0, r.inflate(1.0))
                    }
                };
                i.t[2] = v;
                (KIND_PULSE, b)
            }
            Fx::Electric(p) => {
                i.t[0] = looped_t;
                if let Some(t0) = p.zap {
                    if !in_window(self.time, t0, ElectricParams::ZAP_LIFE) {
                        return None;
                    }
                    i.t[0] = self.time;
                }
                i.c0 = p.color.v4();
                i.c1 = p.core.v4();
                i.c2 = p.cool.v4();
                i.p0 = [fin(p.amplitude, 0.0), fin(p.frequency, 2.4), fin(p.speed, 0.0), fin(p.core_width, 0.6)];
                i.p1 = [fin(p.intensity, 0.0), fin(p.glow, 0.0), fin(p.forks, 0.0), fin(p.flicker, 0.0)];
                i.p2 = [p.strands.clamp(1, 3) as f32, fin(p.gap, 0.0), fin(p.fork_len, 0.0), fin(p.occlusion, 0.0)];
                let m = fin(i.p0[0] * 1.7 + i.p1[1] * 5.0, 0.0);
                match p.style {
                    ElectricStyle::Arc { a, b } => {
                        i.t[2] = 0.0;
                        let fa = [fin(a[0], 0.0), fin(a[1], 0.0)];
                        let fb = [fin(b[0], 0.0), fin(b[1], 0.0)];
                        i.aux = [fa[0], fa[1], fb[0], fb[1]];
                        let len = fin((f64::from(fb[0]) - f64::from(fa[0])).hypot(f64::from(fb[1]) - f64::from(fa[1])).max(1.0) as f32, f32::MAX);
                        (KIND_ELECTRIC, Rect::from_points(a, b).inflate(fin(i.p1[1] * 5.0 + i.p0[3] * 3.0 + cpu::arc_reach(p, len), 0.0)))
                    }
                    ElectricStyle::Border => {
                        i.t[2] = 1.0;
                        (KIND_ELECTRIC, r.inflate(fin(m + i.p2[1].max(0.0) + i.p2[2] * 1.3, 0.0)))
                    }
                    ElectricStyle::Charged => {
                        i.t[2] = 2.0;
                        (KIND_ELECTRIC, r.inflate(fin(m + i.p2[1].max(0.0) + i.p2[2] * 0.6, 0.0)))
                    }
                }
            }
            Fx::Fire(p) => {
                i.t[0] = looped_t;
                i.t[2] = match p.style { FireStyle::Top => 0.0, FireStyle::Border => 1.0, FireStyle::Heat => 0.0, FireStyle::Embers => 3.0 };
                i.c0 = p.low.v4();
                i.c1 = p.mid.v4();
                i.c2 = p.hot.v4();
                let height = fin(p.height, 0.0);
                let ember_rise = fin(p.ember_rise, 0.0);
                let ember_size = fin(p.ember_size, 0.0);
                let ember_life = fin(p.ember_life, 0.1);
                let sides = fin(p.sides, 0.0);
                i.p0 = [height, fin(p.scale, 20.0), fin(p.speed, 0.0), fin(p.intensity, 0.0)];
                i.p1 = [if rm { 0.0 } else { p.embers.min(40) as f32 }, ember_rise, ember_size, ember_life];
                i.p2 = [fin(p.warp, 0.0), sides, fin(p.base_glow, 0.0), fin(p.occlusion, 0.0)];
                i.p3 = [fin(p.swirl, 0.0), 0.0, 0.0, 0.0];
                // Embers: spawn up to 0.55 H, fly (v0 - vt) / drag, then drift vt for the rest of life.
                let ember_up = if p.embers > 0 && !rm {
                    let life = ember_life.max(0.1) * 1.4;
                    fin(height * 0.55 + ember_rise * (1.48 / cpu::EMBER_DRAG + 0.32 * life) + ember_size * 4.0, 0.0)
                } else {
                    0.0
                };
                let ember_side = if p.embers > 0 && !rm { fin(7.5 * ember_life.max(0.1) * 1.4 + 9.0, 0.0) } else { 0.0 };
                let b = match p.style {
                    FireStyle::Border => r.inflate(fin((height * sides * 0.3).max(2.5) * 4.6 + 2.0, 0.0)),
                    _ => {
                        // Room above the flames for the smoke they leave (simulated fire).
                        let up = fin((height * 2.6 + 8.0).max(ember_up) + 4.0, 0.0);
                        Rect::new(r.x - ember_side, r.y - up, r.w + 2.0 * ember_side, up + 4.0)
                    }
                };
                (KIND_FIRE, b)
            }
            Fx::Distort(d) => {
                let b = match *d {
                    DistortParams::HeatHaze { height, scale, speed, amount, whole_shape } => {
                        let (height, amount) = (fin(height, 0.0), fin(amount, 0.0));
                        i.t[0] = looped_t;
                        i.t[2] = 0.0;
                        i.p0 = [height, fin(scale, 14.0), fin(speed, 0.0), amount];
                        i.p1 = [whole_shape as u32 as f32, 0.0, 0.0, 0.0];
                        if whole_shape { r.inflate(fin(amount + 2.0, 2.0)) } else { Rect::new(r.x - 4.0, r.y - height - 4.0, r.w + 8.0, fin(height + 12.0, 12.0)) }
                    }
                    DistortParams::Shockwave { at, reach, width, amount, chroma, t0, duration } => {
                        if !in_window(self.time, t0, duration) {
                            return None;
                        }
                        let at_p = [fin(at[0], 0.0), fin(at[1], 0.0)];
                        let (reach, width, amount, chroma) = (fin(reach, 0.0), fin(width, 0.0), fin(amount, 0.0), fin(chroma, 0.0));
                        i.t[2] = 1.0;
                        i.aux = [at_p[0], at_p[1], 0.0, 0.0];
                        i.p0 = [reach, width, amount, chroma];
                        i.p1 = [t0, duration, 0.0, 0.0];
                        Rect::new(at[0], at[1], 0.0, 0.0).inflate(fin(reach + width * 5.0 + amount, 0.0))
                    }
                    DistortParams::Lens(l) => {
                        i.t[2] = 2.0;
                        let veil = fin(l.veil, 0.0).clamp(0.0, 1.0);
                        let frost = if l.frost_blur_pt() > 0.0 { l.frost } else { 0.0 };
                        i.xf[2] = if l.preserve_backdrop_alpha { 1.0 } else { 0.0 };
                        i.c0 = [fin(l.tint.0[0], 0.0), fin(l.tint.0[1], 0.0), fin(l.tint.0[2], 0.0), veil];
                        i.p0 = [fin(l.bevel, 0.0), fin(l.depth, 0.0), fin(l.dispersion, 0.0), fin(l.magnification, 1.0)];
                        i.p1 = [fin(l.presence, 0.0).clamp(0.0, 1.0), frost, fin(l.shadow, 0.0), fin(l.rim, 0.0)];
                        let mut b = r;
                        if let Some(s2) = l.second {
                            let r2 = if s2.rect.w.is_finite() && s2.rect.h.is_finite() {
                                fin(s2.radius, 0.0).min(s2.rect.w * 0.5).min(s2.rect.h * 0.5).max(0.0)
                            } else {
                                0.0
                            };
                            i.p2 = [fin(l.light_angle, 0.0), fin(l.tint_amount, 0.0), fin(l.union_k, 0.0), r2];
                            i.p3 = [fin(s2.rect.x, 0.0), fin(s2.rect.y, 0.0), fin(s2.rect.w, 0.0), fin(s2.rect.h, 0.0)];
                            i.shape[3] = fin(l.morph, 0.0);
                            b = b.union(s2.rect);
                        } else {
                            i.p2 = [fin(l.light_angle, 0.0), fin(l.tint_amount, 0.0), 0.0, 0.0];
                        }
                        b.inflate(28.0)
                    }
                    DistortParams::Crt { bulge, scanline, scan_depth, chroma, vignette, glow, roll, feather } => {
                        let feather = fin(feather, 0.0);
                        i.t[2] = 3.0;
                        i.p0 = [fin(bulge, 0.0), fin(scanline, 0.0), fin(scan_depth, 0.0), fin(chroma, 0.0)];
                        i.p1 = [fin(vignette, 0.0), fin(glow, 0.0), fin(roll, 0.0), feather];
                        r.inflate(feather)
                    }
                    DistortParams::ChromaSplit { offset, glitch, feather } => {
                        let feather = fin(feather, 0.0);
                        i.t[2] = 4.0;
                        i.p0 = [fin(offset[0], 0.0), fin(offset[1], 0.0), fin(glitch, 0.0), feather];
                        r.inflate(feather)
                    }
                };
                (KIND_DISTORT, b)
            }
            Fx::MotionBlur(_, ms) => {
                let count = (ms.count as usize).min(MAX_MOTION_SAMPLES) as f32;
                i.xf = [0.0, count, if ms.mode == BlurMode::Shutter { 0.0 } else { 1.0 }, 0.0];
                i.aux = [fin(ms.blur[0], 0.0), fin(ms.blur[1], 0.0), 0.0, 0.0];
                (KIND_MOTION, ms.bounds.inflate(2.0))
            }
            Fx::Shimmer(p) => {
                i.t[2] = 0.0;
                i.c0 = p.color.v4();
                i.c1 = [fin(p.base.0[0], 0.0), fin(p.base.0[1], 0.0), fin(p.base.0[2], 0.0), fin(p.base_alpha, 0.0)];
                i.p0 = [fin(p.period, 1.8), fin(p.band, 28.0), fin(p.angle, 0.0), fin(p.intensity, 0.0)];
                i.p1 = [p.use_mask as u32 as f32, fin(p.pause, 0.0), fin(p.feather, 0.0), 0.0];
                (KIND_EXTRAS, r.inflate(1.0))
            }
            Fx::Sparkles(p) => {
                if let Some(t0) = p.burst
                    && (!p.life.is_finite() || p.life <= 0.0 || !in_window(self.time, t0, p.burst_life()))
                {
                    return None;
                }
                let (margin, size) = (fin(p.margin, 0.0), fin(p.size, 0.0));
                i.t[2] = 1.0;
                i.c0 = p.color.v4();
                i.p0 = [p.count.min(64) as f32, fin(p.life, 0.0), size, fin(p.intensity, 0.0)];
                i.p1 = [margin, 0.0, 0.0, 0.0];
                (KIND_EXTRAS, r.inflate(fin(margin + size * cpu::SPARKLE_MAX_SCALE + 2.0, 2.0)))
            }
            Fx::Aurora(p) => {
                i.t[2] = 2.0;
                i.c0 = p.a.v4();
                i.c1 = p.b.v4();
                i.c2 = p.c.v4();
                i.p0 = [fin(p.scale, 120.0), fin(p.speed, 0.0), fin(p.intensity, 0.0), fin(p.feather, 0.0)];
                (KIND_EXTRAS, r.inflate(1.0))
            }
            Fx::Grain(p) => {
                i.t[2] = 3.0;
                i.p0 = [fin(p.amount, 0.0), fin(p.fps, 0.0), fin(p.feather, 0.0), 0.0];
                (KIND_EXTRAS, r.inflate(1.0))
            }
            Fx::Fill(p) => {
                let b = p.pack(&mut i, rm, self.time)?;
                let b = if r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite() { b } else { r };
                (KIND_FILL, b)
            }
        };
        Some((kind, i, bounds))
    }

    /// Second stage, only for layers that survived culling: per-frame CPU tables into `data`.
    pub(crate) fn fill_with_scratch(
        &self,
        i: &mut InstRaw,
        data: &mut Vec<[f32; 4]>,
        blue_noise: &mut Option<u32>,
        lightning: &mut cpu::LightningScratch,
    ) {
        let t = i.t[0];
        let rm = self.reduced_motion;
        match &self.fx {
            Fx::MotionBlur(_, ms) => {
                i.xf[0] = data.len() as f32;
                let count = (ms.count as usize).min(MAX_MOTION_SAMPLES);
                for x in &ms.xforms[..count] {
                    data.push([fin(x[0], 1.0), fin(x[1], 0.0), fin(x[2], 0.0), fin(x[3], 1.0)]);
                    data.push([fin(x[4], 0.0), fin(x[5], 0.0), fin(x[6], 0.0), fin(x[7], 0.0)]);
                }
            }
            Fx::Electric(p) => i.xf = cpu::electric_with_scratch(p, self.shape, t, self.seed, rm, data, lightning),
            Fx::Fire(p) => {
                if !rm && p.embers > 0 {
                    let (f, n) = cpu::embers(p, self.shape.rect, i.shape[0], t, self.seed, data);
                    i.xf = [f, n, 0.0, 0.0];
                }
            }
            Fx::Sparkles(p) => {
                let (f, n) = cpu::sparkles(p, self.shape.rect, t, self.seed, rm, data);
                i.xf = [f, n, 0.0, 0.0];
            }
            Fx::Aurora(p) => {
                let tt = if rm { CALM_T } else { t };
                i.xf = [cpu::aurora(p, self.shape.rect, tt, self.seed, data), cpu::AURORA_SAMPLES as f32, 0.0, 0.0];
            }
            Fx::Fill(p) => p.tables(i, self.shape.rect, t, self.seed, data, blue_noise),
            _ => {}
        }
    }

    /// Convenience wrapper using throwaway scratch buffers for unit tests.
    #[cfg(test)]
    pub(crate) fn fill(&self, i: &mut InstRaw, data: &mut Vec<[f32; 4]>, blue_noise: &mut Option<u32>) {
        self.fill_with_scratch(i, data, blue_noise, &mut cpu::LightningScratch::default());
    }
}
