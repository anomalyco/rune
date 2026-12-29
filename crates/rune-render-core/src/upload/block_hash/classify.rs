//! Classification of dirty instance spans into rebatch, occlusion and layer-scope flags while
//! recording promotable 1:1 `Kind::Image` instances in the same pass.

use crate::draw::compact_glyph::alters_compact_plan;

use super::super::image_fast::SpanImageScan;
use super::super::{Instance, Kind, RunKind, occlude};
use super::{ConsumerFirstDirty, DiffOutcome, changes_layer_structure, index_in_scopes, same};

#[inline]
const fn all_outcome_flags_set(outcome: &DiffOutcome) -> bool {
    outcome.invalidate_occlusion
        && outcome.layers_touched
        && outcome.rebatch
        && outcome.layer_structure_changed
}

#[inline]
fn done_for(outcome: &DiffOutcome, tracked: Option<&ConsumerFirstDirty>, idx: usize) -> bool {
    all_outcome_flags_set(outcome) && tracked.is_none_or(|t| !t.needs_any(idx))
}

#[inline]
const fn is_layer_boundary(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd))
}

#[inline]
const fn is_effect_record(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Effect | Kind::BackdropBlur))
}

#[inline]
fn batch_key_changed(old: &Instance, new: &Instance) -> bool {
    bytemuck::cast::<[f32; 4], u128>(old.params) != bytemuck::cast::<[f32; 4], u128>(new.params)
        || (matches!(new.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph | Kind::Gradient))
            && RunKind::of(old) != RunKind::of(new))
}

#[inline]
fn patched_batch_key_changed(old: &Instance, new: &Instance) -> bool {
    // `Kind::Glyph` stores rotation angle in `params[0]`, which only alters batching when
    // `RunKind::of` changes (e.g. an unscaled LCD atlas glyph entering or leaving 0 rad).
    if old.params[1].to_bits() == new.params[1].to_bits() && new.kind() == Some(Kind::Glyph) {
        old.params[2].to_bits() != new.params[2].to_bits()
            || old.params[3].to_bits() != new.params[3].to_bits()
            || RunKind::of(old) != RunKind::of(new)
    } else {
        batch_key_changed(old, new)
    }
}

#[inline]
const fn can_skip_slot_compare(
    outcome: &DiffOutcome,
    scopes: &[(u32, u32)],
    old: &Instance,
    new: &Instance,
) -> bool {
    outcome.invalidate_occlusion
        && (outcome.layers_touched
            || (scopes.is_empty() && !is_layer_boundary(old) && !is_layer_boundary(new)))
}

#[inline]
fn tracked_needs_slot(tracked: Option<&ConsumerFirstDirty>, idx: usize, new: &Instance) -> bool {
    tracked.is_some_and(|t| {
        t.needs_occ(idx) || t.needs_compact(idx) || (t.needs_batch(idx) && is_effect_record(new))
    })
}

/// Walks a dirty patched span `start..end` to update `outcome` flags while simultaneously
/// classifying promotable 1:1 `Kind::Image` instances. Preserves the early exit once all four
/// flags are set, returning [`SpanImageScan::Unknown`] or [`SpanImageScan::Prefix`].
pub fn classify_patched_span(
    held: &[Instance],
    instances: &[Instance],
    start: usize,
    end: usize,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
) -> SpanImageScan {
    classify_patched_span_tracked(held, instances, start, end, scopes, outcome, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn classify_patched_span_tracked(
    held: &[Instance],
    instances: &[Instance],
    start: usize,
    end: usize,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    mut tracked: Option<&mut ConsumerFirstDirty>,
) -> SpanImageScan {
    if done_for(outcome, tracked.as_deref(), start) {
        return SpanImageScan::Unknown;
    }
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[start..end]
        .iter()
        .zip(&instances[start..end])
        .enumerate()
    {
        let idx = start + offset;
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        let need_batch = !outcome.rebatch || tracked.as_deref().is_some_and(|t| t.needs_batch(idx));
        if need_batch && patched_batch_key_changed(h, i) {
            outcome.rebatch = true;
            if let Some(t) = tracked.as_deref_mut() {
                t.note_batch(idx);
            }
        }
        if done_for(outcome, tracked.as_deref(), idx) {
            return scan.truncated_at(offset);
        }
        scan.observe(offset, i);
        if !tracked_needs_slot(tracked.as_deref(), idx, i)
            && can_skip_slot_compare(outcome, scopes, h, i)
        {
            continue;
        }
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot(idx, h, i, scopes, outcome, tracked.as_deref_mut());
    }
    scan
}

/// Walks a dirty shadow span to update `outcome` flags while simultaneously classifying promotable
/// 1:1 `Kind::Image` instances. Preserves the early exit once all four flags are set, returning
/// [`SpanImageScan::Unknown`] or [`SpanImageScan::Prefix`].
pub fn classify_shadow_span(
    held: &[Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
) -> SpanImageScan {
    let mut ignored = 0u64;
    classify_shadow_span_counted(held, instances, span, scopes, outcome, &mut ignored)
}

pub(in crate::upload) fn classify_shadow_span_counted(
    held: &[Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
) -> SpanImageScan {
    classify_shadow_span_tracked(held, instances, span, scopes, outcome, compared, None)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::upload) fn classify_shadow_span_tracked(
    held: &[Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
    mut tracked: Option<&mut ConsumerFirstDirty>,
) -> SpanImageScan {
    if done_for(outcome, tracked.as_deref(), span.start) {
        return SpanImageScan::Unknown;
    }
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[span.clone()]
        .iter()
        .zip(&instances[span.clone()])
        .enumerate()
    {
        let idx = span.start + offset;
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        let need_batch = !outcome.rebatch || tracked.as_deref().is_some_and(|t| t.needs_batch(idx));
        if need_batch && batch_key_changed(h, i) {
            outcome.rebatch = true;
            if let Some(t) = tracked.as_deref_mut() {
                t.note_batch(idx);
            }
        }
        if done_for(outcome, tracked.as_deref(), idx) {
            return scan.truncated_at(offset);
        }
        scan.observe(offset, i);
        if !tracked_needs_slot(tracked.as_deref(), idx, i)
            && can_skip_slot_compare(outcome, scopes, h, i)
        {
            continue;
        }
        *compared += 1;
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot(idx, h, i, scopes, outcome, tracked.as_deref_mut());
    }
    scan
}

#[inline]
fn note_changed_slot(
    idx: usize,
    old: &Instance,
    new: &Instance,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    mut tracked: Option<&mut ConsumerFirstDirty>,
) {
    let need_occ = !outcome.invalidate_occlusion
        || tracked.as_deref().is_some_and(|t| t.needs_occ(idx));
    if need_occ && !occlude::preserves_occlusion(old, new) {
        outcome.invalidate_occlusion = true;
        if let Some(t) = tracked.as_deref_mut() {
            t.note_occ(idx);
        }
    }
    if !outcome.layers_touched
        && (is_layer_boundary(old)
            || is_layer_boundary(new)
            || index_in_scopes(idx as u32, scopes))
    {
        outcome.layers_touched = true;
    }
    if let Some(t) = tracked {
        if t.needs_batch(idx) && is_effect_record(new) {
            t.note_batch(idx);
        }
        if t.needs_compact(idx) && alters_compact_plan(old, new) {
            t.note_compact(idx);
        }
    }
}