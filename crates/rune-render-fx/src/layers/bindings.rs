//! On-demand per-target image and secondary glyph atlas bind groups.
//!
//! Each isolated layer target binds only the image pages and secondary glyph atlas pages
//! (`page > 0`, indexed as `page - 1` into `Renderer::atlas_pages`) that its own rendered
//! instances sample. A batch carrying a page a target did not record falls back to `Target::base`
//! (`Renderer::draw_instances`), which already binds the main glyph atlas, transparent stand-in
//! image texture, outline texture, and target projection.
//!
//! Per-page monotonic texture versions let `refresh_layer_bindings` skip unaffected targets when
//! an unrelated image or glyph page is added, replaced, or dropped, and guarantee that a reused
//! page slot (even at identical dimensions) never reuses a stale `wgpu::BindGroup`.

pub(crate) mod rebind;

use super::plan::{Disposition, Planned};
use super::*;
use crate::layers_core::page_bindings::PageBits;
pub use crate::layers_core::page_bindings::PageBindings;

/// Threshold above which membership checks switch from linear slice scan to `PageBits`.
const LINEAR_SCAN_LIMIT: usize = 8;
/// Upper bound on page indices tracked in the compact bitset (8 KiB max); larger indices (e.g.
/// synthetic out-of-range test values) fall back to linear deduplication without growing the heap.
const MAX_BITSET_PAGE: usize = 65_536;
/// Maximum distinct `(page, [x0, y0, x1, y1])` texel rects retained per cached target before
/// falling back to whole-page invalidation.
const MAX_CACHED_IMAGE_RECTS: usize = 64;
impl Target {
    /// Drops all per-page image and glyph bind groups while preserving `Vec` capacities and the
    /// current frame's `needed_*` page lists (used on `rebind_target` so `refresh_layer_bindings`
    /// recreates only the pages this target draws).
    pub fn clear_bound_pages(&mut self) {
        self.images.clear();
        self.glyphs.clear();
        self.bound_images.clear();
        self.bound_glyphs.clear();
    }

    /// Drops all per-page bind groups and clears `needed_*` lists while preserving `Vec`
    /// capacities and `cached_images` (cleared only on `Target::recycle` or invalidation so hidden
    /// retained `El::cache` targets still invalidate if an image atlas page mutates while hidden).
    pub fn clear_page_bindings(&mut self) {
        self.clear_bound_pages();
        self.needed_images.clear();
        self.needed_glyphs.clear();
        // `Target::recycle` clears `cached_images` right before calling this.
        if self.cached_images.is_empty() {
            self.cached_image_mask = 0;
            self.cached_image_rects.clear();
        }
    }

    /// Drops only image page bind groups while preserving capacity.
    #[inline]
    pub(crate) fn clear_cached_images(&mut self) {
        self.cached_images.clear();
        self.cached_image_mask = 0;
        self.cached_image_rects.clear();
        self.image_invalidated = false;
    }

    #[inline]
    pub(crate) fn has_cached_image_page(&self, page: usize) -> bool {
        if page < 64 {
            (self.cached_image_mask & (1u64 << page)) != 0
        } else {
            self.cached_images.contains(&page)
        }
    }

    /// Whether this target's baked image texels overlap half-open `rect = [x, y, w, h]` on `page`.
    /// Shelf bands pack slots with zero gutter and both image shaders clamp bilinear taps to
    /// `[lo + 0.5, hi + 0.5]`, so exact half-open overlap prevents sibling-slot invalidation
    /// without missing border texels.
    #[inline]
    pub(crate) fn overlaps_cached_image_rect(&self, page: usize, rect: [u32; 4]) -> bool {
        if !self.has_cached_image_page(page) {
            return false;
        }
        if self.cached_image_rects.is_empty() {
            return true;
        }
        let Ok(page_u32) = u32::try_from(page) else {
            return true;
        };
        let [rx0, ry0, rw, rh] = rect;
        if rw == 0 || rh == 0 {
            return false;
        }
        let (rx1, ry1) = (rx0.saturating_add(rw), ry0.saturating_add(rh));
        self.cached_image_rects.iter().any(|&(p, [x0, y0, x1, y1])| {
            p == page_u32 && x0 < rx1 && x1 > rx0 && y0 < ry1 && y1 > ry0
        })
    }

    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
        if let Some(sh) = &mut self.shader {
            sh.clear_image_bindings();
        }
    }
}

impl Layers {
    pub(crate) fn bump_image_page_content_targets_impl(&mut self, page: usize) {
        let bit = 1u64 << page.min(63);
        for t in self.targets.iter_mut().flatten() {
            if (t.rendered_image_mask & bit) != 0 { t.invalidate_render_reuse(); }
        }
        self.scroll_fade_blur.invalidate_image_reuse();
        self.blur_atlas.invalidate_image_page(page);
    }

    /// Invalidates every cached `El::cache` target (monolithic or tiled) whose raster baked
    /// texels from image atlas `page`, so an in-place upload never leaves a cached layer stale.
    #[inline]
    pub fn invalidate_caches_for_image_page(&mut self, page: usize) {
        if let Some(h) = super::hooks::get() {
            (h.invalidate_caches_for_image_page)(self, page);
        }
    }

    pub(crate) fn invalidate_caches_for_image_page_impl(&mut self, page: usize) {
        self.mark_caches_image_invalidated(|t| t.has_cached_image_page(page));
    }

    /// Marks every cached `El::cache` target whose baked image texels overlap `rect` on `page`
    /// for invalidation (resolved on prepare so elided frames do not flash blank for one frame).
    #[inline]
    pub fn invalidate_caches_for_image_rect(&mut self, page: usize, rect: [u32; 4]) {
        if let Some(h) = super::hooks::get() {
            (h.invalidate_caches_for_image_rect)(self, page, rect);
        }
    }

    pub(crate) fn invalidate_caches_for_image_rect_impl(&mut self, page: usize, rect: [u32; 4]) {
        if rect[2] == 0 || rect[3] == 0 {
            return;
        }
        self.mark_caches_image_invalidated(|t| t.overlaps_cached_image_rect(page, rect));
    }

    fn mark_caches_image_invalidated(&mut self, mut matches: impl FnMut(&Target) -> bool) {
        let mut any = false;
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained) {
            if t.cache.is_some() && matches(t) {
                t.image_invalidated = true;
                any = true;
            }
        }
        any |= self.tiled.mark_image_invalidated(&mut matches);
        if any {
            self.has_invalidated_image_cache = true;
        }
    }

    /// Drops `image_invalidated` cached targets/tiles unless referenced by an elided marker-only
    /// layer (`[Layer, LayerEnd]`) in `instances`, so elided frames keep displaying their prior
    /// baked texture for one frame instead of flashing blank.
    pub(crate) fn resolve_invalidated_image_caches(&mut self, instances: &[Instance], spare_cap: u64, max_targets: usize) -> bool {
        if !self.has_invalidated_image_cache {
            return false;
        }
        let mut elided: Vec<(u64, u64)> = Vec::new();
        for (i, inst) in instances.iter().enumerate() {
            if inst.kind() == Some(Kind::Layer)
                && inst.params[3] == 1.0
                && instances.get(i + 1).is_some_and(|next| next.kind() == Some(Kind::LayerEnd))
            {
                elided.push((unpack_u64_f32(inst.radii), unpack_u64_f32(inst.uv)));
            }
        }
        let sorted = elided.len() > 16;
        if sorted {
            elided.sort_unstable();
            elided.dedup();
        }
        let is_elided = |key: (u64, u64)| {
            if sorted { elided.binary_search(&key).is_ok() } else { elided.contains(&key) }
        };
        let mut kept_stale = false;
        let mut evicted: Vec<Target> = Vec::new();
        let mut i = 0;
        while i < self.retained.len() {
            if !self.retained[i].image_invalidated {
                i += 1;
                continue;
            }
            if self.retained[i].cache.is_some_and(&is_elided) {
                kept_stale = true;
                i += 1;
            } else {
                let t = self.retained.swap_remove(i);
                if !t.encode_sync.has_unsubmitted() && !t.encode_sync.has_unsubmitted_readers() {
                    evicted.push(t);
                }
            }
        }
        kept_stale |= self.tiled.purge_invalidated(&is_elided, &mut evicted);
        for t in evicted {
            self.park(t, spare_cap, max_targets);
        }
        self.has_invalidated_image_cache = kept_stale;
        true
    }

    /// Releases stale image bind groups across live, retained, and spare targets without touching
    /// still-valid pages, so dropped or recreated GPU image textures are freed promptly.
    #[inline]
    pub fn prune_stale_image_bindings(&mut self, pb: &mut PageBindings) {
        if let Some(h) = super::hooks::get() {
            (h.prune_stale_image_bindings)(self, pb);
        }
    }

    pub(crate) fn prune_stale_image_bindings_impl(&mut self, pb: &mut PageBindings) {
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.images, &mut t.bound_images, &pb.image_versions, None, &mut pb.image_bits);
            if let Some(sh) = &mut t.shader {
                sh.prune_stale_images(&pb.image_versions);
            }
        }
        for page in &mut self.blur_atlas.pages {
            drop_stale_slots(&mut page.capture.images, &mut page.capture.bound_images, &pb.image_versions, None, &mut pb.image_bits);
            for ts in page.tile_slots.iter_mut().flatten() {
                drop_stale_slots(&mut ts.images, &mut ts.bound_images, &pb.image_versions, None, &mut pb.image_bits);
            }
        }
    }

    /// Releases stale secondary glyph bind groups across live, retained, and spare targets without
    /// touching still-valid pages, so truncated or grown glyph atlas textures are freed promptly.
    #[inline]
    pub fn prune_stale_glyph_bindings(&mut self, pb: &mut PageBindings) {
        if let Some(h) = super::hooks::get() {
            (h.prune_stale_glyph_bindings)(self, pb);
        }
    }

    pub(crate) fn prune_stale_glyph_bindings_impl(&mut self, pb: &mut PageBindings) {
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.glyphs, &mut t.bound_glyphs, &pb.glyph_versions, None, &mut pb.glyph_bits);
        }
        for page in &mut self.blur_atlas.pages {
            drop_stale_slots(&mut page.capture.glyphs, &mut page.capture.bound_glyphs, &pb.glyph_versions, None, &mut pb.glyph_bits);
        }
    }

    pub(crate) fn clear_images_targets_impl(&mut self) {
        self.has_invalidated_image_cache = false;
        let _ = self.tiled.evict_image_backed_active(None);
        self.tiled.retained.retain(|rt| rt.target.cached_images.is_empty());
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            t.clear_bound_images();
            if !t.cached_images.is_empty() {
                t.cache = None;
                t.clear_cached_images();
            }
        }
        for page in &mut self.blur_atlas.pages {
            page.capture.clear_bound_images();
            for ts in page.tile_slots.iter_mut().flatten() {
                ts.clear_bound_images();
            }
        }
    }

    /// Records the exact image and secondary glyph atlas pages drawn directly into each
    /// `Disposition::Render` target's own pass (descending into `Disposition::Inline` and
    /// `Disposition::ScrollFadeBlur` children, recording leaf images for
    /// `Disposition::InlineCutout` children, and skipping `Render`, `Cached`, `Tiled`,
    /// `BlurAtlas`, and `Skip` subtrees). Clears `needed_*` for `Cached` targets.
    ///
    /// Runs in O(plan.len() + instances inside `Render` layers) with zero steady-state allocations.
    pub fn record_pages(&mut self, pb: &mut PageBindings, instances: &[Instance]) {
        if self.plan.is_empty() {
            return;
        }
        pb.build_skip_table_from_ranges(self.plan.len(), |i| (self.plan[i].begin, self.plan[i].end));
        for (index, slot) in self.targets.iter_mut().enumerate() {
            let Some(t) = slot else { continue };
            t.needed_images.clear();
            t.needed_glyphs.clear();
            let disp = self.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if !matches!(disp, Disposition::Render { .. }) {
                continue;
            }
            let l = &self.plan[index];
            let range_end = (l.end as usize).min(instances.len());
            let mut cursor = (l.begin as usize + 1).min(range_end);
            let mut child = index + 1;
            let subtree_end = pb.skip_to[index];
            while child < subtree_end {
                let c = &self.plan[child];
                let c_begin = (c.begin as usize).min(range_end);
                if cursor < c_begin {
                    record_slice(&instances[cursor..c_begin], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
                }
                let child_disp = self.planner.dispositions.get(child).copied().unwrap_or(Disposition::Skip);
                match child_disp {
                    Disposition::Inline | Disposition::ScrollFadeBlur { .. } => {
                        // Inline children and a `ScrollFadeBlur`'s unblurred interior and exempt
                        // sticky ranges draw directly into this target's pass (blurred edge strips
                        // record their own pages below).
                        cursor = cursor.max((c.begin as usize + 1).min(range_end));
                        child += 1;
                    }
                    Disposition::InlineCutout(slot) => {
                        // Inline cutout draws its single leaf directly into this target's pass,
                        // absorbing any nested inner cutout layers (`Disposition::Skip`).
                        if let Some(draw) = self.inline_cutouts.get(slot as usize)
                            && draw.leaf_is_image
                        {
                            record_page(draw.image_page as usize, &mut t.needed_images, &mut pb.image_bits);
                        }
                        cursor = cursor.max((c.end as usize + 1).min(range_end));
                        child = pb.skip_to[child];
                    }
                    Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::BlurAtlas { .. } | Disposition::Skip | Disposition::InlineErase => {
                        // Isolated/cached child composites its own texture; skipped child draws nothing.
                        cursor = cursor.max((c.end as usize + 1).min(range_end));
                        child = pb.skip_to[child];
                    }
                }
            }
            if cursor < range_end {
                record_slice(&instances[cursor..range_end], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
            }
            pb.image_bits.clear_listed(&t.needed_images);
            pb.glyph_bits.clear_listed(&t.needed_glyphs);
            if matches!(disp, Disposition::Render { cache: Some(_), .. }) {
                let start = (l.begin as usize + 1).min(range_end);
                t.cached_image_mask = record_cached_images(
                    &instances[start..range_end],
                    &mut t.cached_images,
                    &mut t.cached_image_rects,
                    &mut pb.image_bits,
                );
            } else {
                t.clear_cached_images();
            }
        }
        for al in &mut self.tiled.active {
            for tile in &mut al.tiles {
                tile.target.needed_images.clear();
                tile.target.needed_glyphs.clear();
            }
            let Some(first_render) = al.tiles.iter().position(|t| t.needs_render) else { continue };
            let l = &self.plan[al.layer_index];
            let range_end = (l.end as usize).min(instances.len());
            let mut cursor = (l.begin as usize + 1).min(range_end);
            let mut child = al.layer_index + 1;
            let subtree_end = pb.skip_to[al.layer_index];
            let (head, rest) = al.tiles.split_at_mut(first_render + 1);
            let first = &mut head[first_render].target;
            while child < subtree_end {
                let c = &self.plan[child];
                let c_begin = (c.begin as usize).min(range_end);
                if cursor < c_begin {
                    record_slice(&instances[cursor..c_begin], &mut first.needed_images, &mut first.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
                }
                if c.planned == Planned::Inline {
                    cursor = cursor.max((c.begin as usize + 1).min(range_end));
                    child += 1;
                } else {
                    cursor = cursor.max((c.end as usize + 1).min(range_end));
                    child = pb.skip_to[child];
                }
            }
            if cursor < range_end {
                record_slice(&instances[cursor..range_end], &mut first.needed_images, &mut first.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
            }
            pb.image_bits.clear_listed(&first.needed_images);
            pb.glyph_bits.clear_listed(&first.needed_glyphs);
            let scope_start = (l.begin as usize + 1).min(range_end);
            first.cached_image_mask = record_cached_images(
                &instances[scope_start..range_end],
                &mut first.cached_images,
                &mut first.cached_image_rects,
                &mut pb.image_bits,
            );
            for tile in rest {
                if tile.needs_render {
                    tile.target.needed_images.extend_from_slice(&first.needed_images);
                    tile.target.needed_glyphs.extend_from_slice(&first.needed_glyphs);
                    tile.target.cached_images.clone_from(&first.cached_images);
                    tile.target.cached_image_mask = first.cached_image_mask;
                    tile.target.cached_image_rects.clone_from(&first.cached_image_rects);
                }
            }
        }
        for active in &mut self.scroll_fade_blur.active {
            for st in active.strips.iter_mut().flatten() {
                st.src.needed_images.clear();
                st.src.needed_glyphs.clear();
            }
            let Some(first_edge) = active.strips.iter().position(|s| s.as_ref().is_some_and(|st| !st.skip_render)) else { continue };
            let l = &self.plan[active.layer_index];
            let range_end = (l.end as usize).min(instances.len());
            let mut cursor = (l.begin as usize + 1).min(range_end);
            let mut child = active.layer_index + 1;
            let subtree_end = pb.skip_to[active.layer_index];
            let (first_img, first_gly) = {
                let t = &mut active.strips[first_edge].as_mut().unwrap().src;
                while child < subtree_end {
                    let c = &self.plan[child];
                    let c_begin = (c.begin as usize).min(range_end);
                    if cursor < c_begin {
                        record_slice(&instances[cursor..c_begin], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
                    }
                    let disp = self.planner.dispositions.get(child).copied().unwrap_or(Disposition::Skip);
                    match disp {
                        Disposition::Inline => {
                            cursor = cursor.max((c.begin as usize + 1).min(range_end));
                            child += 1;
                        }
                        Disposition::InlineCutout(slot) => {
                            if let Some(draw) = self.inline_cutouts.get(slot as usize)
                                && draw.leaf_is_image
                            {
                                record_page(draw.image_page as usize, &mut t.needed_images, &mut pb.image_bits);
                            }
                            cursor = cursor.max((c.end as usize + 1).min(range_end));
                            child = pb.skip_to[child];
                        }
                        _ => {
                            cursor = cursor.max((c.end as usize + 1).min(range_end));
                            child = pb.skip_to[child];
                        }
                    }
                }
                if cursor < range_end {
                    record_slice(&instances[cursor..range_end], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
                }
                pb.image_bits.clear_listed(&t.needed_images);
                pb.glyph_bits.clear_listed(&t.needed_glyphs);
                (t.needed_images.clone(), t.needed_glyphs.clone())
            };
            for (ei, slot) in active.strips.iter_mut().enumerate() {
                if ei != first_edge && let Some(st) = slot.as_mut().filter(|st| !st.skip_render) {
                    st.src.needed_images.extend_from_slice(&first_img);
                    st.src.needed_glyphs.extend_from_slice(&first_gly);
                }
            }
        }
        let inline_cutouts = &self.inline_cutouts;
        for page in self.blur_atlas.active_pages_mut() {
            page.capture.needed_images.clear();
            page.capture.needed_glyphs.clear();
            for ts in page.tile_slots.iter_mut().flatten() {
                ts.needed_images.clear();
            }
            for cmd in &page.capture_cmds {
                match *cmd {
                    blur_atlas::CaptureCmd::Plain { bind, .. } => match bind {
                        BatchBind::Image(p) => record_page(p, &mut page.capture.needed_images, &mut pb.image_bits),
                        BatchBind::Glyph(p) => record_page(p, &mut page.capture.needed_glyphs, &mut pb.glyph_bits),
                    },
                    blur_atlas::CaptureCmd::InlineCutout { slot, tile_slot, .. } => {
                        if let Some(draw) = inline_cutouts.get(slot as usize)
                            && draw.leaf_is_image
                            && let Some(ts) = page.tile_slots.get_mut(tile_slot as usize).and_then(Option::as_mut)
                        {
                            let p = draw.image_page as usize;
                            if !ts.needed_images.contains(&p) {
                                ts.needed_images.push(p);
                            }
                        }
                    }
                    blur_atlas::CaptureCmd::NestedChild { .. } | blur_atlas::CaptureCmd::ChildLayer { .. } => {}
                }
            }
            pb.image_bits.clear_listed(&page.capture.needed_images);
            pb.glyph_bits.clear_listed(&page.capture.needed_glyphs);
        }
    }
}

/// Builds a fallback base group-0 bind group for an offscreen layer or blur-atlas capture slot,
/// binding `stand_in` (the 1×1 transparent RGBA texture) at the image slot instead of `atlas`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn base_bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    stand_in: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
) -> rune_gpu::BindGroup {
    debug_assert_ne!(stand_in.format(), rune_gpu::TextureFormat::R8Unorm, "layer base bind group must bind stand_in, not the R8 glyph atlas");
    #[cfg(all(test, not(target_arch = "wasm32")))]
    tests::record_base_bind(atlas, stand_in);
    slab::bind_group(device, layout, globals, spatial, outlines, atlas, stand_in, image_sampler, target)
}

/// Binds `t` to the frame's atlas, stand-in image, and outline texture, and to `generation`: its
/// base bind group here, its composite and needed image/glyph pages at the next
/// `refresh_layer_bindings`.
#[allow(clippy::too_many_arguments)]
pub fn rebind_target(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    spatial: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    stand_in: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    mip_sampler: Option<&rune_gpu::Sampler>,
    slabs: &slab::LayerSlabs,
    t: &mut Target,
    generation: u64,
    slab_gen: u64,
) {
    t.base = base_bind_group(
        device, layout, globals, spatial, outlines, atlas, stand_in, image_sampler,
        slabs.projection_binding(t.slab_slot.index()),
    );
    // Rebuild `composite` against the current `atlas`/`outlines` so old texture views are
    // dropped immediately, and mark `composite_parent = Some((0, 0))` so parented composites rebind.
    let (composite, composite_mip0) = super::filter::composite_bind_groups(
        device, layout, globals, spatial, outlines, atlas, &t.texture, image_sampler, mip_sampler, None,
    );
    t.composite = composite;
    t.composite_mip0 = composite_mip0;
    t.composite_parent = Some((0, 0));
    t.composite_globals_state = CompositeGlobalsState::Main;
    // Page bind groups carry `outlines` (and `atlas` for images), so drop them and rebuild only
    // the pages `t` actually draws.
    t.clear_bound_pages();
    if t.cache.is_some() {
        t.clear_uncached_render_reuse();
    } else {
        t.invalidate_render_reuse();
    }
    t.binding = generation;
    t.slab_gen = slab_gen;
    #[cfg(any(test, feature = "test-hooks"))]
    { t.outline_rows = outlines.map_or(0, rune_gpu::Texture::height); }
}

/// Drops bindings from `slots`/`bound` whose page version no longer matches `versions` or (when
/// `needed` is `Some`) whose page is no longer drawn, trimming trailing `None`s while preserving
/// heap capacity.
fn drop_stale_slots(
    slots: &mut Vec<Option<rune_gpu::BindGroup>>,
    bound: &mut Vec<(usize, u64)>,
    versions: &[u64],
    needed: Option<&[usize]>,
    bits: &mut PageBits,
) {
    if bound.is_empty() {
        if !slots.is_empty() { slots.clear(); }
        return;
    }
    let use_bits = needed.is_some_and(|n| n.len() > LINEAR_SCAN_LIMIT);
    if let Some(n) = needed.filter(|_| use_bits) {
        for &page in n {
            if page < MAX_BITSET_PAGE {
                bits.insert(page);
            }
        }
    }
    let mut i = 0;
    while i < bound.len() {
        let (page, ver) = bound[i];
        let version_ok = ver != 0 && versions.get(page).copied() == Some(ver);
        let needed_ok = match needed {
            None => true,
            Some(_) if use_bits && page < MAX_BITSET_PAGE => bits.contains(page),
            Some(n) => n.contains(&page),
        };
        if version_ok && needed_ok {
            i += 1;
        } else {
            if let Some(slot) = slots.get_mut(page) {
                *slot = None;
            }
            bound.swap_remove(i);
        }
    }
    if let Some(n) = needed.filter(|_| use_bits) {
        bits.clear_listed(n);
    }
    if bound.is_empty() {
        slots.clear();
    } else {
        if slots.len() > versions.len() {
            slots.truncate(versions.len());
        }
        while slots.last().is_some_and(Option::is_none) {
            slots.pop();
        }
    }
}

#[inline]
fn record_slice(
    slice: &[Instance],
    needed_images: &mut Vec<usize>,
    needed_glyphs: &mut Vec<usize>,
    image_bits: &mut PageBits,
    glyph_bits: &mut PageBits,
) {
    for inst in slice {
        match page_drawn(inst) {
            Some(BatchBind::Image(page)) => record_page(page, needed_images, image_bits),
            Some(BatchBind::Glyph(page)) => record_page(page, needed_glyphs, glyph_bits),
            None => {}
        }
    }
}

#[inline]
fn record_page(page: usize, out: &mut Vec<usize>, bits: &mut PageBits) {
    if page < MAX_BITSET_PAGE {
        if bits.insert(page) {
            out.push(page);
        }
    } else if !out.contains(&page) {
        out.push(page);
    }
}

#[inline]
fn instance_image_texel_rect(uv: [f32; 4]) -> Option<[u32; 4]> {
    let [u0, v0, uw, vh] = uv;
    if !u0.is_finite() || !v0.is_finite() || !uw.is_finite() || !vh.is_finite() || uw < 0.0 || vh < 0.0 {
        return None;
    }
    let (u1, v1) = (u0 + uw, v0 + vh);
    if !u1.is_finite() || !v1.is_finite() {
        return None;
    }
    let (x0, y0) = (u0.floor().max(0.0), v0.floor().max(0.0));
    let (x1, y1) = (u1.ceil().max(0.0), v1.ceil().max(0.0));
    if x1 >= u32::MAX as f32 || y1 >= u32::MAX as f32 {
        return None;
    }
    let (x0, y0) = (x0 as u32, y0 as u32);
    Some([x0, y0, (x1 as u32).max(x0.saturating_add(1)), (y1 as u32).max(y0.saturating_add(1))])
}

/// Records deduplicated `Kind::Image` pages across `slice` into `out` and their half-open texel
/// bounds into `out_rects` using `bits` (leaving `bits` cleared), returning the bitmask for pages `< 64`.
#[inline]
fn record_cached_images(
    slice: &[Instance],
    out: &mut Vec<usize>,
    out_rects: &mut Vec<(u32, [u32; 4])>,
    bits: &mut PageBits,
) -> u64 {
    out.clear();
    out_rects.clear();
    let mut mask = 0u64;
    let mut overflow = false;
    for inst in slice {
        if inst.kind() == Some(Kind::Image) {
            let page = inst.params[0] as usize;
            record_page(page, out, bits);
            if page < 64 {
                mask |= 1u64 << page;
            }
            if !overflow {
                match (u32::try_from(page).ok(), instance_image_texel_rect(inst.uv)) {
                    (Some(page_u32), Some(rect)) => {
                        let entry = (page_u32, rect);
                        if !out_rects.contains(&entry) {
                            if out_rects.len() < MAX_CACHED_IMAGE_RECTS {
                                out_rects.push(entry);
                            } else {
                                out_rects.clear();
                                overflow = true;
                            }
                        }
                    }
                    _ => {
                        out_rects.clear();
                        overflow = true;
                    }
                }
            }
        }
    }
    bits.clear_listed(out);
    mask
}

/// The atlas page an instance samples beyond the main glyph atlas (`page 0`), matching
/// `Renderer::batch`: an image page index, or a secondary glyph atlas page index (`page - 1`).
#[inline]
fn page_drawn(i: &Instance) -> Option<BatchBind> {
    match i.kind()? {
        Kind::Image => Some(BatchBind::Image(i.params[0] as usize)),
        Kind::Glyph => (i.params[2] as usize).checked_sub(1).map(BatchBind::Glyph),
        Kind::Rect | Kind::Shadow | Kind::Inset | Kind::Gradient | Kind::Segment
        | Kind::Triangle | Kind::Layer | Kind::LayerEnd | Kind::Dashed | Kind::Radial
        | Kind::Effect | Kind::BackdropBlur => None,
    }
}

#[cfg(test)]
#[path = "bindings_tests.rs"]
mod tests;
