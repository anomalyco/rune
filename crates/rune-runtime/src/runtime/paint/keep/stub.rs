//! Zero-reuse stubs for `runtime::paint::keep` when compiled without `retained-paint`.
//!
//! Preserves every public `Runtime` signature, internal call site, direct `DotCycle` emission, and
//! ordinary layer-close path while skipping cross-frame `PaintKeep` subtree reuse,
//! `plan_layout_shift`, `paint::keep_scan`, `paint::shift`, `paint::reclip`, `paint::slide`,
//! `paint::cycle` loop-only patching, and `upload_prefix` certification so lean builds repaint
//! directly each frame.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables)]

use std::sync::atomic::{AtomicU32, Ordering};

use super::keep_rest::headroom_for;
#[doc(hidden)] pub use super::keep_rest::shrink_live_vec;
#[doc(hidden)] pub use super::keep_rest::{
    rest_paint_state, shrink_tight_clear, shrink_tight_vec,
};
use super::*;

#[path = "stub/cycle.rs"]
#[doc(hidden)] pub mod cycle;
#[path = "stub/runtime.rs"]
#[doc(hidden)] pub mod runtime;

static EPOCH: AtomicU32 = AtomicU32::new(1);

/// A new commit epoch for a node built from its element.
#[inline]
#[doc(hidden)] pub fn next_epoch() -> u32 {
    EPOCH.fetch_add(1, Ordering::Relaxed)
}

#[inline]
#[doc(hidden)] pub fn current_epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

#[doc(hidden)] pub const RANGE_HITS: u8 = 1 << 0;
#[doc(hidden)] pub const RANGE_WHEEL: u8 = 1 << 1;
#[doc(hidden)] pub const RANGE_OVERLAY: u8 = 1 << 2;
#[doc(hidden)] pub const RANGE_HELP: u8 = 1 << 3;
#[doc(hidden)] pub const RANGE_DROP: u8 = 1 << 4;

/// Ensures `now` has room for `was_len` plus refill slack (`1.125×` below `128 KiB`, `1.25×`
/// quarter-octave above).
#[inline]
#[doc(hidden)] pub fn reserve_twin_headroom<T>(
    now: &mut Vec<T>,
    was_len: usize,
    floor: usize,
) {
    if was_len == 0 {
        return;
    }
    let low = was_len.saturating_add((was_len >> 5).max((floor >> 2).min(16)));
    if now.capacity() < low {
        let target = headroom_for::<T>(was_len, floor);
        if target > now.capacity() {
            let _res = now.try_reserve_exact(target - now.len());
        }
    }
}

#[inline(always)]
#[doc(hidden)] pub fn mix_growth_bottom(_gb: Option<f32>) -> u64 {
    0
}

#[inline(always)]
#[doc(hidden)] pub fn inh_key_from_base(
    base: u64,
    _origin: [f32; 4],
    _scroll_err: [f64; 2],
    _snap_shift_int: i64,
    _contain_x: [f32; 4],
    _group_rect: [f32; 4],
    _clip: [f32; 4],
    _paint_clip: [f32; 4],
    _fade_origin: [f32; 4],
    _paint_fade_origin: [f32; 4],
) -> u64 {
    base
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub enum NodeImage {
    #[default]
    None,
    Held(crate::pixels::Held),
    Unkeepable,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShiftNode {
    #[doc(hidden)] pub screen_r: [f32; 4],
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub rect_pt: [f32; 4],
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub can_snap: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub unmasked: bool,
    #[doc(hidden)] pub hover_owner: bool,
    #[doc(hidden)] pub group_hidden: bool,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub unclamped_r3: f32,
    #[doc(hidden)] pub sc: f32,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PaintRec {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub inh: u64,
    #[doc(hidden)] pub end: u32,
    #[doc(hidden)] pub inst_start: u32,
    #[doc(hidden)] pub range_mask: u8,
}

impl PaintRec {
    #[inline(always)]
    #[doc(hidden)] pub fn capture_slot(self) -> u8 {
        0
    }
    #[inline(always)]
    #[doc(hidden)] pub fn set_capture_slot(&mut self, _slot: u8) {}
    #[inline(always)]
    #[doc(hidden)] pub fn keep(self) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn set_keep(&mut self, _keep: bool) {}
    #[inline(always)]
    #[doc(hidden)] pub fn has_marker(self) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn inst_end(self, _extras: &[[u32; 2]]) -> u32 {
        0
    }
    #[inline(always)]
    #[doc(hidden)] pub fn inst(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn set_inst_end(
        &mut self,
        _extras: &mut Vec<[u32; 2]>,
        _new_end: u32,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn shift_inst(
        &mut self,
        _extras: &mut [[u32; 2]],
        _delta: isize,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn sub_inst_base(
        &mut self,
        _extras: &mut [[u32; 2]],
        _base: u32,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn clamp_inst_end(
        &mut self,
        _extras: &mut [[u32; 2]],
        _max_end: u32,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn hits(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn wheel(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn overlay(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn help(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn drop_hits(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    #[doc(hidden)] pub fn rebase_retained_hit_ranges(
        &self,
        _extras: &mut [[u32; 2]],
        _bases: [u32; 5],
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn clamp_retained_hit_ends(
        &self,
        _extras: &mut [[u32; 2]],
        _ends: [u32; 5],
    ) {
    }
}

#[doc(hidden)] pub struct PrevHitGeom<'a> {
    #[doc(hidden)] pub hits: &'a [(NodeId, [f32; 4])],
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    #[doc(hidden)] pub drawn: &'a [[f32; 4]],
    #[doc(hidden)] pub drawn_scale: &'a [f32],
    #[doc(hidden)] pub inh: &'a [Inh],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    #[doc(hidden)] pub fn inh_turn_at(&self, _i: usize) -> u32 {
        0
    }
    #[inline(always)]
    #[doc(hidden)] pub fn drawn_scale_at(&self, _i: usize) -> f32 {
        1.0
    }
    #[inline(always)]
    #[doc(hidden)] pub fn inh_clip_at(&self, _i: usize) -> [f32; 4] {
        crate::render::NO_CLIP
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct UploadPrefixTracker {
    #[doc(hidden)] pub active_stream_gen: u64,
    #[doc(hidden)] pub active_len: usize,
    #[doc(hidden)] pub uploaded_stream_gen: u64,
    #[doc(hidden)] pub uploaded_len: usize,
    #[doc(hidden)] pub hold_build_frame: Option<u64>,
}

impl UploadPrefixTracker {
    #[inline(always)]
    #[doc(hidden)] pub fn invalidate(&mut self) {}
}

#[derive(Default)]
#[doc(hidden)] pub struct PaintKeep {
    #[doc(hidden)] pub cycles: cycle::CyclePaint,
    #[doc(hidden)] pub recs: Vec<PaintRec>,
    #[doc(hidden)] pub rec_extras: Vec<[u32; 2]>,
    #[doc(hidden)] pub prev_rec_extras: Vec<[u32; 2]>,
    #[doc(hidden)] pub instances: Vec<Instance>,
    #[doc(hidden)] pub marks: Vec<u32>,
    #[doc(hidden)] pub has_marks: bool,
    #[doc(hidden)] pub hits: Vec<(NodeId, [f32; 4])>,
    #[doc(hidden)] pub wheel: Vec<(NodeId, [f32; 4])>,
    #[doc(hidden)] pub overlay: Vec<[f32; 4]>,
    #[doc(hidden)] pub help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    #[doc(hidden)] pub drop: Vec<(NodeId, [f32; 4], usize)>,
    #[doc(hidden)] pub retained: super::retained::keep::RetainedKeepState,
    #[doc(hidden)] pub drawn_scale: Vec<f32>,
    #[doc(hidden)] pub seen: super::state::BitVec,
    #[doc(hidden)] pub images: Vec<crate::pixels::Held>,
    #[doc(hidden)] pub dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    #[doc(hidden)] pub prev_dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    #[doc(hidden)] pub moved: Vec<NodeId>,
    #[doc(hidden)] pub recording: bool,
    #[doc(hidden)] pub in_lifted: bool,
    #[doc(hidden)] pub built_srgb_blend: Option<bool>,
    #[doc(hidden)] pub frame: u64,
    #[doc(hidden)] pub prev_has_outlines: bool,
    #[doc(hidden)] pub node_unquantized_tri: bool,
    #[doc(hidden)] pub old: Vec<u32>,
    #[doc(hidden)] pub hi: usize,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub force_copy: bool,
    #[doc(hidden)] pub frame_hits: u32,
    #[doc(hidden)] pub frame_misses: u32,
    #[doc(hidden)] pub frame_paint_passes: u8,
    #[doc(hidden)] pub frame_unshifted_hits: u64,
    #[doc(hidden)] pub frame_exec_path: crate::frame::stage::FrameExecPath,
    #[doc(hidden)] pub stats: crate::frame::stage::PaintKeepFastPathSnapshot,
    #[doc(hidden)] pub off_once: bool,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub check_mismatches: usize,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub verify_mismatches: usize,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub strict_check: bool,
}

impl PaintKeep {
    #[inline(always)]
    #[doc(hidden)] pub fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
        PrevHitGeom {
            hits: &[],
            #[cfg(target_os = "windows")]
            help: &[],
            drawn: &[],
            drawn_scale: &[],
            inh: &[],
        }
    }
    #[inline(always)]
    #[doc(hidden)] pub fn subtree_shift_vis_cleared(&self, _node_idx: usize) -> bool {
        true
    }
    #[inline(always)]
    #[doc(hidden)] pub fn copy_scene_stamps(
        &mut self,
        _i: usize,
        _o: usize,
        _len: usize,
    ) {
    }
    #[inline]
    #[doc(hidden)] pub fn begin_frame_telemetry(&mut self, _track_reasons: bool) {
        self.frame_paint_passes = 0;
        self.frame_unshifted_hits = 0;
        self.frame_exec_path = crate::frame::stage::FrameExecPath::Unknown;
    }
    #[inline]
    #[doc(hidden)] pub fn record_shape_splice(&mut self) {
        self.stats.shape_spliced_frames = self.stats.shape_spliced_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::ShapeSplice;
    }
    #[inline]
    #[doc(hidden)] pub fn record_double_build_shape(&mut self) {
        self.stats.double_build_frames = self.stats.double_build_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::DoubleBuildShape;
    }
    #[inline]
    #[doc(hidden)] pub fn record_retained_retry(&mut self) {
        self.stats.retained_retry_frames = self.stats.retained_retry_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::RetainedRetry;
    }
    #[inline]
    #[doc(hidden)] pub fn record_idle_skip(&mut self) {
        self.stats.idle_skipped_frames = self.stats.idle_skipped_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::IdlePaintSkip;
    }
    #[inline(always)]
    #[doc(hidden)] pub fn matches_cur_nodes_gen(&self, _nodes_gen: u64) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn subtree_end_for_gen(
        &self,
        _o: usize,
        _nodes_len: usize,
        _nodes_gen: u64,
    ) -> Option<usize> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn clear_same_id_topo(&mut self) {}
    #[inline(always)]
    #[doc(hidden)] pub fn on_identity_nodes_gen(&mut self, _before_gen: u64, _after_gen: u64) {}
    #[inline(always)]
    #[doc(hidden)] pub fn recorded_unboxed_shape(
        &self,
        _idx: usize,
        _nodes_gen: u64,
    ) -> Option<bool> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn note_same_id_topo(
        &mut self,
        _prev_gen: u64,
        _cur_gen: u64,
        _len: usize,
        _clean_epochs_proven: bool,
        _skip_spans: &[crate::runtime::memo_reuse::CleanApplySpan],
        _reused: &[crate::runtime::memo_reuse::ReusedSpan],
        _virtual_lists: &[usize],
        _text_fill_gen: u64,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn is_recording(&self) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn recs_len(&self) -> usize {
        0
    }
    #[inline(always)]
    #[doc(hidden)] pub fn recording_header(&self, _i: usize) -> Option<(u32, u64)> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn leaf_splice_info(
        &self,
        _i: usize,
    ) -> Option<(NodeId, u32, [u32; 2], u64, bool)> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn node_for_instance(
        &self,
        _nodes: &[Node],
        _instance_index: usize,
    ) -> Option<usize> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn invalidate(&mut self) {
        self.off_once = true;
    }
    #[doc(hidden)] pub fn rest_with_side_tables(
        &mut self,
        _live_nodes: usize,
        _live_inst: usize,
        _live_hits: [usize; 5],
        _live_marks: usize,
        _live_side: (usize, usize, usize, usize),
        idle_rest: bool,
    ) {
        self.retained.rest(idle_rest);
        crate::runtime::rest::shrink_vec(&mut self.moved, 0);
        if let Some(cp) = self.cycles.caret_pulse.as_mut() {
            crate::runtime::rest::shrink_vec(&mut cp.rects, 2);
        }
    }
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.retained.retained_bytes().saturating_add(
            self.moved
                .capacity()
                .saturating_mul(std::mem::size_of::<NodeId>()),
        )
    }
    #[doc(hidden)] pub fn release_hidden(&mut self) {
        let frame = self.frame;
        let paint = self.cycles.paint;
        let ambient_period = self.cycles.ambient_period;
        #[cfg(debug_assertions)]
        let (check_mismatches, verify_mismatches, strict_check, force_copy) = (
            self.check_mismatches,
            self.verify_mismatches,
            self.strict_check,
            self.force_copy,
        );
        *self = Self::default();
        self.frame = frame;
        self.cycles.paint = paint;
        self.cycles.ambient_period = ambient_period;
        #[cfg(debug_assertions)]
        {
            self.check_mismatches = check_mismatches;
            self.verify_mismatches = verify_mismatches;
            self.strict_check = strict_check;
            self.force_copy = force_copy;
        }
    }
}
