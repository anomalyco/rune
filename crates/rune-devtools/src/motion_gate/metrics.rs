//! Continuous motion-quality metrics over a [`Recording`].

use std::collections::HashSet;

use super::check::{LIVE, Recording, VIRTUAL, excursion, loops, overlap, rule, seen, series, user_input_between};

/// Continuous motion-quality metrics for one recorded cell.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellMetrics {
    pub max_excursion_pt: f32,
    pub max_step_pt: f32,
    pub ink_overlap_frames: usize,
    pub transient_flaps: usize,
    pub hitch_ms_per_s: f32,
}

/// Computes continuous motion-quality metrics for `rec`.
pub fn metrics(rec: &Recording) -> CellMetrics {
    let lp = loops::loops(rec);
    let parents: HashSet<usize> = rec.tracks.iter().filter_map(|t| t.parent).collect();
    let faint = rule("faint");

    let mut max_excursion_pt = 0.0f32;
    let mut max_step_pt = 0.0f32;
    for (i, t) in rec.tracks.iter().enumerate() {
        if lp.contains(&i) {
            continue;
        }
        if let Some((exc, _, _)) = excursion::max_track_excursion(rec, t) {
            max_excursion_pt = max_excursion_pt.max(exc);
        }
        for w in t.frames.windows(2) {
            let ((ka, sa), (kb, sb)) = (w[0], w[1]);
            if kb != ka + 1 || kb <= rec.start || user_input_between(rec, ka, kb) {
                continue;
            }
            if rec.instant.get(kb).copied().unwrap_or(false) {
                continue;
            }
            if (sa.flags | sb.flags) & (LIVE | VIRTUAL) != 0 || sa.op < faint || sb.op < faint || !seen(&sa, rec.size) || !seen(&sb, rec.size) {
                continue;
            }
            let step = (sb.rect[0] - sa.rect[0]).abs().max((sb.rect[1] - sa.rect[1]).abs());
            max_step_pt = max_step_pt.max(step);
        }
    }

    let ink_overlap_frames = overlap::overlap_frames(rec);
    let transient_flaps = series::transient_flap_count(rec, &lp, &parents);

    let hitch_ms_per_s = if rec.frame_cpu_ms.is_empty() || !rec.hz.is_finite() || rec.hz <= 0.0 {
        0.0
    } else {
        let budget_ms = (1000.0 / rec.hz) as f32;
        let duration_s = (rec.frame_cpu_ms.len() as f64 / rec.hz) as f32;
        let overrun: f32 = rec.frame_cpu_ms.iter().map(|&ms| (ms - budget_ms).max(0.0)).sum();
        if duration_s > 0.0 { overrun / duration_s } else { 0.0 }
    };

    CellMetrics {
        max_excursion_pt,
        max_step_pt,
        ink_overlap_frames,
        transient_flaps,
        hitch_ms_per_s,
    }
}
