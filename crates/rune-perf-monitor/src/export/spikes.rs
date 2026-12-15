//! Ranked host-span, system, and deduplicated breach-spike collection for [`super::CaptureExport`].

use std::cmp::Ordering;
use std::time::Duration;

use rune::time::Instant;
use rune_present::{FrameExecPath, FramePacingCode};

use super::dur_us;
use crate::export_ring::{
    EXPORT_FLAG_BREACH, EXPORT_FLAG_HAS_ALLOC, EXPORT_FLAG_SATURATED, EXPORT_FLAG_STAGE_VALID,
    ExportFrame, ExportFrameParts, HeldExportFrame, intern_top_system_into, opt_dur_to_us,
};
use crate::monitor::FrameSample;
use crate::spans::{EXPORT_TOP_SPANS, HostSpanEntry, nanos_to_us_round};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES};

const MAX_SPIKES: usize = 16;
const TOP_SYSTEMS_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(crate) struct TopHostSpan {
    pub(crate) stage_idx: u8,
    pub(crate) span_id: u8,
    pub(crate) total_us: u64,
    pub(crate) max_us: u32,
    pub(crate) breach_total_us: u64,
    pub(crate) count: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TopSystem {
    pub(crate) name: &'static str,
    pub(crate) total_us: u64,
    pub(crate) max_us: u32,
    pub(crate) count: u32,
}

/// Keeps the `k` best entries of `acc` under `cmp`, sorted best first.
fn top_k<T>(mut acc: Vec<T>, k: usize, cmp: impl Fn(&T, &T) -> Ordering + Copy) -> Box<[T]> {
    if acc.len() > k {
        acc.select_nth_unstable_by(k - 1, cmp);
        acc.truncate(k);
    }
    acc.sort_unstable_by(cmp);
    acc.into_boxed_slice()
}

pub(super) fn aggregate_top_host_spans(frames: &[ExportFrame]) -> Box<[TopHostSpan]> {
    let mut acc: Vec<TopHostSpan> = Vec::new();
    for f in frames.iter().filter(|f| f.host_valid()) {
        for entry in f.host_spans_iter() {
            let us = u64::from(entry.us);
            let breach_us = if f.is_breach() { us } else { 0 };
            if let Some(ex) = acc
                .iter_mut()
                .find(|t| t.stage_idx == entry.stage_idx && t.span_id == entry.span_id)
            {
                ex.total_us = ex.total_us.saturating_add(us);
                ex.max_us = ex.max_us.max(entry.us);
                ex.breach_total_us = ex.breach_total_us.saturating_add(breach_us);
                ex.count = ex.count.saturating_add(1);
            } else {
                acc.push(TopHostSpan {
                    stage_idx: entry.stage_idx,
                    span_id: entry.span_id,
                    total_us: us,
                    max_us: entry.us,
                    breach_total_us: breach_us,
                    count: 1,
                });
            }
        }
    }
    top_k(acc, EXPORT_TOP_SPANS, |a, b| {
        b.total_us
            .cmp(&a.total_us)
            .then_with(|| b.max_us.cmp(&a.max_us))
            .then_with(|| b.breach_total_us.cmp(&a.breach_total_us))
            .then_with(|| (a.stage_idx, a.span_id).cmp(&(b.stage_idx, b.span_id)))
    })
}

pub(super) fn aggregate_top_systems(
    frames: &[ExportFrame],
    top_system_names: &[&'static str],
) -> Box<[TopSystem]> {
    let mut acc: Vec<TopSystem> = Vec::new();
    for f in frames {
        let Some(name) = f.top_system_from(top_system_names).filter(|_| f.host_valid()) else {
            continue;
        };
        let top_us = f.top_system_us();
        if let Some(ex) = acc.iter_mut().find(|s| s.name == name) {
            ex.total_us = ex.total_us.saturating_add(u64::from(top_us));
            ex.max_us = ex.max_us.max(top_us);
            ex.count = ex.count.saturating_add(1);
        } else {
            acc.push(TopSystem {
                name,
                total_us: u64::from(top_us),
                max_us: top_us,
                count: 1,
            });
        }
    }
    top_k(acc, TOP_SYSTEMS_LIMIT, |a, b| {
        b.max_us
            .cmp(&a.max_us)
            .then_with(|| b.total_us.cmp(&a.total_us))
            .then_with(|| a.name.cmp(b.name))
    })
}

fn export_frame_from_sample(
    sample: &FrameSample,
    epoch: Option<Instant>,
    budget: Duration,
) -> ExportFrame {
    let at_us = epoch.map_or(0, |e| dur_us(sample.at.saturating_duration_since(e)));
    let mut stages_us = [0u32; EXPORT_STAGE_COUNT];
    let mut flags = 0;
    let mut saturated = false;
    if sample.work.is_some_and(|w| w >= budget) {
        flags |= EXPORT_FLAG_BREACH;
    }
    let (ui_alloc_bytes, ui_alloc_count, ui_net_alloc_bytes) = match sample.ui_alloc {
        Some(a) => {
            flags |= EXPORT_FLAG_HAS_ALLOC;
            if a.requests > u64::from(u32::MAX) {
                saturated = true;
            }
            (
                a.bytes,
                a.requests.min(u64::from(u32::MAX)) as u32,
                a.net_bytes(),
            )
        }
        None => (0, 0, 0),
    };
    let pacing_us = if let Some(st) = sample.stages {
        flags |= EXPORT_FLAG_STAGE_VALID;
        if st.other_ns() == u32::MAX || st.known_ns().contains(&u32::MAX) {
            saturated = true;
        }
        for (dst, &ns) in stages_us[..KNOWN_STAGES].iter_mut().zip(st.known_ns().iter()) {
            *dst = nanos_to_us_round(u128::from(ns));
        }
        stages_us[KNOWN_STAGES] = nanos_to_us_round(u128::from(st.other_ns()));
        nanos_to_us_round(st.pacing_calls().as_nanos())
    } else {
        0
    };
    let work_us = opt_dur_to_us(sample.work, &mut saturated);
    let input_to_frame_us = opt_dur_to_us(sample.input_to_frame, &mut saturated);
    if saturated {
        flags |= EXPORT_FLAG_SATURATED;
    }
    ExportFrame::from_parts(ExportFrameParts {
        seq: sample.seq,
        at_us,
        outcome: rune::FrameOutcome::Drawn,
        work_us,
        pacing_us,
        input_to_frame_us,
        poll_count: 0,
        flags,
        ui_alloc_bytes,
        ui_alloc_count,
        ui_net_alloc_bytes,
        stages_us,
        host_spans: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
        host_span_len: 0,
        omitted_host_us: 0,
        runtime_uninstrumented_us: 0,
        top_system_idx: 0,
        top_system_us: 0,
        gpu_us: None,
        draw_calls: 0,
        render_passes: 0,
        damage_pct: None,
        exec_path: FrameExecPath::Unknown,
        whole_why_idx: 0,
        paint_passes: 1,
        pacing_code: FramePacingCode::Unknown,
        present_wait_us: None,
        present_dt_us: None,
        target_lag_us: None,
    })
}

#[inline]
fn spike_better(a: &ExportFrame, b: &ExportFrame) -> bool {
    a.work_us() > b.work_us() || (a.work_us() == b.work_us() && a.seq > b.seq)
}

/// Counts metadata richness so deduplication prefers a retained export / held-peak frame over a
/// stripped-down `FrameSample` fallback even when neither carries host spans.
#[inline]
fn spike_richness(f: &ExportFrame) -> u8 {
    (u8::from(f.host_valid()) << 3)
        | (u8::from(f.has_gpu_stats() || f.gpu_us().is_some()) << 2)
        | (u8::from(f.has_diag_cols()) << 1)
        | u8::from(f.stage_valid())
}

/// Inserts `cand` into bounded top-`MAX_SPIKES` list in `O(MAX_SPIKES)` time, deduplicating by `seq`.
/// With `pin_last`, a candidate ranked below a full list replaces the final slot instead.
fn insert_spike(spikes: &mut Vec<ExportFrame>, cand: ExportFrame, pin_last: bool) {
    if let Some(ex) = spikes.iter_mut().find(|s| s.seq == cand.seq) {
        if spike_richness(&cand) > spike_richness(ex) {
            *ex = cand;
        }
        return;
    }
    let pos = spikes
        .iter()
        .position(|s| spike_better(&cand, s))
        .unwrap_or(spikes.len());
    if pos >= MAX_SPIKES {
        if pin_last && spikes.len() == MAX_SPIKES {
            spikes[MAX_SPIKES - 1] = cand;
        }
        return;
    }
    if spikes.len() == MAX_SPIKES {
        spikes.pop();
    }
    spikes.insert(pos, cand);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_spikes<'a>(
    frames: &[ExportFrame],
    recent_breaches: impl Iterator<Item = &'a FrameSample>,
    held_peak: Option<&'a FrameSample>,
    held_peak_export: Option<HeldExportFrame>,
    epoch: Option<Instant>,
    budget: Duration,
    top_system_names: &mut Vec<&'static str>,
    whole_reason_names: &mut Vec<&'static str>,
) -> Box<[ExportFrame]> {
    let mut spikes = Vec::with_capacity(MAX_SPIKES);
    for f in frames.iter().rev().filter(|f| f.is_breach()) {
        insert_spike(&mut spikes, *f, false);
    }
    let find = |seq: u64| frames.iter().rev().find(|f| f.seq == seq).copied();
    let from_sample = |s: &FrameSample| export_frame_from_sample(s, epoch, budget);
    for sample in recent_breaches {
        let cand = find(sample.seq).unwrap_or_else(|| from_sample(sample));
        insert_spike(&mut spikes, cand, false);
    }
    if let Some(peak) = held_peak {
        let peak_frame = held_peak_export
            .filter(|held| held.frame.seq == peak.seq)
            .map(|mut held| {
                let mut sat = false;
                let sys_idx = intern_top_system_into(top_system_names, held.top_system, &mut sat);
                held.frame.set_top_system_idx(sys_idx, sat);
                let mut why_sat = false;
                let why_idx =
                    intern_top_system_into(whole_reason_names, held.whole_why, &mut why_sat);
                held.frame.set_whole_why_idx(why_idx, why_sat);
                held.frame
            })
            .or_else(|| find(peak.seq))
            .unwrap_or_else(|| from_sample(peak));
        // Pin active heldPeak in the final slot so it never disappears behind 16 older spikes.
        insert_spike(&mut spikes, peak_frame, true);
    }
    spikes.into_boxed_slice()
}