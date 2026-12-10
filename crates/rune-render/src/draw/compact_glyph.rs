#![forbid(unsafe_code)]
//! Phase 2 `24 B` compact gray-glyph GPU stream (`128 B -> 24 B` per glyph, `-81.25%`).
//!
//! Root-level contiguous runs of `>= MIN_COMPACT_GLYPH_RUN` eligible gray-atlas glyphs
//! ([`super::classify::classify_glyph_instance`]) are packed into a tight `24 B` per-instance
//! vertex buffer (`rect`, `uv_origin`, `style_index`) paired with a `4 KiB` (`64 * 64 B`)
//! dynamic uniform style block (`fill`, `clip`, `fade`, `gamma_and_pad`). Wide `128 B` GPU
//! uploads skip compacted runs while tracking `wide_skipped` so shrinking or broken runs repair
//! seamlessly on later frames.
//!
//! Group 0 shares the uber pipeline's bind layout (`Globals`, `atlas`, `projection`), and group 1
//! binds the dynamic `4 KiB` uniform style block — requiring zero vertex-stage storage buffers
//! and fitting 4x under WebGL2 / GLES 3.0's 16 KiB `MAX_UNIFORM_BLOCK_SIZE` floor.

pub mod gpu;
pub mod pipeline;
#[cfg(test)]
mod tests;

use std::ops::Range;

use bytemuck::{Pod, Zeroable};

use super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES, GlyphInstanceClass,
    GlyphStyleKey, classify_glyph_instance,
};
use crate::{Instance, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END};

pub use gpu::{
    CompactGlyphGpu, CompactGlyphState, CompactGpuSync, CompactSyncEffect, CompactSyncEvent,
};
pub use pipeline::supports_compact_glyphs;

/// Minimum contiguous eligible gray-glyph run length routed through the `24 B` compact GPU stream.
/// Shorter runs stay on the wide `128 B` stream to avoid paying an extra pipeline + vertex-buffer
/// switch for 1–7 glyph labels.
pub const MIN_COMPACT_GLYPH_RUN: usize = 8;

/// Fixed size of one dynamic uniform style block (`64 * 64 B = 4 KiB`), well below WebGL2 /
/// GLES 3.0's 16 KiB minimum `MAX_UNIFORM_BLOCK_SIZE`.
pub const COMPACT_STYLE_BLOCK_BYTES: u64 = (COMPACT_MAX_STYLES as u64) * COMPACT_STYLE_ENTRY_BYTES;

/// Minimum byte floor when shrinking `CompactGlyphGpu::vertex_buffer` (256 glyphs = 6 KiB).
#[cfg(not(target_arch = "wasm32"))]
pub const COMPACT_GLYPH_BUFFER_MIN_BYTES: u64 = 256 * COMPACT_GLYPH_BYTES;

const KIND_GLYPH_BITS: u32 = KIND_GLYPH.to_bits();
const KIND_LAYER_BITS: u32 = KIND_LAYER.to_bits();
const KIND_LAYER_END_BITS: u32 = KIND_LAYER_END.to_bits();

/// Packed `24 B` per-glyph vertex record for `glyph_compact.wgsl`'s `vs_glyph_compact`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct CompactGlyphInstance {
    /// Device-pixel quad `[x, y, w, h]`, bit-exact with [`Instance::rect`].
    pub rect: [f32; 4],
    /// Exact integer glyph-atlas texel origin `[u, v]` in `0..ATLAS_SIZE`.
    pub uv_origin: [u16; 2],
    /// Style-table slot index (`0..COMPACT_MAX_STYLES`) into the active `4 KiB` uniform block.
    pub style_index: u32,
}

/// Deduplicated `64 B` per-style uniform entry in `CompactStyleBlock::styles`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct CompactGlyphStyle {
    /// Premultiplied RGBA fill colour (`Instance::fill`).
    pub fill: [f32; 4],
    /// Hard rectangular clip `[x0, y0, x1, y1]` (`Instance::clip`).
    pub clip: [f32; 4],
    /// Reserved fade words (`[0; 4]` for plain gray-glyph draws).
    pub fade: [u32; 4],
    /// `[gamma, 0.0, 0.0, 0.0]` (`Instance::params[3]` in `.x`).
    pub gamma_and_pad: [f32; 4],
}

impl CompactGlyphStyle {
    #[inline]
    pub const fn from_key(key: GlyphStyleKey) -> Self {
        Self {
            fill: [
                f32::from_bits(key.fill[0]),
                f32::from_bits(key.fill[1]),
                f32::from_bits(key.fill[2]),
                f32::from_bits(key.fill[3]),
            ],
            clip: [
                f32::from_bits(key.clip[0]),
                f32::from_bits(key.clip[1]),
                f32::from_bits(key.clip[2]),
                f32::from_bits(key.clip[3]),
            ],
            fade: key.fade,
            gamma_and_pad: [f32::from_bits(key.gamma), 0.0, 0.0, 0.0],
        }
    }

    #[inline]
    pub(crate) const fn to_key(self) -> GlyphStyleKey {
        GlyphStyleKey {
            fill: [
                self.fill[0].to_bits(),
                self.fill[1].to_bits(),
                self.fill[2].to_bits(),
                self.fill[3].to_bits(),
            ],
            clip: [
                self.clip[0].to_bits(),
                self.clip[1].to_bits(),
                self.clip[2].to_bits(),
                self.clip[3].to_bits(),
            ],
            fade: self.fade,
            gamma: self.gamma_and_pad[0].to_bits(),
        }
    }
}

/// Vertex attributes matching `glyph_compact.wgsl`'s `struct In` (`24 B` stride).
pub const COMPACT_GLYPH_VERTEX_ATTRS: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Uint16x2,
    2 => Uint32,
];

/// Instance-stepped `24 B` vertex buffer layout for `vs_glyph_compact`.
pub const fn compact_glyph_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<CompactGlyphInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &COMPACT_GLYPH_VERTEX_ATTRS,
    }
}

const _: () = {
    assert!(std::mem::size_of::<CompactGlyphInstance>() == COMPACT_GLYPH_BYTES as usize);
    assert!(std::mem::align_of::<CompactGlyphInstance>() == 4);
    assert!(std::mem::offset_of!(CompactGlyphInstance, rect) == 0);
    assert!(std::mem::offset_of!(CompactGlyphInstance, uv_origin) == 16);
    assert!(std::mem::offset_of!(CompactGlyphInstance, style_index) == 20);
    assert!(std::mem::size_of::<CompactGlyphStyle>() == COMPACT_STYLE_ENTRY_BYTES as usize);
    assert!(std::mem::align_of::<CompactGlyphStyle>() == 4);
    assert!(std::mem::offset_of!(CompactGlyphStyle, fill) == 0);
    assert!(std::mem::offset_of!(CompactGlyphStyle, clip) == 16);
    assert!(std::mem::offset_of!(CompactGlyphStyle, fade) == 32);
    assert!(std::mem::offset_of!(CompactGlyphStyle, gamma_and_pad) == 48);
    assert!(COMPACT_STYLE_BLOCK_BYTES == 4096);
    assert!(COMPACT_STYLE_BLOCK_BYTES <= 16_384);
    assert!(COMPACT_MAX_STYLES >= MIN_COMPACT_GLYPH_RUN);
    assert!(COMPACT_MAX_STYLES <= u8::MAX as usize);
};

/// One contiguous root-level eligible gray-glyph run backed by the `24 B` compact vertex buffer
/// and a single `4 KiB` dynamic uniform style block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactGlyphRun {
    /// Inclusive start index in the frame's logical `instances` slice.
    pub wide_start: u32,
    /// Exclusive end index in the frame's logical `instances` slice.
    pub wide_end: u32,
    /// Starting index in the compact `24 B` vertex buffer (`compact_end = compact_start + len`).
    pub compact_start: u32,
    /// Style uniform block index (`0..style_blocks`) for dynamic offset binding.
    pub style_block: u32,
    /// Expected glyph atlas page (`0` for page 0, `page + 1` for overflow page `page`).
    pub page: u32,
}

impl CompactGlyphRun {
    #[inline]
    pub const fn wide_range(self) -> Range<u32> {
        self.wide_start..self.wide_end
    }

    #[inline]
    pub const fn len(self) -> u32 {
        self.wide_end.saturating_sub(self.wide_start)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.wide_end <= self.wide_start
    }
}

/// Painter-order draw slice produced by partitioning a visible span around [`CompactGlyphRun`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrawSegment {
    /// Non-compact subrange drawn from the wide `128 B` instance buffer.
    Wide(Range<u32>),
    /// Compact gray-glyph subrange drawn from the `24 B` compact vertex buffer + style block.
    Compact {
        wide: Range<u32>,
        compact: Range<u32>,
        style_block: u32,
    },
}

/// Partitions `vis` in exact painter order into wide and compact sub-segments against sorted,
/// disjoint `runs`. Arbitrary occlusion or `draw_range` slices inside a compact run map directly
/// to their exact subrange of the compact vertex buffer.
pub fn for_each_draw_segment(
    vis: Range<u32>,
    runs: &[CompactGlyphRun],
    mut emit: impl FnMut(DrawSegment),
) {
    if vis.is_empty() {
        return;
    }
    if runs.is_empty() {
        emit(DrawSegment::Wide(vis));
        return;
    }
    let mut idx = runs.partition_point(|r| r.wide_end <= vis.start);
    let mut cursor = vis.start;
    while let Some(r) = runs.get(idx)
        && r.wide_start < vis.end
    {
        let o0 = cursor.max(r.wide_start);
        let o1 = vis.end.min(r.wide_end);
        if o0 > cursor {
            emit(DrawSegment::Wide(cursor..o0));
        }
        if o1 > o0 {
            let c0 = r.compact_start + (o0 - r.wide_start);
            let c1 = c0 + (o1 - o0);
            emit(DrawSegment::Compact {
                wide: o0..o1,
                compact: c0..c1,
                style_block: r.style_block,
            });
            cursor = o1;
        }
        idx += 1;
    }
    if cursor < vis.end {
        emit(DrawSegment::Wide(cursor..vis.end));
    }
}

/// Fast single-word pre-check: whether `instances` contains any root-level (`layer_depth == 0`)
/// contiguous run of `>= MIN_COMPACT_GLYPH_RUN` `Kind::Glyph` records.
#[inline]
pub fn has_compact_glyph_candidate(instances: &[Instance]) -> bool {
    if instances.len() < MIN_COMPACT_GLYPH_RUN {
        return false;
    }
    let mut depth = 0u32;
    let mut run = 0usize;
    for inst in instances {
        let bits = inst.params[1].to_bits();
        if bits == KIND_GLYPH_BITS {
            if depth == 0 {
                run += 1;
                if run >= MIN_COMPACT_GLYPH_RUN {
                    return true;
                }
            }
        } else {
            run = 0;
            if bits == KIND_LAYER_BITS {
                depth = depth.saturating_add(1);
            } else if bits == KIND_LAYER_END_BITS {
                depth = depth.saturating_sub(1);
            }
        }
    }
    false
}

/// Whether `inst` can participate in or alter the `24 B` compact gray-glyph plan
/// (`Kind::Glyph` records and `Kind::Layer` / `Kind::LayerEnd` depth boundaries).
#[inline]
pub(crate) fn affects_compact_plan(inst: &Instance) -> bool {
    let bits = inst.params[1].to_bits();
    bits == KIND_GLYPH_BITS || bits == KIND_LAYER_BITS || bits == KIND_LAYER_END_BITS
}

/// Returns `true` if `span` overlaps any sorted, disjoint `u32` range in `ranges`.
#[inline]
pub(crate) fn span_overlaps_ranges(ranges: &[Range<u32>], span: &Range<usize>) -> bool {
    if ranges.is_empty() || span.is_empty() {
        return false;
    }
    let start = u32::try_from(span.start).unwrap_or(u32::MAX);
    let idx = ranges.partition_point(|r| r.end <= start);
    ranges
        .get(idx)
        .is_some_and(|r| (r.start as usize) < span.end)
}

/// Returns `true` when a `Baseline::Shadow` UI commit frame's changed `spans` are guaranteed not
/// to alter the synchronized `24 B` compact gray-glyph plan or overlap `wide_skipped`.
///
/// Invariant: when `prev_len == instances.len()` and `!rebatch` (`!diff.rebatch` from
/// `block_hash::diff_with_shadow_from_occ_spans`), `classify_shadow_span_counted` never exits
/// early and verifies `bytemuck::cast::<[f32; 4], u128>(old.params) == new.params` on every slot
/// in every dirty span, proving `old.kind() == new.kind()`. Checking [`affects_compact_plan`] on
/// the new instances therefore catches both additions and removals of `Kind::Glyph`,
/// `Kind::Layer`, and `Kind::LayerEnd` — including `< MIN_COMPACT_GLYPH_RUN` glyphs and layer
/// boundaries absent from `wide_skipped`.
#[inline]
pub(crate) fn can_bypass_compact_for_shadow_spans(
    prev_len: usize,
    instances: &[Instance],
    spans: impl IntoIterator<Item = Range<usize>>,
    wide_skipped: &[Range<u32>],
    rebatch: bool,
    compact_synced: bool,
    has_prev_compact: bool,
) -> bool {
    if !compact_synced
        || rebatch
        || prev_len != instances.len()
        || (instances.is_empty() && has_prev_compact)
    {
        return false;
    }
    for span in spans {
        if span_overlaps_ranges(wide_skipped, &span)
            || instances[span].iter().any(affects_compact_plan)
        {
            return false;
        }
    }
    true
}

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

/// Emits every non-excluded subrange of `range` against sorted, disjoint `excluded` ranges.
pub fn for_each_excluding(
    range: Range<usize>,
    excluded: &[Range<u32>],
    mut emit: impl FnMut(Range<usize>),
) {
    if range.is_empty() {
        return;
    }
    if excluded.is_empty() {
        emit(range);
        return;
    }
    let start_u32 = range.start as u32;
    let mut idx = excluded.partition_point(|r| r.end <= start_u32);
    let mut cursor = range.start;
    while let Some(ex) = excluded.get(idx)
        && (ex.start as usize) < range.end
    {
        let ex_start = ex.start as usize;
        let ex_end = ex.end as usize;
        if ex_start > cursor {
            emit(cursor..ex_start.min(range.end));
        }
        cursor = cursor.max(ex_end.min(range.end));
        idx += 1;
    }
    if cursor < range.end {
        emit(cursor..range.end);
    }
}

/// Emits every slot range in `prev_skipped` (clamped to `0..max_len`) that is NOT in `new_skipped`
/// and NOT already written in `already_flushed` (sorted, disjoint).
pub fn for_each_repair_range(
    prev_skipped: &[Range<u32>],
    new_skipped: &[Range<u32>],
    already_flushed: &[Range<usize>],
    max_len: usize,
    mut emit: impl FnMut(Range<usize>),
) {
    for prev in prev_skipped {
        let start = (prev.start as usize).min(max_len);
        let end = (prev.end as usize).min(max_len);
        if start >= end {
            continue;
        }
        for_each_excluding(start..end, new_skipped, |need| {
            let mut idx = already_flushed.partition_point(|f| f.end <= need.start);
            let mut cursor = need.start;
            while let Some(fl) = already_flushed.get(idx)
                && fl.start < need.end
            {
                if fl.start > cursor {
                    emit(cursor..fl.start.min(need.end));
                }
                cursor = cursor.max(fl.end.min(need.end));
                idx += 1;
            }
            if cursor < need.end {
                emit(cursor..need.end);
            }
        });
    }
}
