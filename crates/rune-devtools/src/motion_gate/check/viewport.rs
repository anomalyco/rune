//! Post-keep scroll viewport and scrollbar thumb projection invariants: `viewport-phase` and
//! `thumb-phase`.

use super::recording::seen_eff;
use super::witness::{ViewportWitness, in_frame_range, matches_selector};
use super::{Finding, Recording, ScrollSample, rule, short, user_input_between};

/// Canonical vertical thumb `(local_top_pt, length_pt)` matching `rune-present` / `rune-kit`
/// conventions (`min_thumb_pt`, whole-device-pixel rounding/truncation + sub-pixel non-zero nudge).
fn project_vertical_thumb(
    shown_h: f32,
    max_y: f32,
    offset_y: f32,
    track_len: f32,
    min_thumb_pt: f32,
    dp: f32,
) -> (f32, f32) {
    if dp > 0.0 {
        let track = (track_len * dp).round();
        let len = (track * shown_h / (shown_h + max_y).max(1.0))
            .round()
            .max((min_thumb_pt * dp).round())
            .min(track);
        let pos = if max_y > 0.0 {
            (track - len) * (offset_y / max_y).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pos = if pos > 0.0 && pos < 1.0 { 1.0 } else { pos.trunc() };
        return (pos / dp, len / dp);
    }
    let len = (track_len * shown_h / (shown_h + max_y).max(1.0))
        .max(min_thumb_pt)
        .min(track_len);
    let top = if max_y > 0.0 {
        (track_len - len) * (offset_y / max_y).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (top, len)
}

fn find_track_rect(rec: &Recording, k: usize, sel: Option<&str>) -> Option<[f32; 4]> {
    let sel = sel?;
    rec.tracks
        .iter()
        .find(|t| matches_selector(&t.path, &t.semantic_id, sel))
        .and_then(|t| t.at(k))
        .filter(|s| seen_eff(s, rec.size))
        .map(|s| s.rect)
}

fn check_one_viewport(rec: &Recording, w: &ViewportWitness, out: &mut Vec<Finding>) {
    let vp_tol = rule("viewport-phase");
    let thumb_px_tol = rule("thumb-phase");

    for k in rec.start..rec.frames.min(rec.scroll_tracks.len()) {
        if !in_frame_range(k, w.frames) {
            continue;
        }
        let Some(cur) = rec.scroll_tracks[k]
            .iter()
            .find(|s| matches_selector(&s.path, "", &w.viewport))
        else {
            continue;
        };
        let prev: Option<&ScrollSample> = k
            .checked_sub(1)
            .and_then(|pk| rec.scroll_tracks.get(pk))
            .and_then(|row| row.iter().find(|s| s.path == cur.path));
        let prev2: Option<&ScrollSample> = k
            .checked_sub(2)
            .and_then(|pk| rec.scroll_tracks.get(pk))
            .and_then(|row| row.iter().find(|s| s.path == cur.path));

        // 1. Pinned position residual (applied == max_y + slack_y, raw == max_y).
        if cur.pinned && !cur.user_scrolling && k > rec.start {
            let expected_applied = cur.max_y + cur.slack_y;
            let res_applied = cur.offset_y - expected_applied;
            if res_applied.abs() > vp_tol {
                out.push(Finding {
                    kind: "viewport-phase",
                    element: short(&cur.path),
                    frame: k,
                    detail: format!(
                        "pinned applied offset {:.3} deviated from max+slack {:.3} (max={:.3}, slack={:.3}, raw={:.3}) by {:+.3} pt",
                        cur.offset_y, expected_applied, cur.max_y, cur.slack_y, cur.raw_offset_y, res_applied,
                    ),
                });
            }
        } else if !cur.pinned
            && k > rec.start
            && let Some(p) = prev
        {
            let d_off = cur.offset_y - p.offset_y;
            let d_max = cur.max_y - p.max_y;
            let has_keep_or_extent = cur.committed_keep_y.abs() > 0.01
                || (!cur.user_scrolling && cur.input_delta_y.abs() <= 0.01 && d_max.abs() > 0.01);
            if has_keep_or_extent && !user_input_between(rec, k, k) {
                // A shrinking extent can move a detached reader to the new end without a keep.
                let expected = (p.offset_y + cur.input_delta_y + cur.committed_keep_y)
                    .clamp(0.0, cur.max_y.max(0.0));
                let expected_d_off = expected - p.offset_y;
                let residual = d_off - expected_d_off;
                if residual.abs() > vp_tol {
                    out.push(Finding {
                        kind: "viewport-phase",
                        element: short(&cur.path),
                        frame: k,
                        detail: format!(
                            "unpinned Δoffset {:+.3} pt deviated from clamped input+keep {:+.3} pt (in={:+.3}, keep={:+.3}, Δmax={:+.3}) by {:+.3} pt",
                            d_off, expected_d_off, cur.input_delta_y, cur.committed_keep_y, d_max, residual,
                        ),
                    });
                }
            }

            // Sign flip without input or extent target reversal.
            if let Some(p2) = prev2
                && !cur.user_scrolling
                && cur.input_delta_y.abs() <= 0.01
                && !user_input_between(rec, k - 1, k)
            {
                let d_prev = p.offset_y - p2.offset_y;
                if d_prev.abs() > 0.25
                    && d_off.abs() > 0.25
                    && d_prev.signum() != d_off.signum()
                    && (d_max.abs() <= 0.05 || d_max.signum() != d_off.signum())
                {
                    out.push(Finding {
                        kind: "viewport-phase",
                        element: short(&cur.path),
                        frame: k,
                        detail: format!(
                            "applied offset Δy flipped sign {:+.3} → {:+.3} pt without input (offset {:.3} → {:.3} → {:.3})",
                            d_prev, d_off, p2.offset_y, p.offset_y, cur.offset_y,
                        ),
                    });
                }
            }
        }

        // 2. Final post-keep scrollbar thumb projection check (`thumb-phase`).
        let thumb_rect = find_track_rect(rec, k, w.thumb.as_deref()).or(cur.painted_thumb);
        let rail_rect = find_track_rect(rec, k, w.track.as_deref())
            .or(cur.painted_track)
            .or_else(|| (cur.viewport_rect[3] > 0.0).then_some(cur.viewport_rect));
        let (Some(th), Some(rail)) = (thumb_rect, rail_rect) else {
            continue;
        };
        let shown_h = if cur.viewport_h > 0.0 { cur.viewport_h } else { rail[3] };
        if cur.max_y <= 0.5 || rail[3] <= 0.0 || shown_h <= 0.0 {
            continue;
        }
        let scale = rec.scale_at(k);
        let (min_thumb, dp, clear_border) = cur.thumb_spec.unwrap_or((
            w.min_thumb_pt,
            if w.snap_device_pixels { scale } else { 0.0 },
            w.clear_border_pt,
        ));
        let final_off = cur.offset_y.clamp(0.0, cur.max_y);
        let (raw_local_top, raw_len) =
            project_vertical_thumb(shown_h, cur.max_y, final_off, rail[3], min_thumb, dp);
        let exp_local_top = raw_local_top + clear_border;
        let exp_len = (raw_len - 2.0 * clear_border).max(0.0);
        let exp_top = rail[1] + exp_local_top;
        let exp_bot = exp_top + exp_len;

        // Also compute top projected with the thumb's current drawn length (so a smooth thumb-length
        // glide only passes if its position ratio matches `final_off / cur.max_y`, never a stale pre-keep offset).
        let cur_len = th[3];
        let cur_raw_len = cur_len + 2.0 * clear_border;
        let ratio_top = rail[1]
            + clear_border
            + (rail[3] - cur_raw_len).max(0.0) * (final_off / cur.max_y).clamp(0.0, 1.0);
        let top_err_px = (th[1] - exp_top).abs().min((th[1] - ratio_top).abs()) * scale;
        let bot_err_px = ((th[1] + th[3]) - exp_bot).abs() * scale;
        let len_err_px = (cur_len - exp_len).abs() * scale;

        // Fail if top positioning for the post-keep ratio exceeds 1 device px, OR if length isn't
        // gliding smoothly and bottom/length exceeds 1 device px.
        let prev_thumb = k
            .checked_sub(1)
            .and_then(|pk| find_track_rect(rec, pk, w.thumb.as_deref()).or_else(|| prev.and_then(|p| p.painted_thumb)));
        let length_gliding = prev_thumb.is_some_and(|pth| {
            let prev_diff = exp_len - pth[3];
            let cur_diff = exp_len - cur_len;
            prev_diff.abs() > 0.5
                && cur_diff.abs() < prev_diff.abs()
                && cur_diff.signum() == prev_diff.signum()
        });

        let err_px = if length_gliding {
            top_err_px
        } else {
            top_err_px.max(bot_err_px).max(len_err_px)
        };
        if err_px > thumb_px_tol + 1e-3 {
            out.push(Finding {
                kind: "thumb-phase",
                element: short(w.thumb.as_deref().unwrap_or(&cur.path)),
                frame: k,
                detail: format!(
                    "painted thumb y={:.3} h={:.3} deviated by {:.2} device px from post-keep projection y={:.3} h={:.3} (offset={:.3}, max={:.3}, keep={:+.3})",
                    th[1], th[3], err_px, exp_top, exp_len, cur.offset_y, cur.max_y, cur.committed_keep_y,
                ),
            });
        }
    }
}

#[doc(hidden)] pub fn check(rec: &Recording, out: &mut Vec<Finding>) {
    for w in &rec.witnesses.viewports {
        check_one_viewport(rec, w, out);
    }
}
