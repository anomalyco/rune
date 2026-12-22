//! Incremental dirty-span marker detection, scope reconciliation, and `Uploads::flat_layers`
//! synchronization for [`super`].

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::instance::Instance;
use crate::upload::image_fast::SpanImageScan;
use crate::upload::{DiffOutcome, Uploads};

use super::{FlatDirtyEffect, flatten_layers_into, has_layer_marker, is_layer_marker};

const INLINE_PREV_SCOPES: usize = 16;

/// Returns `true` when any in-bounds slot index in `patched` holds a `Kind::Layer` or
/// `Kind::LayerEnd` marker.
#[inline]
pub(in crate::upload) fn patched_has_layer_marker(
    instances: &[Instance],
    patched: &[u32],
) -> bool {
    patched
        .iter()
        .any(|&slot| instances.get(slot as usize).is_some_and(is_layer_marker))
}

/// Returns `true` when any dirty span's in-bounds slice of `instances` holds a `Kind::Layer` or
/// `Kind::LayerEnd` marker.
#[inline]
fn dirty_spans_have_layer_marker(
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
) -> bool {
    let len = instances.len();
    dirty_spans.iter().any(|(span, _)| {
        let start = span.start.min(len);
        let end = span.end.min(len);
        start < end && instances[start..end].iter().any(is_layer_marker)
    })
}

/// Decides whether `write_instances` must activate layer flattening after diffing `instances`
/// against the prior baseline.
///
/// When `can_flatten` is `true`, `was_flat` is `false`, `shadow_marker_free` proves the prior
/// same-length `Baseline::Shadow` held no `Kind::Layer`/`Kind::LayerEnd` markers, and any admitted
/// prefix proof did not skip layered spans (`!proof_may_have_layers`), scans only `dirty_spans`
/// (`O(dirty)`). Otherwise fails closed to a full `instances` scan.
#[inline]
pub(in crate::upload) fn resolve_flatten_active(
    can_flatten: bool,
    was_flat: bool,
    shadow_marker_free: bool,
    proof_may_have_layers: bool,
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
) -> bool {
    if !can_flatten {
        return false;
    }
    if !was_flat && shadow_marker_free && !proof_may_have_layers {
        return dirty_spans_have_layer_marker(instances, dirty_spans);
    }
    has_layer_marker(instances)
}

// Built locally (instead of `damaged::hazards::ScopeMaxEnd`) for `!partial-damage` builds.
#[inline]
fn build_scope_max_end(
    dirty_len: usize,
    scopes: &[(u32, u32)],
) -> Option<rune_core::SmallVec<u32, 64>> {
    (dirty_len > 1 && scopes.len() > 8 && scopes.is_sorted_by_key(|&(b, _)| b)).then(|| {
        let (mut out, mut run) = (rune_core::SmallVec::with_capacity(scopes.len()), 0u32);
        for &(_, e) in scopes {
            run = run.max(e);
            out.push(run);
        }
        out
    })
}

#[inline]
fn span_overlaps_scopes(
    span: &Range<usize>,
    scopes: &[(u32, u32)],
    max_end: Option<&[u32]>,
    len: usize,
) -> bool {
    if span.start >= len || span.end == 0 {
        return false;
    }
    match max_end {
        Some(me) => {
            let p = scopes.partition_point(|&(b, _)| (b as usize) < span.end);
            p > 0 && (me[p - 1] as usize) >= span.start
        }
        None => scopes
            .iter()
            .any(|&(b, e)| (b as usize) < span.end && (e as usize) >= span.start),
    }
}

/// Returns `true` when `uploads.flat_layers` can be updated in place by copying only `dirty_spans`
/// from `instances` instead of rerunning [`flatten_layers_into`].
///
/// Every `Kind::Layer` and matched `Kind::LayerEnd` in the prior frame resides inside an inclusive
/// `(begin, end)` pair in `scopes`. Disjointness from all scopes therefore proves every prior
/// scope's bytes are unchanged, and rejecting dirty spans whose new `instances` contain a layer
/// marker guarantees no scope is opened or closed (a stray `Kind::LayerEnd` replaced by a
/// non-marker outside all scopes neither opens nor closes a scope, so overwriting its inert rect
/// matches a full flatten, while removing the final stray marker clears `flatten_active` first).
fn can_patch_flat_layers_in_place(
    instances: &[Instance],
    flat_layers_len: usize,
    scopes: &[(u32, u32)],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
) -> bool {
    let len = instances.len();
    if flat_layers_len != len {
        return false;
    }
    let max_end = build_scope_max_end(dirty_spans.len(), scopes);
    for (span, _) in dirty_spans {
        if span.start > span.end || span.end > len {
            return false;
        }
        if span_overlaps_scopes(span, scopes, max_end.as_deref(), len) {
            return false;
        }
        if instances[span.clone()].iter().any(is_layer_marker) {
            return false;
        }
    }
    true
}

/// Reconciles raw-instance `dirty_spans` against flattening transitions and active `scopes`,
/// keeping `dirty_spans` sorted and disjoint before compact-aware flushing.
pub(super) fn reconcile_dirty_spans(
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    scopes: &[(u32, u32)],
    prev_scopes: &[(u32, u32)],
    was_flat: bool,
    flatten_active: bool,
    len: usize,
) -> FlatDirtyEffect {
    if flatten_active != was_flat || scopes != prev_scopes {
        dirty_spans.clear();
        if len > 0 {
            dirty_spans.push((0..len, SpanImageScan::Unknown));
        }
        return FlatDirtyEffect::Full;
    }
    if !flatten_active || dirty_spans.is_empty() || scopes.is_empty() || len == 0 {
        return FlatDirtyEffect::None;
    }
    // Invalidate raw `SpanImageScan` metadata on spans touching any flattened scope because
    // inherited `spatial_id` updates `params[1]` and can invalidate `KIND_IMAGE` tag scans.
    let mut touched_scope = false;
    let max_end = build_scope_max_end(dirty_spans.len(), scopes);
    for (span, scan) in dirty_spans.iter_mut() {
        if span_overlaps_scopes(span, scopes, max_end.as_deref(), len) {
            touched_scope = true;
            *scan = SpanImageScan::Unknown;
        }
    }
    let orig_len = dirty_spans.len();
    let spans_sorted = orig_len > 8
        && scopes.len() > 1
        && dirty_spans
            .windows(2)
            .all(|w| w[0].0.start <= w[1].0.start && w[0].0.end <= w[1].0.end);
    let mut earliest_header: Option<usize> = None;
    for &(b, e) in scopes {
        let begin = b as usize;
        if begin >= len {
            continue;
        }
        let orig = &dirty_spans[..orig_len];
        let hit = if spans_sorted {
            let p = orig.partition_point(|(r, _)| r.end <= begin);
            p < orig.len() && orig[p].0.start <= begin
        } else {
            orig.iter().any(|(r, _)| r.start <= begin && begin < r.end)
        };
        if hit {
            let end = (e as usize).saturating_add(1).min(len);
            if end > begin {
                dirty_spans.push((begin..end, SpanImageScan::Unknown));
                earliest_header = Some(earliest_header.map_or(begin, |prev| prev.min(begin)));
            }
        }
    }
    let Some(earliest) = earliest_header else {
        return if touched_scope {
            FlatDirtyEffect::InteriorTouched
        } else {
            FlatDirtyEffect::None
        };
    };
    dirty_spans.sort_unstable_by_key(|(r, _)| (r.start, r.end));
    let mut write = 0usize;
    for read in 0..dirty_spans.len() {
        let (span, scan) = dirty_spans[read].clone();
        if span.is_empty() {
            continue;
        }
        if write > 0 && span.start <= dirty_spans[write - 1].0.end {
            if span.end > dirty_spans[write - 1].0.end {
                dirty_spans[write - 1].0.end = span.end;
            }
            dirty_spans[write - 1].1 = SpanImageScan::Unknown;
        } else {
            dirty_spans[write] = (span, scan);
            write += 1;
        }
    }
    dirty_spans.truncate(write);
    FlatDirtyEffect::Expanded(earliest)
}

/// Updates `uploads`'s flattened instance cache and reconciles `dirty_spans`, compact-sync flags,
/// `diff`, and `shadow_prev_len` for `write_instances`.
///
/// When `can_patch_shadow` is `true`, `dirty_spans` must cover every index where the prior
/// same-length `Baseline::Shadow` differed from `instances`. On steady flattened frames whose
/// `frame_fade_stops` are unchanged and whose dirty spans stay clear of all scopes and layer
/// markers, `uploads.flat_layers` is patched in place in `O(dirty)` without rebuilding or moving
/// `uploads.flat_layer_scopes`.
#[allow(clippy::too_many_arguments)]
pub(in crate::upload) fn sync_flattened_uploads_incremental(
    uploads: &mut Uploads,
    instances: &[Instance],
    frame_fade_stops: [f32; 2],
    was_flat: bool,
    flatten_active: bool,
    can_patch_shadow: bool,
    has_prev_compact: bool,
    compact_synced: bool,
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    needs_compact_sync: &mut bool,
    compact_first_dirty: &mut usize,
    diff: &mut DiffOutcome,
    shadow_prev_len: &mut Option<usize>,
) {
    if !flatten_active && !was_flat && uploads.flat_layer_scopes.is_empty() {
        uploads.flat_layers.clear();
        uploads.flat_layers_active = false;
        return;
    }
    let fade_stops_changed = was_flat
        && flatten_active
        && uploads
            .srgb
            .is_none_or(|(_, _, prev)| prev != frame_fade_stops.map(f32::to_bits));
    if was_flat
        && flatten_active
        && !fade_stops_changed
        && can_patch_shadow
        && can_patch_flat_layers_in_place(
            instances,
            uploads.flat_layers.len(),
            &uploads.flat_layer_scopes,
            dirty_spans,
        )
    {
        for (span, _) in dirty_spans.iter() {
            uploads.flat_layers[span.clone()].copy_from_slice(&instances[span.clone()]);
        }
        uploads.flat_layers_active = true;
        return;
    }
    let mut prev_scopes: rune_core::SmallVec<(u32, u32), INLINE_PREV_SCOPES> =
        rune_core::SmallVec::new();
    prev_scopes.extend_from_slice(&uploads.flat_layer_scopes);
    if flatten_active {
        flatten_layers_into(
            instances,
            frame_fade_stops,
            &mut uploads.flat_layers,
            &mut uploads.flat_layer_scopes,
        );
    } else {
        uploads.flat_layers.clear();
        uploads.flat_layer_scopes.clear();
    }
    uploads.flat_layers_active = flatten_active;
    match reconcile_dirty_spans(
        dirty_spans,
        &uploads.flat_layer_scopes,
        &prev_scopes,
        was_flat && !fade_stops_changed,
        flatten_active,
        instances.len(),
    ) {
        FlatDirtyEffect::None => {}
        FlatDirtyEffect::Full => {
            *needs_compact_sync = !instances.is_empty() || has_prev_compact || !compact_synced;
            *compact_first_dirty = 0;
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = None;
            diff.uploaded_spans = u64::from(!instances.is_empty());
            diff.uploaded_instances = instances.len() as u64;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::InteriorTouched => {
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::Expanded(earliest) => {
            *needs_compact_sync = true;
            *compact_first_dirty = (*compact_first_dirty).min(earliest);
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = diff.first_changed.map(|fc| fc.min(earliest));
            diff.uploaded_spans = dirty_spans.len() as u64;
            diff.uploaded_instances = dirty_spans.iter().map(|(r, _)| r.len() as u64).sum();
            *shadow_prev_len = None;
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_flattened_uploads(
    uploads: &mut Uploads,
    instances: &[Instance],
    frame_fade_stops: [f32; 2],
    was_flat: bool,
    flatten_active: bool,
    has_prev_compact: bool,
    compact_synced: bool,
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    needs_compact_sync: &mut bool,
    compact_first_dirty: &mut usize,
    diff: &mut DiffOutcome,
    shadow_prev_len: &mut Option<usize>,
) {
    sync_flattened_uploads_incremental(
        uploads,
        instances,
        frame_fade_stops,
        was_flat,
        flatten_active,
        false,
        has_prev_compact,
        compact_synced,
        dirty_spans,
        needs_compact_sync,
        compact_first_dirty,
        diff,
        shadow_prev_len,
    );
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod sync_tests;
