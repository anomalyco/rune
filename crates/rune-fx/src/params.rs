use crate::{Rect, Rgb, Shape, cpu, rgb};

// ---------------------------------------------------------------- knobs

/// A tunable parameter with its range, for knobs panels.
#[derive(Clone, Copy, Debug)]
pub struct Knob {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

const fn k(name: &'static str, min: f32, max: f32, default: f32) -> Knob {
    Knob { name, min, max, default }
}

/// `const` defaults table shared by `Default` and `KNOBS` so numeric defaults cannot drift.
macro_rules! knob_defaults {
    ($ty:ident, $name:ident { $($field:ident : $fty:ty = $val:expr),* $(,)? }) => {
        struct $ty { $($field: $fty,)* }
        const $name: $ty = $ty { $($field: $val,)* };
    };
}

// ---------------------------------------------------------------- params

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlowStyle {
    /// Soft bloom outside the shape.
    Soft,
    /// Neon tube: white-hot hairline core on the border, coloured bloom both sides.
    Neon,
    /// Spectrum flowing around the border (inner rim light + outer bloom).
    Aura,
    /// Bloom of a mask texture (text, icons): needs `FxLayer::source` pointing at a `MaskPyramid`.
    Mask,
}

#[derive(Clone, Copy, Debug)]
pub struct GlowParams {
    pub style: GlowStyle,
    pub color: Rgb,
    pub core: Rgb,
    /// Aura only: the third palette colour (`color`, `core`, `third` flow around the border).
    pub third: Rgb,
    pub radius: f32,
    pub intensity: f32,
    pub inner: f32,
    pub occlusion: f32,
    pub breathe: f32,
    pub breathe_period: f32,
    /// 1 = fully lit; animate toward 0 to cool (see `Heat`).
    pub heat: f32,
    pub hot: f32,
    pub aura_speed: f32,
    pub rim_width: f32,
    pub reach: f32,
}

knob_defaults!(GlowDefaults, GLOW_DEFAULTS {
    radius: f32 = 14.0, intensity: f32 = 1.0, inner: f32 = 0.0, occlusion: f32 = 0.15,
    breathe: f32 = 0.0, breathe_period: f32 = 2.6, heat: f32 = 1.0, hot: f32 = 0.6,
    aura_speed: f32 = 0.12, rim_width: f32 = 0.6, reach: f32 = 4.5,
});

impl Default for GlowParams {
    fn default() -> Self {
        let d = GLOW_DEFAULTS;
        GlowParams {
            style: GlowStyle::Soft, color: rgb(0x7c5cff), core: rgb(0xf4f0ff), third: rgb(0x22d3ee),
            radius: d.radius, intensity: d.intensity, inner: d.inner, occlusion: d.occlusion,
            breathe: d.breathe, breathe_period: d.breathe_period, heat: d.heat, hot: d.hot,
            aura_speed: d.aura_speed, rim_width: d.rim_width, reach: d.reach,
        }
    }
}

impl GlowParams {
    pub const KNOBS: &'static [Knob] = &[
        k("radius", 1.0, 64.0, GLOW_DEFAULTS.radius),
        k("intensity", 0.0, 3.0, GLOW_DEFAULTS.intensity),
        k("inner", 0.0, 1.0, GLOW_DEFAULTS.inner),
        k("occlusion", 0.0, 1.0, GLOW_DEFAULTS.occlusion),
        k("breathe", 0.0, 1.0, GLOW_DEFAULTS.breathe),
        k("breathe_period", 0.4, 8.0, GLOW_DEFAULTS.breathe_period),
        k("heat", 0.0, 1.0, GLOW_DEFAULTS.heat),
        k("hot", 0.0, 1.0, GLOW_DEFAULTS.hot),
        k("aura_speed", 0.0, 1.0, GLOW_DEFAULTS.aura_speed),
        k("rim_width", 0.2, 3.0, GLOW_DEFAULTS.rim_width),
        k("reach", 2.0, 8.0, GLOW_DEFAULTS.reach),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PulseStyle {
    /// Rings expand outward from the shape edge.
    Radar,
    /// A halo that breathes.
    Breathe,
    /// Lub-dub glow with a short ring per beat.
    Heartbeat,
    /// A comet that launches from `from` along `dir`, travels `travel` pt with anticipation and a
    /// decelerating landing, then blooms and cools at its destination.
    Ping { from: [f32; 2], dir: [f32; 2], travel: f32 },
    /// Ripple from a tap point, confined to the shape.
    Ripple { at: [f32; 2] },
}

#[derive(Clone, Copy, Debug)]
pub struct PulseParams {
    pub style: PulseStyle,
    pub color: Rgb,
    pub core: Rgb,
    pub count: u32,
    pub period: f32,
    pub reach: f32,
    pub width: f32,
    pub intensity: f32,
    /// One-shots (ping, ripple): start time on the layer's clock.
    pub t0: f32,
    pub duration: f32,
    /// Ping: repeat interval (0 = once).
    pub repeat: f32,
    pub lag: f32,
    pub head_radius: f32,
    pub occlusion: f32,
}

knob_defaults!(PulseDefaults, PULSE_DEFAULTS {
    count: u32 = 3, period: f32 = 2.4, reach: f32 = 36.0, width: f32 = 1.6, intensity: f32 = 1.0,
    duration: f32 = 0.75, repeat: f32 = 0.0, lag: f32 = 0.16, head_radius: f32 = 2.6, occlusion: f32 = 0.15,
});

impl Default for PulseParams {
    fn default() -> Self {
        let d = PULSE_DEFAULTS;
        PulseParams {
            style: PulseStyle::Radar, color: rgb(0x3b82f6), core: rgb(0xe8f1ff),
            count: d.count, period: d.period, reach: d.reach, width: d.width, intensity: d.intensity,
            t0: 0.0, duration: d.duration, repeat: d.repeat, lag: d.lag, head_radius: d.head_radius, occlusion: d.occlusion,
        }
    }
}

impl PulseParams {
    pub const KNOBS: &'static [Knob] = &[
        k("count", 1.0, 6.0, PULSE_DEFAULTS.count as f32),
        k("period", 0.3, 6.0, PULSE_DEFAULTS.period),
        k("reach", 4.0, 200.0, PULSE_DEFAULTS.reach),
        k("width", 0.3, 8.0, PULSE_DEFAULTS.width),
        k("intensity", 0.0, 3.0, PULSE_DEFAULTS.intensity),
        k("duration", 0.1, 3.0, PULSE_DEFAULTS.duration),
        k("repeat", 0.0, 6.0, PULSE_DEFAULTS.repeat),
        k("lag", 0.02, 0.5, PULSE_DEFAULTS.lag),
        k("head_radius", 0.5, 12.0, PULSE_DEFAULTS.head_radius),
        k("occlusion", 0.0, 1.0, PULSE_DEFAULTS.occlusion),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ElectricStyle {
    Arc { a: [f32; 2], b: [f32; 2] },
    Border,
    /// Calm UI variant: low amplitude, slow crawl, travelling beads of charge, rare tiny sparks.
    Charged,
}

#[derive(Clone, Copy, Debug)]
pub struct ElectricParams {
    pub style: ElectricStyle,
    pub color: Rgb,
    pub core: Rgb,
    pub cool: Rgb,
    pub amplitude: f32,
    pub frequency: f32,
    pub speed: f32,
    pub core_width: f32,
    pub intensity: f32,
    pub glow: f32,
    pub forks: f32,
    pub flicker: f32,
    pub strands: u32,
    pub gap: f32,
    pub fork_len: f32,
    pub occlusion: f32,
    /// One strike at this time (layer clock) instead of a continuous arc: it flashes, may
    /// re-strike down the same channel, then its afterimage fades within `ZAP_LIFE`. Overlapping
    /// zaps: one layer per `OneShots` instance, seeded with the instance's seed.
    pub zap: Option<f32>,
}

knob_defaults!(ElectricDefaults, ELECTRIC_DEFAULTS {
    amplitude: f32 = 5.0, frequency: f32 = 2.4, speed: f32 = 3.2, core_width: f32 = 0.6,
    intensity: f32 = 1.0, glow: f32 = 5.0, forks: f32 = 0.55, flicker: f32 = 0.45,
    strands: u32 = 2, gap: f32 = 2.0, fork_len: f32 = 20.0, occlusion: f32 = 0.12,
});

impl Default for ElectricParams {
    fn default() -> Self {
        let d = ELECTRIC_DEFAULTS;
        ElectricParams {
            style: ElectricStyle::Border, color: rgb(0x4f8dff), core: rgb(0xeaf3ff), cool: rgb(0x7a4dff),
            amplitude: d.amplitude, frequency: d.frequency, speed: d.speed, core_width: d.core_width,
            intensity: d.intensity, glow: d.glow, forks: d.forks, flicker: d.flicker,
            strands: d.strands, gap: d.gap, fork_len: d.fork_len, occlusion: d.occlusion, zap: None,
        }
    }
}

impl ElectricParams {
    /// How long a zap lasts (s).
    pub const ZAP_LIFE: f32 = 0.5;
    pub const KNOBS: &'static [Knob] = &[
        k("amplitude", 0.0, 24.0, ELECTRIC_DEFAULTS.amplitude),
        k("frequency", 0.5, 8.0, ELECTRIC_DEFAULTS.frequency),
        k("speed", 0.0, 10.0, ELECTRIC_DEFAULTS.speed),
        k("core_width", 0.2, 3.0, ELECTRIC_DEFAULTS.core_width),
        k("intensity", 0.0, 3.0, ELECTRIC_DEFAULTS.intensity),
        k("glow", 1.0, 20.0, ELECTRIC_DEFAULTS.glow),
        k("forks", 0.0, 1.0, ELECTRIC_DEFAULTS.forks),
        k("flicker", 0.0, 1.0, ELECTRIC_DEFAULTS.flicker),
        k("strands", 1.0, 3.0, ELECTRIC_DEFAULTS.strands as f32),
        k("gap", -6.0, 12.0, ELECTRIC_DEFAULTS.gap),
        k("fork_len", 2.0, 60.0, ELECTRIC_DEFAULTS.fork_len),
        k("occlusion", 0.0, 1.0, ELECTRIC_DEFAULTS.occlusion),
    ];
    /// The calm border for UI: a charged hairline that crawls.
    pub fn charged() -> ElectricParams {
        ElectricParams {
            style: ElectricStyle::Charged,
            amplitude: 1.1,
            frequency: 3.0,
            speed: 2.0,
            core_width: 0.5,
            glow: 4.0,
            forks: 0.25,
            flicker: 0.0,
            strands: 1,
            gap: 0.5,
            fork_len: 14.0,
            intensity: 0.9,
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FireStyle {
    Top,
    Border,
    /// Subtle warm tongues for UI (use `FireParams::heat()`).
    Heat,
    Embers,
}

#[derive(Clone, Copy, Debug)]
pub struct FireParams {
    pub style: FireStyle,
    pub low: Rgb,
    pub mid: Rgb,
    pub hot: Rgb,
    pub height: f32,
    pub scale: f32,
    pub speed: f32,
    pub intensity: f32,
    pub embers: u32,
    pub ember_rise: f32,
    pub ember_size: f32,
    pub ember_life: f32,
    pub warp: f32,
    pub sides: f32,
    pub base_glow: f32,
    pub occlusion: f32,
    pub swirl: f32,
    /// How much smoke the cooling flame leaves (simulated fire only; see `FxRenderer::set_fire_sim`).
    pub smoke: f32,
}

knob_defaults!(FireDefaults, FIRE_DEFAULTS {
    height: f32 = 54.0, scale: f32 = 20.0, speed: f32 = 1.5, intensity: f32 = 1.0,
    embers: u32 = 16, ember_rise: f32 = 58.0, ember_size: f32 = 0.8, ember_life: f32 = 1.5,
    warp: f32 = 1.0, sides: f32 = 0.32, base_glow: f32 = 0.5, occlusion: f32 = 0.25,
    swirl: f32 = 0.0, smoke: f32 = 0.5,
});

impl Default for FireParams {
    fn default() -> Self {
        let d = FIRE_DEFAULTS;
        FireParams {
            style: FireStyle::Top, low: rgb(0x8a1405), mid: rgb(0xff5a14), hot: rgb(0xffc65a),
            height: d.height, scale: d.scale, speed: d.speed, intensity: d.intensity, embers: d.embers,
            ember_rise: d.ember_rise, ember_size: d.ember_size, ember_life: d.ember_life,
            warp: d.warp, sides: d.sides, base_glow: d.base_glow, occlusion: d.occlusion,
            swirl: d.swirl, smoke: d.smoke,
        }
    }
}

impl FireParams {
    pub const KNOBS: &'static [Knob] = &[
        k("height", 4.0, 160.0, FIRE_DEFAULTS.height),
        k("scale", 4.0, 80.0, FIRE_DEFAULTS.scale),
        k("speed", 0.0, 5.0, FIRE_DEFAULTS.speed),
        k("intensity", 0.0, 3.0, FIRE_DEFAULTS.intensity),
        k("embers", 0.0, 40.0, FIRE_DEFAULTS.embers as f32),
        k("ember_rise", 0.0, 200.0, FIRE_DEFAULTS.ember_rise),
        k("ember_size", 0.2, 3.0, FIRE_DEFAULTS.ember_size),
        k("ember_life", 0.2, 4.0, FIRE_DEFAULTS.ember_life),
        k("warp", 0.0, 3.0, FIRE_DEFAULTS.warp),
        k("sides", 0.0, 1.0, FIRE_DEFAULTS.sides),
        k("base_glow", 0.0, 2.0, FIRE_DEFAULTS.base_glow),
        k("occlusion", 0.0, 1.0, FIRE_DEFAULTS.occlusion),
        k("swirl", 0.0, 3.0, FIRE_DEFAULTS.swirl),
        k("smoke", 0.0, 2.0, FIRE_DEFAULTS.smoke),
    ];
    pub fn heat() -> FireParams {
        FireParams {
            style: FireStyle::Heat,
            low: rgb(0x7a1606),
            mid: rgb(0xf0601a),
            hot: rgb(0xffc062),
            height: 15.0,
            scale: 7.0,
            speed: 1.3,
            intensity: 0.8,
            embers: 4,
            ember_rise: 30.0,
            ember_size: 0.55,
            ember_life: 1.1,
            warp: 0.8,
            base_glow: 0.35,
            occlusion: 0.1,
            ..Default::default()
        }
    }
    /// Plasma: cool palette, swirling, around the border.
    pub fn plasma() -> FireParams {
        FireParams {
            style: FireStyle::Border,
            low: rgb(0x3a1690),
            mid: rgb(0x7b5cff),
            hot: rgb(0x9fe8ff),
            height: 30.0,
            scale: 16.0,
            speed: 1.1,
            intensity: 0.95,
            embers: 0,
            warp: 1.0,
            sides: 0.55,
            base_glow: 0.6,
            swirl: 0.8,
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LensParams {
    pub bevel: f32,
    pub depth: f32,
    pub dispersion: f32,
    pub magnification: f32,
    /// 0..1: glass materialises by lensing (refraction, rim and shadow ramp together), not fading.
    pub presence: f32,
    pub frost: f32,
    pub shadow: f32,
    pub rim: f32,
    pub light_angle: f32,
    pub tint: Rgb,
    pub tint_amount: f32,
    /// A second glass shape smooth-unioned with the first (gooey merge), or `None`.
    pub second: Option<Shape>,
    pub union_k: f32,
    /// 0..1: morph the union toward `second` alone.
    pub morph: f32,
    /// Blur sigma in points at `frost = 1.0` (default [`Self::DEFAULT_FROST_SIGMA`], 18.0 pt).
    ///
    /// Combined with `frost` via [`Self::frost_blur_pt`]. The backdrop blur pyramid reaches
    /// 64 device pixels (32 pt at 2× scale, 64 pt at 1×).
    pub frost_sigma: f32,
    /// 0..1: mixes the glass body toward `tint` after the multiplicative tint and under the rim
    /// light (default `0.0`).
    ///
    /// Use this for floating glass surfaces (pills, menus) that need their own colour over busy
    /// backdrops so text on top stays readable.
    pub veil: f32,
}

impl Default for LensParams {
    fn default() -> Self {
        LensParams {
            bevel: 14.0,
            depth: 16.0,
            dispersion: 0.14,
            magnification: 1.04,
            presence: 1.0,
            frost: 0.0,
            shadow: 0.35,
            rim: 1.6,
            light_angle: -2.09,
            tint: rgb(0xffffff),
            tint_amount: 0.0,
            second: None,
            union_k: 22.0,
            morph: 0.0,
            frost_sigma: Self::DEFAULT_FROST_SIGMA,
            veil: 0.0,
        }
    }
}

impl LensParams {
    /// Default blur sigma in points of a fully frosted lens (`frost = 1.0`).
    ///
    /// ```
    /// # use rune_fx::LensParams;
    /// assert_eq!(LensParams::default().frost_sigma, LensParams::DEFAULT_FROST_SIGMA);
    /// assert_eq!(LensParams::DEFAULT_FROST_SIGMA, 18.0);
    /// ```
    pub const DEFAULT_FROST_SIGMA: f32 = 18.0;

    /// Effective backdrop blur sigma in points (`frost.clamp(0.0, 1.0) * frost_sigma.max(0.0)`),
    /// returning `0.0` if either input is non-finite or non-positive.
    ///
    /// The backdrop blur pyramid reaches 64 device pixels (32 pt at 2× scale, 64 pt at 1×).
    ///
    /// ```
    /// # use rune_fx::{Fx, LensParams, Shape, rgb};
    /// let pill = LensParams {
    ///     frost: 1.0,
    ///     frost_sigma: 28.0,
    ///     tint: rgb(0x18181b),
    ///     veil: 0.6,
    ///     ..Default::default()
    /// };
    /// assert_eq!(pill.frost_blur_pt(), 28.0);
    /// let _layer = Fx::lens(pill).on(Shape::capsule(24.0, 24.0, 220.0, 48.0));
    /// ```
    pub fn frost_blur_pt(&self) -> f32 {
        if !self.frost.is_finite() || !self.frost_sigma.is_finite() {
            return 0.0;
        }
        let blur = self.frost.clamp(0.0, 1.0) * self.frost_sigma.max(0.0);
        if blur.is_finite() { blur } else { 0.0 }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DistortParams {
    HeatHaze { height: f32, scale: f32, speed: f32, amount: f32, whole_shape: bool },
    Shockwave { at: [f32; 2], reach: f32, width: f32, amount: f32, chroma: f32, t0: f32, duration: f32 },
    Lens(LensParams),
    Crt { bulge: f32, scanline: f32, scan_depth: f32, chroma: f32, vignette: f32, glow: f32, roll: f32, feather: f32 },
    ChromaSplit { offset: [f32; 2], glitch: f32, feather: f32 },
}

impl DistortParams {
    pub fn shockwave(at: [f32; 2], t0: f32) -> Self {
        DistortParams::Shockwave { at, reach: 160.0, width: 14.0, amount: 9.0, chroma: 0.35, t0, duration: 0.9 }
    }
    pub fn crt() -> Self {
        DistortParams::Crt { bulge: 0.08, scanline: 1.5, scan_depth: 0.28, chroma: 0.8, vignette: 0.6, glow: 0.35, roll: 1.0, feather: 2.0 }
    }
    pub fn chroma_split(offset: [f32; 2]) -> Self {
        DistortParams::ChromaSplit { offset, glitch: 0.0, feather: 2.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlurMode {
    /// True shutter blur: exact sub-frame poses from the analytic track.
    Shutter,
    /// Cheap fallback: taps along the instantaneous velocity from the current pose only (no track).
    Directional,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionBlurParams {
    pub mode: BlurMode,
    /// Degrees of the frame interval the shutter is open (180 = film look).
    pub shutter_angle: f32,
    pub frame_dt: f32,
    pub max_samples: u32,
    /// Target spacing between sub-frame samples, in device pixels.
    pub px_per_sample: f32,
    /// Raised-cosine shutter (soft trail ends) instead of a box.
    pub smooth_shutter: bool,
}

impl Default for MotionBlurParams {
    fn default() -> Self { Self::DEFAULT }
}

impl MotionBlurParams {
    const DEFAULT: Self = MotionBlurParams {
        mode: BlurMode::Shutter,
        shutter_angle: 180.0,
        frame_dt: 1.0 / 60.0,
        max_samples: 48,
        px_per_sample: 1.25,
        smooth_shutter: true,
    };
    pub const KNOBS: &'static [Knob] = &[
        k("shutter_angle", 0.0, 360.0, Self::DEFAULT.shutter_angle),
        k("max_samples", 1.0, 64.0, Self::DEFAULT.max_samples as f32),
        k("px_per_sample", 0.5, 6.0, Self::DEFAULT.px_per_sample),
    ];
}

/// A node's pose relative to its rest rect: translate, rotate and scale about the rect centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub x: f32,
    pub y: f32,
    pub rotation: f32,
    pub scale: f32,
    pub opacity: f32,
}

impl Default for Pose {
    fn default() -> Self {
        Pose { x: 0.0, y: 0.0, rotation: 0.0, scale: 1.0, opacity: 1.0 }
    }
}

impl Pose {
    /// Forward affine (a, b, c, d, tx, ty): screen = [a c; b d] * local + t.
    pub(crate) fn affine(&self, rest: Rect) -> [f32; 6] {
        let rune_motion::Vec2 { x: cx, y: cy } = rest.center();
        let (s, c) = self.rotation.sin_cos();
        let a = c * self.scale;
        let b = s * self.scale;
        let cc = -s * self.scale;
        let d = c * self.scale;
        let tx = cx + self.x - (a * cx + cc * cy);
        let ty = cy + self.y - (b * cx + d * cy);
        [a, b, cc, d, tx, ty]
    }
    pub fn apply(&self, rest: Rect, p: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, tx, ty] = self.affine(rest);
        [a * p[0] + c * p[1] + tx, b * p[0] + d * p[1] + ty]
    }
}

pub const MAX_MOTION_SAMPLES: usize = 64;

/// Sub-frame poses for one frame, sampled from the node's analytic track.
#[derive(Clone, Copy, Debug)]
pub struct MotionSamples {
    pub count: u32,
    pub mode: BlurMode,
    /// Per sample: inverse affine (ia, ib, ic, id, itx, ity), weight * opacity, 0.
    pub xforms: [[f32; 8]; MAX_MOTION_SAMPLES],
    /// Union of all sampled node rects (pt).
    pub bounds: Rect,
    /// Directional mode: blur vector over the whole shutter (pt).
    pub blur: [f32; 2],
    /// Largest corner travel across the shutter, in device px.
    pub travel_px: f32,
}

pub(crate) fn invert(m: [f32; 6]) -> [f32; 6] {
    let [a, b, c, d, tx, ty] = m;
    let det = a * d - b * c;
    let id = 1.0 / if det.abs() < 1e-9 { 1e-9 } else { det };
    let ia = d * id;
    let ib = -b * id;
    let ic = -c * id;
    let idd = a * id;
    [ia, ib, ic, idd, -(ia * tx + ic * ty), -(ib * tx + idd * ty)]
}

pub(crate) fn corners(r: Rect) -> [[f32; 2]; 4] {
    [[r.x, r.y], [r.x + r.w, r.y], [r.x, r.y + r.h], [r.x + r.w, r.y + r.h]]
}

impl MotionSamples {
    /// Sample `track` (a pose for any time) inside the shutter interval centred on `t`.
    /// The sample count scales with on-screen travel: 1 at rest, so a resting node costs nothing
    /// extra (`is_moving()` is false and the caller draws the node normally).
    pub fn from_track(p: &MotionBlurParams, rest: Rect, t: f32, scale: f32, track: impl Fn(f32) -> Pose) -> MotionSamples {
        let open = p.frame_dt * p.shutter_angle / 360.0;
        let t0 = t - open * 0.5;
        let t1 = t + open * 0.5;
        let pa = track(t0);
        let pb = track(t1);
        let pm = track(t);
        // Travel: max corner displacement between open, middle and close (catches rotation arcs).
        let mut travel = 0.0f32;
        for c in corners(rest) {
            let a = pa.apply(rest, c);
            let m = pm.apply(rest, c);
            let b = pb.apply(rest, c);
            let d1 = ((m[0] - a[0]).powi(2) + (m[1] - a[1]).powi(2)).sqrt();
            let d2 = ((b[0] - m[0]).powi(2) + (b[1] - m[1]).powi(2)).sqrt();
            travel = travel.max(d1 + d2);
        }
        let travel_px = travel * scale;
        let mut s = MotionSamples {
            count: 1,
            mode: p.mode,
            xforms: [[0.0; 8]; MAX_MOTION_SAMPLES],
            bounds: rest,
            blur: [0.0, 0.0],
            travel_px,
        };
        let max = (p.max_samples as usize).clamp(1, MAX_MOTION_SAMPLES);
        let want = ((travel_px / p.px_per_sample.max(0.25)).ceil() as usize).clamp(1, max);
        let put = |s: &mut MotionSamples, i: usize, pose: &Pose, w: f32| {
            let inv = invert(pose.affine(rest));
            s.xforms[i] = [inv[0], inv[1], inv[2], inv[3], inv[4], inv[5], w * pose.opacity, 0.0];
            let mut b: Option<Rect> = None;
            for c in corners(rest) {
                let q = pose.apply(rest, c);
                let r = Rect::new(q[0], q[1], 0.0, 0.0);
                b = Some(b.map_or(r, |bb| bb.union(r)));
            }
            s.bounds = if i == 0 { b.unwrap() } else { s.bounds.union(b.unwrap()) };
        };
        if want <= 1 || open <= 0.0 {
            put(&mut s, 0, &pm, 1.0);
            return s;
        }
        match p.mode {
            BlurMode::Shutter => {
                let mut w = [0.0f32; MAX_MOTION_SAMPLES];
                let mut sum = 0.0;
                for (i, wi) in w.iter_mut().enumerate().take(want) {
                    let u = (i as f32 + 0.5) / want as f32;
                    *wi = if p.smooth_shutter { 0.5 - 0.5 * (std::f32::consts::TAU * u).cos() } else { 1.0 };
                    sum += *wi;
                }
                for (i, wi) in w.iter().enumerate().take(want) {
                    let u = (i as f32 + 0.5) / want as f32;
                    let pose = track(t0 + (t1 - t0) * u);
                    put(&mut s, i, &pose, wi / sum);
                }
                s.count = want as u32;
            }
            BlurMode::Directional => {
                put(&mut s, 0, &pm, 1.0);
                s.blur = [pb.x - pa.x, pb.y - pa.y];
                let taps = want.min(32);
                s.count = taps as u32;
                // Bounds: current rect swept along the blur vector.
                let half = [s.blur[0] * 0.5, s.blur[1] * 0.5];
                let r = s.bounds;
                let a = Rect::new(r.x - half[0], r.y - half[1], r.w, r.h);
                let b = Rect::new(r.x + half[0], r.y + half[1], r.w, r.h);
                s.bounds = a.union(b);
            }
        }
        s
    }
    pub fn is_moving(&self) -> bool {
        self.count > 1
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShimmerParams {
    pub color: Rgb,
    pub base: Rgb,
    pub base_alpha: f32,
    pub period: f32,
    pub band: f32,
    pub angle: f32,
    pub intensity: f32,
    /// Sweep a mask texture (text) instead of the shape: needs `FxLayer::source`.
    pub use_mask: bool,
    pub pause: f32,
    pub feather: f32,
}

impl Default for ShimmerParams {
    fn default() -> Self {
        ShimmerParams {
            color: rgb(0xffffff),
            base: rgb(0x1c1f26),
            base_alpha: 0.0,
            period: 1.8,
            band: 28.0,
            angle: 0.35,
            intensity: 0.16,
            use_mask: false,
            pause: 0.3,
            feather: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SparkleParams {
    pub color: Rgb,
    pub count: u32,
    pub life: f32,
    pub size: f32,
    pub intensity: f32,
    pub margin: f32,
    /// A one-shot burst starting at this time (layer clock): every star pops once, flies a little
    /// way out from the shape and twinkles out within `burst_life()`. `None` twinkles forever.
    pub burst: Option<f32>,
}

impl Default for SparkleParams {
    fn default() -> Self {
        SparkleParams { color: rgb(0xffe6a8), count: 6, life: 1.5, size: 7.0, intensity: 1.0, margin: 10.0, burst: None }
    }
}

impl SparkleParams {
    /// Seconds from the start of a burst until its last star is gone.
    pub fn burst_life(&self) -> f32 {
        cpu::SPARKLE_STAGGER + self.life * cpu::BURST_LIFE * 1.3
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AuroraParams {
    pub a: Rgb,
    pub b: Rgb,
    pub c: Rgb,
    pub scale: f32,
    pub speed: f32,
    pub intensity: f32,
    pub feather: f32,
}

impl Default for AuroraParams {
    fn default() -> Self {
        AuroraParams {
            a: rgb(0x16c79a),
            b: rgb(0x3b6cff),
            c: rgb(0xa23bff),
            scale: 120.0,
            speed: 0.25,
            intensity: 0.5,
            feather: 40.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GrainParams {
    pub amount: f32,
    /// 0 = static grain (no temporal shimmer); otherwise re-rolls at this rate.
    pub fps: f32,
    pub feather: f32,
}

impl Default for GrainParams {
    fn default() -> Self {
        GrainParams { amount: 0.03, fps: 0.0, feather: 0.0 }
    }
}

#[cfg(test)]
#[path = "params_tests.rs"]
mod tests;

