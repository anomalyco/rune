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
pub(in crate::runtime) use super::keep_rest::shrink_live_vec;
pub(in crate::runtime::paint) use super::keep_rest::{
    rest_paint_state, shrink_tight_clear, shrink_tight_vec,
};
use super::*;

#[path = "stub/cycle.rs"]
pub(super) mod cycle;
#[path = "stub/runtime.rs"]
mod runtime;

static EPOCH: AtomicU32 = AtomicU32::new(1);

/// A new commit epoch for a node built from its element.
#[inline]
pub(in crate::runtime) fn next_epoch() -> u32 {
    EPOCH.fetch_add(1, Ordering::Relaxed)
}

#[inline]
pub(super) fn current_epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

pub(in crate::runtime::paint) const RANGE_HITS: u8 = 1 << 0;
pub(in crate::runtime::paint) const RANGE_WHEEL: u8 = 1 << 1;
pub(in crate::runtime::paint) const RANGE_OVERLAY: u8 = 1 << 2;
pub(in crate::runtime::paint) const RANGE_HELP: u8 = 1 << 3;
pub(in crate::runtime::paint) const RANGE_DROP: u8 = 1 << 4;

/// Ensures `now` has room for `was_len` plus refill slack (`1.125×` below `128 KiB`, `1.25×`
/// quarter-octave above).
#[inline]
pub(in crate::runtime::paint) fn reserve_twin_headroom<T>(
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
pub(in crate::runtime::paint) fn mix_growth_bottom(_gb: Option<f32>) -> u64 {
    0
}

#[inline(always)]
pub(in crate::runtime) fn inh_key_from_base(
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
pub(in crate::runtime::paint) enum NodeImage {
    #[default]
    None,
    Held(crate::pixels::Held),
    Unkeepable,
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct ShiftNode {
    pub(in crate::runtime) screen_r: [f32; 4],
    pub(in crate::runtime) r: [f32; 4],
    pub(in crate::runtime) rect_pt: [f32; 4],
    pub(in crate::runtime) m: f32,
    pub(in crate::runtime) visible: bool,
    pub(in crate::runtime) can_snap: bool,
    pub(in crate::runtime) gliding: bool,
    pub(in crate::runtime) isolate: bool,
    pub(in crate::runtime) unmasked: bool,
    pub(in crate::runtime) hover_owner: bool,
    pub(in crate::runtime) group_hidden: bool,
    pub(in crate::runtime) effective_opacity: f32,
    pub(in crate::runtime) unclamped_r3: f32,
    pub(in crate::runtime) sc: f32,
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct PaintRec {
    pub(in crate::runtime::paint) id: NodeId,
    pub(in crate::runtime::paint) inh: u64,
    pub(in crate::runtime::paint) end: u32,
    pub(in crate::runtime::paint) inst_start: u32,
    pub(in crate::runtime::paint) range_mask: u8,
}

impl PaintRec {
    #[inline(always)]
    pub(in crate::runtime::paint) fn capture_slot(self) -> u8 {
        0
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn set_capture_slot(&mut self, _slot: u8) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn keep(self) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn set_keep(&mut self, _keep: bool) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn has_marker(self) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn inst_end(self, _extras: &[[u32; 2]]) -> u32 {
        0
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn inst(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn set_inst_end(
        &mut self,
        _extras: &mut Vec<[u32; 2]>,
        _new_end: u32,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn shift_inst(
        &mut self,
        _extras: &mut [[u32; 2]],
        _delta: isize,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn sub_inst_base(
        &mut self,
        _extras: &mut [[u32; 2]],
        _base: u32,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn clamp_inst_end(
        &mut self,
        _extras: &mut [[u32; 2]],
        _max_end: u32,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn hits(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn wheel(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn overlay(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn help(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn drop_hits(self, _extras: &[[u32; 2]]) -> [u32; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn rebase_retained_hit_ranges(
        &self,
        _extras: &mut [[u32; 2]],
        _bases: [u32; 5],
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn clamp_retained_hit_ends(
        &self,
        _extras: &mut [[u32; 2]],
        _ends: [u32; 5],
    ) {
    }
}

pub(in crate::runtime::paint) struct PrevHitGeom<'a> {
    pub(in crate::runtime::paint) hits: &'a [(NodeId, [f32; 4])],
    #[cfg(target_os = "windows")]
    pub(in crate::runtime::paint) help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    pub(in crate::runtime::paint) drawn: &'a [[f32; 4]],
    pub(in crate::runtime::paint) drawn_scale: &'a [f32],
    pub(in crate::runtime::paint) inh: &'a [Inh],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    pub(in crate::runtime::paint) fn inh_turn_at(&self, _i: usize) -> u32 {
        0
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn drawn_scale_at(&self, _i: usize) -> f32 {
        1.0
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn inh_clip_at(&self, _i: usize) -> [f32; 4] {
        crate::render::NO_CLIP
    }
}

#[derive(Default)]
pub(in crate::runtime) struct UploadPrefixTracker {
    pub(in crate::runtime) active_stream_gen: u64,
    pub(in crate::runtime) active_len: usize,
    pub(in crate::runtime) uploaded_stream_gen: u64,
    pub(in crate::runtime) uploaded_len: usize,
    pub(in crate::runtime) hold_build_frame: Option<u64>,
}

impl UploadPrefixTracker {
    #[inline(always)]
    pub(in crate::runtime) fn invalidate(&mut self) {}
}

#[derive(Default)]
pub(in crate::runtime) struct PaintKeep {
    pub(in crate::runtime) cycles: cycle::CyclePaint,
    pub(in crate::runtime::paint) recs: Vec<PaintRec>,
    pub(in crate::runtime::paint) rec_extras: Vec<[u32; 2]>,
    pub(in crate::runtime::paint) prev_rec_extras: Vec<[u32; 2]>,
    pub(in crate::runtime::paint) instances: Vec<Instance>,
    pub(in crate::runtime::paint) marks: Vec<u32>,
    pub(super) has_marks: bool,
    pub(in crate::runtime::paint) hits: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) wheel: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) overlay: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    pub(in crate::runtime::paint) drop: Vec<(NodeId, [f32; 4], usize)>,
    pub(in crate::runtime::paint) retained: super::retained::keep::RetainedKeepState,
    pub(in crate::runtime::paint) drawn_scale: Vec<f32>,
    pub(in crate::runtime::paint) seen: super::state::BitVec,
    pub(in crate::runtime) images: Vec<crate::pixels::Held>,
    pub(super) dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    pub(super) prev_dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    pub(in crate::runtime) moved: Vec<NodeId>,
    pub(in crate::runtime::paint) recording: bool,
    pub(in crate::runtime::paint) in_lifted: bool,
    pub(in crate::runtime::paint) built_srgb_blend: Option<bool>,
    pub(in crate::runtime) frame: u64,
    pub(in crate::runtime::paint) prev_has_outlines: bool,
    pub(in crate::runtime::paint) node_unquantized_tri: bool,
    pub(in crate::runtime::paint) old: Vec<u32>,
    pub(in crate::runtime::paint) hi: usize,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) force_copy: bool,
    pub(in crate::runtime) frame_hits: u32,
    pub(in crate::runtime) frame_misses: u32,
    pub(in crate::runtime) frame_paint_passes: u8,
    pub(in crate::runtime) frame_unshifted_hits: u64,
    pub(in crate::runtime) frame_exec_path: crate::frame::stage::FrameExecPath,
    pub(in crate::runtime) stats: crate::frame::stage::PaintKeepFastPathSnapshot,
    pub(in crate::runtime) off_once: bool,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) check_mismatches: usize,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) verify_mismatches: usize,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) strict_check: bool,
}

impl PaintKeep {
    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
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
    pub(in crate::runtime::paint) fn subtree_shift_vis_cleared(&self, _node_idx: usize) -> bool {
        true
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn copy_scene_stamps(
        &mut self,
        _i: usize,
        _o: usize,
        _len: usize,
    ) {
    }
    #[inline]
    pub(in crate::runtime) fn begin_frame_telemetry(&mut self, _track_reasons: bool) {
        self.frame_paint_passes = 0;
        self.frame_unshifted_hits = 0;
        self.frame_exec_path = crate::frame::stage::FrameExecPath::Unknown;
    }
    #[inline]
    pub(in crate::runtime) fn record_shape_splice(&mut self) {
        self.stats.shape_spliced_frames = self.stats.shape_spliced_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::ShapeSplice;
    }
    #[inline]
    pub(in crate::runtime) fn record_double_build_shape(&mut self) {
        self.stats.double_build_frames = self.stats.double_build_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::DoubleBuildShape;
    }
    #[inline]
    pub(in crate::runtime) fn record_retained_retry(&mut self) {
        self.stats.retained_retry_frames = self.stats.retained_retry_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::RetainedRetry;
    }
    #[inline]
    pub(in crate::runtime) fn record_idle_skip(&mut self) {
        self.stats.idle_skipped_frames = self.stats.idle_skipped_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::IdlePaintSkip;
    }
    #[inline(always)]
    pub(in crate::runtime) fn matches_cur_nodes_gen(&self, _nodes_gen: u64) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime) fn subtree_end_for_gen(
        &self,
        _o: usize,
        _nodes_len: usize,
        _nodes_gen: u64,
    ) -> Option<usize> {
        None
    }
    #[inline(always)]
    pub(in crate::runtime) fn clear_same_id_topo(&mut self) {}
    #[inline(always)]
    pub(in crate::runtime) fn on_identity_nodes_gen(&mut self, _before_gen: u64, _after_gen: u64) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn recorded_unboxed_shape(
        &self,
        _idx: usize,
        _nodes_gen: u64,
    ) -> Option<bool> {
        None
    }
    #[inline(always)]
    pub(in crate::runtime) fn note_same_id_topo(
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
    pub(in crate::runtime::paint) fn is_recording(&self) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn recs_len(&self) -> usize {
        0
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn recording_header(&self, _i: usize) -> Option<(u32, u64)> {
        None
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn leaf_splice_info(
        &self,
        _i: usize,
    ) -> Option<(NodeId, u32, [u32; 2], u64, bool)> {
        None
    }
    #[inline(always)]
    pub(crate) fn node_for_instance(
        &self,
        _nodes: &[Node],
        _instance_index: usize,
    ) -> Option<usize> {
        None
    }
    #[inline(always)]
    pub(in crate::runtime) fn invalidate(&mut self) {
        self.off_once = true;
    }
    pub(in crate::runtime) fn rest_with_side_tables(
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
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        self.retained.retained_bytes().saturating_add(
            self.moved
                .capacity()
                .saturating_mul(std::mem::size_of::<NodeId>()),
        )
    }
    pub(in crate::runtime) fn release_hidden(&mut self) {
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
