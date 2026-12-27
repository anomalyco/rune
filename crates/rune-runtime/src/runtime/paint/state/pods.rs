//! Plain-old-data and marker types stored directly on [`PaintState`](super::PaintState) so core
//! `rune-runtime` never depends on the paint modules moving into `crates/rune-runtime-paint`.

use rune_motion::{NodeId, Rect as MRect, Scene};

use crate::DotCycle;
use crate::app_drag::{AppDragId, PreviewBuildFn};
use crate::color::Color;
use crate::el::TextSpec;
use crate::pixels::Held;
use crate::runtime::{HashMap, LayoutEngine, Node, NodeIndex, types};

use super::super::inh::ScaleMotion;

/// Still image placed by the current node's `El::pixels`, consumed by `keep_painted`.
#[derive(Clone, Copy, Default)]
#[doc(hidden)]
pub enum NodeImage {
    #[default]
    None,
    Held(Held),
    Unkeepable,
}

/// Still `Pixels` captured while painting the currently open `El::cache` layer.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct ActiveCachePixels {
    pub active: bool,
    pub unready: bool,
    pub pixels: Vec<(crate::pixels::Pixels, u64)>,
    pub index: HashMap<u64, usize>,
}

impl ActiveCachePixels {
    #[inline]
    pub fn begin(&mut self) {
        self.active = true;
        self.unready = false;
        self.pixels.clear();
        self.index.clear();
    }

    #[inline]
    pub fn reset(&mut self) {
        self.active = false;
        self.unready = false;
        self.pixels.clear();
        self.index.clear();
    }

    #[inline]
    pub fn record(&mut self, pixels: &crate::pixels::Pixels, id: u64, generation: u64) {
        if self.index.is_empty() && self.pixels.len() < 16 {
            if let Some(&(_, prev)) = self.pixels.iter().find(|(p, _)| p.id() == id) {
                if prev != generation { self.unready = true; }
                return;
            }
            self.pixels.push((pixels.clone(), generation));
            return;
        }
        if self.index.is_empty() {
            self.index.reserve(self.pixels.len().saturating_add(16));
            for (i, (p, _)) in self.pixels.iter().enumerate() {
                self.index.insert(p.id(), i);
            }
        }
        if let Some(&pos) = self.index.get(&id) {
            if self.pixels[pos].1 != generation { self.unready = true; }
        } else {
            self.index.insert(id, self.pixels.len());
            self.pixels.push((pixels.clone(), generation));
        }
    }

    #[inline]
    pub fn take(&mut self) -> (Vec<(crate::pixels::Pixels, u64)>, bool) {
        self.active = false;
        self.index.clear();
        let unready = std::mem::take(&mut self.unready);
        let pixels = if self.pixels.is_empty() { Vec::new() } else { std::mem::take(&mut self.pixels) };
        (pixels, unready)
    }
}

/// Frame-continuation marker returned when scale settling or pixel snapping needs another paint.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct AnotherFrame;

/// One visible, unobstructed [`crate::DotCycle`] element eligible for platform Core Animation
/// offload, in physical device pixels and paint order.
#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct HostDotCycleDraw {
    /// Stable element identity across frames while mounted.
    #[doc(hidden)]
    pub id: NodeId,
    /// Element rect `[x, y, w, h]` from the window's top left in physical device pixels.
    #[doc(hidden)]
    pub rect: [f32; 4],
    /// Effective rectangular clip `[x, y, w, h]` in physical device pixels (already intersected
    /// with ancestor clips and the window viewport).
    #[doc(hidden)]
    pub clip: [f32; 4],
    /// Base sRGB ink colour (`Color`).
    #[doc(hidden)]
    pub color: Color,
    /// Element opacity multiplier (`1.0` for eligible layers).
    #[doc(hidden)]
    pub opacity: f32,
    /// Continuous corner curve (`El::continuous_corners`).
    #[doc(hidden)]
    pub continuous: bool,
    /// Mirror dots horizontally inside a right-to-left layout flow.
    #[doc(hidden)]
    pub mirror_x: bool,
    /// Dot grid definition (view box, static dots slice, cycle curves).
    #[doc(hidden)]
    pub spec: DotCycle,
}

impl HostDotCycleDraw {
    /// Converts physical device pixels to window points using `scale` (`RuntimeCore::window_scale`).
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), target_os = "macos")),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)]
    pub fn points(&self, scale: f32) -> ([f64; 4], [f64; 4]) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|v| f64::from(v) / s),
        )
    }
}

/// Pending Core Animation offload candidate recorded during the paint walk before later
/// overlapping instances (modals, popups, tooltips, sticky headers, drag previews) have painted.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[derive(Clone)]
#[doc(hidden)]
pub struct CaDotCandidate {
    #[doc(hidden)] pub ca_seq: u32,
    #[doc(hidden)]
    pub node: usize,
    #[doc(hidden)]
    pub id: NodeId,
    /// Instance index right after this node's own non-dot instances; every later primitive sits
    /// at `>= after_instance`.
    #[doc(hidden)]
    pub after_instance: usize,
    #[doc(hidden)]
    pub rect: [f32; 4],
    #[doc(hidden)]
    pub visible_edges: [f32; 4],
    #[doc(hidden)]
    pub content_clip: [f32; 4],
    #[doc(hidden)]
    pub packed_fade: [u32; 4],
    #[doc(hidden)]
    pub color: Color,
    #[doc(hidden)]
    pub opacity: f32,
    #[doc(hidden)]
    pub srgb: bool,
    #[doc(hidden)]
    pub continuous: bool,
    #[doc(hidden)]
    pub mirror_x: bool,
    #[doc(hidden)]
    pub mark: u32,
    #[doc(hidden)]
    pub wakes: bool,
    #[doc(hidden)]
    pub node_time_scale: f32,
    #[doc(hidden)]
    pub spec: DotCycle,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl CaDotCandidate {
    /// Converts this unobstructed candidate into the host draw emitted for Core Animation offload.
    #[inline]
    #[doc(hidden)]
    pub fn to_host_draw(&self) -> HostDotCycleDraw {
        let v = self.visible_edges;
        HostDotCycleDraw {
            id: self.id,
            rect: self.rect,
            clip: [v[0], v[1], (v[2] - v[0]).max(0.0), (v[3] - v[1]).max(0.0)],
            color: self.color,
            opacity: self.opacity,
            continuous: self.continuous,
            mirror_x: self.mirror_x,
            spec: self.spec,
        }
    }
}

/// Unobstructed hard-blinking text caret offloaded to macOS Core Animation, in physical device px.
#[cfg_attr(
    not(any(any(test, feature = "test-helpers"), target_os = "macos")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct HostCaretDraw {
    /// Owning focused text-input element identity.
    #[doc(hidden)] pub id: NodeId,
    /// Per-node caret ordinal (`0` for primary, `1..` for secondary carets).
    #[doc(hidden)] pub ordinal: u16,
    /// Caret rect `[x, y, w, h]` from the window's top left in physical device pixels.
    #[doc(hidden)] pub rect: [f32; 4],
    /// Effective rectangular clip `[x, y, w, h]` in physical device pixels (intersected with viewport).
    #[doc(hidden)] pub clip: [f32; 4],
    /// Linear ink color before `opacity` modulation.
    #[doc(hidden)] pub color: Color,
    /// Effective opacity multiplier in `(0.0, 1.0]`.
    #[doc(hidden)] pub opacity: f32,
    /// Corner radius in physical device pixels.
    #[doc(hidden)] pub radius: f32,
    /// Logical runtime clock (`RuntimeCore::clock`) when the current blink cycle started solid.
    #[doc(hidden)] pub started: f64,
    /// Visible phase duration in seconds (`> 0.0`).
    #[doc(hidden)] pub on_secs: f64,
    /// Hidden phase duration in seconds (`> 0.0`).
    #[doc(hidden)] pub off_secs: f64,
}

impl HostCaretDraw {
    /// Converts physical device pixels to window points using `scale` (`RuntimeCore::window_scale`).
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), target_os = "macos")),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)]
    pub fn points(&self, scale: f32) -> ([f64; 4], [f64; 4], f64) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|v| f64::from(v) / s),
            f64::from(self.radius.max(0.0)) / s,
        )
    }
}

/// Pending Core Animation caret offload candidate recorded before later instances are painted.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CaCaretCandidate {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub ca_seq: u32,
    #[doc(hidden)] pub ordinal: u16,
    #[doc(hidden)] pub after_instance: usize,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub visible_edges: [f32; 4],
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub color: Color,
    #[doc(hidden)] pub opacity: f32,
    #[doc(hidden)] pub radius: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub blink_alpha: f32,
    #[doc(hidden)] pub started: f64,
    #[doc(hidden)] pub on_secs: f64,
    #[doc(hidden)] pub off_secs: f64,
    #[doc(hidden)] pub target: crate::runtime::selection::blink::CaretFingerprint,
    #[doc(hidden)] pub timing: rune_core::runtime_pods::caret_blink::CaretBlinkTiming,
    #[doc(hidden)] pub loop_vis: bool,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl CaCaretCandidate {
    /// Converts this unobstructed candidate into the host draw emitted for Core Animation offload.
    #[inline]
    #[doc(hidden)]
    pub fn to_host_draw(&self) -> HostCaretDraw {
        let v = self.visible_edges;
        HostCaretDraw {
            id: self.id,
            ordinal: self.ordinal,
            rect: self.rect,
            clip: [v[0], v[1], (v[2] - v[0]).max(0.0), (v[3] - v[1]).max(0.0)],
            color: self.color,
            opacity: self.opacity,
            radius: self.radius,
            started: self.started,
            on_secs: self.on_secs,
            off_secs: self.off_secs,
        }
    }
}

/// Lean stub candidate stored in [`PaintState::ca_caret_candidates`](super::PaintState::ca_caret_candidates)
/// when compiled without `retained-paint`.
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CaCaretCandidate;

/// Lean stub candidate stored in [`PaintState::ca_dot_candidates`](super::PaintState::ca_dot_candidates)
/// when compiled without `retained-paint`.
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[derive(Clone)]
#[doc(hidden)]
pub struct CaDotCandidate {
    #[doc(hidden)]
    pub after_instance: usize,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LeafBox {
    pub r: [f32; 4],
    pub r_exact: [f32; 4],
    /// Where its exact box rests against where its snapped box rests (device px), its paint
    /// containment's rounding in: Blink's text lays out from the exact place.
    pub exact_off: [f32; 2],
    pub raw_size: [f32; 2],
    /// Exact window-point top-left of this element (with scroll/transforms applied), for snapping
    /// `Shape::rect` / `Shape::rounded_rect` edges identically to child boxes.
    pub origin_pt: [f32; 2],
    /// Laid-out `[width, height]` in points (with growth-row height), passed to `El::shape_with`.
    pub shape_size: [f32; 2],
    /// Direct clockwise rotation `(angle, pivot)` in device px for a pure shape leaf that bypassed
    /// `open_turned_layer`.
    pub direct_turn: Option<(f32, [f32; 2])>,
    /// True when this leaf sits inside a non-axis-aligned turned/affine/perspective layer
    /// (`El::rotate`, `El::rotate_y`, `El::skew_xy`, `El::transform_matrix`, excluding upright GPU
    /// presence-scale layers whose `axis_aligned_scale` is `true`).
    pub rotated: bool,
    /// Inherited rigid translation in device px (scrolls, sticky shifts, growth rows, containment).
    pub rigid: [f32; 2],
    /// Effective rigid shift (device px): `rigid + rigid_corr` while gliding, `round(rigid)` at rest.
    pub rigid_shift: [f32; 2],
    /// Per-axis flag: true while an enclosing scroll viewport or growth stack is actively
    /// rigid-gliding along that axis.
    pub rigid_gliding: [bool; 2],
    /// Whether pixel snapping is active for this node.
    pub snaps: bool,
    pub radii: [f32; 4],
    pub sc: f32,
    /// Scale factor for vector shape stroke widths (`sc` normally, or the target DPI ratio
    /// `scale_ratio` under `El::non_scaling_strokes` so strokes stay in screen units).
    pub stroke_sc: f32,
    pub o: f32,
    pub draw: f32,
    pub clip: [f32; 4],
    pub fade: [f32; 4],
    pub group: f32,
    /// The nearest `El::press_color` (here or above) and how far a press on it is held.
    pub pressed: f32,
    pub press_to: Option<Color>,
    pub loop_value: Option<f32>,
    pub cover: Option<(f32, [f32; 2])>,
    pub scale_motion: ScaleMotion,
    /// The scale of the nearest still ancestor, which moving text rasterizes at.
    pub rest: f32,
    /// Resting exact box in device px where a `moving_to_one` leaf lands at scale `1.0`,
    /// shared by text, icons and shapes so resting grid alignment scales continuously to `Still`.
    pub still_exact: Option<[f32; 4]>,
    /// Resting text box in device px where a `moving_to_one` text lands at scale `1.0`, so
    /// moving glyphs rasterize at their resting baseline and subpixel phase and meet the
    /// `ScaleMotion::Still` frame without a jump.
    pub still_r: Option<[f32; 4]>,
    /// True while a `ScaleMotion::Moving` animation settles back to scale `1.0`.
    pub moving_to_one: bool,
    pub gliding: bool,
    /// True while position/size tracks are gliding (excluding pure `!unscaled` scale motion).
    pub pos_gliding: bool,
    /// Refused for rotation slot recording because the icon isolates itself or sits in a cached/turned layer.
    pub rot_in_layer: bool,
    /// Eligible to record a `LoopKind::Rotation` leaf slot for `Runtime::loop_step`.
    pub rot_eligible: bool,
    /// True during live window painting when the node is visible (`false` in `paint_at_scale` and
    /// `drag_preview` so off-window passes never mutate live `CyclePaint` slots).
    pub loop_vis: bool,
    pub caret: Option<[f32; 4]>,
    /// The rows of the screen, in pixels, where what it draws can show: its clip's, cut to the
    /// window's unless it draws into a layer turned or cached first. A long text draws its
    /// lines there and no others.
    pub shown: [f32; 2],
    /// The horizontal columns of the screen, in pixels, matching `shown`.
    pub shown_x: [f32; 2],
    /// Eligible for macOS Core Animation hard-blink caret offload (`native_carets`).
    pub ca_caret_eligible: bool,
    /// Compositor mark recorded alongside fallback GPU caret quads.
    pub caret_mark: u32,
}

/// Shared per-leaf geometry and paint state across text setup, field overlays, decorations and
/// glyph emission.
#[doc(hidden)] pub struct TextLeaf {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub text_start: usize,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub color: Color,
    #[doc(hidden)] pub tk: f32,
    #[doc(hidden)] pub raster: f32,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub resting_image: bool,
    #[doc(hidden)] pub place_masks: bool,
    #[doc(hidden)] pub direct: bool,
    #[doc(hidden)] pub ins: [f32; 4],
    #[doc(hidden)] pub x0: f32,
    #[doc(hidden)] pub x1: f32,
    #[doc(hidden)] pub y0: f32,
    #[doc(hidden)] pub y1: f32,
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub rest_origin: [f32; 2],
    #[doc(hidden)] pub still_origin: Option<[f32; 2]>,
    #[doc(hidden)] pub glide: [f32; 2],
    #[doc(hidden)] pub off: [f32; 2],
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub shown: [f32; 2],
    #[doc(hidden)] pub shown_x: [f32; 2],
    #[doc(hidden)] pub text_fades: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub input_caret: Option<[f32; 4]>,
    #[doc(hidden)] pub caret: Option<[f32; 4]>,
    #[doc(hidden)] pub selected_ink: Option<(usize, usize, [f32; 4])>,
    #[doc(hidden)] pub rows: std::ops::Range<f32>,
    #[doc(hidden)] pub inline_image_wake: Option<f64>,
    #[doc(hidden)] pub ca_caret_eligible: bool,
    #[doc(hidden)] pub caret_mark: u32,
}

/// The box casting the shadows and how they paint, in device pixels.
#[doc(hidden)] pub struct Caster {
    pub rect: [f32; 4],
    /// Circular corner radii; shadows keep circular corners.
    pub radii: [f32; 4],
    /// The radii the box itself draws with (negative for continuous corners), for `bands`.
    pub shape: [f32; 4],
    /// Device pixels per local point (element scale times window scale).
    pub k_px: f32,
    pub opacity: f32,
    pub srgb: bool,
    pub clip: [f32; 4],
    pub fade: [f32; 4],
    /// The radius of a hole the shadows leave over the box (negative for continuous corners).
    pub hole: Option<f32>,
    /// True when a cutout-hole shadow may be split into whole-pixel clip bands around the hole.
    pub frame_hole: bool,
    /// The box paints itself solid, hiding the middle of its shadows (bands.rs).
    pub opaque: bool,
}

/// Per-window in-app drag preview state owned by `AppDragState`.
#[derive(Default)]
#[doc(hidden)] pub struct AppDragPreviewState {
    armed_source_rect: Option<[f32; 4]>,
    builder: Option<PreviewBuildFn>,
    dirty: bool,
    pointer_left: bool,
    drawn_id: Option<AppDragId>,
    drawn_rect: Option<[f32; 4]>,
    drawn_occluders: Vec<crate::runtime::Occluder>,
    view_read: u8,
    last_committed: Option<(AppDragId, Option<[f32; 2]>)>,
}

impl AppDragPreviewState {
    #[inline] #[doc(hidden)] pub fn note_armed_rect(&mut self, rect: Option<[f32; 4]>) { self.armed_source_rect = rect; }
    #[inline] #[doc(hidden)] pub fn take_armed_rect(&mut self) -> Option<[f32; 4]> { self.armed_source_rect.take() }
    #[inline] #[doc(hidden)] pub fn set_builder(&mut self, builder: Option<PreviewBuildFn>) { self.dirty = builder.is_some(); self.builder = builder; }
    #[inline] #[doc(hidden)] pub fn take_builder_if_due(&mut self, committed: bool) -> Option<PreviewBuildFn> {
        if self.dirty || committed { self.dirty = false; self.builder.clone() } else { None }
    }
    #[inline] #[doc(hidden)] pub fn set_pointer_left(&mut self, left: bool) { self.pointer_left = left; }
    #[inline] #[doc(hidden)] pub fn pointer_left(&self) -> bool { self.pointer_left }
    #[inline] #[doc(hidden)] pub fn clear_session(&mut self) { self.armed_source_rect = None; self.builder = None; self.dirty = false; self.pointer_left = false; }
    #[inline] #[doc(hidden)] pub fn clear_all(&mut self) { self.clear_session(); self.drawn_id = None; self.drawn_rect = None; self.drawn_occluders.clear(); }
    #[inline] #[doc(hidden)] pub fn set_drawn(&mut self, id: AppDragId, rect: [f32; 4]) { self.drawn_id = Some(id); self.drawn_rect = Some(rect); }
    #[inline] #[doc(hidden)] pub fn set_drawn_occluders(&mut self, occs: Vec<crate::runtime::Occluder>) { self.drawn_occluders = occs; }
    #[inline] #[doc(hidden)] pub fn clear_drawn(&mut self) { self.drawn_id = None; self.drawn_rect = None; self.drawn_occluders.clear(); }
    #[inline] #[doc(hidden)] pub fn drawn_rect(&self) -> Option<[f32; 4]> { self.drawn_rect }
    #[inline] #[doc(hidden)] pub fn drawn_occluders(&self) -> &[crate::runtime::Occluder] { &self.drawn_occluders }
    #[inline] #[doc(hidden)] pub fn has_stale_drawn(&self) -> bool { self.drawn_id.is_some_and(|id| !crate::app_drag::is_global_id(id)) }
    #[inline] #[doc(hidden)] pub fn note_view_commit(&mut self, read: u8, drag: Option<(AppDragId, Option<[f32; 2]>)>) { self.view_read = read; self.last_committed = drag; }
    #[inline] #[doc(hidden)] pub fn view_read(&self) -> u8 { self.view_read }
    #[inline] #[doc(hidden)] pub fn last_committed(&self) -> Option<(AppDragId, Option<[f32; 2]>)> { self.last_committed }
}

/// Pre-laid-out, window-agnostic drag preview subtree ready to paint at any pointer position.
#[doc(hidden)] pub struct PreparedDragPreview {
    #[doc(hidden)] pub nodes: Vec<Node>,
    #[doc(hidden)] pub tables: types::NodeTables,
    #[doc(hidden)] pub layout: LayoutEngine,
    #[doc(hidden)] pub root_origins: Vec<[f32; 2]>,
    #[doc(hidden)] pub local_overrides: HashMap<NodeId, MRect>,
    #[doc(hidden)] pub exiting_boxes: HashMap<NodeId, rune_layout::BoxLayout>,
    #[doc(hidden)] pub node_index: NodeIndex,
    #[doc(hidden)] pub scene: Scene,
    #[doc(hidden)] pub baked_stroke_scales: Vec<f32>,
    #[doc(hidden)] pub size: [f32; 2],
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub use_grab_offset: bool,
    #[doc(hidden)] pub opacity: f32,
}

impl std::fmt::Debug for PreparedDragPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDragPreview")
            .field("nodes", &self.nodes.len())
            .field("size", &self.size)
            .field("scale", &self.scale)
            .field("use_grab_offset", &self.use_grab_offset)
            .field("opacity", &self.opacity)
            .finish()
    }
}

/// How many separate things node `n` paints itself (fill, border, gradient, shape, image,
/// shadows, words), which can lie one over another.
#[doc(hidden)] pub fn own_paints(n: &Node) -> usize {
    let v = &n.vis;
    [
        v.fill.a > 0.0 || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0) || v.press_fill.is_some_and(|c| c.a > 0.0),
        v.border_width() > 0.0 && (v.border().a > 0.0 || v.border_bottom.is_some() || v.border_linear.is_some() || v.group_border.is_some_and(|c| c.a > 0.0) || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0)),
        v.gradient.is_some() || v.radial.is_some() || v.has_surface(),
        v.has_shape(),
        v.grid.is_some() || v.cold.get().is_some_and(|c| c.dot_cycle.is_some() || c.glyph_run.is_some()),
        v.pixels.is_some(),
        !v.shadows.is_empty(),
        n.text().is_some(),
        n.text_spec().is_some_and(TextSpec::has_glyph_effects),
    ].into_iter().filter(|&b| b).count()
}

/// Which waiting text nodes [`RuntimeCore::fill_text_within`] may shape.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum TextFillScope {
    /// Every waiting node in `paint.text_rows` plus waiting `input` nodes.
    All,
    /// Waiting nodes inside up to two target subtrees (for example a pointer action's target path,
    /// a text drag's source/target paths, or the focused node for caret/edit actions).
    Subtrees([Option<usize>; 2]),
}

impl TextFillScope {
    #[inline]
    #[doc(hidden)] pub fn contains(self, tree: &types::TreeState, i: usize) -> bool {
        match self {
            Self::All => true,
            Self::Subtrees(roots) => roots
                .into_iter()
                .flatten()
                .any(|root| tree.is_descendant(i, root)),
        }
    }
}

/// Extra viewport heights retained around the painted clip during periodic active soft trim.
#[doc(hidden)] pub const TRIM_EVICT_VIEWPORTS: f32 = 2.0;
/// Extra viewport heights retained around the painted clip during idle rest.
#[doc(hidden)] pub const REST_EVICT_VIEWPORTS: f32 = 1.0;
