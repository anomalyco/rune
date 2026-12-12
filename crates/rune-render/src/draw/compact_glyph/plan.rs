use super::super::classify::{COMPACT_MAX_STYLES, GlyphStyleKey, classify_glyph_instance};
use super::{
    CompactGlyphInstance, CompactGlyphRun, CompactGlyphStyle, KIND_GLYPH_BITS, KIND_LAYER_BITS,
    KIND_LAYER_END_BITS, MIN_COMPACT_GLYPH_RUN,
};
use crate::Instance;

/// Power-of-two open-addressed hash table capacity for deduplicating up to `COMPACT_MAX_STYLES`
/// (64) styles per uniform block (`<= 50%` load factor, 128 B on the stack).
const STYLE_HASH_SLOTS: usize = COMPACT_MAX_STYLES * 2;
const STYLE_HASH_MASK: usize = STYLE_HASH_SLOTS - 1;
const EMPTY_SLOT: u8 = u8::MAX;

const _: () = {
    assert!(STYLE_HASH_SLOTS.is_power_of_two());
    assert!(COMPACT_MAX_STYLES < EMPTY_SLOT as usize);
};

#[inline]
fn hash_style_key(key: &GlyphStyleKey) -> usize {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let pack = |a: u32, b: u32| (u64::from(a) << 32) | u64::from(b);
    let mut h = pack(key.fill[0], key.fill[1]).wrapping_mul(K);
    h = (h.rotate_left(5) ^ pack(key.fill[2], key.fill[3])).wrapping_mul(K);
    h = (h.rotate_left(5) ^ pack(key.clip[0], key.clip[1])).wrapping_mul(K);
    h = (h.rotate_left(5) ^ pack(key.clip[2], key.clip[3])).wrapping_mul(K);
    h = (h.rotate_left(5) ^ pack(key.fade[0], key.fade[1])).wrapping_mul(K);
    h = (h.rotate_left(5) ^ pack(key.fade[2], key.fade[3])).wrapping_mul(K);
    h = (h.rotate_left(5) ^ u64::from(key.gamma)).wrapping_mul(K);
    ((h ^ (h >> 32)) as usize) & STYLE_HASH_MASK
}

/// Zero-allocation stack index over one 64-entry `CompactStyleBlock` combining a 1-slot MRU fast
/// path with a 128-entry open-addressed hash table (eliminating the linear 64-entry scan).
struct StyleBlockTable {
    keys: [GlyphStyleKey; COMPACT_MAX_STYLES],
    hash: [u8; STYLE_HASH_SLOTS],
    len: usize,
    mru: u8,
}

impl StyleBlockTable {
    #[inline]
    fn new() -> Self {
        Self {
            keys: [GlyphStyleKey::ZERO; COMPACT_MAX_STYLES],
            hash: [EMPTY_SLOT; STYLE_HASH_SLOTS],
            len: 0,
            mru: EMPTY_SLOT,
        }
    }

    fn from_styles(styles: &[CompactGlyphStyle]) -> Self {
        let mut table = Self::new();
        for style in styles.iter().take(COMPACT_MAX_STYLES) {
            let key = style.to_key();
            let _ = table.insert_unchecked(key);
        }
        table
    }

    #[inline]
    fn reset(&mut self) {
        self.hash.fill(EMPTY_SLOT);
        self.len = 0;
        self.mru = EMPTY_SLOT;
    }

    #[inline]
    fn find(&mut self, key: GlyphStyleKey) -> Option<u32> {
        let mru = self.mru as usize;
        if mru < self.len && self.keys[mru] == key {
            return Some(mru as u32);
        }
        let mut slot = hash_style_key(&key);
        loop {
            let entry = self.hash[slot];
            if entry == EMPTY_SLOT {
                return None;
            }
            let idx = entry as usize;
            if self.keys[idx] == key {
                self.mru = entry;
                return Some(idx as u32);
            }
            slot = (slot + 1) & STYLE_HASH_MASK;
        }
    }

    #[inline]
    fn insert_unchecked(&mut self, key: GlyphStyleKey) -> u32 {
        let idx = self.len;
        self.keys[idx] = key;
        self.len += 1;
        let idx_u8 = idx as u8;
        self.mru = idx_u8;
        let mut slot = hash_style_key(&key);
        while self.hash[slot] != EMPTY_SLOT {
            slot = (slot + 1) & STYLE_HASH_MASK;
        }
        self.hash[slot] = idx_u8;
        idx as u32
    }
}

/// Explicit LCD-eligibility sync basis recorded when a [`CompactGlyphPlan`] was last evaluated
/// for the current instance stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactSyncBasis {
    /// Plan has not yet been evaluated against the current stream (initial, cleared, or forgotten).
    #[default]
    Unset,
    /// Plan was evaluated under `(effective_lcd, lcd_pipeline_built)`.
    Evaluated {
        effective_lcd: bool,
        lcd_pipeline_built: bool,
    },
}

/// Pure CPU planner & packer for one frame's `24 B` compact gray and LCD atlas glyph stream.
#[derive(Default, Debug)]
pub struct CompactGlyphPlan {
    pub runs: Vec<CompactGlyphRun>,
    pub glyphs: Vec<CompactGlyphInstance>,
    pub styles: Vec<CompactGlyphStyle>,
    pub style_blocks: u32,
    /// Per-run style count (`1..=COMPACT_MAX_STYLES`) in `run.style_block` immediately after
    /// `runs[i]` was committed, enabling O(log R) prefix retention in [`Self::pack_from_with_lcd`].
    run_block_lens: Vec<u8>,
    /// Reusable per-candidate classified style keys populated once in `pack_tail` and consumed
    /// directly by `flush_candidate` (eliminating double `classify_glyph_instance` per glyph).
    cand_keys: Vec<GlyphStyleKey>,
    /// Length of the `instances` slice from which this plan was packed (`0` when cleared).
    packed_len: usize,
    /// Whether this plan was packed with LCD atlas runs admitted.
    packed_allow_lcd: bool,
    /// Whether `self.runs` contains any `is_lcd == true` run.
    has_lcd_runs: bool,
    /// Sync basis recorded by `prepare_compact_glyphs` so unchanged gray-only or short-LCD
    /// frames do not repack on every frame while `lcd_pipeline` stays `Unbuilt`.
    sync_basis: CompactSyncBasis,
}

impl CompactGlyphPlan {
    pub fn clear(&mut self) {
        self.runs.clear();
        self.run_block_lens.clear();
        self.glyphs.clear();
        self.styles.clear();
        self.cand_keys.clear();
        self.style_blocks = 0;
        self.packed_len = 0;
        self.packed_allow_lcd = false;
        self.has_lcd_runs = false;
        self.sync_basis = CompactSyncBasis::Unset;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    #[inline]
    pub const fn packed_allow_lcd(&self) -> bool {
        self.packed_allow_lcd
    }

    #[inline]
    pub const fn has_lcd_runs(&self) -> bool {
        self.has_lcd_runs
    }

    #[inline]
    pub const fn sync_basis(&self) -> CompactSyncBasis {
        self.sync_basis
    }

    #[inline]
    pub fn note_sync_basis(&mut self, effective_lcd: bool, lcd_pipeline_built: bool) {
        self.sync_basis = CompactSyncBasis::Evaluated {
            effective_lcd,
            lcd_pipeline_built,
        };
    }

    #[inline]
    pub const fn matches_sync_basis(&self, effective_lcd: bool, lcd_pipeline_built: bool) -> bool {
        matches!(
            self.sync_basis,
            CompactSyncBasis::Evaluated {
                effective_lcd: e,
                lcd_pipeline_built: b,
            } if e == effective_lcd && b == lcd_pipeline_built
        )
    }

    /// Scans `instances` in a single pass and packs every root-level (`layer_depth == 0`)
    /// contiguous run of `>= MIN_COMPACT_GLYPH_RUN` eligible gray glyphs on the same atlas page.
    /// Reuses existing `Vec` capacities across frames.
    pub fn pack(&mut self, instances: &[Instance]) {
        self.pack_with_lcd(instances, false);
    }

    /// Scans `instances` in a single pass and packs every root-level (`layer_depth == 0`)
    /// contiguous run of `>= MIN_COMPACT_GLYPH_RUN` eligible gray (and, when `allow_lcd` is true,
    /// subpixel LCD atlas) glyphs on the same atlas page. Reuses existing `Vec` capacities.
    pub fn pack_with_lcd(&mut self, instances: &[Instance], allow_lcd: bool) {
        self.clear();
        self.packed_len = instances.len();
        self.packed_allow_lcd = allow_lcd;
        if instances.len() < MIN_COMPACT_GLYPH_RUN {
            return;
        }
        self.pack_tail(instances, 0, StyleBlockTable::new(), 0, allow_lcd);
    }

    /// Incrementally re-packs `instances` from the last committed run strictly before
    /// `first_dirty` (`run.wide_end < first_dirty`), preserving `self.packed_allow_lcd`.
    pub fn pack_from(&mut self, instances: &[Instance], first_dirty: usize) -> usize {
        self.pack_from_with_lcd(instances, first_dirty, self.packed_allow_lcd)
    }

    /// Incrementally re-packs `instances` under `allow_lcd` from the last committed run strictly
    /// before `first_dirty`, retaining the unchanged prefix of `runs`, `glyphs`, and `styles`
    /// with bit-identical output to a fresh [`Self::pack_with_lcd`].
    ///
    /// Returns the number of leading `CompactGlyphInstance`s in `self.glyphs` retained unchanged
    /// from the previous plan (`0` when a full repack ran).
    pub fn pack_from_with_lcd(
        &mut self,
        instances: &[Instance],
        first_dirty: usize,
        allow_lcd: bool,
    ) -> usize {
        if instances.len() < MIN_COMPACT_GLYPH_RUN {
            self.clear();
            self.packed_len = instances.len();
            self.packed_allow_lcd = allow_lcd;
            return 0;
        }
        if allow_lcd != self.packed_allow_lcd {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }
        let effective_dirty = first_dirty.min(self.packed_len).min(instances.len());
        // Only runs strictly before `effective_dirty` are immune to boundary merges or style
        // absorption with a changed instance at `effective_dirty`.
        let keep_runs = if effective_dirty == 0 || self.runs.len() != self.run_block_lens.len() {
            0
        } else {
            self.runs
                .partition_point(|r| (r.wide_end as usize) < effective_dirty)
        };
        if keep_runs == 0 {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }

        let last_kept = self.runs[keep_runs - 1];
        let retained_glyphs = (last_kept.compact_start as usize) + (last_kept.len() as usize);
        let cur_block = last_kept.style_block;
        let block_len = self.run_block_lens[keep_runs - 1] as usize;
        let block_base = (cur_block as usize) * COMPACT_MAX_STYLES;
        let kept_styles = block_base + block_len;
        let resume_at = last_kept.wide_end as usize;

        if retained_glyphs > self.glyphs.len()
            || block_len > COMPACT_MAX_STYLES
            || kept_styles > self.styles.len()
            || resume_at > instances.len()
        {
            self.pack_with_lcd(instances, allow_lcd);
            return 0;
        }

        self.runs.truncate(keep_runs);
        self.run_block_lens.truncate(keep_runs);
        self.glyphs.truncate(retained_glyphs);
        self.styles.truncate(kept_styles);
        self.has_lcd_runs = self.runs.iter().any(|r| r.is_lcd);

        let table = StyleBlockTable::from_styles(&self.styles[block_base..kept_styles]);

        // Every committed `CompactGlyphRun` ends at `layer_depth == 0`, so resuming from
        // `last_kept.wide_end` replays any `Layer`/`LayerEnd` or `< MIN_COMPACT_GLYPH_RUN` tail
        // in `[last_kept.wide_end..effective_dirty]` identically to a fresh `pack_with_lcd`.
        self.pack_tail(instances, resume_at, table, cur_block, allow_lcd);
        self.packed_len = instances.len();
        self.packed_allow_lcd = allow_lcd;
        retained_glyphs
    }

    fn pack_tail(
        &mut self,
        instances: &[Instance],
        start_idx: usize,
        mut table: StyleBlockTable,
        mut cur_block: u32,
        allow_lcd: bool,
    ) {
        let mut cand_keys = std::mem::take(&mut self.cand_keys);
        cand_keys.clear();
        let mut layer_depth = 0u32;
        let mut cand_start = 0usize;
        let mut cand_page = 0u32;
        let mut cand_is_lcd = false;

        for (rel, inst) in instances[start_idx..].iter().enumerate() {
            let idx = start_idx + rel;
            let bits = inst.params[1].to_bits();
            if bits == KIND_LAYER_BITS {
                if !cand_keys.is_empty() {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                }
                layer_depth = layer_depth.saturating_add(1);
                continue;
            }
            if bits == KIND_LAYER_END_BITS {
                if !cand_keys.is_empty() {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                }
                layer_depth = layer_depth.saturating_sub(1);
                continue;
            }
            if layer_depth > 0 {
                continue;
            }
            if bits == KIND_GLYPH_BITS
                && let Some((key, is_lcd)) =
                    classify_glyph_instance(inst, None).eligible_style(allow_lcd)
            {
                let page = inst.params[2] as u32;
                if cand_keys.is_empty() {
                    cand_start = idx;
                    cand_page = page;
                    cand_is_lcd = is_lcd;
                    cand_keys.push(key);
                } else if cand_page == page && cand_is_lcd == is_lcd {
                    cand_keys.push(key);
                } else {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        &cand_keys,
                        cand_page,
                        cand_is_lcd,
                        &mut table,
                        &mut cur_block,
                    );
                    cand_keys.clear();
                    cand_start = idx;
                    cand_page = page;
                    cand_is_lcd = is_lcd;
                    cand_keys.push(key);
                }
            } else if !cand_keys.is_empty() {
                self.flush_candidate(
                    instances,
                    cand_start,
                    &cand_keys,
                    cand_page,
                    cand_is_lcd,
                    &mut table,
                    &mut cur_block,
                );
                cand_keys.clear();
            }
        }
        if !cand_keys.is_empty() {
            self.flush_candidate(
                instances,
                cand_start,
                &cand_keys,
                cand_page,
                cand_is_lcd,
                &mut table,
                &mut cur_block,
            );
            cand_keys.clear();
        }
        self.cand_keys = cand_keys;
        self.style_blocks = if self.runs.is_empty() {
            self.styles.clear();
            0
        } else {
            cur_block + 1
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_candidate(
        &mut self,
        instances: &[Instance],
        start: usize,
        cand_keys: &[GlyphStyleKey],
        page: u32,
        is_lcd: bool,
        table: &mut StyleBlockTable,
        cur_block: &mut u32,
    ) {
        let len = cand_keys.len();
        if len < MIN_COMPACT_GLYPH_RUN {
            return;
        }
        let mut rel_pos = 0usize;
        while len - rel_pos >= MIN_COMPACT_GLYPH_RUN {
            let saved_glyphs = self.glyphs.len();
            let saved_styles = self.styles.len();
            let saved_block_len = table.len;
            let mut packed = 0usize;
            let mut run_unfaded = true;
            for (&key, inst) in cand_keys[rel_pos..]
                .iter()
                .zip(&instances[start + rel_pos..start + len])
            {
                let style_idx = if let Some(found) = table.find(key) {
                    found
                } else if table.len < COMPACT_MAX_STYLES {
                    let idx = table.insert_unchecked(key);
                    self.styles.push(CompactGlyphStyle::from_key(key));
                    idx
                } else {
                    break;
                };
                run_unfaded &= key.fade == [0; 4];
                self.glyphs.push(CompactGlyphInstance {
                    rect: inst.rect,
                    uv_origin: [inst.uv[0] as u16, inst.uv[1] as u16],
                    style_index: style_idx,
                });
                packed += 1;
            }
            let wide_pos = start + rel_pos;
            if packed == len - rel_pos {
                self.runs.push(CompactGlyphRun {
                    wide_start: wide_pos as u32,
                    wide_end: (start + len) as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                    is_lcd,
                    unfaded: run_unfaded,
                });
                self.run_block_lens.push(table.len as u8);
                self.has_lcd_runs |= is_lcd;
                break;
            }
            if packed >= MIN_COMPACT_GLYPH_RUN {
                self.runs.push(CompactGlyphRun {
                    wide_start: wide_pos as u32,
                    wide_end: (wide_pos + packed) as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                    is_lcd,
                    unfaded: run_unfaded,
                });
                self.run_block_lens.push(table.len as u8);
                self.has_lcd_runs |= is_lcd;
                rel_pos += packed;
                if len - rel_pos >= MIN_COMPACT_GLYPH_RUN {
                    let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                    self.styles.resize(next_base, CompactGlyphStyle::default());
                    *cur_block += 1;
                    table.reset();
                } else {
                    break;
                }
            } else if saved_block_len > 0 {
                // Current block had too few free style slots left for this run: roll back and
                // open a fresh 64-style block so the whole run packs cleanly.
                self.glyphs.truncate(saved_glyphs);
                self.styles.truncate(saved_styles);
                let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                self.styles.resize(next_base, CompactGlyphStyle::default());
                *cur_block += 1;
                table.reset();
            } else {
                self.glyphs.truncate(saved_glyphs);
                self.styles.truncate(saved_styles);
                break;
            }
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.runs.capacity() * std::mem::size_of::<CompactGlyphRun>()
            + self.run_block_lens.capacity() * std::mem::size_of::<u8>()
            + self.glyphs.capacity() * std::mem::size_of::<CompactGlyphInstance>()
            + self.styles.capacity() * std::mem::size_of::<CompactGlyphStyle>()
            + self.cand_keys.capacity() * std::mem::size_of::<GlyphStyleKey>()
    }

    pub fn shrink_oversized(&mut self) {
        let r_target = self.runs.len().max(16);
        if self.runs.capacity() > r_target.saturating_mul(2) {
            self.runs.shrink_to(r_target);
        }
        let b_target = self.run_block_lens.len().max(16);
        if self.run_block_lens.capacity() > b_target.saturating_mul(2) {
            self.run_block_lens.shrink_to(b_target);
        }
        let g_target = self.glyphs.len().max(256);
        if self.glyphs.capacity() > g_target.saturating_mul(2) {
            self.glyphs.shrink_to(g_target);
        }
        let s_target = self.styles.len().max(COMPACT_MAX_STYLES);
        if self.styles.capacity() > s_target.saturating_mul(2) {
            self.styles.shrink_to(s_target);
        }
        if self.cand_keys.capacity() > 512 {
            self.cand_keys.shrink_to(256);
        }
    }
}
