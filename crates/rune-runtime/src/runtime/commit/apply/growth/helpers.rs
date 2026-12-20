//! Pure helper routines for growth-stack reconciliation: vertical margin resolution, order merging,
//! end-riding predicates, and causal pinned-growth delta accounting.
use std::cell::RefCell;

use super::*;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

#[derive(Default)]
pub(super) struct GrowthLocalScratch {
    pub(super) out_of_flow_extra: Vec<NodeId>,
    pub(super) causal_deltas: Vec<(NodeId, f64)>,
}

impl ScratchBuf for GrowthLocalScratch {
    #[inline]
    fn clear(&mut self) {
        self.out_of_flow_extra.clear();
        self.causal_deltas.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.out_of_flow_extra, 128);
        shrink_clear(&mut self.causal_deltas, 128);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.out_of_flow_extra, 16);
        shrink_clear(&mut self.causal_deltas, 16);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.out_of_flow_extra).saturating_add(vec_cap_bytes(&self.causal_deltas))
    }
}

rune_core::tls::thread_local! {
    static GROWTH_LOCAL_SCRATCH: RefCell<ScratchSlot<GrowthLocalScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_growth_local_scratch() { rest_slot(&GROWTH_LOCAL_SCRATCH); }
fn trim_growth_local_scratch() { trim_slot(&GROWTH_LOCAL_SCRATCH); }

#[inline]
pub(super) fn take_growth_local_scratch() -> ScratchGuard<GrowthLocalScratch> {
    take_slot(&GROWTH_LOCAL_SCRATCH, rest_growth_local_scratch, trim_growth_local_scratch)
}

#[inline]
#[doc(hidden)] pub fn resolve_margin_len(raw: rune_layout::prelude::CompactLength, basis: f32) -> (f32, bool) {
    match raw.tag() {
        rune_layout::prelude::CompactLength::LENGTH_TAG => {
            let v = raw.value();
            (if v.is_finite() { v } else { 0.0 }, false)
        }
        rune_layout::prelude::CompactLength::PERCENT_TAG => {
            let v = raw.value() * basis;
            (if v.is_finite() { v } else { 0.0 }, false)
        }
        rune_layout::prelude::CompactLength::AUTO_TAG => (0.0, true),
        _ => (0.0, false),
    }
}

/// Resolves each in-flow row's vertical margins `(top, bottom)` against container `c`'s inner
/// width, reconciles adjacent row separations (`margin: auto`, `space-between`/`around`/`evenly`,
/// block margin collapse), and separates container `pad_top` / `pad_bottom` from outer child
/// margins. Leaves `out` empty when every row resolves to `(0.0, 0.0)` so zero-margin stacks
/// allocate nothing.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_stack_margins(
    c: usize,
    rows: &[usize],
    nodes: &[Node],
    taffy: &LayoutEngine,
    geom: types::NodeGeom<'_>,
    gap: f32,
    prev_pad_top: f32,
    existed: bool,
    out: &mut Vec<(f32, f32)>,
) -> (f32, f32) {
    out.clear();
    let ct = geom.target(nodes, c);
    let ctop = ct[1];
    let c_inset = geom.inset(&nodes[c]);
    if rows.is_empty() {
        let pad_top = if existed { prev_pad_top } else { c_inset[1] };
        let pad_bottom = ct[3] - ctop - pad_top;
        return (pad_top, pad_bottom);
    }
    let margin_basis = (geom.w(&nodes[c]) - c_inset[0] - c_inset[2]).max(0.0);

    let mut any_non_zero = false;
    let mut prev_bottom = 0.0f32;
    let mut prev_target_bottom = 0.0f32;
    for (k, &j) in rows.iter().enumerate() {
        let m = rune_layout::prelude::CoreStyle::margin(taffy.style(nodes[j].taffy));
        let (mt, mt_auto) = resolve_margin_len(m.top.into_raw(), margin_basis);
        let (mb, mb_auto) = resolve_margin_len(m.bottom.into_raw(), margin_basis);
        if mt != 0.0 || mb != 0.0 || mt_auto || mb_auto {
            any_non_zero = true;
            break;
        }
        let jt = geom.target(nodes, j);
        if k > 0 {
            let actual_sep = jt[1] - prev_target_bottom;
            let extra = actual_sep - (prev_bottom + gap + mt);
            if extra.abs() > 1e-4 {
                any_non_zero = true;
                break;
            }
        }
        prev_bottom = mb;
        prev_target_bottom = jt[3];
    }

    if !any_non_zero {
        let pad_top = geom.target(nodes, rows[0])[1] - ctop;
        let pad_bottom = ct[3] - geom.target(nodes, rows[rows.len() - 1])[3];
        return (pad_top, pad_bottom);
    }

    out.reserve(rows.len());
    let mut prev_mb_auto = false;
    for (k, &j) in rows.iter().enumerate() {
        let m = rune_layout::prelude::CoreStyle::margin(taffy.style(nodes[j].taffy));
        let (mut mt, mt_auto) = resolve_margin_len(m.top.into_raw(), margin_basis);
        let (mb, mb_auto) = resolve_margin_len(m.bottom.into_raw(), margin_basis);
        if k > 0 {
            let actual_sep = geom.target(nodes, j)[1] - geom.target(nodes, rows[k - 1])[3];
            let extra = actual_sep - (out[k - 1].1 + gap + mt);
            if extra.abs() > 1e-4 {
                if prev_mb_auto && !mt_auto {
                    out[k - 1].1 += extra;
                } else {
                    mt += extra;
                }
            }
        }
        out.push((mt, mb));
        prev_mb_auto = mb_auto;
    }

    let first_mt = out[0].0;
    let last_mb = out[rows.len() - 1].1;
    let pad_top = (geom.target(nodes, rows[0])[1] - ctop) - first_mt;
    let pad_bottom = (ct[3] - geom.target(nodes, rows[rows.len() - 1])[3]) - last_mb;
    (pad_top, pad_bottom)
}

/// Above this combined row count, `merge_growth_order` tracks emitted ids in `order_seen` to avoid
/// O(R²) `Vec::contains` scans while preserving exact element order and duplicate semantics.
const ORDER_SET_THRESHOLD: usize = 8;

#[inline]
fn order_contains(order: &[NodeId], seen: &Option<&mut HashSet<NodeId>>, id: NodeId) -> bool {
    match seen {
        Some(set) => set.contains(&id),
        None => order.contains(&id),
    }
}

#[inline]
fn push_unique_order(order: &mut Vec<NodeId>, seen: &mut Option<&mut HashSet<NodeId>>, id: NodeId) {
    let novel = match seen {
        Some(set) => set.insert(id),
        None => !order.contains(&id),
    };
    if novel {
        order.push(id);
    }
}

/// Merges `old_order` with `new_ids`, keeping removed rows where `on_removed(old)` returns `true`
/// (preserving the unconditional push of kept leaving rows) and deduplicating all present rows in
/// first-seen order.
#[doc(hidden)] pub fn merge_growth_order(
    old_order: &[NodeId],
    new_ids: &[NodeId],
    new_set: &HashSet<NodeId>,
    order: &mut Vec<NodeId>,
    order_seen: &mut HashSet<NodeId>,
    mut on_removed: impl FnMut(NodeId, Option<NodeId>) -> bool,
) {
    order.clear();
    order.reserve(new_ids.len() + 4);
    let mut seen = if old_order.len() + new_ids.len() > ORDER_SET_THRESHOLD {
        order_seen.clear();
        order_seen.reserve(old_order.len() + new_ids.len());
        Some(order_seen)
    } else {
        None
    };
    let mut ni = 0;
    for &old in old_order {
        if new_set.contains(&old) {
            if !order_contains(order, &seen, old) {
                while ni < new_ids.len() && new_ids[ni] != old {
                    push_unique_order(order, &mut seen, new_ids[ni]);
                    ni += 1;
                }
                push_unique_order(order, &mut seen, old);
                ni += 1;
            }
        } else if on_removed(old, order.last().copied()) {
            if let Some(set) = seen.as_deref_mut() {
                set.insert(old);
            }
            order.push(old);
        }
    }
    for &id in &new_ids[ni.min(new_ids.len())..] {
        push_unique_order(order, &mut seen, id);
    }
    if let Some(set) = seen {
        set.clear();
    }
}

/// Whether a row growing at a pinned end rides up from its bottom (`ride_from_end`): a fold
/// opening from rest or again while lifted. A streaming row, or one still climbing off its
/// stream, follows its fill from the top instead; riding it would fight the pace.
#[doc(hidden)] pub fn rides_from_end(g: &GrowTrack) -> bool {
    !g.streaming && !g.paced() && (g.lift() > 0.0 || (g.glide().is_some() && g.target > 1e-4))
}

/// Applies surviving and newly closing row slot deltas in strict top-to-bottom `order` so
/// upper growth increases `avail` before lower closing rows consume it.
#[doc(hidden)] pub fn apply_causal_pinned_deltas(
    order: &[NodeId],
    deltas: &[(NodeId, f64)],
    pinned_after: &mut HashMap<NodeId, f64>,
    spare: &mut f64,
    avail: &mut f64,
) {
    if deltas.len() == 1 {
        let (id, dh) = deltas[0];
        record_pinned_delta(pinned_after, id, dh, spare, avail);
        return;
    }
    for &id in order {
        let mut sum = 0.0;
        for &(did, dh) in deltas {
            if did == id {
                sum += dh;
            }
        }
        if sum != 0.0 {
            record_pinned_delta(pinned_after, id, sum, spare, avail);
        }
    }
}

/// Records the scroll-absorbed portion of animated row slot delta `dh` against viewport `spare`/`avail`.
#[inline]
fn record_pinned_delta(pinned_after: &mut HashMap<NodeId, f64>, id: NodeId, dh: f64, spare: &mut f64, avail: &mut f64) {
    let absorbed = if dh > 0.0 {
        let a = (dh - *spare).max(0.0);
        (*spare, *avail) = (*spare - (dh - a), *avail + a);
        a
    } else if dh < 0.0 {
        let mag = (-dh).min(*avail);
        (*avail, *spare) = (*avail - mag, *spare + (-dh - mag));
        -mag
    } else {
        0.0
    };
    if absorbed != 0.0 {
        let e = pinned_after.entry(id).or_insert(0.0);
        *e += absorbed;
        if e.abs() < 1e-9 { pinned_after.remove(&id); }
    }
}
