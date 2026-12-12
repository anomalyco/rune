//! Content-ownership exclusivity (`exclusive-ink`) and prerequisite reveal ordering
//! (`premature-reveal`).

use super::recording::seen_eff;
use super::witness::{
    ExclusiveInkSpec, RevealGateSpec, RevealPredicate, in_frame_range, matches_selector,
};
use super::{Finding, GROWING, Recording, Snap, area, on_window, short, user_input_between};

fn is_ancestor(rec: &Recording, anc: usize, mut child: usize) -> bool {
    while let Some(p) = rec.tracks[child].parent {
        if p == anc {
            return true;
        }
        child = p;
    }
    false
}

fn words_on_or_before(rec: &Recording, ti: usize, k: usize) -> Option<&str> {
    let t = &rec.tracks[ti];
    t.words
        .iter()
        .rfind(|(wk, _)| *wk <= k)
        .map(|(_, w)| w.as_str())
        .or(t.text.as_deref())
        .filter(|s| !s.is_empty())
}

fn check_exclusive_spec(rec: &Recording, spec: &ExclusiveInkSpec, out: &mut Vec<Finding>) {
    let size = rec.size;
    let candidates: Vec<usize> = rec
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            spec.owners
                .iter()
                .any(|sel| matches_selector(&t.path, &t.semantic_id, sel))
        })
        .map(|(i, _)| i)
        .collect();

    let mut span_start: Option<(usize, String, String)> = None;
    let mut span_last = 0usize;

    for k in rec.start..rec.frames {
        if !in_frame_range(k, spec.frames) {
            continue;
        }
        let raw_active: Vec<(usize, Snap)> = candidates
            .iter()
            .filter_map(|&ti| {
                let s = rec.tracks[ti].at(k)?;
                (s.effective_op() > spec.legible_alpha && area(&on_window(&s.vis, size)) >= 1.0)
                    .then_some((ti, *s))
            })
            .collect();

        // Keep only outermost active owners so an owner and its own child leaf aren't counted twice.
        let active: Vec<(usize, Snap)> = raw_active
            .iter()
            .copied()
            .filter(|&(ti, _)| {
                !raw_active
                    .iter()
                    .any(|&(oj, _)| oj != ti && is_ancestor(rec, oj, ti))
            })
            .collect();

        let violation = if active.len() >= 2 {
            let coincident = active.windows(2).all(|w| {
                (w[0].1.rect[0] - w[1].1.rect[0]).abs() <= 1.5
                    && (w[0].1.rect[1] - w[1].1.rect[1]).abs() <= 1.5
            });
            let sum_op: f32 = active.iter().map(|(_, s)| s.effective_op()).sum();
            let conserved = (0.75..=1.20).contains(&sum_op);
            !(spec.allow_coincident_crossfade && coincident && conserved)
        } else {
            false
        };

        if violation {
            if span_start.is_none() {
                let owners_desc: Vec<String> = active
                    .iter()
                    .map(|(ti, s)| {
                        format!(
                            "{}@({:.1},{:.1} α={:.3})",
                            short(&rec.tracks[*ti].path),
                            s.rect[0],
                            s.rect[1],
                            s.effective_op(),
                        )
                    })
                    .collect();
                let elem = short(&rec.tracks[active[0].0].path);
                let detail = format!(
                    "token {:?} painted by {} owners: {}",
                    spec.token,
                    active.len(),
                    owners_desc.join(" + "),
                );
                span_start = Some((k, elem, detail));
            }
            span_last = k;
        } else if let Some((fk, elem, base_detail)) = span_start.take() {
            let detail = if span_last > fk {
                format!("{base_detail} (frames {fk}–{span_last})")
            } else {
                base_detail
            };
            out.push(Finding { kind: "exclusive-ink", element: elem, frame: fk, detail });
        }
    }
    if let Some((fk, elem, base_detail)) = span_start.take() {
        let detail = if span_last > fk {
            format!("{base_detail} (frames {fk}–{span_last})")
        } else {
            base_detail
        };
        out.push(Finding { kind: "exclusive-ink", element: elem, frame: fk, detail });
    }

    // Promised landing destination check.
    if let Some((pf, dest_sel)) = &spec.promised_destination
        && *pf < rec.frames
    {
        let source_words = candidates
            .iter()
            .find_map(|&ti| words_on_or_before(rec, ti, *pf));
        let dest_matches: Vec<(usize, Snap)> = rec
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, dest_sel))
            .filter_map(|(ti, t)| {
                let s = t.at(*pf)?;
                (s.effective_op() > spec.legible_alpha && area(&on_window(&s.vis, size)) >= 1.0)
                    .then_some((ti, *s))
            })
            .collect();

        if dest_matches.is_empty() {
            out.push(Finding {
                kind: "exclusive-ink",
                element: short(dest_sel),
                frame: *pf,
                detail: format!(
                    "token {:?} promised destination {:?} absent or below legible alpha {:.2} at frame {pf}",
                    spec.token, dest_sel, spec.legible_alpha,
                ),
            });
        } else if let Some(sw) = source_words {
            let any_token_ok = dest_matches.iter().any(|&(ti, _)| {
                match words_on_or_before(rec, ti, *pf) {
                    None => true,
                    Some(dw) => dw == sw || dw.contains(sw) || sw.contains(dw) || dw.contains(&spec.token),
                }
            });
            if !any_token_ok {
                out.push(Finding {
                    kind: "exclusive-ink",
                    element: short(&rec.tracks[dest_matches[0].0].path),
                    frame: *pf,
                    detail: format!(
                        "token {:?} promised destination {:?} mounted with mismatched text at frame {pf} (expected {:?})",
                        spec.token, dest_sel, sw,
                    ),
                });
            }
        }
    }
}

fn rest_rect_for_segment(rec: &Recording, ti: usize, from_k: usize) -> Option<[f32; 4]> {
    let t = &rec.tracks[ti];
    let mut last_rect = None;
    for &(fk, s) in &t.frames {
        if fk < from_k {
            continue;
        }
        if fk > from_k && user_input_between(rec, fk, fk) {
            break;
        }
        last_rect = Some([s.rect[0] + s.scrolled[0], s.rect[1] + s.scrolled[1], s.rect[2], s.rect[3]]);
    }
    last_rect
}

fn check_reveal_gate(rec: &Recording, gate: &RevealGateSpec, out: &mut Vec<Finding>) {
    let size = rec.size;
    let dep_tracks: Vec<usize> = rec
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, &gate.dependent))
        .map(|(i, _)| i)
        .collect();

    let mut span_start: Option<(usize, String, String)> = None;
    let mut span_last = 0usize;

    for k in rec.start..rec.frames {
        if !in_frame_range(k, gate.frames) {
            continue;
        }
        let Some((dep_ti, dep_snap)) = dep_tracks.iter().find_map(|&ti| {
            let s = rec.tracks[ti].at(k)?;
            (s.effective_op() > gate.alpha_floor && area(&on_window(&s.vis, size)) >= 1.0)
                .then_some((ti, *s))
        }) else {
            if let Some((fk, elem, base)) = span_start.take() {
                let detail = if span_last > fk {
                    format!("{base} (frames {fk}–{span_last})")
                } else {
                    base
                };
                out.push(Finding { kind: "premature-reveal", element: elem, frame: fk, detail });
            }
            continue;
        };

        let mut failed_reason: Option<String> = None;
        for pred in &gate.predicates {
            match pred {
                RevealPredicate::Retired { selector, max_op } => {
                    if let Some((pti, ps)) = rec
                        .tracks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, selector))
                        .find_map(|(pti, t)| {
                            let ps = t.at(k)?;
                            (area(&on_window(&ps.vis, size)) >= 1.0 && ps.effective_op() > *max_op)
                                .then_some((pti, *ps))
                        })
                    {
                        failed_reason = Some(format!(
                            "revealed at eff_op {:.3} while prerequisite {:?} ({}) still had eff_op {:.3} > {:.3}",
                            dep_snap.effective_op(),
                            selector,
                            short(&rec.tracks[pti].path),
                            ps.effective_op(),
                            max_op,
                        ));
                        break;
                    }
                }
                RevealPredicate::AtRest { selector, tol_pt } => {
                    for (pti, pt) in rec.tracks.iter().enumerate() {
                        if !matches_selector(&pt.path, &pt.semantic_id, selector) {
                            continue;
                        }
                        let Some(ps) = pt.at(k) else { continue };
                        if !seen_eff(ps, size) {
                            continue;
                        }
                        let pose_unsettled = pt.pose_at(k).and_then(|pose| {
                            let dh = (pose.target[3] - ps.rect[3]).abs();
                            let dy = (pose.target[1] - ps.rect[1]).abs();
                            let m = dh.max(dy);
                            (m > *tol_pt).then_some(m)
                        });
                        let seg_unsettled = rest_rect_for_segment(rec, pti, k).and_then(|rest| {
                            let cur_own_y = ps.rect[1] + ps.scrolled[1];
                            let dh = (rest[3] - ps.rect[3]).abs();
                            let dy = (rest[1] - cur_own_y).abs();
                            let m = dh.max(dy);
                            ((m > *tol_pt) || (ps.flags & GROWING != 0 && m > *tol_pt)).then_some(m)
                        });
                        if let Some(rem) = pose_unsettled.or(seg_unsettled) {
                            failed_reason = Some(format!(
                                "revealed at eff_op {:.3} while prerequisite {:?} ({}) still had {:.2} pt unpresented motion (> {:.2} pt)",
                                dep_snap.effective_op(),
                                selector,
                                short(&pt.path),
                                rem,
                                tol_pt,
                            ));
                            break;
                        }
                    }
                    if failed_reason.is_some() {
                        break;
                    }
                }
            }
        }

        if let Some(why) = failed_reason {
            if span_start.is_none() {
                span_start = Some((k, short(&rec.tracks[dep_ti].path), why));
            }
            span_last = k;
        } else if let Some((fk, elem, base)) = span_start.take() {
            let detail = if span_last > fk {
                format!("{base} (frames {fk}–{span_last})")
            } else {
                base
            };
            out.push(Finding { kind: "premature-reveal", element: elem, frame: fk, detail });
        }
    }

    if let Some((fk, elem, base)) = span_start.take() {
        let detail = if span_last > fk {
            format!("{base} (frames {fk}–{span_last})")
        } else {
            base
        };
        out.push(Finding { kind: "premature-reveal", element: elem, frame: fk, detail });
    }
}

pub(super) fn check(rec: &Recording, out: &mut Vec<Finding>) {
    for spec in &rec.witnesses.exclusive_ink {
        check_exclusive_spec(rec, spec, out);
    }
    for gate in &rec.witnesses.reveal_gates {
        check_reveal_gate(rec, gate, out);
    }
}