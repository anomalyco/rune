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

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::hash::{Hash, Hasher};
use super::*;

#[doc(hidden)] pub use super::state::{current_epoch, next_epoch, shrink_live_vec};

#[doc(hidden)] pub const NONE: u32 = u32::MAX;
const MAX_CACHE_SPANS: usize = 64;

/// Per-node bitflags packed into `PaintKeep::scan_flags` (`7 Vec<bool> -> 1 Vec<u8>`).
#[doc(hidden)] pub const SCAN_MOVED: u8 = 1 << 0;
#[doc(hidden)] pub const SCAN_CLEAN: u8 = 1 << 1;
#[doc(hidden)] pub const SCAN_FITS: u8 = 1 << 2;
#[doc(hidden)] pub const SCAN_RANGED: u8 = 1 << 3;
#[doc(hidden)] pub const SCAN_KEEP: u8 = 1 << 4;
#[doc(hidden)] pub const SCAN_LIFTED_EXCL: u8 = 1 << 5;
#[doc(hidden)] pub const SCAN_DYNAMIC_EXCL: u8 = 1 << 6;
#[doc(hidden)] pub const SCAN_LAYOUT_CAND: u8 = 1 << 7;

/// `PaintRec::flags` bits.
const REC_FLAG_FITS: u8 = 1 << 0;
const REC_FLAG_OWN_HIT: u8 = 1 << 1;
/// Set on records produced by an unshifted `keep_copy` / `keep_copy_siblings`.
/// Invariant: while set on a record, every descendant also carries `REC_FLAG_KEPT_COPY` and all
/// non-empty records in the subtree occupy one contiguous pre-order span in `rec_extras` starting
/// at the first non-empty record's `extra_base`. Any in-place mutation that relocates `extra_base`
/// (such as `PaintRec::set_inst_end` spilling past `INST_LEN_OVERFLOW`) must clear this bit on the
/// mutated record and every ancestor via `PaintRec::set_kept_copy(false)` / `clear_kept_copy_chain`.
#[doc(hidden)] pub const REC_FLAG_KEPT_COPY: u8 = 1 << 2;
const REC_FLAG_LAYOUT_VIS: u8 = 1 << 3;
const REC_FLAG_KEEP: u8 = 1 << 4;
const REC_FLAG_TEXT_ELIDED: u8 = 1 << 5;
const REC_FLAG_HAS_MARKER: u8 = 1 << 6;
const REC_FLAG_SUB_ERR: u8 = 1 << 7;

/// 24-bit `extra_base` sentinel when `range_mask == 0`, packed in `PaintRec::extra_base_and_slot`.
#[doc(hidden)] pub const EXTRA_NONE: u32 = 0x00FF_FFFF;
const EXTRA_BASE_MASK: u32 = 0x00FF_FFFF;
const CAPTURE_SLOT_SHIFT: u32 = 24;
/// `PaintRec::inst_len` sentinel when `inst_end - inst_start >= u16::MAX` (`inst_end` in `RANGE_GLYPHS`).
#[doc(hidden)] pub const INST_LEN_OVERFLOW: u16 = u16::MAX;

/// `PaintRec::range_mask` bits for secondary `[u32; 2]` entries in `rec_extras` / `prev_rec_extras`.
#[doc(hidden)] pub const RANGE_HITS: u8 = 1 << 0;
#[doc(hidden)] pub const RANGE_WHEEL: u8 = 1 << 1;
#[doc(hidden)] pub const RANGE_OVERLAY: u8 = 1 << 2;
#[doc(hidden)] pub const RANGE_HELP: u8 = 1 << 3;
#[doc(hidden)] pub const RANGE_DROP: u8 = 1 << 4;
#[doc(hidden)] pub const RANGE_PAGES: u8 = 1 << 5;
#[doc(hidden)] pub const RANGE_IMAGES: u8 = 1 << 6;
/// Stores `[glyphs, inst_end]` when `glyphs > 0` or `inst_len == INST_LEN_OVERFLOW`.
#[doc(hidden)] pub const RANGE_GLYPHS: u8 = 1 << 7;
#[doc(hidden)] pub const RANGE_STD_MASK: u8 = !RANGE_GLYPHS;
#[doc(hidden)] pub const RANGE_HIT_ANY: u8 =
    RANGE_HITS | RANGE_WHEEL | RANGE_OVERLAY | RANGE_HELP | RANGE_DROP;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PaintRec {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub own: u64,
    #[doc(hidden)] pub inh: u64,
    #[doc(hidden)] pub epoch: u32,
    /// Recorded parent slot (`NONE = u32::MAX` for root).
    #[doc(hidden)] pub parent_slot: u32,
    /// Inclusive same-band subtree node count (`1` = leaf, `0` = unrecorded).
    #[doc(hidden)] pub subtree_len: u32,
    #[doc(hidden)] pub inst_start: u32,
    /// Low 24 bits: `extra_base` (`EXTRA_NONE` when absent); high 8 bits: `capture_slot`.
    #[doc(hidden)] pub extra_base_and_slot: u32,
    /// Instance count (`inst_end - inst_start`), or `INST_LEN_OVERFLOW` when spilled to `RANGE_GLYPHS`.
    #[doc(hidden)] pub inst_len: u16,
    #[doc(hidden)] pub range_mask: u8,
    #[doc(hidden)] pub flags: u8,
}
const _: () = assert!(std::mem::size_of::<PaintRec>() == 48);

/// Output buffer start indices `[inst, hits, wheel, overlay, help, drop, pages, images]`
/// captured before copying a kept subtree.
#[doc(hidden)] pub type KeepBases = [usize; 8];

/// Output buffer start offsets pushed onto `PaintKeep::open_starts` in lockstep with `PaintKeep::open`.
#[derive(Clone, Copy, Default)]
struct OpenRanges {
    #[doc(hidden)] pub hits: u32,
    #[doc(hidden)] pub wheel: u32,
    #[doc(hidden)] pub overlay: u32,
    #[doc(hidden)] pub help: u32,
    #[doc(hidden)] pub drop: u32,
    #[doc(hidden)] pub pages: u32,
    #[doc(hidden)] pub images: u32,
    #[doc(hidden)] pub glyphs: u32,
}

impl Default for PaintRec {
    fn default() -> Self {
        PaintRec {
            id: NodeId(u64::MAX), own: 0, inh: 0, epoch: 0, parent_slot: NONE, subtree_len: 0, inst_start: 0,
            extra_base_and_slot: EXTRA_NONE, inst_len: 0, range_mask: 0, flags: 0,
        }
    }
}

impl PaintRec {
    #[inline(always)]
    #[doc(hidden)] pub const fn is_leaf(self) -> bool { self.subtree_len == 1 }
    #[inline(always)]
    #[doc(hidden)] pub const fn has_children(self) -> bool { self.subtree_len > 1 }
    #[inline(always)]
    #[doc(hidden)] pub const fn end_from(self, slot: usize) -> usize { slot.saturating_add(self.subtree_len as usize) }
}

#[derive(Default)]
#[doc(hidden)] pub struct PaintKeep {
    #[doc(hidden)] pub cycles: cycle::CyclePaint,
    #[doc(hidden)] pub recs: Vec<PaintRec>,
    #[doc(hidden)] pub prev: Vec<PaintRec>,
    #[doc(hidden)] pub rec_extras: Vec<[u32; 2]>,
    #[doc(hidden)] pub prev_rec_extras: Vec<[u32; 2]>,
    #[doc(hidden)] pub shift: Vec<shift::ShiftRec>,
    #[doc(hidden)] pub prev_shift: Vec<shift::ShiftRec>,
    #[doc(hidden)] pub shift_origins: Vec<[f32; 4]>,
    #[doc(hidden)] pub prev_shift_origins: Vec<[f32; 4]>,
    #[doc(hidden)] pub instances: Vec<Instance>,
    #[doc(hidden)] pub marks: Vec<u32>,
    /// Whether the swapped-in `marks` buffer may contain any non-zero entry (O(1) skip when false).
    #[doc(hidden)] pub has_marks: bool,
    #[doc(hidden)] pub hits: Vec<(NodeId, [f32; 4])>,
    #[doc(hidden)] pub wheel: Vec<(NodeId, [f32; 4])>,
    #[doc(hidden)] pub overlay: Vec<[f32; 4]>,
    #[doc(hidden)] pub help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    #[doc(hidden)] pub drop: Vec<(NodeId, [f32; 4], usize)>,
    #[doc(hidden)] pub drawn: Vec<[f32; 4]>,
    #[doc(hidden)] pub drawn_scale: Vec<f32>,
    #[doc(hidden)] pub seen: super::state::BitVec,
    #[doc(hidden)] pub inh: Vec<Inh>,
    #[doc(hidden)] pub inh_clips: Vec<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub inh_cold: Vec<InhCold>,
    #[doc(hidden)] pub inh_mods: Vec<inh::InhMod>,
    #[doc(hidden)] pub sticky_frame: inh::StickyFrameTable,
    #[doc(hidden)] pub pages: Vec<(u16, u32)>,
    prev_pages: Vec<(u16, u32)>,
    #[doc(hidden)] pub images: Vec<crate::pixels::Held>,
    #[doc(hidden)] pub prev_images: Vec<crate::pixels::Held>,
    #[doc(hidden)] pub dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    #[doc(hidden)] pub prev_dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    /// Nodes presented again since the last paint.
    #[doc(hidden)] pub moved: Vec<NodeId>,
    /// Cached single-rect slot descriptors for direct unsmoothed `live_fill` leaf nodes.
    #[doc(hidden)] pub direct_fill_slots: HashMap<NodeId, super::content::live_fill::DirectFillSlot>,
    /// In-flight direct `live_fill` rect emitted by `paint_node_box`, finalized in `finish_node_paint`.
    #[doc(hidden)] pub pending_direct_fill: Option<super::content::live_fill::PendingDirectFill>,
    /// Reusable scratch buffer of validated in-place direct live-color patches.
    #[doc(hidden)] pub direct_fill_scratch: Vec<super::content::live_fill::PendingDirectPatch>,
    /// Tests: count of direct unsmoothed `live_fill` frames patched in place without `build()`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub direct_live_fill_patches: u64,
    /// Tests: cumulative count of `keep_begin` calls (proves skipped frames never ran `build()`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub keep_begin_count: u64,
    /// The window's shared paint state at the last paint, when it could be kept from.
    #[doc(hidden)] pub key: Option<u64>,
    /// Focus state at the last recorded paint, used to dirty only affected nodes instead of
    /// invalidating `key` across the whole window.
    prev_focus: Option<String>,
    prev_focus_flags: (bool, bool, bool),
    prev_default_ring: Option<NodeId>,
    /// Live nodes whose link hover/press/focus state was active on the previous paint.
    prev_link_nodes: [Option<NodeId>; 3],
    /// This paint copies what it can, and records what it paints (Pass 0 when raised/lifted exist).
    #[doc(hidden)] pub on: bool,
    #[doc(hidden)] pub recording: bool,
    has_lifted: bool,
    #[doc(hidden)] pub in_lifted: bool,
    /// `TreeState::has_sticky` at the previous recorded paint.
    prev_has_sticky: bool,
    /// `TreeState::has_sticky` from the previous frame read by the current paint (before
    /// `keep_begin` overwrites `prev_has_sticky` with the current frame's value).
    prev_frame_has_sticky: bool,
    /// Whether the swapped-in previous frame ran post-build `update_inh_mod_at_anim` mutations
    /// that may have changed `Inh::mod_id` without updating `ShiftRec::HAS_OWN_INH_HANDLE`.
    pub(super) prev_inh_mods_mutated: bool,
    /// Blend space (`srgb_blend`) that the current `RuntimeCore::instances` stream was painted in.
    #[doc(hidden)] pub built_srgb_blend: Option<bool>,
    /// Frames stepped, and the one the last paint ran in: a second paint in a frame paints all.
    #[doc(hidden)] pub frame: u64,
    painted: u64,
    /// Global `(global_clock, 0, text_epoch, outlines.generation)` stamp for mid-frame invalidations.
    atlas_stamp: (u64, u64, u64, u64),
    /// Per-page glyph atlas generation tracker for scoped eviction invalidation.
    page_track: pages::PageTrack,
    /// Whether this frame recorded or copied any translation-only Windfoil outline glyphs.
    #[doc(hidden)] pub has_outlines: bool,
    /// Whether the previous frame kept Windfoil outline glyphs (pins `OutlineStore` across frames).
    #[doc(hidden)] pub prev_has_outlines: bool,
    /// `atlas.missed()` at `keep_open` so a capacity-missed (`Unplaced`) glyph never keeps.
    node_missed: u64,
    /// Current node emitted non-quantized shape triangles (expanded strokes or gradient meshes)
    /// whose `f32` vertex placement is not associative under `Instance::translate_geometry`.
    #[doc(hidden)] pub node_unquantized_tri: bool,
    /// This paint's nodes: last paint's slot of each, inclusive same-band subtree node counts.
    #[doc(hidden)] pub old: Vec<u32>,
    #[doc(hidden)] pub subtree_len: Vec<u32>,
    /// Slot-indexed dirty bitset (`0`-cap until populated by `note_dirty_slots`).
    #[doc(hidden)] pub dirty_slots: super::state::BitVec,
    #[allow(dead_code)]
    dirty_slots_valid: bool,
    /// Current and previous frame topology snapshots for `O(1)` sibling-order checks.
    cur_topo: Vec<crate::runtime::types::SlotTopo>,
    prev_topo: Vec<crate::runtime::types::SlotTopo>,
    cur_topo_gen: Option<u64>,
    prev_topo_gen: Option<u64>,
    cur_topo_parked_gen: u64,
    prev_topo_parked_gen: u64,
    pending_topo: topo::PendingTopo,
    cur_root_slot: Option<u32>,
    prev_root_slot: Option<u32>,
    pub(super) cur_dense_preorder: bool,
    pub(super) prev_dense_preorder: bool,
    pub(super) cur_dense_sub: super::state::BitVec,
    pub(super) prev_dense_sub: super::state::BitVec,
    end_present_count: usize,
    /// Bitpacked per-node scan flags (`SCAN_MOVED`, `SCAN_CLEAN`, `SCAN_FITS`, `SCAN_RANGED`,
    /// `SCAN_KEEP`, `SCAN_LIFTED_EXCL`) replacing 6 separate `Vec<bool>` buffers.
    #[doc(hidden)] pub scan_flags: Vec<u8>,
    /// Lazy per-node ancestor bitset (`0`-len when every node fits): set on node `i` iff some
    /// proper descendant has `!SCAN_FITS`, kept in sync with `fits_stamp`.
    #[doc(hidden)] pub subtree_unfit: super::state::BitVec,
    #[doc(hidden)] pub fits_stamp: Option<(u64, u32, usize)>,
    #[doc(hidden)] pub base_cache: Option<(scan::InhBaseKey, u64)>,
    /// Per-frame `prev -> cur` side-table handle remaps across sibling `keep_copy` / `copy_shifted` calls.
    clip_remap: Vec<u16>,
    cold_remap: Vec<u32>,
    shifted_cold_remap: Vec<shift::ShiftedColdEntry>,
    mod_remap: Vec<u32>,
    origin_remap: Vec<u32>,
    sticky_remap: Vec<u16>,
    /// Current and previous frame growth-row virtual-list `scene_origin()` pairs (swapped in `keep_swap`).
    cur_virtual_origins: Vec<(NodeId, f64)>,
    prev_virtual_origins: Vec<(NodeId, f64)>,
    /// Virtual lists whose `scene_origin()` stepped by an exact nonzero multiple of `SCENE_ORIGIN_SPAN`:
    /// `(list_idx, delta_origin)`.
    stepped_virtual_origins: Vec<(u32, f64)>,
    /// Per-node `Scene` presented-rect & state stamps recorded only when growth-row virtual lists exist.
    cur_scene_stamps: Vec<buffers::SceneStamp>,
    prev_scene_stamps: Vec<buffers::SceneStamp>,
    pub(super) cur_bank_stamps: Vec<bank::BankStamp>,
    pub(super) prev_bank_stamps: Vec<bank::BankStamp>,
    pub(super) bank: bank::PaintBank,
    pub(super) swapped_from_bank: bool, pub(super) bank_text_release_gen: u64, pub(super) prev_instances_stamp: (u64, u64, u64, usize), pub(super) clean_inst_spans: Vec<(u32, u32, u32)>,
    /// `nodes_gen` of `recs` / `prev` / `end` for O(1) same-topology `keep_begin` reuse.
    cur_nodes_gen: Option<u64>,
    prev_nodes_gen: Option<u64>,
    old_identity_len: Option<usize>,
    #[doc(hidden)] pub end_nodes_gen: Option<u64>,
    same_topo: scan::SameTopoState,
    prev_plain_own: Option<u64>,
    prev_exiting_start: u32,
    prev_any_screen_box: bool,
    prev_lifted_gen: Option<u64>,
    prev_paint_epoch: Option<u32>,
    cur_layer_order_gen: Option<u64>,
    #[doc(hidden)] pub same_layer_order: bool,
    lifted_stamp: Option<(u64, usize, bool)>,
    virtual_list_nodes: Vec<u32>,
    prev_cache_spans: Vec<(u32, u32)>,
    cur_cache_spans: Vec<(u32, u32)>,
    prev_cache_overflow: bool,
    prev_growth_dirty: Vec<u32>,
    prev_growth_dirty_overflow: bool,
    deferred_recs: Vec<u32>,
    deferred_recs_all: bool,
    deferred_recs_stamp: Option<(u64, usize, usize)>,
    #[doc(hidden)] pub cur_paint_index: usize,
    /// What `keep_begin` found for each node while copying is on: its own key, so `keep_open`
    /// doesn't ask again.
    own_at: Vec<u64>,
    /// One past the highest node recorded this paint: the records a layer's backpatch can touch.
    #[doc(hidden)] pub hi: usize,
    #[doc(hidden)] pub open: Vec<usize>,
    open_starts: Vec<OpenRanges>,
    /// Last paint's index of each node by id, built when this paint's order leaves last paint's.
    #[doc(hidden)] pub by_id: HashMap<NodeId, u32>,
    cur_max_id: u64,
    prev_max_id: u64,
    /// Viewport bounds in device pixels for this paint pass, and from the previous pass.
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub prev_vp: [f32; 4],
    /// Debug builds: the last paint's index of a subtree painted to check its copy.
    #[cfg(debug_assertions)] #[doc(hidden)] pub verify: Vec<u32>,
    #[cfg(debug_assertions)] #[doc(hidden)] pub verify_shift: Vec<Option<shift::ShiftPlan>>,
    #[cfg(debug_assertions)] verify_layout_shift: Vec<Option<layout_shift::LayoutShiftPlan>>,
    #[cfg(debug_assertions)] #[doc(hidden)] pub verify_span: (usize, usize),
    /// Debug/tests: execute actual keep copies instead of the verify pass (`Runtime::set_paint_keep_copies`).
    #[cfg(any(any(test, feature = "test-helpers"), debug_assertions))]
    #[doc(hidden)] pub force_copy: bool,
    /// Tests: nodes copied (or verified as copyable) in the last paint.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_kept: usize,
    /// Tests: whether the last `keep_begin` hit `same_topo_known` and `fast_clean_own`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_same_topo_fast: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_clean_span_fast: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_slack_text_hits: usize,
    /// Tests: suppress strict-mode panic in `record_mismatch` when intentionally probing a mismatch.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub allow_check_mismatch: bool,
    /// Tests: records moved down after a folded scope, over the runtime's life.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub unmarked: usize,
    /// Nodes copied this paint, and why the others weren't as they were (`RUNE_PAINT_KEEP_LOG`).
    #[doc(hidden)] pub kept: usize,
    /// Nodes copied without a scroll/rigid shift this paint (O(1) gate for upload-prefix certification).
    #[doc(hidden)] pub unshifted_kept: usize,
    /// Per-frame paint-keep reuse counts (reset each frame step, populated on `keep_end`).
    #[doc(hidden)] pub frame_hits: u32,
    #[doc(hidden)] pub frame_misses: u32,
    /// Latched from `frame::stage::obs_active()` at frame start; miss-reason tracking is off when false.
    #[doc(hidden)] pub track_reasons: bool,
    #[doc(hidden)] pub frame_paint_passes: u8,
    #[doc(hidden)] pub frame_unshifted_hits: u64,
    #[doc(hidden)] pub frame_exec_path: crate::frame::stage::FrameExecPath,
    #[doc(hidden)] pub stats: crate::frame::stage::PaintKeepFastPathSnapshot,
    pass_unshifted_hits: u64,
    pass_miss_reasons: [u64; crate::frame::stage::PaintKeepMissReason::COUNT],
    global_miss_reason: Option<crate::frame::stage::PaintKeepMissReason>,
    #[doc(hidden)] pub last_same_topo: bool,
    last_evicted_pages: u32,
    #[doc(hidden)] pub why: [usize; 6],
    /// The next paint paints everything (the raster check's fresh paint).
    #[doc(hidden)] pub off_once: bool,
    /// Same-frame retained fallback retry pass: preserves `k.on` and `scan_flags` for clean
    /// subtrees outside the retried scrollport without triggering `second`-paint invalidation.
    #[doc(hidden)] pub in_retry: bool,
    /// Debug builds: count of unshifted `keep_check` mismatches observed.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub check_mismatches: usize,
    /// Debug builds: count of scroll-shifted `check_shifted` mismatches observed.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub verify_mismatches: usize,
    /// Debug builds: panic on any self-check mismatch for this runtime (`Runtime::set_paint_keep_strict`).
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub strict_check: bool,
}

fn disabled() -> bool { static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); *OFF.get_or_init(cold::read_disabled_env) }
fn log_level() -> u8 { static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new(); *LEVEL.get_or_init(cold::read_log_level_env) }

#[inline]
fn logging() -> bool { log_level() != 0 }

#[inline(always)]
#[doc(hidden)] pub fn bits(h: &mut rune_motion::Fx, v: &[f32]) {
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
#[doc(hidden)] pub use inh::inh_key;
#[doc(hidden)] pub use inh::inh_keys;
#[doc(hidden)] pub use shift::inh_key_from_base;
#[doc(hidden)] pub use shift::contain::mix_growth_bottom;

impl PaintKeepCoreExt for RuntimeCore {
    /// Whether this paint copies what it can, from the window's shared state, and if so which
    /// of its subtrees are as last paint left them.
    fn keep_begin(&mut self, mut tree_order: bool, vp: [f32; 4], default_ring: Option<usize>, sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]) {
        let k = self.paint.keep.or_insert();
        k.pending_direct_fill = None; k.clean_inst_spans.clear();
        let retry_pass = std::mem::take(&mut k.in_retry);
        k.reset_pass_telemetry();
        k.frame_paint_passes = k.frame_paint_passes.saturating_add(1);
        #[cfg(any(test, feature = "test-helpers"))]
        { k.keep_begin_count = k.keep_begin_count.saturating_add(1); }
        let second = !retry_pass && k.painted == k.frame;
        k.painted = k.frame;
        // Flying flights still paint out of order dynamically; `.raise()` and lifted anchors are
        // excluded per-node (lifted subtrees + ancestors) so Pass-0 sibling subtrees keep cleanly.
        let flying = !self.motion.flying.is_empty();
        let mut has_lifted = !flying && (self.tree.has_raise || self.paint.has_lifted_anchors());
        let shareable = !flying && self.motion.flights().is_empty() && self.paint.paint_rank.is_none()
            && !self.commit.defaults.force_focus_rings && !disabled() && !self.paint.is_snapshot();
        let cur_focus = self.kbd.focus.path();
        let cur_focus_flags = (self.kbd.focus.keyboard(), self.kbd.focus.shown(), self.kbd.focus.entered_by_keys());
        let cur_default_ring = default_ring.map(|i| self.tree.node(i).id);
        let cur_links = self.active_link_nodes();
        let key = shareable.then(|| {
            let mut h = rune_motion::Fx::default();
            bits(&mut h, &[self.env.scale]);
            (self.paint.srgb_blend, self.paint.native_dot_cycles, self.paint.native_carets, self.time_scale > 0.0, self.track_marks, self.reduced_motion, self.host.system_reduced_transparency, self.host.blur_allowed(), self.host.system_invert_colors, self.env.system_dark, self.text.emit_key_global()).hash(&mut h);
            self.commit.defaults.foreground.map(|c| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]).hash(&mut h);
            let ring = self.default_focus_ring();
            bits(&mut h, &[ring.width, ring.offset, ring.color.r, ring.color.g, ring.color.b, ring.color.a]);
            h.finish()
        });
        if logging() && !shareable { cold::log_unshareable(self); }
        let is_snap = self.paint.is_snapshot();
        let atlas_stamp = self.keep_atlas_stamp();
        let (dirty_epochs_clean, dirty_epochs_clean_gen) = (self.paint.dirty_epochs_clean, self.paint.dirty_epochs_clean_gen);
        let k = self.paint.keep.or_insert();
        k.cur_paint_index = usize::MAX;
        if !is_snap { k.direct_fill_slots.clear(); }
        if !retry_pass && !second && !is_snap && !flying && !has_lifted && !k.off_once
            && !self.paint.spatial.frame_enabled && !self.paint.spatial.prev_had_spatial && let Some(share_key) = key
        {
            bank::maybe_swap_for_frame(k, &self.tree, share_key, atlas_stamp); if k.swapped_from_bank { k.prev_instances_stamp = (0, 0, 0, 0); }
        }
        let prev_stamp = k.atlas_stamp;
        let evicted_pages = k.page_track.begin(&self.text.atlas);
        (k.recording, k.has_lifted, k.in_lifted, k.atlas_stamp) = (!flying && !is_snap, has_lifted, false, atlas_stamp);
        let retry_stamp_ok = !retry_pass
            || (prev_stamp.0 == atlas_stamp.0
                && prev_stamp.2 == atlas_stamp.2
                && (!k.prev_has_outlines || prev_stamp.3 == atlas_stamp.3));
        let prev_hits_ok = k.prev.get(k.prev_root_slot.map_or(0, |r| r as usize)).is_some_and(|r| {
            r.capture_slot() != 0 || {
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
        if was_off_once || key.is_none() || (prev_key.is_some() && prev_key != key) { k.bank.clear(); }
        k.on = key.is_some() && key == prev_key && !second && retry_stamp_ok && !was_off_once && prev_hits_ok;
        (k.key, k.vp) = (key, vp);
        let (n, live_n) = (self.tree.slot_cap(), self.tree.live_len());
        #[cfg(debug_assertions)] cold::reset_verify(k, n);
        if retry_pass && k.recording && k.on && k.scan_flags.len() == n && k.own_at.len() == n && k.subtree_len.len() == n && k.old.len() == n { k.clear_dirty_slots(); self.keep_finish_retry_begin(evicted_pages); return; }
        if !k.recording {
            k.clear_dirty_slots();
            cold::reset_unrecorded_begin(k, cold::UnrecordedCtx { n: live_n, has_flights: flying || !self.motion.flights().is_empty(), prev_key, key, retry_stamp_ok, was_off_once, cur_focus, cur_focus_flags, cur_default_ring, cur_links });
            self.paint.dirty_epochs_clean = false;
            self.paint.dirty_epochs_clean_gen = None;
            return;
        }
        #[cfg(any(test, feature = "test-helpers"))] debug_assert!(k.prev.iter().all(|r| r.id != NodeId(u64::MAX - 1)), "paint keep: uninitialized PaintRec survived previous recorded paint");
        let mut layer_order_gen = self.paint.layer_order_gen;
        if tree_order {
            if !cold::prepare_deferred_recs(k, Some(&self.paint.layer_paint_order), layer_order_gen, live_n, n) {
                (tree_order, has_lifted, layer_order_gen) = cold::recover_stale_layer_order(self, flying, live_n, n);
            }
        } else if k.deferred_recs_stamp.is_some() { k.clear_deferred_recs(); }
        let k = self.paint.keep.or_insert();
        let (nodes_gen, cur_epoch, text_fill_gen, prev_gen) = (self.tree.nodes_gen(), current_epoch(), self.tree.text_fill_gen, k.prev_nodes_gen);
        let (prev_paint_epoch, prev_layer_order_gen) = (k.prev_paint_epoch, k.cur_layer_order_gen);
        let same_topo_known = prev_gen.is_some_and(|pg| (pg == nodes_gen || k.same_topo.matches(pg, nodes_gen, n)) && k.prev.len() == n);
        let clean_spans_ok = same_topo_known && prev_gen.is_some_and(|pg| k.same_topo.clean_spans_valid(pg, nodes_gen, n, cur_epoch, text_fill_gen));
        let non_commit_clean = same_topo_known
            && prev_gen == Some(nodes_gen)
            && prev_paint_epoch == Some(cur_epoch)
            && k.same_topo.text_fill_gen_at_paint == text_fill_gen;
        let dirty_clean_ok = k.on
            && !clean_spans_ok
            && !non_commit_clean
            && same_topo_known
            && live_n > 0
            && !retry_pass
            && dirty_epochs_clean
            && dirty_epochs_clean_gen == Some(nodes_gen)
            && !k.swapped_from_bank
            && k.dirty_slots_valid
            && k.dirty_slots.len() == n
            && k.same_topo.epoch_after_apply == cur_epoch
            && k.same_topo.text_fill_gen_after_apply == text_fill_gen
            && k.same_topo.text_fill_gen_at_paint == text_fill_gen;
        let fits_stamp = (nodes_gen, cur_epoch, n);
        let preserve_fits = k.scan_flags.len() == n
            && (k.fits_stamp == Some(fits_stamp)
                || ((clean_spans_ok || dirty_clean_ok)
                    && k.fits_stamp.is_some_and(|(fg, _, fn_)| Some(fg) == prev_gen && fn_ == n)));
        let lifted_stamp = has_lifted.then_some((layer_order_gen, n, tree_order));
        let preserve_lifted = same_topo_known && has_lifted && k.scan_flags.len() == n && k.lifted_stamp == lifted_stamp;
        let keep_mask = (if preserve_fits { SCAN_FITS } else { 0 }) | (if preserve_lifted { SCAN_LIFTED_EXCL } else { 0 });
        if keep_mask != 0 {
            for f in &mut k.scan_flags { *f &= keep_mask; }
            if !preserve_fits { k.fits_stamp = None; }
        } else {
            k.scan_flags.clear(); reserve_twin_headroom(&mut k.scan_flags, n, 64); k.scan_flags.resize(n, 0);
            k.fits_stamp = None;
        }
        if !sel.is_empty() || !marks.is_empty() { cold::mark_ranged_flags(&mut k.scan_flags, sel, marks); }
        if has_lifted {
            if !preserve_lifted {
                scan::prepare_lifted(self, tree_order);
                self.paint.keep.or_insert().lifted_stamp = lifted_stamp;
            }
            #[cfg(debug_assertions)] if preserve_lifted { cold::debug_verify_preserved_lifted(self, n, tree_order); }
        } else {
            self.paint.keep.or_insert().lifted_stamp = None;
        }
        let k = self.paint.keep.or_insert();
        let same_topo = if same_topo_known && k.old_identity_len == Some(n) {
            debug_assert!(self.tree.walk_nodes().all(|(i, node)| k.prev[i].id == node.id));
            if k.cur_topo_gen == prev_gen && k.cur_topo.len() == n { k.cur_topo_gen = Some(nodes_gen); }
            if k.prev_topo_gen == prev_gen && k.prev_topo.len() == n { k.prev_topo_gen = Some(nodes_gen); }
            k.cur_max_id = k.prev_max_id;
            true
        } else {
            debug_assert!(!same_topo_known || self.tree.walk_nodes().all(|(i, node)| k.prev[i].id == node.id));
            cold::match_prev_topo_cold(k, &self.tree, n, same_topo_known, prev_gen, nodes_gen)
        };
        let (has_sticky, prev_has_sticky) = (self.tree.has_sticky, k.prev_has_sticky);
        let (prev_plain_own, prev_exiting_start, prev_any_screen_box, prev_lifted_gen) = (k.prev_plain_own, k.prev_exiting_start as usize, k.prev_any_screen_box, k.prev_lifted_gen);
        scan::fill_fits(self, clean_spans_ok && preserve_fits, dirty_clean_ok && preserve_fits);
        self.prepare_virtual_origins(n);
        if !self.paint.keep.or_init().on {
            let has_flights = flying || !self.motion.flights().is_empty();
            self.paint.origin_moved.clear();
            self.paint.deferred_width_rows.clear();
            self.paint.deferred_width_spans.clear();
            self.paint.keep.or_insert().clear_dirty_slots();
            cold::finish_begin_off(self, cold::BeginOffCtx { n, live_n, has_flights, prev_key, key, retry_stamp_ok, was_off_once, has_sticky, prev_has_sticky, has_lifted, layer_order_gen, cur_epoch, text_fill_gen, cur_focus_flags, cur_default_ring, cur_links });
            self.paint.dirty_epochs_clean = true;
            self.paint.dirty_epochs_clean_gen = Some(nodes_gen);
            return;
        }
        let k = self.paint.keep.or_insert();
        scan::mark_focus_dirty(&self.tree, k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
        scan::mark_links_dirty(&self.tree, k, cur_links);
        if has_sticky != prev_has_sticky { cold::mark_sticky_toggle_dirty(&self.tree, k, has_sticky); }
        // `mark_focus_dirty`, `mark_links_dirty`, and the `has_sticky` branch above already set
        // `SCAN_LAYOUT_CAND` alongside `SCAN_MOVED`, so no extra `0..n` scan is needed here.
        k.cur_bank_stamps.clear();
        let swapped_from_bank = k.swapped_from_bank;
        if swapped_from_bank {
            self.paint.origin_moved.clear();
            self.paint.deferred_width_rows.clear();
            self.paint.deferred_width_spans.clear();
            // `k.moved` tracks deltas against the outgoing frame, not the swapped-in banked frame.
            cold::verify_bank_stamps(self, live_n);
        } else {
            for id in &k.moved {
                if let Some(i) = self.tree.slot_of_id(*id) && i < n { k.scan_flags[i] |= SCAN_MOVED; }
            }
            if self.tree.implicit_static_count() != 0 && self.tree.topo_is_synced() && !self.paint.origin_moved.is_empty() {
                const CASCADED: u8 = SCAN_CLEAN;
                let state::PaintState { origin_moved, keep, .. } = &mut self.paint;
                let k = keep.or_insert();
                for &id in origin_moved.iter() {
                    if let Some(i) = self.tree.slot_of_id(id) && i < n && (k.scan_flags[i] & CASCADED) == 0 && self.tree.first_present_child(i).is_some() {
                        k.scan_flags[i] |= CASCADED;
                        let mut cursor = self.tree.walk_present_from_skip(i);
                        while let Some(c) = cursor.next() {
                            if c == i { continue; }
                            if c >= n || !self.tree.node(c).is_implicit_static() || (k.scan_flags[c] & CASCADED) != 0 {
                                cursor.skip_subtree(c);
                                continue;
                            }
                            k.scan_flags[c] |= SCAN_MOVED | CASCADED;
                        }
                    }
                }
                for &id in origin_moved.iter() {
                    if let Some(i) = self.tree.slot_of_id(id) && i < n && (k.scan_flags[i] & CASCADED) != 0 {
                        k.scan_flags[i] &= !CASCADED;
                        let mut cursor = self.tree.walk_present_from_skip(i);
                        while let Some(c) = cursor.next() {
                            if c == i { continue; }
                            if c >= n || (k.scan_flags[c] & CASCADED) == 0 {
                                cursor.skip_subtree(c);
                                continue;
                            }
                            k.scan_flags[c] &= !CASCADED;
                        }
                    }
                }
            }
            self.paint.origin_moved.clear();
            if !self.paint.deferred_width_rows.is_empty() {
                layout_shift::offscreen::sync_deferred_width_rows_cold(self, n, same_topo);
            }
            self.reconcile_virtual_origin_steps(n, same_topo);
        }
        let k = self.paint.keep.or_insert();
        let present_count = self.tree.present_count();
        let reuse_end = same_topo && k.end_nodes_gen.is_some() && k.end_nodes_gen == k.prev_nodes_gen && k.subtree_len.len() == n && k.end_present_count == present_count;
        if reuse_end {
            k.cur_dense_preorder = k.prev_dense_preorder;
            let dlen = if k.cur_dense_preorder { 0 } else { k.prev_dense_sub.len() };
            k.cur_dense_sub.clear_and_resize(dlen);
            if dlen > 0 { k.cur_dense_sub.copy_range_from(0, &k.prev_dense_sub, 0, dlen); }
        } else {
            k.cur_dense_preorder = topo::compute_subtree_lens(&self.tree, &mut k.subtree_len, &mut k.cur_dense_sub);
            k.end_present_count = present_count;
        }
        buffers::resize_no_zerofill(&mut k.own_at, n, 0);
        let scan_ctx = scan::prepare_scan_ctx(self);
        let has_cache = self.tree.has_cache;
        let (cache_ok, cur_cache_overflow, swap_cache_spans) = {
            let state::PaintState { cache_inside_scratch, keep, .. } = &mut self.paint;
            let k = keep.or_insert();
            if !has_cache {
                (!k.prev_cache_overflow && k.prev_cache_spans.is_empty(), false, false)
            } else { cold::check_cache_spans(cache_inside_scratch, k, n, non_commit_clean) }
        };
        let lifted_ok = prev_lifted_gen.is_none() || (has_lifted && prev_lifted_gen == Some(layer_order_gen));
        let any_screen_box = prev_any_screen_box || self.paint.keep.or_init().prev_any_screen_box;
        let exiting_limit = prev_exiting_start.min(scan_ctx.exiting_start);

        let fast_clean_own = (same_topo
            && reuse_end
            && (clean_spans_ok || dirty_clean_ok || (non_commit_clean && live_n > 0))
            && evicted_pages == 0
            && !logging()
            && !scan_ctx.any_per_node_dynamic
            // `own_key_with` flips the modal bit non-uniformly across non-member nodes via
            // `node_may_read_modal`, so keep modal frames fail-closed.
            && !scan_ctx.has_modal
            && cache_ok
            && lifted_ok
            && !any_screen_box
            && !self.paint.keep.or_init().prev_growth_dirty_overflow
            && prev_plain_own.is_some()
            && prev_plain_own == scan_ctx.plain_own
            && (n == 0 || exiting_limit > 0))
            .then_some(scan_ctx.plain_own)
            .flatten();
        if let Some(default_own) = fast_clean_own {
            let k = self.paint.keep.or_init();
            let stop_vlists = non_commit_clean || dirty_clean_ok;
            let has_stops = !self.tree.versioned_shape_nodes.is_empty() || (stop_vlists && !k.virtual_list_nodes.is_empty()) || has_cache || scan_ctx.has_sparse_growth_dirty || !k.prev_growth_dirty.is_empty();
            let (mut clean_idx, mut stops, mut i) = (0usize, cold::CleanStops::default(), 0usize);
            while i < n {
                let span_end = if non_commit_clean {
                    Some(n)
                } else if dirty_clean_ok {
                    let ds = &self.paint.keep.or_init().dirty_slots;
                    if ds.get(i).copied().unwrap_or(false) {
                        None
                    } else {
                        let mut ce = i + 1;
                        while ce < n && !ds.get(ce).copied().unwrap_or(false) { ce += 1; }
                        Some(ce)
                    }
                } else {
                    let spans = &self.paint.keep.or_init().same_topo.clean_spans;
                    while clean_idx < spans.len() && (spans[clean_idx].1 as usize) <= i { clean_idx += 1; }
                    spans.get(clean_idx).filter(|&&(cs, ce)| (cs as usize) <= i && i < (ce as usize)).map(|&(_, ce)| ce as usize)
                };
                if let Some(ce) = span_end {
                    let chunk_end = if has_stops { cold::clamp_clean_chunk_end(self, &scan_ctx, i, ce, (stop_vlists, has_cache), &mut stops) } else { ce }.min(exiting_limit);
                    if chunk_end > i { scan::finish_clean_span_fast(self, &scan_ctx, i, chunk_end, default_own); i = chunk_end; continue; }
                }
                if self.tree.is_alive(i) {
                    cold::scan_slow_node(self, &scan_ctx, i, same_topo, evicted_pages);
                }
                i += 1;
            }
        } else { cold::scan_all_nodes_slow(self, &scan_ctx, same_topo, evicted_pages); }
        let next_plain_own = (!scan_ctx.has_modal).then_some(scan_ctx.plain_own).flatten();
        let need_sync = {
            let k = self.paint.keep.or_insert();
            k.end_nodes_gen = Some(nodes_gen);
            k.prev_plain_own = next_plain_own;
            k.prev_exiting_start = if next_plain_own.is_some() { scan_ctx.exiting_start.min(u32::MAX as usize) as u32 } else { 0 };
            has_cache || !k.prev_cache_spans.is_empty() || k.prev_cache_overflow || !k.prev_growth_dirty.is_empty() || scan_ctx.has_sparse_growth_dirty
        };
        if need_sync { cold::sync_post_scan_growth_and_cache(&mut self.paint, next_plain_own.is_some(), scan_ctx.has_sparse_growth_dirty, has_cache, (swap_cache_spans, cur_cache_overflow)); }
        else { self.paint.keep.or_insert().prev_growth_dirty_overflow = !(next_plain_own.is_some() && !self.paint.growth_dirty_overflow); }
        let k = self.paint.keep.or_insert();
        k.prev_frame_has_sticky = prev_has_sticky;
        k.prev_has_sticky = has_sticky;
        k.prev_lifted_gen = has_lifted.then_some(layer_order_gen);
        k.prev_paint_epoch = Some(cur_epoch);
        k.same_layer_order = same_topo_known && prev_layer_order_gen == Some(layer_order_gen);
        k.cur_layer_order_gen = Some(layer_order_gen);
        k.same_topo.text_fill_gen_at_paint = text_fill_gen;
        layout_shift::propagate_scan_flags(same_topo && reuse_end, &self.tree, &k.prev, &k.old, &k.subtree_len, &k.prev_topo, &mut k.scan_flags);
        if k.swapped_from_bank { layout_shift::clear_layout_cand(&mut k.scan_flags); }
        #[cfg(any(test, feature = "test-helpers"))] { k.last_same_topo_fast = same_topo_known; k.last_clean_span_fast = fast_clean_own.is_some(); }
        k.global_miss_reason = None;
        k.last_same_topo = same_topo;
        k.last_evicted_pages = evicted_pages;
        k.clear_dirty_slots();
        self.paint.dirty_epochs_clean = true;
        self.paint.dirty_epochs_clean_gen = Some(nodes_gen);
    }

    #[inline]
    fn keep_atlas_stamp(&self) -> (u64, u64, u64, u64) {
        (self.text.atlas.global_clock(), 0, self.text.text_epoch(), self.text.atlas.outlines.generation())
    }
    #[inline]
    fn is_lifted_root(&self, i: usize) -> bool { self.tree.node(i).vis_flags.raise() || self.paint.is_lifted_anchor(i) }

    /// Opens node `i`'s record, before it paints anything.
    fn keep_open(&mut self, i: usize, glyphs: usize) {
        self.paint.slide_node_opens(i, self.instances.len(), self.env.scale);
        let k = self.paint.keep.or_insert();
        k.node_unquantized_tri = false;
        if !k.recording { return; }
        if k.has_lifted && !k.in_lifted && (self.tree.node(i).vis_flags.raise() || u32::try_from(i).is_ok_and(|idx| self.paint.lifted_anchors.binary_search(&idx).is_ok())) {
            debug_assert!(k.open.is_empty(), "keep_close(None) closed Pass 0 before Pass 1");
            k.in_lifted = true;
        }
        if k.in_lifted { cold::open_lifted_node(k, self.tree.node(i), i); return; }
        if k.page_track.has_mid_frame_reset(&self.text.atlas) { cold::sync_mid_frame_pages(k, &self.text); }
        k.node_missed = self.text.atlas.missed();
        let (own, keep) = scan::own_and_keep(self, i);
        let capture_slot = 0;
        let k = self.paint.keep.or_insert();
        let starts = OpenRanges {
            hits: self.hit.hits.len() as u32,
            wheel: self.hit.wheel_hits.len() as u32,
            overlay: self.hit.overlay_hits.len() as u32,
            help: self.hit.help_hits.len() as u32,
            drop: self.hit.drop_hits.len() as u32,
            pages: k.pages.len() as u32,
            images: k.images.len() as u32,
            glyphs: glyphs as u32,
        };
        let rec = PaintRec {
            id: self.tree.node(i).id,
            own,
            inh: 0,
            epoch: self.tree.node(i).epoch,
            parent_slot: self.tree.node(i).parent().map_or(NONE, |p| p as u32),
            subtree_len: 0,
            inst_start: self.instances.len() as u32,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(EXTRA_NONE, capture_slot),
            inst_len: 0,
            range_mask: 0,
            flags: (if (k.scan_flags[i] & SCAN_FITS) != 0 { REC_FLAG_FITS } else { 0 })
                | (if keep { REC_FLAG_KEEP } else { 0 }),
        };
        k.recs[i] = rec;
        k.shift[i] = shift::ShiftRec::default();
        k.open.push(i);
        k.open_starts.push(starts);
        k.hi = k.hi.max(i + 1);
    }
}

/// Clears `REC_FLAG_KEPT_COPY` unconditionally from `start` through every ancestor up to the root
/// so an in-place `extra_base` relocation invalidates the contiguous pre-order `rec_extras` flag.
#[inline]
#[doc(hidden)] pub fn clear_kept_copy_chain(tree: &crate::runtime::types::TreeState, recs: &mut [PaintRec], start: usize) {
    let mut cur = Some(start);
    while let Some(idx) = cur {
        if let Some(rec) = recs.get_mut(idx) {
            rec.set_kept_copy(false);
        }
        cur = tree.parent_of(idx);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepCoreExt {
    fn keep_begin(&mut self, tree_order: bool, vp: [f32; 4], default_ring: Option<usize>, sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]);
    fn keep_atlas_stamp(&self) -> (u64, u64, u64, u64);
    fn is_lifted_root(&self, i: usize) -> bool;
    fn keep_open(&mut self, i: usize, glyphs: usize);
}

#[cfg(any(test, feature = "test-helpers"))]
impl PaintKeep {
    #[doc(hidden)] pub fn bank_len(&self) -> usize { self.bank.len() }
    #[doc(hidden)] pub fn bank_frame_bytes(&self) -> usize { self.bank.frame_bytes() }
    #[doc(hidden)] pub fn last_swapped_from_bank(&self) -> bool { self.swapped_from_bank }
    #[doc(hidden)] pub fn bank_last_copied_stamps(&self) -> usize { self.bank.last_copied_stamps() }
    #[doc(hidden)] pub fn bank_last_recomputed_stamps(&self) -> usize { self.bank.last_recomputed_stamps() }
}
mod bank;
mod cold;
mod topo;
#[doc(hidden)] pub mod buffers;
#[doc(hidden)] pub use buffers::PrevHitGeom;
#[doc(hidden)] pub mod chunks;
#[doc(hidden)] pub mod close;
#[doc(hidden)] pub mod copy;
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[allow(unused_imports)]
use copy::should_panic_on_mismatch;
#[doc(hidden)] pub mod layout_shift;
#[doc(hidden)] pub mod pages;
#[doc(hidden)] pub mod slices;
#[path = "cycle.rs"]
#[doc(hidden)] pub mod cycle;
#[path = "keep_scan.rs"]
#[doc(hidden)] pub mod scan;
#[path = "reclip.rs"]
#[doc(hidden)] pub mod reclip;
#[path = "shift.rs"]
#[doc(hidden)] pub mod shift;
#[path = "slide.rs"]
#[doc(hidden)] pub mod slide;
#[doc(hidden)] pub use reclip::{
    rest_paint_state, shrink_tight_clear, shrink_tight_vec,
};
#[cfg(any(test, feature = "test-helpers"))]
#[allow(unused_imports)]
use reclip::{LARGE_ALLOC_BYTES, headroom_1_125};
#[doc(hidden)] pub use scan::NodeImage;
#[doc(hidden)] pub use scan::upload_prefix::UploadPrefixTracker;
#[doc(hidden)] pub use shift::ShiftNode;

#[doc(hidden)] pub use layout_shift::reserve_twin_headroom;
use layout_shift::swap_twin;
