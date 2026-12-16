//! Data model for [`MediaViewer`](super::MediaViewer) and [`MediaViewerState`](super::MediaViewerState):
//! aspect ratios, layout rectangles, viewer modes, normalized `[0.0, 1.0]` annotations, and
//! frame-ghosting (onion-skin / hold) configuration.

use std::fmt;

use rune::{Color, El};

use crate::timeline::Frame;

/// Default minimum camera zoom (`1.0` = fitted to the aspect-locked stage).
pub const DEFAULT_MIN_ZOOM: f32 = 1.0;

/// Default maximum camera zoom (`16.0x` over the aspect-locked fitted size).
pub const DEFAULT_MAX_ZOOM: f32 = 16.0;

/// Default horizontal gap in logical points between panes in [`ViewerMode::TwoUp`].
pub const DEFAULT_TWO_UP_GAP: f32 = 8.0;

/// Default normalized wipe divider position (`0.5` = centred).
pub const DEFAULT_WIPE_POSITION: f32 = 0.5;

/// Default pointer hit slop in logical points on each side of the wipe divider.
pub const DEFAULT_WIPE_HIT_SLOP: f32 = 10.0;

/// Default annotation stroke width normalized to the media height (`0.005` ≈ 5.4 px at 1080p,
/// 10.8 px at 4K).
pub const DEFAULT_STROKE_WIDTH: f32 = 0.005;

/// Default eraser radius normalized to the media height.
pub const DEFAULT_ERASER_RADIUS: f32 = 0.025;

/// Default opacity multiplier for the closest ghost frame (`distance == 1`).
pub const DEFAULT_GHOST_MAX_OPACITY: f32 = 0.55;

/// Default opacity multiplier for the farthest visible ghost frame (`distance == N`).
pub const DEFAULT_GHOST_MIN_OPACITY: f32 = 0.15;

/// Positive, finite source or project aspect ratio (`width : height`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AspectRatio {
    pub width: f32,
    pub height: f32,
}

impl AspectRatio {
    /// Standard 16:9 widescreen (1920×1080, 3840×2160).
    pub const HD_16_9: Self = Self { width: 16.0, height: 9.0 };
    /// CinemaScope 2.39:1 anamorphic widescreen.
    pub const SCOPE_2_39: Self = Self { width: 2.39, height: 1.0 };
    /// DCI flat 1.85:1 theatrical aspect ratio.
    pub const DCI_1_85: Self = Self { width: 1.85, height: 1.0 };
    /// Classic 4:3 Academy aspect ratio.
    pub const ACADEMY_4_3: Self = Self { width: 4.0, height: 3.0 };
    /// Square 1:1 aspect ratio.
    pub const SQUARE_1_1: Self = Self { width: 1.0, height: 1.0 };
    /// Vertical 9:16 mobile aspect ratio.
    pub const VERTICAL_9_16: Self = Self { width: 9.0, height: 16.0 };

    /// Creates a validated aspect ratio. Falls back to [`Self::HD_16_9`] if either dimension is
    /// non-finite or non-positive.
    pub fn new(width: f32, height: f32) -> Self {
        let ratio = width / height;
        if width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0
            && ratio.is_finite()
            && ratio > 0.0
        {
            Self { width, height }
        } else {
            Self::HD_16_9
        }
    }

    /// Creates an aspect ratio from integer pixel dimensions (e.g. `3840, 2160`).
    pub fn from_dimensions(width: u32, height: u32) -> Self {
        Self::new(width as f32, height as f32)
    }

    /// Numeric `width / height` ratio (always finite and strictly positive).
    #[inline]
    pub fn ratio(self) -> f32 {
        let ratio = self.width / self.height;
        if self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
            && ratio.is_finite()
            && ratio > 0.0
        {
            ratio
        } else {
            16.0 / 9.0
        }
    }
}

impl Default for AspectRatio {
    fn default() -> Self {
        Self::HD_16_9
    }
}

/// Axis-aligned rectangle in logical viewport points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl MediaRect {
    /// Creates a rectangle with non-negative dimensions.
    #[inline]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            width: if width.is_finite() { width.max(0.0) } else { 0.0 },
            height: if height.is_finite() { height.max(0.0) } else { 0.0 },
        }
    }

    /// Creates a rectangle anchored at `(0.0, 0.0)` with `[width, height]`.
    #[inline]
    pub fn from_size(size: [f32; 2]) -> Self {
        Self::new(0.0, 0.0, size[0], size[1])
    }

    /// Right edge (`x + width`).
    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// Centre point `[x + width / 2, y + height / 2]`.
    #[inline]
    pub fn center(self) -> [f32; 2] {
        [self.x + self.width * 0.5, self.y + self.height * 0.5]
    }

    /// True if `pt` lies inside `[x, right] × [y, bottom]`.
    #[inline]
    pub fn contains(self, pt: [f32; 2]) -> bool {
        pt[0].is_finite()
            && pt[1].is_finite()
            && pt[0] >= self.x
            && pt[0] <= self.right()
            && pt[1] >= self.y
            && pt[1] <= self.bottom()
    }

    /// True if any coordinate is non-finite, or width or height is non-positive.
    #[inline]
    pub fn is_empty(self) -> bool {
        !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.width <= 0.0
            || self.height <= 0.0
    }

    /// Converts to `[x, y, width, height]`.
    #[inline]
    pub fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }
}

/// Presentation layout mode for [`MediaViewer`](super::MediaViewer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ViewerMode {
    /// Single aspect-locked viewport with letterbox / pillarbox matte.
    #[default]
    Single,
    /// Side-by-side two-up comparison (Slot A vs Slot B) with locked playhead and camera.
    TwoUp,
    /// A/B split / wipe comparison over one shared aspect-locked stage with an interactive handle.
    SplitWipe,
}

/// Axis of the A/B split divider in [`ViewerMode::SplitWipe`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WipeOrientation {
    /// Vertical divider: Slot A on the left, Slot B on the right.
    #[default]
    Vertical,
    /// Horizontal divider: Slot A on top, Slot B on the bottom.
    Horizontal,
}

/// Identifies which media slot an annotation or pane belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MediaSlot {
    /// Primary / active take (Slot A).
    Primary,
    /// Secondary / reference take (Slot B).
    Secondary,
    /// Shared across both slots (default for review annotations so strokes align on A and B).
    #[default]
    Shared,
}

/// Resolution-independent camera transform shared across locked panes.
///
/// `zoom` is relative to the aspect-locked fitted stage (`1.0` = fit). `pan` is the normalized
/// media-space offset of the viewport centre from `[0.5, 0.5]`, so resizing the window or viewing
/// two side-by-side panes keeps the exact same framed region of the media visible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewerCamera {
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl ViewerCamera {
    /// Fitted camera (`zoom = 1.0`, centred at `[0.5, 0.5]`).
    pub const FIT: Self = Self { zoom: 1.0, pan: [0.0, 0.0] };
}

impl Default for ViewerCamera {
    fn default() -> Self {
        Self::FIT
    }
}

/// Resolved geometry for one rendered media pane inside [`ViewerLayout`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PaneLayout {
    /// Media slot rendered by this pane (`Primary` or `Secondary`).
    pub slot: MediaSlot,
    /// Outer slot bounds before aspect-ratio letterboxing/pillarboxing.
    pub outer: MediaRect,
    /// Aspect-locked fitted stage rectangle inside `outer`.
    pub stage: MediaRect,
    /// Zoomed and panned media rectangle in viewer-local coordinates (before clipping to `clip`).
    pub media: MediaRect,
    /// Active clipping region in viewer-local coordinates (`stage` in Single/TwoUp, or the A/B
    /// wipe sub-region in SplitWipe).
    pub clip: MediaRect,
}

/// Complete resolved layout for a [`MediaViewer`](super::MediaViewer) at a given viewport size.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewerLayout {
    /// Full viewer bounds `[width, height]` in logical points.
    pub viewport: [f32; 2],
    /// Active presentation mode.
    pub mode: ViewerMode,
    /// Primary pane (always present).
    pub primary: PaneLayout,
    /// Secondary pane (`Some` in [`ViewerMode::TwoUp`] and [`ViewerMode::SplitWipe`]).
    pub secondary: Option<PaneLayout>,
    /// Wipe divider endpoints `(start, end)` in viewer-local points (`Some` in `SplitWipe`).
    pub wipe_divider: Option<([f32; 2], [f32; 2])>,
    /// Wipe drag handle centre point in viewer-local points (`Some` in `SplitWipe`).
    pub wipe_handle: Option<[f32; 2]>,
}

/// Unique identifier for an [`AnnotationStroke`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnnotationId(pub u64);

impl fmt::Display for AnnotationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ann-{}", self.0)
    }
}

/// Resolution-independent point in normalized `[0.0, 1.0]` source-media coordinates.
///
/// `(0.0, 0.0)` is the top-left corner of the source media frame and `(1.0, 1.0)` is the
/// bottom-right corner, regardless of window size, letterboxing, zoom, pan, or export resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormPoint {
    pub x: f32,
    pub y: f32,
    /// Normalized stylus contact pressure in `[0.0, 1.0]` (`1.0` for mouse / uniform input).
    pub pressure: f32,
}

impl NormPoint {
    /// Creates a normalized point clamped to `[0.0, 1.0]` with default full pressure (`1.0`).
    #[inline]
    pub fn new(x: f32, y: f32) -> Self {
        Self::with_pressure(x, y, 1.0)
    }

    /// Creates a normalized point clamped to `[0.0, 1.0]` with clamped stylus pressure.
    #[inline]
    pub fn with_pressure(x: f32, y: f32, pressure: f32) -> Self {
        Self {
            x: if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 },
            y: if y.is_finite() { y.clamp(0.0, 1.0) } else { 0.0 },
            pressure: if pressure.is_finite() { pressure.clamp(0.0, 1.0) } else { 1.0 },
        }
    }

    /// Returns `[x, y]` coordinates.
    #[inline]
    pub fn xy(self) -> [f32; 2] {
        [self.x, self.y]
    }
}

/// Active pointer tool in [`MediaViewerState`](super::MediaViewerState).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnnotationTool {
    /// Pan and zoom navigation (no drawing).
    #[default]
    Navigate,
    /// Freehand normalized polyline stroke (with optional stylus pressure).
    Pen,
    /// Vector eraser removing ink along the pointer trail on the current frame.
    Eraser,
    /// Straight line segment.
    Line,
    /// Directional arrow.
    Arrow,
    /// Axis-aligned rectangle outline.
    Rect,
    /// Ellipse outline.
    Ellipse,
}

/// How [`AnnotationTool::Eraser`] removes ink when intersecting a stroke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EraseMode {
    /// Splits freehand strokes around erased points so untouched segments survive; geometric
    /// shapes are removed when intersected.
    #[default]
    Segment,
    /// Removes any entire stroke or shape touched by the eraser brush.
    WholeStroke,
}

/// Vector geometry stored in normalized `[0.0, 1.0]` source-media coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum AnnotationKind {
    /// Freehand polyline through normalized control points.
    Freehand(Vec<NormPoint>),
    /// Straight line from `start` to `end`.
    Line { start: NormPoint, end: NormPoint },
    /// Arrow from `start` pointing toward `end`.
    Arrow { start: NormPoint, end: NormPoint },
    /// Axis-aligned rectangle spanning `min..=max`.
    Rect { min: NormPoint, max: NormPoint },
    /// Ellipse centred at `center` with normalized radii `[rx, ry]`.
    Ellipse { center: NormPoint, radius: [f32; 2] },
}

/// One resolution-independent frame annotation attached to a [`Frame`].
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationStroke {
    pub id: AnnotationId,
    pub frame: Frame,
    pub slot: MediaSlot,
    pub kind: AnnotationKind,
    pub color: Color,
    /// Stroke thickness normalized relative to source media height (`0.005` = 0.5% of frame height).
    pub stroke_width: f32,
    /// Base opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Additional frames past `frame` (`frame..=frame + hold_frames`) where this annotation holds
    /// at full opacity before onion-skin ghost falloff begins.
    pub hold_frames: u32,
}

impl AnnotationStroke {
    /// Creates a new annotation stroke on `frame` with default shared slot, full opacity, and no
    /// extra hold frames.
    pub fn new(
        id: AnnotationId,
        frame: Frame,
        kind: AnnotationKind,
        color: Color,
        stroke_width: f32,
    ) -> Self {
        Self {
            id,
            frame,
            slot: MediaSlot::Shared,
            kind,
            color,
            stroke_width: if stroke_width.is_finite() { stroke_width.max(0.0005) } else { DEFAULT_STROKE_WIDTH },
            opacity: 1.0,
            hold_frames: 0,
        }
    }

    /// Scopes this annotation to a specific [`MediaSlot`].
    pub fn slot(mut self, slot: MediaSlot) -> Self {
        self.slot = slot;
        self
    }

    /// Sets the base opacity clamped to `[0.0, 1.0]`.
    pub fn opacity(mut self, opacity: f32) -> Self {
        if opacity.is_finite() {
            self.opacity = opacity.clamp(0.0, 1.0);
        }
        self
    }

    /// Sets how many frames past [`Self::frame`] this annotation holds at full opacity.
    pub fn hold_frames(mut self, hold_frames: u32) -> Self {
        self.hold_frames = hold_frames;
        self
    }
}

/// Configuration for `±N` frame onion-skin ghosting and hold-frame persistence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GhostConfig {
    /// Master switch for past/future ghost frames (held annotations on active intervals remain
    /// visible regardless).
    pub enabled: bool,
    /// Number of frames before the current playhead to display as onion-skin ghosts.
    pub frames_before: u32,
    /// Number of frames after the current playhead to display as onion-skin ghosts.
    pub frames_after: u32,
    /// Viewer-level default hold frames extending every annotation's full-opacity span.
    pub hold_frames: u32,
    /// Opacity scale for the nearest ghost frame (`distance == 1`).
    pub max_opacity: f32,
    /// Opacity scale for the farthest visible ghost frame (`distance == N`).
    pub min_opacity: f32,
    /// Optional tint override for past ghost frames (e.g. warm red in animation review).
    pub tint_before: Option<Color>,
    /// Optional tint override for future ghost frames (e.g. cool cyan in animation review).
    pub tint_after: Option<Color>,
}

impl Default for GhostConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            frames_before: 2,
            frames_after: 2,
            hold_frames: 0,
            max_opacity: DEFAULT_GHOST_MAX_OPACITY,
            min_opacity: DEFAULT_GHOST_MIN_OPACITY,
            tint_before: None,
            tint_after: None,
        }
    }
}

impl GhostConfig {
    /// Creates an enabled symmetric `±range` ghost configuration.
    pub fn symmetric(range: u32) -> Self {
        Self {
            enabled: range > 0,
            frames_before: range,
            frames_after: range,
            ..Self::default()
        }
    }

    /// Sets independent before/after frame windows.
    pub fn with_range(mut self, before: u32, after: u32) -> Self {
        self.frames_before = before;
        self.frames_after = after;
        self
    }

    /// Sets the opacity falloff endpoints (`max_opacity` at distance 1 down to `min_opacity` at N).
    pub fn with_opacity_range(mut self, max_opacity: f32, min_opacity: f32) -> Self {
        let max_o = if max_opacity.is_finite() { max_opacity.clamp(0.0, 1.0) } else { DEFAULT_GHOST_MAX_OPACITY };
        let min_o = if min_opacity.is_finite() { min_opacity.clamp(0.0, 1.0) } else { DEFAULT_GHOST_MIN_OPACITY };
        self.max_opacity = max_o.max(min_o);
        self.min_opacity = min_o.min(max_o);
        self
    }

    /// Sets optional past and future onion-skin tint colours.
    pub fn with_tints(mut self, before: Option<Color>, after: Option<Color>) -> Self {
        self.tint_before = before;
        self.tint_after = after;
        self
    }

    /// Sets a viewer-wide hold duration in frames.
    pub fn with_hold_frames(mut self, hold_frames: u32) -> Self {
        self.hold_frames = hold_frames;
        self
    }
}

/// Classification of how an annotation is visible on the current playhead frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhostKind {
    /// Authored directly on the current frame.
    Active,
    /// Authored on an earlier frame and still within its full-opacity hold span.
    Held { age: u32 },
    /// Ghosted from `distance` frames before the current frame (past onion skin).
    Before { distance: u32 },
    /// Ghosted from `distance` frames after the current frame (future onion skin).
    After { distance: u32 },
}

/// Resolved visibility and opacity weighting for one annotation on a given frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GhostVisibility {
    pub kind: GhostKind,
    pub opacity_scale: f32,
    pub tint: Option<Color>,
}

/// Optional decoded adjacent-frame media layer composited as an onion-skin ghost over the stage.
pub struct GhostFrameLayer {
    /// Signed frame offset relative to the current playhead (e.g. `-1`, `+1`).
    pub frame_offset: i64,
    /// Composite opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Rune element displaying the adjacent media frame.
    pub content: El,
}

impl GhostFrameLayer {
    /// Creates a ghost media frame layer with clamped opacity.
    pub fn new(frame_offset: i64, opacity: f32, content: El) -> Self {
        Self {
            frame_offset,
            opacity: if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 },
            content,
        }
    }
}