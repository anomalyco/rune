//! Suspicious frames, timing statistics, and capture omissions.

use std::fmt::Write as _;

use super::super::analysis::{SuspiciousFrame, SuspiciousKind};
use super::super::stage_view::{jump_color, moved_color, perf_color};
use super::{LoadedViewer, ViewerActions, card, kv_line, section_title};
use crate::tok::{self, radius, type_};
use crate::{El, ScrollSpec, col, el, row, spacer, text};

#[doc(hidden)] pub fn diagnostics_tab(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let cap = analysis.runecap();
    let sum = analysis.summary();

    let mut list = col()
        .key("runecap-diag-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .gap(8.0)
        .scroll(ScrollSpec::default());

    // 1. Suspicious frames list (clickable to seek when retained).
    list = list.child(section_title(&format!(
        "Suspicious Frames ({})",
        analysis.suspicious_frames().len()
    )));
    if analysis.suspicious_frames().is_empty() {
        list = list.child(
            text("No geometry jumps, active frame-interval spikes, or perf observations flagged.")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap(),
        );
    } else {
        for (idx, s) in analysis.suspicious_frames().iter().take(32).enumerate() {
            list = list.child(suspicious_row(idx, s, actions));
        }
    }

    // 2. Frame intervals & surface counts.
    let mut perf_inner = col().gap(3.0).child(section_title("Intervals & Surface"));
    let med = sum
        .median_interval_ms
        .map_or_else(|| "none".to_owned(), |v| format!("{v:.2} ms"));
    let max = sum
        .max_interval_ms
        .map_or_else(|| "none".to_owned(), |v| format!("{v:.2} ms"));
    perf_inner = perf_inner
        .child(kv_line("Active dt median / max", &format!("{med} / {max}")))
        .child(kv_line(
            "Idle pauses (>=500ms)",
            &sum.idle_gap_count.to_string(),
        ))
        .child(kv_line("Jump frames", &sum.jump_frame_count.to_string()))
        .child(kv_line(
            "Checkpoints",
            &format!(
                "{} (stride {}, {} KiB)",
                analysis.checkpoint_count(),
                analysis.checkpoint_stride(),
                analysis.checkpoint_bytes() / 1024
            ),
        ));
    if let Some(sc) = cap.surface_counts {
        perf_inner = perf_inner.child(kv_line(
            "Surface",
            &format!(
                "presents={} skipped={} timeouts={} outdated={}",
                sc.presents, sc.skipped, sc.timeouts, sc.outdated
            ),
        ));
    }
    list = list.child(card("runecap-diag-perf", perf_inner));

    // 3. Privacy & truncation omissions.
    let om = cap.privacy.omitted;
    let reasons = if cap.truncation.reasons.is_empty() {
        "none".to_owned()
    } else {
        let mut s = String::with_capacity(cap.truncation.reasons.len() * 24);
        for (i, r) in cap.truncation.reasons.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(r.as_str());
        }
        s
    };
    let mut omit_inner = col()
        .gap(3.0)
        .child(section_title("Privacy & Coverage Omissions"))
        .child(kv_line("Privacy mode", &cap.privacy.mode))
        .child(kv_line(
            "Omitted inputs",
            &format!(
                "ime={} keys={} sec_ev={} unmarked={} sec_nodes={} ext={}",
                om.ime_text_events,
                om.key_events,
                om.secure_events,
                om.unmarked_keys,
                om.secure_nodes,
                om.external_payloads
            ),
        ))
        .child(kv_line(
            "Frames retained / dropped",
            &format!(
                "{} / {} (obs {})",
                cap.coverage.retained_frames,
                cap.coverage.dropped_oldest_frames,
                cap.coverage.observed_frames
            ),
        ))
        .child(kv_line(
            "Truncation",
            &format!(
                "{} ({} / {} B; reasons: {reasons})",
                cap.truncation.truncated, cap.truncation.encoded_bytes, cap.truncation.byte_budget
            ),
        ));
    if !cap.unsupported_features.is_empty() {
        let mut names = String::with_capacity(cap.unsupported_features.len() * 16);
        for (i, u) in cap.unsupported_features.iter().enumerate() {
            if i > 0 {
                names.push_str(", ");
            }
            write!(names, "{}×{}", u.feature, u.count).ok();
        }
        omit_inner = omit_inner.child(kv_line("Unsupported", &names));
    }
    list = list.child(card("runecap-diag-omissions", omit_inner));

    list
}

fn suspicious_row(idx: usize, s: &SuspiciousFrame, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let accent = match &s.kind {
        SuspiciousKind::GeometryJump { .. } => jump_color(),
        SuspiciousKind::IntervalSpike { .. } => moved_color(),
        SuspiciousKind::PerfObservation { .. } => perf_color(),
    };
    let status = match s.retained_frame {
        Some(local) => format!("frame #{}", local + 1),
        None => "trimmed gap".to_owned(),
    };
    let row_el = row()
        .key(format!("runecap-susp-row-{idx}"))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.card)
        .border(0.5, accent.alpha(0.55))
        .hover(t.hover)
        .child(el().size(6.0, 6.0).radius(3.0).fill(accent))
        .child(
            text(format!(
                "obs #{}  {}",
                s.observed_frame,
                s.kind.short_label()
            ))
            .font(type_::MONO_CAPTION.mono())
            .color(t.text),
        )
        .child(spacer())
        .child(text(status).font(type_::LABEL).color(t.text_secondary));

    match s.retained_frame {
        Some(local) => (actions.seek_frame)(
            row_el.role("button").label("Jump to suspicious frame"),
            local,
        ),
        None => row_el,
    }
}
