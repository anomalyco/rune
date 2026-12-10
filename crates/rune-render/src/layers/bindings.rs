//! On-demand per-target image and secondary glyph atlas bind groups.
//!
//! Each isolated layer target binds only the image pages and secondary glyph atlas pages
//! (`page > 0`, indexed as `page - 1` into `Renderer::atlas_pages`) that its own rendered
//! instances sample. A batch carrying a page a target did not record falls back to `Target::base`
//! (`Renderer::draw_instances`), which already binds the main glyph atlas, outline texture, and
//! target projection.
//!
//! Per-page monotonic texture versions let `refresh_layer_bindings` skip unaffected targets when
//! an unrelated image or glyph page is added, replaced, or dropped, and guarantee that a reused
//! page slot (even at identical dimensions) never reuses a stale `wgpu::BindGroup`.

use super::plan::{Disposition, Layer, Planned};
use super::*;

/// Threshold above which membership checks switch from linear slice scan to `PageBits`.
const LINEAR_SCAN_LIMIT: usize = 8;
/// Upper bound on page indices tracked in the compact bitset (8 KiB max); larger indices (e.g.
/// synthetic out-of-range test values) fall back to linear deduplication without growing the heap.
const MAX_BITSET_PAGE: usize = 65_536;
/// Scratch capacity kept warm when `plan.len()` falls after a burst.
const WARM_SKIP: usize = 32;

/// Reusable bitset for O(1) page deduplication and membership checks with zero steady-state
/// heap allocations.
#[derive(Default)]
struct PageBits {
    words: Vec<u64>,
}

impl PageBits {
    /// Marks `bit` set and returns `true` if it transitioned from 0 to 1.
    #[inline]
    fn insert(&mut self, bit: usize) -> bool {
        let word = bit >> 6;
        let mask = 1u64 << (bit & 63);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let entry = &mut self.words[word];
        let fresh = (*entry & mask) == 0;
        *entry |= mask;
        fresh
    }

    #[inline]
    fn contains(&self, bit: usize) -> bool {
        self.words.get(bit >> 6).is_some_and(|w| (*w & (1u64 << (bit & 63))) != 0)
    }

    /// Clears only the words touched by `set`, keeping capacity and staying O(|set|).
    #[inline]
    fn clear_listed(&mut self, set: &[usize]) {
        for &bit in set {
            if let Some(w) = self.words.get_mut(bit >> 6) {
                *w = 0;
            }
        }
    }
}

/// Per-page monotonic version tables and reusable planning scratch owned by [`Layers`].
pub struct PageBindings {
    /// Monotonic version for each slot in `Renderer::images` (`0` when `None`).
    image_versions: Vec<u64>,
    /// Monotonic content version for each slot in `Renderer::images` (bumped on recreate or rect
    /// upload of that specific page, so unrelated page uploads never invalidate other layers).
    image_content_versions: Vec<u64>,
    /// Monotonic version for each slot in `Renderer::atlas_pages` (always `>= 1`).
    glyph_versions: Vec<u64>,
    /// Strictly increasing version allocator (starts at `1`; `0` means absent/unbound).
    next_version: u64,
    /// Pre-order subtree skip table (`skip_to[i]` = first plan index after layer `i`'s subtree).
    skip_to: Vec<usize>,
    /// Reusable deduplication / membership scratch for image page indices.
    image_bits: PageBits,
    /// Reusable deduplication / membership scratch for secondary glyph page indices.
    glyph_bits: PageBits,
}

impl Default for PageBindings {
    fn default() -> Self {
        Self {
            image_versions: Vec::new(),
            image_content_versions: Vec::new(),
            glyph_versions: Vec::new(),
            next_version: 1,
            skip_to: Vec::new(),
            image_bits: PageBits::default(),
            glyph_bits: PageBits::default(),
        }
    }
}

impl PageBindings {
    #[inline]
    fn alloc_version(&mut self) -> u64 {
        let v = self.next_version;
        self.next_version = self.next_version.checked_add(1).expect("page version overflow");
        v
    }

    /// Shrinks `skip_to` after a burst of layers recedes, keeping `WARM_SKIP` warm.
    pub fn settle(&mut self, len: usize) {
        let keep = len.max(WARM_SKIP);
        if self.skip_to.capacity() > keep * 4 {
            self.skip_to.clear();
            self.skip_to.shrink_to(keep);
        }
    }

    /// Computes `skip_to[i]` for every layer in pre-order `plan` in O(plan.len()).
    fn build_skip_table(&mut self, plan: &[Layer]) {
        self.skip_to.resize(plan.len(), 0);
        for i in (0..plan.len()).rev() {
            let mut next = i + 1;
            let end = plan[i].end;
            while next < plan.len() && plan[next].begin <= end {
                next = self.skip_to[next];
            }
            self.skip_to[i] = next;
        }
    }

    /// Hash of per-page content versions in `mask` (`0` when empty; mixes `global_image_gen` for page `>= 63`).
    #[inline]
    pub fn image_content_hash(&self, mask: u64, global_image_gen: u64) -> u64 {
        if mask == 0 { return 0; }
        let (mut h, mut bits) = (0xcbf2_9ce4_8422_2325u64 ^ mask, mask & !(1u64 << 63));
        while bits != 0 {
            let page = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let ver = self.image_content_versions.get(page).copied().unwrap_or(0);
            h = ((h ^ (page as u64)).wrapping_mul(0x0000_0100_0000_01b3) ^ ver).wrapping_mul(0x0000_0100_0000_01b3);
        }
        if (mask & (1u64 << 63)) != 0 { h = (h ^ global_image_gen).wrapping_mul(0x0000_0100_0000_01b3); }
        h.max(1)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn image_version(&self, page: usize) -> Option<u64> {
        self.image_versions.get(page).copied()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn glyph_version(&self, page: usize) -> Option<u64> {
        self.glyph_versions.get(page).copied()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn scratch_capacities(&self) -> [usize; 3] {
        [self.skip_to.capacity(), self.image_bits.words.capacity(), self.glyph_bits.words.capacity()]
    }
}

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
    }

    /// Drops only image page bind groups while preserving capacity.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
    }
}

impl Layers {
    pub fn resize_image_versions(&mut self, len: usize) {
        self.page_bindings.image_versions.resize(len, 0);
        self.page_bindings.image_content_versions.resize(len, 0);
    }

    pub fn clear_image_version(&mut self, index: usize) {
        self.page_bindings.image_versions[index] = 0;
    }

    pub fn bump_image_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
    }

    pub fn bump_all_image_content_versions(&mut self) {
        for index in 0..self.page_bindings.image_content_versions.len() {
            self.page_bindings.image_content_versions[index] = self.page_bindings.alloc_version();
        }
    }

    /// Bumps the content version for image atlas `page` and invalidates only isolated targets that
    /// actually sampled `page` (plus `scroll_fade_blur`), leaving layers on other pages reusable.
    pub fn bump_image_page_content(&mut self, page: usize) {
        let v = self.page_bindings.alloc_version();
        if let Some(slot) = self.page_bindings.image_content_versions.get_mut(page) { *slot = v; }
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
        let bit = 1u64 << page.min(63);
        for t in self.targets.iter_mut().flatten() {
            if (t.rendered_image_mask & bit) != 0 { t.invalidate_render_reuse(); }
        }
        self.scroll_fade_blur.invalidate_image_reuse();
    }

    pub fn truncate_glyph_versions(&mut self, len: usize) {
        self.page_bindings.glyph_versions.truncate(len);
    }

    pub fn push_glyph_version(&mut self) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.glyph_versions.push(v);
    }

    pub fn bump_glyph_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.glyph_versions[index] = v;
    }

    pub fn bump_all_glyph_versions(&mut self, len: usize) {
        self.page_bindings.glyph_versions.resize(len, 0);
        for index in 0..len {
            let v = self.page_bindings.alloc_version();
            self.page_bindings.glyph_versions[index] = v;
        }
    }

    /// Invalidates every cached `El::cache` target (monolithic or tiled) whose raster baked
    /// texels from image atlas `page`, so an in-place upload never leaves a cached layer stale.
    pub fn invalidate_caches_for_image_page(&mut self, page: usize) {
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained) {
            if t.cache.is_some() && t.cached_images.contains(&page) {
                t.cache = None;
                t.cached_images.clear();
            }
        }
        self.tiled.invalidate_for_image_page(page, &mut self.spare);
    }

    /// Releases stale image bind groups across live, retained, and spare targets without touching
    /// still-valid pages, so dropped or recreated GPU image textures are freed promptly.
    pub fn prune_stale_image_bindings(&mut self) {
        let pb = &mut self.page_bindings;
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.images, &mut t.bound_images, &pb.image_versions, None, &mut pb.image_bits);
        }
    }

    /// Releases stale secondary glyph bind groups across live, retained, and spare targets without
    /// touching still-valid pages, so truncated or grown glyph atlas textures are freed promptly.
    pub fn prune_stale_glyph_bindings(&mut self) {
        let pb = &mut self.page_bindings;
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.glyphs, &mut t.bound_glyphs, &pb.glyph_versions, None, &mut pb.glyph_bits);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn clear_images(&mut self) {
        self.page_bindings.image_versions.clear();
        self.page_bindings.image_content_versions.clear();
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            t.clear_bound_images();
        }
    }

    /// Records the exact image and secondary glyph atlas pages drawn directly into each
    /// `Disposition::Render` target's own pass (descending into `Disposition::Inline` children and
    /// skipping `Render`, `Cached`, and `Skip` subtrees). Clears `needed_*` for `Cached` targets.
    ///
    /// Runs in O(plan.len() + instances inside `Render` layers) with zero steady-state allocations.
    pub fn record_pages(&mut self, instances: &[Instance]) {
        if self.plan.is_empty() {
            return;
        }
        let pb = &mut self.page_bindings;
        pb.build_skip_table(&self.plan);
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
                    Disposition::Inline => {
                        // Inline child draws straight into this target's pass.
                        cursor = cursor.max((c.begin as usize + 1).min(range_end));
                        child += 1;
                    }
                    Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } | Disposition::Skip => {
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
            t.cached_images.clear();
            if matches!(disp, Disposition::Render { cache: Some(_), .. }) {
                let start = (l.begin as usize + 1).min(range_end);
                for inst in &instances[start..range_end] {
                    if inst.kind() == Some(Kind::Image) {
                        let page = inst.params[0] as usize;
                        if !t.cached_images.contains(&page) {
                            t.cached_images.push(page);
                        }
                    }
                }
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
            let (first_img, first_gly) = {
                let t = &mut al.tiles[first_render].target;
                while child < subtree_end {
                    let c = &self.plan[child];
                    let c_begin = (c.begin as usize).min(range_end);
                    if cursor < c_begin {
                        record_slice(&instances[cursor..c_begin], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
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
                    record_slice(&instances[cursor..range_end], &mut t.needed_images, &mut t.needed_glyphs, &mut pb.image_bits, &mut pb.glyph_bits);
                }
                pb.image_bits.clear_listed(&t.needed_images);
                pb.glyph_bits.clear_listed(&t.needed_glyphs);
                (t.needed_images.clone(), t.needed_glyphs.clone())
            };
            let mut tiled_cached_images = Vec::new();
            let scope_start = (l.begin as usize + 1).min(range_end);
            for inst in &instances[scope_start..range_end] {
                if inst.kind() == Some(Kind::Image) {
                    let page = inst.params[0] as usize;
                    if !tiled_cached_images.contains(&page) {
                        tiled_cached_images.push(page);
                    }
                }
            }
            for (ti, tile) in al.tiles.iter_mut().enumerate() {
                if tile.needs_render {
                    if ti != first_render {
                        tile.target.needed_images.extend_from_slice(&first_img);
                        tile.target.needed_glyphs.extend_from_slice(&first_gly);
                    }
                    tile.target.cached_images.clone_from(&tiled_cached_images);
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
                    if disp == Disposition::Inline {
                        cursor = cursor.max((c.begin as usize + 1).min(range_end));
                        child += 1;
                    } else {
                        cursor = cursor.max((c.end as usize + 1).min(range_end));
                        child = pb.skip_to[child];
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
    }
}

/// Binds `t` to the frame's atlas and outline texture, and to `generation`: its base bind group
/// here, its composite and needed image/glyph pages at the next `refresh_layer_bindings`.
#[allow(clippy::too_many_arguments)]
pub fn rebind_target(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals: &wgpu::Buffer,
    outlines: Option<&wgpu::Texture>,
    atlas: &wgpu::Texture,
    image_sampler: &wgpu::Sampler,
    slabs: &slab::LayerSlabs,
    t: &mut Target,
    generation: u64,
    slab_gen: u64,
) {
    t.base = slab::bind_group(
        device, layout, globals, outlines, atlas, atlas, image_sampler,
        slabs.projection_binding(t.slab_slot.index()),
    );
    // Rebuild `composite` against the current `atlas`/`outlines` so old texture views are
    // dropped immediately, and mark `composite_parent = Some((0, 0))` so parented composites rebind.
    t.composite = Renderer::bind_group(
        device, layout, globals, outlines, atlas, &t.texture, image_sampler, None,
    );
    t.composite_parent = Some((0, 0));
    // Page bind groups carry `outlines` (and `atlas` for images), so drop them and rebuild only
    // the pages `t` actually draws.
    t.clear_bound_pages();
    t.invalidate_render_reuse();
    t.binding = generation;
    t.slab_gen = slab_gen;
    #[cfg(any(test, feature = "test-hooks"))]
    { t.outline_rows = outlines.map_or(0, wgpu::Texture::height); }
}

impl Renderer {
    /// Makes every live target's bind groups again (a new atlas or outline texture), and starts a
    /// generation: the slots and retained caches bind it here, a parked target binds it when a
    /// layer takes it back, and a spare no layer takes again makes nothing.
    pub fn rebind_layers(&mut self, device: &wgpu::Device) {
        self.layers.bindings += 1;
        let generation = self.layers.bindings;
        let slab_gen = self.layers.slabs.generation();
        let layers = &mut self.layers;
        let (layout, globals, outlines, atlas, sampler, slabs) = (
            &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.image_sampler, &layers.slabs,
        );
        for t in layers
            .targets
            .iter_mut()
            .flatten()
            .chain(&mut layers.retained)
            .chain(layers.tiled.all_targets_mut())
            .chain(layers.scroll_fade_blur.all_targets_mut())
        {
            rebind_target(device, layout, globals, outlines, atlas, sampler, slabs, t, generation, slab_gen);
            #[cfg(any(test, feature = "test-hooks"))]
            { layers.binds += 1; }
        }
        self.layers.scroll_fade_blur.invalidate_render_reuse();
        self.layers.forget_descriptors();
    }

    /// Refreshes active layer composites (root, nested parent-slab, tiled, and scroll-fade-blur)
    /// after an out-of-frame atlas/outline shrink so a subsequent `layers_kept` or loop-only frame
    /// never draws a nested layer with a cleared `composite_parent` or stale texture binding.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rebind_active_composites(&mut self, device: &wgpu::Device) {
        let slab_gen = self.layers.slabs.generation();
        for index in 0..self.layers.plan.len() {
            let Some(t) = self.layers.targets.get(index).and_then(Option::as_ref) else { continue };
            let parent = self.layer_target(self.layers.plan[index].parent);
            let parent_target = parent.and_then(|p| self.layers.targets.get(p).and_then(Option::as_ref));
            let parent_key = parent_target.map(|p| (p.identity, p.slab_slot.index()));
            if t.composite_parent == parent_key
                && (parent_key.is_none() || t.composite_slab_gen == slab_gen)
            {
                continue;
            }
            let parent_proj = parent_key.and_then(|(_, slot)| self.layers.slabs.projection_binding(slot));
            let composite = slab::bind_group(
                device, &self.bind_layout, &self.globals, self.uber.outlines(),
                &self.atlas, &t.texture, &self.image_sampler, parent_proj,
            );
            if let Some(t) = self.layers.targets.get_mut(index).and_then(Option::as_mut) {
                t.composite = composite;
                t.composite_parent = parent_key;
                t.composite_slab_gen = slab_gen;
            }
        }
        if !self.layers.tiled.active.is_empty() {
            self.rebind_tiled_composites(device);
        }
        self.rebind_scroll_fade_blur_composites(device);
    }

    /// Drops stale texture views held by warm spare layer targets after an atlas/outline shrink
    /// during `trim_unused`, without changing `t.binding` or `layers.binds`, so the old oversized
    /// texture is released immediately rather than pinned by parked spares.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rebind_spare_targets_for_shrink(&mut self, device: &wgpu::Device) {
        let layers = &mut self.layers;
        let (layout, globals, outlines, atlas, sampler, slabs) = (
            &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.image_sampler, &layers.slabs,
        );
        for t in &mut layers.spare {
            t.base = slab::bind_group(
                device, layout, globals, outlines, atlas, atlas, sampler,
                slabs.projection_binding(t.slab_slot.index()),
            );
            t.composite = Self::bind_group(device, layout, globals, outlines, atlas, &t.texture, sampler, None);
            t.composite_parent = Some((0, 0));
            t.clear_bound_pages();
        }
    }

    /// Drops `LayerSlabs` once zero layer targets remain in any pool, or releases CPU upload
    /// scratch and shrinks oversized GPU slabs (4× hysteresis with 2× headroom), uploading
    /// surviving slab bytes and rebinding targets so the old slab buffers free immediately and
    /// an immediate `draw()` without another `prepare()` renders accurately.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_layer_slabs(&mut self) {
        if !self.layers.has_any_targets() {
            self.layers.slabs.clear();
            return;
        }
        let Some(staging) = self.uploads.staging.clone() else {
            self.layers.slabs.shrink_scratch(None);
            return;
        };
        let Some(device) = self.live_device_for_trim() else {
            self.layers.slabs.shrink_scratch(None);
            return;
        };
        let compacted = self.layers.compact_spare_slots();
        if self.layers.slabs.shrink_scratch(Some(&device)) {
            self.layers.slabs.upload_surviving(&staging);
            staging.submit();
            self.rebind_stale_slab_targets(&device);
            self.rebind_active_composites(&device);
            self.refresh_layer_bindings(&device);
        } else if compacted {
            self.rebind_stale_slab_targets(&device);
            self.rebind_active_composites(&device);
        }
    }

    /// Rebinds every live and parked target whose `base`, page, or parented-`composite` bind
    /// groups still reference a pre-growth projection slab buffer so the old slab frees at once.
    pub fn rebind_stale_slab_targets(&mut self, device: &wgpu::Device) {
        let slab_gen = self.layers.slabs.generation();
        let layers = &mut self.layers;
        let (layout, globals, outlines, atlas, sampler, slabs) = (
            &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.image_sampler, &layers.slabs,
        );
        for t in layers
            .targets
            .iter_mut()
            .flatten()
            .chain(&mut layers.retained)
            .chain(&mut layers.spare)
            .chain(layers.tiled.all_targets_mut())
            .chain(layers.scroll_fade_blur.all_targets_mut())
        {
            if t.slab_gen == slab_gen { continue; }
            t.base = slab::bind_group(
                device, layout, globals, outlines, atlas, atlas, sampler,
                slabs.projection_binding(t.slab_slot.index()),
            );
            if t.composite_parent.is_some() {
                t.composite = Self::bind_group(
                    device, layout, globals, outlines, atlas, &t.texture, sampler, None,
                );
                t.composite_parent = Some((0, 0));
                t.composite_slab_gen = slab_gen;
            }
            t.clear_bound_pages();
            t.slab_gen = slab_gen;
        }
    }

    /// Binds `t` to the atlas and outline texture this frame draws with, if it was made or parked
    /// against an earlier generation.
    pub fn rebind_if_stale(&mut self, device: &wgpu::Device, t: &mut Target) {
        let generation = self.layers.bindings;
        if t.binding == generation { return; }
        let slab_gen = self.layers.slabs.generation();
        rebind_target(
            device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.image_sampler,
            &self.layers.slabs, t, generation, slab_gen,
        );
        self.layers.slabs.invalidate_slot(t.slab_slot.index());
        #[cfg(any(test, feature = "test-hooks"))]
        { self.layers.binds += 1; }
    }

    /// Synchronizes each live layer target's image and secondary glyph bind groups against the
    /// exact pages recorded in `needed_images` / `needed_glyphs` and their per-page texture
    /// versions.
    ///
    /// - Drops any binding whose backing texture changed, was cleared/truncated, or is no longer
    ///   drawn by the target.
    /// - Creates bind groups only for needed pages that are currently live and unbound.
    /// - Leaves unaffected targets untouched when an unrelated image or glyph page changes.
    pub fn refresh_layer_bindings(&mut self, device: &wgpu::Device) {
        let layers = &mut self.layers;
        let pb = &mut layers.page_bindings;
        let slabs = &layers.slabs;
        debug_assert_eq!(pb.image_versions.len(), self.images.len());
        debug_assert_eq!(pb.glyph_versions.len(), self.atlas_pages.len());
        let outlines = self.uber.outlines();
        #[cfg(any(test, feature = "test-hooks"))]
        let mut page_binds = 0u64;
        for t in layers.targets.iter_mut().flatten().chain(layers.tiled.active_targets_mut()).chain(layers.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.images, &mut t.bound_images, &pb.image_versions, Some(&t.needed_images), &mut pb.image_bits);
            for &page in &t.needed_images {
                if t.images.get(page).is_some_and(Option::is_some) { continue; }
                let Some(Some((texture, _))) = self.images.get(page) else { continue };
                let ver = pb.image_versions[page];
                debug_assert_ne!(ver, 0, "live image page must have a non-zero version");
                if t.images.len() <= page {
                    t.images.resize_with(page + 1, || None);
                }
                t.images[page] = Some(slab::bind_group(
                    device, &self.bind_layout, &self.globals, outlines, &self.atlas, texture, &self.image_sampler,
                    slabs.projection_binding(t.slab_slot.index()),
                ));
                t.bound_images.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            drop_stale_slots(&mut t.glyphs, &mut t.bound_glyphs, &pb.glyph_versions, Some(&t.needed_glyphs), &mut pb.glyph_bits);
            for &page in &t.needed_glyphs {
                if t.glyphs.get(page).is_some_and(Option::is_some) { continue; }
                let Some((texture, _)) = self.atlas_pages.get(page) else { continue };
                let ver = pb.glyph_versions[page];
                debug_assert_ne!(ver, 0, "live glyph page must have a non-zero version");
                if t.glyphs.len() <= page {
                    t.glyphs.resize_with(page + 1, || None);
                }
                t.glyphs[page] = Some(slab::bind_group(
                    device, &self.bind_layout, &self.globals, outlines, texture, texture, &self.image_sampler,
                    slabs.projection_binding(t.slab_slot.index()),
                ));
                t.bound_glyphs.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            debug_assert!(t.images.len() <= self.images.len());
            debug_assert!(t.glyphs.len() <= self.atlas_pages.len());
        }
        #[cfg(any(test, feature = "test-hooks"))]
        { layers.page_binds += page_binds; }
    }
}

/// Drops bindings from `slots`/`bound` whose page version no longer matches `versions` or (when
/// `needed` is `Some`) whose page is no longer drawn, trimming trailing `None`s while preserving
/// heap capacity.
fn drop_stale_slots(
    slots: &mut Vec<Option<wgpu::BindGroup>>,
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
