//! Compact fast-path strip and accessible tooltips for [`super::PerfPanel`].
//!
//! Shows `bounded/(bounded+blocked)` for classified `LayoutBoundary` remounts, and separates
//! non-empty candidate `prefix_hits`/`prefix_fallbacks` from `no_candidate_calls`/`patched_calls`
//! across the `Renderer::write_instances` call population without emitting percentages on a zero
//! denominator or fabricating a GPU upload readout on CPU-only windows.

use std::fmt::Write as _;

use rune::{Direction, El, Side, row, text};

use crate::ui::sep_dot;
use crate::ui::theme::{PerfTheme, typo};
use crate::{FastPathsReport, RemountFastPathsReport, UploadFastPathsReport};

/// Formats the inline classified-remount readout (`"bounded/classified (pct%)"`, or `"0/0"` with
/// no percentage when `classified == 0`), returning `(label, is_blocked_heavy)`.
pub fn format_remount_fast_path(r: &RemountFastPathsReport) -> (String, bool) {
    let classified = r.classified();
    let Some(rate) = r.bounded_rate().filter(|v| v.is_finite()) else {
        return ("0/0".to_owned(), false);
    };
    let pct = (rate * 100.0).clamp(0.0, 100.0);
    let cold = r.blocked() > r.bounded;
    (format!("{}/{classified} ({pct:.0}%)", r.bounded), cold)
}

/// Formats the accessible fixed-category tooltip for [`RemountFastPathsReport`].
pub fn format_remount_fast_path_help(r: &RemountFastPathsReport) -> String {
    let classified = r.classified();
    let blocked = r.blocked();
    let samples = r.observed_samples;
    let Some(rate) = r.bounded_rate().filter(|v| v.is_finite()) else {
        return format!(
            "Bounded remounts 0/0 classified (0 bounded, 0 blocked · {samples} frames)"
        );
    };
    let pct = (rate * 100.0).clamp(0.0, 100.0);
    let b = &r.blockers;
    let reasons = [
        ("multi/items", b.multi_or_items),
        ("sizing/epoch", b.sizing_or_epoch),
        ("scrollport", b.scrollport),
        ("style", b.boundary_style),
        ("interior", b.interior_hazard),
        ("cross-boundary", b.cross_boundary),
        ("post-check", b.post_check),
    ];
    let mut out = String::with_capacity(128);
    write!(
        out,
        "Bounded remounts {}/{classified} classified ({pct:.1}% · {blocked} blocked",
        r.bounded
    )
    .ok();
    let mut first = true;
    for (name, count) in reasons {
        if count > 0 {
            out.push_str(if first { ": " } else { ", " });
            first = false;
            write!(out, "{name} {count}").ok();
        }
    }
    write!(out, " · {samples} frames)").ok();
    out
}

/// Formats the inline GPU upload prefix readout separating candidate `hits`/`fallbacks` from
/// `no-candidate` and `patched` `write_instances` calls, with no percentage when candidate
/// denominator is zero. Returns `(label, has_fallbacks)`.
pub fn format_upload_fast_path(u: &UploadFastPathsReport) -> (String, bool) {
    let mut out = String::with_capacity(40);
    write!(out, "{}h/{}f", u.prefix_hits, u.prefix_fallbacks).ok();
    let cold = match u.candidate_hit_rate().filter(|v| v.is_finite()) {
        Some(rate) => {
            let pct = (rate * 100.0).clamp(0.0, 100.0);
            write!(out, " ({pct:.0}%)").ok();
            u.prefix_fallbacks > u.prefix_hits
        }
        None => false,
    };
    if u.patched_calls > 0 {
        write!(out, " · {}nc+{}p", u.no_candidate_calls, u.patched_calls).ok();
    } else {
        write!(out, " · {}nc", u.no_candidate_calls).ok();
    }
    (out, cold)
}

/// Formats the accessible fixed-category tooltip for [`UploadFastPathsReport`], keeping candidate
/// `hits`/`fallbacks`, `no-candidate` calls, and `patched` calls distinct across `write_calls`.
pub fn format_upload_fast_path_help(u: &UploadFastPathsReport) -> String {
    let candidates = u.candidate_calls();
    let rr = &u.reject_reasons;
    let reasons = [
        ("no-shadow", rr.no_shadow_baseline),
        ("stream-mismatch", rr.stream_or_paint_mismatch),
        ("device/buffer", rr.device_or_buffer_changed),
        ("atlas-epoch", rr.atlas_epoch_changed),
        ("image-epoch", rr.image_epoch_changed),
        ("surface/env", rr.surface_or_env_changed),
        ("layer/effect", rr.layer_or_effect_active),
        ("guard", rr.guard_mismatch),
    ];
    let mut out = String::with_capacity(192);
    write!(
        out,
        "Upload write calls {}: prefix {} hits / {} fallbacks",
        u.write_calls, u.prefix_hits, u.prefix_fallbacks
    )
    .ok();
    if let Some(rate) = u.candidate_hit_rate().filter(|v| v.is_finite()) {
        write!(
            out,
            " ({:.1}% of {candidates} candidates)",
            (rate * 100.0).clamp(0.0, 100.0)
        )
        .ok();
    }
    write!(
        out,
        "; non-candidate {} no-proof, {} patched",
        u.no_candidate_calls, u.patched_calls
    )
    .ok();
    if let Some(rate) = u.write_call_hit_rate().filter(|v| v.is_finite()) {
        write!(
            out,
            " ({:.1}% of write calls)",
            (rate * 100.0).clamp(0.0, 100.0)
        )
        .ok();
    }
    let mut first = true;
    for (name, count) in reasons {
        if count > 0 {
            out.push_str(if first { " · fallbacks: " } else { ", " });
            first = false;
            write!(out, "{name} {count}").ok();
        }
    }
    out
}

pub(crate) fn render_fast_paths_strip(
    key_prefix: &str,
    fp: &FastPathsReport,
    theme: &PerfTheme,
) -> El {
    let (rem_val, rem_cold) = format_remount_fast_path(&fp.remount);
    let rem_help = format_remount_fast_path_help(&fp.remount);

    let rem_cell = row()
        .key(format!("{key_prefix}-fpr"))
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .help(rem_help)
        .help_side(Side::Top)
        .child(
            text("Rem")
                .font(typo::MICRO)
                .color(theme.text_faint)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(
            text(rem_val)
                .font(typo::META_MED)
                .color(if rem_cold {
                    theme.amber
                } else {
                    theme.text_chrome
                })
                .nowrap()
                .dir(Direction::Ltr),
        );

    let mut values = row().gap(6.0).items_center().shrink_by(0.0).child(rem_cell);

    if let Some(u) = &fp.upload {
        let (up_val, up_cold) = format_upload_fast_path(u);
        let up_help = format_upload_fast_path_help(u);
        let up_cell = row()
            .key(format!("{key_prefix}-fpu"))
            .gap(4.0)
            .items_center()
            .shrink_by(0.0)
            .help(up_help)
            .help_side(Side::Top)
            .child(
                text("Up")
                    .font(typo::MICRO)
                    .color(theme.text_faint)
                    .nowrap()
                    .dir(Direction::Ltr),
            )
            .child(
                text(up_val)
                    .font(typo::META_MED)
                    .color(if up_cold {
                        theme.amber
                    } else {
                        theme.text_chrome
                    })
                    .nowrap()
                    .dir(Direction::Ltr),
            );
        values = values
            .child(sep_dot(&format!("{key_prefix}-fp1"), theme))
            .child(up_cell);
    }

    row()
        .key(format!("{key_prefix}-fast-paths"))
        .w_full()
        .h(17.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .clip_soft(0.0)
        .child(
            text("Paths")
                .font(typo::MICRO)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(values)
}
