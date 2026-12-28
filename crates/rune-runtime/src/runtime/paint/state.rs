//! Per-frame paint scratch buffers, drawn geometry, layer caches, text quad caches and paint
//! outputs owned by [`RuntimeCore`].
use super::*;

#[doc(hidden)] pub mod bitvec;
#[doc(hidden)] pub mod layer_order;
#[doc(hidden)] pub mod pixel_snap;
#[doc(hidden)] pub mod pods;
#[doc(hidden)] pub mod scratch;
#[doc(hidden)] pub mod slot;
#[doc(hidden)] pub mod sticky_frame;

#[doc(hidden)] pub use bitvec::BitVec;
#[doc(hidden)] pub use pods::{
    ActiveCachePixels, AnotherFrame, AppDragPreviewState, CaCaretCandidate, CaDotCandidate, Caster, HostCaretDraw, HostDotCycleDraw, LeafBox,
    NodeImage, PreparedDragPreview, REST_EVICT_VIEWPORTS, TRIM_EVICT_VIEWPORTS, TextFillScope,
    TextLeaf, own_paints,
};
#[doc(hidden)] pub use scratch::{
    PooledRanges, caret_center_offset_px, caret_pixel_rect, caret_radius_px, caret_vertical_span,
    caret_width_px, current_epoch, expand_text_line_layout_x, highlight_caret_style, next_epoch,
    reserve_twin_headroom, shrink_live_vec, shrink_tight_clear,
};
#[doc(hidden)] pub use sticky_frame::{StickyFrameIter, StickyFrameTable};
#[doc(hidden)] pub use slot::{
    GradientGlyphsSlot, NodeCachesSlot, PaintEngineSlot, PaintFastSlot, PaintKeepSlot,
    PixelSnapSlot, StaticScalesSlot, TextQuadsSlot,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use scratch::clear_range_pool_for_test;

/// Retained paint-pass scratch, reuse record, drawn geometry, layer caches and per-frame paint
/// outputs. Ordered hot-first under `#[repr(C)]` so per-node vectors (`inh_scratch`, `drawn`,
/// `row_dy`, `row_h`, `row_mask`, `drawn_scale`, `seen`) and `pixel_snap` sit together and first
/// ahead of the larger reuse record and cold cache tables.
#[repr(C)]
#[doc(hidden)] pub struct PaintState {
    #[doc(hidden)] pub inh_scratch: Vec<Inh>,
    /// Distinct per-frame `(clip, paint_clip)` pairs indexed by `Inh::clip_id` (1-based; 0 = `NO_CLIP`).
    #[doc(hidden)] pub inh_clips: Vec<([f32; 4], [f32; 4])>,
    /// Cold inherited paint fields indexed by `Inh::cold` (1-based; 0 = `InhCold::DEFAULT`).
    #[doc(hidden)] pub inh_cold: Vec<InhCold>,
    /// Per-frame 1-slot cache `(parent_cold, cleared_cold)` for leaf children clearing `snap_parent`.
    #[doc(hidden)] pub cleared_snap_parent_cold: Option<(u32, u32)>,
    /// Non-default inherited modifier tuples indexed by `Inh::mod_id` (1-based; 0 = `InhMod::DEFAULT`).
    #[doc(hidden)] pub inh_mods: Vec<inh::InhMod>,
    /// Start index of per-node unshared animation-only modifier slots allocated after `build()`.
    #[doc(hidden)] pub inh_mods_anim_base: Option<usize>,
    /// Drawn rect per node (points, root space), for tools and hit tests.
    #[doc(hidden)] pub drawn: Vec<[f32; 4]>,
    /// Gamma-space (sRGB) blending for translucent fills, shadows and blurs (on by default).
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub dither: bool,
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    /// The shell shows native views for the first `max_native_materials` of `materials`; their
    /// elements skip their fill and cut their shadows out of their interior.
    #[doc(hidden)] pub native_materials: bool,
    /// macOS live GPU windows offload eligible unobstructed `El::dot_cycle` elements to Core Animation.
    #[doc(hidden)] pub native_dot_cycles: bool,
    /// macOS windowed live GPU windows offload eligible unobstructed hard-blinking carets to Core Animation.
    #[doc(hidden)] pub native_carets: bool,
    /// Wayland compositor behind-window blur backs `El::system_material` elements on this
    /// transparent surface when `WindowBackdrop::None` is active.
    #[doc(hidden)] pub wayland_blur_materials: bool,
    /// Windows 11 Acrylic behind-window blur backs non-opaque `El::system_material` elements on
    /// this transparent DirectComposition surface using Wayland-aligned fill rules (opaque fills
    /// stay opaque and unblurred; translucent fills tint over Acrylic; no fill paints transparent
    /// so Acrylic supplies the theme-aware system tint).
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[doc(hidden)] pub windows_acrylic_materials: bool,
    /// Suppresses `BlendMode::DstOut` hole punches for `NativeViewPlacement::Under` draws while
    /// still recording them in `native_views` (CPU-boot / pre-alpha-rebind frames on Windows,
    /// and isolated drag-preview passes). Defaults to `false`.
    #[doc(hidden)] pub suppress_under_punch: bool,
    /// A drawn video is playing or seeking: keep drawing frames.
    #[doc(hidden)] pub videos_active: bool,
    /// Wall milliseconds spent opening or decoding virtual-clock media during the current frame.
    #[doc(hidden)] pub video_decode_ms: f64,
    /// A visible `El::shader` opted into the runtime clock: keep drawing frames.
    #[doc(hidden)] pub shader_clocks_active: bool,
    /// A paint-only setting (such as resolved `BlurPolicy`) flipped without dirtying the view;
    /// keeps `stale()` true and blocks `PoseOnly` until the next paint pass begins.
    #[doc(hidden)] pub repaint_pending: bool,
    /// True while every same-topology commit since the last paint kept all non-dirty slots'
    /// epochs/flags untouched (enabling `PaintKeep` `fast_clean_own` via `dirty_slots`).
    #[doc(hidden)] pub dirty_epochs_clean: bool,
    #[doc(hidden)] pub dirty_epochs_clean_gen: Option<u64>,
    /// Nodes whose root-space origin changed since the last paint (cascades `SCAN_MOVED` into
    /// implicit-static descendants in `keep_begin` without poisoning width/height/opacity-only
    /// updates; `0 B` cap when empty).
    #[doc(hidden)] pub origin_moved: Vec<NodeId>,
    /// Implicit-static deferred-offscreen row roots skipped by `is_deferred_offscreen_width_only_row`
    /// whose width changed since the last paint; `keep_begin` patches their cached `k.drawn[o][2]`
    /// (and `cull[2]`/`bounds[2]`) in place while preserving `SCAN_CLEAN` (`0 B` cap when unused).
    #[doc(hidden)] pub deferred_width_rows: Vec<u32>,
    /// Run-length-encoded `(parent, x_bits, w_bits, end_in_deferred_width_rows)` metadata captured
    /// while each skipped `Node` is hot in L1 so `keep_begin` avoids touching `TreeState::slots`
    /// on the `same_topo` fast path. `parent == u32::MAX` marks a fallback span needing `SCAN_MOVED`.
    #[doc(hidden)] pub deferred_width_spans: Vec<(u32, u32, u32, u32)>,
    /// Custom `El::shader` passes emitted for this frame's `instances`.
    #[doc(hidden)] pub element_shaders: Vec<crate::render::ElementShaderDraw>,
    /// Linear-gradient alpha masks emitted for this frame's `instances`.
    #[doc(hidden)] pub layer_masks: Vec<crate::render::LayerMaskDraw>,
    /// Shutter motion-blur draws emitted for this frame's `instances`.
    #[doc(hidden)] pub layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    #[doc(hidden)] pub layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>, #[doc(hidden)] pub layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>, #[doc(hidden)] pub layer_render_effects: Vec<crate::render::LayerRenderEffectDraw>, #[doc(hidden)] pub backdrop_filters: Vec<crate::render::BackdropFilterDraw>, #[doc(hidden)] pub presence_blur_cohort: Vec<crate::render::BlurCohortSlot>, #[doc(hidden)] pub effect_backdrops: Vec<crate::render::EffectBackdropDraw>,
    /// Open nested sticky subtrees inside an active scroll-fade-blur layer: `(sticky_node, draw_idx, inst_start, edge_mask)`.
    #[doc(hidden)] pub open_sfb_exempt: Vec<(usize, usize, u32, u8)>,
    /// A drawn animated SVG icon is advancing right now: keep drawing frames.
    #[doc(hidden)] pub animated_icons: bool,
    /// A painted animated SVG icon is active (moving or waiting on a flat hold), even while the
    /// window is covered: tells Windows occlusion polling (`loops_shown`) to watch for uncover.
    #[doc(hidden)] pub animated_icons_shown: bool,
    /// Current node painted a live animated icon (moving or waiting): prevents `PaintKeep` from
    /// freezing its quad across frames while active, without blocking sibling subtrees.
    #[doc(hidden)] pub node_animated_icon: bool,
    #[doc(hidden)] pub node_image: NodeImage,
    /// How `El::shape_with_rev` nodes sample their passive revision cell during this paint pass.
    #[doc(hidden)] pub passive_shape_mode: crate::el::PassiveShapeMode,
    /// This paint pass observed a blinking-eligible caret; clears `edit.caret_blink` otherwise.
    #[doc(hidden)] pub caret_blink_seen: bool,
    /// Last `step_motion` wrote a changed rect to a bound `El::drawn_rect_into` live value.
    #[doc(hidden)] pub drawn_rect_wrote: bool,
    /// Earliest runtime timestamp when a flat-hold animated icon resumes moving (`wake_for_motion`).
    #[doc(hidden)] pub icon_anim_wake: Option<f64>,
    /// Per-instance playback clock keyed by `(NodeId, scope_id, icon_ptr)` for finite and
    /// application-controlled animated icons.
    #[doc(hidden)] pub icon_anim_clocks: HashMap<(NodeId, u64, crate::text::IconCacheKey), crate::PlaybackClock>,
    /// Frame requested by scale settling or pixel snapping in the last paint.
    #[doc(hidden)] pub scale_frame: Option<AnotherFrame>,
    /// Per node index this frame: presented row top dy, row height override, and bottom feather
    /// mask. Empty (`len == 0`, allocated lazily on first active `GrowthSpec` stack; `row_*_at`
    /// returns defaults when empty).
    #[doc(hidden)] pub row_dy: Vec<f32>,
    #[doc(hidden)] pub row_h: Vec<f32>,
    #[doc(hidden)] pub row_mask: Vec<f32>,
    /// Lazy per-node causal pinned-growth prefix phase (pt), post-row phase, and exact `f64` row dy.
    #[doc(hidden)] pub row_phase_pt: Vec<f64>,
    #[doc(hidden)] pub row_after_phase_pt: Vec<f64>,
    #[doc(hidden)] pub row_dy_exact: Vec<f64>,
    /// Sorted, deduplicated node indices touched in growth-row buffers this frame (valid while
    /// `!growth_dirty_overflow` and populated via `place_growth_rows`).
    #[doc(hidden)] pub growth_dirty_nodes: Vec<u32>,
    /// True when `growth_dirty_nodes` exceeded `SPARSE_GROWTH_DIRTY_LIMIT` or buffers were
    /// materialized without tracked dirty recording (forces `keep_begin` onto its full scan).
    #[doc(hidden)] pub growth_dirty_overflow: bool,
    /// Highest opaque bottom-edge position `h - mask` presented on each growing row, so
    /// `withheld` and `rewrap` never pull the bottom feather upward over already-revealed ink.
    #[doc(hidden)] pub edge_top: HashMap<NodeId, f32>,
    /// The scale each node's text drew at (its own and its ancestors'), for text hit tests.
    /// Empty (`len == 0`, allocated lazily on first non-unit scale `!= 1.0`; `drawn_scale_at`
    /// returns `1.0` when empty).
    #[doc(hidden)] pub drawn_scale: Vec<f32>,
    /// Per node: it drew inside its clip and the window in the last build (1 bit per node).
    #[doc(hidden)] pub seen: BitVec,
    /// Drawn videos' state generations; a change re-runs the view.
    #[doc(hidden)] pub video_signature: u64,
    #[doc(hidden)] pub pixel_snap: PixelSnapSlot,
    /// Last scale observation per node that has a scale or had one. See [`ScaleMotion`].
    #[doc(hidden)] pub static_scales: StaticScalesSlot,
    /// What the last paint painted, for subtrees that would paint it again (`paint_keep`).
    #[doc(hidden)] pub keep: PaintKeepSlot,
    /// The composed turns `Inh::turn` points into, rebuilt each paint.
    #[doc(hidden)] pub turn_scratch: Vec<Turn>,
    /// For nodes inside a turned layer: `(unturned_rect_pt, unturned_clip_px)`. Empty unless a
    /// node turns.
    #[doc(hidden)] pub unturned_drawn: Vec<([f32; 4], [f32; 4])>,
    /// Per-node `(rest_origin, live_minus_rest)` in points inside `paint_contained_self` subtrees.
    /// Empty unless a `paint_contained_self` node is painted this frame.
    #[doc(hidden)] pub self_origin_delta: Vec<([f32; 2], [f32; 2])>,
    /// Per-node `(off_d_origin, off_travel)` (device px) while an ancestor's `prop::OFFSET`
    /// is animating. Empty unless an offset spring is active this frame.
    #[doc(hidden)] pub offset_snap_now: Vec<Option<([f32; 2], [f32; 2])>>,
    /// Growth rows whose contents draw lifted this frame (`GrowTrack::hide_above`): index, points.
    #[doc(hidden)] pub row_lifts: Vec<(usize, f32)>,
    /// Only nonempty when retained exit nodes or matched flights make storage order differ
    /// from paint order.
    #[doc(hidden)] pub layer_paint_order: Vec<u32>,
    /// Bumped whenever `layer_paint_order` is recomputed or cleared, for `apply`'s skip guard.
    #[doc(hidden)] pub layer_order_gen: u64,
    /// Monotonic counter bumped whenever `drawn` or `drawn_scale` changes in `build()` or any
    /// in-place paint fast path (starts at 1 so 0 stays an uninitialized sentinel).
    #[doc(hidden)] pub drawn_gen: u64,
    /// Sorted indices of anchored overlays lifted in `update_layer_paint_order` so they paint
    /// after (and above) a `.raise()` or flying subtree containing their anchor.
    #[doc(hidden)] pub lifted_anchors: Vec<u32>,
    #[doc(hidden)] pub order_first: Vec<u32>,
    #[doc(hidden)] pub order_next: Vec<u32>,
    #[doc(hidden)] pub order_ranks: Vec<((i32, u16), u32)>,
    #[doc(hidden)] pub order_lifted: Vec<u32>,
    #[doc(hidden)] pub order_lifted_pos: Vec<u32>,
    #[doc(hidden)] pub order_base_rank: Vec<u32>,
    #[doc(hidden)] pub order_above: Vec<u32>,
    /// Last resolved `(target_rect, zoom)` per anchored overlay node id, so an exiting overlay
    /// holds its position if its anchor unmounts mid-exit instead of snapping to `(0, 0)`.
    #[doc(hidden)] pub last_anchor_targets: HashMap<NodeId, ([f32; 4], f32, [f32; 4])>,
    /// Deduplicated `(overlay_path, anchor_key)` pairs logged when an anchored overlay could not
    /// resolve its anchor and was suppressed.
    #[doc(hidden)] pub unresolved_anchor_warnings: HashSet<(String, String)>,
    #[doc(hidden)] pub dissolve_scratch: Vec<bool>,
    #[doc(hidden)] pub glyph_scratch: Vec<GlyphQuad>,
    #[doc(hidden)] pub deco_scratch: Vec<PaintedDeco>,
    #[doc(hidden)] pub piece_spans_scratch: Vec<crate::text::Span>,
    #[doc(hidden)] pub piece_pills_scratch: Vec<crate::text::PillChip>,
    #[doc(hidden)] pub piece_span_boxes_scratch: Vec<crate::text::SpanBoxRun>,
    #[doc(hidden)] pub pill_icons_scratch: Vec<crate::text::PillIcon>,
    #[doc(hidden)] pub pill_images_scratch: Vec<(crate::pixels::Pixels, f32, [f32; 2], u32)>,
    #[doc(hidden)] pub bare_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    #[doc(hidden)] pub bare_all_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    #[doc(hidden)] pub pages_scratch: Vec<(u16, u32)>,
    #[doc(hidden)] pub quad_inst_scratch: Vec<Instance>,
    #[doc(hidden)] pub extra_carets_scratch: Vec<[f32; 4]>,
    /// `Instance` indices of selection/mark highlight rects emitted in the current paint pass.
    #[doc(hidden)] pub selection_rect_indices: Vec<usize>,
    #[doc(hidden)] pub layer_scratch: Vec<(usize, usize, usize)>,
    #[doc(hidden)] pub cache_live_scratch: BitVec,
    #[doc(hidden)] pub cache_check_scratch: BitVec,
    #[doc(hidden)] pub cache_paint_scratch: Vec<u64>,
    #[doc(hidden)] pub cache_inside_scratch: BitVec,
    #[doc(hidden)] pub cache_pixels: ActiveCachePixels,
    #[doc(hidden)] pub node_caches: NodeCachesSlot,
    /// The device rows of each field with waiting paragraphs its last paint showed (`text_fill`).
    #[doc(hidden)] pub text_rows: HashMap<NodeId, (f32, f32)>,
    /// Round-robin cursor rotated across waiting `text_fill` candidates when a budgeted pass
    /// saturates, so an early or continuously-edited field cannot starve later visible fields.
    #[doc(hidden)] pub text_fill_cursor: usize,
    /// Each still text piece's quads as it last drew them (`paint_content`), replaced in place
    /// when a node's layout changes and bounded in entries and bytes.
    #[doc(hidden)] pub text_quads: TextQuadsSlot,
    /// Persistent grayscale text-quad cache reserved for isolated `paint_*_at_scale` passes so
    /// repeated scaled repaints hit warm glyph quads without polluting live `text_quads`.
    #[doc(hidden)] pub isolated_text_quads: TextQuadsSlot,
    /// Pooled per-node scratch reused across isolated `paint_*_at_scale` and
    /// `prepare_subtree_capture` walks (`SavedNodeScratch`), released on idle `rest()`.
    #[doc(hidden)] pub isolated_node_scratch: Vec<(usize, Inh, [f32; 4])>,
    /// Swap buffer for `inh_scratch` across isolated `paint_*_at_scale` window walks, avoiding
    /// per-node scatter/gather while keeping live `inh_scratch` intact.
    #[doc(hidden)] pub isolated_inh_scratch: Vec<Inh>,
    /// Pooled open-layer stack reused across isolated paint walks, released on idle `rest()`.
    #[doc(hidden)] pub isolated_layers_scratch: Vec<(usize, usize, usize)>,
    /// Previous isolated scaled paint's emitted `Instance` count for single-allocation reserve.
    #[doc(hidden)] pub isolated_instance_cap: usize,
    /// Cached `(build_gen, nodes_gen, node_len, max_backdrop_blur_pt)` for O(1) repeated
    /// `backdrop_blur_crop_pad` checks in `paint_rect_at_scale`.
    #[doc(hidden)] pub isolated_backdrop_blur: Option<(u64, u64, usize, f32)>,
    /// Reusable [`ScaledPaint`] buffer pooled across `Frame::draw_ui_at_scale` /
    /// `Frame::draw_ui_rect_at_scale` and `PaintFrame` counterparts, released on `rest()`.
    #[doc(hidden)] pub isolated_scaled_paint: Option<Box<ScaledPaint>>,
    /// Cached `TextSystem::atlas.page_gens()` snapshot keyed by
    /// `(clock, resets, page_count, page0_epoch)` so warm `TextQuads` probes borrow
    /// `&[u64; MAX_OVERFLOW_PAGES]` without per-piece array copies or cross-atlas aliasing.
    #[doc(hidden)] pub cached_page_gens_stamp: (u64, u64, usize, u64),
    #[doc(hidden)] pub cached_page_gens: [u64; crate::text::MAX_OVERFLOW_PAGES],
    /// Bounded cache of gradient-shaded glyph RGBA images (`El::text_gradient`).
    #[doc(hidden)] pub gradient_glyphs: GradientGlyphsSlot,
    /// `El::system_material` elements built this frame, in paint order.
    #[doc(hidden)] pub materials: Vec<crate::system_material::MaterialDraw>,
    /// `El::web_image` / `El::web_image_fit` elements built this frame, in paint order.
    #[doc(hidden)] pub web_images: Vec<crate::web_image::WebImageDraw>,
    /// `El::native_view` elements built this frame, in paint order.
    #[doc(hidden)] pub native_views: Vec<crate::native_view::NativeViewDraw>,
    /// Pending macOS Core Animation `El::dot_cycle` offload candidates before overlap check.
    #[doc(hidden)] pub ca_dot_candidates: Vec<CaDotCandidate>,
    /// Unobstructed `El::dot_cycle` elements offloaded to Core Animation this frame.
    #[doc(hidden)] pub host_dot_cycles: Vec<HostDotCycleDraw>,
    /// Pending macOS Core Animation hard-blinking caret offload candidates before overlap check.
    #[doc(hidden)] pub ca_caret_candidates: Vec<CaCaretCandidate>,
    /// Unobstructed hard-blinking carets offloaded to Core Animation this frame.
    #[doc(hidden)] pub host_carets: Vec<HostCaretDraw>,
    /// Deferred hard-blink caret wake captured during a paint build while `native_carets` is on.
    #[doc(hidden)] pub caret_blink_wake_due: Option<f64>,
    /// True when any blinking/pulsing caret in the current frame remains GPU-painted.
    #[doc(hidden)] pub gpu_caret_blink: bool,
    /// True while inside a primary live paint build (between `clear_dot_cycles` and `resolve_ca_carets`).
    #[doc(hidden)] pub in_paint_build: std::rc::Rc<std::cell::Cell<bool>>,
    /// Monotonic paint-order sequence assigned to CA dot-cycle and caret offload candidates.
    #[doc(hidden)] pub ca_seq: u32,
    /// Earliest ambient wake interval armed by GPU-painted `El::dot_cycle` elements this frame.
    #[doc(hidden)] pub dot_cycle_ambient: Option<f64>,
    /// Whether the built tree contains any `El::system_material` element this frame, including
    /// elements that painted nothing (0 opacity, dimmed out, clipped away, or opaque fill).
    #[doc(hidden)] pub has_materials: bool,
    /// Whether this painted frame emitted any `KIND_EFFECT` slot or non-zero compositor mark.
    #[doc(hidden)] pub has_compositor_markers: bool,
    /// Wayland blur regions emitted by `El::system_material` elements this frame (empty unless
    /// `wayland_blur_materials` is enabled).
    #[doc(hidden)] pub wayland_material_blurs: Vec<crate::system_material::WaylandMaterialBlur>,
    /// Non-opaque `El::system_material` draws eligible for Windows 11 Acrylic visuals this frame
    /// (excludes elements whose resolved fill is opaque `alpha * opacity >= 1.0`, while
    /// `materials` still records all visible material elements for `Runtime::system_materials`).
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[doc(hidden)] pub windows_material_draws: Vec<crate::system_material::MaterialDraw>,
    /// Per-window cap on native `El::system_material` views (default `MAX_NATIVE_MATERIALS`,
    /// clamped to `MAX_NATIVE_MATERIALS_CAP`).
    #[doc(hidden)] pub max_native_materials: usize,
    /// Visible `El::system_material` nodes that exceeded `max_native_materials` this frame.
    #[doc(hidden)] pub material_fallbacks: Vec<NodeId>,
    /// Whether this window already emitted its one-time stderr notice for native material fallback.
    #[doc(hidden)] pub material_fallback_warned: bool,
    /// Each node's place in the paint order, kept by the frame build while `Some` (the motion
    /// gate's `z-order`).
    #[doc(hidden)] pub paint_rank: Option<Vec<u32>>,
    /// While `paint_rank` is kept: this frame's icons drawn through their transparent one-texel
    /// apron (`icon_inst` off the pixel grid), by atlas place (`apron_key`), for the gate's raster.
    #[doc(hidden)] pub icon_aprons: Vec<[u32; 3]>,
    /// While `paint_rank` is kept: per-node unsnapped exact rect, snapped box rect, and emitted
    /// glyph bounds in device pixels, for `motion_gate`'s `pixel-jitter` check.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub pixel_probes: Option<Box<dyn PaintEngineSlot>>,
    /// Retained state for in-place `El::shape_with_rev` splicing and quiet idle-paint skipping.
    #[doc(hidden)] pub fast: PaintFastSlot,
    #[doc(hidden)] pub paint_gauge: procwatch::Lease,
    #[doc(hidden)] pub interaction_gauge: procwatch::Lease,
    /// Per-frame CPU spatial tree and flattened `SpatialNode` table (`0 B` heap when disabled).
    #[doc(hidden)] pub spatial: super::spatial::SpatialTree,
    /// Still texts that copied their quads, for tests.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub quads_copied: u64,
}

#[doc(hidden)] pub const MAX_UNRESOLVED_ANCHOR_WARNINGS: usize = 256;
/// Maximum distinct growth-row nodes tracked sparsely for `PaintKeep` `fast_clean_own`.
#[doc(hidden)] pub const SPARSE_GROWTH_DIRTY_LIMIT: usize = 64;

impl PaintState {
    /// Clears every vector in `sp` in place (retaining heap capacities) and parks it on
    /// `self.isolated_scaled_paint` for reuse by later `draw_ui_*_at_scale` calls.
    #[inline]
    #[doc(hidden)]
    pub fn park_scaled_paint(&mut self, mut sp: Box<ScaledPaint>) {
        sp.instances.clear();
        sp.marks.clear();
        #[cfg(feature = "media")]
        sp.surfaces.clear();
        sp.element_shaders.clear();
        sp.layer_masks.clear();
        sp.layer_motion_blurs.clear();
        sp.layer_scroll_fade_blurs.clear();
        sp.layer_drop_shadows.clear();
        sp.layer_render_effects.clear();
        sp.backdrop_filters.clear();
        sp.effect_backdrops.clear();
        if self
            .isolated_scaled_paint
            .as_deref()
            .is_none_or(|cur| sp.instances.capacity() > cur.instances.capacity())
        {
            self.isolated_scaled_paint = Some(sp);
        }
    }

    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        static PAINT_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.paint");
        static INTERACTION_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.interaction");
        Self {
            inh_scratch: Vec::new(),
            inh_clips: Vec::new(),
            inh_cold: Vec::new(),
            cleared_snap_parent_cold: None,
            inh_mods: Vec::new(),
            inh_mods_anim_base: None,
            drawn: Vec::new(),
            srgb_blend: true, dither: true, wide_color_depth: crate::WideColorDepth::Float16,
            native_materials: false,
            native_dot_cycles: false,
            native_carets: false,
            wayland_blur_materials: false,
            #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
            windows_acrylic_materials: false,
            suppress_under_punch: false,
            videos_active: false,
            video_decode_ms: 0.0,
            shader_clocks_active: false,
            repaint_pending: false,
            dirty_epochs_clean: false,
            dirty_epochs_clean_gen: None,
            origin_moved: Vec::new(),
            deferred_width_rows: Vec::new(),
            deferred_width_spans: Vec::new(),
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(), layer_drop_shadows: Vec::new(), layer_render_effects: Vec::new(), backdrop_filters: Vec::new(), presence_blur_cohort: Vec::new(), effect_backdrops: Vec::new(),
            open_sfb_exempt: Vec::new(),
            animated_icons: false,
            animated_icons_shown: false,
            node_animated_icon: false,
            node_image: NodeImage::None,
            passive_shape_mode: crate::el::PassiveShapeMode::Live,
            caret_blink_seen: false,
            drawn_rect_wrote: false,
            icon_anim_wake: None,
            icon_anim_clocks: HashMap::default(),
            scale_frame: None,
            row_dy: Vec::new(),
            row_h: Vec::new(),
            row_mask: Vec::new(),
            row_phase_pt: Vec::new(),
            row_after_phase_pt: Vec::new(),
            row_dy_exact: Vec::new(),
            growth_dirty_nodes: Vec::new(),
            growth_dirty_overflow: false,
            edge_top: HashMap::default(),
            drawn_scale: Vec::new(),
            seen: BitVec::new(),
            video_signature: 0,
            pixel_snap: PixelSnapSlot::new(),
            static_scales: StaticScalesSlot::new(),
            keep: PaintKeepSlot::new(),
            turn_scratch: Vec::new(),
            unturned_drawn: Vec::new(),
            self_origin_delta: Vec::new(),
            offset_snap_now: Vec::new(),
            row_lifts: Vec::new(),
            layer_paint_order: Vec::new(),
            layer_order_gen: 0,
            drawn_gen: 1,
            lifted_anchors: Vec::new(),
            order_first: Vec::new(),
            order_next: Vec::new(),
            order_ranks: Vec::new(),
            order_lifted: Vec::new(),
            order_lifted_pos: Vec::new(),
            order_base_rank: Vec::new(),
            order_above: Vec::new(),
            last_anchor_targets: HashMap::default(),
            unresolved_anchor_warnings: HashSet::default(),
            dissolve_scratch: Vec::new(),
            glyph_scratch: Vec::new(),
            deco_scratch: Vec::new(),
            piece_spans_scratch: Vec::new(),
            piece_pills_scratch: Vec::new(),
            piece_span_boxes_scratch: Vec::new(),
            pill_icons_scratch: Vec::new(),
            pill_images_scratch: Vec::new(),
            bare_scratch: Vec::new(),
            bare_all_scratch: Vec::new(),
            pages_scratch: Vec::new(),
            quad_inst_scratch: Vec::new(),
            extra_carets_scratch: Vec::new(),
            selection_rect_indices: Vec::new(),
            layer_scratch: Vec::new(),
            cache_live_scratch: BitVec::new(),
            cache_check_scratch: BitVec::new(),
            cache_paint_scratch: Vec::new(),
            cache_inside_scratch: BitVec::new(),
            cache_pixels: ActiveCachePixels::default(),
            node_caches: NodeCachesSlot::new(),
            text_rows: HashMap::default(),
            text_fill_cursor: 0,
            text_quads: TextQuadsSlot::new(),
            isolated_text_quads: TextQuadsSlot::new(),
            isolated_node_scratch: Vec::new(),
            isolated_inh_scratch: Vec::new(),
            isolated_layers_scratch: Vec::new(),
            isolated_instance_cap: 0,
            isolated_backdrop_blur: None,
            isolated_scaled_paint: None,
            cached_page_gens_stamp: (u64::MAX, u64::MAX, usize::MAX, u64::MAX),
            cached_page_gens: [0; crate::text::MAX_OVERFLOW_PAGES],
            gradient_glyphs: GradientGlyphsSlot::new(),
            materials: Vec::new(),
            web_images: Vec::new(),
            native_views: Vec::new(),
            ca_dot_candidates: Vec::new(),
            host_dot_cycles: Vec::new(),
            ca_caret_candidates: Vec::new(),
            host_carets: Vec::new(),
            caret_blink_wake_due: None,
            gpu_caret_blink: false,
            in_paint_build: std::rc::Rc::new(std::cell::Cell::new(false)),
            ca_seq: 0,
            dot_cycle_ambient: None,
            has_materials: false,
            has_compositor_markers: false,
            wayland_material_blurs: Vec::new(),
            #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
            windows_material_draws: Vec::new(),
            max_native_materials: crate::MAX_NATIVE_MATERIALS,
            material_fallbacks: Vec::new(),
            material_fallback_warned: false,
            paint_rank: None,
            icon_aprons: Vec::new(),
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            pixel_probes: None,
            fast: PaintFastSlot::new(),
            paint_gauge: procwatch::Lease::empty(&PAINT_GAUGE),
            interaction_gauge: procwatch::Lease::empty(&INTERACTION_GAUGE),
            spatial: super::spatial::SpatialTree::default(),
            #[cfg(any(test, feature = "test-helpers"))]
            quads_copied: 0,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_gen(&self) -> u64 {
        self.drawn_gen
    }

    #[inline]
    #[doc(hidden)] pub fn bump_drawn_gen(&mut self) {
        self.drawn_gen = self.drawn_gen.wrapping_add(1);
        if self.drawn_gen == 0 {
            self.drawn_gen = 1;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn reserve_element_shaders_for_test(&mut self, additional: usize) {
        self.element_shaders.reserve(additional);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn shader_and_rank_capacities(&self) -> (usize, Option<usize>) {
        (self.element_shaders.capacity(), self.paint_rank.as_ref().map(Vec::capacity))
    }

    #[doc(hidden)] pub fn srgb_blend(&self) -> bool {
        self.srgb_blend
    }

    #[inline]
    #[doc(hidden)] pub fn set_srgb_blend(&mut self, enabled: bool) -> bool {
        let changed = self.srgb_blend != enabled;
        self.srgb_blend = enabled;
        changed
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))]
    #[inline]
    #[doc(hidden)] pub fn native_materials(&self) -> bool {
        self.native_materials
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))] #[inline]
    #[doc(hidden)] pub fn set_native_materials(&mut self, native: bool) { self.native_materials = native; }
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))] #[inline]
    #[doc(hidden)] pub fn set_native_dot_cycles(&mut self, native: bool) { self.native_dot_cycles = native; }
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))] #[inline]
    #[doc(hidden)] pub fn set_native_carets(&mut self, native: bool) { self.native_carets = native; }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))] #[inline]
    #[doc(hidden)] pub fn host_dot_cycles(&self) -> &[HostDotCycleDraw] { &self.host_dot_cycles }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))] #[inline]
    #[doc(hidden)] pub fn host_carets(&self) -> &[HostCaretDraw] { &self.host_carets }
    #[inline]
    #[doc(hidden)] pub fn caret_offloaded(&self) -> bool { !self.host_carets.is_empty() && !self.gpu_caret_blink }
    #[inline]
    #[doc(hidden)] pub fn next_ca_seq(&mut self) -> u32 { let s = self.ca_seq; self.ca_seq = self.ca_seq.wrapping_add(1); s }

    #[inline]
    #[doc(hidden)] pub fn truncate_selection_rects(&mut self, inst_len: usize) {
        while self.selection_rect_indices.last().is_some_and(|&idx| idx >= inst_len) {
            self.selection_rect_indices.pop();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn shift_selection_rect_indices_from(&mut self, at: usize, delta: usize) {
        if delta == 0 {
            return;
        }
        for idx in self.selection_rect_indices.iter_mut().rev() {
            if *idx < at {
                break;
            }
            *idx += delta;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn shift_selection_rect_indices_signed(&mut self, at: usize, delta: isize) {
        if delta > 0 {
            self.shift_selection_rect_indices_from(at, delta.unsigned_abs());
        } else if delta < 0 {
            let sub = delta.unsigned_abs();
            for idx in self.selection_rect_indices.iter_mut().rev() {
                if *idx < at {
                    break;
                }
                *idx = idx.saturating_sub(sub);
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_dot_cycles(&mut self) {
        self.ca_dot_candidates.clear();
        self.host_dot_cycles.clear();
        self.ca_caret_candidates.clear();
        self.host_carets.clear();
        self.caret_blink_wake_due = None;
        self.gpu_caret_blink = false;
        self.ca_seq = 0;
        self.dot_cycle_ambient = None;
    }

    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))] #[inline]
    #[doc(hidden)] pub fn set_windows_acrylic_materials(&mut self, on: bool) { self.windows_acrylic_materials = on; }
    #[inline] #[doc(hidden)] pub fn suppress_under_punch(&self) -> bool { self.suppress_under_punch }
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", all(target_arch = "wasm32", target_os = "unknown")))] #[inline]
    #[doc(hidden)] pub fn set_suppress_under_punch(&mut self, suppress: bool) { self.suppress_under_punch = suppress; }

    #[inline]
    #[doc(hidden)] pub fn set_wayland_blur_materials(&mut self, on: bool) -> bool {
        if self.wayland_blur_materials == on {
            return false;
        }
        self.wayland_blur_materials = on;
        if !on {
            self.has_materials = false;
            self.wayland_material_blurs.clear();
        }
        true
    }

    #[inline]
    #[doc(hidden)] pub fn tracks_native_materials(&self) -> bool {
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        if self.windows_acrylic_materials {
            return true;
        }
        self.native_materials || self.wayland_blur_materials
    }

    #[inline]
    #[doc(hidden)] pub fn videos_active(&self) -> bool {
        self.videos_active
    }

    #[inline]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn video_decode_ms(&self) -> f64 {
        self.video_decode_ms
    }

    #[inline]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn take_video_decode_ms(&mut self) -> f64 {
        std::mem::take(&mut self.video_decode_ms)
    }

    #[inline]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn add_video_decode_ms(&mut self, ms: f64) {
        if ms.is_finite() && ms > 0.0 {
            self.video_decode_ms += ms;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_videos_active_for_test(&mut self, active: bool) {
        self.videos_active = active;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_animated_icons_for_test(&mut self, active: bool) {
        self.animated_icons = active;
    }

    #[inline]
    #[doc(hidden)] pub fn shader_clocks_active(&self) -> bool {
        self.shader_clocks_active
    }

    #[inline]
    #[doc(hidden)] pub fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] { &self.element_shaders }
    #[inline]
    #[doc(hidden)] pub fn layer_masks(&self) -> &[crate::render::LayerMaskDraw] { &self.layer_masks }
    #[doc(hidden)] pub fn layer_motion_blurs(&self) -> &[crate::render::LayerMotionBlurDraw] { &self.layer_motion_blurs }
    #[doc(hidden)] pub fn layer_scroll_fade_blurs(&self) -> &[crate::render::LayerScrollFadeBlurDraw] { &self.layer_scroll_fade_blurs }
    #[inline]
    #[doc(hidden)] pub fn layer_drop_shadows(&self) -> &[crate::render::LayerDropShadowDraw] { &self.layer_drop_shadows }
    #[inline]
    #[doc(hidden)] pub fn layer_render_effects(&self) -> &[crate::render::LayerRenderEffectDraw] { &self.layer_render_effects }
    #[doc(hidden)] pub fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] { &self.backdrop_filters }
    #[doc(hidden)] pub fn effect_backdrops(&self) -> &[crate::render::EffectBackdropDraw] { &self.effect_backdrops }
    #[inline]
    #[doc(hidden)] pub fn presence_blur_cohort(&self) -> &[crate::render::BlurCohortSlot] { &self.presence_blur_cohort }

    /// Whether the last painted frame emitted any custom shader, layer-effect, or backdrop draw
    /// requiring `has_dynamic_or_unowned_element_shader` or `custom_layer_draw_bounds` scans.
    #[inline]
    #[doc(hidden)] pub fn has_custom_layer_draws(&self) -> bool {
        !self.element_shaders.is_empty()
            || !self.layer_masks.is_empty()
            || !self.layer_motion_blurs.is_empty()
            || !self.layer_scroll_fade_blurs.is_empty()
            || !self.layer_drop_shadows.is_empty()
            || !self.layer_render_effects.is_empty()
            || !self.backdrop_filters.is_empty()
            || !self.effect_backdrops.is_empty()
    }

    /// Whether the last painted frame emitted any `El::effect` slot or non-zero `El::mark`.
    #[inline]
    #[doc(hidden)] pub fn has_compositor_markers(&self) -> bool {
        self.has_compositor_markers
    }

}

impl PaintState {
    /// Resolves `h.cold` to its `InhCold` entry, or `&InhCold::DEFAULT` when `0`.
    #[inline(always)]
    #[doc(hidden)] pub fn inh_cold_of(&self, h: &Inh) -> &InhCold {
        match h.cold.checked_sub(1).and_then(|k| self.inh_cold.get(k as usize)) {
            Some(c) => c,
            None => &InhCold::DEFAULT,
        }
    }

    /// Resolves `h.clip_id` to `(clip, paint_clip)` against `self.inh_clips` / `self.inh_cold`.
    #[inline(always)]
    #[doc(hidden)] pub fn inh_clips_of(&self, h: &Inh) -> ([f32; 4], [f32; 4]) {
        inh::resolve_inh_clips(h, &self.inh_clips, &self.inh_cold)
    }

    /// Resolves `h.clip_id` to its logical `clip` rect.
    #[inline(always)]
    #[doc(hidden)] pub fn inh_clip_of(&self, h: &Inh) -> [f32; 4] {
        self.inh_clips_of(h).0
    }

    /// Resolves `h.clip_id` to its `paint_clip` rect.
    #[inline(always)]
    #[doc(hidden)] pub fn inh_paint_clip_of(&self, h: &Inh) -> [f32; 4] {
        self.inh_clips_of(h).1
    }

    /// Interns `(clip, paint_clip)` into `self.inh_clips`, spilling into `cold.clip_spill` on
    /// overflow (`>= 65,535` distinct clip pairs).
    #[inline]
    #[doc(hidden)] pub fn store_inh_clips(
        &mut self,
        parent_clip_id: u16,
        clip: [f32; 4],
        paint_clip: [f32; 4],
        cold: &mut InhCold,
    ) -> u16 {
        inh::store_inh_clips_into(&mut self.inh_clips, parent_clip_id, clip, paint_clip, cold)
    }

    /// Updates `inh`'s `clip_id` (and `cold` if spilling) to store `(clip, paint_clip)`.
    #[inline]
    #[doc(hidden)] pub fn set_inh_clips(
        &mut self,
        inh: &mut Inh,
        parent_clip_id: u16,
        clip: [f32; 4],
        paint_clip: [f32; 4],
    ) {
        if (inh.cold == 0 || self.inh_cold_of(inh).clip_spill.is_none())
            && let Some(cid) = inh::store_inh_clips_inline(&mut self.inh_clips, parent_clip_id, clip, paint_clip)
        {
            inh.clip_id = cid;
            return;
        }
        let mut cold = *self.inh_cold_of(inh);
        let had_spill = cold.clip_spill.is_some();
        let cid = self.store_inh_clips(parent_clip_id, clip, paint_clip, &mut cold);
        inh.clip_id = cid;
        if had_spill || cid == inh::CLIP_OVERFLOW {
            inh.cold = self.store_inh_cold(inh.cold, cold);
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inh_mod_of(&self, h: &Inh) -> &inh::InhMod { inh::resolve_inh_mod(h, &self.inh_mods) }
    #[inline]
    #[doc(hidden)] pub fn store_inh_mod(&mut self, parent_mod_id: u32, m: inh::InhMod) -> u32 {
        inh::store_inh_mod_in(&mut self.inh_mods, parent_mod_id, m)
    }
    #[inline]
    #[doc(hidden)] pub fn update_inh_mod(&mut self, inh: &mut Inh, f: impl FnOnce(&mut inh::InhMod)) {
        let mut m = *self.inh_mod_of(inh);
        f(&mut m);
        inh.mod_id = self.store_inh_mod(inh.mod_id, m);
    }
    #[inline]
    #[doc(hidden)] pub fn update_inh_mod_at(&mut self, idx: usize, f: impl FnOnce(&mut inh::InhMod)) {
        let cur = self.inh_scratch[idx].mod_id;
        let mut m = *self.inh_mod_of(&self.inh_scratch[idx]);
        f(&mut m);
        self.inh_scratch[idx].mod_id = self.store_inh_mod(cur, m);
    }
    /// Mutates `inh_scratch[idx]`'s modifier during post-build animation-only ticks using one
    /// dedicated unshared slot per animated node so continuous ticks stay O(active nodes) bounded.
    #[inline]
    #[doc(hidden)] pub fn update_inh_mod_at_anim(&mut self, idx: usize, f: impl FnOnce(&mut inh::InhMod)) {
        let base = *self.inh_mods_anim_base.get_or_insert(self.inh_mods.len());
        let cur = self.inh_scratch[idx].mod_id;
        let orig = *self.inh_mod_of(&self.inh_scratch[idx]);
        let mut m = orig;
        f(&mut m);
        if cur as usize > base {
            self.inh_mods[cur as usize - 1] = m;
        } else if !m.eq_bits(&orig) {
            self.inh_mods.push(m);
            self.inh_scratch[idx].mod_id = self.inh_mods.len() as u32;
        }
    }

    /// Stores `cold` in `self.inh_cold` (1-based), returning `0` for `DEFAULT` and reusing
    /// `parent_cold` or a recent matching tail entry.
    #[inline]
    #[doc(hidden)] pub fn store_inh_cold(&mut self, parent_cold: u32, cold: InhCold) -> u32 {
        inh::store_inh_cold_in(&mut self.inh_cold, parent_cold, &cold, true)
    }
}
