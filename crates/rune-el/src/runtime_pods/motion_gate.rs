//! Pure `motion_gate` probe PODs and `at_once` channel bitmask shared between `rune-el` and
//! `rune` (including `tooling/devtools` and `tooling/devtools_json_stubs`).

#![forbid(unsafe_code)]

use std::sync::Arc;

use rune_core::Color;

use crate::el::motion::MotionIntent;

/// Vertical thumb geometry attached via `El::data` for observer-driven scrollbars.
pub struct VerticalThumbMetrics {
    pub min_thumb: f32,
    pub device_pixels: f32,
    pub clear_border: f32,
}

/// Device-pixel bounds and per-glyph origins of emitted non-apron `KIND_GLYPH` instances on one
/// node, for `pixel-jitter`.
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphProbe {
    /// Device-pixel bounding box `[min_x0, min_y0, max_x1, max_y1]`.
    pub bounds: [f32; 4],
    /// Per-glyph `[x, y]` device-pixel origins in emission order.
    pub origins: Arc<[[f32; 2]]>,
}

/// Colours an element paints, in linear RGBA (`C_*` index them).
pub const COLORS: usize = 6;
pub const C_FILL: usize = 0;
pub const C_BORDER: usize = 1;
pub const C_TEXT: usize = 2;
pub const C_SHADOW: usize = 3;
pub const C_GRADIENT: usize = 4;
pub const C_OUTLINE: usize = 5;

/// Sizes an element paints, in points (`S_*` index them).
pub const SIZES: usize = 5;
pub const S_RADIUS: usize = 0;
pub const S_BORDER: usize = 1;
pub const S_BLUR: usize = 2;
pub const S_BACKDROP: usize = 3;
pub const S_SHADOW: usize = 4;

/// Fixed channel-bit indices matching `motion_gate::check::paint::CHANNELS` (`0..13`):
/// `0: fill`, `1: border`, `3: shadow`, `4: gradient`, `5: outline`, `6: radius`,
/// `10: shadow-blur`.
const SPRUNG_CHANNELS: u16 =
    (1 << 0) | (1 << 1) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 10);

/// Fixed channel-bit index for `"blur"` in `motion_gate::check::paint::CHANNELS`.
const BLUR_CHANNEL: u16 = 1 << 8;

/// Every painted property an element presents on one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    /// Fill (with its hover and press overlays and its paint alpha), border, text or icon,
    /// shadows together, gradient (its mean), outline.
    pub colors: [Color; COLORS],
    /// Corner radius (top-left), border width, blur, backdrop blur, shadow blur.
    pub sizes: [f32; SIZES],
    /// All four presented corner radii, in points (TL, TR, BR, BL), so a single joined corner
    /// snapping is caught even when the leading corner stays put.
    pub corners: [f32; 4],
    /// The second gradient colour (bottom, or a radial gradient's last stop).
    pub gradient_end: Color,
    /// `El::effect_data`, when it has an effect.
    pub effect: Option<[f32; 4]>,
    /// Which image content it shows (`El::pixels`), changing with each new frame of it.
    pub image: Option<(u64, u64)>,
    /// Its place in the paint order: higher paints over lower.
    pub rank: u32,
    /// [`MotionIntent`] bits marked on it or an element it sits in.
    pub intent: u16,
    /// [`MotionIntent`] bits marked directly on this element itself (excluding ancestors), so
    /// `alpha-kick` honors explicit `MotionIntent::CUT` on the named layer only.
    pub own_intent: u16,
    /// It or its parent changes at once by design (`El::instant_changes`).
    pub instant: bool,
    /// Channels (a bit per index in `CHANNELS`) it lands at once by design: those its own
    /// `El::motion(Spring::NONE)` or `El::blur_motion(Spring::NONE)` governs (see [`at_once`]).
    pub at_once: u16,
    /// How hovered and how pressed it shows, 0 to 1 (hovered: its own hover, or its group's
    /// when it has a `group_color`). A highlight lands with the pointer by design, so a fill or
    /// group colour that steps with these isn't a snap.
    pub pointer: [f32; 2],
    /// Unsnapped exact screen edges `[x0, y0, x1, y1]` in device px (before `pixel_snap` /
    /// `SnapPhase` / `offset_delta_px`), for `pixel-jitter`.
    pub exact_px: Option<[f32; 4]>,
    /// Snapped painted box edges `[x0, y0, x1, y1]` in device px, for `pixel-jitter`.
    pub box_px: Option<[f32; 4]>,
    /// Device-pixel bounds and per-glyph origins of emitted non-apron `KIND_GLYPH` instances on
    /// this node, for `pixel-jitter`.
    pub glyph_px: Option<GlyphProbe>,
}

impl Default for Paint {
    fn default() -> Self {
        Paint {
            colors: [Color::TRANSPARENT; COLORS],
            sizes: [0.0; SIZES],
            corners: [0.0; 4],
            gradient_end: Color::TRANSPARENT,
            effect: None,
            image: None,
            rank: 0,
            intent: 0,
            own_intent: 0,
            instant: false,
            at_once: 0,
            pointer: [0.0; 2],
            exact_px: None,
            box_px: None,
            glyph_px: None,
        }
    }
}

impl Paint {
    /// Whether channel `i` of `CHANNELS` lands at once on it by design.
    pub fn at_once(&self, i: usize) -> bool {
        self.at_once & (1 << i) != 0
    }

    pub fn intends(&self, any: MotionIntent) -> bool {
        self.intent & any.bits() != 0
    }

    /// Whether it paints a box whose corners show.
    pub fn shows_corners(&self) -> bool {
        self.colors[C_FILL].a > 0.02
            || self.colors[C_BORDER].a > 0.02 && self.sizes[S_BORDER] > 0.0
            || self.colors[C_GRADIENT].a > 0.02
            || self.sizes[S_BACKDROP] > 0.0
    }

    /// Whether it paints its own box (fill, border, gradient, outline, shadow, backdrop, image or effect).
    pub fn paints_box(&self) -> bool {
        self.shows_corners()
            || self.colors[C_OUTLINE].a > 0.02
            || self.colors[C_SHADOW].a > 0.02
            || self.image.is_some()
            || self.effect.is_some()
    }

    /// Whether its own fill hides what it covers.
    pub fn opaque(&self) -> bool {
        self.colors[C_FILL].a > 0.6 || self.colors[C_GRADIENT].a > 0.6 || self.image.is_some()
    }
}

/// The [`Paint::at_once`] bits for an element whose own `El::motion` is `Spring::NONE`
/// (`motion`) and whose own blur curve is instant (`blur`; `Some(false)` when it has a curve of
/// its own that isn't). Its colours, corners and shadow land on that spring, and its blur too
/// unless it has its own curve; text colour keeps a short fade, and border width, backdrop
/// blur, effect and image don't spring at all.
#[inline]
pub fn at_once(motion: bool, blur: Option<bool>) -> u16 {
    let mut bits = if motion { SPRUNG_CHANNELS } else { 0 };
    if blur.unwrap_or(motion) {
        bits |= BLUR_CHANNEL;
    }
    bits
}

/// Per-frame runtime metadata captured alongside the presented element tree.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameMeta {
    /// Monotonic frame timestamp on the runtime clock, in seconds.
    pub timestamp_s: f64,
    /// Exact display/view scale (`device_px / pt`).
    pub scale: f32,
    /// Scripted input/step label that landed on this frame, if any.
    pub script_step: Option<String>,
    /// Active animation source bitmask (`AnimSource` bits; `0` when not animating).
    pub wake_sources: u16,
    /// Concise wake/deadline owner summary (`None` when completely quiet).
    pub wake_reason: Option<String>,
    /// Next scheduled logical wake deadline on the runtime clock (`None` allows indefinite sleep).
    pub wake_deadline_s: Option<f64>,
    /// True when any arming handler wake or scheduled deadline remains pending.
    pub has_pending_wakes: bool,
    /// True when `RuntimeCore::animating` remained active after this frame.
    pub animating: bool,
    /// Raw `CommitWhy` bitmask of commits on this frame (`0` when no commit ran).
    pub commit_why: u16,
}

impl Default for FrameMeta {
    fn default() -> Self {
        Self {
            timestamp_s: 0.0,
            scale: 1.0,
            script_step: None,
            wake_sources: 0,
            wake_reason: None,
            wake_deadline_s: None,
            has_pending_wakes: false,
            animating: false,
            commit_why: 0,
        }
    }
}

/// Runtime-only per-node motion probe collected after `RuntimeCore::frame` finishes.
#[derive(Clone, Copy, Debug)]
pub struct NodeMotionProbe {
    pub ancestor_clip: [f32; 4],
    pub eff_opacity: f32,
    pub velocity: [f32; 4],
    pub target_op: f32,
    pub vel_op: f32,
    pub spring_id: u32,
}

/// Per-frame vertical scroll snapshot recorded after all keep/clamp passes for each mounted
/// vertical scroll viewport.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollSample {
    pub path: String,
    /// Applied/drawn vertical scroll offset in points (post-keep, post-clamp).
    pub offset_y: f32,
    /// Maximum vertical scroll extent in points.
    pub max_y: f32,
    /// Whether the viewport is pinned to its bottom end.
    pub pinned: bool,
    /// Raw logical vertical scroll offset before slack/snap-phase holds.
    pub raw_offset_y: f32,
    /// Slack height held under a pinned growth stack.
    pub slack_y: f32,
    /// Viewport visible height in points.
    pub viewport_h: f32,
    /// Viewport screen-space `[x, y, w, h]` in window points.
    pub viewport_rect: [f32; 4],
    /// Per-frame user/wheel/glide input delta on this viewport (`0.0` when none).
    pub input_delta_y: f32,
    /// Net keep/anchor/prepend scroll adjustment committed on this frame (`0.0` when none).
    pub committed_keep_y: f32,
    /// True when direct user/hand scrolling was active on this frame.
    pub user_scrolling: bool,
    /// Final painted vertical scrollbar thumb `[x, y, w, h]` in window points, when shown.
    pub painted_thumb: Option<[f32; 4]>,
    /// Final painted vertical scrollbar rail/track `[x, y, w, h]` in window points, when shown.
    pub painted_track: Option<[f32; 4]>,
    /// Scrollbar `(min_thumb_pt, device_pixels, clear_border_pt)` convention when known.
    pub thumb_spec: Option<(f32, f32, f32)>,
}

impl ScrollSample {
    pub fn basic(path: impl Into<String>, offset_y: f32, max_y: f32, pinned: bool) -> Self {
        Self {
            path: path.into(),
            offset_y,
            max_y,
            pinned,
            raw_offset_y: offset_y,
            ..Self::default()
        }
    }
}
