//! Per-frame paint scratch buffers, drawn geometry, layer caches, text quad caches and paint
//! outputs owned by [`RuntimeCore`].
use super::*;

mod bitvec;
mod layer_order;

pub(in crate::runtime) use bitvec::BitVec;

/// Retained paint-pass scratch, reuse record, drawn geometry, layer caches and per-frame paint
/// outputs. Ordered hot-first under `#[repr(C)]` so per-node vectors (`inh_scratch`, `drawn`,
/// `row_dy`, `row_h`, `row_mask`, `drawn_scale`, `seen`) and `pixel_snap` sit together and first
/// ahead of the larger reuse record and cold cache tables.
#[repr(C)]
pub(crate) struct PaintState {
    pub(in crate::runtime) inh_scratch: Vec<Inh>,
    /// Cold inherited paint fields indexed by `Inh::cold` (1-based; 0 = `InhCold::DEFAULT`).
    pub(in crate::runtime) inh_cold: Vec<InhCold>,
    /// Drawn rect per node (points, root space), for tools and hit tests.
    pub(crate) drawn: Vec<[f32; 4]>,
    /// Gamma-space (sRGB) blending for translucent fills, shadows and blurs (on by default).
    pub(in crate::runtime) srgb_blend: bool,
    /// The shell shows native views for the first `max_native_materials` of `materials`; their
    /// elements skip their fill and cut their shadows out of their interior.
    pub(super) native_materials: bool,
    /// macOS live GPU windows offload eligible unobstructed `El::dot_cycle` elements to Core Animation.
    pub(super) native_dot_cycles: bool,
    /// Wayland compositor behind-window blur backs `El::system_material` elements on this
    /// transparent surface when `WindowBackdrop::None` is active.
    pub(super) wayland_blur_materials: bool,
    /// Windows 11 Acrylic behind-window blur backs non-opaque `El::system_material` elements on
    /// this transparent DirectComposition surface using Wayland-aligned fill rules (opaque fills
    /// stay opaque and unblurred; translucent fills tint over Acrylic; no fill paints transparent
    /// so Acrylic supplies the theme-aware system tint).
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    pub(super) windows_acrylic_materials: bool,
    /// A drawn video is playing or seeking: keep drawing frames.
    pub(super) videos_active: bool,
    /// A visible `El::shader` opted into the runtime clock: keep drawing frames.
    pub(super) shader_clocks_active: bool,
    /// Custom `El::shader` passes emitted for this frame's `instances`.
    pub(super) element_shaders: Vec<crate::render::ElementShaderDraw>,
    /// Linear-gradient alpha masks emitted for this frame's `instances`.
    pub(super) layer_masks: Vec<crate::render::LayerMaskDraw>,
    /// Shutter motion-blur draws emitted for this frame's `instances`.
    pub(super) layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    pub(super) layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>, pub(super) backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    /// Open nested sticky subtrees inside an active scroll-fade-blur layer: `(sticky_node, draw_idx, inst_start, edge_mask)`.
    pub(super) open_sfb_exempt: Vec<(usize, usize, u32, u8)>,
    /// A drawn animated SVG icon is advancing right now: keep drawing frames.
    pub(super) animated_icons: bool,
    /// A painted animated SVG icon is active (moving or waiting on a flat hold), even while the
    /// window is covered: tells Windows occlusion polling (`loops_shown`) to watch for uncover.
    pub(super) animated_icons_shown: bool,
    /// Current node painted a live animated icon (moving or waiting): prevents `PaintKeep` from
    /// freezing its quad across frames while active, without blocking sibling subtrees.
    pub(super) node_animated_icon: bool,
    pub(super) node_image: paint_keep::NodeImage,
    /// How `El::shape_with_rev` nodes sample their passive revision cell during this paint pass.
    pub(crate) passive_shape_mode: crate::el::PassiveShapeMode,
    /// This paint pass observed a blinking-eligible caret; clears `edit.caret_blink` otherwise.
    pub(in crate::runtime) caret_blink_seen: bool,
    /// Last `step_motion` wrote a changed rect to a bound `El::drawn_rect_into` live value.
    pub(in crate::runtime) drawn_rect_wrote: bool,
    /// Earliest runtime timestamp when a flat-hold animated icon resumes moving (`wake_for_motion`).
    pub(super) icon_anim_wake: Option<f64>,
    /// Per-instance playback clock keyed by `(NodeId, scope_id, icon_ptr)` for finite and
    /// application-controlled animated icons.
    pub(super) icon_anim_clocks: HashMap<(NodeId, u64, crate::text::IconCacheKey), crate::PlaybackClock>,
    /// Frame requested by scale settling or pixel snapping in the last paint.
    pub(super) scale_frame: Option<AnotherFrame>,
    /// Per node index this frame: presented row top dy, row height override, and bottom feather
    /// mask. Empty (`len == 0`, allocated lazily on first active `GrowthSpec` stack; `row_*_at`
    /// returns defaults when empty).
    pub(in crate::runtime) row_dy: Vec<f32>,
    pub(in crate::runtime) row_h: Vec<f32>,
    pub(in crate::runtime) row_mask: Vec<f32>,
    /// Highest opaque bottom-edge position `h - mask` presented on each growing row, so
    /// `withheld` and `rewrap` never pull the bottom feather upward over already-revealed ink.
    pub(in crate::runtime) edge_top: HashMap<NodeId, f32>,
    /// The scale each node's text drew at (its own and its ancestors'), for text hit tests.
    /// Empty (`len == 0`, allocated lazily on first non-unit scale `!= 1.0`; `drawn_scale_at`
    /// returns `1.0` when empty).
    pub(crate) drawn_scale: Vec<f32>,
    /// Per node: it drew inside its clip and the window in the last build (1 bit per node).
    pub(super) seen: BitVec,
    /// Drawn videos' state generations; a change re-runs the view.
    pub(super) video_signature: u64,
    pub(in crate::runtime) pixel_snap: pixel_snap::Glides,
    /// Last scale observation per node that has a scale or had one. See [`ScaleMotion`].
    pub(super) static_scales: HashMap<NodeId, ScaleSettle>,
    /// What the last paint painted, for subtrees that would paint it again (`paint_keep`).
    pub(in crate::runtime) keep: paint_keep::PaintKeep,
    /// The composed turns `Inh::turn` points into, rebuilt each paint.
    pub(in crate::runtime) turn_scratch: Vec<Turn>,
    /// For nodes inside a turned layer: `(unturned_rect_pt, unturned_clip_px)`. Empty unless a
    /// node turns.
    pub(in crate::runtime) unturned_drawn: Vec<([f32; 4], [f32; 4])>,
    /// Per-node `(rest_origin, live_minus_rest)` in points inside `paint_contained_self` subtrees.
    /// Empty unless a `paint_contained_self` node is painted this frame.
    pub(in crate::runtime) self_origin_delta: Vec<([f32; 2], [f32; 2])>,
    /// Per-node live paint-only offset snap delta (device px) while an ancestor's `prop::OFFSET`
    /// is animating. Empty unless an offset spring is active this frame.
    pub(in crate::runtime) offset_snap_now: Vec<Option<[f32; 2]>>,
    /// Growth rows whose contents draw lifted this frame (`GrowTrack::hide_above`): index, points.
    pub(super) row_lifts: Vec<(usize, f32)>,
    /// Only nonempty when retained exit nodes or matched flights make storage order differ
    /// from paint order.
    pub(super) layer_paint_order: Vec<usize>,
    /// Bumped whenever `layer_paint_order` is recomputed or cleared, for `apply`'s skip guard.
    pub(super) layer_order_gen: u64,
    /// Sorted indices of anchored overlays lifted in `update_layer_paint_order` so they paint
    /// after (and above) a `.raise()` or flying subtree containing their anchor.
    pub(super) lifted_anchors: Vec<usize>,
    pub(super) order_first: Vec<usize>,
    pub(super) order_next: Vec<usize>,
    pub(super) order_ranks: Vec<((i32, u8), usize)>,
    pub(super) order_lifted: Vec<usize>,
    pub(super) order_lifted_pos: Vec<u32>,
    pub(super) order_base_rank: Vec<usize>,
    pub(super) order_above: Vec<usize>,
    /// Last resolved `(target_rect, zoom)` per anchored overlay node id, so an exiting overlay
    /// holds its position if its anchor unmounts mid-exit instead of snapping to `(0, 0)`.
    pub(in crate::runtime) last_anchor_targets: HashMap<NodeId, ([f32; 4], f32, [f32; 4])>,
    /// Deduplicated `(overlay_path, anchor_key)` pairs logged when an anchored overlay could not
    /// resolve its anchor and was suppressed.
    pub(in crate::runtime) unresolved_anchor_warnings: HashSet<(String, String)>,
    pub(super) dissolve_scratch: Vec<bool>,
    pub(in crate::runtime) glyph_scratch: Vec<GlyphQuad>,
    pub(super) deco_scratch: Vec<PaintedDeco>,
    pub(super) piece_spans_scratch: Vec<crate::text::Span>,
    pub(super) pill_icons_scratch: Vec<crate::text::PillIcon>,
    pub(super) pill_images_scratch: Vec<(crate::pixels::Pixels, f32, [f32; 2], u32)>,
    pub(super) bare_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    pub(super) bare_all_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    pub(super) pages_scratch: Vec<(u16, u32)>,
    pub(super) quad_inst_scratch: Vec<Instance>,
    pub(super) extra_carets_scratch: Vec<[f32; 4]>,
    pub(super) layer_scratch: Vec<(usize, usize, usize)>,
    pub(in crate::runtime) cache_live_scratch: BitVec,
    pub(super) cache_check_scratch: BitVec,
    pub(super) cache_paint_scratch: Vec<u64>,
    pub(super) cache_inside_scratch: BitVec,
    pub(in crate::runtime) node_caches: HashMap<NodeId, NodeCache>,
    /// The device rows of each field with waiting paragraphs its last paint showed (`text_fill`).
    pub(in crate::runtime) text_rows: HashMap<NodeId, (f32, f32)>,
    /// Each still text piece's quads as it last drew them (`paint_content`), replaced in place
    /// when a node's layout changes and bounded in entries and bytes.
    pub(in crate::runtime) text_quads: quads::TextQuads,
    /// Bounded cache of gradient-shaded glyph RGBA images (`El::text_gradient`).
    pub(in crate::runtime) gradient_glyphs: super::content::GradientGlyphCache,
    /// `El::system_material` elements built this frame, in paint order.
    pub(super) materials: Vec<crate::system_material::MaterialDraw>,
    /// `El::web_image` / `El::web_image_fit` elements built this frame, in paint order.
    pub(super) web_images: Vec<crate::web_image::WebImageDraw>,
    /// `El::native_view` elements built this frame, in paint order.
    pub(super) native_views: Vec<crate::native_view::NativeViewDraw>,
    /// Pending macOS Core Animation `El::dot_cycle` offload candidates before overlap check.
    pub(super) ca_dot_candidates: Vec<paint_keep::cycle::dot_cycle::CaDotCandidate>,
    /// Unobstructed `El::dot_cycle` elements offloaded to Core Animation this frame.
    pub(super) host_dot_cycles: Vec<paint_keep::cycle::dot_cycle::HostDotCycleDraw>,
    /// Earliest ambient wake interval armed by GPU-painted `El::dot_cycle` elements this frame.
    pub(super) dot_cycle_ambient: Option<f32>,
    /// Whether the built tree contains any `El::system_material` element this frame, including
    /// elements that painted nothing (0 opacity, dimmed out, clipped away, or opaque fill).
    pub(super) has_materials: bool,
    /// Whether this painted frame emitted any `KIND_EFFECT` slot or non-zero compositor mark.
    pub(super) has_compositor_markers: bool,
    /// Wayland blur regions emitted by `El::system_material` elements this frame (empty unless
    /// `wayland_blur_materials` is enabled).
    pub(super) wayland_material_blurs: Vec<crate::system_material::WaylandMaterialBlur>,
    /// Non-opaque `El::system_material` draws eligible for Windows 11 Acrylic visuals this frame
    /// (excludes elements whose resolved fill is opaque `alpha * opacity >= 1.0`, while
    /// `materials` still records all visible material elements for `Runtime::system_materials`).
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    pub(super) windows_material_draws: Vec<crate::system_material::MaterialDraw>,
    /// Per-window cap on native `El::system_material` views (default `MAX_NATIVE_MATERIALS`,
    /// clamped to `MAX_NATIVE_MATERIALS_CAP`).
    pub(super) max_native_materials: usize,
    /// Visible `El::system_material` nodes that exceeded `max_native_materials` this frame.
    pub(super) material_fallbacks: Vec<NodeId>,
    /// Whether this window already emitted its one-time stderr notice for native material fallback.
    pub(super) material_fallback_warned: bool,
    /// Each node's place in the paint order, kept by the frame build while `Some` (the motion
    /// gate's `z-order`).
    pub(super) paint_rank: Option<Vec<u32>>,
    /// While `paint_rank` is kept: this frame's icons drawn through their transparent one-texel
    /// apron (`icon_inst` off the pixel grid), by atlas place (`apron_key`), for the gate's raster.
    pub(super) icon_aprons: Vec<[u32; 3]>,
    /// While `paint_rank` is kept: per-node unsnapped exact rect, snapped box rect, and emitted
    /// glyph bounds in device pixels, for `motion_gate`'s `pixel-jitter` check.
    pub(in crate::runtime) pixel_probes: Vec<Option<crate::runtime::paint_probe::PixelProbe>>,
    /// Retained state for in-place `El::shape_with_rev` splicing and quiet idle-paint skipping.
    pub(in crate::runtime) fast: super::content::shape_patch::PaintFastState,
    pub(in crate::runtime) paint_gauge: procwatch::Lease,
    pub(in crate::runtime) interaction_gauge: procwatch::Lease,
    /// Strictly lazy per-window independent presentation bridge (`None` when unused: 0 allocs/threads).
    pub(crate) present: Option<Box<crate::present::PresentBridge>>,
    /// Still texts that copied their quads, for tests.
    #[cfg(test)]
    pub(super) quads_copied: u64,
}

pub(in crate::runtime) const MAX_UNRESOLVED_ANCHOR_WARNINGS: usize = 256;

impl PaintState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        static PAINT_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.paint");
        static INTERACTION_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.interaction");
        Self {
            inh_scratch: Vec::new(),
            inh_cold: Vec::new(),
            drawn: Vec::new(),
            srgb_blend: true,
            native_materials: false,
            native_dot_cycles: false,
            wayland_blur_materials: false,
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            windows_acrylic_materials: false,
            videos_active: false,
            shader_clocks_active: false,
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(), backdrop_filters: Vec::new(),
            open_sfb_exempt: Vec::new(),
            animated_icons: false,
            animated_icons_shown: false,
            node_animated_icon: false,
            node_image: paint_keep::NodeImage::None,
            passive_shape_mode: crate::el::PassiveShapeMode::Live,
            caret_blink_seen: false,
            drawn_rect_wrote: false,
            icon_anim_wake: None,
            icon_anim_clocks: HashMap::default(),
            scale_frame: None,
            row_dy: Vec::new(),
            row_h: Vec::new(),
            row_mask: Vec::new(),
            edge_top: HashMap::default(),
            drawn_scale: Vec::new(),
            seen: BitVec::new(),
            video_signature: 0,
            pixel_snap: Default::default(),
            static_scales: HashMap::default(),
            keep: Default::default(),
            turn_scratch: Vec::new(),
            unturned_drawn: Vec::new(),
            self_origin_delta: Vec::new(),
            offset_snap_now: Vec::new(),
            row_lifts: Vec::new(),
            layer_paint_order: Vec::new(),
            layer_order_gen: 0,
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
            pill_icons_scratch: Vec::new(),
            pill_images_scratch: Vec::new(),
            bare_scratch: Vec::new(),
            bare_all_scratch: Vec::new(),
            pages_scratch: Vec::new(),
            quad_inst_scratch: Vec::new(),
            extra_carets_scratch: Vec::new(),
            layer_scratch: Vec::new(),
            cache_live_scratch: BitVec::new(),
            cache_check_scratch: BitVec::new(),
            cache_paint_scratch: Vec::new(),
            cache_inside_scratch: BitVec::new(),
            node_caches: HashMap::default(),
            text_rows: HashMap::default(),
            text_quads: quads::TextQuads::new(),
            gradient_glyphs: super::content::GradientGlyphCache::new(),
            materials: Vec::new(),
            web_images: Vec::new(),
            native_views: Vec::new(),
            ca_dot_candidates: Vec::new(),
            host_dot_cycles: Vec::new(),
            dot_cycle_ambient: None,
            has_materials: false,
            has_compositor_markers: false,
            wayland_material_blurs: Vec::new(),
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            windows_material_draws: Vec::new(),
            max_native_materials: crate::MAX_NATIVE_MATERIALS,
            material_fallbacks: Vec::new(),
            material_fallback_warned: false,
            paint_rank: None,
            icon_aprons: Vec::new(),
            pixel_probes: Vec::new(),
            fast: super::content::shape_patch::PaintFastState::default(),
            paint_gauge: procwatch::Lease::empty(&PAINT_GAUGE),
            interaction_gauge: procwatch::Lease::empty(&INTERACTION_GAUGE),
            present: None,
            #[cfg(test)]
            quads_copied: 0,
        }
    }

    /// Retained heap bytes of `PaintState`'s scratch vectors and auxiliary maps/sets (excluding
    /// `keep`, `text_quads`, and `present`, which report separately).
    pub(in crate::runtime) fn scratch_retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }
        #[inline(always)] fn mb<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
            m.capacity().saturating_mul(size_of::<(K, V)>() + 1)
        }
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        let win_mat = vb(&self.windows_material_draws);
        #[cfg(not(any(test, all(target_os = "windows", feature = "windows-system-material"))))]
        let win_mat = 0;
        let unresolved_str: usize = self.unresolved_anchor_warnings.iter().map(|(a, b)| a.capacity() + b.capacity()).sum();
        let unresolved_tbl = self.unresolved_anchor_warnings.capacity().saturating_mul(size_of::<(String, String)>() + 1);
        vb(&self.inh_scratch) + vb(&self.inh_cold) + vb(&self.drawn) + vb(&self.drawn_scale) + self.seen.heap_bytes()
            + vb(&self.row_dy) + vb(&self.row_h) + vb(&self.row_mask)
            + vb(&self.element_shaders) + vb(&self.layer_masks) + vb(&self.layer_motion_blurs) + vb(&self.layer_scroll_fade_blurs) + vb(&self.backdrop_filters) + vb(&self.open_sfb_exempt)
            + vb(&self.turn_scratch) + vb(&self.unturned_drawn) + vb(&self.self_origin_delta) + vb(&self.offset_snap_now) + vb(&self.row_lifts)
            + vb(&self.layer_paint_order) + vb(&self.lifted_anchors)
            + vb(&self.order_first) + vb(&self.order_next) + vb(&self.order_ranks) + vb(&self.order_lifted) + vb(&self.order_lifted_pos) + vb(&self.order_base_rank) + vb(&self.order_above)
            + vb(&self.dissolve_scratch) + vb(&self.glyph_scratch) + vb(&self.deco_scratch) + vb(&self.piece_spans_scratch)
            + vb(&self.pill_icons_scratch) + vb(&self.pill_images_scratch) + vb(&self.bare_scratch) + vb(&self.bare_all_scratch)
            + vb(&self.pages_scratch) + vb(&self.quad_inst_scratch) + vb(&self.extra_carets_scratch) + vb(&self.layer_scratch)
            + self.cache_live_scratch.heap_bytes() + self.cache_check_scratch.heap_bytes() + vb(&self.cache_paint_scratch) + self.cache_inside_scratch.heap_bytes()
            + vb(&self.materials) + vb(&self.web_images) + vb(&self.native_views) + vb(&self.ca_dot_candidates) + vb(&self.host_dot_cycles)
            + vb(&self.wayland_material_blurs) + vb(&self.material_fallbacks) + vb(&self.icon_aprons) + vb(&self.pixel_probes)
            + win_mat + self.paint_rank.as_ref().map_or(0, vb)
            + mb(&self.icon_anim_clocks) + mb(&self.edge_top) + mb(&self.static_scales) + mb(&self.last_anchor_targets)
            + mb(&self.node_caches) + mb(&self.text_rows) + unresolved_tbl + unresolved_str
    }

    #[inline]
    pub(in crate::runtime) fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: (usize, usize),
        live_marks: usize,
        idle_rest: bool,
        tree: &types::TreeState,
    ) {
        paint_keep::rest_paint_state(self, live_nodes, live_inst, live_hits, live_marks, idle_rest, tree);
        if self.present.as_mut().is_some_and(|p| p.rest(idle_rest)) { self.present = None; }
    }

    /// Drops per-frame paint outputs, `PaintKeep` swap arenas, cached text/gradient quads,
    /// GPU node cache entries, and scratch buffers when a closed window releases its GPU
    /// (`RuntimeCore::release_hidden`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn release_hidden(&mut self) {
        self.keep.release_hidden();
        self.text_quads.clear();
        self.gradient_glyphs.clear();
        self.fast.release_hidden();
        self.inh_scratch = Vec::new();
        self.inh_cold = Vec::new();
        self.drawn = Vec::new();
        self.element_shaders = Vec::new();
        self.layer_masks = Vec::new();
        self.layer_motion_blurs = Vec::new();
        self.layer_scroll_fade_blurs = Vec::new(); self.backdrop_filters = Vec::new();
        self.open_sfb_exempt = Vec::new();
        self.row_dy = Vec::new();
        self.row_h = Vec::new();
        self.row_mask = Vec::new();
        self.drawn_scale = Vec::new();
        self.seen = BitVec::new();
        self.turn_scratch = Vec::new();
        self.unturned_drawn = Vec::new();
        self.self_origin_delta = Vec::new();
        self.offset_snap_now = Vec::new();
        self.row_lifts = Vec::new();
        self.layer_paint_order = Vec::new();
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
        self.lifted_anchors = Vec::new();
        self.order_first = Vec::new();
        self.order_next = Vec::new();
        self.order_ranks = Vec::new();
        self.order_lifted = Vec::new();
        self.order_lifted_pos = Vec::new();
        self.order_base_rank = Vec::new();
        self.order_above = Vec::new();
        self.dissolve_scratch = Vec::new();
        self.glyph_scratch = Vec::new();
        self.deco_scratch = Vec::new();
        self.piece_spans_scratch = Vec::new();
        self.pill_icons_scratch = Vec::new();
        self.pill_images_scratch = Vec::new();
        self.bare_scratch = Vec::new();
        self.bare_all_scratch = Vec::new();
        self.pages_scratch = Vec::new();
        self.quad_inst_scratch = Vec::new();
        self.extra_carets_scratch = Vec::new();
        self.layer_scratch = Vec::new();
        self.cache_live_scratch = BitVec::new();
        self.cache_check_scratch = BitVec::new();
        self.cache_paint_scratch = Vec::new();
        self.cache_inside_scratch = BitVec::new();
        self.icon_anim_clocks = Default::default();
        self.edge_top = Default::default();
        self.static_scales = Default::default();
        self.last_anchor_targets = Default::default();
        self.unresolved_anchor_warnings = Default::default();
        self.node_caches = Default::default();
        self.text_rows = Default::default();
        self.materials = Vec::new();
        self.web_images = Vec::new();
        self.native_views = Vec::new();
        self.ca_dot_candidates = Vec::new();
        self.host_dot_cycles = Vec::new();
        self.wayland_material_blurs = Vec::new();
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        {
            self.windows_material_draws = Vec::new();
        }
        self.material_fallbacks = Vec::new();
        self.paint_rank = None;
        self.icon_aprons = Vec::new();
        self.pixel_probes = Vec::new();
        self.sync_paint_gauge(0, 0);
    }

    #[cfg(test)]
    pub(in crate::runtime) fn reserve_element_shaders_for_test(&mut self, additional: usize) {
        self.element_shaders.reserve(additional);
    }

    #[cfg(test)]
    pub(in crate::runtime) fn shader_and_rank_capacities(&self) -> (usize, Option<usize>) {
        (self.element_shaders.capacity(), self.paint_rank.as_ref().map(Vec::capacity))
    }

    pub(in crate::runtime) fn srgb_blend(&self) -> bool {
        self.srgb_blend
    }

    #[inline]
    pub(in crate::runtime) fn set_srgb_blend(&mut self, enabled: bool) -> bool {
        let changed = self.srgb_blend != enabled;
        self.srgb_blend = enabled;
        changed
    }

    #[cfg(any(test, target_os = "macos"))]
    #[inline]
    pub(crate) fn native_materials(&self) -> bool {
        self.native_materials
    }

    /// Resolves `h.cold` to its `InhCold` entry, or `&InhCold::DEFAULT` when `0`.
    #[inline(always)]
    pub(in crate::runtime) fn inh_cold_of(&self, h: &Inh) -> &InhCold {
        match h.cold.checked_sub(1).and_then(|k| self.inh_cold.get(k as usize)) {
            Some(c) => c,
            None => &InhCold::DEFAULT,
        }
    }

    /// Stores `cold` in `self.inh_cold` (1-based), returning `0` when equal to `InhCold::DEFAULT`
    /// and reusing `parent_cold` when unchanged from the parent.
    #[inline]
    pub(in crate::runtime) fn store_inh_cold(&mut self, parent_cold: u32, cold: InhCold) -> u32 {
        if cold == InhCold::DEFAULT {
            return 0;
        }
        if parent_cold != 0 && self.inh_cold.get(parent_cold as usize - 1) == Some(&cold) {
            return parent_cold;
        }
        let idx = self.inh_cold.len() as u32 + 1;
        self.inh_cold.push(cold);
        idx
    }

    /// Debug builds: total `PaintKeep` self-check mismatches observed (both unshifted and
    /// scroll-shifted copies). Always `0` in release builds.
    #[inline]
    pub(crate) fn keep_check_mismatches(&self) -> usize {
        #[cfg(debug_assertions)]
        {
            self.keep.check_mismatches + self.keep.verify_mismatches
        }
        #[cfg(not(debug_assertions))]
        {
            0
        }
    }

    pub(in crate::runtime) fn reset_keep_frame_counts(&mut self) {
        self.keep.frame_hits = 0;
        self.keep.frame_misses = 0;
    }

    pub(in crate::runtime) fn keep_frame_counts(&self) -> (u32, u32) {
        (self.keep.frame_hits, self.keep.frame_misses)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn keep_last_kept(&self) -> usize {
        self.keep.last_kept
    }

    /// Debug builds: copy kept subtrees instead of repainting them for the self-check.
    /// No-op in release builds.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    pub(in crate::runtime) fn set_paint_keep_copies(&mut self, copies: bool) {
        #[cfg(debug_assertions)]
        {
            self.keep.force_copy = copies;
        }
    }

    /// Debug builds: opt into panicking on any `PaintKeep` self-check mismatch for this runtime.
    /// No-op in release builds.
    #[inline]
    pub(in crate::runtime) fn set_paint_keep_strict(&mut self, strict: bool) {
        #[cfg(debug_assertions)]
        {
            self.keep.strict_check = strict;
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = strict;
        }
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn keep_mut(&mut self) -> &mut super::keep::PaintKeep {
        &mut self.keep
    }

    #[cfg(any(test, target_os = "macos"))]
    #[inline]
    pub(crate) fn set_native_materials(&mut self, native: bool) {
        self.native_materials = native;
    }

    #[cfg(any(test, target_os = "macos"))]
    #[inline]
    pub(crate) fn set_native_dot_cycles(&mut self, native: bool) {
        self.native_dot_cycles = native;
    }

    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[inline]
    pub(crate) fn host_dot_cycles(&self) -> &[paint_keep::cycle::dot_cycle::HostDotCycleDraw] {
        &self.host_dot_cycles
    }

    #[inline]
    pub(in crate::runtime) fn clear_dot_cycles(&mut self) {
        self.ca_dot_candidates.clear();
        self.host_dot_cycles.clear();
        self.dot_cycle_ambient = None;
    }

    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    #[inline]
    pub(crate) fn set_windows_acrylic_materials(&mut self, on: bool) {
        self.windows_acrylic_materials = on;
    }

    #[inline]
    pub(crate) fn set_wayland_blur_materials(&mut self, on: bool) -> bool {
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
    pub(crate) fn tracks_native_materials(&self) -> bool {
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        if self.windows_acrylic_materials {
            return true;
        }
        self.native_materials || self.wayland_blur_materials
    }

    #[inline]
    pub(crate) fn videos_active(&self) -> bool {
        self.videos_active
    }

    #[cfg(test)]
    pub(crate) fn set_videos_active_for_test(&mut self, active: bool) {
        self.videos_active = active;
    }

    #[cfg(test)]
    pub(crate) fn set_animated_icons_for_test(&mut self, active: bool) {
        self.animated_icons = active;
    }

    #[inline]
    pub(crate) fn shader_clocks_active(&self) -> bool {
        self.shader_clocks_active
    }

    #[inline]
    pub(crate) fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] { &self.element_shaders }
    #[inline]
    pub(crate) fn layer_masks(&self) -> &[crate::render::LayerMaskDraw] { &self.layer_masks }
    pub(crate) fn layer_motion_blurs(&self) -> &[crate::render::LayerMotionBlurDraw] { &self.layer_motion_blurs }
    pub(crate) fn layer_scroll_fade_blurs(&self) -> &[crate::render::LayerScrollFadeBlurDraw] { &self.layer_scroll_fade_blurs }
    pub(crate) fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] { &self.backdrop_filters }

    /// Whether the last painted frame emitted any `El::effect` slot or non-zero `El::mark`.
    #[inline]
    pub(crate) fn has_compositor_markers(&self) -> bool {
        self.has_compositor_markers
    }

    #[inline]
    pub(crate) fn animated_icons(&self) -> bool {
        self.animated_icons
    }

    #[inline]
    pub(in crate::runtime) fn animated_icons_shown(&self) -> bool {
        self.animated_icons_shown
    }

    #[inline]
    pub(in crate::runtime) fn icon_anim_wake(&self) -> Option<f64> {
        self.icon_anim_wake
    }

    #[inline]
    pub(in crate::runtime) fn note_icon_anim_wake(&mut self, at: f64) {
        self.icon_anim_wake = Some(match self.icon_anim_wake {
            Some(prev) => prev.min(at),
            None => at,
        });
    }

    #[inline]
    pub(in crate::runtime) fn icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> crate::PlaybackClock {
        self.icon_anim_clocks.get(&(id, scope_id, icon_key)).copied().unwrap_or_default()
    }

    #[inline]
    pub(in crate::runtime) fn has_icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> bool {
        self.icon_anim_clocks.contains_key(&(id, scope_id, icon_key))
    }

    #[inline]
    pub(in crate::runtime) fn icon_playback_clock_mut(&mut self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> &mut crate::PlaybackClock {
        self.icon_anim_clocks.entry((id, scope_id, icon_key)).or_default()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn icon_anim_clock_count(&self) -> usize {
        self.icon_anim_clocks.len()
    }

    #[inline]
    pub(in crate::runtime) fn scale_settling(&self) -> bool {
        self.scale_frame.is_some() || self.pixel_snap.easing()
    }

    #[inline]
    pub(in crate::runtime) fn seen(&self) -> &BitVec {
        &self.seen
    }

    #[inline]
    pub(in crate::runtime) fn was_seen(&self, i: usize, default: bool) -> bool {
        self.seen.get(i).copied().unwrap_or(default)
    }

    #[inline]
    pub(in crate::runtime) fn prune_static_scales(&mut self, scene: &Scene) {
        if !self.static_scales.is_empty() {
            self.static_scales.retain(|id, _| scene.contains(*id));
        }
    }

    #[inline]
    pub(in crate::runtime) fn record_static_scale_target(&mut self, id: NodeId, target: f32) {
        self.static_scales.insert(id, ScaleSettle::Still(target));
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn tracks_static_scale(&self, id: NodeId) -> bool {
        self.static_scales.contains_key(&id)
    }

    #[inline]
    pub(in crate::runtime) fn prune_caches(
        &mut self,
        has_cache: bool,
        scene: &Scene,
        resident_caches: &mut std::collections::HashMap<u64, u64>,
    ) {
        if !has_cache {
            if !self.node_caches.is_empty() { self.node_caches.clear(); }
            if !resident_caches.is_empty() { resident_caches.clear(); }
        } else {
            if !self.node_caches.is_empty() {
                self.node_caches.retain(|id, _| scene.contains(*id));
            }
            if !resident_caches.is_empty() {
                resident_caches.retain(|id, _| scene.contains(NodeId(*id)));
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn begin_frame(&mut self) {
        self.keep.frame += 1;
        self.drawn_rect_wrote = false;
    }

    #[inline]
    pub(in crate::runtime) fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.keep.moved.extend(ids);
    }

    #[inline]
    pub(in crate::runtime) fn note_cycle_other_deadline(&mut self) {
        self.keep.cycles.other_deadline();
    }

    #[inline]
    pub(in crate::runtime) fn take_cycle_check_clock(&mut self) -> Option<f64> {
        self.keep.cycles.check_clock.take()
    }

    pub(in crate::runtime) fn take_cycle_check_t(&mut self) -> Option<f64> {
        self.keep.cycles.check_t.take()
    }

    #[inline]
    pub(in crate::runtime) fn clear_row_lifts(&mut self) {
        self.row_lifts.clear();
    }

    #[inline]
    pub(in crate::runtime) fn push_row_lift(&mut self, ri: usize, lift: f32) {
        self.row_lifts.push((ri, lift));
    }

    #[inline]
    pub(in crate::runtime) fn row_lifts(&self) -> &[(usize, f32)] {
        &self.row_lifts
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn dissolve_scratch(&self) -> &[bool] {
        &self.dissolve_scratch
    }

    #[inline]
    pub(in crate::runtime) fn clear_materials(&mut self) {
        self.materials.clear();
        self.material_fallbacks.clear();
        self.has_materials = false;
        self.wayland_material_blurs.clear();
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        self.windows_material_draws.clear();
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            test
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn has_materials(&self) -> bool {
        self.has_materials
    }

    #[inline]
    pub(crate) fn materials(&self) -> &[crate::system_material::MaterialDraw] {
        &self.materials
    }

    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    #[inline]
    pub(crate) fn windows_material_draws(&self) -> &[crate::system_material::MaterialDraw] {
        &self.windows_material_draws
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            test
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn wayland_material_blurs(&self) -> &[crate::system_material::WaylandMaterialBlur] {
        &self.wayland_material_blurs
    }

    #[inline]
    pub(in crate::runtime) fn max_native_materials(&self) -> usize {
        self.max_native_materials
    }

    #[inline]
    pub(in crate::runtime) fn set_max_native_materials(&mut self, max: usize) -> bool {
        let clamped = crate::system_material::clamp_max_native_materials(max);
        let changed = self.max_native_materials != clamped;
        if changed {
            self.max_native_materials = clamped;
            self.material_fallback_warned = false;
        }
        changed
    }

    #[inline]
    pub(in crate::runtime) fn material_fallback(&self, id: NodeId) -> bool {
        self.material_fallbacks.contains(&id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn material_fallback_warned(&self) -> bool {
        self.material_fallback_warned
    }

    #[inline]
    pub(crate) fn enable_paint_rank(&mut self) {
        self.paint_rank = Some(Vec::new());
    }

    #[inline]
    pub(in crate::runtime) fn paint_rank(&self, i: usize) -> u32 {
        self.paint_rank.as_ref().and_then(|r| r.get(i)).copied().unwrap_or(i as u32)
    }

    #[inline]
    pub(crate) fn icon_aprons(&self) -> &[[u32; 3]] {
        &self.icon_aprons
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn quads_copied(&self) -> u64 {
        self.quads_copied
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn text_quad_count(&self) -> usize {
        self.text_quads.len()
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
