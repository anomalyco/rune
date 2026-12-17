//! Sub-threshold opacity continuity, clip/rekey blackouts, and monotonic exit-clip invariants:
//! `exit-resurrection`, `alpha-kick`, and `ink-gap`.

use std::collections::HashSet;

use super::painted::meet;
use super::witness::{AlphaWitness, in_frame_range, matches_selector};
use super::{EXITING, Finding, INK, Recording, Snap, Track, area, on_window, rule, short, user_input_between};

fn has_own_cut(t: &Track, k: usize) -> bool {
    t.paint_at(k)
        .is_some_and(|p| p.own_intent & crate::MotionIntent::CUT.bits() != 0)
}

fn check_exit_resurrection_track(
    rec: &Recording,
    t: &Track,
    range: Option<(usize, usize)>,
    universal_only: bool,
    out: &mut Vec<Finding>,
) {
    let size = rec.size;
    let tol = rule("exit-resurrection");
    let fs = &t.frames;
    if fs.len() < 3 {
        return;
    }
    let mut closing = false;
    let mut peak_vis_h = 0.0_f32;
    let mut min_vis_h = f32::INFINITY;

    for j in 0..fs.len() {
        let (k, s) = (fs[j].0, &fs[j].1);
        if j > 0 && k != fs[j - 1].0 + 1 {
            closing = false;
            peak_vis_h = 0.0;
            min_vis_h = f32::INFINITY;
        }
        let vis = on_window(&s.vis, size);
        let eff = s.effective_op();
        let is_exiting = s.flags & EXITING != 0;

        if user_input_between(rec, k, k) && !is_exiting {
            closing = false;
            peak_vis_h = vis[3];
            min_vis_h = vis[3];
            continue;
        }

        if is_exiting || !universal_only {
            if !closing {
                peak_vis_h = peak_vis_h.max(vis[3]);
                if (is_exiting && vis[3] + 1.0 < peak_vis_h)
                    || (!universal_only && peak_vis_h >= 4.0 && vis[3] + 2.0 < peak_vis_h)
                {
                    closing = true;
                    min_vis_h = vis[3];
                }
            } else {
                // Even descendants fainter than `rule("faint")` (0.25) are checked down to 1/255.
                if k > rec.start
                    && in_frame_range(k, range)
                    && eff > 1.0 / 255.0
                    && vis[3] - min_vis_h > tol
                    && !user_input_between(rec, k.saturating_sub(1), k)
                {
                    out.push(Finding {
                        kind: "exit-resurrection",
                        element: short(&t.path),
                        frame: k,
                        detail: format!(
                            "closing visible clip height resurrected {:.2} → {:.2} pt (+{:.2} pt) at eff_op {:.3}",
                            min_vis_h,
                            vis[3],
                            vis[3] - min_vis_h,
                            eff,
                        ),
                    });
                    min_vis_h = vis[3];
                } else {
                    min_vis_h = min_vis_h.min(vis[3]);
                }
            }
        } else {
            closing = false;
            peak_vis_h = vis[3];
            min_vis_h = vis[3];
        }
    }
}

fn check_alpha_witness(rec: &Recording, w: &AlphaWitness, out: &mut Vec<Finding>) {
    let size = rec.size;
    let alpha_tol = rule("alpha-kick").max(1.0 / 255.0);
    let clip_tol = rule("ink-gap");

    let matching: Vec<usize> = rec
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &w.selector))
        .map(|(i, _)| i)
        .collect();

    // 1. Per-track `alpha-kick` & clip-edge `ink-gap`.
    for &ti in &matching {
        let t = &rec.tracks[ti];
        let fs = &t.frames;
        for j in 1..fs.len() {
            let (k_prev, k) = (fs[j - 1].0, fs[j].0);
            if k != k_prev + 1 || k <= rec.start || !in_frame_range(k, w.frames) {
                continue;
            }
            if has_own_cut(t, k) || user_input_between(rec, k_prev, k) {
                continue;
            }
            let (prev, cur) = (&fs[j - 1].1, &fs[j].1);
            let (op_prev, op_cur) = (prev.effective_op(), cur.effective_op());
            let vis_prev = on_window(&prev.vis, size);
            let vis_cur = on_window(&cur.vis, size);
            let has_area = area(&vis_prev).max(area(&vis_cur)) >= 4.0;
            let paints_ink = (prev.flags | cur.flags) & INK != 0 || t.paint.is_empty();
            if !has_area || !paints_ink {
                continue;
            }

            let step = op_cur - op_prev;

            // Curve prediction on an active fade whose target hasn't intentionally retargeted.
            let mut curve_kicked = false;
            if let Some(pp) = t.pose_at(k_prev)
                && !pp.target_op.is_nan()
                && pp.vel_op.abs() > 1e-3
            {
                let target_same = t.pose_at(k).is_none_or(|cp| {
                    cp.target_op.is_nan() || (cp.target_op - pp.target_op).abs() < 1e-3
                });
                if target_same {
                    let dt = rec.dt_at(k) as f32;
                    let raw_pred = op_prev + pp.vel_op * dt;
                    let pred = if pp.target_op >= op_prev {
                        raw_pred.min(pp.target_op)
                    } else {
                        raw_pred.max(pp.target_op)
                    };
                    let res = op_cur - pred;
                    if res.abs() > alpha_tol {
                        out.push(Finding {
                            kind: "alpha-kick",
                            element: short(&t.path),
                            frame: k,
                            detail: format!(
                                "eff_op {:.4} → {:.4} departed from active fade curve {:.4} by {:+.4} (target {:.3})",
                                op_prev, op_cur, pred, res, pp.target_op,
                            ),
                        });
                        curve_kicked = true;
                    }
                }
            }

            if !curve_kicked
                && j >= 2
                && fs[j - 1].0 == fs[j - 2].0 + 1
            {
                let op_prev2 = fs[j - 2].1.effective_op();
                let d_prev = op_prev - op_prev2;
                // Active smooth fade before `k` (step between 0.0015 and 0.25).
                if d_prev.abs() >= 0.0015 && d_prev.abs() < 0.25 {
                    let ratio = if j >= 3 && fs[j - 2].0 == fs[j - 3].0 + 1 {
                        let d_prev2 = op_prev2 - fs[j - 3].1.effective_op();
                        if d_prev2.signum() == d_prev.signum() && d_prev2.abs() >= d_prev.abs() && d_prev2.abs() > 1e-4 {
                            (d_prev / d_prev2).clamp(0.5, 1.0)
                        } else {
                            0.92
                        }
                    } else {
                        0.92
                    };
                    let pred = (op_prev + d_prev * ratio).clamp(0.0, 1.0);
                    let res = op_cur - pred;
                    // Catch early rest-slot clears (.939 -> 1.0 = +.054, .971 -> 1.0 = +.025, .896 -> 1.0 = +.091)
                    // and sudden drops off an active fade curve.
                    if res.abs() > alpha_tol && (step.abs() > d_prev.abs() * 1.8 || step * d_prev < -alpha_tol) {
                        out.push(Finding {
                            kind: "alpha-kick",
                            element: short(&t.path),
                            frame: k,
                            detail: format!(
                                "eff_op {:.4} → {:.4} (Δ={:+.4}) stepped off active fade trajectory {:.4} (prev Δ={:+.4}, residual {:+.4})",
                                op_prev, op_cur, step, pred, d_prev, res,
                            ),
                        });
                        curve_kicked = true;
                    }
                }
            }

            // Unexpected >= 0.25 one-frame step (catching 0.25..0.50 jumps below generic `fade-snap`).
            if !curve_kicked && step.abs() >= 0.25 {
                let is_gap_drop = op_prev >= 0.25
                    && op_cur <= 0.05
                    && (j + 1..fs.len().min(j + 30)).any(|m| fs[m].1.effective_op() >= 0.15);
                if !is_gap_drop {
                    out.push(Finding {
                        kind: "alpha-kick",
                        element: short(&t.path),
                        frame: k,
                        detail: format!(
                            "eff_op {:.4} → {:.4} ({:+.4}) stepped >= 0.25 in one frame without layer MotionIntent::CUT",
                            op_prev, op_cur, step,
                        ),
                    });
                }
            }

            // Residual clip-edge jump > 2 pt while visible (`ink-gap`).
            if op_prev > 0.05 && op_cur > 0.05 && area(&vis_prev) >= 1.0 && area(&vis_cur) >= 1.0 {
                let margins = |s: &Snap, v: &[f32; 4]| {
                    [
                        (v[0] - s.rect[0]).max(0.0),
                        (v[1] - s.rect[1]).max(0.0),
                        ((s.rect[0] + s.rect[2]) - (v[0] + v[2])).max(0.0),
                        ((s.rect[1] + s.rect[3]) - (v[1] + v[3])).max(0.0),
                    ]
                };
                let m_prev = margins(prev, &vis_prev);
                let m_cur = margins(cur, &vis_cur);
                let prev_margin_step = (j >= 2 && fs[j - 1].0 == fs[j - 2].0 + 1).then(|| {
                    let vp2 = on_window(&fs[j - 2].1.vis, size);
                    let mp2 = margins(&fs[j - 2].1, &vp2);
                    std::array::from_fn::<f32, 4, _>(|ax| m_prev[ax] - mp2[ax])
                });
                for ax in 0..4 {
                    let dm = m_cur[ax] - m_prev[ax];
                    let expected_dm = prev_margin_step.map_or(0.0, |pms| pms[ax]);
                    let res_dm = dm - expected_dm;
                    let ink_prev = area(&meet(&prev.unclipped_ink(), &vis_prev));
                    let ink_cur = area(&meet(&cur.unclipped_ink(), &vis_cur));
                    if res_dm.abs() > clip_tol && (ink_cur - ink_prev).abs() > 1.0 {
                        const SIDES: [&str; 4] = ["left", "top", "right", "bottom"];
                        out.push(Finding {
                            kind: "ink-gap",
                            element: short(&t.path),
                            frame: k,
                            detail: format!(
                                "{} clip inset stepped {:.2} → {:.2} pt (residual {:+.2} pt > {clip_tol:.1} pt)",
                                SIDES[ax], m_prev[ax], m_cur[ax], res_dm,
                            ),
                        });
                        break;
                    }
                }
            }
        }
    }

    // 2. Group/rekey visible → near-zero/absent → recovery blackout check (`ink-gap`), catching
    // unkeyed sibling index shifts (`1.0 → 0.014 → fade in`) across one or more matching tracks.
    if !matching.is_empty() && rec.frames >= 3 {
        let max_eff_at = |k: usize| -> (f32, Option<usize>) {
            let mut best = (0.0_f32, None);
            for &ti in &matching {
                if let Some(s) = rec.tracks[ti].at(k)
                    && area(&on_window(&s.vis, size)) >= 1.0
                    && s.effective_op() > best.0
                {
                    best = (s.effective_op(), Some(ti));
                }
            }
            best
        };
        let horizon = ((0.5 * super::safe_hz(rec.hz)).round() as usize).clamp(4, 90);
        let mut k = rec.start.max(1);
        while k + 1 < rec.frames {
            if !in_frame_range(k, w.frames) || user_input_between(rec, k - 1, k) {
                k += 1;
                continue;
            }
            let (prev_max, prev_owner) = max_eff_at(k - 1);
            let (cur_max, cur_owner) = max_eff_at(k);
            let cut_exempt = cur_owner
                .or(prev_owner)
                .is_some_and(|ti| has_own_cut(&rec.tracks[ti], k));
            if !cut_exempt && prev_max >= 0.25 && cur_max <= 0.05 {
                let end_k = k.saturating_add(horizon).min(rec.frames - 1);
                if let Some(recov_k) = (k + 1..=end_k).find(|&rk| max_eff_at(rk).0 >= 0.15) {
                    let who = cur_owner
                        .or(prev_owner)
                        .map_or_else(|| w.selector.clone(), |ti| short(&rec.tracks[ti].path));
                    out.push(Finding {
                        kind: "ink-gap",
                        element: who,
                        frame: k,
                        detail: format!(
                            "visible ink dropped {:.3} → {:.3} at frame {k} before recovering to {:.3} by frame {recov_k}",
                            prev_max,
                            cur_max,
                            max_eff_at(recov_k).0,
                        ),
                    });
                    k = recov_k + 1;
                    continue;
                }
            }
            k += 1;
        }
    }
}

#[doc(hidden)] pub fn check(rec: &Recording, out: &mut Vec<Finding>) {
    let mut watched_tracks = HashSet::new();
    for w in &rec.witnesses.alphas {
        for (i, t) in rec.tracks.iter().enumerate() {
            if matches_selector(&t.path, &t.semantic_id, &w.selector) {
                watched_tracks.insert(i);
                check_exit_resurrection_track(rec, t, w.frames, false, out);
            }
        }
        check_alpha_witness(rec, w, out);
    }

    // Universal monotonic exit-clip guard on `EXITING` subtrees (e.g. clip height 1.04 → 24.0 pt).
    for (i, t) in rec.tracks.iter().enumerate() {
        if !watched_tracks.contains(&i) && t.frames.iter().any(|(_, s)| s.flags & EXITING != 0) {
            check_exit_resurrection_track(rec, t, None, true, out);
        }
    }
}
