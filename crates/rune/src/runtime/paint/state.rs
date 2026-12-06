//! Per-frame paint scratch buffers, drawn geometry, layer caches, text quad caches and paint
//! outputs owned by [`RuntimeCore`].
use super::*;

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
    pub(super) icon_anim_clocks: HashMap<(NodeId, u64, usize), crate::PlaybackClock>,
    /// Frame requested by scale settling or pixel snapping in the last paint.
    pub(super) scale_frame: Option<AnotherFrame>,
    /// Per node index this frame: presented row top dy, row height override, and bottom feather mask.
    pub(in crate::runtime) row_dy: Vec<f32>,
    pub(in crate::runtime) row_h: Vec<f32>,
    pub(in crate::runtime) row_mask: Vec<f32>,
    /// Highest opaque bottom-edge position `h - mask` presented on each growing row, so
    /// `withheld` and `rewrap` never pull the bottom feather upward over already-revealed ink.
    pub(in crate::runtime) edge_top: HashMap<NodeId, f32>,
    /// The scale each node's text drew at (its own and its ancestors'), for text hit tests.
    pub(crate) drawn_scale: Vec<f32>,
    /// Per node: it drew inside its clip and the window in the last build.
    pub(super) seen: Vec<bool>,
    /// Drawn videos' state generations; a change re-runs the view.
    pub(super) video_signature: u64,
    pub(super) pixel_snap: pixel_snap::Glides,
    /// Last scale observation per node that has a scale or had one. See [`ScaleMotion`].
    pub(super) static_scales: HashMap<NodeId, ScaleSettle>,
    /// What the last paint painted, for subtrees that would paint it again (`paint_keep`).
    pub(super) keep: paint_keep::PaintKeep,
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
    pub(super) pill_icons_scratch: Vec<crate::text::PillIcon>,
    pub(super) pill_images_scratch: Vec<(crate::pixels::Pixels, f32, [f32; 2])>,
    pub(super) bare_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    pub(super) bare_all_scratch: Vec<(usize, [f32; 2], [f32; 2])>,
    pub(super) pages_scratch: Vec<(u16, u32)>,
    pub(super) quad_inst_scratch: Vec<Instance>,
    pub(super) extra_carets_scratch: Vec<[f32; 4]>,
    pub(super) layer_scratch: Vec<(usize, usize, usize)>,
    pub(in crate::runtime) cache_live_scratch: Vec<bool>,
    pub(super) cache_check_scratch: Vec<bool>,
    pub(super) cache_paint_scratch: Vec<u64>,
    pub(super) cache_inside_scratch: Vec<bool>,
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
        Self {
            inh_scratch: Vec::new(),
            inh_cold: Vec::new(),
            drawn: Vec::new(),
            srgb_blend: true,
            native_materials: false,
            wayland_blur_materials: false,
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            windows_acrylic_materials: false,
            videos_active: false,
            shader_clocks_active: false,
            element_shaders: Vec::new(),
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
            seen: Vec::new(),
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
            pill_icons_scratch: Vec::new(),
            pill_images_scratch: Vec::new(),
            bare_scratch: Vec::new(),
            bare_all_scratch: Vec::new(),
            pages_scratch: Vec::new(),
            quad_inst_scratch: Vec::new(),
            extra_carets_scratch: Vec::new(),
            layer_scratch: Vec::new(),
            cache_live_scratch: Vec::new(),
            cache_check_scratch: Vec::new(),
            cache_paint_scratch: Vec::new(),
            cache_inside_scratch: Vec::new(),
            node_caches: HashMap::default(),
            text_rows: HashMap::default(),
            text_quads: quads::TextQuads::new(),
            gradient_glyphs: super::content::GradientGlyphCache::new(),
            materials: Vec::new(),
            web_images: Vec::new(),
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
            #[cfg(test)]
            quads_copied: 0,
        }
    }

    #[inline]
    pub(in crate::runtime) fn rest(&mut self, live_nodes: usize, live_inst: usize, tree: &types::TreeState) {
        use crate::runtime::rest::{shrink_clear, shrink_map, shrink_set, shrink_vec};
        let nf = (live_nodes.saturating_mul(2)).max(64);
        shrink_vec(&mut self.inh_scratch, nf);
        shrink_vec(&mut self.inh_cold, 32);
        shrink_vec(&mut self.drawn, nf);
        shrink_vec(&mut self.element_shaders, 16);
        shrink_vec(&mut self.row_dy, nf);
        shrink_vec(&mut self.row_h, nf);
        shrink_vec(&mut self.row_mask, nf);
        self.edge_top.retain(|id, _| tree.node_index.contains_key(id));
        shrink_map(&mut self.edge_top, 32);
        shrink_vec(&mut self.drawn_scale, nf);
        shrink_vec(&mut self.seen, nf);
        shrink_vec(&mut self.turn_scratch, 16);
        shrink_vec(&mut self.unturned_drawn, 16);
        shrink_vec(&mut self.self_origin_delta, 16);
        shrink_vec(&mut self.offset_snap_now, 16);
        shrink_vec(&mut self.row_lifts, 16);
        shrink_vec(&mut self.layer_paint_order, 32);
        shrink_vec(&mut self.lifted_anchors, 16);
        shrink_vec(&mut self.dissolve_scratch, 32);
        shrink_clear(&mut self.glyph_scratch, 64);
        shrink_clear(&mut self.deco_scratch, 32);
        shrink_clear(&mut self.pill_icons_scratch, 16);
        shrink_clear(&mut self.pill_images_scratch, 16);
        shrink_clear(&mut self.bare_scratch, 16);
        shrink_clear(&mut self.bare_all_scratch, 16);
        shrink_clear(&mut self.pages_scratch, 16);
        shrink_clear(&mut self.quad_inst_scratch, 64);
        shrink_clear(&mut self.extra_carets_scratch, 8);
        for v in [&mut self.order_first, &mut self.order_next, &mut self.order_base_rank] { shrink_clear(v, 32); }
        for v in [&mut self.order_lifted, &mut self.order_above] { shrink_clear(v, 16); }
        shrink_clear(&mut self.order_ranks, 32);
        shrink_clear(&mut self.order_lifted_pos, 32);
        shrink_vec(&mut self.layer_scratch, 32);
        shrink_vec(&mut self.cache_live_scratch, 32);
        shrink_vec(&mut self.cache_check_scratch, 32);
        shrink_vec(&mut self.cache_paint_scratch, 32);
        shrink_vec(&mut self.cache_inside_scratch, 32);
        shrink_vec(&mut self.materials, 16);
        shrink_vec(&mut self.web_images, 16);
        shrink_vec(&mut self.wayland_material_blurs, 16);
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        shrink_vec(&mut self.windows_material_draws, 16);
        shrink_vec(&mut self.material_fallbacks, 16);
        if let Some(rank) = self.paint_rank.as_mut() {
            shrink_vec(rank, nf);
        }
        shrink_vec(&mut self.icon_aprons, 16);
        shrink_map(&mut self.node_caches, 16);
        shrink_map(&mut self.text_rows, 16);
        shrink_map(&mut self.static_scales, 16);
        shrink_map(&mut self.icon_anim_clocks, 16);
        shrink_map(&mut self.last_anchor_targets, 16);
        self.unresolved_anchor_warnings.retain(|(path, _)| {
            tree.path_ids.get(path).is_some_and(|id| tree.node_index.contains_key(id))
        });
        while self.unresolved_anchor_warnings.len() > MAX_UNRESOLVED_ANCHOR_WARNINGS {
            let Some(victim) = self.unresolved_anchor_warnings.iter().next().cloned() else { break };
            self.unresolved_anchor_warnings.remove(&victim);
        }
        shrink_set(&mut self.unresolved_anchor_warnings, 16);
        self.pixel_snap.rest(&tree.node_index);
        self.text_quads.rest(|id| tree.node_index.contains_key(&id));
        self.gradient_glyphs.rest();
        self.keep.rest(live_nodes, live_inst);
    }

    pub(in crate::runtime) fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool {
        if self.unresolved_anchor_warnings.iter().any(|(p, k)| p == path && k == key) {
            return false;
        }
        if self.unresolved_anchor_warnings.len() >= MAX_UNRESOLVED_ANCHOR_WARNINGS {
            return false;
        }
        self.unresolved_anchor_warnings.insert((path.to_owned(), key.to_owned()))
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
    pub(in crate::runtime) fn videos_active(&self) -> bool {
        self.videos_active
    }

    #[inline]
    pub(in crate::runtime) fn shader_clocks_active(&self) -> bool {
        self.shader_clocks_active
    }

    #[inline]
    pub(crate) fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] {
        &self.element_shaders
    }

    /// Whether the last painted frame emitted any `El::effect` slot or non-zero `El::mark`.
    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn has_compositor_markers(&self) -> bool {
        self.has_compositor_markers
    }

    #[inline]
    pub(in crate::runtime) fn animated_icons(&self) -> bool {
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
    pub(in crate::runtime) fn icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_ptr: usize) -> crate::PlaybackClock {
        self.icon_anim_clocks.get(&(id, scope_id, icon_ptr)).copied().unwrap_or_default()
    }

    #[inline]
    pub(in crate::runtime) fn has_icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_ptr: usize) -> bool {
        self.icon_anim_clocks.contains_key(&(id, scope_id, icon_ptr))
    }

    #[inline]
    pub(in crate::runtime) fn icon_playback_clock_mut(&mut self, id: NodeId, scope_id: u64, icon_ptr: usize) -> &mut crate::PlaybackClock {
        self.icon_anim_clocks.entry((id, scope_id, icon_ptr)).or_default()
    }

    #[inline]
    pub(in crate::runtime) fn scale_settling(&self) -> bool {
        self.scale_frame.is_some() || self.pixel_snap.easing()
    }

    #[inline]
    pub(in crate::runtime) fn seen(&self) -> &[bool] {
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

    #[inline]
    pub(in crate::runtime) fn layer_paint_order(&self) -> &[usize] {
        &self.layer_paint_order
    }

    #[inline]
    pub(in crate::runtime) fn clear_layer_paint_order(&mut self) {
        self.layer_paint_order.clear();
        self.lifted_anchors.clear();
    }

    #[inline]
    pub(in crate::runtime) fn is_lifted_anchor(&self, i: usize) -> bool {
        self.lifted_anchors.binary_search(&i).is_ok()
    }

    #[inline]
    pub(in crate::runtime) fn has_lifted_anchors(&self) -> bool {
        !self.lifted_anchors.is_empty()
    }

    /// Subtree (preorder) paint order, then each flying, raised, or lifted-anchor element's
    /// subtree on top. A sticky element paints after its normal siblings (and before overlay
    /// siblings), so it covers the rows it's stuck over.
    pub(in crate::runtime) fn update_layer_paint_order(
        &mut self,
        tree: &types::TreeState,
        key_index: Option<&super::key_index::KeyIndex>,
        flying: &[(NodeId, MRect)],
        is_launched: impl Fn(NodeId) -> bool,
        sticky_of: impl Fn(usize) -> bool,
        exiting: impl Fn(usize) -> bool,
    ) {
        let n = tree.nodes.len();
        self.order_first.clear();
        self.order_first.resize(n + 1, n);
        self.order_next.clear();
        self.order_next.resize(n, n);
        // Siblings paint by `El::paint_order`, then (with sticky elements about) sticky ones over
        // the rows they're stuck over and anchored overlays and modals over both.
        let rank = |i: usize| {
            let nd = &tree.nodes[i];
            let place = if !tree.has_sticky { 0 }
                else if nd.above.is_some() || nd.handlers.modal.is_some() { 2 }
                else if sticky_of(i) { 1 }
                else { 0 };
            (i32::from(nd.vis.paint_order), place)
        };
        let prepend = |first: &mut [usize], next: &mut [usize], i: usize| {
            let parent = tree.nodes[i].parent.map_or(0, |p| p + 1);
            next[i] = first[parent]; first[parent] = i;
        };
        let mut used_ranked = false;
        if tree.has_sticky || tree.has_paint_order {
            self.order_ranks.clear();
            for i in (0..n).rev() { let r = rank(i); if r != (0, 0) { self.order_ranks.push((r, i)); } }
            if !self.order_ranks.is_empty() {
                used_ranked = true;
                // Reuse `order_lifted` (cleared immediately below) for descending non-default indices.
                self.order_lifted.clear();
                self.order_lifted.extend(self.order_ranks.iter().map(|&(_, i)| i));
                self.order_ranks.sort_unstable();
                let split = self.order_ranks.partition_point(|&(r, _)| r < (0, 0));
                for &(_, i) in self.order_ranks[split..].iter().rev() { prepend(&mut self.order_first, &mut self.order_next, i); }
                let mut skip = 0usize;
                for i in (0..n).rev() {
                    if self.order_lifted.get(skip) == Some(&i) { skip += 1; } else { prepend(&mut self.order_first, &mut self.order_next, i); }
                }
                debug_assert_eq!(skip, self.order_lifted.len());
                for &(_, i) in self.order_ranks[..split].iter().rev() { prepend(&mut self.order_first, &mut self.order_next, i); }
            }
        }
        if !used_ranked {
            for i in (0..n).rev() { prepend(&mut self.order_first, &mut self.order_next, i); }
        }
        self.order_lifted.clear();
        self.order_lifted.extend(flying.iter()
            .filter_map(|(id, _)| tree.node_index.get(id).copied())
            .filter(|&i| !tree.nodes[i].vis.flight_in_place || is_launched(tree.nodes[i].id)));
        if tree.has_raise { self.order_lifted.extend((0..n).filter(|&i| tree.nodes[i].vis_flags.raise())); }
        self.order_lifted.sort_unstable();
        self.order_lifted.dedup();
        self.lifted_anchors.clear();
        self.order_lifted_pos.clear();
        if !self.order_lifted.is_empty() || tree.has_above { self.order_lifted_pos.resize(n, 0); }
        let mut next_pass = 1u32;
        for &r in &self.order_lifted {
            self.order_lifted_pos[r] = next_pass;
            next_pass += 1;
        }
        if tree.has_above {
            // An anchored overlay whose anchor paints after it (either mounted later in tree order,
            // such as a select portal built before its dialog, or inside a `.raise()`/flying
            // subtree) must paint after its anchor so `drawn[anchor]` is populated and the overlay
            // draws and hit-tests above it.
            self.order_base_rank.clear();
            self.order_base_rank.resize(n, 0);
            let mut rank_pos = 0usize;
            let mut cur = self.order_first[0];
            while cur < n {
                self.order_base_rank[cur] = rank_pos;
                rank_pos += 1;
                if self.order_first[cur + 1] < n { cur = self.order_first[cur + 1]; continue; }
                loop {
                    if self.order_next[cur] < n { cur = self.order_next[cur]; break; }
                    match tree.nodes[cur].parent { Some(parent) => cur = parent, None => { cur = n; break; } }
                }
            }
            self.order_above.clear();
            self.order_above.extend((0..n).filter(|&i| tree.nodes[i].above.is_some()));
            let pass_of = |mut k: usize, pos: &[u32]| -> u32 {
                loop {
                    if pos[k] != 0 { return pos[k]; }
                    let Some(p) = tree.nodes[k].parent else { return 0 };
                    k = p;
                }
            };
            let max_rounds = self.order_above.len() + self.order_lifted.len() + 2;
            let built_index;
            let key_index = match key_index {
                Some(ix) => Some(ix),
                None if self.order_above.len() > super::key_index::SCAN_READS => {
                    built_index = super::key_index::KeyIndex::of(&tree.nodes);
                    Some(&built_index)
                }
                None => None,
            };
            for _ in 0..max_rounds {
                let mut changed = false;
                for &i in &self.order_above {
                    let Some(a) = &tree.nodes[i].above else { continue };
                    let Some(j) = super::anchor_index_live_in(&tree.nodes, key_index, i, a, &exiting) else { continue };
                    if (pass_of(j, &self.order_lifted_pos), self.order_base_rank[j]) > (pass_of(i, &self.order_lifted_pos), self.order_base_rank[i]) {
                        if self.order_lifted_pos[i] == 0 {
                            self.lifted_anchors.push(i);
                        }
                        self.order_lifted_pos[i] = next_pass;
                        next_pass += 1;
                        changed = true;
                    }
                }
                // Keep any lifted node after every lifted ancestor so `inh_scratch[parent]` is
                // populated before the lifted child paints.
                for u in 0..n {
                    if self.order_lifted_pos[u] == 0 { continue; }
                    let Some(p) = tree.nodes[u].parent else { continue };
                    if pass_of(p, &self.order_lifted_pos) > self.order_lifted_pos[u] {
                        self.order_lifted_pos[u] = next_pass;
                        next_pass += 1;
                        changed = true;
                    }
                }
                if !changed { break; }
            }
            if !self.lifted_anchors.is_empty() || !self.order_lifted.is_empty() {
                let lifted_pos = &self.order_lifted_pos;
                self.order_lifted.clear();
                self.order_lifted.extend((0..n).filter(|&i| lifted_pos[i] != 0));
                self.order_lifted.sort_unstable_by_key(|&i| lifted_pos[i]);
                self.lifted_anchors.sort_unstable();
                self.lifted_anchors.dedup();
            }
        }
        self.layer_paint_order.clear();
        for top in std::iter::once(None).chain(self.order_lifted.iter().map(|&r| Some(r))) {
            let mut i = top.unwrap_or(self.order_first[0]);
            while i < n {
                // A flying, raised or lifted-anchor subtree paints in its own pass, not where the tree reaches it.
                if top == Some(i) || self.order_lifted_pos.get(i).copied().unwrap_or(0) == 0 {
                    self.layer_paint_order.push(i);
                    if self.order_first[i + 1] < n { i = self.order_first[i + 1]; continue; }
                }
                loop {
                    if top == Some(i) { i = n; break; }
                    if self.order_next[i] < n { i = self.order_next[i]; break; }
                    match tree.nodes[i].parent { Some(parent) => i = parent, None => { i = n; break; } }
                }
            }
        }
        if self.layer_paint_order.iter().copied().eq(0..n) {
            self.layer_paint_order.clear();
            self.lifted_anchors.clear();
        }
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

    #[inline]
    pub(in crate::runtime) fn clear_web_images(&mut self) {
        self.web_images.clear();
    }

    #[inline]
    pub(crate) fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw) {
        self.web_images.push(draw);
    }

    #[inline]
    pub(crate) fn web_images(&self) -> &[crate::web_image::WebImageDraw] {
        &self.web_images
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
