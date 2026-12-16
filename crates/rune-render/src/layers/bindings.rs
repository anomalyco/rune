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

mod rebind;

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
    /// Sorted content tags of live atlas slots uploaded to each GPU page in `Renderer::images`,
    /// preventing custom element shaders from sampling a reused or new slot before `upload_images`.
    uploaded_image_slots: Vec<Vec<(u64, u64)>>,
    /// Monotonic version for each slot in `Renderer::atlas_pages` (always `>= 1`).
    glyph_versions: Vec<u64>,
    /// Strictly increasing version allocator (starts at `1`; `0` means absent/unbound).
    next_version: u64,
    /// Monotonic counter bumped whenever any image page bind/content version mutates or clears.
    image_mutation_gen: u64,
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
            uploaded_image_slots: Vec::new(),
            glyph_versions: Vec::new(),
            next_version: 1,
            image_mutation_gen: 0,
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

    #[inline]
    pub fn image_versions(&self) -> &[u64] {
        &self.image_versions
    }

    /// Monotonic content version for image atlas `page` (`0` when absent/unbound).
    #[inline]
    pub fn image_content_version(&self, page: usize) -> u64 {
        self.image_content_versions.get(page).copied().unwrap_or(0)
    }

    /// Monotonic bind/structural version for image atlas `page` (`0` when absent/unbound).
    #[inline]
    pub fn image_bind_version(&self, page: usize) -> u64 {
        self.image_versions.get(page).copied().unwrap_or(0)
    }

    /// Monotonic counter advanced on every image page upload, rebind, or clear.
    #[inline]
    pub fn image_mutation_gen(&self) -> u64 {
        self.image_mutation_gen
    }

    #[inline]
    fn bump_image_mutation(&mut self) {
        self.image_mutation_gen = self.image_mutation_gen.wrapping_add(1);
    }

    /// Whether `tag` (`ElementShaderTexture::content_tag`) has actually been uploaded to GPU
    /// atlas `page`. Returns `false` for reused or newly placed slots before `upload_images`.
    #[inline]
    pub fn is_image_slot_uploaded(&self, page: usize, tag: (u64, u64)) -> bool {
        self.uploaded_image_slots
            .get(page)
            .is_some_and(|slots| slots.binary_search(&tag).is_ok())
    }

    /// Records the live slot content tags currently uploaded on `page`.
    pub fn sync_uploaded_image_slots(&mut self, page: usize, images: &rune_image::pixels::ImageAtlas) {
        if self.uploaded_image_slots.len() <= page {
            self.uploaded_image_slots.resize_with(page + 1, Vec::new);
        }
        let slots = &mut self.uploaded_image_slots[page];
        images.collect_page_slot_tags(page, slots);
        rune_core::sort::small_sort_unstable_by(slots, |a, b| a < b);
        slots.dedup();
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
    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
        if let Some(sh) = &mut self.shader {
            sh.clear_image_bindings();
        }
    }
}

impl Layers {
    pub fn resize_image_versions(&mut self, len: usize) {
        self.page_bindings.image_versions.resize(len, 0);
        self.page_bindings.image_content_versions.resize(len, 0);
        self.page_bindings.uploaded_image_slots.resize_with(len, Vec::new);
    }

    pub fn clear_image_version(&mut self, index: usize) {
        self.page_bindings.image_versions[index] = 0;
        self.page_bindings.bump_image_mutation();
        if let Some(slots) = self.page_bindings.uploaded_image_slots.get_mut(index) {
            slots.clear();
        }
        self.bump_image_structural_gen_only();
    }

    pub fn sync_uploaded_image_slots(&mut self, page: usize, images: &rune_image::pixels::ImageAtlas) {
        self.page_bindings.sync_uploaded_image_slots(page, images);
    }

    /// Advances the per-page bind-group version for `index` and bumps `image_structural_gen`
    /// (fail-closed default whenever an existing page slot is replaced with a different allocation,
    /// format, or dimensions).
    pub fn bump_image_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
        self.bump_image_structural_gen_only();
    }

    /// Advances the per-page bind-group version for `index` without bumping
    /// `image_structural_gen`, reserved strictly for proven UV-preserving texture refreshes:
    /// newly appended pages (`index >= old_len`), append-only shelf height growth (`0..old_h`
    /// texel UVs preserved on `Rgba8UnormSrgb` with identical width), and same-allocation
    /// `PageTextureRing` spare rotations.
    pub fn bump_image_version_preserving_uvs(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
    }

    pub fn bump_all_image_content_versions(&mut self) {
        self.page_bindings.bump_image_mutation();
        for index in 0..self.page_bindings.image_content_versions.len() {
            self.page_bindings.image_content_versions[index] = self.page_bindings.alloc_version();
        }
    }

    /// Bumps the content version for image atlas `page` and invalidates only isolated targets that
    /// actually sampled `page` (plus `scroll_fade_blur`), leaving layers on other pages reusable.
    pub fn bump_image_page_content(&mut self, page: usize) {
        let v = self.page_bindings.alloc_version();
        if let Some(slot) = self.page_bindings.image_content_versions.get_mut(page) { *slot = v; }
        self.page_bindings.bump_image_mutation();
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
        if let Some(h) = super::hooks::get() {
            (h.bump_image_page_content_targets)(self, page);
        }
    }

    pub(crate) fn bump_image_page_content_targets_impl(&mut self, page: usize) {
        let bit = 1u64 << page.min(63);
        for t in self.targets.iter_mut().flatten() {
            if (t.rendered_image_mask & bit) != 0 { t.invalidate_render_reuse(); }
        }
        self.scroll_fade_blur.invalidate_image_reuse();
        self.blur_atlas.invalidate_image_page(page);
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
    #[inline]
    pub fn invalidate_caches_for_image_page(&mut self, page: usize) {
        if let Some(h) = super::hooks::get() {
            (h.invalidate_caches_for_image_page)(self, page);
        }
    }

    pub(crate) fn invalidate_caches_for_image_page_impl(&mut self, page: usize) {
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
    #[inline]
    pub fn prune_stale_image_bindings(&mut self) {
        if let Some(h) = super::hooks::get() {
            (h.prune_stale_image_bindings)(self);
        }
    }

    pub(crate) fn prune_stale_image_bindings_impl(&mut self) {
        let pb = &mut self.page_bindings;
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
    pub fn prune_stale_glyph_bindings(&mut self) {
        if let Some(h) = super::hooks::get() {
            (h.prune_stale_glyph_bindings)(self);
        }
    }

    pub(crate) fn prune_stale_glyph_bindings_impl(&mut self) {
        let pb = &mut self.page_bindings;
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.glyphs, &mut t.bound_glyphs, &pb.glyph_versions, None, &mut pb.glyph_bits);
        }
        for page in &mut self.blur_atlas.pages {
            drop_stale_slots(&mut page.capture.glyphs, &mut page.capture.bound_glyphs, &pb.glyph_versions, None, &mut pb.glyph_bits);
        }
    }

    pub fn clear_images(&mut self) {
        self.page_bindings.image_versions.clear();
        self.page_bindings.image_content_versions.clear();
        self.page_bindings.uploaded_image_slots.clear();
        self.page_bindings.bump_image_mutation();
        if let Some(h) = super::hooks::get() {
            (h.clear_images_targets)(self);
        }
    }

    pub(crate) fn clear_images_targets_impl(&mut self) {
        let _ = self.tiled.evict_image_backed_active(None);
        self.tiled.retained.retain(|rt| rt.target.cached_images.is_empty());
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare).chain(self.tiled.all_targets_mut()).chain(self.scroll_fade_blur.all_targets_mut()) {
            t.clear_bound_images();
            if !t.cached_images.is_empty() {
                t.cache = None;
                t.cached_images.clear();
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
    /// `Disposition::Render` target's own pass (descending into `Disposition::Inline` children,
    /// recording leaf images for `Disposition::InlineCutout` children, and skipping `Render`,
    /// `Cached`, and `Skip` subtrees). Clears `needed_*` for `Cached` targets.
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
                    Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. } | Disposition::Skip => {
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

/// Binds `t` to the frame's atlas and outline texture, and to `generation`: its base bind group
/// here, its composite and needed image/glyph pages at the next `refresh_layer_bindings`.
#[allow(clippy::too_many_arguments)]
pub fn rebind_target(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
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
