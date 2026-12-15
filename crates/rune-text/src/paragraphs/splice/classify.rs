//! Scratch pools, waiting-run probes, and eager/classified splice thresholds for
//! [`TextSystem::try_splice_paragraphs`].

use super::super::*;

const MAX_DIRTY_SCRATCH_CAP: usize = 256;

thread_local! {
    static DIRTY_FOUND_SCRATCH: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
    static DIRTY_PARAGRAPHS_SCRATCH: std::cell::RefCell<Vec<Paragraph>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn take_dirty_found() -> Vec<Found> {
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default())
        .unwrap_or_default()
}

pub(super) fn return_dirty_found(mut v: Vec<Found>) {
    v.clear();
    if v.capacity() > MAX_DIRTY_SCRATCH_CAP {
        return;
    }
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = v;
            }
        })
        .ok();
}

pub(super) fn take_dirty_paragraphs(min_cap: usize) -> Vec<Paragraph> {
    let mut v = DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default())
        .unwrap_or_default();
    v.clear();
    if v.capacity() < min_cap {
        v.reserve(min_cap);
    }
    v
}

pub(super) fn return_dirty_paragraphs(mut v: Vec<Paragraph>) {
    v.clear();
    if v.capacity() > MAX_DIRTY_SCRATCH_CAP {
        return;
    }
    DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = v;
            }
        })
        .ok();
}

pub(in crate::paragraphs) fn clear_dirty_scratch() {
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Vec::new();
            }
        })
        .ok();
    DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Vec::new();
            }
        })
        .ok();
}

const OUTSIDE_NEAR_PROBE: usize = 64;
const OUTSIDE_EXACT_SCAN_MAX: usize = 512;

/// Bounded O(1) check for whether any waiting (`!is_shaped()`) paragraph remains outside
/// `head_len..tail_start`. Returns `Some(true)` immediately when a near or dyadic probe hits a
/// waiting record, `Some(false)` when the outside slice fits within `OUTSIDE_EXACT_SCAN_MAX`
/// with none waiting, or `None` when proving all-shaped would require a linear scan.
pub(super) fn has_waiting_outside(ps: &[Paragraph], head_len: usize, tail_start: usize) -> Option<bool> {
    let head_lo = head_len.saturating_sub(OUTSIDE_NEAR_PROBE);
    if ps[head_lo..head_len].iter().rev().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_hi = (tail_start + OUTSIDE_NEAR_PROBE).min(ps.len());
    if ps[tail_start..tail_hi].iter().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_len = ps.len().saturating_sub(tail_start);
    if head_len + tail_len <= OUTSIDE_EXACT_SCAN_MAX {
        return Some(
            ps[..head_lo].iter().any(|p| !p.is_shaped())
                || ps[tail_hi..].iter().any(|p| !p.is_shaped()),
        );
    }
    if head_lo > 0 {
        let hi = head_lo - 1;
        for idx in [0, hi / 4, hi / 2, hi - hi / 4] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    let rem_tail = ps.len().saturating_sub(tail_hi);
    if rem_tail > 0 {
        let span = rem_tail - 1;
        for idx in [tail_hi + span / 4, tail_hi + span / 2, tail_hi + span - span / 4, ps.len() - 1] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    None
}

/// Maximum number of dirty-region newlines eligible for bounded run-classification probing in
/// [`TextSystem::try_splice_paragraphs`] when `dirty_newlines >= eager_edit_newline_cap(...)`.
pub(in crate::paragraphs) const CLASSIFIED_SPLICE_MAX_NEWLINES: usize = 64;

/// Maximum dirty-region byte length eligible for bounded run-classification probing in
/// [`TextSystem::try_splice_paragraphs`].
pub(in crate::paragraphs) const CLASSIFIED_SPLICE_MAX_BYTES: usize = 16 * 1024;

/// Maximum number of dirty-region newlines that [`TextSystem::try_splice_paragraphs`] may shape
/// eagerly before checking whether any pasted lines qualify for lazy deferral.
///
/// For editable, non-`by_line` fields at a definite positive width (`max_width > 0.0`) outside
/// narrow min-content mode, `key_paragraphs` shapes up to `EAGER_START + EAGER_END` (28) lines
/// (`0..=27` newlines) eagerly with zero deferred runs, so falling back at `LAZY_MIN` (8) only
/// rebuilds the paragraph list without deferring any lines.
pub(in crate::paragraphs) fn eager_edit_newline_cap(
    spec: &TextInput<'_>,
    input: bool,
    max_width: Option<f32>,
    ascii: Option<&AsciiLine>,
) -> usize {
    if input
        && !spec.by_line
        && max_width.is_some_and(|w| w > 0.0)
        && (spec.wrap_anywhere || ascii.is_none_or(|a| !a.narrow(max_width)))
    {
        EAGER_START + EAGER_END
    } else {
        LAZY_MIN
    }
}

/// Whether a dirty edit at or above [`eager_edit_newline_cap`] may run a bounded
/// `key_paragraphs(..., probe_runs)` classification pass to stay on the O(dirty) splice path when
/// zero pasted lines qualify for lazy deferral.
#[inline]
pub(super) fn can_classify_eager_splice(
    spec: &TextInput<'_>,
    max_width: Option<f32>,
    dirty_newlines: usize,
    dirty_bytes: usize,
) -> bool {
    !spec.by_line
        && max_width.is_some_and(|w| w.is_finite() && w > 0.0)
        && dirty_newlines <= CLASSIFIED_SPLICE_MAX_NEWLINES
        && dirty_bytes <= CLASSIFIED_SPLICE_MAX_BYTES
}
