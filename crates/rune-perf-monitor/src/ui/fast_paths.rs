//! Fast-path summary formatters and accessible tooltips for [`super::PerfPanel`].
//!
//! Formats `bounded/(bounded+blocked)` for classified `LayoutBoundary` remounts, and separates
//! non-empty candidate `prefix_hits`/`prefix_fallbacks` from `no_candidate_calls`/`patched_calls`
//! across the `Renderer::write_instances` call population without emitting percentages on a zero
//! denominator or fabricating a GPU upload readout on CPU-only windows.

use std::fmt::Write as _;

use crate::{RemountFastPathsReport, UploadFastPathsReport};

/// A finite `rate` as a percentage clamped to `0..=100`.
fn pct(rate: Option<f64>) -> Option<f64> {
    rate.filter(|v| v.is_finite())
        .map(|rate| (rate * 100.0).clamp(0.0, 100.0))
}

/// Appends every non-zero `name count` reason, `lead` before the first and `", "` between.
fn push_reasons<const N: usize>(out: &mut String, lead: &str, reasons: [(&str, u64); N]) {
    let mut sep = lead;
    for (name, count) in reasons.into_iter().filter(|&(_, count)| count > 0) {
        write!(out, "{sep}{name} {count}").ok();
        sep = ", ";
    }
}

/// Formats the inline classified-remount readout (`"bounded/classified (pct%)"`, or `"0/0"` with
/// no percentage when `classified == 0`), returning `(label, is_blocked_heavy)`.
pub fn format_remount_fast_path(r: &RemountFastPathsReport) -> (String, bool) {
    let classified = r.classified();
    let Some(pct) = pct(r.bounded_rate()) else {
        return ("0/0".to_owned(), false);
    };
    let cold = r.blocked() > r.bounded;
    (format!("{}/{classified} ({pct:.0}%)", r.bounded), cold)
}

/// Formats the accessible fixed-category tooltip for [`RemountFastPathsReport`].
pub fn format_remount_fast_path_help(r: &RemountFastPathsReport) -> String {
    let classified = r.classified();
    let blocked = r.blocked();
    let samples = r.observed_samples;
    let Some(pct) = pct(r.bounded_rate()) else {
        return format!(
            "Bounded remounts 0/0 classified (0 bounded, 0 blocked · {samples} frames)"
        );
    };
    let b = &r.blockers;
    let mut out = String::with_capacity(128);
    write!(
        out,
        "Bounded remounts {}/{classified} classified ({pct:.1}% · {blocked} blocked",
        r.bounded
    )
    .ok();
    push_reasons(
        &mut out,
        ": ",
        [
            ("multi/items", b.multi_or_items),
            ("sizing/epoch", b.sizing_or_epoch),
            ("scrollport", b.scrollport),
            ("style", b.boundary_style),
            ("interior", b.interior_hazard),
            ("cross-boundary", b.cross_boundary),
            ("post-check", b.post_check),
        ],
    );
    write!(out, " · {samples} frames)").ok();
    out
}

/// Formats the inline GPU upload prefix readout separating candidate `hits`/`fallbacks` from
/// `no-candidate` and `patched` `write_instances` calls, with no percentage when candidate
/// denominator is zero. Returns `(label, has_fallbacks)`.
pub fn format_upload_fast_path(u: &UploadFastPathsReport) -> (String, bool) {
    let mut out = String::with_capacity(40);
    write!(out, "{}h/{}f", u.prefix_hits, u.prefix_fallbacks).ok();
    let rate = pct(u.candidate_hit_rate());
    if let Some(pct) = rate {
        write!(out, " ({pct:.0}%)").ok();
    }
    write!(out, " · {}nc", u.no_candidate_calls).ok();
    if u.patched_calls > 0 {
        write!(out, "+{}p", u.patched_calls).ok();
    }
    (out, rate.is_some() && u.prefix_fallbacks > u.prefix_hits)
}

/// Formats the accessible fixed-category tooltip for [`UploadFastPathsReport`], keeping candidate
/// `hits`/`fallbacks`, `no-candidate` calls, and `patched` calls distinct across `write_calls`.
pub fn format_upload_fast_path_help(u: &UploadFastPathsReport) -> String {
    let rr = &u.reject_reasons;
    let mut out = String::with_capacity(192);
    write!(
        out,
        "Upload write calls {}: prefix {} hits / {} fallbacks",
        u.write_calls, u.prefix_hits, u.prefix_fallbacks
    )
    .ok();
    if let Some(pct) = pct(u.candidate_hit_rate()) {
        write!(out, " ({pct:.1}% of {} candidates)", u.candidate_calls()).ok();
    }
    write!(
        out,
        "; non-candidate {} no-proof, {} patched",
        u.no_candidate_calls, u.patched_calls
    )
    .ok();
    if let Some(pct) = pct(u.write_call_hit_rate()) {
        write!(out, " ({pct:.1}% of write calls)").ok();
    }
    push_reasons(
        &mut out,
        " · fallbacks: ",
        [
            ("no-shadow", rr.no_shadow_baseline),
            ("stream-mismatch", rr.stream_or_paint_mismatch),
            ("device/buffer", rr.device_or_buffer_changed),
            ("atlas-epoch", rr.atlas_epoch_changed),
            ("image-epoch", rr.image_epoch_changed),
            ("surface/env", rr.surface_or_env_changed),
            ("layer/effect", rr.layer_or_effect_active),
            ("guard", rr.guard_mismatch),
        ],
    );
    out
}
