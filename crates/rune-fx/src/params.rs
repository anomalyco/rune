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

/// Declares an effect `*Params` struct, its `Default` impl, and (with `[knobs]`) its
/// `pub const KNOBS: &'static [Knob]` slice from one field list so numeric defaults never drift.
macro_rules! knob_defaults {
    (@knobs [$($acc:expr,)*] $(#[$fmeta:meta])* $fvis:vis $field:ident : $fty:ty = $val:expr => ($min:expr, $max:expr), $($rest:tt)*) => {
        knob_defaults!(
            @knobs [$($acc,)* k(stringify!($field), $min, $max, { const V: $fty = $val; V as f32 }),]
            $($rest)*
        )
    };
    (@knobs [$($acc:expr,)*] $(#[$fmeta:meta])* $fvis:vis $field:ident : $fty:ty = $val:expr, $($rest:tt)*) => {
        knob_defaults!(@knobs [$($acc,)*] $($rest)*)
    };
    (@knobs [$($acc:expr,)*]) => { &[$($acc),*] };
    (
        $(#[$meta:meta])*
        $vis:vis struct $ty:ident [knobs] {
            $($(#[$fmeta:meta])* $fvis:vis $field:ident : $fty:ty = $val:expr $(=> ($min:expr, $max:expr))?),* $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis struct $ty {
            $($(#[$fmeta])* $fvis $field: $fty,)*
        }
        impl Default for $ty {
            fn default() -> Self { Self { $($field: $val,)* } }
        }
        impl $ty {
            #[allow(clippy::unnecessary_cast)]
            pub const KNOBS: &'static [Knob] = knob_defaults!(
                @knobs []
                $($(#[$fmeta])* $fvis $field : $fty = $val $(=> ($min, $max))?,)*
            );
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $ty:ident {
            $($(#[$fmeta:meta])* $fvis:vis $field:ident : $fty:ty = $val:expr),* $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis struct $ty {
            $($(#[$fmeta])* $fvis $field: $fty,)*
        }
        impl Default for $ty {
            fn default() -> Self { Self { $($field: $val,)* } }
        }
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

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct GlowParams [knobs] {
        pub style: GlowStyle = GlowStyle::Soft,
        pub color: Rgb = rgb(0x7c5cff),
        pub core: Rgb = rgb(0xf4f0ff),
        /// Aura only: the third palette colour (`color`, `core`, `third` flow around the border).
        pub third: Rgb = rgb(0x22d3ee),
        pub radius: f32 = 14.0 => (1.0, 64.0),
        pub intensity: f32 = 1.0 => (0.0, 3.0),
        pub inner: f32 = 0.0 => (0.0, 1.0),
        pub occlusion: f32 = 0.15 => (0.0, 1.0),
        pub breathe: f32 = 0.0 => (0.0, 1.0),
        pub breathe_period: f32 = 2.6 => (0.4, 8.0),
        /// 1 = fully lit; animate toward 0 to cool (see `Heat`).
        pub heat: f32 = 1.0 => (0.0, 1.0),
        pub hot: f32 = 0.6 => (0.0, 1.0),
        pub aura_speed: f32 = 0.12 => (0.0, 1.0),
        pub rim_width: f32 = 0.6 => (0.2, 3.0),
        pub reach: f32 = 4.5 => (2.0, 8.0),
    }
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

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct PulseParams [knobs] {
        pub style: PulseStyle = PulseStyle::Radar,
        pub color: Rgb = rgb(0x3b82f6),
        pub core: Rgb = rgb(0xe8f1ff),
        pub count: u32 = 3 => (1.0, 6.0),
        pub period: f32 = 2.4 => (0.3, 6.0),
        pub reach: f32 = 36.0 => (4.0, 200.0),
        pub width: f32 = 1.6 => (0.3, 8.0),
        pub intensity: f32 = 1.0 => (0.0, 3.0),
        /// One-shots (ping, ripple): start time on the layer's clock.
        pub t0: f32 = 0.0,
        pub duration: f32 = 0.75 => (0.1, 3.0),
        /// Ping: repeat interval (0 = once).
        pub repeat: f32 = 0.0 => (0.0, 6.0),
        pub lag: f32 = 0.16 => (0.02, 0.5),
        pub head_radius: f32 = 2.6 => (0.5, 12.0),
        pub occlusion: f32 = 0.15 => (0.0, 1.0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ElectricStyle {
    Arc { a: [f32; 2], b: [f32; 2] },
    Border,
    /// Calm UI variant: low amplitude, slow crawl, travelling beads of charge, rare tiny sparks.
    Charged,
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct ElectricParams [knobs] {
        pub style: ElectricStyle = ElectricStyle::Border,
        pub color: Rgb = rgb(0x4f8dff),
        pub core: Rgb = rgb(0xeaf3ff),
        pub cool: Rgb = rgb(0x7a4dff),
        pub amplitude: f32 = 5.0 => (0.0, 24.0),
        pub frequency: f32 = 2.4 => (0.5, 8.0),
        pub speed: f32 = 3.2 => (0.0, 10.0),
        pub core_width: f32 = 0.6 => (0.2, 3.0),
        pub intensity: f32 = 1.0 => (0.0, 3.0),
        pub glow: f32 = 5.0 => (1.0, 20.0),
        pub forks: f32 = 0.55 => (0.0, 1.0),
        pub flicker: f32 = 0.45 => (0.0, 1.0),
        pub strands: u32 = 2 => (1.0, 3.0),
        pub gap: f32 = 2.0 => (-6.0, 12.0),
        pub fork_len: f32 = 20.0 => (2.0, 60.0),
        pub occlusion: f32 = 0.12 => (0.0, 1.0),
        /// One strike at this time (layer clock) instead of a continuous arc: it flashes, may
        /// re-strike down the same channel, then its afterimage fades within `ZAP_LIFE`. Overlapping
        /// zaps: one layer per `OneShots` instance, seeded with the instance's seed.
        pub zap: Option<f32> = None,
    }
}

impl ElectricParams {
    /// How long a zap lasts (s).
    pub const ZAP_LIFE: f32 = 0.5;

    /// The calm border for UI: a charged hairline that crawls.
    pub fn charged() -> ElectricParams {
        ElectricParams {
            style: ElectricStyle::Charged, amplitude: 1.1, frequency: 3.0, speed: 2.0,
            core_width: 0.5, glow: 4.0, forks: 0.25, flicker: 0.0, strands: 1, gap: 0.5,
            fork_len: 14.0, intensity: 0.9, ..Default::default()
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

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct FireParams [knobs] {
        pub style: FireStyle = FireStyle::Top,
        pub low: Rgb = rgb(0x8a1405),
        pub mid: Rgb = rgb(0xff5a14),
        pub hot: Rgb = rgb(0xffc65a),
        pub height: f32 = 54.0 => (4.0, 160.0),
        pub scale: f32 = 20.0 => (4.0, 80.0),
        pub speed: f32 = 1.5 => (0.0, 5.0),
        pub intensity: f32 = 1.0 => (0.0, 3.0),
        pub embers: u32 = 16 => (0.0, 40.0),
        pub ember_rise: f32 = 58.0 => (0.0, 200.0),
        pub ember_size: f32 = 0.8 => (0.2, 3.0),
        pub ember_life: f32 = 1.5 => (0.2, 4.0),
        pub warp: f32 = 1.0 => (0.0, 3.0),
        pub sides: f32 = 0.32 => (0.0, 1.0),
        pub base_glow: f32 = 0.5 => (0.0, 2.0),
        pub occlusion: f32 = 0.25 => (0.0, 1.0),
        pub swirl: f32 = 0.0 => (0.0, 3.0),
        /// How much smoke the cooling flame leaves (simulated fire only; see `FxRenderer::set_fire_sim`).
        pub smoke: f32 = 0.5 => (0.0, 2.0),
    }
}

impl FireParams {
    pub fn heat() -> FireParams {
        FireParams {
            style: FireStyle::Heat, low: rgb(0x7a1606), mid: rgb(0xf0601a), hot: rgb(0xffc062),
            height: 15.0, scale: 7.0, speed: 1.3, intensity: 0.8, embers: 4, ember_rise: 30.0,
            ember_size: 0.55, ember_life: 1.1, warp: 0.8, base_glow: 0.35, occlusion: 0.1,
            ..Default::default()
        }
    }
    /// Plasma: cool palette, swirling, around the border.
    pub fn plasma() -> FireParams {
        FireParams {
            style: FireStyle::Border, low: rgb(0x3a1690), mid: rgb(0x7b5cff), hot: rgb(0x9fe8ff),
            height: 30.0, scale: 16.0, speed: 1.1, intensity: 0.95, embers: 0, warp: 1.0,
            sides: 0.55, base_glow: 0.6, swirl: 0.8, ..Default::default()
        }
    }
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct LensParams {
        pub bevel: f32 = 14.0,
        pub depth: f32 = 16.0,
        pub dispersion: f32 = 0.14,
        pub magnification: f32 = 1.04,
        /// 0..1: glass materialises by lensing (refraction, rim and shadow ramp together), not fading.
        pub presence: f32 = 1.0,
        pub frost: f32 = 0.0,
        pub shadow: f32 = 0.35,
        pub rim: f32 = 1.6,
        pub light_angle: f32 = -2.09,
        pub tint: Rgb = rgb(0xffffff),
        pub tint_amount: f32 = 0.0,
        /// A second glass shape smooth-unioned with the first (gooey merge), or `None`.
        pub second: Option<Shape> = None,
        pub union_k: f32 = 22.0,
        /// 0..1: morph the union toward `second` alone.
        pub morph: f32 = 0.0,
        /// Blur sigma in points at `frost = 1.0` (default [`Self::DEFAULT_FROST_SIGMA`], 18.0 pt).
        ///
        /// Combined with `frost` via [`Self::frost_blur_pt`]. The backdrop blur pyramid reaches
        /// 64 device pixels (32 pt at 2× scale, 64 pt at 1×).
        pub frost_sigma: f32 = Self::DEFAULT_FROST_SIGMA,
        /// 0..1: mixes the glass body toward `tint` after the multiplicative tint and under the rim
        /// light (default `0.0`).
        ///
        /// Use this for floating glass surfaces (pills, menus) that need their own colour over busy
        /// backdrops so text on top stays readable.
        pub veil: f32 = 0.0,
        /// When `true`, preserves transparency where the sampled backdrop has `alpha < 1.0` (such
        /// as a punched `El::native_view_under` region) instead of forcing output alpha to `1.0`,
        /// blending the tinted glass veil over the transparent backdrop (default `false`).
        pub preserve_backdrop_alpha: bool = false,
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

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct MotionBlurParams [knobs] {
        pub mode: BlurMode = BlurMode::Shutter,
        /// Degrees of the frame interval the shutter is open (180 = film look).
        pub shutter_angle: f32 = 180.0 => (0.0, 360.0),
        pub frame_dt: f32 = 1.0 / 60.0,
        pub max_samples: u32 = 48 => (1.0, 64.0),
        /// Target spacing between sub-frame samples, in device pixels.
        pub px_per_sample: f32 = 1.25 => (0.5, 6.0),
        /// Raised-cosine shutter (soft trail ends) instead of a box.
        pub smooth_shutter: bool = true,
    }
}

knob_defaults! {
    /// A node's pose relative to its rest rect: translate, rotate and scale about the rect centre.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Pose {
        pub x: f32 = 0.0,
        pub y: f32 = 0.0,
        pub rotation: f32 = 0.0,
        pub scale: f32 = 1.0,
        pub opacity: f32 = 1.0,
    }
}

impl Pose {
    /// Forward affine (a, b, c, d, tx, ty): screen = [a c; b d] * local + t.
    pub(crate) fn affine(&self, rest: Rect) -> [f32; 6] {
        let rune_motion::Vec2 { x: cx, y: cy } = rest.center();
        let (s, c) = self.rotation.sin_cos();
        let (a, b, cc, d) = (c * self.scale, s * self.scale, -s * self.scale, c * self.scale);
        [a, b, cc, d, cx + self.x - (a * cx + cc * cy), cy + self.y - (b * cx + d * cy)]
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

const IDENTITY_AFFINE: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(crate) fn invert(m: [f32; 6]) -> [f32; 6] {
    if !m.into_iter().all(f32::is_finite) {
        return IDENTITY_AFFINE;
    }
    let [a, b, c, d, tx, ty] = m;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1e-9 {
        return IDENTITY_AFFINE;
    }
    let id = 1.0 / det;
    let (ia, ib, ic, idd) = (d * id, -b * id, -c * id, a * id);
    let inv = [ia, ib, ic, idd, -(ia * tx + ic * ty), -(ib * tx + idd * ty)];
    if inv.into_iter().all(f32::is_finite) { inv } else { IDENTITY_AFFINE }
}

pub(crate) fn corners(r: Rect) -> [[f32; 2]; 4] {
    [[r.x, r.y], [r.x + r.w, r.y], [r.x, r.y + r.h], [r.x + r.w, r.y + r.h]]
}

impl MotionSamples {
    /// Sample `track` (a pose for any time) inside the shutter interval centred on `t`.
    /// The sample count scales with on-screen travel: 1 at rest, so a resting node costs nothing
    /// extra (`is_moving()` is false and the caller draws the node normally).
    pub fn from_track(p: &MotionBlurParams, rest: Rect, t: f32, scale: f32, track: impl Fn(f32) -> Pose) -> MotionSamples {
        let mut s = MotionSamples {
            count: 1, mode: p.mode, xforms: [[0.0; 8]; MAX_MOTION_SAMPLES],
            bounds: rest, blur: [0.0, 0.0], travel_px: 0.0,
        };
        if !t.is_finite() {
            let [ia, ib, ic, id, itx, ity] = IDENTITY_AFFINE;
            s.xforms[0] = [ia, ib, ic, id, itx, ity, 1.0, 0.0];
            return s;
        }
        let put = |s: &mut MotionSamples, i: usize, pose: &Pose, w: f32| {
            let inv = invert(pose.affine(rest));
            let op = if pose.opacity.is_finite() { pose.opacity } else { 0.0 };
            s.xforms[i] = [inv[0], inv[1], inv[2], inv[3], inv[4], inv[5], w * op, 0.0];
            let mut b: Option<Rect> = None;
            for c in corners(rest) {
                let q = pose.apply(rest, c);
                let r = Rect::new(q[0], q[1], 0.0, 0.0);
                b = Some(b.map_or(r, |bb| bb.union(r)));
            }
            s.bounds = if i == 0 { b.unwrap() } else { s.bounds.union(b.unwrap()) };
        };
        let open_raw = p.frame_dt * p.shutter_angle / 360.0;
        let open = if p.frame_dt.is_finite() && p.shutter_angle.is_finite() && open_raw.is_finite() && open_raw > 0.0 {
            open_raw
        } else {
            0.0
        };
        let (t0, t1) = (t - open * 0.5, t + open * 0.5);
        let pm = track(t);
        if open <= 0.0 || !t0.is_finite() || !t1.is_finite() || !scale.is_finite() || scale <= 0.0 {
            put(&mut s, 0, &pm, 1.0);
            return s;
        }
        let (pa, pb) = (track(t0), track(t1));
        // Travel: max corner displacement between open, middle and close (catches rotation arcs).
        let mut travel = 0.0f32;
        for c in corners(rest) {
            let (a, m, b) = (pa.apply(rest, c), pm.apply(rest, c), pb.apply(rest, c));
            let (dx1, dy1) = (m[0] - a[0], m[1] - a[1]);
            let (dx2, dy2) = (b[0] - m[0], b[1] - m[1]);
            let d1 = (dx1 * dx1 + dy1 * dy1).sqrt();
            let d2 = (dx2 * dx2 + dy2 * dy2).sqrt();
            let seg = d1 + d2;
            if seg.is_finite() {
                travel = travel.max(seg);
            }
        }
        let travel_px = travel * scale;
        s.travel_px = if travel_px.is_finite() { travel_px } else { 0.0 };
        let px_per_sample = if p.px_per_sample.is_finite() { p.px_per_sample.max(0.25) } else { 1.25 };
        let max = (p.max_samples as usize).clamp(1, MAX_MOTION_SAMPLES);
        let want = if s.travel_px > 0.0 {
            ((s.travel_px / px_per_sample).ceil() as usize).clamp(1, max)
        } else {
            1
        };
        if want <= 1 {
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
                let dt = t1 - t0;
                for (i, wi) in w.iter().enumerate().take(want) {
                    let u = (i as f32 + 0.5) / want as f32;
                    let ti = if dt.is_finite() { t0 + dt * u } else { t0 * (1.0 - u) + t1 * u };
                    put(&mut s, i, &track(if ti.is_finite() { ti } else { t }), wi / sum);
                }
                s.count = want as u32;
            }
            BlurMode::Directional => {
                put(&mut s, 0, &pm, 1.0);
                let (bx, by) = (pb.x - pa.x, pb.y - pa.y);
                s.blur = if bx.is_finite() && by.is_finite() { [bx, by] } else { [0.0, 0.0] };
                s.count = want.min(32) as u32;
                // Bounds: current rect swept along the blur vector.
                let (hx, hy) = (s.blur[0] * 0.5, s.blur[1] * 0.5);
                let r = s.bounds;
                s.bounds = Rect::new(r.x - hx, r.y - hy, r.w, r.h).union(Rect::new(r.x + hx, r.y + hy, r.w, r.h));
            }
        }
        s
    }
    pub fn is_moving(&self) -> bool {
        self.count > 1
    }
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct ShimmerParams {
        pub color: Rgb = rgb(0xffffff),
        pub base: Rgb = rgb(0x1c1f26),
        pub base_alpha: f32 = 0.0,
        pub period: f32 = 1.8,
        pub band: f32 = 28.0,
        pub angle: f32 = 0.35,
        pub intensity: f32 = 0.16,
        /// Sweep a mask texture (text) instead of the shape: needs `FxLayer::source`.
        pub use_mask: bool = false,
        pub pause: f32 = 0.3,
        pub feather: f32 = 0.0,
    }
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct SparkleParams {
        pub color: Rgb = rgb(0xffe6a8),
        pub count: u32 = 6,
        pub life: f32 = 1.5,
        pub size: f32 = 7.0,
        pub intensity: f32 = 1.0,
        pub margin: f32 = 10.0,
        /// A one-shot burst starting at this time (layer clock): every star pops once, flies a little
        /// way out from the shape and twinkles out within `burst_life()`. `None` twinkles forever.
        pub burst: Option<f32> = None,
    }
}

impl SparkleParams {
    /// Seconds from the start of a burst until its last star is gone.
    pub fn burst_life(&self) -> f32 {
        cpu::SPARKLE_STAGGER + self.life * cpu::BURST_LIFE * 1.3
    }
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct AuroraParams {
        pub a: Rgb = rgb(0x16c79a),
        pub b: Rgb = rgb(0x3b6cff),
        pub c: Rgb = rgb(0xa23bff),
        pub scale: f32 = 120.0,
        pub speed: f32 = 0.25,
        pub intensity: f32 = 0.5,
        pub feather: f32 = 40.0,
    }
}

knob_defaults! {
    #[derive(Clone, Copy, Debug)]
    pub struct GrainParams {
        pub amount: f32 = 0.03,
        /// 0 = static grain (no temporal shimmer); otherwise re-rolls at this rate.
        pub fps: f32 = 0.0,
        pub feather: f32 = 0.0,
    }
}

#[cfg(test)]
#[path = "params_tests.rs"]
mod tests;