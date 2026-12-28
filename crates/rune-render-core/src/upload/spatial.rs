//! Retained per-frame CPU shadow, derived per-slot fast-path flags, and dirty-span staging for
//! `Renderer::spatial_buf` (`@group(0) @binding(7)`, `256 × 48 B = 12,288 B`).

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_staging::Staging;

use super::Uploads;
#[cfg(any(feature = "uber-shaders", test))]
use crate::draw::RunPipeline;
#[cfg(any(feature = "uber-shaders", test))]
use crate::{Instance, variant};
use crate::{
    MAX_SPATIAL_NODES, Renderer, SPATIAL_FLAG_FRAC_CLIP, SPATIAL_FLAG_FRAC_OFFSET,
    SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY, SPATIAL_FLAG_HAS_ROUND_CLIP, SpatialNode,
};

/// Maximum finite integer coordinate magnitude (`2^20`, matching `draw::runs::MAX_OPAQUE_RECT_COORD`)
/// permitted on a [`SpatialNode`] while keeping write-only `rect_opaque.wgsl` enabled.
const MAX_OPAQUE_SPATIAL_COORD: f32 = 1_048_576.0;

const _: () = {
    assert!(MAX_SPATIAL_NODES == 256);
};

static EMPTY_SPATIAL_SLOT_GENS: [u32; MAX_SPATIAL_NODES] = [0; MAX_SPATIAL_NODES];

const SPATIAL_FADE_PARENT_MASK: u32 = 0xFF00;

/// [`SpatialNode::meta`] bits that disqualify write-only `rect_opaque.wgsl`.
const SPATIAL_OPAQUE_UNSAFE_MASK: u32 = SPATIAL_FLAG_HAS_FADE
    | SPATIAL_FLAG_HAS_ROUND_CLIP
    | SPATIAL_FLAG_HAS_OPACITY
    | SPATIAL_FLAG_FRAC_OFFSET
    | SPATIAL_FLAG_FRAC_CLIP
    | SPATIAL_FADE_PARENT_MASK;

/// [`SpatialNode::meta`] bits that disqualify `rect_fast.wgsl` and `glyph_compact*_unfaded.wgsl`
/// (which fold hard clip + offset in VS and omit `clip_alpha_stops`, opacity, and ancestor chains).
const SPATIAL_UNFADED_UNSAFE_MASK: u32 = SPATIAL_FLAG_HAS_FADE
    | SPATIAL_FLAG_HAS_ROUND_CLIP
    | SPATIAL_FLAG_HAS_OPACITY
    | SPATIAL_FLAG_FRAC_CLIP
    | SPATIAL_FADE_PARENT_MASK;

/// [`SpatialNode::meta`] bits that disqualify `image_fast.wgsl` (which evaluates hard clip and
/// opacity in FS, but omits `clip_alpha_stops` and ancestor fade chains).
const SPATIAL_IMAGE_FAST_UNSAFE_MASK: u32 =
    SPATIAL_FLAG_HAS_FADE | SPATIAL_FLAG_HAS_ROUND_CLIP | SPATIAL_FADE_PARENT_MASK;

#[inline]
fn slot_opaque_unsafe(node: &SpatialNode, meta: u32) -> bool {
    if (meta & SPATIAL_OPAQUE_UNSAFE_MASK) != 0 {
        return true;
    }
    node.offset
        .iter()
        .any(|&v| v.abs() > MAX_OPAQUE_SPATIAL_COORD)
        || node
            .clip
            .iter()
            .any(|&v| v.abs() > MAX_OPAQUE_SPATIAL_COORD)
}

/// Retained CPU shadow and dirty-slot bitmask for `Renderer::spatial_buf`.
///
/// Lazily boxed inside [`Uploads`] so renderers that never call [`Renderer::set_spatial_nodes`]
/// pay zero heap overhead. Slot `0` is always [`SpatialNode::IDENTITY`].
pub(crate) struct SpatialUploadState {
    nodes: [SpatialNode; MAX_SPATIAL_NODES],
    meta: [u32; MAX_SPATIAL_NODES],
    slot_gen: [u32; MAX_SPATIAL_NODES],
    opaque_unsafe: [u64; 4],
    dirty: [u64; 4],
    active_len: usize,
    spatial_gen: u64,
    all_meta_or: u32,
    any_opaque_unsafe: bool,
    any_non_identity: bool,
    pub(crate) bytes_uploaded: u64,
}

impl SpatialUploadState {
    pub(crate) fn new() -> Self {
        Self {
            nodes: [SpatialNode::IDENTITY; MAX_SPATIAL_NODES],
            meta: [0; MAX_SPATIAL_NODES],
            slot_gen: [1; MAX_SPATIAL_NODES],
            opaque_unsafe: [0; 4],
            dirty: [0; 4],
            active_len: 1,
            spatial_gen: 0,
            all_meta_or: 0,
            any_opaque_unsafe: false,
            any_non_identity: false,
            bytes_uploaded: 0,
        }
    }

    pub(crate) fn update(&mut self, incoming: &[SpatialNode]) -> bool {
        let new_len = incoming.len().clamp(1, MAX_SPATIAL_NODES);
        let span = new_len.max(self.active_len);
        let mut all_meta_or = 0u32;
        let mut any_opaque_unsafe = false;
        let mut any_non_identity = false;
        let mut changed = false;
        let mut gen_changed = false;
        for i in 1..span {
            let next = if i < new_len {
                incoming[i]
            } else {
                SpatialNode::IDENTITY
            };
            let bytes_changed = bytemuck::bytes_of(&self.nodes[i]) != bytemuck::bytes_of(&next);
            if bytes_changed {
                self.nodes[i] = next;
                self.dirty[i >> 6] |= 1u64 << (i & 63);
                changed = true;
            }
            if bytes_changed || i >= new_len {
                self.slot_gen[i] = self.slot_gen[i].wrapping_add(1).max(1);
                gen_changed = true;
            }
            let word = i >> 6;
            let bit = 1u64 << (i & 63);
            if i < new_len {
                any_non_identity |= !next.is_identity();
                let m = next.effective_meta();
                self.meta[i] = m;
                all_meta_or |= m;
                if slot_opaque_unsafe(&next, m) {
                    self.opaque_unsafe[word] |= bit;
                    any_opaque_unsafe = true;
                } else {
                    self.opaque_unsafe[word] &= !bit;
                }
            } else {
                self.meta[i] = 0;
                self.opaque_unsafe[word] &= !bit;
            }
        }
        if gen_changed {
            self.spatial_gen = self.spatial_gen.wrapping_add(1);
        }
        self.active_len = new_len;
        self.all_meta_or = all_meta_or;
        self.any_opaque_unsafe = any_opaque_unsafe;
        self.any_non_identity = any_non_identity;
        changed
    }

    #[inline]
    pub(crate) fn mark_all_dirty(&mut self) {
        self.dirty = [u64::MAX; 4];
    }

    #[inline]
    pub(crate) fn has_dirty(&self) -> bool {
        (self.dirty[0] | self.dirty[1] | self.dirty[2] | self.dirty[3]) != 0
    }

    fn take_dirty_spans(&mut self, mut emit: impl FnMut(Range<usize>)) {
        let mut run_start: Option<usize> = None;
        for (word_idx, word) in self.dirty.iter_mut().enumerate() {
            let mut w = *word;
            *word = 0;
            let base = word_idx * 64;
            if w == 0 {
                if let Some(start) = run_start.take() {
                    emit(start..base);
                }
                continue;
            }
            if w == u64::MAX {
                if run_start.is_none() {
                    run_start = Some(base);
                }
                continue;
            }
            for bit in 0..64 {
                if (w & 1) != 0 {
                    if run_start.is_none() {
                        run_start = Some(base + bit);
                    }
                } else if let Some(start) = run_start.take() {
                    emit(start..base + bit);
                }
                w >>= 1;
            }
        }
        if let Some(start) = run_start {
            emit(start..MAX_SPATIAL_NODES);
        }
    }

    pub(crate) fn flush(&mut self, staging: &Staging, buf: &rune_gpu::Buffer) -> usize {
        const STRIDE: usize = std::mem::size_of::<SpatialNode>();
        let mut written = 0usize;
        let mut spans = [(0usize, 0usize); MAX_SPATIAL_NODES / 2];
        let mut count = 0usize;
        self.take_dirty_spans(|r| {
            spans[count] = (r.start, r.end);
            count += 1;
        });
        for &(start, end) in &spans[..count] {
            let bytes = bytemuck::cast_slice(&self.nodes[start..end]);
            staging.write_buffer(buf, (start * STRIDE) as u64, bytes);
            written += bytes.len();
        }
        written
    }
}

impl Uploads {
    /// Returns `true` when at least one non-identity spatial node slot (`1..`) is installed.
    #[inline]
    pub(crate) fn has_active_spatial_nodes(&self) -> bool {
        self.spatial.as_deref().is_some_and(|sp| sp.active_len > 1)
    }

    /// Returns `true` when at least one active spatial node slot (`1..`) differs from
    /// [`SpatialNode::IDENTITY`].
    #[inline]
    pub(crate) fn has_non_identity_spatial_nodes(&self) -> bool {
        self.spatial.as_deref().is_some_and(|sp| sp.active_len > 1 && sp.any_non_identity)
    }

    /// Returns the active prefix of the CPU [`SpatialNode`] shadow table (`nodes[0]` is always
    /// [`SpatialNode::IDENTITY`], and every slot `>= len()` is implicitly `IDENTITY`).
    #[inline]
    pub(crate) fn active_spatial_nodes(&self) -> &[SpatialNode] {
        self.spatial
            .as_deref()
            .map_or(&[], |sp| &sp.nodes[..sp.active_len.min(MAX_SPATIAL_NODES)])
    }

    /// Returns monotonic per-slot generation counters (all `0` before the first spatial table
    /// allocation; non-zero once allocated, bumped on raw-byte change or shrink truncation).
    #[inline]
    #[doc(hidden)]
    pub fn spatial_slot_gens(&self) -> &[u32; MAX_SPATIAL_NODES] {
        self.spatial
            .as_deref()
            .map_or(&EMPTY_SPATIAL_SLOT_GENS, |sp| &sp.slot_gen)
    }

    /// Returns the monotonic table generation bumped whenever at least one spatial slot's raw
    /// bytes change or a previously live slot is truncated on shrink.
    #[inline]
    #[doc(hidden)]
    pub fn spatial_gen(&self) -> u64 {
        self.spatial.as_deref().map_or(0, |sp| sp.spatial_gen)
    }

    /// Returns `(opaque_unsafe, unfaded_unsafe, image_fast_unsafe)` summarizing whether any active
    /// spatial slot disqualifies `rect_opaque`, `rect_fast` / `glyph_compact*_unfaded`, or
    /// `image_fast`, respectively.
    #[inline]
    pub(crate) fn spatial_fast_path_blocks(&self) -> (bool, bool, bool) {
        let Some(sp) = self.spatial.as_deref() else {
            return (false, false, false);
        };
        if sp.active_len <= 1 {
            return (false, false, false);
        }
        (
            sp.any_opaque_unsafe,
            (sp.all_meta_or & SPATIAL_UNFADED_UNSAFE_MASK) != 0,
            (sp.all_meta_or & SPATIAL_IMAGE_FAST_UNSAFE_MASK) != 0,
        )
    }

    #[inline]
    pub(crate) fn spatial_slot_allows_unfaded(&self, sid: u16) -> bool {
        let idx = usize::from(sid);
        if idx == 0 || idx >= MAX_SPATIAL_NODES {
            return true;
        }
        self.spatial
            .as_deref()
            .is_none_or(|sp| (sp.meta[idx] & SPATIAL_UNFADED_UNSAFE_MASK) == 0)
    }

    /// Downgrades a compact glyph segment from `glyph_compact*_unfaded` to `glyph_compact*` when
    /// any active [`SpatialNode`] blocks unfaded shaders (`unfaded_unsafe`) and a glyph in
    /// `compact` references a disqualifying spatial slot. Slots come from `plan`'s CPU payload, or
    /// from the per-run slots it keeps after idle release (`SyncedIdle`); a range neither covers
    /// downgrades.
    #[inline]
    pub(crate) fn resolve_compact_unfaded(
        &self,
        unfaded: bool,
        unfaded_unsafe: bool,
        plan: &crate::draw::compact_glyph::CompactGlyphPlan,
        compact: Range<u32>,
    ) -> bool {
        unfaded
            && (!unfaded_unsafe
                || plan.spatial_slots_all(compact, |sid| self.spatial_slot_allows_unfaded(sid)))
    }

    #[cfg(any(feature = "uber-shaders", test))]
    #[inline]
    fn spatial_slot_opaque_unsafe(&self, sid: u16) -> bool {
        let idx = usize::from(sid);
        if idx == 0 || idx >= MAX_SPATIAL_NODES {
            return false;
        }
        self.spatial
            .as_deref()
            .is_some_and(|sp| (sp.opaque_unsafe[idx >> 6] & (1u64 << (idx & 63))) != 0)
    }

    #[cfg(any(feature = "uber-shaders", test))]
    #[inline]
    fn spatial_slot_allows_image_fast(&self, sid: u16) -> bool {
        let idx = usize::from(sid);
        if idx == 0 || idx >= MAX_SPATIAL_NODES {
            return true;
        }
        self.spatial
            .as_deref()
            .is_none_or(|sp| (sp.meta[idx] & SPATIAL_IMAGE_FAST_UNSAFE_MASK) == 0)
    }

    /// Downgrades a specialized wide-run pipeline when any instance in `run` references a spatial
    /// slot carrying flags unsupported by that fast shader (for example, `rect_opaque` under
    /// fractional offset/clip or `rect_fast` / `image_fast` under soft clip fade or opacity).
    #[cfg(any(feature = "uber-shaders", test))]
    pub(crate) fn resolve_spatial_pipeline(
        &self,
        slot: RunPipeline,
        instances: Option<&[Instance]>,
        run: Range<u32>,
        blocks: (bool, bool, bool),
        pinned: Option<&[Option<rune_gpu::RenderPipeline>]>,
    ) -> RunPipeline {
        let Some(insts) = instances else {
            return slot;
        };
        let slice = insts.get(run.start as usize..run.end as usize);
        match slot {
            RunPipeline::PinnedRectOpaque if blocks.0 => {
                let Some(slice) = slice else {
                    return RunPipeline::PinnedRect;
                };
                if blocks.1
                    && slice
                        .iter()
                        .any(|i| !self.spatial_slot_allows_unfaded(i.spatial_id()))
                {
                    RunPipeline::PinnedRect
                } else if slice
                    .iter()
                    .any(|i| self.spatial_slot_opaque_unsafe(i.spatial_id()))
                {
                    if pinned.is_some_and(|p| {
                        p.get(variant::PINNED_SLOT_RECT_FAST)
                            .and_then(Option::as_ref)
                            .is_some()
                    }) {
                        RunPipeline::PinnedRectFast
                    } else {
                        RunPipeline::PinnedRect
                    }
                } else {
                    RunPipeline::PinnedRectOpaque
                }
            }
            RunPipeline::PinnedRectFast if blocks.1 => {
                if slice.is_none_or(|s| {
                    s.iter()
                        .any(|i| !self.spatial_slot_allows_unfaded(i.spatial_id()))
                }) {
                    RunPipeline::PinnedRect
                } else {
                    RunPipeline::PinnedRectFast
                }
            }
            RunPipeline::PinnedImageFast if blocks.2 => {
                if slice.is_none_or(|s| {
                    s.iter()
                        .any(|i| !self.spatial_slot_allows_image_fast(i.spatial_id()))
                }) {
                    RunPipeline::PinnedImage
                } else {
                    RunPipeline::PinnedImageFast
                }
            }
            other => other,
        }
    }
}

impl Renderer {
    /// Returns `true` when at least one non-identity spatial node slot (`1..`) is installed.
    #[inline]
    #[doc(hidden)]
    pub fn has_active_spatial_nodes(&self) -> bool {
        self.uploads.has_active_spatial_nodes()
    }

    /// Returns `true` when at least one active spatial node slot (`1..`) differs from
    /// [`SpatialNode::IDENTITY`].
    #[inline]
    #[doc(hidden)]
    pub fn has_non_identity_spatial_nodes(&self) -> bool {
        self.uploads.has_non_identity_spatial_nodes()
    }

    /// Returns the active prefix of the CPU [`SpatialNode`] shadow table (`nodes[0]` is always
    /// [`SpatialNode::IDENTITY`], and every slot `>= len()` is implicitly `IDENTITY`).
    #[inline]
    #[doc(hidden)]
    pub fn active_spatial_nodes(&self) -> &[SpatialNode] {
        self.uploads.active_spatial_nodes()
    }

    /// Returns monotonic per-slot generation counters for `Renderer::spatial_buf`.
    #[inline]
    #[doc(hidden)]
    pub fn spatial_slot_gens(&self) -> &[u32; MAX_SPATIAL_NODES] {
        self.uploads.spatial_slot_gens()
    }

    /// Returns the monotonic table generation bumped whenever any spatial slot changes or shrinks.
    #[inline]
    #[doc(hidden)]
    pub fn spatial_gen(&self) -> u64 {
        self.uploads.spatial_gen()
    }

    /// Marks the entire `Renderer::spatial_buf` CPU shadow dirty and disarms partial damage after
    /// an off-thread spatial-node replay wrote updated `SpatialNode` rows directly to the buffer.
    #[doc(hidden)]
    pub fn invalidate_spatial_gpu_shadow(&mut self) {
        if let Some(sp) = self.uploads.spatial.as_deref_mut() {
            sp.mark_all_dirty();
        }
        if self.armed() {
            self.disarm_damage();
        }
    }

    /// Updates the per-frame `@group(0) @binding(7)` [`SpatialNode`] table (`256 × 48 B`).
    ///
    /// Slot `0` is always forced to [`SpatialNode::IDENTITY`], trailing entries beyond
    /// [`MAX_SPATIAL_NODES`] are ignored, and previously active slots past `nodes.len()` reset to
    /// [`SpatialNode::IDENTITY`]. Only contiguous changed `48 B` spans are staged (`0 B` when
    /// unchanged); if called before the first `prepare*`, dirty spans are staged automatically
    /// during that `prepare*`.
    pub fn set_spatial_nodes(&mut self, nodes: &[SpatialNode]) {
        if nodes.len() <= 1 && self.uploads.spatial.is_none() {
            return;
        }
        let allocated = self.uploads.spatial.is_none();
        let sp = self
            .uploads
            .spatial
            .get_or_insert_with(|| Box::new(SpatialUploadState::new()));
        let changed = sp.update(nodes);
        let written = self
            .uploads
            .staging
            .as_ref()
            .map_or(0, |staging| sp.flush(staging, &self.spatial_buf));
        self.uploads.record_spatial_bytes(written as u64);
        if changed && self.armed() {
            self.disarm_damage();
        }
        if allocated {
            self.uploads.sync_gauge();
        }
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        if changed {
            self.on_warp_spatial_nodes_changed();
        }
    }

    pub(crate) fn flush_spatial_if_needed(&mut self, staging: &Staging) {
        let written = self.uploads.spatial.as_deref_mut().map_or(0, |sp| {
            if sp.has_dirty() {
                sp.flush(staging, &self.spatial_buf)
            } else {
                0
            }
        });
        self.uploads.record_spatial_bytes(written as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(sp: &mut SpatialUploadState) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        sp.take_dirty_spans(|r| out.push(r));
        out
    }

    #[test]
    fn dirty_spans_coalesce_skip_unchanged_and_reset_tail_on_shrink() {
        let mut sp = SpatialUploadState::new();
        assert!(!sp.has_dirty());

        // Slot 0 is always forced to IDENTITY even if caller passes garbage there.
        let bogus_zero = SpatialNode {
            offset: [999.0, 999.0],
            opacity: 0.0,
            ..SpatialNode::IDENTITY
        };
        let n1 = SpatialNode {
            offset: [12.0, -4.0],
            ..SpatialNode::IDENTITY
        };
        let n2 = SpatialNode {
            offset: [0.0, 8.0],
            ..SpatialNode::IDENTITY
        };
        let n4 = SpatialNode {
            offset: [3.0, 1.0],
            ..SpatialNode::IDENTITY
        };
        assert!(sp.update(&[bogus_zero, n1, n2, SpatialNode::IDENTITY, n4]));
        assert_eq!(sp.nodes[0], SpatialNode::IDENTITY);
        assert_eq!(collect(&mut sp), vec![1..3, 4..5]);
        assert!(!sp.has_dirty());

        // Identical update produces zero dirty spans.
        assert!(!sp.update(&[bogus_zero, n1, n2, SpatialNode::IDENTITY, n4]));
        assert_eq!(collect(&mut sp), Vec::<Range<usize>>::new());

        // Single-slot update produces one 1-slot (48 B) span.
        let n2_moved = SpatialNode {
            offset: [0.0, 16.0],
            ..SpatialNode::IDENTITY
        };
        sp.update(&[
            SpatialNode::IDENTITY,
            n1,
            n2_moved,
            SpatialNode::IDENTITY,
            n4,
        ]);
        assert_eq!(collect(&mut sp), vec![2..3]);

        // Cross-word boundary coalescing (slots 63 and 64).
        let mut wide = vec![SpatialNode::IDENTITY; 70];
        wide[1] = n1;
        wide[2] = n2_moved;
        wide[4] = n4;
        wide[63] = SpatialNode {
            offset: [1.0, 0.0],
            ..SpatialNode::IDENTITY
        };
        wide[64] = SpatialNode {
            offset: [2.0, 0.0],
            ..SpatialNode::IDENTITY
        };
        sp.update(&wide);
        assert_eq!(collect(&mut sp), vec![63..65]);

        // Shrink back to 2 resets slots 2, 4, 63, 64 to IDENTITY and clears flags.
        sp.update(&[SpatialNode::IDENTITY, n1]);
        assert_eq!(sp.active_len, 2);
        assert_eq!(sp.nodes[63], SpatialNode::IDENTITY);
        assert_eq!(collect(&mut sp), vec![2..3, 4..5, 63..65]);

        // mark_all_dirty coalesces to 0..256.
        sp.mark_all_dirty();
        assert_eq!(collect(&mut sp), vec![0..MAX_SPATIAL_NODES]);
    }

    #[test]
    fn flags_classify_fast_path_blocks() {
        let mut sp = SpatialUploadState::new();
        let plain = SpatialNode {
            offset: [10.0, 20.0],
            ..SpatialNode::IDENTITY
        };
        let frac = SpatialNode {
            offset: [10.25, 0.0],
            ..SpatialNode::IDENTITY
        };
        let faded = SpatialNode {
            fade: [0x4000, 0, 0, 0],
            ..SpatialNode::IDENTITY
        };
        let huge = SpatialNode {
            offset: [2_000_000.0, 0.0],
            ..SpatialNode::IDENTITY
        };

        sp.update(&[SpatialNode::IDENTITY, plain]);
        assert!(!sp.any_opaque_unsafe);
        assert_eq!(sp.all_meta_or, 0);

        sp.update(&[SpatialNode::IDENTITY, frac]);
        assert!(sp.any_opaque_unsafe);
        assert_eq!(sp.all_meta_or & SPATIAL_UNFADED_UNSAFE_MASK, 0);

        sp.update(&[SpatialNode::IDENTITY, faded]);
        assert!(sp.any_opaque_unsafe);
        assert_ne!(sp.all_meta_or & SPATIAL_UNFADED_UNSAFE_MASK, 0);
        assert_ne!(sp.all_meta_or & SPATIAL_IMAGE_FAST_UNSAFE_MASK, 0);

        sp.update(&[SpatialNode::IDENTITY, huge]);
        assert!(sp.any_opaque_unsafe);
    }

    #[test]
    fn resolve_compact_unfaded_handles_idle_payload_and_spatial_slots() {
        use bytemuck::Zeroable as _;

        use crate::draw::compact_glyph::{CompactGlyphInstance, CompactGlyphPlan};

        let glyph = |sid: u16| CompactGlyphInstance {
            style_index: u32::from(sid) << 8,
            ..CompactGlyphInstance::default()
        };
        let mut uploads = Uploads::default();
        let mut sp = SpatialUploadState::new();
        let safe = SpatialNode {
            offset: [10.0, 0.0],
            ..SpatialNode::IDENTITY
        };
        let faded = SpatialNode {
            fade: [0x4000, 0, 0, 0],
            ..SpatialNode::IDENTITY
        };
        let translucent = SpatialNode {
            opacity: 0.5,
            ..SpatialNode::IDENTITY
        };
        sp.update(&[SpatialNode::IDENTITY, safe, faded, translucent]);
        uploads.spatial = Some(Box::new(sp));
        assert!(uploads.spatial_fast_path_blocks().1);

        let resident = |glyphs: &[CompactGlyphInstance]| {
            let mut plan = CompactGlyphPlan::default();
            plan.glyphs.extend_from_slice(glyphs);
            plan
        };
        let empty = CompactGlyphPlan::default();
        let all_safe = resident(&[glyph(0), glyph(1), glyph(0), glyph(1)]);
        let mixed_fade = resident(&[glyph(0), glyph(1), glyph(2), glyph(1)]);
        let mixed_opacity = resident(&[glyph(1), glyph(3), glyph(0), glyph(1)]);

        assert!(!uploads.resolve_compact_unfaded(false, false, &all_safe, 0..4));
        assert!(!uploads.resolve_compact_unfaded(false, true, &all_safe, 0..4));
        // Fast path stays unfaded when no spatial slot blocks it, even with empty `glyphs`.
        assert!(uploads.resolve_compact_unfaded(true, false, &empty, 0..8));
        // A plan with neither payload nor kept run slots, truncated, and inverted ranges fail safe.
        assert!(!uploads.resolve_compact_unfaded(true, true, &empty, 0..8));
        assert!(!uploads.resolve_compact_unfaded(true, true, &all_safe, 0..10));
        #[allow(clippy::reversed_empty_ranges)]
        let inverted = 4..2;
        assert!(!uploads.resolve_compact_unfaded(true, true, &all_safe, inverted));
        // Live CPU payload permits unfaded only when every glyph in range uses a safe slot.
        assert!(uploads.resolve_compact_unfaded(true, true, &all_safe, 0..4));
        assert!(!uploads.resolve_compact_unfaded(true, true, &mixed_fade, 0..4));
        assert!(!uploads.resolve_compact_unfaded(true, true, &mixed_opacity, 0..4));
        // Subrange excluding the disqualifying slot stays unfaded.
        assert!(uploads.resolve_compact_unfaded(true, true, &mixed_fade, 0..2));

        // After idle release (`SyncedIdle`) each run resolves from its kept spatial slot.
        let run = |page: f32, sid: u16| {
            (0..8).map(move |i| {
                Instance {
                    rect: [i as f32 * 9.0, 0.0, 8.0, 14.0],
                    uv: [4.0, 8.0, 0.0, 0.0],
                    fill: [1.0; 4],
                    clip: crate::NO_CLIP,
                    params: [0.0, crate::KIND_GLYPH, page, 1.0],
                    ..Instance::zeroed()
                }
                .with_spatial_id(sid)
            })
        };
        let instances: Vec<Instance> = run(0.0, 1).chain(run(1.0, 2)).collect();
        let mut released = CompactGlyphPlan::default();
        released.pack_with_lcd(&instances, false);
        assert_eq!(released.runs.len(), 2);
        released.release_cpu_payload();
        assert!(released.glyphs.is_empty());
        assert!(uploads.resolve_compact_unfaded(true, true, &released, 0..8));
        assert!(uploads.resolve_compact_unfaded(true, true, &released, 2..6));
        assert!(!uploads.resolve_compact_unfaded(true, true, &released, 8..16));
        assert!(!uploads.resolve_compact_unfaded(true, true, &released, 4..12));
    }

    #[test]
    fn active_spatial_nodes_reflects_prefix_identity_and_shrink() {
        let mut uploads = Uploads::default();
        assert!(uploads.active_spatial_nodes().is_empty());

        let bogus_zero = SpatialNode {
            offset: [99.0, -42.0],
            opacity: 0.0,
            ..SpatialNode::IDENTITY
        };
        let n1 = SpatialNode {
            offset: [8.0, 16.0],
            ..SpatialNode::IDENTITY
        };
        let n2 = SpatialNode {
            offset: [-4.0, 12.0],
            clip: [0.0, 0.0, 120.0, 80.0],
            ..SpatialNode::IDENTITY
        };
        let mut sp = SpatialUploadState::new();
        sp.update(&[bogus_zero, n1, n2]);
        uploads.spatial = Some(Box::new(sp));
        assert_eq!(uploads.active_spatial_nodes(), &[SpatialNode::IDENTITY, n1, n2]);

        let oversized = vec![n1; MAX_SPATIAL_NODES + 8];
        uploads.spatial.as_deref_mut().expect("spatial").update(&oversized);
        let full = uploads.active_spatial_nodes();
        assert_eq!(full.len(), MAX_SPATIAL_NODES);
        assert_eq!(full[0], SpatialNode::IDENTITY);
        assert_eq!(full[MAX_SPATIAL_NODES - 1], n1);

        uploads.spatial.as_deref_mut().expect("spatial").update(&[bogus_zero, n2]);
        assert_eq!(uploads.active_spatial_nodes(), &[SpatialNode::IDENTITY, n2]);

        uploads.spatial.as_deref_mut().expect("spatial").update(&[]);
        assert_eq!(uploads.active_spatial_nodes(), &[SpatialNode::IDENTITY]);
    }

    #[test]
    fn has_non_identity_tracks_identity_updates_and_oversized_clear() {
        let mut uploads = Uploads::default();
        assert!(!uploads.has_non_identity_spatial_nodes());

        let mut sp = SpatialUploadState::new();
        let mut all_id = vec![SpatialNode::IDENTITY; 26];
        all_id[0] = SpatialNode { offset: [99.0, 0.0], ..SpatialNode::IDENTITY };
        assert!(!sp.update(&all_id));
        uploads.spatial = Some(Box::new(sp));
        assert!(uploads.has_active_spatial_nodes());
        assert!(!uploads.has_non_identity_spatial_nodes());

        let moved = SpatialNode { offset: [4.0, 0.0], ..SpatialNode::IDENTITY };
        let mut oversized = vec![SpatialNode::IDENTITY; MAX_SPATIAL_NODES + 44];
        oversized[MAX_SPATIAL_NODES - 1] = moved;
        assert!(uploads.spatial.as_deref_mut().expect("spatial").update(&oversized));
        assert!(uploads.has_non_identity_spatial_nodes());

        // Clearing with `&[]` resets every previously non-identity slot back to IDENTITY.
        let sp_mut = uploads.spatial.as_deref_mut().expect("spatial");
        assert!(sp_mut.update(&[]));
        assert_eq!(sp_mut.nodes[MAX_SPATIAL_NODES - 1], SpatialNode::IDENTITY);
        assert_eq!(collect(sp_mut), vec![(MAX_SPATIAL_NODES - 1)..MAX_SPATIAL_NODES]);
        assert!(!uploads.has_active_spatial_nodes());
        assert!(!uploads.has_non_identity_spatial_nodes());
    }

    #[test]
    fn slot_gen_tracks_raw_bits_shrink_and_wrap_without_bumping_neighbors() {
        let mut uploads = Uploads::default();
        assert_eq!(uploads.spatial_gen(), 0);
        assert_eq!(uploads.spatial_slot_gens(), &[0; MAX_SPATIAL_NODES]);

        let mut sp = SpatialUploadState::new();
        assert_eq!(sp.spatial_gen, 0);
        assert_eq!(sp.slot_gen[1], 1);

        let pos = SpatialNode { offset: [0.0, 0.0], ..SpatialNode::IDENTITY };
        let neg = SpatialNode { offset: [-0.0, 0.0], ..SpatialNode::IDENTITY };
        let nan_a = SpatialNode { offset: [f32::from_bits(0x7fc0_0001), 0.0], ..SpatialNode::IDENTITY };
        let nan_b = SpatialNode { offset: [f32::from_bits(0x7fc0_0002), 0.0], ..SpatialNode::IDENTITY };

        assert!(!sp.update(&[SpatialNode::IDENTITY, pos, SpatialNode::IDENTITY]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (1, 1, 0));

        assert!(sp.update(&[SpatialNode::IDENTITY, neg, SpatialNode::IDENTITY]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (2, 1, 1));

        assert!(sp.update(&[SpatialNode::IDENTITY, nan_a, SpatialNode::IDENTITY]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (3, 1, 2));
        assert!(!sp.update(&[SpatialNode::IDENTITY, nan_a, SpatialNode::IDENTITY]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (3, 1, 2));
        assert!(sp.update(&[SpatialNode::IDENTITY, nan_b, SpatialNode::IDENTITY]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (4, 1, 3));

        // Shrinking past an already-IDENTITY slot still bumps its slot_gen without GPU dirty bytes.
        let _ = collect(&mut sp);
        assert!(!sp.update(&[SpatialNode::IDENTITY, nan_b]));
        assert!(collect(&mut sp).is_empty());
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (4, 2, 4));

        // Wraparound skips 0.
        sp.slot_gen[1] = u32::MAX;
        assert!(sp.update(&[]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (1, 2, 5));
        assert!(!sp.update(&[]));
        assert_eq!((sp.slot_gen[1], sp.slot_gen[2], sp.spatial_gen), (1, 2, 5));

        uploads.spatial = Some(Box::new(sp));
        assert_eq!(uploads.spatial_gen(), 5);
        assert_eq!(uploads.spatial_slot_gens()[2], 2);
    }
}
