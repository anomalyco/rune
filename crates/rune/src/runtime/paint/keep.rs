//! Paint: a subtree that would paint what it painted last time copies it instead.
//!
//! Each paint records, for every node, what its subtree emitted (its instances and their marks,
//! its hits, the atlas pages its glyphs sample, its glyph count) and what that depended on: the
//! node's commit epoch (a node built again from its element gets a new one; a node a region kept
//! keeps its own), the per-node rows paint reads (`row_dy`, `row_h`, `row_mask`), and the hash of
//! the state it inherited (`Inh`). The next paint copies a subtree whose nodes are the same ones,
//! in the same shape, none of whose scene values were presented again since, under the same
//! inherited state, in a window whose shared paint state (scale, viewport, blending, the glyph
//! atlas's key, focus) is the same. What paint would read elsewhere, or as time passes, keeps a
//! node from being copied (`static_ok`, `dynamic_ok`, and what the paint of it found).
//!
//! Debug builds paint a subtree they would copy and say on stderr where the copy would differ.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

static EPOCH: AtomicU32 = AtomicU32::new(1);

/// A new commit epoch for a node built from its element.
pub(in crate::runtime) fn next_epoch() -> u32 { EPOCH.fetch_add(1, Ordering::Relaxed) }
#[inline]
pub(super) fn current_epoch() -> u32 { EPOCH.load(Ordering::Relaxed) }

const NONE: u32 = u32::MAX;

/// Per-node bitflags packed into `PaintKeep::scan_flags` (`7 Vec<bool> -> 1 Vec<u8>`).
pub(in crate::runtime::paint) const SCAN_MOVED: u8 = 1 << 0;
pub(in crate::runtime::paint) const SCAN_CLEAN: u8 = 1 << 1;
pub(in crate::runtime::paint) const SCAN_FITS: u8 = 1 << 2;
pub(in crate::runtime::paint) const SCAN_RANGED: u8 = 1 << 3;
pub(in crate::runtime::paint) const SCAN_KEEP: u8 = 1 << 4;
pub(in crate::runtime::paint) const SCAN_LIFTED_EXCL: u8 = 1 << 5;
pub(in crate::runtime::paint) const SCAN_DYNAMIC_EXCL: u8 = 1 << 6;
pub(in crate::runtime::paint) const SCAN_LAYOUT_CAND: u8 = 1 << 7;

/// `PaintRec::flags` bits.
const REC_FLAG_FITS: u8 = 1 << 0;
const REC_FLAG_OWN_HIT: u8 = 1 << 1;
const REC_FLAG_KEPT_COPY: u8 = 1 << 2;
const REC_FLAG_LAYOUT_VIS: u8 = 1 << 3;
const REC_FLAG_KEEP: u8 = 1 << 4;
const REC_FLAG_TEXT_ELIDED: u8 = 1 << 5;

/// 24-bit `extra_base` sentinel when `range_mask == 0`, packed in `PaintRec::extra_base_and_slot`.
pub(in crate::runtime::paint) const EXTRA_NONE: u32 = 0x00FF_FFFF;
const EXTRA_BASE_MASK: u32 = 0x00FF_FFFF;
const CAPTURE_SLOT_SHIFT: u32 = 24;
/// `PaintRec::inst_len` sentinel when `inst_end - inst_start >= u16::MAX` (`inst_end` in `RANGE_GLYPHS`).
pub(in crate::runtime::paint) const INST_LEN_OVERFLOW: u16 = u16::MAX;

/// `PaintRec::range_mask` bits for secondary `[u32; 2]` entries in `rec_extras` / `prev_rec_extras`.
pub(in crate::runtime::paint) const RANGE_HITS: u8 = 1 << 0;
pub(in crate::runtime::paint) const RANGE_WHEEL: u8 = 1 << 1;
pub(in crate::runtime::paint) const RANGE_OVERLAY: u8 = 1 << 2;
pub(in crate::runtime::paint) const RANGE_HELP: u8 = 1 << 3;
pub(in crate::runtime::paint) const RANGE_DROP: u8 = 1 << 4;
pub(in crate::runtime::paint) const RANGE_PAGES: u8 = 1 << 5;
pub(in crate::runtime::paint) const RANGE_IMAGES: u8 = 1 << 6;
/// Stores `[glyphs, inst_end]` when `glyphs > 0` or `inst_len == INST_LEN_OVERFLOW`.
pub(in crate::runtime::paint) const RANGE_GLYPHS: u8 = 1 << 7;
pub(in crate::runtime::paint) const RANGE_STD_MASK: u8 = !RANGE_GLYPHS;
pub(in crate::runtime::paint) const RANGE_HIT_ANY: u8 =
    RANGE_HITS | RANGE_WHEEL | RANGE_OVERLAY | RANGE_HELP | RANGE_DROP;

#[derive(Clone, Copy)]
pub(in crate::runtime) struct PaintRec {
    pub(in crate::runtime::paint) id: NodeId,
    own: u64,
    pub(in crate::runtime::paint) inh: u64,
    epoch: u32,
    up: u32,
    pub(in crate::runtime::paint) end: u32,
    pub(in crate::runtime::paint) inst_start: u32,
    /// Low 24 bits: `extra_base` (`EXTRA_NONE` when absent); high 8 bits: `capture_slot`.
    extra_base_and_slot: u32,
    /// Instance count (`inst_end - inst_start`), or `INST_LEN_OVERFLOW` when spilled to `RANGE_GLYPHS`.
    inst_len: u16,
    pub(in crate::runtime::paint) range_mask: u8,
    flags: u8,
}
const _: () = assert!(std::mem::size_of::<PaintRec>() == 48);

/// Output buffer start indices `[inst, hits, wheel, overlay, help, drop, pages, images]`
/// captured before copying a kept subtree.
pub(super) type KeepBases = [usize; 8];

/// Output buffer start offsets pushed onto `PaintKeep::open_starts` in lockstep with `PaintKeep::open`.
#[derive(Clone, Copy, Default)]
struct OpenRanges {
    hits: u32,
    wheel: u32,
    overlay: u32,
    help: u32,
    drop: u32,
    pages: u32,
    images: u32,
    glyphs: u32,
}

impl Default for PaintRec {
    fn default() -> Self {
        PaintRec {
            id: NodeId(u64::MAX), own: 0, inh: 0, epoch: 0, up: 0, end: 0, inst_start: 0,
            extra_base_and_slot: EXTRA_NONE, inst_len: 0, range_mask: 0, flags: 0,
        }
    }
}

#[derive(Default)]
pub(in crate::runtime) struct PaintKeep {
    pub(in crate::runtime) cycles: cycle::CyclePaint,
    pub(in crate::runtime::paint) recs: Vec<PaintRec>,
    pub(in crate::runtime::paint) prev: Vec<PaintRec>,
    pub(in crate::runtime::paint) rec_extras: Vec<[u32; 2]>,
    pub(in crate::runtime::paint) prev_rec_extras: Vec<[u32; 2]>,
    shift: Vec<shift::ShiftRec>,
    prev_shift: Vec<shift::ShiftRec>,
    pub(in crate::runtime::paint) shift_origins: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) prev_shift_origins: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) instances: Vec<Instance>,
    pub(in crate::runtime::paint) marks: Vec<u32>,
    /// Whether the swapped-in `marks` buffer may contain any non-zero entry (O(1) skip when false).
    pub(super) has_marks: bool,
    pub(in crate::runtime::paint) hits: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) wheel: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) overlay: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    pub(in crate::runtime::paint) drop: Vec<(NodeId, [f32; 4], usize)>,
    pub(in crate::runtime::paint) retained: super::retained::keep::RetainedKeepState,
    drawn: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) drawn_scale: Vec<f32>,
    pub(in crate::runtime::paint) seen: super::state::BitVec,
    inh: Vec<Inh>,
    inh_clips: Vec<([f32; 4], [f32; 4])>,
    inh_cold: Vec<InhCold>,
    pub(in crate::runtime::paint) inh_mods: Vec<inh::InhMod>,
    sticky_frame: inh::StickyFrameTable,
    pages: Vec<(u16, u32)>,
    prev_pages: Vec<(u16, u32)>,
    pub(in crate::runtime) images: Vec<crate::pixels::Held>,
    prev_images: Vec<crate::pixels::Held>,
    pub(super) dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    pub(super) prev_dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    /// Nodes presented again since the last paint.
    pub(in crate::runtime) moved: Vec<NodeId>,
    /// The window's shared paint state at the last paint, when it could be kept from.
    key: Option<u64>,
    /// Focus state at the last recorded paint, used to dirty only affected nodes instead of
    /// invalidating `key` across the whole window.
    prev_focus: Option<String>,
    prev_focus_flags: (bool, bool, bool),
    prev_default_ring: Option<NodeId>,
    /// Live nodes whose link hover/press/focus state was active on the previous paint.
    prev_link_nodes: [Option<NodeId>; 2],
    /// This paint copies what it can, and records what it paints (Pass 0 when raised/lifted exist).
    pub(in crate::runtime::paint) on: bool,
    pub(in crate::runtime::paint) recording: bool,
    has_lifted: bool,
    pub(in crate::runtime::paint) in_lifted: bool,
    /// Blend space (`srgb_blend`) that the current `RuntimeCore::instances` stream was painted in.
    pub(in crate::runtime::paint) built_srgb_blend: Option<bool>,
    /// Frames stepped, and the one the last paint ran in: a second paint in a frame paints all.
    pub(in crate::runtime) frame: u64,
    painted: u64,
    /// Global `(global_clock, 0, text_epoch, outlines.generation)` stamp for mid-frame invalidations.
    atlas_stamp: (u64, u64, u64, u64),
    /// Per-page glyph atlas generation tracker for scoped eviction invalidation.
    page_track: pages::PageTrack,
    /// Whether this frame recorded or copied any translation-only Windfoil outline glyphs.
    pub(super) has_outlines: bool,
    /// Whether the previous frame kept Windfoil outline glyphs (pins `OutlineStore` across frames).
    pub(in crate::runtime::paint) prev_has_outlines: bool,
    /// `atlas.missed()` at `keep_open` so a capacity-missed (`Unplaced`) glyph never keeps.
    node_missed: u64,
    /// Current node emitted non-quantized shape triangles (expanded strokes or gradient meshes)
    /// whose `f32` vertex placement is not associative under `Instance::translate_geometry`.
    pub(in crate::runtime::paint) node_unquantized_tri: bool,
    /// This paint's nodes: last paint's index of each, one past each subtree, whether each
    /// subtree is as it was.
    pub(in crate::runtime::paint) old: Vec<u32>,
    end: Vec<u32>,
    /// Bitpacked per-node scan flags (`SCAN_MOVED`, `SCAN_CLEAN`, `SCAN_FITS`, `SCAN_RANGED`,
    /// `SCAN_KEEP`, `SCAN_LIFTED_EXCL`) replacing 6 separate `Vec<bool>` buffers.
    pub(in crate::runtime::paint) scan_flags: Vec<u8>,
    pub(super) fits_stamp: Option<(u64, u32, usize)>,
    pub(super) base_cache: Option<(scan::InhBaseKey, u64)>,
    /// Per-frame `prev -> cur` side-table handle remaps across sibling `keep_copy` calls.
    clip_remap: Vec<u16>,
    cold_remap: Vec<u32>,
    mod_remap: Vec<u32>,
    origin_remap: Vec<u32>,
    sticky_remap: Vec<u16>,
    /// `nodes_gen` of `recs` / `prev` / `end` for O(1) same-topology `keep_begin` reuse.
    cur_nodes_gen: Option<u64>,
    prev_nodes_gen: Option<u64>,
    old_identity_len: Option<usize>,
    end_nodes_gen: Option<u64>,
    same_topo: scan::SameTopoState,
    prev_plain_own: Option<u64>,
    prev_any_screen_box: bool,
    /// What `keep_begin` found for each node while copying is on: its own key, so `keep_open`
    /// doesn't ask again.
    own_at: Vec<u64>,
    /// One past the highest node recorded this paint: the records a layer's backpatch can touch.
    pub(in crate::runtime::paint) hi: usize,
    open: Vec<usize>,
    open_starts: Vec<OpenRanges>,
    /// Last paint's index of each node by id, built when this paint's order leaves last paint's.
    pub(in crate::runtime::paint) by_id: HashMap<NodeId, u32>,
    cur_max_id: u64,
    prev_max_id: u64,
    /// Viewport bounds in device pixels for this paint pass, and from the previous pass.
    vp: [f32; 4],
    prev_vp: [f32; 4],
    /// Debug builds: the last paint's index of a subtree painted to check its copy.
    #[cfg(debug_assertions)] verify: Vec<u32>,
    #[cfg(debug_assertions)] verify_shift: Vec<Option<shift::ShiftPlan>>,
    #[cfg(debug_assertions)] verify_layout_shift: Vec<Option<layout_shift::LayoutShiftPlan>>,
    #[cfg(debug_assertions)] verify_span: (usize, usize),
    /// Debug/tests: execute actual keep copies instead of the verify pass (`Runtime::set_paint_keep_copies`).
    #[cfg(any(test, debug_assertions))]
    pub(in crate::runtime) force_copy: bool,
    /// Tests: nodes copied (or verified as copyable) in the last paint.
    #[cfg(test)]
    pub(in crate::runtime) last_kept: usize,
    /// Tests: whether the last `keep_begin` hit `same_topo_known` and `fast_clean_own`.
    #[cfg(test)]
    pub(in crate::runtime) last_same_topo_fast: bool,
    #[cfg(test)]
    pub(in crate::runtime) last_clean_span_fast: bool,
    #[cfg(test)]
    pub(in crate::runtime::paint) last_slack_text_hits: usize,
    /// Tests: suppress strict-mode panic in `record_mismatch` when intentionally probing a mismatch.
    #[cfg(test)]
    pub(in crate::runtime) allow_check_mismatch: bool,
    /// Tests: records moved down after a folded scope, over the runtime's life.
    #[cfg(test)]
    unmarked: usize,
    /// Nodes copied this paint, and why the others weren't as they were (`RUNE_PAINT_KEEP_LOG`).
    kept: usize,
    /// Nodes copied without a scroll/rigid shift this paint (O(1) gate for upload-prefix certification).
    pub(in crate::runtime::paint) unshifted_kept: usize,
    /// Per-frame paint-keep reuse counts (reset each frame step, populated on `keep_end`).
    pub(in crate::runtime) frame_hits: u32,
    pub(in crate::runtime) frame_misses: u32,
    /// Latched from `frame::stage::obs_active()` at frame start; miss-reason tracking is off when false.
    pub(in crate::runtime) track_reasons: bool,
    pub(in crate::runtime) frame_paint_passes: u8,
    pub(in crate::runtime) frame_unshifted_hits: u64,
    pub(in crate::runtime) frame_exec_path: crate::frame::stage::FrameExecPath,
    pub(in crate::runtime) stats: crate::frame::stage::PaintKeepFastPathSnapshot,
    pass_unshifted_hits: u64,
    pass_miss_reasons: [u64; crate::frame::stage::PaintKeepMissReason::COUNT],
    global_miss_reason: Option<crate::frame::stage::PaintKeepMissReason>,
    last_same_topo: bool,
    last_evicted_pages: u32,
    why: [usize; 6],
    /// The next paint paints everything (the raster check's fresh paint).
    pub(in crate::runtime) off_once: bool,
    /// Same-frame retained fallback retry pass: preserves `k.on` and `scan_flags` for clean
    /// subtrees outside the retried scrollport without triggering `second`-paint invalidation.
    pub(super) in_retry: bool,
    /// Debug builds: count of unshifted `keep_check` mismatches observed.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) check_mismatches: usize,
    /// Debug builds: count of scroll-shifted `check_shifted` mismatches observed.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) verify_mismatches: usize,
    /// Debug builds: panic on any self-check mismatch for this runtime (`Runtime::set_paint_keep_strict`).
    #[cfg(debug_assertions)]
    pub(in crate::runtime) strict_check: bool,
}

/// Previous paint frame's swapped hit and geometry slices kept by [`PaintKeep`].
pub(super) struct PrevHitGeom<'a> {
    pub(super) hits: &'a [(NodeId, [f32; 4])],
    #[cfg(any(target_os = "windows", test))]
    pub(super) help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    pub(super) drawn: &'a [[f32; 4]],
    pub(super) drawn_scale: &'a [f32],
    pub(super) inh: &'a [Inh],
    pub(super) inh_clips: &'a [([f32; 4], [f32; 4])],
    pub(super) inh_cold: &'a [InhCold],
    pub(super) inh_mods: &'a [inh::InhMod],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    pub(super) fn inh_turn_at(&self, i: usize) -> u32 {
        inh::resolve_inh_mod(&self.inh[i], self.inh_mods).turn
    }
    #[inline(always)]
    pub(super) fn drawn_scale_at(&self, i: usize) -> f32 {
        self.drawn_scale.get(i).copied().unwrap_or(1.0)
    }

    #[inline(always)]
    pub(super) fn inh_clip_at(&self, i: usize) -> [f32; 4] {
        inh::resolve_inh_clips(&self.inh[i], self.inh_clips, self.inh_cold).0
    }
}

impl PaintKeep {
    #[inline(always)]
    pub(in crate::runtime::paint) fn scan_flag(&self, i: usize, bit: u8) -> bool {
        self.scan_flags.get(i).is_some_and(|&f| f & bit != 0)
    }

    #[inline(always)]
    pub(super) fn vp_changed(&self) -> bool {
        self.vp.map(f32::to_bits) != self.prev_vp.map(f32::to_bits)
    }

    /// Bitmask of viewport edges whose effective intersection with `(clip, paint_clip)` changed
    /// between `prev_vp` and `vp`. Edges where both clips already lie inside both viewports clear
    /// their bit so fixed-clip subtrees reuse across distant viewport resizes; fails closed when
    /// either viewport or clip is empty or non-finite.
    #[inline]
    pub(super) fn effective_vp_changed_edges(&self, clip: [f32; 4], paint_clip: [f32; 4]) -> u8 {
        let (prev_vp, cur_vp) = (self.prev_vp, self.vp);
        let raw = reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp);
        if raw == 0
            || !prev_vp
                .iter()
                .chain(&cur_vp)
                .chain(&clip)
                .chain(&paint_clip)
                .all(|v| v.is_finite())
            || !(prev_vp[2] > prev_vp[0]
                && prev_vp[3] > prev_vp[1]
                && cur_vp[2] > cur_vp[0]
                && cur_vp[3] > cur_vp[1]
                && clip[2] > clip[0]
                && clip[3] > clip[1]
                && paint_clip[2] > paint_clip[0]
                && paint_clip[3] > paint_clip[1])
        {
            return raw;
        }
        let mut eff = 0u8;
        if (raw & (1 << 0)) != 0
            && !(clip[0] >= prev_vp[0]
                && clip[0] >= cur_vp[0]
                && paint_clip[0] >= prev_vp[0]
                && paint_clip[0] >= cur_vp[0])
        {
            eff |= 1 << 0;
        }
        if (raw & (1 << 1)) != 0
            && !(clip[1] >= prev_vp[1]
                && clip[1] >= cur_vp[1]
                && paint_clip[1] >= prev_vp[1]
                && paint_clip[1] >= cur_vp[1])
        {
            eff |= 1 << 1;
        }
        if (raw & (1 << 2)) != 0
            && !(clip[2] <= prev_vp[2]
                && clip[2] <= cur_vp[2]
                && paint_clip[2] <= prev_vp[2]
                && paint_clip[2] <= cur_vp[2])
        {
            eff |= 1 << 2;
        }
        if (raw & (1 << 3)) != 0
            && !(clip[3] <= prev_vp[3]
                && clip[3] <= cur_vp[3]
                && paint_clip[3] <= prev_vp[3]
                && paint_clip[3] <= cur_vp[3])
        {
            eff |= 1 << 3;
        }
        eff
    }

    /// Returns `true` when `node_idx`'s subtree is not recorded as shift-safe (`SHIFT_VIS` cleared
    /// or `PaintKeep` recording inactive), so retained fallback must fail closed instead of
    /// translating previously emitted instances.
    #[inline]
    pub(in crate::runtime::paint) fn subtree_shift_vis_cleared(&self, node_idx: usize) -> bool {
        !self.recording
            || self.in_lifted
            || self.shift.get(node_idx).is_none_or(|sr| (sr.flags & shift::SHIFT_VIS) == 0 || sr.contain != 0)
    }


    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_inh_clips_of(&self, h: &Inh) -> ([f32; 4], [f32; 4]) {
        inh::resolve_inh_clips(h, &self.inh_clips, &self.inh_cold)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_inh_mod_of(&self, h: &Inh) -> &inh::InhMod {
        inh::resolve_inh_mod(h, &self.inh_mods)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.shift_origins, sr.origin_id)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.prev_shift_origins, sr.origin_id)
    }

    /// Read-only view of the previous paint frame's swapped hit/help/drawn/inherited buffers.
    #[inline]
    pub(super) fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
        PrevHitGeom {
            hits: &self.hits,
            #[cfg(any(target_os = "windows", test))]
            help: &self.help,
            drawn: &self.drawn,
            drawn_scale: &self.drawn_scale,
            inh: &self.inh,
            inh_clips: &self.inh_clips,
            inh_cold: &self.inh_cold,
            inh_mods: &self.inh_mods,
        }
    }

}

fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| rune_core::env::var_os("RUNE_PAINT_KEEP").is_some_and(|v| v == "0"))
}

fn log_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| match rune_core::env::var_os("RUNE_PAINT_KEEP_LOG") {
        None => 0,
        Some(v) if v == "0" => 0,
        Some(v) if v == "2" => 2,
        Some(_) => 1,
    })
}

#[inline]
fn logging() -> bool { log_level() != 0 }

#[inline(always)]
fn bits(h: &mut rune_motion::Fx, v: &[f32]) {
    // Two values a word: half the hasher's rounds.
    let (pairs, rem) = v.as_chunks::<2>();
    for p in pairs {
        h.write_u64(u64::from(p[0].to_bits()) | u64::from(p[1].to_bits()) << 32);
    }
    if let [x] = rem {
        h.write_u32(x.to_bits());
    }
}

#[cfg(debug_assertions)]
pub(super) use inh::inh_key;
pub(super) use inh::inh_keys;
pub(super) use scan::inh_keys_for;
pub(super) use shift::inh_key_from_base;

impl RuntimeCore {
    /// Before a paint clears them: last paint's output and side tables become the record copies
    /// come from.
    pub(in crate::runtime) fn keep_swap(&mut self) {
        let had_markers = self.paint.has_compositor_markers;
        let k = &mut self.paint.keep;
        k.page_track.swap(&self.text.atlas);
        k.has_marks = had_markers;
        k.prev_has_outlines = k.has_outlines;
        k.has_outlines = false;
        k.cycles.begin(self.commit.commits);
        std::mem::swap(&mut self.instances, &mut k.instances);
        // Reserve twin headroom (`1.125×` below 128 KiB, coarse power-of-two buckets at >= 128 KiB)
        // so small views avoid `RawVec` 2× doubling, large scenes avoid `Malloc Large` VM-region
        // churn, and swaps never copy stale peak capacity.
        self.instances.clear();
        let prev_inst = k.instances.len();
        reserve_twin_headroom(&mut self.instances, prev_inst.max(usize::from(!self.tree.nodes.is_empty())), 64);
        reserve_twin_headroom(&mut k.instances, prev_inst, 64);
        use std::mem::swap;
        if self.track_marks {
            swap(&mut self.marks, &mut k.marks);
            self.marks.clear();
            reserve_twin_headroom(&mut self.marks, k.marks.len(), 64);
        } else {
            if self.marks.capacity() > 0 { self.marks = Vec::new(); }
            if k.marks.capacity() > 0 { k.marks = Vec::new(); }
        }
        swap(&mut self.paint.drawn, &mut k.drawn);
        swap(&mut self.paint.drawn_scale, &mut k.drawn_scale);
        swap(&mut self.paint.seen, &mut k.seen);
        swap(&mut self.paint.inh_scratch, &mut k.inh);
        swap(&mut self.scroll.sticky_frame, &mut k.sticky_frame);
        swap(&mut k.recs, &mut k.prev);
        swap(&mut k.shift, &mut k.prev_shift);
        // Reserve twin headroom across swap buffers (never copying stale peak capacity).
        swap_twin(&mut k.rec_extras, &mut k.prev_rec_extras, true, 64);
        swap_twin(&mut self.hit.hits, &mut k.hits, false, 64);
        swap_twin(&mut self.hit.wheel_hits, &mut k.wheel, false, 32);
        swap_twin(&mut self.hit.overlay_hits, &mut k.overlay, false, 32);
        swap_twin(&mut self.hit.help_hits, &mut k.help, false, 32);
        swap_twin(&mut self.hit.drop_hits, &mut k.drop, false, 32);
        swap_twin(&mut self.paint.inh_clips, &mut k.inh_clips, true, 32);
        swap_twin(&mut self.paint.inh_cold, &mut k.inh_cold, true, 32);
        swap(&mut self.paint.inh_mods, &mut k.inh_mods); self.paint.inh_mods.clear();
        let mod_need = k.inh_mods.len().max(usize::from(!self.tree.nodes.is_empty()));
        reserve_twin_headroom(&mut self.paint.inh_mods, mod_need, 32);
        self.paint.inh_mods_anim_base = None;
        swap_twin(&mut k.shift_origins, &mut k.prev_shift_origins, true, 32);
        swap_twin(&mut k.pages, &mut k.prev_pages, true, 64);
        swap_twin(&mut k.images, &mut k.prev_images, true, 64);
        swap_twin(&mut k.dot_cycles, &mut k.prev_dot_cycles, true, 16);
        let n_nodes = self.tree.nodes.len();
        #[cfg(test)]
        let (kept_recs, kept_shift) = (k.recs.len().min(n_nodes), k.shift.len().min(n_nodes));
        resize_no_zerofill(&mut k.recs, n_nodes, PaintRec::default());
        resize_no_zerofill(&mut k.shift, n_nodes, shift::ShiftRec::default());
        #[cfg(test)]
        {
            let poison_rec = PaintRec { id: NodeId(u64::MAX - 1), ..PaintRec::default() };
            k.recs[..kept_recs].fill(poison_rec);
            k.shift[..kept_shift].fill(shift::ShiftRec {
                inh_base: u64::MAX,
                ..shift::ShiftRec::default()
            });
        }
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.swap();
        k.clip_remap.clear();
        k.clip_remap.resize(k.inh_clips.len(), 0);
        k.cold_remap.clear();
        k.cold_remap.resize(k.inh_cold.len(), 0);
        k.mod_remap.clear(); reserve_twin_headroom(&mut k.mod_remap, mod_need, 32);
        k.mod_remap.resize(k.inh_mods.len(), 0);
        k.origin_remap.clear();
        k.origin_remap.resize(k.prev_shift_origins.len(), 0);
        k.sticky_remap.clear();
        k.sticky_remap.resize(k.sticky_frame.frames_len(), 0);
        k.prev_vp = k.vp;
        k.prev_nodes_gen = k.cur_nodes_gen.take();
        k.prev_max_id = k.cur_max_id;
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.unshifted_kept = 0;
        #[cfg(test)]
        { k.last_slack_text_hits = 0; }
        k.base_cache = None;
        k.in_retry = false;
    }

    /// Whether this paint copies what it can, from the window's shared state, and if so which
    /// of its subtrees are as last paint left them.
    pub(in crate::runtime) fn keep_begin(&mut self, tree_order: bool, vp: [f32; 4], default_ring: Option<usize>, sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]) {
        let retry_pass = std::mem::take(&mut self.paint.keep.in_retry);
        self.paint.keep.reset_pass_telemetry();
        self.paint.keep.frame_paint_passes = self.paint.keep.frame_paint_passes.saturating_add(1);
        let second = !retry_pass && self.paint.keep.painted == self.paint.keep.frame;
        self.paint.keep.painted = self.paint.keep.frame;
        // Flying flights still paint out of order dynamically; `.raise()` and lifted anchors are
        // excluded per-node (lifted subtrees + ancestors) so Pass-0 sibling subtrees keep cleanly.
        let flying = !self.motion.flying.is_empty();
        let has_lifted = !flying && (self.tree.has_raise || self.paint.has_lifted_anchors());
        let shareable = !flying && self.motion.flights().is_empty() && self.paint.paint_rank.is_none()
            && !self.commit.defaults.force_focus_rings && !disabled() && !self.paint.is_snapshot();
        let cur_focus = self.kbd.focus.path();
        let cur_focus_flags = (self.kbd.focus.keyboard(), self.kbd.focus.shown(), self.kbd.focus.entered_by_keys());
        let cur_default_ring = default_ring.map(|i| self.tree.nodes[i].id);
        let cur_links = self.active_link_nodes();
        let key = shareable.then(|| {
            let mut h = rune_motion::Fx::default();
            bits(&mut h, &[self.env.scale]);
            (self.paint.srgb_blend, self.paint.native_dot_cycles, self.time_scale > 0.0, self.track_marks, self.reduced_motion, self.host.system_reduced_transparency, self.host.system_invert_colors, self.env.system_dark, self.text.emit_key_global(), self.tree.has_sticky, tree_order).hash(&mut h);
            let ring = self.default_focus_ring();
            bits(&mut h, &[ring.width, ring.offset, ring.color.r, ring.color.g, ring.color.b, ring.color.a]);
            h.finish()
        });
        if logging() && !shareable {
            eprintln!("rune: paint keep off: text flights {}, flying {}, rank {}", self.motion.flights().len(), self.motion.flying.len(), self.paint.paint_rank.is_some());
        }
        let is_snap = self.paint.is_snapshot();
        let atlas_stamp = self.keep_atlas_stamp();
        let k = &mut self.paint.keep;
        let prev_stamp = k.atlas_stamp;
        let evicted_pages = k.page_track.begin(&self.text.atlas);
        (k.recording, k.has_lifted, k.in_lifted, k.atlas_stamp) = (!flying && !is_snap, has_lifted, false, atlas_stamp);
        let retry_stamp_ok = !retry_pass
            || (prev_stamp.0 == atlas_stamp.0
                && prev_stamp.2 == atlas_stamp.2
                && (!k.prev_has_outlines || prev_stamp.3 == atlas_stamp.3));
        let prev_hits_ok = k.prev.first().is_some_and(|r| {
            r.capture_slot() != super::retained::keep::BASE_CAPTURE_SLOT || {
                let ex = &k.prev_rec_extras;
                r.hits(ex)[1] as usize <= k.hits.len()
                    && r.wheel(ex)[1] as usize <= k.wheel.len()
                    && r.overlay(ex)[1] as usize <= k.overlay.len()
                    && r.help(ex)[1] as usize <= k.help.len()
                    && r.drop_hits(ex)[1] as usize <= k.drop.len()
            }
        });
        let prev_key = k.key;
        let was_off_once = std::mem::take(&mut k.off_once);
        k.on = key.is_some() && key == prev_key && !second && retry_stamp_ok && !was_off_once && prev_hits_ok;
        (k.key, k.vp) = (key, vp);
        let n = self.tree.nodes.len();
        #[cfg(debug_assertions)] {
            k.verify.clear(); k.verify_shift.clear(); k.verify_layout_shift.clear(); k.verify_span = (0, 0);
            if !k.force_copy { k.verify.resize(n, NONE); k.verify_shift.resize(n, None); }
        }
        if retry_pass && k.recording && k.on && k.scan_flags.len() == n && k.own_at.len() == n && k.end.len() == n && k.old.len() == n {
            self.keep_finish_retry_begin(evicted_pages);
            layout_shift::clear_layout_cand(&mut self.paint.keep.scan_flags);
            return;
        }
        if !k.recording {
            k.prev_plain_own = None;
            k.clear_same_id_topo();
            if k.track_reasons {
                k.record_begin_off(n, flying || !self.motion.flights().is_empty(), prev_key, key, retry_stamp_ok, false);
            }
            scan::sync_focus_stamp(k, cur_focus, cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        #[cfg(test)]
        debug_assert!(
            k.prev.iter().all(|r| r.id != NodeId(u64::MAX - 1)),
            "paint keep: uninitialized PaintRec survived previous recorded paint"
        );
        if has_lifted || tree_order {
            k.recs.fill(PaintRec::default());
            k.shift.fill(shift::ShiftRec::default());
        }
        let (nodes_gen, cur_epoch, text_fill_gen, prev_gen) = (self.tree.nodes_gen(), current_epoch(), self.tree.text_fill_gen, k.prev_nodes_gen);
        let same_topo_known = prev_gen.is_some_and(|pg| (pg == nodes_gen || k.same_topo.matches(pg, nodes_gen, n)) && k.prev.len() == n);
        let clean_spans_ok = same_topo_known && prev_gen.is_some_and(|pg| k.same_topo.clean_spans_valid(pg, nodes_gen, n, cur_epoch, text_fill_gen));
        let fits_stamp = (nodes_gen, cur_epoch, n);
        let preserve_fits = k.scan_flags.len() == n && (k.fits_stamp == Some(fits_stamp) || (clean_spans_ok && k.fits_stamp.is_some_and(|(fg, _, fn_)| Some(fg) == prev_gen && fn_ == n)));
        if preserve_fits {
            for f in &mut k.scan_flags { *f &= SCAN_FITS; }
        } else {
            k.scan_flags.clear(); reserve_twin_headroom(&mut k.scan_flags, n, 64); k.scan_flags.resize(n, 0);
            k.fits_stamp = None;
        }
        let has_ranged = !sel.is_empty() || !marks.is_empty();
        if has_ranged {
            for r in sel.iter().chain(marks) {
                if let Some(at) = k.scan_flags.get_mut(r.0) { *at |= SCAN_RANGED; }
            }
        }
        if has_lifted { scan::prepare_lifted(self, tree_order); }
        let k = &mut self.paint.keep;
        let same_topo = if same_topo_known {
            debug_assert!(k.prev.iter().enumerate().all(|(i, r)| r.id == self.tree.nodes[i].id));
            if k.old_identity_len != Some(n) {
                k.old.clear(); reserve_twin_headroom(&mut k.old, n, 64); k.old.extend(0..n as u32);
                k.old_identity_len = Some(n);
            }
            k.cur_max_id = k.prev_max_id;
            true
        } else {
            k.old_identity_len = None;
            let (cur_max, struct_same) = scan::match_prev_ids(&self.tree.nodes, &k.prev, k.prev_max_id, &mut k.old, &mut k.by_id);
            k.cur_max_id = cur_max;
            if struct_same { k.old_identity_len = Some(n); } else { k.end_nodes_gen = None; }
            struct_same
        };
        let (prev_plain_own, prev_any_screen_box) = (k.prev_plain_own, k.prev_any_screen_box);
        scan::fill_fits(self, clean_spans_ok && preserve_fits);
        if !self.paint.keep.on {
            let first_plain_own = (!has_lifted).then(|| scan::compute_plain_own(self)).flatten();
            let k = &mut self.paint.keep;
            k.prev_plain_own = first_plain_own;
            k.same_topo.text_fill_gen_at_paint = text_fill_gen;
            if k.track_reasons {
                k.record_begin_off(n, flying || !self.motion.flights().is_empty(), prev_key, key, retry_stamp_ok, true);
            }
            scan::sync_focus_stamp(k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        let k = &mut self.paint.keep;
        scan::mark_focus_dirty(&self.tree, k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
        scan::mark_links_dirty(&self.tree, k, cur_links);
        for f in &mut k.scan_flags { if (*f & SCAN_MOVED) != 0 { *f |= SCAN_LAYOUT_CAND; } }
        for id in &k.moved {
            if let Some(&i) = self.tree.node_index.get(id) && i < n { k.scan_flags[i] |= SCAN_MOVED; }
        }
        let reuse_end = same_topo && k.end_nodes_gen.is_some() && k.end_nodes_gen == k.prev_nodes_gen && k.end.len() == n;
        if !reuse_end {
            k.end.clear(); reserve_twin_headroom(&mut k.end, n, 64); k.end.resize(n, n as u32);
            k.open.clear();
        }
        k.own_at.clear(); reserve_twin_headroom(&mut k.own_at, n, 64);
        let scan_ctx = scan::prepare_scan_ctx(self);
        let fast_clean_own = (same_topo && reuse_end && clean_spans_ok && evicted_pages == 0 && !logging() && !scan_ctx.any_per_node_dynamic && !has_ranged && !has_lifted && !prev_any_screen_box && prev_plain_own.is_some() && prev_plain_own == scan_ctx.plain_own).then_some(scan_ctx.plain_own).flatten();
        let (mut clean_idx, mut i) = (0usize, 0usize);
        while i < n {
            if let Some(default_own) = fast_clean_own
                && let Some(&(cs, ce)) = self.paint.keep.same_topo.clean_spans.get(clean_idx)
                && cs as usize == i
            {
                clean_idx += 1;
                scan::finish_clean_span_fast(self, &scan_ctx, cs as usize, ce as usize, default_own);
                i = ce as usize;
                continue;
            }
            let parent = self.tree.nodes[i].parent();
            let (own, fit) = scan::own_and_dynamic(self, &scan_ctx, i);
            let k = &mut self.paint.keep;
            k.own_at.push(own);
            if fit { k.scan_flags[i] |= SCAN_KEEP; }
            if !reuse_end {
                while let Some(&r) = k.open.last() && parent.is_none_or(|p| r > p) {
                    k.end[r] = i as u32;
                    k.open.pop();
                }
                k.open.push(i);
            }
            let o = if same_topo { i as u32 } else { k.old[i] };
            let focus_or_link = (k.scan_flags[i] & SCAN_LAYOUT_CAND) != 0;
            k.scan_flags[i] &= !SCAN_LAYOUT_CAND;
            let moved = (k.scan_flags[i] & SCAN_MOVED) != 0;
            if logging() {
                let why = if !fit { 0 } else if o == NONE { 1 } else if moved { 2 } else if k.prev[o as usize].epoch != self.tree.nodes[i].epoch { 3 } else if k.prev[o as usize].own != own { 4 } else { 5 };
                k.why[why] += 1;
                if (why == 2 || why == 3) && log_level() == 2 {
                    eprintln!("rune: paint keep:   {} {}", if why == 2 { "moved" } else { "rebuilt" }, self.tree.nodes[i].path);
                }
            }
            if fit && o != NONE && !focus_or_link {
                let r = &k.prev[o as usize];
                let up = parent.map_or(0, |p| (i - p) as u32);
                if r.epoch == self.tree.nodes[i].epoch && r.own == own
                    && !pages::rec_touches_mask(r, &k.prev_rec_extras, &k.prev_pages, evicted_pages)
                {
                    if same_topo {
                        if r.up == up {
                            k.scan_flags[i] |= SCAN_LAYOUT_CAND;
                            if !moved { k.scan_flags[i] |= SCAN_CLEAN; }
                        }
                    } else if let Some(p) = parent {
                        let po = k.old[p];
                        if po != NONE && r.up > 0 && o >= r.up && o - r.up == po {
                            if r.up == up { k.scan_flags[i] |= SCAN_LAYOUT_CAND; }
                            if !moved && (r.up == up || self.tree.nodes[p].looping.is_none()) { k.scan_flags[i] |= SCAN_CLEAN; }
                        }
                    } else if r.up == 0 {
                        k.scan_flags[i] |= SCAN_LAYOUT_CAND;
                        if !moved { k.scan_flags[i] |= SCAN_CLEAN; }
                    }
                }
            }
            i += 1;
        }
        let k = &mut self.paint.keep;
        if !reuse_end { k.open.clear(); }
        k.end_nodes_gen = Some(nodes_gen);
        k.prev_plain_own = (!has_lifted).then_some(scan_ctx.plain_own).flatten();
        k.same_topo.text_fill_gen_at_paint = text_fill_gen;
        layout_shift::propagate_scan_flags(same_topo && reuse_end, &self.tree.nodes, &k.prev, &k.old, &k.end, &mut k.scan_flags);
        #[cfg(test)]
        {
            k.last_same_topo_fast = same_topo_known;
            k.last_clean_span_fast = fast_clean_own.is_some();
        }
        k.global_miss_reason = None;
        k.last_same_topo = same_topo;
        k.last_evicted_pages = evicted_pages;
    }

    #[inline]
    fn keep_atlas_stamp(&self) -> (u64, u64, u64, u64) {
        (self.text.atlas.global_clock(), 0, self.text.text_epoch(), self.text.atlas.outlines.generation())
    }
    #[inline]
    fn is_lifted_root(&self, i: usize) -> bool { self.tree.nodes[i].vis_flags.raise() || self.paint.is_lifted_anchor(i) }

    /// Opens node `i`'s record, before it paints anything.
    pub(in crate::runtime) fn keep_open(&mut self, i: usize, glyphs: usize) {
        self.paint.keep.node_unquantized_tri = false;
        self.paint.slide_node_opens(i, self.instances.len(), self.env.scale);
        if !self.paint.keep.recording { return; }
        if self.paint.keep.has_lifted && !self.paint.keep.in_lifted && self.is_lifted_root(i) {
            debug_assert!(self.paint.keep.open.is_empty(), "keep_close(None) closed Pass 0 before Pass 1");
            self.paint.keep.in_lifted = true;
        }
        if self.paint.keep.in_lifted {
            let k = &mut self.paint.keep;
            let mut rec = PaintRec::default();
            rec.id = self.tree.nodes[i].id;
            rec.epoch = self.tree.nodes[i].epoch;
            rec.set_fits((k.scan_flags[i] & SCAN_FITS) != 0);
            k.recs[i] = rec;
            k.shift[i] = shift::ShiftRec::default();
            return;
        }
        let k = &mut self.paint.keep;
        if k.page_track.has_mid_frame_reset(&self.text.atlas) {
            if k.on {
                k.page_track.sync_mid_frame(&self.text.atlas, &k.prev, &k.prev_rec_extras, &k.prev_pages, &k.old, &mut k.scan_flags);
                layout_shift::clear_layout_cand(&mut k.scan_flags);
            } else {
                k.page_track.sync_recording(&self.text.atlas);
            }
        }
        k.node_missed = self.text.atlas.missed();
        let (own, keep) = scan::own_and_keep(self, i);
        let (keep, capture_slot) = self.retained_keep_open_state(i, keep);
        let starts = OpenRanges {
            hits: self.hit.hits.len() as u32,
            wheel: self.hit.wheel_hits.len() as u32,
            overlay: self.hit.overlay_hits.len() as u32,
            help: self.hit.help_hits.len() as u32,
            drop: self.hit.drop_hits.len() as u32,
            pages: self.paint.keep.pages.len() as u32,
            images: self.paint.keep.images.len() as u32,
            glyphs: glyphs as u32,
        };
        let rec = PaintRec {
            id: self.tree.nodes[i].id,
            own,
            inh: 0,
            epoch: self.tree.nodes[i].epoch,
            up: self.tree.nodes[i].parent().map_or(0, |p| (i - p) as u32),
            end: 0,
            inst_start: self.instances.len() as u32,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(EXTRA_NONE, capture_slot),
            inst_len: 0,
            range_mask: 0,
            flags: (if (self.paint.keep.scan_flags[i] & SCAN_FITS) != 0 { REC_FLAG_FITS } else { 0 })
                | (if keep { REC_FLAG_KEEP } else { 0 }),
        };
        let k = &mut self.paint.keep;
        k.recs[i] = rec;
        k.shift[i] = shift::ShiftRec::default();
        k.open.push(i);
        k.open_starts.push(starts);
        k.hi = k.hi.max(i + 1);
    }
}

#[inline]
fn resize_no_zerofill<T: Clone>(v: &mut Vec<T>, n: usize, default: T) {
    reserve_twin_headroom(v, n, 64);
    if v.len() > n { v.truncate(n); } else if v.len() < n { v.resize(n, default); }
}

mod close;
mod copy;
#[cfg(all(test, debug_assertions))]
use copy::should_panic_on_mismatch;
mod layout_shift;
mod pages;
#[path = "cycle.rs"]
pub(super) mod cycle;
#[path = "keep_scan.rs"]
mod scan;
#[path = "reclip.rs"]
mod reclip;
#[path = "shift.rs"]
mod shift;
#[path = "slide.rs"]
mod slide;
pub(in crate::runtime) use reclip::shrink_live_vec;
pub(in crate::runtime::paint) use reclip::{
    rest_paint_state, shrink_tight_clear, shrink_tight_vec,
};
use reclip::headroom_for;
#[cfg(test)]
use reclip::{LARGE_ALLOC_BYTES, headroom_1_125};
pub(in crate::runtime::paint) use scan::NodeImage;
pub(in crate::runtime) use scan::upload_prefix::UploadPrefixTracker;
pub(in crate::runtime) use shift::ShiftNode;

pub(in crate::runtime::paint) use layout_shift::reserve_twin_headroom;
use layout_shift::swap_twin;

#[cfg(test)]
mod layout_shift_tests;
#[cfg(test)]
mod slack_text_tests;

#[cfg(test)]
#[path = "keep_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "keep_modal_tests.rs"]
mod modal_tests;
#[cfg(test)]
#[path = "keep_pixels_tests.rs"]
mod pixels_tests;
#[cfg(test)]
#[path = "keep_rebuilt_tests.rs"]
mod rebuilt_tests;
#[cfg(test)]
#[path = "keep_raise_tests.rs"]
mod raise_tests;
#[cfg(test)]
#[path = "keep_trim_tests.rs"]
mod trim_tests;
#[cfg(test)]
#[path = "keep_atlas_tests.rs"]
mod atlas_tests;
#[cfg(test)]
#[path = "keep_scaled_tests.rs"]
mod scaled_tests;
