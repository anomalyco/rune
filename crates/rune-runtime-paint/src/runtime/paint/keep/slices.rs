//! Borrowed previous-frame base-stream output slices and copy helper for kept `PaintRec`s.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_motion::NodeId;
use rune_paint::Instance;

use crate::runtime::RuntimeCore;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::state::PaintState;

use super::{PaintKeep, PaintRec};

/// Borrowed previous-frame output slices for a kept `PaintRec` from `PaintKeep`'s base-stream
/// buffers.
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

/// Resolves the previous-frame base-stream output slices for `was` from `PaintKeep`.
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[doc(hidden)] pub fn prev_paint_slices<'a>(paint: &'a PaintState, was: PaintRec) -> PrevPaintSlices<'a> {
    prev_paint_slices_in(paint.keep.or_init(), was)
}

#[inline(always)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn prev_paint_slices_in<'a>(k: &'a PaintKeep, was: PaintRec) -> PrevPaintSlices<'a> {
    debug_assert_eq!(was.capture_slot(), 0);
    let ex = &k.prev_rec_extras;
    let was_inst = was.inst(ex);
    PrevPaintSlices {
        instances: &k.instances[range_of(was_inst)],
        marks: k.marks.get(range_of(was_inst)),
        hits: &k.hits[range_of(was.hits(ex))],
        wheel: &k.wheel[range_of(was.wheel(ex))],
        overlay: &k.overlay[range_of(was.overlay(ex))],
        help: &k.help[range_of(was.help(ex))],
        drop: &k.drop[range_of(was.drop_hits(ex))],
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
        let prev = prev_paint_slices_in(k, r);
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
        let prev_range = range_of(r.hits(&k.prev_rec_extras));
        rt.hit.copy_kept_packed_hits(prev_range, k.hits.len(), hit_base, rt.tree.nodes_gen(), rt.commit.commit_gen(), shift_pt);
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
}
