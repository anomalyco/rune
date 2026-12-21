//! Retained-layer `PaintKeep` support for descendants strictly inside an active eligible
//! [`crate::El::retained_layer`] capture.
//!
//! While a capture is open, descendant `PaintRec` entries record live buffer offsets and are tagged
//! with [`ACTIVE_CAPTURE_SLOT`]. When the capture closes as eligible, its descendants' slice ranges
//! are rebased relative to the capture start and tagged with a compact 1-based slot index
//! (`1..=254`). On the next frame, kept copies and debug self-checks read instances and marks
//! zero-copy from `PresentBridge::contents[content_idx]` and raw hits from pooled twin buffers.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::ops::Range;

use rune_motion::NodeId;
use rune_paint::Instance;
use rune_present::POSE_MAX_RETAINED_INSTANCES;

use crate::present::{LayerContentKey, OpenRetainedCapture, PresentBridge, RetainedLayerId};

use super::super::keep::{PaintKeep, PaintRec};
use super::super::state::PaintState;
use crate::runtime::RuntimeCore;

/// `PaintRec::capture_slot` for ordinary base-stream nodes.
#[doc(hidden)] pub const BASE_CAPTURE_SLOT: u8 = 0;
/// Temporary `PaintRec::capture_slot` for an in-progress eligible capture before rebasing.
#[doc(hidden)] pub const ACTIVE_CAPTURE_SLOT: u8 = u8::MAX;
/// Maximum number of retained layers tracked per frame by compact `u8` slot tags (`1..=254`).
const MAX_RETAINED_KEEP_SLOTS: usize = (u8::MAX - 1) as usize;

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RetainedUnpainted {
    #[doc(hidden)] pub node: u32,
    rect_px: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct CloseIneligibleMemo {
    #[doc(hidden)] pub id: RetainedLayerId,
    #[doc(hidden)] pub viewport_bits: [u32; 2],
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub scroll_offset: [f32; 2],
    #[doc(hidden)] pub half_span: [f32; 2],
    #[doc(hidden)] pub traits: crate::present::LayerTraits,
    #[doc(hidden)] pub reason: crate::present::FallbackReason,
    #[doc(hidden)] pub flags: u8,
}

#[derive(Clone, Copy, Debug)]
struct RetainedKeepSlot {
    layer_id: RetainedLayerId,
    content_idx: usize,
    content_key: LayerContentKey,
    cull_rect_px: [f32; 4],
    budget_exceeded: bool,
    hits_base: usize,
    hits_len: usize,
    wheel_base: usize,
    wheel_len: usize,
    help_base: usize,
    help_len: usize,
    overlay_base: usize,
    overlay_len: usize,
    unpainted_base: usize,
    unpainted_len: usize,
}

/// Captured read-only `El::drawn_rect_into` group for one active retained layer.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RetainedDrawnRectGroup {
    #[doc(hidden)] pub layer_id: RetainedLayerId,
    #[doc(hidden)] pub base_scroll_offset: rune_motion::Vec2,
    start: usize,
    len: usize,
}

/// Previous-frame retained-capture metadata and pooled raw hit/wheel/help/overlay slices stored on
/// `PaintKeep`. Stays completely empty (0 heap allocations) when a window has no retained layers.
#[derive(Default)]
#[doc(hidden)] pub struct RetainedKeepState {
    cur_slots: Vec<RetainedKeepSlot>,
    prev_slots: Vec<RetainedKeepSlot>,
    cur_hits: Vec<(NodeId, [f32; 4])>,
    prev_hits: Vec<(NodeId, [f32; 4])>,
    cur_wheel: Vec<(NodeId, [f32; 4])>,
    prev_wheel: Vec<(NodeId, [f32; 4])>,
    cur_help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    prev_help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    cur_overlay: Vec<[f32; 4]>,
    prev_overlay: Vec<[f32; 4]>,
    #[doc(hidden)] pub cur_unpainted: Vec<RetainedUnpainted>,
    prev_unpainted: Vec<RetainedUnpainted>,
    #[doc(hidden)] pub open_unpainted_start: usize,
    drawn_rect_groups: Vec<RetainedDrawnRectGroup>,
    drawn_rect_entries: Vec<([f32; 4], crate::Live<[f32; 4]>)>,
    #[doc(hidden)] pub close_ineligible: [Option<CloseIneligibleMemo>; 4],
    node_unpainted: bool,
    #[doc(hidden)] pub preserve_scroll_on_next_commit: bool,
}

impl RetainedKeepState {
    #[inline]
    #[doc(hidden)] pub fn has_cur(&self) -> bool { !self.cur_slots.is_empty() }
    #[inline]
    #[doc(hidden)] pub fn has_prev(&self) -> bool { !self.prev_slots.is_empty() }

    /// Swaps current-frame retained keep metadata into `prev_*` at the start of a new paint.
    #[cold] #[inline(never)] #[doc(hidden)] pub fn swap_impl(&mut self) {
        use std::mem::swap;
        swap(&mut self.cur_slots, &mut self.prev_slots); self.cur_slots.clear();
        swap(&mut self.cur_hits, &mut self.prev_hits); self.cur_hits.clear();
        swap(&mut self.cur_wheel, &mut self.prev_wheel); self.cur_wheel.clear();
        swap(&mut self.cur_help, &mut self.prev_help); self.cur_help.clear();
        swap(&mut self.cur_overlay, &mut self.prev_overlay); self.cur_overlay.clear();
        swap(&mut self.cur_unpainted, &mut self.prev_unpainted); self.cur_unpainted.clear();
        self.open_unpainted_start = 0;
        self.node_unpainted = false;
    }

    /// Clears current-frame retained keep buffers before a same-frame retry pass without touching
    /// `prev_*`.
    #[cold] #[inline(never)] #[doc(hidden)] pub fn clear_cur_impl(&mut self) {
        self.cur_slots.clear(); self.cur_hits.clear(); self.cur_wheel.clear();
        self.cur_help.clear(); self.cur_overlay.clear(); self.cur_unpainted.clear();
        self.open_unpainted_start = 0;
        self.clear_drawn_rects();
        self.node_unpainted = false;
    }

    /// Clears captured descendant `El::drawn_rect_into` bindings at the start of a real paint pass,
    /// retaining allocated capacity for steady-state reuse.
    #[cold] #[inline(never)]
    #[doc(hidden)] pub fn clear_drawn_rects_impl(&mut self) {
        self.drawn_rect_groups.clear();
        self.drawn_rect_entries.clear();
    }

    /// Takes `drawn_rect_entries` so capture appends directly into its retained capacity without
    /// allocating a temporary `Vec`.
    #[inline]
    pub(super) fn take_drawn_rect_entries(&mut self) -> Vec<([f32; 4], crate::Live<[f32; 4]>)> {
        std::mem::take(&mut self.drawn_rect_entries)
    }

    /// Restores `entries` taken by [`Self::take_drawn_rect_entries`] and records a group for the
    /// newly appended `start..` tail when non-empty.
    pub(super) fn finish_drawn_rect_entries(
        &mut self,
        layer_id: RetainedLayerId,
        base_scroll_offset: rune_motion::Vec2,
        start: usize,
        entries: Vec<([f32; 4], crate::Live<[f32; 4]>)>,
    ) {
        self.drawn_rect_entries = entries;
        let len = self.drawn_rect_entries.len().saturating_sub(start);
        if len > 0 {
            self.drawn_rect_groups.push(RetainedDrawnRectGroup {
                layer_id,
                base_scroll_offset,
                start,
                len,
            });
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_rect_groups(&self) -> &[RetainedDrawnRectGroup] {
        &self.drawn_rect_groups
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_rect_slice(
        &self,
        group: &RetainedDrawnRectGroup,
    ) -> &[([f32; 4], crate::Live<[f32; 4]>)] {
        let end = group
            .start
            .saturating_add(group.len)
            .min(self.drawn_rect_entries.len());
        let start = group.start.min(end);
        &self.drawn_rect_entries[start..end]
    }

    #[inline]
    #[doc(hidden)] pub fn all_drawn_rects_unsubscribed(&self) -> bool {
        self.drawn_rect_entries
            .iter()
            .all(|(_, live)| !live.source.has_active_subscribers())
    }

    /// Marks that the node currently being painted omitted lines or imagery in an active scrollable
    /// retained capture so it repaints next frame and keeps `PaintedCoverage` exact.
    #[inline]
    #[doc(hidden)] pub fn mark_node_unpainted(&mut self) {
        self.node_unpainted = true;
    }

    /// Consumes the per-node unpainted coverage flag when `keep_painted` finishes a node.
    #[inline]
    #[doc(hidden)] pub fn take_node_unpainted(&mut self) -> bool {
        super::latch::used() && std::mem::take(&mut self.node_unpainted)
    }

    /// Marks the start index in `cur_unpainted` for the newly activated eligible capture.
    #[inline]
    #[doc(hidden)] pub fn begin_open_capture(&mut self) {
        self.open_unpainted_start = self.cur_unpainted.len();
    }

    /// Records a clipped text-line band omitted outside `cull_rect_px` for node `node` without
    /// poisoning `PaintRec::keep` up ancestor rows/stacks.
    #[inline]
    #[doc(hidden)] pub fn record_partial_text(&mut self, node: usize, rect_px: [f32; 4]) {
        self.cur_unpainted.push(RetainedUnpainted { node: node as u32, rect_px });
    }

    /// Releases excess swap capacity on rest and periodic active trim (`1.5x` target on live
    /// `cur_*` buffers; on active trim, cleared `prev_*` twins track `1.5x` of live working set
    /// to avoid steady-state sawtooth reallocations, and drop to 0 on idle `rest` or when empty).
    #[cold] #[inline(never)] #[doc(hidden)] pub fn rest_impl(&mut self, idle_rest: bool) {
        use super::super::keep::{shrink_tight_clear, shrink_tight_vec};
        let has_live = !self.cur_slots.is_empty();
        let cap = if idle_rest || !has_live { 0 } else { 32 };
        let slot_cap = if idle_rest || !has_live { 0 } else { 8 };
        let tf = |live_len: usize, floor: usize| {
            if idle_rest || !has_live { 0 } else { live_len.saturating_add(live_len / 2).max(floor) }
        };
        shrink_tight_vec(&mut self.cur_slots, slot_cap);
        shrink_tight_clear(&mut self.prev_slots, tf(self.cur_slots.len(), slot_cap));
        shrink_tight_vec(&mut self.cur_hits, cap);
        shrink_tight_clear(&mut self.prev_hits, tf(self.cur_hits.len(), cap));
        shrink_tight_vec(&mut self.cur_wheel, cap);
        shrink_tight_clear(&mut self.prev_wheel, tf(self.cur_wheel.len(), cap));
        shrink_tight_vec(&mut self.cur_help, cap);
        shrink_tight_clear(&mut self.prev_help, tf(self.cur_help.len(), cap));
        shrink_tight_vec(&mut self.cur_overlay, cap);
        shrink_tight_clear(&mut self.prev_overlay, tf(self.cur_overlay.len(), cap));
        shrink_tight_vec(&mut self.cur_unpainted, slot_cap);
        shrink_tight_clear(&mut self.prev_unpainted, tf(self.cur_unpainted.len(), slot_cap));
        shrink_tight_vec(&mut self.drawn_rect_groups, slot_cap);
        shrink_tight_vec(&mut self.drawn_rect_entries, cap);
        if idle_rest { self.close_ineligible = [None; 4]; }
        self.open_unpainted_start = 0;
        self.node_unpainted = false;
    }

    /// Approximate Rust heap bytes held by retained keep metadata and raw hit swap buffers.
    #[cold] #[inline(never)]
    #[doc(hidden)] pub fn retained_bytes_impl(&self) -> usize {
        #[inline(always)]
        fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        vb(&self.cur_slots) + vb(&self.prev_slots)
            + vb(&self.cur_hits) + vb(&self.prev_hits)
            + vb(&self.cur_wheel) + vb(&self.prev_wheel)
            + vb(&self.cur_help) + vb(&self.prev_help)
            + vb(&self.cur_overlay) + vb(&self.prev_overlay)
            + vb(&self.cur_unpainted) + vb(&self.prev_unpainted)
            + vb(&self.drawn_rect_groups) + vb(&self.drawn_rect_entries)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn twin_capacities(&self) -> [(usize, usize); 5] {
        [
            (self.cur_slots.capacity(), self.prev_slots.capacity()),
            (self.cur_hits.capacity(), self.prev_hits.capacity()),
            (self.cur_wheel.capacity(), self.prev_wheel.capacity()),
            (self.cur_help.capacity(), self.prev_help.capacity()),
            (self.cur_overlay.capacity(), self.prev_overlay.capacity()),
        ]
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn seed_peak_for_test(
        &mut self,
        slots: usize,
        hits: usize,
        live_slots: usize,
        live_hits: usize,
    ) {
        rune_core::render_used::mark_retained_layer();
        let dummy_slot = RetainedKeepSlot {
            layer_id: RetainedLayerId(1), content_idx: 0, content_key: LayerContentKey::default(),
            cull_rect_px: [0.0; 4], budget_exceeded: false, hits_base: 0, hits_len: live_hits,
            wheel_base: 0, wheel_len: 0, help_base: 0, help_len: 0,
            overlay_base: 0, overlay_len: 0, unpainted_base: 0, unpainted_len: 0,
        };
        self.cur_slots.clear(); self.cur_slots.reserve_exact(slots); self.cur_slots.resize(live_slots, dummy_slot);
        self.prev_slots.clear(); self.prev_slots.reserve_exact(slots); self.prev_slots.resize(slots, dummy_slot);
        self.cur_hits.clear(); self.cur_hits.reserve_exact(hits); self.cur_hits.resize(live_hits, (NodeId(1), [0.0; 4]));
        self.prev_hits.clear(); self.prev_hits.reserve_exact(hits); self.prev_hits.resize(hits, (NodeId(1), [0.0; 4]));
        self.cur_wheel.clear();
        self.cur_wheel.reserve_exact(hits);
        self.prev_wheel.clear();
        self.prev_wheel.reserve_exact(hits);
        self.cur_help.clear();
        self.cur_help.reserve_exact(hits);
        self.prev_help.clear();
        self.prev_help.reserve_exact(hits);
        self.cur_overlay.clear();
        self.cur_overlay.reserve_exact(hits);
        self.prev_overlay.clear();
        self.prev_overlay.reserve_exact(hits);
    }
}

/// Borrowed previous-frame output slices for a kept `PaintRec`, resolved either from `PaintKeep`'s
/// base-stream buffers or from `PresentBridge::contents[slot]` + `RetainedKeepState`.
#[doc(hidden)] pub struct PrevPaintSlices<'a> {
    #[doc(hidden)] pub instances: &'a [Instance],
    #[doc(hidden)] pub marks: Option<&'a [u32]>,
    #[doc(hidden)] pub hits: &'a [(NodeId, [f32; 4])],
    #[doc(hidden)] pub wheel: &'a [(NodeId, [f32; 4])],
    #[doc(hidden)] pub overlay: &'a [[f32; 4]],
    #[doc(hidden)] pub help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    #[doc(hidden)] pub drop: &'a [(NodeId, [f32; 4], usize)],
}

#[inline(always)]
fn range_of(a: [u32; 2]) -> Range<usize> {
    a[0] as usize..a[1] as usize
}

#[inline(always)]
fn offset_range(a: [u32; 2], base: usize) -> Range<usize> {
    base + a[0] as usize..base + a[1] as usize
}

/// Resolves the previous-frame output slices for `was` from either `PaintKeep` (base stream) or
/// `PresentBridge::contents` + `RetainedKeepState` (retained capture descendant).
///
/// # Invariants
/// For retained records (`was.capture_slot != BASE_CAPTURE_SLOT`), callers must have already
/// validated `was` via `retained_keep_slot_matches` and `retained_keep_can_copy` in the same
/// frame so `prev_slots`, `bridge.contents`, and all recorded slice ranges are guaranteed in-bounds.
#[track_caller]
#[doc(hidden)] pub fn prev_paint_slices<'a>(paint: &'a PaintState, was: PaintRec) -> PrevPaintSlices<'a> {
    prev_paint_slices_in(paint.present.as_deref(), paint.keep.or_init(), was)
}

#[inline(always)]
#[track_caller]
fn prev_paint_slices_in<'a>(present: Option<&'a PresentBridge>, k: &'a PaintKeep, was: PaintRec) -> PrevPaintSlices<'a> {
    let ex = &k.prev_rec_extras;
    let was_inst = was.inst(ex);
    if was.capture_slot() == BASE_CAPTURE_SLOT || !super::latch::used() { debug_assert_eq!(was.capture_slot(), BASE_CAPTURE_SLOT);
        return PrevPaintSlices {
            instances: &k.instances[range_of(was_inst)],
            marks: k.marks.get(range_of(was_inst)),
            hits: &k.hits[range_of(was.hits(ex))],
            wheel: &k.wheel[range_of(was.wheel(ex))],
            overlay: &k.overlay[range_of(was.overlay(ex))],
            help: &k.help[range_of(was.help(ex))],
            drop: &k.drop[range_of(was.drop_hits(ex))],
        };
    }
    let slot = &k.retained.prev_slots[(was.capture_slot() - 1) as usize];
    let content = &present.unwrap().contents[slot.content_idx];
    PrevPaintSlices {
        instances: &content.instances[range_of(was_inst)],
        marks: content
            .marks
            .as_deref()
            .and_then(|m| m.get(range_of(was_inst))),
        hits: &k.retained.prev_hits[offset_range(was.hits(ex), slot.hits_base)],
        wheel: &k.retained.prev_wheel[offset_range(was.wheel(ex), slot.wheel_base)],
        overlay: &k.retained.prev_overlay[offset_range(was.overlay(ex), slot.overlay_base)],
        help: &k.retained.prev_help[offset_range(was.help(ex), slot.help_base)],
        drop: &[],
    }
}

/// Copies a kept subtree's previous-frame instances, marks, and hit lists into `rt`, applying
/// `shift_pt` (`[ddx, ddy]`) to hit rectangles when scroll-shifting.
#[doc(hidden)] pub fn copy_prev_slices(
    rt: &mut RuntimeCore,
    r: PaintRec,
    inst_base: usize,
    hit_base: usize,
    shift_pt: Option<[f32; 2]>,
) {
    let shift_rect = |rect: [f32; 4], d: [f32; 2]| [rect[0] + d[0], rect[1] + d[1], rect[2] + d[0], rect[3] + d[1]];
    let mut found_marker = false;
    {
        let k = rt.paint.keep.or_init();
        let prev = prev_paint_slices_in(rt.paint.present.as_deref(), k, r);
        rt.instances.extend_from_slice(prev.instances);
        if rt.track_marks {
            rt.marks.resize(inst_base, 0);
            if let Some(copied) = prev.marks {
                found_marker = k.has_marks
                    && !rt.paint.has_compositor_markers
                    && copied.iter().any(|&m| m != 0);
                rt.marks.extend_from_slice(copied);
            }
        }
        if let Some(d) = shift_pt {
            rt.hit.hits.extend(prev.hits.iter().map(|&(id, rect)| (id, shift_rect(rect, d))));
            rt.hit.wheel_hits.extend(prev.wheel.iter().map(|&(id, rect)| (id, shift_rect(rect, d))));
            rt.hit.overlay_hits.extend(prev.overlay.iter().map(|&rect| shift_rect(rect, d)));
        } else {
            rt.hit.hits.extend_from_slice(prev.hits);
            rt.hit.wheel_hits.extend_from_slice(prev.wheel);
            rt.hit.overlay_hits.extend_from_slice(prev.overlay);
        }
        if r.capture_slot() == BASE_CAPTURE_SLOT {
            let prev_range = range_of(r.hits(&k.prev_rec_extras));
            rt.hit.copy_kept_packed_hits(prev_range, k.hits.len(), hit_base, rt.tree.nodes_gen(), rt.commit.commit_gen(), shift_pt);
        } else if !prev.hits.is_empty() {
            rt.hit.abort_packed_recording();
        }
        if !prev.help.is_empty() || !prev.drop.is_empty() {
            let r_hits0 = r.hits(&k.prev_rec_extras)[0] as usize;
            let seq = |sq: usize| sq + hit_base - r_hits0;
            let sr = |rect: [f32; 4]| shift_pt.map_or(rect, |d| shift_rect(rect, d));
            rt.hit.help_hits.extend(prev.help.iter().map(|&(id, rect, sq, l)| (id, sr(rect), seq(sq), l)));
            rt.hit.drop_hits.extend(prev.drop.iter().map(|&(id, rect, sq)| (id, sr(rect), seq(sq))));
        }
    }
    if found_marker || r.has_marker() {
        rt.paint.has_compositor_markers = true;
    }
    if super::latch::used() && r.capture_slot() != BASE_CAPTURE_SLOT && shift_pt.is_none() {
        let (present, keep) = (&mut rt.paint.present, rt.paint.keep.or_insert());
        let slot = keep.retained.prev_slots[(r.capture_slot() - 1) as usize];
        if slot.unpainted_len > 0
            && let Some(&cur_i) = rt.tree.node_index.get(&r.id)
            && let Some(cap) = present.as_deref_mut().and_then(|p| p.open_capture.as_mut())
        {
            let (o, o_end) = (keep.old[cur_i] as usize, r.end as usize);
            for idx in slot.unpainted_base..slot.unpainted_base + slot.unpainted_len {
                let u = keep.retained.prev_unpainted[idx];
                let n = u.node as usize;
                if n >= o && n < o_end {
                    cap.note_unpainted_px(u.rect_px);
                    keep.retained.cur_unpainted.push(RetainedUnpainted {
                        node: (cur_i + (n - o)) as u32,
                        rect_px: u.rect_px,
                    });
                }
            }
        }
    }
}

#[inline(always)]
fn cull_changed_edges_safe(
    bounds: [f32; 4],
    shifted: [f32; 4],
    prev_cull: [f32; 4],
    cur_cull: [f32; 4],
    shift_px: [f32; 2],
) -> bool {
    const PAD: f32 = 3.0;
    if bounds[0] > bounds[2] || bounds[1] > bounds[3] {
        return false;
    }
    if (prev_cull[0].to_bits() != cur_cull[0].to_bits() || shift_px[0] != 0.0)
        && (bounds[0] < prev_cull[0] + PAD || shifted[0] < cur_cull[0] + PAD)
    {
        return false;
    }
    if (prev_cull[1].to_bits() != cur_cull[1].to_bits() || shift_px[1] != 0.0)
        && (bounds[1] < prev_cull[1] + PAD || shifted[1] < cur_cull[1] + PAD)
    {
        return false;
    }
    if (prev_cull[2].to_bits() != cur_cull[2].to_bits() || shift_px[0] != 0.0)
        && (bounds[2] > prev_cull[2] - PAD || shifted[2] > cur_cull[2] - PAD)
    {
        return false;
    }
    if (prev_cull[3].to_bits() != cur_cull[3].to_bits() || shift_px[1] != 0.0)
        && (bounds[3] > prev_cull[3] - PAD || shifted[3] > cur_cull[3] - PAD)
    {
        return false;
    }
    true
}

#[inline(always)]
fn box_strictly_outside(b: [f32; 4], clip: [f32; 4]) -> bool {
    const PAD: f32 = 3.0;
    b[2] < clip[0] - PAD || b[0] > clip[2] + PAD || b[3] < clip[1] - PAD || b[1] > clip[3] + PAD
}

impl PaintRetainedKeepCoreExt for RuntimeCore {
    /// Determines `(keep, capture_slot)` when opening `PaintRec` for node `i`.
    ///
    /// Keeps `rec.keep = false` on capture roots and inside fallback captures so capture open/close
    /// always runs, while permitting `PaintKeep` hits on descendants strictly inside an active
    /// eligible retained capture.
    #[cold] #[inline(never)] #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_keep_open_state_impl(
        &mut self,
        i: usize,
        keep: bool,
    ) -> (bool, u8) {
        self.paint.keep.or_insert().retained.node_unpainted = false;
        let Some(cap) = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
        else {
            return (keep, BASE_CAPTURE_SLOT);
        };
        if !cap.children_active {
            return (keep && i != cap.node_index, BASE_CAPTURE_SLOT);
        }
        if cap.early_fallback.is_some() || i == cap.node_index {
            return (false, BASE_CAPTURE_SLOT);
        }
        (keep, ACTIVE_CAPTURE_SLOT)
    }

    /// Effective `PaintRec::capture_slot` for descendants under a folding layer owned by `owner`.
    ///
    /// Capture root `owner` itself stays tagged `BASE_CAPTURE_SLOT` while its children carry
    /// `ACTIVE_CAPTURE_SLOT`; when `owner`'s own isolation layer folds onto a single child, pass
    /// `ACTIVE_CAPTURE_SLOT` so `unmark_after` and `unmark_dot_cycles_after` update that child.
    #[cold] #[inline(never)] #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_unmark_owner_slot_impl(&self, owner: usize) -> u8 {
        if let Some(cap) = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            && cap.node_index == owner
            && cap.children_active
            && cap.early_fallback.is_none()
        {
            return ACTIVE_CAPTURE_SLOT;
        }
        self.paint.keep.or_init().recs[owner].capture_slot()
    }

    /// Returns `true` when `was_slot` matches the active capture context (both base stream, or both
    /// descendants of the same eligible retained layer with intact `PresentBridge::contents`).
    #[cold] #[inline(never)] #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_keep_slot_matches_impl(&self, was_slot: u8) -> bool {
        if was_slot == BASE_CAPTURE_SLOT {
            return !self.paint.is_capturing_retained();
        }
        if was_slot == ACTIVE_CAPTURE_SLOT {
            return false;
        }
        let Some(slot) = self
            .paint
            .keep.or_init()
            .retained
            .prev_slots
            .get((was_slot - 1) as usize)
        else {
            return false;
        };
        let Some(bridge) = self.paint.present.as_deref() else {
            return false;
        };
        let Some(cap) = bridge.open_capture.as_ref() else {
            return false;
        };
        cap.children_active
            && cap.early_fallback.is_none()
            && !slot.budget_exceeded
            && !cap.budget_exceeded
            && cap.spec.id == slot.layer_id
            && bridge
                .contents
                .get(slot.content_idx)
                .is_some_and(|c| c.layer_id == slot.layer_id && c.key == slot.content_key)
    }

    /// Verifies content key, slice bounds, instance budget headroom, `DotCycle` viewport wake
    /// safety, unseen nowrap-text bounds, and cull-window compatibility before copying retained
    /// descendant `r` spanning `span = (i, o, end)`.
    #[cold] #[inline(never)] #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))] fn retained_keep_can_copy_impl(
        &self,
        r: PaintRec,
        span: (usize, usize, usize),
        geom: (bool, [f32; 4], [f32; 4], [f32; 2]),
    ) -> bool {
        let (i, o, end) = span;
        let (any_seen, bounds, cull, shift_px) = geom;
        let Some(slot) = self.paint.keep.or_init().retained.prev_slots.get((r.capture_slot() - 1) as usize) else { return false };
        let Some(bridge) = self.paint.present.as_deref() else { return false };
        let Some(cap) = bridge.open_capture.as_ref() else { return false };
        if self.blocks_retained_keep_for_sticky_ancestor(cap, i) { return false; }
        let Some(content) = bridge
            .contents
            .get(slot.content_idx)
            .filter(|c| c.layer_id == slot.layer_id && c.key == slot.content_key)
        else {
            return false;
        };
        let ex = &self.paint.keep.or_init().prev_rec_extras;
        let r_inst = r.inst(ex);
        let (r_hits, r_wheel, r_help, r_overlay, r_drop) =
            (r.hits(ex), r.wheel(ex), r.help(ex), r.overlay(ex), r.drop_hits(ex));
        if r_inst[1] < r_inst[0]
            || (r_inst[1] as usize) > content.instances.len()
            || r_hits[1] < r_hits[0]
            || (r_hits[1] as usize) > slot.hits_len
            || r_wheel[1] < r_wheel[0]
            || (r_wheel[1] as usize) > slot.wheel_len
            || r_help[1] < r_help[0]
            || (r_help[1] as usize) > slot.help_len
            || r_overlay[1] < r_overlay[0]
            || (r_overlay[1] as usize) > slot.overlay_len
            || r_drop[0] != r_drop[1]
        {
            return false;
        }
        if self.track_marks
            && content
                .marks
                .as_deref()
                .is_none_or(|m| (r_inst[1] as usize) > m.len())
        {
            return false;
        }
        if cap.spec.scroll.is_some() {
            let add = (r_inst[1] - r_inst[0]) as usize;
            if self
                .instances
                .len()
                .saturating_sub(cap.inst_start)
                .saturating_add(add)
                > POSE_MAX_RETAINED_INSTANCES
            {
                return false;
            }
        }
        let shifted_move = shift_px != [0.0, 0.0];
        // Inside a scrollable retained capture, `shift::plan` validates against the overscan
        // `cull_rect_px` (wider than window `vp`), so shifting a `DotCycle` could cross the window
        // viewport edge without recomputing `loop_vis`/`wakes`; repaint the `DotCycle` row fresh.
        if shifted_move && !self.paint.keep.or_init().prev_dot_cycles.is_empty() {
            let o_end = o + (end - i);
            if self
                .paint
                .keep.or_init()
                .prev_dot_cycles
                .iter()
                .any(|kd| kd.node >= o && kd.node < o_end)
            {
                return false;
            }
        }
        let cull_same = slot.cull_rect_px.map(f32::to_bits) == cap.cull_rect_px.map(f32::to_bits);
        // Reject partial-coverage subtrees whenever `cull_rect_px` changed OR `keep_or_paint` took
        // any `ShiftPlan` (`recs[i].inh != r.inh`, including zero-translation clip/group-rect
        // `Some([0, 0])` plans) so only exact unshifted copies (`shift_pt == None`) replay
        // `prev_unpainted` into `open_capture`.
        let has_plan = self.paint.keep.or_init().recs[i].inh != r.inh;
        if slot.unpainted_len > 0 && (!cull_same || shifted_move || has_plan) {
            let o_end = o + (end - i);
            let slice = &self.paint.keep.or_init().retained.prev_unpainted
                [slot.unpainted_base..slot.unpainted_base + slot.unpainted_len];
            if slice.iter().any(|u| { let n = u.node as usize; n >= o && n < o_end }) {
                return false;
            }
        }
        // Fresh paint (`build.rs:627`) expands horizontal visibility bounds only for nowrap or
        // negative-offset `line_layouts` text; ordinary unseen text rows (and any row still
        // vertically clear of `cap.cull_rect_px`) skip in O(1) via `ShiftMode::Offscreen`.
        if !any_seen && (!cull_same || shifted_move) {
            let sy0 = cull[1] + shift_px[1];
            let sy1 = cull[3] + shift_px[1];
            let y_outside = cull[1] <= cull[3]
                && (sy1 < cap.cull_rect_px[1] - 3.0 || sy0 > cap.cull_rect_px[3] + 3.0);
            if !y_outside
                && self.tree.nodes[i..end].iter().any(|n| {
                    n.text_spec().is_some_and(|sp| {
                        !sp.cold.line_layouts.is_empty()
                            && (sp.cold.has_nowrap_line_layout()
                                || sp.cold.has_negative_line_layout())
                    })
                })
            {
                return false;
            }
        }
        if cull_same {
            return true;
        }
        let shifted = |b: [f32; 4]| {
            [
                b[0] + shift_px[0],
                b[1] + shift_px[1],
                b[2] + shift_px[0],
                b[3] + shift_px[1],
            ]
        };
        if any_seen {
            cull_changed_edges_safe(
                bounds,
                shifted(bounds),
                slot.cull_rect_px,
                cap.cull_rect_px,
                shift_px,
            )
        } else {
            r_inst[0] == r_inst[1]
                && (cull[0] > cull[2] || box_strictly_outside(shifted(cull), cap.cull_rect_px))
        }
    }

    /// Saves raw capture hits and rebases all `ACTIVE_CAPTURE_SLOT` descendant `PaintRec` entries
    /// relative to the closing eligible capture's start offsets.
    fn record_and_rebase_retained_keep(
        &mut self,
        cap: &OpenRetainedCapture,
        content_idx: usize,
        content_key: LayerContentKey,
        starts: [usize; 5],
    ) {
        self.hit.abort_packed_recording();
        if !self.paint.keep.or_init().recording || self.paint.keep.or_init().in_lifted {
            return;
        }
        let [
            inst_start,
            hit_start,
            wheel_start,
            help_start,
            overlay_start,
        ] = starts;
        let drop_start = cap.drop_start.min(self.hit.drop_hits.len());
        let slot_idx = self.paint.keep.or_init().retained.cur_slots.len();
        if slot_idx >= MAX_RETAINED_KEEP_SLOTS {
            self.invalidate_retained_keep_capture(cap);
            return;
        }
        let ret = &mut self.paint.keep.or_insert().retained;
        let hits_base = ret.cur_hits.len();
        ret.cur_hits.extend_from_slice(&self.hit.hits[hit_start..]);
        let hits_len = ret.cur_hits.len() - hits_base;
        let wheel_base = ret.cur_wheel.len();
        ret.cur_wheel.extend_from_slice(&self.hit.wheel_hits[wheel_start..]);
        let wheel_len = ret.cur_wheel.len() - wheel_base;
        let help_base = ret.cur_help.len();
        ret.cur_help.extend(
            self.hit.help_hits[help_start..]
                .iter()
                .map(|&(id, r, seq, link)| (id, r, seq.saturating_sub(hit_start), link)),
        );
        let help_len = ret.cur_help.len() - help_base;
        let overlay_base = ret.cur_overlay.len();
        ret.cur_overlay.extend_from_slice(&self.hit.overlay_hits[overlay_start..]);
        let overlay_len = ret.cur_overlay.len() - overlay_base;
        let unpainted_base = ret.open_unpainted_start.min(ret.cur_unpainted.len());
        let unpainted_len = ret.cur_unpainted.len() - unpainted_base;
        ret.open_unpainted_start = ret.cur_unpainted.len();

        ret.cur_slots.push(RetainedKeepSlot {
            layer_id: cap.spec.id, content_idx, content_key, cull_rect_px: cap.cull_rect_px,
            budget_exceeded: cap.budget_exceeded, hits_base, hits_len, wheel_base, wheel_len,
            help_base, help_len, overlay_base, overlay_len, unpainted_base, unpainted_len,
        });

        let slot_tag = (slot_idx + 1) as u8;
        let hi = self.paint.keep.or_init().hi.min(self.paint.keep.or_init().recs.len());
        let start_node = cap.node_index.saturating_add(1);
        let hit_bases = [
            hit_start as u32, wheel_start as u32, overlay_start as u32,
            help_start as u32, drop_start as u32,
        ];
        if start_node < hi {
            let is0 = inst_start as u32;
            let k = self.paint.keep.or_insert();
            for rec in &mut k.recs[start_node..hi] {
                if rec.capture_slot() != ACTIVE_CAPTURE_SLOT { continue; }
                rec.sub_inst_base(&mut k.rec_extras, is0);
                rec.rebase_retained_hit_ranges(&mut k.rec_extras, hit_bases);
                rec.set_capture_slot(slot_tag);
            }
            Self::rebase_retained_dot_cycles(self.paint.keep.or_insert(), start_node, hi, inst_start, slot_tag);
        }
        let k = self.paint.keep.or_insert();
        if let Some(root_rec) = k.recs.get_mut(cap.node_index) {
            root_rec.clamp_inst_end(&mut k.rec_extras, inst_start as u32);
            root_rec.clamp_retained_hit_ends(&mut k.rec_extras, hit_bases);
            root_rec.set_keep(false);
        }
    }

    /// Marks descendants of a capture that fell back to standard paint as non-keepable so next
    /// frame never copies post-mutated fallback instances or hits.
    fn invalidate_retained_keep_capture(
        &mut self,
        cap: &OpenRetainedCapture,
    ) {
        let ret = &mut self.paint.keep.or_insert().retained;
        if cap.early_fallback.is_none() {
            ret.cur_unpainted.truncate(ret.open_unpainted_start);
        }
        ret.open_unpainted_start = ret.cur_unpainted.len();
        if !self.paint.keep.or_init().recording || self.paint.keep.or_init().in_lifted {
            return;
        }
        let hi = self.paint.keep.or_init().hi.min(self.paint.keep.or_init().recs.len());
        let start_node = cap.node_index.saturating_add(1);
        if start_node < hi {
            for rec in &mut self.paint.keep.or_insert().recs[start_node..hi] {
                if rec.capture_slot() == ACTIVE_CAPTURE_SLOT {
                    rec.set_keep(false);
                    rec.set_capture_slot(BASE_CAPTURE_SLOT);
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedKeepCoreExt {
    fn retained_keep_open_state_impl(&mut self, i: usize, keep: bool) -> (bool, u8);
    fn retained_unmark_owner_slot_impl(&self, owner: usize) -> u8;
    fn retained_keep_slot_matches_impl(&self, was_slot: u8) -> bool;
    fn retained_keep_can_copy_impl(&self, r: PaintRec, span: (usize, usize, usize), geom: (bool, [f32; 4], [f32; 4], [f32; 2])) -> bool;
    fn record_and_rebase_retained_keep(&mut self, cap: &OpenRetainedCapture, content_idx: usize, content_key: LayerContentKey, starts: [usize; 5]);
    fn invalidate_retained_keep_capture(&mut self, cap: &OpenRetainedCapture);
}
