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
    #[doc(hidden)] pub up: u32,
    #[doc(hidden)] pub end: u32,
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
            id: NodeId(u64::MAX), own: 0, inh: 0, epoch: 0, up: 0, end: 0, inst_start: 0,
            extra_base_and_slot: EXTRA_NONE, inst_len: 0, range_mask: 0, flags: 0,
        }
    }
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
    #[doc(hidden)] pub retained: super::retained::keep::RetainedKeepState,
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
    prev_link_nodes: [Option<NodeId>; 2],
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
    /// This paint's nodes: last paint's index of each, one past each subtree, whether each
    /// subtree is as it was.
    #[doc(hidden)] pub old: Vec<u32>,
    #[doc(hidden)] pub end: Vec<u32>,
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
    /// `(list_idx, list_end, delta_origin)`.
    stepped_virtual_origins: Vec<(u32, u32, f64)>,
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
    deferred_recs_stamp: Option<(u64, usize)>,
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
#[doc(hidden)] pub use scan::inh_keys_for;
#[doc(hidden)] pub use shift::inh_key_from_base;
#[doc(hidden)] pub use shift::contain::mix_growth_bottom;

impl PaintKeepCoreExt for RuntimeCore {
    /// Whether this paint copies what it can, from the window's shared state, and if so which
    /// of its subtrees are as last paint left them.
    fn keep_begin(&mut self, tree_order: bool, vp: [f32; 4], default_ring: Option<usize>, sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]) {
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
        let has_lifted = !flying && (self.tree.has_raise || self.paint.has_lifted_anchors());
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
            let ring = self.default_focus_ring();
            bits(&mut h, &[ring.width, ring.offset, ring.color.r, ring.color.g, ring.color.b, ring.color.a]);
            h.finish()
        });
        if logging() && !shareable {
            eprintln!("rune: paint keep off: text flights {}, flying {}, rank {}", self.motion.flights().len(), self.motion.flying.len(), self.paint.paint_rank.is_some());
        }
        let is_snap = self.paint.is_snapshot();
        let atlas_stamp = self.keep_atlas_stamp();
        let k = self.paint.keep.or_insert();
        k.cur_paint_index = usize::MAX;
        if !is_snap { k.direct_fill_slots.clear(); }
        if !retry_pass && !second && !is_snap && !flying && !has_lifted && !k.retained.has_prev() && !k.off_once
            && !self.paint.spatial.frame_enabled && !self.paint.spatial.prev_had_spatial && let Some(share_key) = key
        {
            bank::maybe_swap_for_frame(k, &self.tree.nodes, share_key, atlas_stamp); if k.swapped_from_bank { k.prev_instances_stamp = (0, 0, 0, 0); }
        }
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
        if was_off_once || key.is_none() || (prev_key.is_some() && prev_key != key) {
            k.bank.clear();
        }
        k.on = key.is_some() && key == prev_key && !second && retry_stamp_ok && !was_off_once && prev_hits_ok;
        (k.key, k.vp) = (key, vp);
        let n = self.tree.nodes.len();
        #[cfg(debug_assertions)] {
            k.verify.clear(); k.verify_shift.clear(); k.verify_layout_shift.clear(); k.verify_span = (0, 0);
            if !k.force_copy { k.verify.resize(n, NONE); k.verify_shift.resize(n, None); }
        }
        if retry_pass && k.recording && k.on && k.scan_flags.len() == n && k.own_at.len() == n && k.end.len() == n && k.old.len() == n {
            self.keep_finish_retry_begin(evicted_pages);
            return;
        }
        if !k.recording {
            k.prev_plain_own = None; k.prev_exiting_start = 0;
            k.prev_cache_spans.clear();
            k.prev_cache_overflow = true;
            k.prev_growth_dirty.clear();
            k.prev_growth_dirty_overflow = true;
            k.prev_has_sticky = false;
            k.prev_frame_has_sticky = false;
            k.prev_lifted_gen = None;
            k.prev_paint_epoch = None;
            k.cur_layer_order_gen = None;
            k.same_layer_order = false;
            k.lifted_stamp = None;
            k.deferred_recs.clear();
            k.deferred_recs_all = false;
            k.deferred_recs_stamp = None;
            k.clear_same_id_topo();
            if k.track_reasons {
                k.record_begin_off(n, flying || !self.motion.flights().is_empty(), prev_key, key, retry_stamp_ok, was_off_once, false);
            }
            scan::sync_focus_stamp(k, cur_focus, cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        debug_assert!(
            k.prev.iter().all(|r| r.id != NodeId(u64::MAX - 1)),
            "paint keep: uninitialized PaintRec survived previous recorded paint"
        );
        let layer_order_gen = self.paint.layer_order_gen;
        if tree_order {
            let order = &self.paint.layer_paint_order;
            if order.len() != n {
                k.recs.fill(PaintRec::default());
                k.shift.fill(shift::ShiftRec::default());
                k.deferred_recs_stamp = None;
            } else {
                // Only nodes deferred behind a higher-indexed node in `layer_paint_order` can sit
                // inside `..k.hi` before `keep_open` / copy writes them (scanned by `unmark_after`
                // and retained capture closing). `k.shift` is never read before a node is opened.
                let stamp = (layer_order_gen, n);
                if k.deferred_recs_stamp != Some(stamp) {
                    k.deferred_recs.clear();
                    k.deferred_recs_all = false;
                    let limit = n / 2;
                    let mut max_seen = 0usize;
                    for &idx in order {
                        let j = idx as usize;
                        if j < max_seen {
                            if k.deferred_recs.len() >= limit {
                                k.deferred_recs.clear();
                                k.deferred_recs_all = true;
                                break;
                            }
                            k.deferred_recs.push(idx);
                        } else {
                            max_seen = j;
                        }
                    }
                    k.deferred_recs_stamp = Some(stamp);
                }
                if k.deferred_recs_all {
                    k.recs.fill(PaintRec::default());
                } else {
                    for &j in &k.deferred_recs {
                        k.recs[j as usize] = PaintRec::default();
                    }
                }
            }
        } else if k.deferred_recs_stamp.is_some() {
            k.deferred_recs.clear();
            k.deferred_recs_all = false;
            k.deferred_recs_stamp = None;
        }
        let (nodes_gen, cur_epoch, text_fill_gen, prev_gen) = (self.tree.nodes_gen(), current_epoch(), self.tree.text_fill_gen, k.prev_nodes_gen);
        let (prev_paint_epoch, prev_layer_order_gen) = (k.prev_paint_epoch, k.cur_layer_order_gen);
        let same_topo_known = prev_gen.is_some_and(|pg| (pg == nodes_gen || k.same_topo.matches(pg, nodes_gen, n)) && k.prev.len() == n);
        let clean_spans_ok = same_topo_known && prev_gen.is_some_and(|pg| k.same_topo.clean_spans_valid(pg, nodes_gen, n, cur_epoch, text_fill_gen));
        let non_commit_clean = same_topo_known
            && prev_gen == Some(nodes_gen)
            && prev_paint_epoch == Some(cur_epoch)
            && k.same_topo.text_fill_gen_at_paint == text_fill_gen;
        let fits_stamp = (nodes_gen, cur_epoch, n);
        let preserve_fits = k.scan_flags.len() == n && (k.fits_stamp == Some(fits_stamp) || (clean_spans_ok && k.fits_stamp.is_some_and(|(fg, _, fn_)| Some(fg) == prev_gen && fn_ == n)));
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
        if !sel.is_empty() || !marks.is_empty() {
            for r in sel.iter().chain(marks) {
                if let Some(at) = k.scan_flags.get_mut(r.0) { *at |= SCAN_RANGED; }
            }
        }
        if has_lifted {
            if !preserve_lifted {
                scan::prepare_lifted(self, tree_order);
                self.paint.keep.or_insert().lifted_stamp = lifted_stamp;
            }
            #[cfg(debug_assertions)]
            if preserve_lifted {
                let mut expected = vec![false; n];
                for j in 0..n {
                    if self.tree.node(j).vis_flags.raise()
                        || (tree_order && self.paint.is_lifted_anchor(j))
                        || self.tree.node(j).parent().is_some_and(|p| expected[p])
                    {
                        expected[j] = true;
                    }
                }
                for j in (0..n).rev() {
                    if expected[j] && let Some(p) = self.tree.node(j).parent() {
                        expected[p] = true;
                    }
                }
                let flags = &self.paint.keep.or_init().scan_flags;
                debug_assert!(
                    expected.iter().enumerate().all(|(j, &e)| ((flags[j] & SCAN_LIFTED_EXCL) != 0) == e),
                    "preserved SCAN_LIFTED_EXCL diverged from prepare_lifted"
                );
            }
        } else {
            self.paint.keep.or_insert().lifted_stamp = None;
        }
        let k = self.paint.keep.or_insert();
        let same_topo = if same_topo_known {
            debug_assert!(k.prev.iter().enumerate().all(|(i, r)| r.id == self.tree.node(i).id));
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
        let (has_sticky, prev_has_sticky) = (self.tree.has_sticky, k.prev_has_sticky);
        let (prev_plain_own, prev_exiting_start, prev_any_screen_box, prev_lifted_gen) = (k.prev_plain_own, k.prev_exiting_start as usize, k.prev_any_screen_box, k.prev_lifted_gen);
        scan::fill_fits(self, clean_spans_ok && preserve_fits);
        self.prepare_virtual_origins(n);
        if !self.paint.keep.or_init().on {
            let first_plain_own = scan::compute_plain_own(self);
            let first_sparse_growth = first_plain_own.is_some() && !scan::growth_rows_empty(&self.paint);
            let has_cache = self.tree.has_cache;
            let state::PaintState { cache_inside_scratch, growth_dirty_nodes, growth_dirty_overflow, keep, .. } = &mut self.paint;
            let k = keep.or_insert();
            k.prev_plain_own = first_plain_own;
            k.prev_exiting_start = if first_plain_own.is_some() { u32::MAX } else { 0 };
            k.prev_growth_dirty.clear();
            if first_plain_own.is_some() && !*growth_dirty_overflow {
                if first_sparse_growth {
                    k.prev_growth_dirty.extend_from_slice(growth_dirty_nodes);
                }
                k.prev_growth_dirty_overflow = false;
            } else {
                k.prev_growth_dirty_overflow = true;
            }
            if has_cache {
                k.prev_cache_overflow = !cache_inside_scratch.collect_one_runs(n, MAX_CACHE_SPANS, &mut k.prev_cache_spans);
            } else {
                k.prev_cache_spans.clear();
                k.prev_cache_overflow = false;
            }
            k.prev_frame_has_sticky = prev_has_sticky;
            k.prev_has_sticky = has_sticky;
            k.prev_lifted_gen = has_lifted.then_some(layer_order_gen);
            k.prev_paint_epoch = Some(cur_epoch);
            k.cur_layer_order_gen = Some(layer_order_gen);
            k.same_layer_order = false;
            k.same_topo.text_fill_gen_at_paint = text_fill_gen;
            if k.track_reasons {
                k.record_begin_off(n, flying || !self.motion.flights().is_empty(), prev_key, key, retry_stamp_ok, was_off_once, true);
            }
            scan::sync_focus_stamp(k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        let k = self.paint.keep.or_insert();
        scan::mark_focus_dirty(&self.tree, k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
        scan::mark_links_dirty(&self.tree, k, cur_links);
        if has_sticky != prev_has_sticky {
            if has_sticky && k.sticky_frame.len() != k.prev.len() {
                k.sticky_frame.prepare_reusing_ancestors(k.prev.len(), None);
            }
            // `update_layer_paint_order` gives modal/portal nodes rank 257 only while `has_sticky`.
            for (i, node) in self.tree.nodes.iter().enumerate() {
                if node.handlers.get().is_some_and(|h| h.modal.is_some())
                    || (self.tree.has_portal && node.portal_meta().is_some())
                {
                    k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
                }
            }
        }
        // `mark_focus_dirty`, `mark_links_dirty`, and the `has_sticky` branch above already set
        // `SCAN_LAYOUT_CAND` alongside `SCAN_MOVED`, so no extra `0..n` scan is needed here.
        k.cur_bank_stamps.clear();
        if k.swapped_from_bank {
            // `k.moved` tracks deltas against the outgoing frame (including parked subtrees
            // re-inserted into `Scene`), not against the swapped-in banked frame; `mark_mismatched_stamps`
            // verifies every matched node's full `BankStamp` directly against `prev_bank_stamps`
            // (while structural/style edits already bump `n.epoch` and focus/link/sticky bits remain set).
            let capture = bank::ENABLED && n >= bank::MIN_BANK_NODES && !self.paint.spatial.is_active_entries();
            let geom = self.tree.geom(&self.commit.layout);
            let (scene, nodes, text, trg) = (&self.scene, &self.tree.nodes, &self.text, self.tree.text_release_gen);
            let k = self.paint.keep.or_insert();
            k.bank_text_release_gen = trg; bank::mark_mismatched_stamps(k, scene, nodes, geom, text, capture);
        } else {
            for id in &k.moved {
                if let Some(&i) = self.tree.node_index.get(id) && i < n { k.scan_flags[i] |= SCAN_MOVED; }
            }
            self.reconcile_virtual_origin_steps(n, same_topo);
        }
        let k = self.paint.keep.or_insert();
        let reuse_end = same_topo && k.end_nodes_gen.is_some() && k.end_nodes_gen == k.prev_nodes_gen && k.end.len() == n;
        if !reuse_end {
            k.end.clear(); reserve_twin_headroom(&mut k.end, n, 64); k.end.resize(n, n as u32);
            k.open.clear();
        }
        k.own_at.clear(); reserve_twin_headroom(&mut k.own_at, n, 64);
        let scan_ctx = scan::prepare_scan_ctx(self);
        let has_cache = self.tree.has_cache;
        let (cache_ok, cur_cache_overflow, swap_cache_spans) = {
            let state::PaintState { cache_inside_scratch, keep, .. } = &mut self.paint;
            let k = keep.or_insert();
            if !has_cache {
                (!k.prev_cache_overflow && k.prev_cache_spans.is_empty(), false, false)
            } else if non_commit_clean && !k.prev_cache_overflow {
                #[cfg(debug_assertions)]
                {
                    let fit = cache_inside_scratch.collect_one_runs(n, MAX_CACHE_SPANS, &mut k.cur_cache_spans);
                    debug_assert!(fit && k.prev_cache_spans == k.cur_cache_spans, "cached node spans diverged on non-commit frame");
                }
                (true, false, false)
            } else {
                let fit = cache_inside_scratch.collect_one_runs(n, MAX_CACHE_SPANS, &mut k.cur_cache_spans);
                let ok = fit && !k.prev_cache_overflow && k.prev_cache_spans == k.cur_cache_spans;
                (ok, !fit, true)
            }
        };
        let lifted_ok = prev_lifted_gen.is_none() || (has_lifted && prev_lifted_gen == Some(layer_order_gen));
        let any_screen_box = prev_any_screen_box || self.paint.keep.or_init().prev_any_screen_box;
        let exiting_limit = prev_exiting_start.min(scan_ctx.exiting_start);
        let fast_clean_own = (same_topo
            && reuse_end
            && (clean_spans_ok || (non_commit_clean && n > 0))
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
        let (mut clean_idx, mut vs_idx, mut vl_idx, mut cache_idx, mut i) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let (mut gd_idx, mut pgd_idx) = (0usize, 0usize);
        while i < n {
            if let Some(default_own) = fast_clean_own {
                let span_end = if non_commit_clean {
                    Some(n)
                } else {
                    let spans = &self.paint.keep.or_init().same_topo.clean_spans;
                    while clean_idx < spans.len() && (spans[clean_idx].1 as usize) <= i {
                        clean_idx += 1;
                    }
                    spans
                        .get(clean_idx)
                        .filter(|&&(cs, ce)| (cs as usize) <= i && i < (ce as usize))
                        .map(|&(_, ce)| ce as usize)
                };
                if let Some(ce) = span_end {
                    let vs = &self.tree.versioned_shape_nodes;
                    while vs_idx < vs.len() && vs[vs_idx] < i {
                        vs_idx += 1;
                    }
                    let mut chunk_end = ce;
                    if let Some(&v) = vs.get(vs_idx) {
                        chunk_end = chunk_end.min(v);
                    }
                    if non_commit_clean {
                        let vl = &self.paint.keep.or_init().virtual_list_nodes;
                        while vl_idx < vl.len() && (vl[vl_idx] as usize) < i {
                            vl_idx += 1;
                        }
                        if let Some(&v) = vl.get(vl_idx) {
                            chunk_end = chunk_end.min(v as usize);
                        }
                    }
                    if has_cache {
                        // `cache_ok` guarantees `prev_cache_spans` matches the current frame's cached runs.
                        let cs = &self.paint.keep.or_init().prev_cache_spans;
                        while cache_idx < cs.len() && (cs[cache_idx].1 as usize) <= i {
                            cache_idx += 1;
                        }
                        if let Some(&(es, _)) = cs.get(cache_idx) {
                            chunk_end = chunk_end.min(es as usize);
                        }
                    }
                    if scan_ctx.has_sparse_growth_dirty {
                        let gd = &self.paint.growth_dirty_nodes;
                        while gd_idx < gd.len() && (gd[gd_idx] as usize) < i {
                            gd_idx += 1;
                        }
                        if let Some(&g) = gd.get(gd_idx) {
                            chunk_end = chunk_end.min(g as usize);
                        }
                    }
                    let pgd = &self.paint.keep.or_init().prev_growth_dirty;
                    if !pgd.is_empty() {
                        while pgd_idx < pgd.len() && (pgd[pgd_idx] as usize) < i {
                            pgd_idx += 1;
                        }
                        if let Some(&g) = pgd.get(pgd_idx) {
                            chunk_end = chunk_end.min(g as usize);
                        }
                    }
                    chunk_end = chunk_end.min(exiting_limit);
                    if chunk_end > i {
                        scan::finish_clean_span_fast(self, &scan_ctx, i, chunk_end, default_own);
                        i = chunk_end;
                        continue;
                    }
                }
            }
            let parent = self.tree.node(i).parent();
            let (own, fit) = scan::own_and_dynamic(self, &scan_ctx, i);
            let k = self.paint.keep.or_insert();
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
                let why = if !fit { 0 } else if o == NONE { 1 } else if moved { 2 } else if k.prev[o as usize].epoch != self.tree.node(i).epoch { 3 } else if k.prev[o as usize].own != own { 4 } else { 5 };
                k.why[why] += 1;
                if (why == 2 || why == 3) && log_level() == 2 {
                    eprintln!("rune: paint keep:   {} {}", if why == 2 { "moved" } else { "rebuilt" }, self.tree.node(i).path);
                }
            }
            if fit && o != NONE && !focus_or_link {
                let r = &k.prev[o as usize];
                let up = parent.map_or(0, |p| (i - p) as u32);
                if r.epoch == self.tree.node(i).epoch && r.own == own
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
                            if !moved && (r.up == up || self.tree.node(p).looping.is_none()) { k.scan_flags[i] |= SCAN_CLEAN; }
                        }
                    } else if r.up == 0 {
                        k.scan_flags[i] |= SCAN_LAYOUT_CAND;
                        if !moved { k.scan_flags[i] |= SCAN_CLEAN; }
                    }
                }
            }
            i += 1;
        }
        let state::PaintState { growth_dirty_nodes, growth_dirty_overflow, keep, .. } = &mut self.paint;
        let k = keep.or_insert();
        if !reuse_end { k.open.clear(); }
        k.end_nodes_gen = Some(nodes_gen);
        k.prev_plain_own = (!scan_ctx.has_modal).then_some(scan_ctx.plain_own).flatten();
        k.prev_exiting_start = if k.prev_plain_own.is_some() { scan_ctx.exiting_start.min(u32::MAX as usize) as u32 } else { 0 };
        k.prev_growth_dirty.clear();
        if k.prev_plain_own.is_some() && !*growth_dirty_overflow {
            if scan_ctx.has_sparse_growth_dirty {
                k.prev_growth_dirty.extend_from_slice(growth_dirty_nodes);
            }
            k.prev_growth_dirty_overflow = false;
        } else {
            k.prev_growth_dirty_overflow = true;
        }
        if !has_cache {
            k.prev_cache_spans.clear();
            k.prev_cache_overflow = false;
        } else if swap_cache_spans {
            std::mem::swap(&mut k.prev_cache_spans, &mut k.cur_cache_spans);
            k.prev_cache_overflow = cur_cache_overflow;
        }
        k.prev_frame_has_sticky = prev_has_sticky;
        k.prev_has_sticky = has_sticky;
        k.prev_lifted_gen = has_lifted.then_some(layer_order_gen);
        k.prev_paint_epoch = Some(cur_epoch);
        k.same_layer_order = same_topo_known && prev_layer_order_gen == Some(layer_order_gen);
        k.cur_layer_order_gen = Some(layer_order_gen);
        k.same_topo.text_fill_gen_at_paint = text_fill_gen;
        layout_shift::propagate_scan_flags(same_topo && reuse_end, &self.tree.nodes, &k.prev, &k.old, &k.end, &mut k.scan_flags);
        if k.swapped_from_bank {
            layout_shift::clear_layout_cand(&mut k.scan_flags);
        }
        #[cfg(any(test, feature = "test-helpers"))]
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
        if k.in_lifted {
            let mut rec = PaintRec::default();
            rec.id = self.tree.node(i).id;
            rec.epoch = self.tree.node(i).epoch;
            rec.set_fits((k.scan_flags[i] & SCAN_FITS) != 0);
            k.recs[i] = rec;
            k.shift[i] = shift::ShiftRec::default();
            return;
        }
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
            up: self.tree.node(i).parent().map_or(0, |p| (i - p) as u32),
            end: 0,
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
#[doc(hidden)] pub fn clear_kept_copy_chain(nodes: &[Node], recs: &mut [PaintRec], start: usize) {
    let mut cur = Some(start);
    while let Some(idx) = cur {
        if let Some(rec) = recs.get_mut(idx) {
            rec.set_kept_copy(false);
        }
        cur = nodes.get(idx).and_then(|n| n.parent());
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
