//! Certified root 1D vertical `.scroll_fade(...)` scrim specification and pure per-frame GPU
//! `Instance` evaluator for the zero-shader-change `PoseOnly` fast path.
//!
//! Over a proven flat opaque `Kind::Rect` backdrop `B` (`B.a == 1.0`) covering the active fade
//! band, drawing scrolling rows onto `B` and then drawing a stationary `PoseBindMode::Normal`
//! `Kind::Rect` scrim with `SourceOver` output `B * (1 - f(y))` produces
//! `f * C + (1 - f * a_c) * B`, matching isolated group fade algebraically in a single pass with
//! two fixed scrim slots (`[top_scrim, bottom_scrim]`) so `total_instances` stays invariant across
//! every scroll offset.

use core::hash::Hash as _;

use bytemuck::Zeroable as _;
use rune_paint::{Instance, KIND_RECT, pack_fade};

/// Fixed inline scrim-quad count reserved right after `retained` when root `.scroll_fade` is
/// certified (`[top_scrim, bottom_scrim]`; inactive edges emit zero-size `Kind::Rect`s).
pub const POSE_MAX_FADE_QUADS: usize = 2;

/// Zero-initialized `[Instance; POSE_MAX_FADE_QUADS]` constant (bit-identical to
/// `[Instance::zeroed(); POSE_MAX_FADE_QUADS]`) usable in `const` contexts and test fixtures.
pub const ZERO_FADE_QUADS: [Instance; POSE_MAX_FADE_QUADS] = [Instance {
    rect: [0.0; 4],
    radii: [0.0; 4],
    fill: [0.0; 4],
    border: [0.0; 4],
    params: [0.0; 4],
    uv: [0.0; 4],
    clip: [0.0; 4],
    fade: [0; 4],
}; POSE_MAX_FADE_QUADS];

/// Default hidden extent (points) at which a `ScrollFade::strength` ramp reaches full opacity
/// (matching `rune_runtime::runtime::scroll::edge::FADE_IN`).
const DEFAULT_FULL_AT_PT: f64 = 15.0;

/// Paint-time metadata captured when root vertical `.scroll_fade(...)` was skipped on an eligible
/// stationary retained scrollport so `close_open_retained_capture_impl` can certify the prefix
/// backdrop and compute the final [`RetainedScrollFadeSpec`], or trigger a single fallback retry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollFadeCapture {
    /// `false` when child-0 `below_sticky` inset computation failed closed; signals close to
    /// abort the capture and trigger a single fallback retry so full-paint `scroll_edge_fade` runs.
    pub valid: bool,
    /// `true` when a stuck direct child-0 `.sticky_top` header drives `fade_below_header`.
    pub has_below_sticky_header: bool,
    /// Device-pixel inset below the scrollport's unclipped top edge (`(base_bounds.y * s).round()`)
    /// where scrolling rows and the top fade begin.
    pub top_inset_px: f32,
    /// Logical vertical scroll offset origin subtracted when computing top hidden extent.
    pub top_hidden_origin_y: f64,
}

impl ScrollFadeCapture {
    /// Sentinel recording that root `.scroll_fade` was skipped during capture but inset
    /// certification failed closed (requiring a single fallback retry on close).
    pub const INVALID: Self = Self {
        valid: false,
        has_below_sticky_header: false,
        top_inset_px: 0.0,
        top_hidden_origin_y: 0.0,
    };
}

/// One certified vertical edge (top or bottom) of a root `.scroll_fade(...)` specification.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RetainedScrollFadeEdge {
    /// Nominal fade band width in logical points (`0.0` disables this edge).
    pub width_pt: f32,
    /// Hidden extent in logical points at which a strength fade reaches `1.0` (`0.0` -> `15.0`).
    pub full_at_pt: f32,
    /// `true` for `ScrollFade::feather` (width grows with hidden extent up to `width_pt`).
    pub feather: bool,
    /// `true` for linear ramp (`pack_fade` negative width), `false` for smoothstep (positive).
    pub linear: bool,
    /// Certified flat opaque backdrop `Instance::fill` copied verbatim in the renderer's working
    /// color space (premultiplied linear or premultiplied sRGB when `srgb_blend` is enabled).
    pub backdrop_fill: [f32; 4],
}

impl RetainedScrollFadeEdge {
    /// Bit-exact equality across all fields (matching [`Self::hash_into`]).
    #[inline]
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.width_pt.to_bits() == other.width_pt.to_bits()
            && self.full_at_pt.to_bits() == other.full_at_pt.to_bits()
            && self.feather == other.feather
            && self.linear == other.linear
            && self.backdrop_fill.map(f32::to_bits) == other.backdrop_fill.map(f32::to_bits)
    }

    /// Mixes all fields bit-exact into `h`.
    #[inline]
    pub fn hash_into(&self, h: &mut rune_motion::Fx) {
        self.width_pt.to_bits().hash(h);
        self.full_at_pt.to_bits().hash(h);
        self.feather.hash(h);
        self.linear.hash(h);
        for c in self.backdrop_fill {
            c.to_bits().hash(h);
        }
    }
}

/// Certified 1D vertical root `.scroll_fade(...)` specification carried inline on
/// [`RetainedLayerContent`](crate::RetainedLayerContent) and
/// [`ArmedPoseLayer`](super::ArmedPoseLayer).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RetainedScrollFadeSpec {
    /// Top (start) fade edge (`width_pt == 0.0` when disabled).
    pub top: RetainedScrollFadeEdge,
    /// Bottom (end) fade edge (`width_pt == 0.0` when disabled).
    pub bottom: RetainedScrollFadeEdge,
    /// Logical vertical scroll offset origin subtracted when computing `top` hidden extent (`0.0`
    /// normally, or `y_stick` for a stuck direct child-0 `below_sticky` header).
    pub top_hidden_origin_y: f64,
    /// Logical maximum vertical scroll offset (`ScrollState::max`) used for `bottom` hidden extent.
    pub scroll_max_y: f64,
    /// Whole device-pixel inset below the visible outer clip top (`scissor_px[1]`) where scrolling
    /// rows and the top fade begin (`0.0` when no stuck root `below_sticky` child-0 header extends
    /// below `scissor_px[1]`).
    pub top_inset_px: f32,
    /// DPI scale factor (`device px / logical pt`) at capture time.
    pub dpi_scale: f32,
}

impl RetainedScrollFadeSpec {
    /// Bit-exact equality across all fields (matching [`Self::hash_into`]).
    #[inline]
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.top.bit_eq(&other.top)
            && self.bottom.bit_eq(&other.bottom)
            && self.top_hidden_origin_y.to_bits() == other.top_hidden_origin_y.to_bits()
            && self.scroll_max_y.to_bits() == other.scroll_max_y.to_bits()
            && self.top_inset_px.to_bits() == other.top_inset_px.to_bits()
            && self.dpi_scale.to_bits() == other.dpi_scale.to_bits()
    }

    /// Bit-exact equality for two optional [`RetainedScrollFadeSpec`] values.
    #[inline]
    pub fn opt_bit_eq(a: Option<&Self>, b: Option<&Self>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(x), Some(y)) => x.bit_eq(y),
            _ => false,
        }
    }

    /// Mixes all fields bit-exact into `h`.
    #[inline]
    pub fn hash_into(&self, h: &mut rune_motion::Fx) {
        self.top.hash_into(h);
        self.bottom.hash_into(h);
        self.top_hidden_origin_y.to_bits().hash(h);
        self.scroll_max_y.to_bits().hash(h);
        self.top_inset_px.to_bits().hash(h);
        self.dpi_scale.to_bits().hash(h);
    }

    /// Mixes an optional [`RetainedScrollFadeSpec`] bit-exact into `h`.
    #[inline]
    pub fn opt_hash_into(spec: Option<&Self>, h: &mut rune_motion::Fx) {
        match spec {
            Some(sf) => {
                1u8.hash(h);
                sf.hash_into(h);
            }
            None => 0u8.hash(h),
        }
    }

    /// Computes the clamped integer top device-pixel row of `rows_scissor_px` inside `scissor_px`.
    #[inline]
    pub fn rows_scissor_top_px(&self, scissor_px: [u32; 4]) -> u32 {
        let sy = scissor_px[1];
        let sy1 = sy.saturating_add(scissor_px[3]);
        let inset = if self.top_inset_px.is_finite() && self.top_inset_px > 0.0 {
            self.top_inset_px.round() as u32
        } else {
            0
        };
        sy.saturating_add(inset).min(sy1)
    }

    /// Evaluates the two fixed `[top_scrim, bottom_scrim]` `Kind::Rect` instances for logical
    /// vertical offset `scroll_y` inside device-pixel `rows_rect_px` (`[x0, y0, x1, y1]`).
    ///
    /// Inactive edges (zero width, zero hidden extent, or empty `rows_rect_px`) emit
    /// `Instance::zeroed()`. Interior frames at saturated strength emit bit-identical bytes so
    /// the GPU uploader writes `0` bytes.
    pub fn evaluate(&self, scroll_y: f32, rows_rect_px: [f32; 4]) -> [Instance; POSE_MAX_FADE_QUADS] {
        let y = f64::from(scroll_y);
        let top_hidden = (y - self.top_hidden_origin_y).max(0.0);
        let bot_hidden = (self.scroll_max_y - y).max(0.0);
        [
            evaluate_edge(&self.top, false, top_hidden, self.dpi_scale, rows_rect_px),
            evaluate_edge(&self.bottom, true, bot_hidden, self.dpi_scale, rows_rect_px),
        ]
    }
}

/// Evaluates `(fade_count, fade_quads, rows_scissor_top_px)` for a [`PosePlan`](super::PosePlan).
#[inline]
pub fn evaluate_plan_fade(
    scroll_fade: Option<RetainedScrollFadeSpec>,
    scroll_y: f32,
    scissor_px: [u32; 4],
) -> (u8, [Instance; POSE_MAX_FADE_QUADS], u32) {
    match scroll_fade {
        Some(sf) => {
            let rows_top = sf.rows_scissor_top_px(scissor_px);
            let rows_rect = [
                scissor_px[0] as f32,
                rows_top as f32,
                scissor_px[0].saturating_add(scissor_px[2]) as f32,
                scissor_px[1].saturating_add(scissor_px[3]) as f32,
            ];
            (
                POSE_MAX_FADE_QUADS as u8,
                sf.evaluate(scroll_y, rows_rect),
                rows_top,
            )
        }
        None => (0, ZERO_FADE_QUADS, scissor_px[1]),
    }
}

#[inline]
fn evaluate_edge(
    edge: &RetainedScrollFadeEdge,
    is_bottom: bool,
    hidden_pt: f64,
    scale: f32,
    rows_rect_px: [f32; 4],
) -> Instance {
    let [x0, y0, x1, y1] = rows_rect_px;
    if edge.width_pt <= 0.0
        || !edge.width_pt.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
        || !hidden_pt.is_finite()
        || hidden_pt <= 0.0
        || !(x1 > x0 && y1 > y0)
    {
        return Instance::zeroed();
    }
    let w_nom_px = (edge.width_pt * scale).clamp(0.0, 65504.0);
    if w_nom_px <= 1e-4 {
        return Instance::zeroed();
    }
    let (fill, opacity, band_w, signed_fade_w) = if edge.feather {
        let w_px = w_nom_px.min((hidden_pt as f32) * scale).clamp(0.0, 65504.0);
        if w_px <= 1e-4 {
            return Instance::zeroed();
        }
        let fw = if edge.linear { -w_px } else { w_px };
        (edge.backdrop_fill, 1.0, w_px, fw)
    } else {
        let full = if edge.full_at_pt > 0.0 && edge.full_at_pt.is_finite() {
            f64::from(edge.full_at_pt)
        } else {
            DEFAULT_FULL_AT_PT
        };
        let strength = (hidden_pt / full).clamp(0.0, 1.0) as f32;
        if strength <= 0.0 {
            return Instance::zeroed();
        }
        if edge.linear {
            let (fill, op) = if strength >= 1.0 {
                (edge.backdrop_fill, 1.0)
            } else {
                // Match `rune_runtime::runtime::scroll::edge::partial_linear`'s `0.995` offset
                // clamp (`eff_strength = 1.0 - min(1.0 - strength, 0.995)`).
                let eff_strength = 1.0 - (1.0 - strength).min(0.995);
                (edge.backdrop_fill.map(|c| c * eff_strength), eff_strength)
            };
            let band_w = w_nom_px.min(65504.0 * op);
            (fill, op, band_w, -band_w)
        } else {
            // Smoothstep complement: `1 - smoothstep(offset + (1 - offset) * u) = smoothstep((W - d) / w_eff)`
            // with `w_eff = W / (1 - offset)`, keeping `origin` flush with the band's interior edge (`off_u = 0`).
            let offset = if strength >= 1.0 {
                0.0
            } else {
                (0.5 - ((2.0 * strength - 1.0).clamp(-1.0, 1.0).asin() / 3.0).sin())
                    .clamp(0.0, 0.995)
            };
            let w_eff = (w_nom_px / (1.0 - offset)).min(65504.0);
            let band_w = w_nom_px.min(w_eff * (1.0 - offset));
            (edge.backdrop_fill, 1.0, band_w, w_eff)
        }
    };
    // Extend the interior edge of `rect` by 1 px past `clip` so fractional `band_w` keeps
    // `sd_rounded` coverage at `1.0` inside the band while `clip` and `pack_fade` shape the ramp.
    let (clip, origin, fade_w, rect) = if is_bottom {
        let c1 = (y1 - band_w).max(y0);
        if y1 <= c1 {
            return Instance::zeroed();
        }
        (
            [x0, c1, x1, y1],
            [x0, y1 - band_w, x1, y1],
            [0.0, signed_fade_w, 0.0, 0.0],
            [x0, c1 - 1.0, x1 - x0, (y1 - c1) + 1.0],
        )
    } else {
        let c3 = (y0 + band_w).min(y1);
        if c3 <= y0 {
            return Instance::zeroed();
        }
        (
            [x0, y0, x1, c3],
            [x0, y0, x1, y0 + band_w],
            [0.0, 0.0, 0.0, signed_fade_w],
            [x0, y0, x1 - x0, (c3 - y0) + 1.0],
        )
    };
    let fade = pack_fade(fade_w, origin, clip);
    // Guard against f16 underflow collapsing a tiny active fade width to `0.0`, which would turn
    // the scrim into an opaque un-faded solid rect.
    if fade[0] == 0 && fade[1] == 0 {
        return Instance::zeroed();
    }
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, opacity],
        uv: [0.0; 4],
        clip,
        fade,
    }
}
