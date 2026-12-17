//! Per-page monotonic texture version tables and reusable planning scratch shared between
//! `layers_core` and the offscreen layer compositor.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]

/// Scratch capacity kept warm when `plan.len()` falls after a burst.
const WARM_SKIP: usize = 32;

/// Reusable bitset for O(1) page deduplication and membership checks with zero steady-state
/// heap allocations.
#[derive(Default)]
pub(crate) struct PageBits {
    pub(crate) words: Vec<u64>,
}

impl PageBits {
    /// Marks `bit` set and returns `true` if it transitioned from 0 to 1.
    #[inline]
    pub(crate) fn insert(&mut self, bit: usize) -> bool {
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
    pub(crate) fn contains(&self, bit: usize) -> bool {
        self.words
            .get(bit >> 6)
            .is_some_and(|w| (*w & (1u64 << (bit & 63))) != 0)
    }

    /// Clears only the words touched by `set`, keeping capacity and staying O(|set|).
    #[inline]
    pub(crate) fn clear_listed(&mut self, set: &[usize]) {
        for &bit in set {
            if let Some(w) = self.words.get_mut(bit >> 6) {
                *w = 0;
            }
        }
    }
}

/// Per-page monotonic version tables and reusable planning scratch.
pub struct PageBindings {
    /// Monotonic version for each slot in `Renderer::images` (`0` when `None`).
    pub(crate) image_versions: Vec<u64>,
    /// Monotonic content version for each slot in `Renderer::images` (bumped on recreate or rect
    /// upload of that specific page, so unrelated page uploads never invalidate other layers).
    pub(crate) image_content_versions: Vec<u64>,
    /// Sorted content tags of live atlas slots uploaded to each GPU page in `Renderer::images`,
    /// preventing custom element shaders from sampling a reused or new slot before `upload_images`.
    pub(crate) uploaded_image_slots: Vec<Vec<(u64, u64)>>,
    /// Monotonic version for each slot in `Renderer::atlas_pages` (always `>= 1`).
    pub(crate) glyph_versions: Vec<u64>,
    /// Strictly increasing version allocator (starts at `1`; `0` means absent/unbound).
    next_version: u64,
    /// Monotonic counter bumped whenever any image page bind/content version mutates or clears.
    image_mutation_gen: u64,
    /// Pre-order subtree skip table (`skip_to[i]` = first plan index after layer `i`'s subtree).
    pub(crate) skip_to: Vec<usize>,
    /// Reusable deduplication / membership scratch for image page indices.
    pub(crate) image_bits: PageBits,
    /// Reusable deduplication / membership scratch for secondary glyph page indices.
    pub(crate) glyph_bits: PageBits,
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
    pub(crate) fn alloc_version(&mut self) -> u64 {
        let v = self.next_version;
        self.next_version = self
            .next_version
            .checked_add(1)
            .expect("page version overflow");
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

    /// Computes `skip_to[i]` for every pre-order layer range `(begin, end)` in O(len).
    pub(crate) fn build_skip_table_from_ranges(
        &mut self,
        len: usize,
        range_at: impl Fn(usize) -> (u32, u32),
    ) {
        self.skip_to.resize(len, 0);
        for i in (0..len).rev() {
            let mut next = i + 1;
            let end = range_at(i).1;
            while next < len && range_at(next).0 <= end {
                next = self.skip_to[next];
            }
            self.skip_to[i] = next;
        }
    }

    /// Hash of per-page content versions in `mask` (`0` when empty; mixes `global_image_gen` for page `>= 63`).
    #[inline]
    pub fn image_content_hash(&self, mask: u64, global_image_gen: u64) -> u64 {
        if mask == 0 {
            return 0;
        }
        let (mut h, mut bits) = (0xcbf2_9ce4_8422_2325u64 ^ mask, mask & !(1u64 << 63));
        while bits != 0 {
            let page = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let ver = self.image_content_versions.get(page).copied().unwrap_or(0);
            h = ((h ^ (page as u64)).wrapping_mul(0x0000_0100_0000_01b3) ^ ver)
                .wrapping_mul(0x0000_0100_0000_01b3);
        }
        if (mask & (1u64 << 63)) != 0 {
            h = (h ^ global_image_gen).wrapping_mul(0x0000_0100_0000_01b3);
        }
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
    pub(crate) fn bump_image_mutation(&mut self) {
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
    pub fn sync_uploaded_image_slots(
        &mut self,
        page: usize,
        images: &rune_image::pixels::ImageAtlas,
    ) {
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
        [
            self.skip_to.capacity(),
            self.image_bits.words.capacity(),
            self.glyph_bits.words.capacity(),
        ]
    }
}