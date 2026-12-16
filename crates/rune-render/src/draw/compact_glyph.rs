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

pub mod build;
pub mod gpu;
pub mod pipeline;
mod plan;
mod prepare;
#[cfg(test)]
mod lcd_fade_tests;
#[cfg(test)]
mod tests;

use std::ops::Range;

use super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES, GlyphStyleKey,
    classify_glyph_instance,
};
use crate::{Instance, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END};

#[cfg(not(target_arch = "wasm32"))]
pub use build::{CompactGlyphBuilding, WorkerDrain};
pub use build::{CompactGlyphState, CompactLifecycleEffect, CompactLifecycleEvent};
pub use gpu::{
    CompactGlyphGpu, CompactGpuSync, CompactLcdPipeline, CompactSyncEffect, CompactSyncEvent,
};
pub use pipeline::{supports_compact_glyphs, supports_compact_lcd_glyphs};
pub use plan::{CompactGlyphPlan, CompactSyncBasis};

/// Minimum contiguous eligible gray-glyph run length routed through the `24 B` compact GPU stream.
/// Shorter runs stay on the wide `128 B` stream to avoid paying an extra pipeline + vertex-buffer
/// switch for 1–7 glyph labels.
pub const MIN_COMPACT_GLYPH_RUN: usize = 8;

/// Effective minimum compact glyph run length. When `uber-shaders` is disabled, the primary
/// `Uber::FlatCore` pipeline (`rect_fast`) cannot render wide glyphs, so runs of length `>= 1`
/// route through `glyph_compact_unfaded`.
#[cfg(any(feature = "uber-shaders", test))]
pub(super) const EFFECTIVE_MIN_RUN: usize = MIN_COMPACT_GLYPH_RUN;
#[cfg(not(any(feature = "uber-shaders", test)))]
pub(super) const EFFECTIVE_MIN_RUN: usize = 1;

/// Fixed size of one dynamic uniform style block (`64 * 64 B = 4 KiB`), well below WebGL2 /
/// GLES 3.0's 16 KiB minimum `MAX_UNIFORM_BLOCK_SIZE`.
pub const COMPACT_STYLE_BLOCK_BYTES: u64 = (COMPACT_MAX_STYLES as u64) * COMPACT_STYLE_ENTRY_BYTES;

/// Minimum byte floor when shrinking `CompactGlyphGpu::vertex_buffer` (256 glyphs = 6 KiB).
pub const COMPACT_GLYPH_BUFFER_MIN_BYTES: u64 = 256 * COMPACT_GLYPH_BYTES;

/// Power-of-two open-addressed hash table capacity for deduplicating up to `COMPACT_MAX_STYLES`
/// (64) styles per uniform block (`<= 50%` load factor, 128 B on the stack).
const STYLE_HASH_SLOTS: usize = COMPACT_MAX_STYLES * 2;
const STYLE_HASH_MASK: usize = STYLE_HASH_SLOTS - 1;
const EMPTY_SLOT: u8 = u8::MAX;

const _: () = {
    assert!(STYLE_HASH_SLOTS.is_power_of_two());
    assert!(COMPACT_MAX_STYLES < EMPTY_SLOT as usize);
};

const KIND_GLYPH_BITS: u32 = KIND_GLYPH.to_bits();
const KIND_LAYER_BITS: u32 = KIND_LAYER.to_bits();
const KIND_LAYER_END_BITS: u32 = KIND_LAYER_END.to_bits();

/// Packed `24 B` per-glyph vertex record for `glyph_compact.wgsl`'s `vs_glyph_compact`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CompactGlyphStyle {
    /// Premultiplied RGBA fill colour (`Instance::fill`).
    pub fill: [f32; 4],
    /// Hard rectangular clip `[x0, y0, x1, y1]` (`Instance::clip`).
    pub clip: [f32; 4],
    /// Packed soft clip-fade and rounded-clip words (`Instance::fade`).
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
pub const COMPACT_GLYPH_VERTEX_ATTRS: [rune_gpu::VertexAttribute; 3] = rune_gpu::vertex_attr_array![
    0 => Float32x4,
    1 => Uint16x2,
    2 => Uint32,
];

/// Instance-stepped `24 B` vertex buffer layout for `vs_glyph_compact`.
pub const fn compact_glyph_vertex_layout() -> rune_gpu::VertexBufferLayout<'static> {
    rune_gpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<CompactGlyphInstance>() as rune_gpu::BufferAddress,
        step_mode: rune_gpu::VertexStepMode::Instance,
        attributes: &COMPACT_GLYPH_VERTEX_ATTRS,
    }
}

/// Group 1 bind-group layout entry for `glyph_compact.wgsl`'s dynamic `4 KiB` style uniform block.
pub const fn compact_glyph_style_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 1] {
    [rune_gpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: rune_gpu::ShaderStages::VERTEX,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: std::num::NonZeroU64::new(COMPACT_STYLE_BLOCK_BYTES),
        },
        count: None,
    }]
}

/// Pipeline ABI hash for the `24 B` compact gray-glyph pass (`glyph_compact.wgsl`) under
/// Windfoil: group 0 Windfoil bindings + group 1 dynamic style-block binding + `24 B`
/// `CompactGlyphInstance` vertex layout + `uber_primitive()`.
#[cfg(any(any(test, feature = "test-hooks"), target_os = "windows"))]
pub const fn glyph_compact_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = compact_glyph_style_bind_entries();
    crate::metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &compact_glyph_vertex_layout(),
        crate::metallib::uber_primitive(),
        0,
    )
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

/// One contiguous root-level eligible gray or LCD atlas glyph run backed by the `24 B` compact
/// vertex buffer and a single `4 KiB` dynamic uniform style block.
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
    /// `true` for 3-texel dual-source subpixel LCD atlas runs (`glyph_compact_lcd.wgsl`);
    /// `false` for 1-texel gray atlas runs (`glyph_compact.wgsl`).
    pub is_lcd: bool,
    /// `true` iff every glyph in the run has `fade == [0; 4]`, allowing the standalone SIMD32
    /// `glyph_compact*_unfaded.wgsl` pipeline without `clip_alpha_stops`.
    pub unfaded: bool,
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
    /// Compact glyph subrange drawn from the `24 B` compact vertex buffer + style block.
    Compact {
        wide: Range<u32>,
        compact: Range<u32>,
        style_block: u32,
        is_lcd: bool,
        unfaded: bool,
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
                is_lcd: r.is_lcd,
                unfaded: r.unfaded,
            });
            cursor = o1;
        }
        idx += 1;
    }
    if cursor < vis.end {
        emit(DrawSegment::Wide(cursor..vis.end));
    }
}

#[inline]
fn has_compact_candidate(instances: &[Instance], lcd_only: bool) -> bool {
    if instances.len() < EFFECTIVE_MIN_RUN {
        return false;
    }
    let mut inline_depth = 0usize;
    let mut non_inline_depth = 0u32;
    let mut scope_has_cand = [false; plan::MAX_INLINE_LAYER_DEPTH];
    let mut run = 0usize;
    for inst in instances {
        let bits = inst.params[1].to_bits();
        let matches = bits == KIND_GLYPH_BITS
            && non_inline_depth == 0
            && (!lcd_only
                || (inst.radii[3] == 0.0
                    && inst.radii[0] > crate::shader_consts::FLAG_ON_THRESHOLD
                    && inst.params[0] == 0.0
                    && inst.uv[2] == 0.0
                    && inst.uv[3] == 0.0
                    && inst.params[3] >= 0.0));
        if matches {
            run += 1;
            if run >= EFFECTIVE_MIN_RUN {
                if inline_depth == 0 {
                    return true;
                }
                scope_has_cand[inline_depth - 1] = true;
            }
        } else {
            run = 0;
            if bits == KIND_LAYER_BITS {
                if non_inline_depth > 0 {
                    non_inline_depth = non_inline_depth.saturating_add(1);
                } else if inline_depth > 0 && !inst.layer_blend_mode().is_normal() {
                    inline_depth -= 1;
                    scope_has_cand[inline_depth] = false;
                    non_inline_depth = 2;
                } else if inline_depth < plan::MAX_INLINE_LAYER_DEPTH
                    && plan::layer_is_compact_inline(inst)
                {
                    scope_has_cand[inline_depth] = false;
                    inline_depth += 1;
                } else {
                    non_inline_depth = 1;
                }
            } else if bits == KIND_LAYER_END_BITS {
                if non_inline_depth > 0 {
                    non_inline_depth -= 1;
                } else if inline_depth > 0 {
                    inline_depth -= 1;
                    if scope_has_cand[inline_depth] {
                        if inline_depth == 0 {
                            return true;
                        }
                        scope_has_cand[inline_depth - 1] = true;
                    }
                }
            }
        }
    }
    scope_has_cand[..inline_depth].iter().any(|&v| v)
}

/// Fast single-word pre-check: whether `instances` contains any root-level or pure in-place
/// scissor `Kind::Layer` contiguous run of `>= MIN_COMPACT_GLYPH_RUN` `Kind::Glyph` records.
#[inline]
pub fn has_compact_glyph_candidate(instances: &[Instance]) -> bool {
    has_compact_candidate(instances, false)
}

/// Fast pre-check: whether `instances` contains any root-level or pure in-place scissor
/// `Kind::Layer` contiguous run of `>= MIN_COMPACT_GLYPH_RUN` LCD atlas `Kind::Glyph` records
/// (`radii[0] > 0.5`, `radii[3] == 0.0`).
#[inline]
pub fn has_compact_lcd_candidate(instances: &[Instance]) -> bool {
    has_compact_candidate(instances, true)
}

/// Whether `inst` can participate in or alter the `24 B` compact glyph plan
/// (`Kind::Glyph` records and `Kind::Layer` / `Kind::LayerEnd` depth boundaries).
#[inline]
pub(crate) fn affects_compact_plan(inst: &Instance) -> bool {
    let bits = inst.params[1].to_bits();
    bits == KIND_GLYPH_BITS || bits == KIND_LAYER_BITS || bits == KIND_LAYER_END_BITS
}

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

/// Whether replacing `old` with `new` (known to differ) can alter the `24 B` compact glyph plan.
/// Skips `Kind::Layer -> Kind::Layer` slots whose `(layer_is_compact_inline, is_normal)` tuple is
/// unchanged (for example a resized integer-scissor clip on an inline scrollport).
#[inline]
pub(crate) fn alters_compact_plan(old: &Instance, new: &Instance) -> bool {
    if !affects_compact_plan(old) && !affects_compact_plan(new) {
        return false;
    }
    if old.kind() == Some(crate::Kind::Layer) && new.kind() == Some(crate::Kind::Layer) {
        return (plan::layer_is_compact_inline(old), old.layer_blend_mode().is_normal())
            != (plan::layer_is_compact_inline(new), new.layer_blend_mode().is_normal());
    }
    true
}

/// Verifies `instances[start..end]` contains no newly qualifying compact run, no non-normal
/// `BlendMode` child isolating an open inline scope, and no eligible glyph that would merge into
/// a following run on `(next_page, next_is_lcd)`, while advancing `inline_depth`.
pub(super) fn scan_reclip_gap(
    instances: &[Instance],
    start: usize,
    end: usize,
    allow_lcd: bool,
    next_page: u32,
    next_is_lcd: bool,
    inline_depth: &mut usize,
) -> bool {
    let mut non_inline_depth = 0u32;
    let (mut run, mut run_page, mut run_lcd) = (0usize, 0u32, false);
    for inst in &instances[start..end] {
        let bits = inst.params[1].to_bits();
        if bits == KIND_LAYER_BITS {
            run = 0;
            if non_inline_depth > 0 {
                non_inline_depth = non_inline_depth.saturating_add(1);
            } else if *inline_depth > 0 && !inst.layer_blend_mode().is_normal() {
                return false;
            } else if *inline_depth < plan::MAX_INLINE_LAYER_DEPTH && plan::layer_is_compact_inline(inst) {
                *inline_depth += 1;
            } else {
                non_inline_depth = 1;
            }
        } else if bits == KIND_LAYER_END_BITS {
            run = 0;
            if non_inline_depth > 0 {
                non_inline_depth -= 1;
            } else {
                *inline_depth = inline_depth.saturating_sub(1);
            }
        } else if non_inline_depth == 0
            && bits == KIND_GLYPH_BITS
            && let Some((_, is_lcd)) = classify_glyph_instance(inst, None).eligible_style(allow_lcd)
        {
            let page = inst.params[2] as u32;
            if run > 0 && run_page == page && run_lcd == is_lcd {
                run += 1;
            } else {
                run = 1;
                run_page = page;
                run_lcd = is_lcd;
            }
            if run >= EFFECTIVE_MIN_RUN {
                return false;
            }
        } else {
            run = 0;
        }
    }
    non_inline_depth == 0 && (run == 0 || run_page != next_page || run_lcd != next_is_lcd)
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
#[cfg(test)]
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

/// Minimum dirty wide span length (in instances) before fragmented wide writes around
/// compact glyph runs coalesce into a single contiguous `Staging::write_buffer`.
pub const WIDE_COALESCE_MIN_SPAN: usize = 512;

/// Minimum intersecting skipped compact runs and resulting wide sub-write fragments inside a
/// large dirty span before coalescing into a single contiguous wide write.
pub const WIDE_COALESCE_MIN_HOLES: usize = 4;

/// Maximum skipped compact-glyph slots allowed to be redundantly written inside a coalesced wide
/// dirty span (`256 * 128 B = 32 KiB`), further capped to 25% of `span.len()`.
pub const WIDE_COALESCE_MAX_SKIPPED: usize = 256;

/// Returns `true` when `span` is large (`>= WIDE_COALESCE_MIN_SPAN`), sorted disjoint `excluded`
/// ranges intersect it at least [`WIDE_COALESCE_MIN_HOLES`] times while splitting it into at least
/// [`WIDE_COALESCE_MIN_HOLES`] non-empty wide fragments, and the total redundant wide slots
/// covered by `excluded` inside `span` stay within both [`WIDE_COALESCE_MAX_SKIPPED`] (`32 KiB`)
/// and 25% of `span.len()`.
///
/// Stops early with `false` as soon as skipped slots exceed the waste cap. Adjacent excluded runs
/// or glyph-heavy spans fail the waste/fragment caps and stay on [`for_each_excluding`].
#[inline]
pub fn should_coalesce_wide_span(span: &Range<usize>, excluded: &[Range<u32>]) -> bool {
    let span_len = span.len();
    if span_len < WIDE_COALESCE_MIN_SPAN || excluded.len() < WIDE_COALESCE_MIN_HOLES {
        return false;
    }
    let Ok(start_u32) = u32::try_from(span.start) else {
        return false;
    };
    let max_skipped = WIDE_COALESCE_MAX_SKIPPED.min(span_len / 4);
    let mut idx = excluded.partition_point(|r| r.end <= start_u32);
    let mut cursor = span.start;
    let mut holes = 0usize;
    let mut fragments = 0usize;
    let mut skipped_instances = 0usize;
    while let Some(ex) = excluded.get(idx)
        && (ex.start as usize) < span.end
    {
        let ex_start = ex.start as usize;
        let ex_end = ex.end as usize;
        idx += 1;
        if ex_start >= ex_end {
            continue;
        }
        let clamped_start = ex_start.max(cursor);
        let clamped_end = ex_end.min(span.end);
        if clamped_start > cursor {
            fragments += 1;
        }
        if clamped_end > clamped_start {
            holes += 1;
            skipped_instances += clamped_end - clamped_start;
            if skipped_instances > max_skipped {
                return false;
            }
            cursor = clamped_end;
        }
    }
    if cursor < span.end {
        fragments += 1;
    }
    holes >= WIDE_COALESCE_MIN_HOLES && fragments >= WIDE_COALESCE_MIN_HOLES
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
