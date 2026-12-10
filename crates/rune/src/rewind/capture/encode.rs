//! Fast `O(max_bytes)` byte-budget trimming and single-buffer `.runecap` v1 encoder.
//!
//! Uses [`super::json::ByteCounter`] early-abort counting and indexed timeline-frame folding so
//! over-budget captures never serialize an entire multi-megabyte rewind ring, and drops heavy
//! sections before compact `perf_observations` and `frame_intervals` telemetry.

use crate::runtime::HashMap;

use super::json::{
    BufSink, ByteCounter, SkipMask, decimal_digits_u64, measure_fixed_point_unbounded,
    measure_item, measure_total_capped, try_measure_fixed_point, write_frame_interval,
    write_observed_event, write_perf_observation, write_runecap_json, write_semantic_delta,
    write_semantic_node, write_timeline_element, write_timeline_frame,
};
use super::{
    CaptureError, HEADER_FLAG_PRIVACY_STRICT, HEADER_FLAG_TRUNCATED, MAX_CAPTURE_ELEMENTS,
    MAX_CAPTURE_FRAMES, MAX_DECODE_BYTES, MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS,
    MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MAX_UNSUPPORTED_FEATURES,
    MIN_CAPTURE_MAX_BYTES, RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, Runecap,
    TimelineElement, TruncationReason, TruncationReport,
};

/// Upper bound on how many bytes the fixed JSON envelope can shrink when dropping items
/// (`retained*` digit reductions + `retainedWindowSecs` shortening + `false` -> `true`).
const ENVELOPE_SHRINK_SLACK: usize = 64;

/// Maximum dense lookup table length for `ElemIndex` (512 KiB peak scratch).
const MAX_DENSE_ELEM_ID: usize = 131_072;

#[derive(Clone, Copy)]
enum TrimSide {
    /// Drain oldest items from the front (`..drop_n`), preserving the newest suffix.
    Oldest,
    /// Truncate trailing items from the back (`..keep`), preserving the leading prefix.
    Trailing,
}

fn push_reason(reasons: &mut Vec<TruncationReason>, reason: TruncationReason) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn reason_extra_bytes(trunc: &TruncationReport, reason: TruncationReason, budget: usize) -> usize {
    let reason_bytes = if trunc.reasons.contains(&reason) {
        0
    } else {
        (reason.as_str().len() + 2 + usize::from(!trunc.reasons.is_empty()))
            .saturating_sub(usize::from(!trunc.truncated))
    };
    let encoded_digits_growth = decimal_digits_u64(budget as u64)
        .saturating_sub(decimal_digits_u64(trunc.encoded_bytes as u64));
    reason_bytes.saturating_add(encoded_digits_growth)
}

enum ElemIndex {
    Dense(Vec<u32>),
    Sparse(HashMap<u32, usize>),
}

impl ElemIndex {
    fn build(elements: &[TimelineElement]) -> Self {
        let max_id = elements.iter().map(|e| e.id).max().unwrap_or(0) as usize;
        let dense_cap = elements.len().saturating_mul(4).max(1024);
        if max_id <= dense_cap && max_id < MAX_DENSE_ELEM_ID {
            let mut table = vec![u32::MAX; max_id + 1];
            for (idx, el) in elements.iter().enumerate() {
                let slot = &mut table[el.id as usize];
                if *slot == u32::MAX {
                    *slot = idx as u32;
                }
            }
            Self::Dense(table)
        } else {
            let mut map = HashMap::default();
            map.reserve(elements.len());
            for (idx, el) in elements.iter().enumerate() {
                map.entry(el.id).or_insert(idx);
            }
            Self::Sparse(map)
        }
    }

    #[inline]
    fn get(&self, id: u32) -> Option<usize> {
        match self {
            Self::Dense(table) => table
                .get(id as usize)
                .copied()
                .filter(|&v| v != u32::MAX)
                .map(|v| v as usize),
            Self::Sparse(map) => map.get(&id).copied(),
        }
    }
}

fn drop_oldest_timeline_frames(cap: &mut Runecap, drop_n: usize) {
    let n = drop_n.min(cap.timeline_frames.len());
    if n == 0 {
        return;
    }
    let elem_index = ElemIndex::build(&cap.timeline_elements);
    for frame in cap.timeline_frames.drain(..n) {
        for d in frame.deltas {
            if let Some(idx) = elem_index.get(d.id) {
                let el = &mut cap.timeline_elements[idx];
                if d.mask == 0 {
                    el.initial_q = None;
                } else {
                    let mut q = el.initial_q.unwrap_or([0; 5]);
                    for (bit, slot) in q.iter_mut().enumerate() {
                        if d.mask & (1 << bit) != 0 {
                            *slot = d.values[bit];
                        }
                    }
                    el.initial_q = Some(q);
                }
            }
        }
    }
    cap.coverage.dropped_oldest_frames =
        cap.coverage.dropped_oldest_frames.saturating_add(n as u64);

    // Drop timeline elements no longer referenced by base state or remaining frames.
    let mut keep = vec![false; cap.timeline_elements.len()];
    for el in &cap.timeline_elements {
        if el.initial_q.is_some()
            && let Some(idx) = elem_index.get(el.id)
        {
            keep[idx] = true;
        }
    }
    for f in &cap.timeline_frames {
        for d in &f.deltas {
            if let Some(idx) = elem_index.get(d.id) {
                keep[idx] = true;
            }
        }
    }
    cap.timeline_elements
        .retain(|el| elem_index.get(el.id).is_some_and(|idx| keep[idx]));
}

fn sync_retained_counts(cap: &mut Runecap) {
    cap.coverage.retained_frames = cap.timeline_frames.len() as u32;
    cap.coverage.retained_elements = cap.timeline_elements.len() as u32;
    cap.coverage.retained_semantic_nodes = cap.semantic.nodes.len() as u32;
    cap.coverage.retained_semantic_deltas = cap.semantic_deltas.len() as u32;
    cap.coverage.retained_intervals = cap.frame_intervals.len() as u32;
    cap.coverage.retained_perf_observations = cap.perf_observations.len() as u32;
    cap.coverage.retained_events = cap.observed_events.len() as u32;
    cap.coverage.retained_window_secs =
        match (cap.timeline_frames.first(), cap.timeline_frames.last()) {
            (Some(a), Some(b)) => {
                let span_ms = (b.rel_ms - a.rel_ms).max(0.0);
                if span_ms.is_finite() && span_ms < 1e15 {
                    (span_ms * 100.0).round() / 100_000.0
                } else if span_ms.is_finite() {
                    span_ms / 1000.0
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
}

fn enforce_hard_caps(cap: &mut Runecap) {
    // Enforce hard decoder/header ceilings before writing header counts.
    if cap.semantic_deltas.len() > MAX_SEMANTIC_DELTAS as usize {
        let drop_n = cap.semantic_deltas.len() - MAX_SEMANTIC_DELTAS as usize;
        cap.semantic_deltas.drain(..drop_n);
        cap.coverage.dropped_semantic_deltas = cap
            .coverage
            .dropped_semantic_deltas
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticDeltasBudget,
        );
    }
    if cap.observed_events.len() > MAX_OBSERVED_EVENTS {
        let drop_n = cap.observed_events.len() - MAX_OBSERVED_EVENTS;
        cap.observed_events.drain(..drop_n);
        cap.coverage.dropped_events = cap.coverage.dropped_events.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(&mut cap.truncation.reasons, TruncationReason::EventsBudget);
    }
    if cap.frame_intervals.len() > MAX_FRAME_INTERVALS {
        let drop_n = cap.frame_intervals.len() - MAX_FRAME_INTERVALS;
        cap.frame_intervals.drain(..drop_n);
        cap.coverage.dropped_intervals =
            cap.coverage.dropped_intervals.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::IntervalsBudget,
        );
    }
    if cap.perf_observations.len() > MAX_PERF_OBSERVATIONS {
        let drop_n = cap.perf_observations.len() - MAX_PERF_OBSERVATIONS;
        cap.perf_observations.drain(..drop_n);
        cap.coverage.dropped_perf_observations = cap
            .coverage
            .dropped_perf_observations
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::PerfObservationsBudget,
        );
    }
    if cap.timeline_frames.len() > MAX_CAPTURE_FRAMES as usize {
        let drop_n = cap.timeline_frames.len() - MAX_CAPTURE_FRAMES as usize;
        drop_oldest_timeline_frames(cap, drop_n);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
    }
    if cap.timeline_elements.len() > MAX_CAPTURE_ELEMENTS as usize {
        cap.timeline_elements
            .truncate(MAX_CAPTURE_ELEMENTS as usize);
        let elem_index = ElemIndex::build(&cap.timeline_elements);
        for frame in &mut cap.timeline_frames {
            frame.deltas.retain(|d| elem_index.get(d.id).is_some());
        }
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
    }
    if cap.semantic.nodes.len() > MAX_SEMANTIC_NODES as usize {
        let drop_n = cap.semantic.nodes.len() - MAX_SEMANTIC_NODES as usize;
        cap.semantic.nodes.truncate(MAX_SEMANTIC_NODES as usize);
        cap.coverage.dropped_semantic_nodes = cap
            .coverage
            .dropped_semantic_nodes
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticNodesBudget,
        );
    }
    if cap.unsupported_features.len() > MAX_UNSUPPORTED_FEATURES {
        cap.unsupported_features.truncate(MAX_UNSUPPORTED_FEATURES);
        cap.truncation.truncated = true;
    }
}

fn apply_drop<T>(items: &mut Vec<T>, side: TrimSide, drop_n: usize) {
    let n = drop_n.min(items.len());
    match side {
        TrimSide::Oldest => {
            items.drain(..n);
        }
        TrimSide::Trailing => {
            items.truncate(items.len() - n);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn trim_section<T>(
    cap: &mut Runecap,
    budget: usize,
    skip: SkipMask,
    side: TrimSide,
    reason: TruncationReason,
    get_vec: fn(&mut Runecap) -> &mut Vec<T>,
    add_dropped: fn(&mut Runecap, u64),
    write_item: fn(&mut ByteCounter, &T) -> Result<(), CaptureError>,
) -> Result<bool, CaptureError> {
    let total_len = get_vec(cap).len();
    if total_len == 0 {
        return Ok(false);
    }
    let Some(other_len) =
        measure_total_capped(cap, skip, budget.saturating_add(ENVELOPE_SHRINK_SLACK))?
    else {
        get_vec(cap).clear();
        add_dropped(cap, total_len as u64);
        cap.truncation.truncated = true;
        push_reason(&mut cap.truncation.reasons, reason);
        sync_retained_counts(cap);
        return Ok(false);
    };

    let extra = reason_extra_bytes(&cap.truncation, reason, budget);
    let avail = budget.saturating_sub(other_len.saturating_add(extra));
    let mut used = 0usize;
    let mut keep = 0usize;
    {
        let items = get_vec(cap);
        let mut step = |item: &T| -> Result<bool, CaptureError> {
            let item_len = measure_item(item, write_item)?;
            let next = used
                .saturating_add(item_len)
                .saturating_add(usize::from(keep > 0));
            if next > avail {
                return Ok(false);
            }
            used = next;
            keep += 1;
            Ok(true)
        };
        match side {
            TrimSide::Oldest => {
                for item in items.iter().rev() {
                    if !step(item)? {
                        break;
                    }
                }
            }
            TrimSide::Trailing => {
                for item in items.iter() {
                    if !step(item)? {
                        break;
                    }
                }
            }
        }
    }

    let drop_n = (total_len - keep).max(1);
    apply_drop(get_vec(cap), side, drop_n);
    add_dropped(cap, drop_n as u64);
    cap.truncation.truncated = true;
    push_reason(&mut cap.truncation.reasons, reason);
    sync_retained_counts(cap);

    // Refine for tiny digit-length shifts in `dropped*` / `retained*` / `encodedBytes`.
    loop {
        if let Some(total) = try_measure_fixed_point(cap, budget)? {
            cap.truncation.encoded_bytes = total;
            return Ok(true);
        }
        let rem = get_vec(cap).len();
        if rem == 0 {
            return Ok(false);
        }
        let cur = measure_fixed_point_unbounded(cap)?;
        let excess = cur.saturating_sub(budget);
        let mut freed = 0usize;
        let mut extra_drop = 0usize;
        {
            let items = get_vec(cap);
            let mut take_drop = |item: &T| -> Result<bool, CaptureError> {
                let item_len = measure_item(item, write_item)?;
                freed = freed
                    .saturating_add(item_len)
                    .saturating_add(usize::from(extra_drop + 1 < rem));
                extra_drop += 1;
                Ok(freed < excess)
            };
            match side {
                TrimSide::Oldest => {
                    for item in items.iter() {
                        if !take_drop(item)? {
                            break;
                        }
                    }
                }
                TrimSide::Trailing => {
                    for item in items.iter().rev() {
                        if !take_drop(item)? {
                            break;
                        }
                    }
                }
            }
        }
        apply_drop(get_vec(cap), side, extra_drop.max(1));
        add_dropped(cap, extra_drop.max(1) as u64);
        sync_retained_counts(cap);
    }
}

fn trim_timeline_frames(cap: &mut Runecap, budget: usize) -> Result<bool, CaptureError> {
    if cap.timeline_frames.is_empty() {
        return Ok(false);
    }
    let skip_tl = SkipMask::TIMELINE_FRAMES.or(SkipMask::TIMELINE_ELEMENTS);
    let Some(fixed_without_tl) =
        measure_total_capped(cap, skip_tl, budget.saturating_add(ENVELOPE_SHRINK_SLACK))?
    else {
        // Even with zero timeline frames and zero timeline elements, the capture exceeds `budget`.
        let n = cap.timeline_frames.len();
        cap.timeline_frames.clear();
        cap.timeline_elements.clear();
        cap.coverage.dropped_oldest_frames =
            cap.coverage.dropped_oldest_frames.saturating_add(n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
        sync_retained_counts(cap);
        return Ok(false);
    };

    // Scan newest frames backwards only up to `max_timeline_budget` so multi-megabyte rings never
    // serialize or measure frames that cannot fit under any `timelineElements` pruning outcome.
    let max_timeline_budget = budget
        .saturating_add(ENVELOPE_SHRINK_SLACK)
        .saturating_sub(fixed_without_tl);
    let mut rev_frame_lens: Vec<usize> = Vec::new();
    let mut suffix_bytes = 0usize;
    for frame in cap.timeline_frames.iter().rev() {
        let len = measure_item(frame, write_timeline_frame)?;
        let next = suffix_bytes
            .saturating_add(len)
            .saturating_add(usize::from(!rev_frame_lens.is_empty()));
        if next > max_timeline_budget {
            break;
        }
        suffix_bytes = next;
        rev_frame_lens.push(len);
    }

    let max_keep = rev_frame_lens.len();
    if max_keep < cap.timeline_frames.len() {
        let drop_n = cap.timeline_frames.len() - max_keep;
        drop_oldest_timeline_frames(cap, drop_n);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
        sync_retained_counts(cap);
    }

    let mut prev_total = usize::MAX;
    let mut slow_steps = 0u32;
    loop {
        if let Some(total) = try_measure_fixed_point(cap, budget)? {
            cap.truncation.encoded_bytes = total;
            return Ok(true);
        }
        let rem = cap.timeline_frames.len();
        if rem == 0 {
            return Ok(false);
        }
        let cur_total = measure_fixed_point_unbounded(cap)?;
        let excess = cur_total.saturating_sub(budget);
        let extra = reason_extra_bytes(&cap.truncation, TruncationReason::TimelineBudget, budget);
        let target = excess.saturating_add(extra);

        let mut freed = 0usize;
        let mut drop_n = 0usize;
        while drop_n < rem && freed < target {
            let len = rev_frame_lens[rem - 1 - drop_n];
            freed = freed
                .saturating_add(len)
                .saturating_add(usize::from(drop_n + 1 < rem));
            drop_n += 1;
        }
        drop_n = drop_n.max(1);

        // Guard against adversarial 1-bit deltas where folding expands `timelineElements.q`
        // faster than dropping individual frames shrinks `timelineFrames`.
        if prev_total != usize::MAX {
            let shrunk = prev_total.saturating_sub(cur_total);
            if cur_total >= prev_total || shrunk.saturating_mul(4) < excess {
                slow_steps += 1;
            } else {
                slow_steps = 0;
            }
            if cur_total >= prev_total || slow_steps >= 3 {
                drop_n = drop_n.max((rem / 2).max(1));
            }
        }
        prev_total = cur_total;

        drop_oldest_timeline_frames(cap, drop_n);
        rev_frame_lens.truncate(cap.timeline_frames.len());
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
        sync_retained_counts(cap);
    }
}

fn pack_once(cap: &Runecap, expected_total_len: usize) -> Result<Vec<u8>, CaptureError> {
    let mut out = Vec::with_capacity(expected_total_len);
    out.resize(RUNECAP_HEADER_LEN, 0);
    write_runecap_json(&mut BufSink(&mut out), cap, SkipMask::NONE)?;
    debug_assert_eq!(out.len(), expected_total_len);

    let payload_size = out.len() - RUNECAP_HEADER_LEN;
    let payload_len = u32::try_from(payload_size).map_err(|_| CaptureError::PayloadTooLarge {
        size: payload_size,
        limit: u32::MAX as usize,
    })?;
    let mut flags = 0u16;
    if cap.privacy.is_strict() {
        flags |= HEADER_FLAG_PRIVACY_STRICT;
    }
    if cap.truncation.truncated {
        flags |= HEADER_FLAG_TRUNCATED;
    }
    out[0..8].copy_from_slice(RUNECAP_MAGIC);
    out[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    out[10..12].copy_from_slice(&flags.to_le_bytes());
    out[12..16].copy_from_slice(&payload_len.to_le_bytes());
    out[16..20].copy_from_slice(&(cap.timeline_frames.len() as u32).to_le_bytes());
    out[20..24].copy_from_slice(&(cap.timeline_elements.len() as u32).to_le_bytes());
    out[24..28].copy_from_slice(&(cap.semantic.nodes.len() as u32).to_le_bytes());
    out[28..32].copy_from_slice(&(cap.semantic_deltas.len() as u32).to_le_bytes());
    // [32..36] reserved = 0.

    let mut hasher = blake3::Hasher::new();
    hasher.update(&out[0..36]);
    hasher.update(&out[RUNECAP_HEADER_LEN..]);
    let digest = hasher.finalize();
    out[36..68].copy_from_slice(digest.as_bytes());
    Ok(out)
}

/// Encodes `cap` into a `.runecap` v1 binary buffer within `max_bytes`, enforcing hard header caps
/// and deterministically dropping entries with explicit truncation & coverage markers.
///
/// When trimming is required, heavier or redundant sections are trimmed first so compact timing
/// diagnostics survive over-budget timelines:
/// 1. `semantic_deltas` (oldest first, [`TruncationReason::SemanticDeltasBudget`])
/// 2. `observed_events` (oldest first, [`TruncationReason::EventsBudget`])
/// 3. `timeline_frames` (oldest folded into `timeline_elements` base state and dropped, preserving
///    the newest suffix, [`TruncationReason::TimelineBudget`])
/// 4. `timeline_elements` (trailing entries once `timeline_frames` is empty,
///    [`TruncationReason::TimelineBudget`])
/// 5. `semantic.nodes` (trailing entries, [`TruncationReason::SemanticNodesBudget`])
/// 6. `perf_observations` (oldest first, [`TruncationReason::PerfObservationsBudget`])
/// 7. `frame_intervals` (oldest first, [`TruncationReason::IntervalsBudget`])
pub fn encode_runecap(cap: &mut Runecap, max_bytes: usize) -> Result<Vec<u8>, CaptureError> {
    if max_bytes < MIN_CAPTURE_MAX_BYTES {
        return Err(CaptureError::BudgetTooSmall {
            required: MIN_CAPTURE_MAX_BYTES,
            limit: max_bytes,
        });
    }
    let budget = max_bytes.clamp(MIN_CAPTURE_MAX_BYTES, MAX_DECODE_BYTES);
    cap.schema_version = RUNECAP_VERSION;
    cap.truncation.byte_budget = budget;
    cap.truncation.encoded_bytes = 0;
    enforce_hard_caps(cap);
    sync_retained_counts(cap);

    if let Some(total) = try_measure_fixed_point(cap, budget)? {
        cap.truncation.encoded_bytes = total;
        return pack_once(cap, total);
    }

    let fitted = trim_section(
        cap,
        budget,
        SkipMask::SEMANTIC_DELTAS,
        TrimSide::Oldest,
        TruncationReason::SemanticDeltasBudget,
        |c| &mut c.semantic_deltas,
        |c, n| {
            c.coverage.dropped_semantic_deltas =
                c.coverage.dropped_semantic_deltas.saturating_add(n);
        },
        write_semantic_delta,
    )? || trim_section(
        cap,
        budget,
        SkipMask::OBSERVED_EVENTS,
        TrimSide::Oldest,
        TruncationReason::EventsBudget,
        |c| &mut c.observed_events,
        |c, n| {
            c.coverage.dropped_events = c.coverage.dropped_events.saturating_add(n);
        },
        write_observed_event,
    )? || trim_timeline_frames(cap, budget)?
        || trim_section(
            cap,
            budget,
            SkipMask::TIMELINE_ELEMENTS,
            TrimSide::Trailing,
            TruncationReason::TimelineBudget,
            |c| &mut c.timeline_elements,
            |_, _| {},
            write_timeline_element,
        )?
        || trim_section(
            cap,
            budget,
            SkipMask::SEMANTIC_NODES,
            TrimSide::Trailing,
            TruncationReason::SemanticNodesBudget,
            |c| &mut c.semantic.nodes,
            |c, n| {
                c.coverage.dropped_semantic_nodes =
                    c.coverage.dropped_semantic_nodes.saturating_add(n);
            },
            write_semantic_node,
        )?
        || trim_section(
            cap,
            budget,
            SkipMask::PERF_OBSERVATIONS,
            TrimSide::Oldest,
            TruncationReason::PerfObservationsBudget,
            |c| &mut c.perf_observations,
            |c, n| {
                c.coverage.dropped_perf_observations =
                    c.coverage.dropped_perf_observations.saturating_add(n);
            },
            write_perf_observation,
        )?
        || trim_section(
            cap,
            budget,
            SkipMask::FRAME_INTERVALS,
            TrimSide::Oldest,
            TruncationReason::IntervalsBudget,
            |c| &mut c.frame_intervals,
            |c, n| {
                c.coverage.dropped_intervals = c.coverage.dropped_intervals.saturating_add(n);
            },
            write_frame_interval,
        )?;

    if fitted {
        let total = cap.truncation.encoded_bytes;
        return pack_once(cap, total);
    }

    sync_retained_counts(cap);
    let required = measure_fixed_point_unbounded(cap)?;
    if required <= budget {
        cap.truncation.encoded_bytes = required;
        return pack_once(cap, required);
    }
    // Account for `truncation.byteBudget` growing from `budget` to `required` when a caller
    // retries `encode_runecap(cap, required)`.
    let base = required
        .saturating_sub(decimal_digits_u64(budget as u64))
        .saturating_sub(decimal_digits_u64(required as u64));
    let mut min_required = required;
    for _ in 0..4 {
        let digits = decimal_digits_u64(min_required as u64);
        let next = base.saturating_add(digits).saturating_add(digits);
        if next == min_required {
            break;
        }
        min_required = next;
    }
    Err(CaptureError::BudgetTooSmall {
        required: min_required,
        limit: budget,
    })
}
