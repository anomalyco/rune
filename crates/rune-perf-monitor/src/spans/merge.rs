//! Top-8 host sub-span ranking, summary finalization, and post-Redraw summary merging.

use super::{
    EXPORT_TOP_SPANS, HostSpanEntry, HostSpanSummary, nanos_to_us_round,
};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES, stage_index};
use rune::FrameStage;

#[inline]
fn is_pacing_stage_idx(idx: usize) -> bool {
    matches!(idx, 1 | 2 | 14) // DisplayLink, Acquire, Present
}

pub(super) fn insert_top_entry(
    entries: &mut [HostSpanEntry; EXPORT_TOP_SPANS],
    len: &mut usize,
    omitted_us: &mut u32,
    cand: HostSpanEntry,
) {
    let mut pos = *len;
    while pos > 0 {
        let prev = entries[pos - 1];
        let better = cand.us > prev.us
            || (cand.us == prev.us
                && (cand.stage_idx, cand.span_id) < (prev.stage_idx, prev.span_id));
        if better {
            pos -= 1;
        } else {
            break;
        }
    }
    if pos >= EXPORT_TOP_SPANS {
        *omitted_us = omitted_us.saturating_add(cand.us);
        return;
    }
    if *len == EXPORT_TOP_SPANS {
        *omitted_us = omitted_us.saturating_add(entries[EXPORT_TOP_SPANS - 1].us);
    } else {
        *len += 1;
    }
    for i in (pos + 1..*len).rev() {
        entries[i] = entries[i - 1];
    }
    entries[pos] = cand;
}

pub(super) fn finalize_accum(
    dirty_stages: u32,
    poll_count: u16,
    top_system: Option<&'static str>,
    top_system_ns: u64,
    span_count: usize,
    accum_ns: Option<&mut [[u64; super::MAX_HOST_SPANS]; EXPORT_STAGE_COUNT]>,
) -> HostSpanSummary {
    let mut entries = [HostSpanEntry::default(); EXPORT_TOP_SPANS];
    let mut len = 0usize;
    let mut omitted_us = 0u32;
    let mut stage_attributed_us = [0u32; KNOWN_STAGES];
    let mut runtime_attributed_ns = 0u64;
    let mut non_pacing_attributed_ns = 0u64;
    let runtime_slot = stage_index(FrameStage::Runtime);
    let mut dirty = dirty_stages;

    if let Some(accum) = accum_ns {
        while dirty != 0 {
            let slot = dirty.trailing_zeros() as usize;
            dirty &= dirty - 1;
            if slot >= EXPORT_STAGE_COUNT {
                continue;
            }
            let mut stage_sum_ns = 0u64;
            for (span_idx, ns_slot) in accum[slot].iter_mut().enumerate().take(span_count) {
                let ns = std::mem::take(ns_slot);
                if ns == 0 {
                    continue;
                }
                stage_sum_ns = stage_sum_ns.saturating_add(ns);
                let us = nanos_to_us_round(u128::from(ns));
                if us > 0 {
                    let entry = HostSpanEntry {
                        stage_idx: slot as u8,
                        span_id: span_idx as u8,
                        us,
                    };
                    insert_top_entry(&mut entries, &mut len, &mut omitted_us, entry);
                }
            }
            if stage_sum_ns > 0 {
                if slot < KNOWN_STAGES {
                    stage_attributed_us[slot] = nanos_to_us_round(u128::from(stage_sum_ns));
                }
                if runtime_slot == Some(slot) {
                    runtime_attributed_ns = runtime_attributed_ns.saturating_add(stage_sum_ns);
                }
                if !is_pacing_stage_idx(slot) {
                    non_pacing_attributed_ns =
                        non_pacing_attributed_ns.saturating_add(stage_sum_ns);
                }
            }
        }
    }

    HostSpanSummary {
        entries,
        len: len as u8,
        omitted_us,
        stage_attributed_us,
        runtime_attributed_ns,
        non_pacing_attributed_ns,
        poll_count,
        top_system,
        top_system_us: nanos_to_us_round(u128::from(top_system_ns)),
    }
}

pub(crate) fn merge_summaries(
    mut base: HostSpanSummary,
    extra: HostSpanSummary,
) -> HostSpanSummary {
    let mut len = usize::from(base.len).min(EXPORT_TOP_SPANS);
    let mut omitted_us = base.omitted_us.saturating_add(extra.omitted_us);
    for entry in extra.entries() {
        let mut merged_existing = false;
        for slot in &mut base.entries[..len] {
            if slot.stage_idx == entry.stage_idx && slot.span_id == entry.span_id {
                slot.us = slot.us.saturating_add(entry.us);
                merged_existing = true;
                break;
            }
        }
        if merged_existing {
            let mut i = len;
            while i > 1 {
                let mut swapped = false;
                for j in 1..i {
                    let a = base.entries[j - 1];
                    let b = base.entries[j];
                    let b_better = b.us > a.us
                        || (b.us == a.us && (b.stage_idx, b.span_id) < (a.stage_idx, a.span_id));
                    if b_better {
                        base.entries.swap(j - 1, j);
                        swapped = true;
                    }
                }
                if !swapped {
                    break;
                }
                i -= 1;
            }
        } else {
            insert_top_entry(&mut base.entries, &mut len, &mut omitted_us, *entry);
        }
    }
    base.len = len as u8;
    base.omitted_us = omitted_us;
    for (dst, &src) in base
        .stage_attributed_us
        .iter_mut()
        .zip(extra.stage_attributed_us.iter())
    {
        *dst = dst.saturating_add(src);
    }
    base.runtime_attributed_ns = base
        .runtime_attributed_ns
        .saturating_add(extra.runtime_attributed_ns);
    base.non_pacing_attributed_ns = base
        .non_pacing_attributed_ns
        .saturating_add(extra.non_pacing_attributed_ns);
    base.poll_count = base.poll_count.saturating_add(extra.poll_count);
    if extra.top_system.is_some()
        && (base.top_system.is_none() || extra.top_system_us > base.top_system_us)
    {
        base.top_system = extra.top_system;
        base.top_system_us = extra.top_system_us;
    }
    base
}