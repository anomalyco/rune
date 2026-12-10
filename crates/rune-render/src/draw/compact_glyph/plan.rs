use super::super::classify::{
    COMPACT_MAX_STYLES, GlyphInstanceClass, GlyphStyleKey, classify_glyph_instance,
};
use super::{
    CompactGlyphInstance, CompactGlyphRun, CompactGlyphStyle, KIND_GLYPH_BITS, KIND_LAYER_BITS,
    KIND_LAYER_END_BITS, MIN_COMPACT_GLYPH_RUN,
};
use crate::Instance;

/// Pure CPU planner & packer for one frame's `24 B` compact gray-glyph stream.
#[derive(Default, Debug)]
pub struct CompactGlyphPlan {
    pub runs: Vec<CompactGlyphRun>,
    pub glyphs: Vec<CompactGlyphInstance>,
    pub styles: Vec<CompactGlyphStyle>,
    pub style_blocks: u32,
    /// Per-run style count (`1..=COMPACT_MAX_STYLES`) in `run.style_block` immediately after
    /// `runs[i]` was committed, enabling O(log R) prefix retention in [`Self::pack_from`].
    run_block_lens: Vec<u8>,
    /// Length of the `instances` slice from which this plan was packed (`0` when cleared).
    packed_len: usize,
}

impl CompactGlyphPlan {
    pub fn clear(&mut self) {
        self.runs.clear();
        self.run_block_lens.clear();
        self.glyphs.clear();
        self.styles.clear();
        self.style_blocks = 0;
        self.packed_len = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Scans `instances` in a single pass and packs every root-level (`layer_depth == 0`)
    /// contiguous run of `>= MIN_COMPACT_GLYPH_RUN` eligible gray glyphs on the same atlas page.
    /// Reuses existing `Vec` capacities across frames.
    pub fn pack(&mut self, instances: &[Instance]) {
        self.clear();
        self.packed_len = instances.len();
        if instances.len() < MIN_COMPACT_GLYPH_RUN {
            return;
        }
        self.pack_tail(
            instances,
            0,
            [GlyphStyleKey::ZERO; COMPACT_MAX_STYLES],
            0,
            0,
        );
    }

    /// Incrementally re-packs `instances` from the last committed run strictly before
    /// `first_dirty` (`run.wide_end < first_dirty`), retaining the unchanged prefix of `runs`,
    /// `glyphs`, and `styles` with bit-identical output to a fresh [`Self::pack`].
    ///
    /// Returns the number of leading `CompactGlyphInstance`s in `self.glyphs` retained unchanged
    /// from the previous plan (`0` when a full repack ran).
    pub fn pack_from(&mut self, instances: &[Instance], first_dirty: usize) -> usize {
        if instances.len() < MIN_COMPACT_GLYPH_RUN {
            self.clear();
            self.packed_len = instances.len();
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
            self.pack(instances);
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
            self.pack(instances);
            return 0;
        }

        self.runs.truncate(keep_runs);
        self.run_block_lens.truncate(keep_runs);
        self.glyphs.truncate(retained_glyphs);
        self.styles.truncate(kept_styles);

        let mut block_keys = [GlyphStyleKey::ZERO; COMPACT_MAX_STYLES];
        for (dst, style) in block_keys[..block_len]
            .iter_mut()
            .zip(&self.styles[block_base..kept_styles])
        {
            *dst = style.to_key();
        }

        // Every committed `CompactGlyphRun` ends at `layer_depth == 0`, so resuming from
        // `last_kept.wide_end` replays any `Layer`/`LayerEnd` or `< MIN_COMPACT_GLYPH_RUN` tail
        // in `[last_kept.wide_end..effective_dirty]` identically to a fresh `pack(instances)`.
        self.pack_tail(instances, resume_at, block_keys, block_len, cur_block);
        self.packed_len = instances.len();
        retained_glyphs
    }

    fn pack_tail(
        &mut self,
        instances: &[Instance],
        start_idx: usize,
        mut block_keys: [GlyphStyleKey; COMPACT_MAX_STYLES],
        mut block_len: usize,
        mut cur_block: u32,
    ) {
        let mut layer_depth = 0u32;
        let mut cand_start = 0usize;
        let mut cand_len = 0usize;
        let mut cand_page = 0u32;

        for (rel, inst) in instances[start_idx..].iter().enumerate() {
            let idx = start_idx + rel;
            let bits = inst.params[1].to_bits();
            if bits == KIND_LAYER_BITS {
                if cand_len > 0 {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        cand_len,
                        cand_page,
                        &mut block_keys,
                        &mut block_len,
                        &mut cur_block,
                    );
                    cand_len = 0;
                }
                layer_depth = layer_depth.saturating_add(1);
                continue;
            }
            if bits == KIND_LAYER_END_BITS {
                if cand_len > 0 {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        cand_len,
                        cand_page,
                        &mut block_keys,
                        &mut block_len,
                        &mut cur_block,
                    );
                    cand_len = 0;
                }
                layer_depth = layer_depth.saturating_sub(1);
                continue;
            }
            if layer_depth > 0 {
                continue;
            }
            if bits == KIND_GLYPH_BITS
                && matches!(
                    classify_glyph_instance(inst, None),
                    GlyphInstanceClass::EligibleGrayGlyph(_)
                )
            {
                let page = inst.params[2] as u32;
                if cand_len == 0 {
                    cand_start = idx;
                    cand_len = 1;
                    cand_page = page;
                } else if cand_page == page {
                    cand_len += 1;
                } else {
                    self.flush_candidate(
                        instances,
                        cand_start,
                        cand_len,
                        cand_page,
                        &mut block_keys,
                        &mut block_len,
                        &mut cur_block,
                    );
                    cand_start = idx;
                    cand_len = 1;
                    cand_page = page;
                }
            } else if cand_len > 0 {
                self.flush_candidate(
                    instances,
                    cand_start,
                    cand_len,
                    cand_page,
                    &mut block_keys,
                    &mut block_len,
                    &mut cur_block,
                );
                cand_len = 0;
            }
        }
        if cand_len > 0 {
            self.flush_candidate(
                instances,
                cand_start,
                cand_len,
                cand_page,
                &mut block_keys,
                &mut block_len,
                &mut cur_block,
            );
        }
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
        len: usize,
        page: u32,
        block_keys: &mut [GlyphStyleKey; COMPACT_MAX_STYLES],
        block_len: &mut usize,
        cur_block: &mut u32,
    ) {
        if len < MIN_COMPACT_GLYPH_RUN {
            return;
        }
        let end = start + len;
        let mut pos = start;
        while end - pos >= MIN_COMPACT_GLYPH_RUN {
            let saved_glyphs = self.glyphs.len();
            let saved_styles = self.styles.len();
            let saved_block_len = *block_len;
            let mut packed = 0usize;
            for inst in &instances[pos..end] {
                let GlyphInstanceClass::EligibleGrayGlyph(key) =
                    classify_glyph_instance(inst, Some(page))
                else {
                    break;
                };
                let style_idx = if *block_len > 0 && block_keys[*block_len - 1] == key {
                    (*block_len - 1) as u32
                } else if let Some(found) = block_keys[..*block_len].iter().position(|&k| k == key)
                {
                    found as u32
                } else if *block_len < COMPACT_MAX_STYLES {
                    let idx = *block_len;
                    block_keys[idx] = key;
                    *block_len += 1;
                    self.styles.push(CompactGlyphStyle::from_key(key));
                    idx as u32
                } else {
                    break;
                };
                self.glyphs.push(CompactGlyphInstance {
                    rect: inst.rect,
                    uv_origin: [inst.uv[0] as u16, inst.uv[1] as u16],
                    style_index: style_idx,
                });
                packed += 1;
            }
            if packed == end - pos {
                self.runs.push(CompactGlyphRun {
                    wide_start: pos as u32,
                    wide_end: end as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                });
                self.run_block_lens.push(*block_len as u8);
                break;
            }
            if packed >= MIN_COMPACT_GLYPH_RUN {
                self.runs.push(CompactGlyphRun {
                    wide_start: pos as u32,
                    wide_end: (pos + packed) as u32,
                    compact_start: saved_glyphs as u32,
                    style_block: *cur_block,
                    page,
                });
                self.run_block_lens.push(*block_len as u8);
                pos += packed;
                if end - pos >= MIN_COMPACT_GLYPH_RUN {
                    let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                    self.styles.resize(next_base, CompactGlyphStyle::default());
                    *cur_block += 1;
                    *block_len = 0;
                } else {
                    break;
                }
            } else if saved_block_len > 0 {
                // Current block had too few free style slots left for this run: roll back and
                // open a fresh 64-style block so the whole run packs cleanly.
                self.glyphs.truncate(saved_glyphs);
                self.styles.truncate(saved_styles);
                *block_len = saved_block_len;
                let next_base = ((*cur_block as usize) + 1) * COMPACT_MAX_STYLES;
                self.styles.resize(next_base, CompactGlyphStyle::default());
                *cur_block += 1;
                *block_len = 0;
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
    }

    #[cfg(not(target_arch = "wasm32"))]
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
    }
}
