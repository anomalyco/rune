//! Multi-span same-offset shadow diffing (`diff_with_shadow_clean_spans`) and shared dirty-span
//! helpers for `write_instances`.

#![forbid(unsafe_code)]

use std::ops::Range;

use bytemuck::Zeroable;

use crate::Instance;

use super::block_hash::{self, BLOCK, ConsumerFirstDirty, DiffOutcome, same};
use super::image_fast::SpanImageScan;
use super::occlude;
use super::prefix::UploadCleanSpans;

#[inline]
pub(super) fn push_dirty_bytes(
    dirty: &mut Vec<(Range<usize>, SpanImageScan)>,
    offset: u64,
    bytes_len: usize,
) {
    push_dirty_bytes_with_stride(dirty, offset, bytes_len, std::mem::size_of::<Instance>());
}

#[inline]
pub(super) fn push_dirty_bytes_with_stride(
    dirty: &mut Vec<(Range<usize>, SpanImageScan)>,
    offset: u64,
    bytes_len: usize,
    stride: usize,
) {
    if stride == 0 {
        return;
    }
    let start_u64 = offset / (stride as u64);
    let Ok(start) = usize::try_from(start_u64) else {
        return;
    };
    let count = bytes_len / stride;
    let Some(end) = start.checked_add(count) else {
        return;
    };
    if start >= end {
        return;
    }
    if let Some((last_span, last_scan)) = dirty.last_mut()
        && last_span.end == start
    {
        last_span.end = end;
        *last_scan = SpanImageScan::Unknown;
    } else {
        dirty.push((start..end, SpanImageScan::Unknown));
    }
}

#[inline]
pub(super) fn slot_in_ranges(ranges: &[Range<u32>], slot: u32) -> bool {
    ranges
        .binary_search_by(|r| {
            if r.end <= slot {
                std::cmp::Ordering::Less
            } else if r.start > slot {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Diffs `instances` against `held` while skipping every verified same-offset span in
/// `clean_spans` (`[0..s0.start)`, `[s0.end..s1.start)`, ..., `[sLast.end..new_len)`), maintaining
/// exact byte-for-byte parity with full `diff_with_shadow`.
#[allow(clippy::too_many_arguments)]
pub(super) fn diff_with_shadow_clean_spans(
    held: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    clean_spans: UploadCleanSpans,
    wide_skipped: &[Range<u32>],
    tracked: &mut ConsumerFirstDirty,
    mut flush_span: impl FnMut(Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    diff_shadow_clean_spans_dyn(
        held,
        instances,
        occ_valid,
        occ_empty_valid,
        layer_scopes,
        clean_spans,
        wide_skipped,
        Some(tracked),
        &mut flush_span,
    )
}

/// Pure multi-span shadow-diff entry point for deterministic CPU equivalence testing against
/// `block_hash::diff_shadow_with`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn diff_shadow_with_clean_spans(
    held: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    clean_spans: UploadCleanSpans,
    mut emit_span: impl FnMut(usize, &[Instance]),
) -> (DiffOutcome, u64) {
    diff_shadow_clean_spans_dyn(
        held,
        instances,
        occ_valid,
        false,
        layer_scopes,
        clean_spans,
        &[],
        None,
        &mut |span, _| emit_span(span.start, &instances[span]),
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_subblock(
    held: &mut [Instance],
    instances: &[Instance],
    sub_start: usize,
    end: usize,
    wide_skipped: &[Range<u32>],
    scopes: &[(u32, u32)],
    open: &mut Option<Range<usize>>,
    outcome: &mut DiffOutcome,
    keep_empty_occ: &mut bool,
    compared: &mut u64,
    tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(Range<usize>, SpanImageScan),
) {
    if sub_start >= end {
        return;
    }
    *compared += 1;
    let first = if !same(
        &instances[sub_start..=sub_start],
        &held[sub_start..=sub_start],
    ) {
        sub_start
    } else if sub_start + 1 >= end {
        return;
    } else {
        *compared += (end - (sub_start + 1)) as u64;
        if same(&instances[sub_start + 1..end], &held[sub_start + 1..end]) {
            return;
        }
        (sub_start + 1..end)
            .find(|&i| {
                *compared += 1;
                !same(&instances[i..=i], &held[i..=i])
            })
            .unwrap_or(sub_start + 1)
    };
    let last = (first + 1..end)
        .rfind(|&i| {
            *compared += 1;
            !same(&instances[i..=i], &held[i..=i])
        })
        .map_or(first + 1, |i| i + 1);
    if outcome.first_changed.is_none() {
        outcome.first_changed = Some(first);
    }
    join_shadow_span(
        held,
        instances,
        open,
        first..last,
        wide_skipped,
        scopes,
        outcome,
        keep_empty_occ,
        compared,
        tracked,
        flush_span,
    );
}

#[allow(clippy::too_many_arguments)]
fn scan_gap(
    held: &mut [Instance],
    instances: &[Instance],
    gap_start: usize,
    gap_end: usize,
    wide_skipped: &[Range<u32>],
    scopes: &[(u32, u32)],
    open: &mut Option<Range<usize>>,
    outcome: &mut DiffOutcome,
    keep_empty_occ: &mut bool,
    compared: &mut u64,
    mut tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(Range<usize>, SpanImageScan),
) {
    if gap_start >= gap_end {
        return;
    }
    let aligned_block = (gap_start / BLOCK) * BLOCK;
    let first_full_block = if gap_start > aligned_block {
        let block_end = (aligned_block + BLOCK).min(gap_end);
        scan_subblock(
            held,
            instances,
            gap_start,
            block_end,
            wide_skipped,
            scopes,
            open,
            outcome,
            keep_empty_occ,
            compared,
            tracked.as_deref_mut(),
            flush_span,
        );
        aligned_block + BLOCK
    } else {
        aligned_block
    };
    for start in (first_full_block..gap_end).step_by(BLOCK) {
        scan_subblock(
            held,
            instances,
            start,
            (start + BLOCK).min(gap_end),
            wide_skipped,
            scopes,
            open,
            outcome,
            keep_empty_occ,
            compared,
            tracked.as_deref_mut(),
            flush_span,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_shadow_clean_spans_dyn(
    held: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    clean_spans: UploadCleanSpans,
    wide_skipped: &[Range<u32>],
    mut tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    let prev_len = held.len();
    let shared = instances.len().min(prev_len);
    let same_len = instances.len() == prev_len;
    let mut outcome = DiffOutcome {
        rebatch: !same_len,
        layer_structure_changed: !same_len || layer_scopes.is_none(),
        invalidate_occlusion: !same_len || !occ_valid,
        layers_touched: !same_len || layer_scopes.is_none(),
        uploaded_spans: 0,
        uploaded_instances: 0,
        first_changed: None,
    };
    let scopes = layer_scopes.unwrap_or(&[]);
    let mut keep_empty_occ = occ_empty_valid;
    let mut open: Option<Range<usize>> = None;
    let mut compared = 0u64;

    let mut cursor = 0usize;
    for &span in clean_spans.as_slice() {
        let s = (span.start as usize).min(shared);
        let e = (span.end as usize).min(shared);
        if s > cursor {
            scan_gap(
                held,
                instances,
                cursor,
                s,
                wide_skipped,
                scopes,
                &mut open,
                &mut outcome,
                &mut keep_empty_occ,
                &mut compared,
                tracked.as_deref_mut(),
                flush_span,
            );
        }
        cursor = cursor.max(e);
    }
    if cursor < shared {
        scan_gap(
            held,
            instances,
            cursor,
            shared,
            wide_skipped,
            scopes,
            &mut open,
            &mut outcome,
            &mut keep_empty_occ,
            &mut compared,
            tracked.as_deref_mut(),
            flush_span,
        );
    }
    if !same_len {
        if outcome.first_changed.is_none() {
            outcome.first_changed = Some(shared);
        }
        if keep_empty_occ
            && shared < prev_len
            && held[shared..prev_len]
                .iter()
                .any(occlude::tail_breaks_empty_occlusion)
        {
            keep_empty_occ = false;
        }
    }
    held.resize(instances.len(), Instance::zeroed());
    if instances.len() > shared {
        join_shadow_span(
            held,
            instances,
            &mut open,
            shared..instances.len(),
            wide_skipped,
            scopes,
            &mut outcome,
            &mut keep_empty_occ,
            &mut compared,
            tracked.as_deref_mut(),
            flush_span,
        );
    }
    if let Some(span) = open {
        write_shadow_span(
            held,
            instances,
            span,
            scopes,
            &mut outcome,
            &mut keep_empty_occ,
            &mut compared,
            tracked.as_deref_mut(),
            flush_span,
        );
    }
    // Empty-occlusion rescue only runs when `invalidate_occlusion` was actually triggered (never
    // on occlusion-preserving opacity/color edits such as `DotCycle` ticks) and none of the dirty
    // spans or removed tail already disqualified it. Every overwritten/removed `held` slot was
    // checked above before mutation; because unchanged clean spans have `held == instances`
    // bit-for-bit, a single pass over `instances[fc..]` suffices (and is required for soundness:
    // an unchanged large opaque rect or layer after `fc` could now occlude a moved/resized element
    // at `fc`).
    if keep_empty_occ && outcome.invalidate_occlusion {
        let can_keep = outcome.first_changed.is_none_or(|fc| {
            !instances[fc..]
                .iter()
                .any(occlude::tail_breaks_empty_occlusion)
        });
        if can_keep {
            outcome.invalidate_occlusion = false;
        }
    }
    (outcome, compared)
}

#[allow(clippy::too_many_arguments)]
fn join_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    open: &mut Option<Range<usize>>,
    span: Range<usize>,
    wide_skipped: &[Range<u32>],
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    keep_empty_occ: &mut bool,
    compared: &mut u64,
    tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(Range<usize>, SpanImageScan),
) {
    // Match `block_hash::join_shadow_span` (`MAX_COALESCE_GAP` = 8 instances and no bridging
    // across unchanged `wide_skipped` compact-glyph runs) so neighboring dirty edits stay split
    // instead of re-copying wide gaps or triggering spurious compact-glyph repacks.
    match open {
        Some(o) if block_hash::should_coalesce_shadow_span(o, &span, wide_skipped) => {
            o.end = o.end.max(span.end);
        }
        _ => {
            if let Some(o) = open.replace(span) {
                write_shadow_span(
                    held,
                    instances,
                    o,
                    scopes,
                    outcome,
                    keep_empty_occ,
                    compared,
                    tracked,
                    flush_span,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    span: Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    keep_empty_occ: &mut bool,
    compared: &mut u64,
    tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(Range<usize>, SpanImageScan),
) {
    if *keep_empty_occ
        && (held[span.clone()]
            .iter()
            .any(occlude::tail_breaks_empty_occlusion)
            || instances[span.clone()]
                .iter()
                .any(occlude::tail_breaks_empty_occlusion))
    {
        *keep_empty_occ = false;
    }
    let scan = block_hash::classify_shadow_span_tracked(
        held,
        instances,
        span.clone(),
        scopes,
        outcome,
        compared,
        tracked,
    );
    held[span.clone()].copy_from_slice(&instances[span.clone()]);
    outcome.uploaded_spans += 1;
    outcome.uploaded_instances += span.len() as u64;
    flush_span(span, scan);
}
