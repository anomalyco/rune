//! Witnessed anchor trajectory and visibility continuity checks: `anchor-break` and
//! `lost-visible-anchor`.
//!
//! Unlike generic heuristics, anchor witnesses are never silenced by `Tx::instant`, `LIVE`,
//! `VIRTUAL`, `rec.loads`, `El::motion_intent`, neighboring inputs, or parent deduplication. Only
//! an explicit [`super::witness::AnchorExemption`] scoped to the exact viewport, event, frame
//! range, and declared displacement can exempt an intentional cut.

use super::painted::meet;
use super::recording::seen_eff;
use super::witness::{AnchorExemption, AnchorWitness, in_frame_range, matches_selector};
use super::{Finding, PoseSample, Recording, ScrollSample, Snap, Track, on_window, rule, short};

fn words_on_or_before(t: &Track, k: usize) -> Option<&str> {
    t.words
        .iter()
        .rfind(|(wk, _)| *wk <= k)
        .map(|(_, w)| w.as_str())
        .or(t.text.as_deref())
        .filter(|s| !s.is_empty())
}

fn find_viewport<'a>(
    rec: &'a Recording,
    k: usize,
    vp_sel: Option<&str>,
    track_path: &str,
) -> Option<&'a ScrollSample> {
    let list = rec.scroll_tracks.get(k)?;
    if let Some(sel) = vp_sel {
        return list.iter().find(|s| matches_selector(&s.path, "", sel));
    }
    list.iter()
        .filter(|s| track_path.starts_with(&s.path))
        .max_by_key(|s| s.path.len())
        .or_else(|| (list.len() == 1).then(|| &list[0]))
}

fn is_exempt(
    rec: &Recording,
    exemptions: &[AnchorExemption],
    vp_path: &str,
    track_path: &str,
    k: usize,
    raw_dy: f32,
) -> bool {
    exemptions.iter().any(|ex| {
        if k < ex.frames.0 || k > ex.frames.1 {
            return false;
        }
        let vp_ok = (!vp_path.is_empty() && matches_selector(vp_path, "", &ex.viewport))
            || matches_selector(track_path, "", &ex.viewport);
        if !vp_ok {
            return false;
        }
        let ev_ok = rec
            .inputs
            .iter()
            .any(|(ik, what)| *ik >= ex.frames.0 && *ik <= k && what.contains(&ex.event))
            || (ex.frames.0..=k).any(|fk| {
                rec.frame_meta
                    .get(fk)
                    .and_then(|m| m.script_step.as_deref())
                    .is_some_and(|s| s.contains(&ex.event))
            });
        if !ev_ok {
            return false;
        }
        ex.expected_dy.is_none_or(|edy| (raw_dy - edy).abs() <= 1.0)
    })
}

#[allow(clippy::too_many_arguments)]
fn predict_axis_step(
    axis: usize,
    prev: &Snap,
    cur: Option<&Snap>,
    prev_prev: Option<&Snap>,
    prev_prev2: Option<&Snap>,
    prev_pose: Option<&PoseSample>,
    cur_pose: Option<&PoseSample>,
    dt: f32,
    direct_input: bool,
) -> f32 {
    if let Some(pp) = prev_pose
        && pp.spring_id != 0
        && pp.velocity[axis].abs() > 1e-3
    {
        if let Some(cp) = cur_pose
            && cp.spring_id != 0
            && cp.transition_epoch == pp.transition_epoch
        {
            return 0.5 * (pp.velocity[axis] + cp.velocity[axis]) * dt;
        }
        return pp.velocity[axis] * dt;
    }
    if direct_input
        && let (Some(c), Some(cp)) = (cur, cur_pose)
        && cp.spring_id != 0
        && cp.velocity[axis].abs() > 1e-3
    {
        let step = c.rect[axis] - prev.rect[axis];
        // Starting from rest (v0 = 0), trapezoidal displacement over [0, dt] is 0.5 * v(dt) * dt;
        // if retargeted from non-zero velocity, v(dt) * dt also bounds it.
        let trap_step = 0.5 * cp.velocity[axis] * dt;
        let euler_step = cp.velocity[axis] * dt;
        if (step - trap_step).abs() <= 0.5 {
            return trap_step;
        }
        if (step - euler_step).abs() <= 0.5 {
            return euler_step;
        }
    }
    if let Some(p0) = prev_prev {
        let prev_step = prev.rect[axis] - p0.rect[axis];
        if prev_step.abs() >= 0.15 {
            if let Some(c) = cur {
                let cur_step = c.rect[axis] - prev.rect[axis];
                if cur_step.abs() >= 0.05
                    && cur_step.signum() == prev_step.signum()
                    && (cur_step - prev_step).abs() <= 0.45 * prev_step.abs().max(1.0)
                {
                    return cur_step;
                }
            }
            let multi_frame_glide = prev_prev2.is_some_and(|pp0| {
                let step0 = p0.rect[axis] - pp0.rect[axis];
                step0.signum() == prev_step.signum()
                    && step0.abs() >= 0.2 * prev_step.abs()
                    && step0.abs() <= 2.5 * prev_step.abs()
            });
            if multi_frame_glide {
                return prev_step * 0.92;
            }
        }
    }
    0.0
}

fn find_successor(
    rec: &Recording,
    w: &AnchorWitness,
    ti: usize,
    prev: &Snap,
    k: usize,
) -> Option<usize> {
    let size = rec.size;
    let old_t = &rec.tracks[ti];
    let old_words = words_on_or_before(old_t, k - 1);
    rec.tracks
        .iter()
        .enumerate()
        .filter(|&(tj, cand)| {
            if tj == ti {
                return false;
            }
            let Some(cs) = cand.at(k) else { return false };
            if !seen_eff(cs, size) {
                return false;
            }
            if cand.at(k - 1).is_some_and(|ps| seen_eff(ps, size)) {
                return false;
            }
            let same_words =
                old_words.is_some() && words_on_or_before(cand, k) == old_words;
            let same_sem =
                !old_t.semantic_id.is_empty() && cand.semantic_id == old_t.semantic_id;
            let same_sel = matches_selector(&cand.path, &cand.semantic_id, &w.selector)
                && (cs.rect[2] - prev.rect[2]).abs() <= 2.0
                && (cs.rect[3] - prev.rect[3]).abs() <= 2.0;
            same_words || same_sem || same_sel
        })
        .min_by(|(_, a), (_, b)| {
            let da = (a.at(k).unwrap().rect[1] - prev.rect[1]).abs();
            let db = (b.at(k).unwrap().rect[1] - prev.rect[1]).abs();
            da.total_cmp(&db)
        })
        .map(|(tj, _)| tj)
}

pub(super) fn check(rec: &Recording, out: &mut Vec<Finding>) {
    if rec.witnesses.anchors.is_empty() || rec.frames < 2 {
        return;
    }
    let size = rec.size;
    let break_tol = rule("anchor-break");
    let lost_px_tol = rule("lost-visible-anchor");

    for w in &rec.witnesses.anchors {
        let matching: Vec<usize> = rec
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &w.selector))
            .map(|(i, _)| i)
            .collect();

        for ti in matching {
            let t = &rec.tracks[ti];
            for &(prev_k, prev) in &t.frames {
                let k = prev_k + 1;
                if k >= rec.frames || k <= rec.start || !in_frame_range(k, w.frames) {
                    continue;
                }
                if !seen_eff(&prev, size) {
                    continue;
                }
                let direct_cur = t.at(k).copied();
                let direct_live = direct_cur.is_some_and(|s| seen_eff(&s, size));
                let (cur_ti, cur_opt) = if direct_live {
                    (ti, direct_cur)
                } else if let Some(succ) = find_successor(rec, w, ti, &prev, k) {
                    (succ, rec.tracks[succ].at(k).copied())
                } else {
                    (ti, direct_cur)
                };

                let prev_prev = prev_k.checked_sub(1).and_then(|pk| t.at(pk));
                let prev_prev2 = prev_k.checked_sub(2).and_then(|pk| t.at(pk));
                let prev_pose = t.pose_at(prev_k);
                let cur_pose = rec.tracks[cur_ti].pose_at(k);
                let dt = rec.dt_at(k) as f32;
                let direct_input = super::user_input_between(rec, k, k);

                let vp_prev = find_viewport(rec, prev_k, w.viewport.as_deref(), &t.path);
                let vp_cur = find_viewport(rec, k, w.viewport.as_deref(), &rec.tracks[cur_ti].path);
                let vp_path = vp_cur.or(vp_prev).map_or("", |s| s.path.as_str());

                let d_applied_scroll = match (vp_prev, vp_cur) {
                    (Some(a), Some(b)) => b.offset_y - a.offset_y,
                    _ => cur_opt.map_or(0.0, |c| c.scrolled[1] - prev.scrolled[1]),
                };
                let input_dy = vp_cur.map_or(0.0, |v| v.input_delta_y);

                let spring_dx = predict_axis_step(
                    0, &prev, cur_opt.as_ref(), prev_prev, prev_prev2, prev_pose, cur_pose, dt, direct_input,
                );
                let spring_dy = predict_axis_step(
                    1, &prev, cur_opt.as_ref(), prev_prev, prev_prev2, prev_pose, cur_pose, dt, direct_input,
                );

                let sticky_clamped = prev.stuck.abs() > 0.01
                    && cur_opt.is_some_and(|c| c.stuck.abs() > 0.01);
                let camera_dy = if sticky_clamped {
                    0.0
                } else if input_dy.abs() > 0.01 {
                    -input_dy
                } else if let (Some(va), Some(vb)) = (vp_prev, vp_cur)
                    && va.pinned
                    && vb.pinned
                    && d_applied_scroll.abs() > 0.01
                    && cur_opt.is_some_and(|c| {
                        ((c.rect[1] - prev.rect[1]) + d_applied_scroll - spring_dy).abs() <= 0.5
                    })
                {
                    -d_applied_scroll
                } else {
                    0.0
                };

                let pred_x = prev.rect[0] + spring_dx;
                let pred_y = prev.rect[1] + spring_dy + camera_dy;

                // Check visibility survival first when the anchor became clipped-out or unmounted.
                let cur_live = cur_opt.is_some_and(|c| seen_eff(&c, size));
                if !cur_live {
                    let raw_dy_for_ex = cur_opt.map_or(0.0, |c| c.rect[1] - prev.rect[1]);
                    if is_exempt(rec, &rec.witnesses.anchor_exemptions, vp_path, &t.path, k, raw_dy_for_ex) {
                        continue;
                    }
                    let ink = prev.unclipped_ink();
                    let expected_ink = [
                        ink[0] + (pred_x - prev.rect[0]),
                        ink[1] + (pred_y - prev.rect[1]),
                        ink[2],
                        ink[3],
                    ];
                    let clip_box = vp_cur
                        .filter(|v| v.viewport_rect[2] > 0.0 && v.viewport_rect[3] > 0.0)
                        .map_or_else(
                            || on_window(&prev.ancestor_clip(size), size),
                            |v| on_window(&v.viewport_rect, size),
                        );
                    let expected_vis = on_window(&meet(&expected_ink, &clip_box), size);
                    let scale = rec.scale_at(k);
                    let exp_w_px = expected_vis[2] * scale;
                    let exp_h_px = expected_vis[3] * scale;
                    if exp_w_px >= 1.0 && exp_h_px >= 1.0 && exp_w_px * exp_h_px >= lost_px_tol {
                        let state_desc = match cur_opt {
                            Some(c) => format!(
                                "clipped to {:.2}×{:.2} pt at y={:.3} (Δscreen={:+.3}, Δscreen+Δscroll={:+.3}, eff_op={:.3})",
                                c.vis[2],
                                c.vis[3],
                                c.rect[1],
                                c.rect[1] - prev.rect[1],
                                (c.rect[1] - prev.rect[1]) + d_applied_scroll,
                                c.effective_op(),
                            ),
                            None => format!(
                                "unmounted (last live y={:.3}, Δscroll={:+.3})",
                                prev.rect[1], d_applied_scroll
                            ),
                        };
                        out.push(Finding {
                            kind: "lost-visible-anchor",
                            element: short(&t.path),
                            frame: k,
                            detail: format!(
                                "witness {:?}: {state_desc} while expected visible rect [{:.2},{:.2},{:.2},{:.2}] held {:.1}×{:.1} device px of ink",
                                w.label,
                                expected_vis[0],
                                expected_vis[1],
                                expected_vis[2],
                                expected_vis[3],
                                exp_w_px,
                                exp_h_px,
                            ),
                        });
                    }
                }

                // Trajectory residual check (runs even if `cur` became zero-clipped on frame `k`,
                // catching +590.46 pt prepend tears that clip to 0 on the same frame).
                if let Some(cur) = cur_opt {
                    let raw_dy = cur.rect[1] - prev.rect[1];
                    if is_exempt(rec, &rec.witnesses.anchor_exemptions, vp_path, &t.path, k, raw_dy) {
                        continue;
                    }
                    let res_x = cur.rect[0] - pred_x;
                    let res_y = cur.rect[1] - pred_y;
                    if res_y.abs().max(res_x.abs()) > break_tol {
                        let content_dy = raw_dy + d_applied_scroll;
                        out.push(Finding {
                            kind: "anchor-break",
                            element: short(&rec.tracks[cur_ti].path),
                            frame: k,
                            detail: format!(
                                "witness {:?}: y {:.3} → {:.3} (Δscreen={:+.3} pt, Δscreen+Δscroll={:+.3} pt, predicted {:+.3} pt, residual {:+.3} pt, rx={:+.3} pt)",
                                w.label,
                                prev.rect[1],
                                cur.rect[1],
                                raw_dy,
                                content_dy,
                                pred_y - prev.rect[1],
                                res_y,
                                res_x,
                            ),
                        });
                    }
                }
            }
        }
    }
}