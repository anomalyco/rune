//! Per-frame paint scratch buffers, drawn geometry, layer caches, text quad caches and paint
//! outputs owned by [`RuntimeCore`].
use super::*;

mod bitvec;
mod layer_order;
mod scratch;

pub(in crate::runtime) use bitvec::BitVec;
pub(in crate::runtime) use scratch::PooledRanges;
#[cfg(test)]
pub(in crate::runtime) use scratch::clear_range_pool_for_test;

/// Retained paint-pass scratch, reuse record, drawn geometry, layer caches and per-frame paint
/// outputs. Ordered hot-first under `#[repr(C)]` so per-node vectors (`inh_scratch`, `drawn`,
/// `row_dy`, `row_h`, `row_mask`, `drawn_scale`, `seen`) and `pixel_snap` sit together and first
/// ahead of the larger reuse record and cold cache tables.
#[repr(C)]
pub(crate) struct PaintState {
    pub(in crate::runtime) inh_scratch: Vec<Inh>,
    /// Distinct per-frame `(clip, paint_clip)` pairs indexed by `Inh::clip_id` (1-based; 0 = `NO_CLIP`).
    pub(in crate::runtime) inh_clips: Vec<([f32; 4], [f32; 4])>,
    /// Cold inherited paint fields indexed by `Inh::cold` (1-based; 0 = `InhCold::DEFAULT`).
    pub(in crate::runtime) inh_cold: Vec<InhCold>,
    /// Per-frame 1-slot cache `(parent_cold, cleared_cold)` for leaf children clearing `snap_parent`.
    pub(in crate::runtime::paint) cleared_snap_parent_cold: Option<(u32, u32)>,
    /// Non-default inherited modifier tuples indexed by `Inh::mod_id` (1-based; 0 = `InhMod::DEFAULT`).
    pub(in crate::runtime) inh_mods: Vec<inh::InhMod>,
    /// Start index of per-node unshared animation-only modifier slots allocated after `build()`.
    pub(in crate::runtime::paint) inh_mods_anim_base: Option<usize>,
    /// Drawn rect per node (points, root space), for tools and hit tests.
    pub(crate) drawn: Vec<[f32; 4]>,
    /// Gamma-space (sRGB) blending for translucent fills, shadows and blurs (on by default).
    pub(in crate::runtime) srgb_blend: bool,
    pub(in crate::runtime) wide_color_depth: crate::WideColorDepth,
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
    /// Suppresses `BlendMode::DstOut` hole punches for `NativeViewPlacement::Under` draws while
    /// still recording them in `native_views` (CPU-boot / pre-alpha-rebind frames on Windows,
    /// and isolated drag-preview passes). Defaults to `false`.
    pub(super) suppress_under_punch: bool,
    /// A drawn video is playing or seeking: keep drawing frames.
    pub(super) videos_active: bool,
    /// Wall milliseconds spent opening or decoding virtual-clock media during the current frame.
    pub(in crate::runtime) video_decode_ms: f64,
    /// A visible `El::shader` opted into the runtime clock: keep drawing frames.
    pub(super) shader_clocks_active: bool,
    /// Custom `El::shader` passes emitted for this frame's `instances`.
    pub(super) element_shaders: Vec<crate::render::ElementShaderDraw>,
    /// Linear-gradient alpha masks emitted for this frame's `instances`.
    pub(super) layer_masks: Vec<crate::render::LayerMaskDraw>,
    /// Shutter motion-blur draws emitted for this frame's `instances`.
    pub(super) layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    pub(super) layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>, pub(super) layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>, pub(super) backdrop_filters: Vec<crate::render::BackdropFilterDraw>, pub(super) presence_blur_cohort: Vec<crate::render::BlurCohortSlot>, pub(super) effect_backdrops: Vec<crate::render::EffectBackdropDraw>,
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
    /// Lazy per-node causal pinned-growth prefix phase (pt), post-row phase, and exact `f64` row dy.
    pub(in crate::runtime) row_phase_pt: Vec<f64>,
    pub(in crate::runtime) row_after_phase_pt: Vec<f64>,
    pub(in crate::runtime) row_dy_exact: Vec<f64>,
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
    /// Per-node `(off_d_origin, off_travel)` (device px) while an ancestor's `prop::OFFSET`
    /// is animating. Empty unless an offset spring is active this frame.
    pub(in crate::runtime) offset_snap_now: Vec<Option<([f32; 2], [f32; 2])>>,
    /// Growth rows whose contents draw lifted this frame (`GrowTrack::hide_above`): index, points.
    pub(super) row_lifts: Vec<(usize, f32)>,
    /// Only nonempty when retained exit nodes or matched flights make storage order differ
    /// from paint order.
    pub(super) layer_paint_order: Vec<u32>,
    /// Bumped whenever `layer_paint_order` is recomputed or cleared, for `apply`'s skip guard.
    pub(super) layer_order_gen: u64,
    /// Monotonic counter bumped whenever `drawn` or `drawn_scale` changes in `build()` or any
    /// in-place paint fast path (starts at 1 so 0 stays an uninitialized sentinel).
    pub(super) drawn_gen: u64,
    /// Sorted indices of anchored overlays lifted in `update_layer_paint_order` so they paint
    /// after (and above) a `.raise()` or flying subtree containing their anchor.
    pub(super) lifted_anchors: Vec<u32>,
    pub(super) order_first: Vec<u32>,
    pub(super) order_next: Vec<u32>,
    pub(super) order_ranks: Vec<((i32, u16), u32)>,
    pub(super) order_lifted: Vec<u32>,
    pub(super) order_lifted_pos: Vec<u32>,
    pub(super) order_base_rank: Vec<u32>,
    pub(super) order_above: Vec<u32>,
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
    /// `Instance` indices of selection/mark highlight rects emitted in the current paint pass.
    pub(in crate::runtime) selection_rect_indices: Vec<usize>,
    pub(super) layer_scratch: Vec<(usize, usize, usize)>,
    pub(in crate::runtime) cache_live_scratch: BitVec,
    pub(super) cache_check_scratch: BitVec,
    pub(super) cache_paint_scratch: Vec<u64>,
    pub(super) cache_inside_scratch: BitVec,
    pub(in crate::runtime) node_caches: HashMap<NodeId, NodeCache>,
    /// The device rows of each field with waiting paragraphs its last paint showed (`text_fill`).
    pub(in crate::runtime) text_rows: HashMap<NodeId, (f32, f32)>,
    /// Round-robin cursor rotated across waiting `text_fill` candidates when a budgeted pass
    /// saturates, so an early or continuously-edited field cannot starve later visible fields.
    pub(in crate::runtime) text_fill_cursor: usize,
    /// Each still text piece's quads as it last drew them (`paint_content`), replaced in place
    /// when a node's layout changes and bounded in entries and bytes.
    pub(in crate::runtime) text_quads: quads::TextQuads,
    /// Persistent grayscale text-quad cache reserved for isolated `paint_*_at_scale` passes so
    /// repeated scaled repaints hit warm glyph quads without polluting live `text_quads`.
    pub(in crate::runtime) isolated_text_quads: quads::TextQuads,
    /// Pooled per-node scratch reused across isolated `paint_*_at_scale` and
    /// `prepare_subtree_capture` walks (`SavedNodeScratch`), released on idle `rest()`.
    pub(in crate::runtime::paint) isolated_node_scratch: Vec<(usize, Inh, [f32; 4])>,
    /// Swap buffer for `inh_scratch` across isolated `paint_*_at_scale` window walks, avoiding
    /// per-node scatter/gather while keeping live `inh_scratch` intact.
    pub(in crate::runtime::paint) isolated_inh_scratch: Vec<Inh>,
    /// Pooled open-layer stack reused across isolated paint walks, released on idle `rest()`.
    pub(in crate::runtime::paint) isolated_layers_scratch: Vec<(usize, usize, usize)>,
    /// Previous isolated scaled paint's emitted `Instance` count for single-allocation reserve.
    pub(in crate::runtime::paint) isolated_instance_cap: usize,
    /// Cached `(build_gen, nodes_gen, node_len, max_backdrop_blur_pt)` for O(1) repeated
    /// `backdrop_blur_crop_pad` checks in `paint_rect_at_scale`.
    pub(in crate::runtime::paint) isolated_backdrop_blur: Option<(u64, u64, usize, f32)>,
    /// Cached `TextSystem::atlas.page_gens()` snapshot keyed by
    /// `(clock, resets, page_count, page0_epoch)` so warm `TextQuads` probes borrow
    /// `&[u64; MAX_OVERFLOW_PAGES]` without per-piece array copies or cross-atlas aliasing.
    pub(in crate::runtime::paint) cached_page_gens_stamp: (u64, u64, usize, u64),
    pub(in crate::runtime::paint) cached_page_gens: [u64; crate::text::MAX_OVERFLOW_PAGES],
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
    pub(super) dot_cycle_ambient: Option<f64>,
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
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(in crate::runtime) pixel_probes: Vec<Option<crate::runtime::paint_probe::PixelProbe>>,
    /// Retained state for in-place `El::shape_with_rev` splicing and quiet idle-paint skipping.
    pub(in crate::runtime) fast: super::content::shape_patch::PaintFastState,
    pub(in crate::runtime) paint_gauge: procwatch::Lease,
    pub(in crate::runtime) interaction_gauge: procwatch::Lease,
    /// Strictly lazy per-window independent presentation bridge (`None` when unused: 0 allocs/threads).
    pub(crate) present: Option<Box<crate::present::PresentBridge>>,
    /// Armed viewport and latest presenter frame recorded when a deferred web touch-scroll lift
    /// starts coasting while a final pan delta is still staged in [`Self::present`].
    pub(in crate::runtime::paint) deferred_touch_coast_pan:
        Option<(rune_motion::NodeId, Option<crate::present::FrameId>)>,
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
            inh_clips: Vec::new(),
            inh_cold: Vec::new(),
            cleared_snap_parent_cold: None,
            inh_mods: Vec::new(),
            inh_mods_anim_base: None,
            drawn: Vec::new(),
            srgb_blend: true, wide_color_depth: crate::WideColorDepth::Float16,
            native_materials: false,
            native_dot_cycles: false,
            wayland_blur_materials: false,
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            windows_acrylic_materials: false,
            suppress_under_punch: false,
            videos_active: false,
            video_decode_ms: 0.0,
            shader_clocks_active: false,
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(), layer_drop_shadows: Vec::new(), backdrop_filters: Vec::new(), presence_blur_cohort: Vec::new(), effect_backdrops: Vec::new(),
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
            row_phase_pt: Vec::new(),
            row_after_phase_pt: Vec::new(),
            row_dy_exact: Vec::new(),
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
            node_caches: HashMap::default(),
            text_rows: HashMap::default(),
            text_fill_cursor: 0,
            text_quads: quads::TextQuads::new(),
            isolated_text_quads: quads::TextQuads::new(),
            isolated_node_scratch: Vec::new(),
            isolated_inh_scratch: Vec::new(),
            isolated_layers_scratch: Vec::new(),
            isolated_instance_cap: 0,
            isolated_backdrop_blur: None,
            cached_page_gens_stamp: (u64::MAX, u64::MAX, usize::MAX, u64::MAX),
            cached_page_gens: [0; crate::text::MAX_OVERFLOW_PAGES],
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
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
            pixel_probes: Vec::new(),
            fast: super::content::shape_patch::PaintFastState::default(),
            paint_gauge: procwatch::Lease::empty(&PAINT_GAUGE),
            interaction_gauge: procwatch::Lease::empty(&INTERACTION_GAUGE),
            present: None,
            deferred_touch_coast_pan: None,
            #[cfg(test)]
            quads_copied: 0,
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: [usize; 5],
        live_marks: usize,
        live_sticky_frames: usize,
        idle_rest: bool,
        tree: &types::TreeState,
    ) {
        paint_keep::rest_paint_state(
            self,
            live_nodes,
            live_inst,
            live_hits,
            live_marks,
            live_sticky_frames,
            idle_rest,
            tree,
        );
        if self.present.as_mut().is_some_and(|p| p.rest(idle_rest)) { self.present = None; }
        if idle_rest {
            self.clear_isolated_caches();
            scratch::clear_range_pool();
        } else {
            self.isolated_text_quads.trim_unused(
                |id| tree.node_index.contains_key(&id),
                |id| tree.node_index.get(&id).is_some_and(|&i| self.seen.get(i).copied().unwrap_or(false)),
            );
            if self.isolated_node_scratch.capacity() > 64 {
                self.isolated_node_scratch = Vec::new();
            }
            if self.isolated_inh_scratch.capacity() > 64 {
                self.isolated_inh_scratch = Vec::new();
            }
            if self.isolated_layers_scratch.capacity() > 16 {
                self.isolated_layers_scratch = Vec::new();
            }
        }
    }

    /// Releases persistent isolated-paint quad cache and pooled scratch buffers (on idle rest or
    /// hidden-window cleanup).
    #[inline]
    pub(in crate::runtime) fn clear_isolated_caches(&mut self) {
        self.isolated_text_quads.clear();
        self.isolated_node_scratch = Vec::new();
        self.isolated_inh_scratch = Vec::new();
        self.isolated_layers_scratch = Vec::new();
        self.isolated_instance_cap = 0;
        self.isolated_backdrop_blur = None;
    }

    #[inline]
    pub(in crate::runtime) fn drawn_gen(&self) -> u64 {
        self.drawn_gen
    }

    #[inline]
    pub(in crate::runtime) fn bump_drawn_gen(&mut self) {
        self.drawn_gen = self.drawn_gen.wrapping_add(1);
        if self.drawn_gen == 0 {
            self.drawn_gen = 1;
        }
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

    pub(in crate::runtime) fn reset_keep_frame_counts(&mut self) { self.keep.frame_hits = 0; self.keep.frame_misses = 0; }
    pub(in crate::runtime) fn keep_frame_counts(&self) -> (u32, u32) { (self.keep.frame_hits, self.keep.frame_misses) }
    #[cfg(test)]
    pub(in crate::runtime) fn keep_last_kept(&self) -> usize { self.keep.last_kept }
    /// Debug builds: copy kept subtrees instead of repainting them for the self-check. No-op in release.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    pub(in crate::runtime) fn set_paint_keep_copies(&mut self, copies: bool) {
        #[cfg(debug_assertions)] { self.keep.force_copy = copies; }
    }
    /// Debug builds: opt into panicking on any `PaintKeep` self-check mismatch. No-op in release.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    pub(in crate::runtime) fn set_paint_keep_strict(&mut self, strict: bool) {
        #[cfg(debug_assertions)] { self.keep.strict_check = strict; }
    }
    #[cfg(test)] #[inline]
    pub(in crate::runtime) fn keep_mut(&mut self) -> &mut super::keep::PaintKeep { &mut self.keep }
    #[cfg(any(test, target_os = "macos"))] #[inline]
    pub(crate) fn set_native_materials(&mut self, native: bool) { self.native_materials = native; }
    #[cfg(any(test, target_os = "macos"))] #[inline]
    pub(crate) fn set_native_dot_cycles(&mut self, native: bool) { self.native_dot_cycles = native; }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))] #[inline]
    pub(crate) fn host_dot_cycles(&self) -> &[paint_keep::cycle::dot_cycle::HostDotCycleDraw] { &self.host_dot_cycles }

    #[inline]
    pub(in crate::runtime) fn truncate_selection_rects(&mut self, inst_len: usize) {
        while self.selection_rect_indices.last().is_some_and(|&idx| idx >= inst_len) {
            self.selection_rect_indices.pop();
        }
    }

    #[inline]
    pub(in crate::runtime) fn shift_selection_rect_indices_from(&mut self, at: usize, delta: usize) {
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
    pub(in crate::runtime) fn shift_selection_rect_indices_signed(&mut self, at: usize, delta: isize) {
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
    pub(in crate::runtime) fn clear_dot_cycles(&mut self) {
        self.ca_dot_candidates.clear();
        self.host_dot_cycles.clear();
        self.dot_cycle_ambient = None;
    }

    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))] #[inline]
    pub(crate) fn set_windows_acrylic_materials(&mut self, on: bool) { self.windows_acrylic_materials = on; }
    #[inline] pub(crate) fn suppress_under_punch(&self) -> bool { self.suppress_under_punch }
    #[cfg(any(test, target_os = "windows"))] #[inline]
    pub(crate) fn set_suppress_under_punch(&mut self, suppress: bool) { self.suppress_under_punch = suppress; }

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

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn video_decode_ms(&self) -> f64 {
        self.video_decode_ms
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn take_video_decode_ms(&mut self) -> f64 {
        std::mem::take(&mut self.video_decode_ms)
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn add_video_decode_ms(&mut self, ms: f64) {
        if ms.is_finite() && ms > 0.0 {
            self.video_decode_ms += ms;
        }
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
    #[inline]
    pub(crate) fn layer_drop_shadows(&self) -> &[crate::render::LayerDropShadowDraw] { &self.layer_drop_shadows }
    pub(crate) fn backdrop_filters(&self) -> &[crate::render::BackdropFilterDraw] { &self.backdrop_filters }
    pub(crate) fn effect_backdrops(&self) -> &[crate::render::EffectBackdropDraw] { &self.effect_backdrops }
    #[inline]
    pub(crate) fn presence_blur_cohort(&self) -> &[crate::render::BlurCohortSlot] { &self.presence_blur_cohort }

    /// Whether the last painted frame emitted any `El::effect` slot or non-zero `El::mark`.
    #[inline]
    pub(crate) fn has_compositor_markers(&self) -> bool {
        self.has_compositor_markers
    }

}

impl PaintState {
    /// Resolves `h.cold` to its `InhCold` entry, or `&InhCold::DEFAULT` when `0`.
    #[inline(always)]
    pub(in crate::runtime) fn inh_cold_of(&self, h: &Inh) -> &InhCold {
        match h.cold.checked_sub(1).and_then(|k| self.inh_cold.get(k as usize)) {
            Some(c) => c,
            None => &InhCold::DEFAULT,
        }
    }

    /// Resolves `h.clip_id` to `(clip, paint_clip)` against `self.inh_clips` / `self.inh_cold`.
    #[inline(always)]
    pub(in crate::runtime) fn inh_clips_of(&self, h: &Inh) -> ([f32; 4], [f32; 4]) {
        inh::resolve_inh_clips(h, &self.inh_clips, &self.inh_cold)
    }

    /// Resolves `h.clip_id` to its logical `clip` rect.
    #[inline(always)]
    pub(in crate::runtime) fn inh_clip_of(&self, h: &Inh) -> [f32; 4] {
        self.inh_clips_of(h).0
    }

    /// Resolves `h.clip_id` to its `paint_clip` rect.
    #[inline(always)]
    pub(in crate::runtime) fn inh_paint_clip_of(&self, h: &Inh) -> [f32; 4] {
        self.inh_clips_of(h).1
    }

    /// Interns `(clip, paint_clip)` into `self.inh_clips`, spilling into `cold.clip_spill` on
    /// overflow (`>= 65,535` distinct clip pairs).
    #[inline]
    pub(in crate::runtime) fn store_inh_clips(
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
    pub(in crate::runtime) fn set_inh_clips(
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
    pub(in crate::runtime) fn inh_mod_of(&self, h: &Inh) -> &inh::InhMod { inh::resolve_inh_mod(h, &self.inh_mods) }
    #[inline]
    pub(in crate::runtime) fn store_inh_mod(&mut self, parent_mod_id: u32, m: inh::InhMod) -> u32 {
        inh::store_inh_mod_in(&mut self.inh_mods, parent_mod_id, m)
    }
    #[inline]
    pub(in crate::runtime) fn update_inh_mod(&mut self, inh: &mut Inh, f: impl FnOnce(&mut inh::InhMod)) {
        let mut m = *self.inh_mod_of(inh);
        f(&mut m);
        inh.mod_id = self.store_inh_mod(inh.mod_id, m);
    }
    #[inline]
    pub(in crate::runtime) fn update_inh_mod_at(&mut self, idx: usize, f: impl FnOnce(&mut inh::InhMod)) {
        let cur = self.inh_scratch[idx].mod_id;
        let mut m = *self.inh_mod_of(&self.inh_scratch[idx]);
        f(&mut m);
        self.inh_scratch[idx].mod_id = self.store_inh_mod(cur, m);
    }
    /// Mutates `inh_scratch[idx]`'s modifier during post-build animation-only ticks using one
    /// dedicated unshared slot per animated node so continuous ticks stay O(active nodes) bounded.
    #[inline]
    pub(in crate::runtime) fn update_inh_mod_at_anim(&mut self, idx: usize, f: impl FnOnce(&mut inh::InhMod)) {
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
    pub(in crate::runtime) fn store_inh_cold(&mut self, parent_cold: u32, cold: InhCold) -> u32 {
        if cold == InhCold::DEFAULT { return 0; }
        if parent_cold != 0 && self.inh_cold.get(parent_cold as usize - 1) == Some(&cold) { return parent_cold; }
        let start = self.inh_cold.len().saturating_sub(8);
        if let Some(off) = self.inh_cold[start..].iter().rposition(|c| *c == cold) {
            return (start + off) as u32 + 1;
        }
        let idx = self.inh_cold.len() as u32 + 1;
        self.inh_cold.push(cold);
        idx
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
