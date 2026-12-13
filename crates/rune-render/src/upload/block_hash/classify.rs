//! Classification of dirty instance spans into rebatch, occlusion and layer-scope flags while
//! recording promotable 1:1 `Kind::Image` instances in the same pass.

use super::super::image_fast::SpanImageScan;
use super::super::{Instance, Kind, RunKind, occlude};
use super::{DiffOutcome, changes_layer_structure, index_in_scopes, same};

#[inline]
const fn all_outcome_flags_set(outcome: &DiffOutcome) -> bool {
    outcome.invalidate_occlusion
        && outcome.layers_touched
        && outcome.rebatch
        && outcome.layer_structure_changed
}

#[inline]
const fn is_layer_boundary(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd))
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
    if all_outcome_flags_set(outcome) {
        return SpanImageScan::Unknown;
    }
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[start..end]
        .iter()
        .zip(&instances[start..end])
        .enumerate()
    {
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        if !outcome.rebatch
            && (h.params[1] != i.params[1]
                || (i.kind() == Some(Kind::Image) && h.params[0] != i.params[0])
                || (i.kind() == Some(Kind::Glyph) && h.params[2] != i.params[2])
                || (matches!(i.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph))
                    && RunKind::of(h) != RunKind::of(i)))
        {
            outcome.rebatch = true;
        }
        if all_outcome_flags_set(outcome) {
            return scan.truncated_at(offset);
        }
        scan.observe(offset, i);
        if can_skip_slot_compare(outcome, scopes, h, i) {
            continue;
        }
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot((start + offset) as u32, h, i, scopes, outcome);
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
    if all_outcome_flags_set(outcome) {
        *compared += span.len() as u64;
        return SpanImageScan::Unknown;
    }
    let params = |i: &Instance| bytemuck::cast::<[f32; 4], u128>(i.params);
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[span.clone()]
        .iter()
        .zip(&instances[span.clone()])
        .enumerate()
    {
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        if !outcome.rebatch
            && (params(h) != params(i)
                || (matches!(i.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph))
                    && RunKind::of(h) != RunKind::of(i)))
        {
            outcome.rebatch = true;
        }
        if all_outcome_flags_set(outcome) {
            return scan.truncated_at(offset);
        }
        scan.observe(offset, i);
        if can_skip_slot_compare(outcome, scopes, h, i) {
            continue;
        }
        *compared += 1;
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot((span.start + offset) as u32, h, i, scopes, outcome);
    }
    scan
}

#[inline]
fn note_changed_slot(
    idx: u32,
    old: &Instance,
    new: &Instance,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
) {
    if !outcome.invalidate_occlusion && !occlude::preserves_occlusion(old, new) {
        outcome.invalidate_occlusion = true;
    }
    if !outcome.layers_touched
        && (is_layer_boundary(old) || is_layer_boundary(new) || index_in_scopes(idx, scopes))
    {
        outcome.layers_touched = true;
    }
}
