//! Content ownership (`exclusive-ink`), continuity across owners (`ink-gap`, `handoff-jump`)
//! and prerequisite reveal ordering (`premature-reveal`).

use super::painted::meet;
use super::recording::seen_eff;
use super::witness::{
    ExclusiveInkSpec, RevealGateSpec, RevealPredicate, in_frame_range, matches_selector,
};
use super::{
    EXITING, Finding, FindingSpan, GROWING, Recording, Snap, area, on_window, rule, short,
    user_input_between,
};

fn is_ancestor(rec: &Recording, anc: usize, mut child: usize) -> bool {
    let mut hops = 0usize;
    while let Some(p) = rec.tracks[child].parent {
        if p == anc {
            return true;
        }
        if p >= rec.tracks.len() || hops >= rec.tracks.len() {
            break;
        }
        child = p;
        hops += 1;
    }
    false
}

fn legible(spec: &ExclusiveInkSpec, s: &Snap, size: (f32, f32)) -> bool {
    let mut visible = on_window(&s.vis, size);
    if spec.continuous {
        // A sliver of padding can survive after the last of the text was clipped.
        visible = meet(&visible, &s.unclipped_ink());
        if !s.clip[0].is_nan() {
            visible = meet(&visible, &s.clip);
        }
    }
    s.effective_op() > spec.legible_alpha && area(&visible) >= 1.0
}

fn check_handoff(
    rec: &Recording,
    spec: &ExclusiveInkSpec,
    (last, from): (usize, usize),
    (k, to): (usize, usize),
    out: &mut Vec<Finding>,
) {
    // A single owner scrolling out of view and back isn't a handoff.
    if from == to {
        return;
    }
    let (src, dst) = (&rec.tracks[from], &rec.tracks[to]);
    let first_missing = spec.frames.map_or(last + 1, |(first, _)| first.max(last + 1));
    if first_missing < k {
        out.push(Finding {
            kind: "ink-gap",
            element: short(&src.path),
            frame: first_missing,
            detail: format!(
                "token {:?} had no visible owner for {} frame(s) between {} @{last} and {} @{k}",
                spec.token, k - last - 1, src.path, dst.path,
            ),
        });
    }
    let (Some(a), Some(b)) = (src.at(last), dst.at(k)) else { return };
    let tol = rule("handoff-jump");
    // Use the original ink origin, never the moving edge of a partial clip.
    let origin = |s: &Snap| s.raw_ink.unwrap_or(s.rect);
    let (start, end) = (origin(a), origin(b));
    // A compensated keep can change content coordinates without moving the anchor on screen.
    if (end[0] - start[0]).abs().max((end[1] - start[1]).abs()) <= tol {
        return;
    }

    // Compare screen positions in the nearest shared frame. The new owner's
    // scroll offset can be unrelated to the old one's and is not evidence of motion.
    let mut parent = src.parent;
    while let Some(i) = parent {
        let t = &rec.tracks[i];
        if is_ancestor(rec, i, to) && t.at(last).is_some() && t.at(k).is_some() {
            break;
        }
        parent = t.parent;
    }
    let local = |frame, s: &Snap| {
        let p = parent.and_then(|i| rec.tracks[i].at(frame));
        let ink = origin(s);
        [0, 1].map(|axis| ink[axis] - p.map_or(0.0, |p| p.rect[axis]))
    };
    let [x, y] = local(last, a);
    let [nx, ny] = local(k, b);
    let (dx, dy) = (nx - x, ny - y);
    if dx.abs().max(dy.abs()) <= tol {
        return;
    }
    // A user scroll can move content in one tick. A scroll reset on a commit cannot.
    if k == last + 1 && user_input_between(rec, last, k)
        && (0..2).all(|axis| (end[axis] - start[axis] + b.scrolled[axis] - a.scrolled[axis]).abs() <= tol)
    {
        return;
    }
    // A moving anchor can coast through a brief gap, not a prolonged blackout.
    if k - last <= 4 && last > rec.start
        && let Some(before) = src.at(last - 1).filter(|s| legible(spec, s, rec.size))
        && parent.is_none_or(|i| rec.tracks[i].at(last - 1).is_some())
    {
        let [px, py] = local(last - 1, before);
        let elapsed: f64 = (last + 1..=k).map(|f| rec.dt_at(f)).sum();
        let dt = (elapsed / rec.dt_at(last)) as f32;
        if (dx - (x - px) * dt).abs().max((dy - (y - py) * dt).abs()) <= tol {
            return;
        }
    }
    out.push(Finding {
        kind: "handoff-jump",
        element: short(&dst.path),
        frame: k,
        detail: format!(
            "token {:?}: {} ({:.2},{:.2}) → {} ({:.2},{:.2}), relative step ({dx:+.2},{dy:+.2}) pt",
            spec.token, src.path, start[0], start[1], dst.path, end[0], end[1],
        ),
    });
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

    let mut span = FindingSpan::default();
    let mut previous = None;
    let first = spec.frames.map_or(rec.start, |(start, _)| start);
    let promise = spec.promised_destination.as_ref().filter(|(pf, _)| *pf < rec.frames);
    // A suffix can match both ends. Identify the actual landing tracks once.
    let mut destinations = Vec::new();
    if let Some((pf, selector)) = promise {
        for (ti, t) in rec.tracks.iter().enumerate() {
            if matches_selector(&t.path, &t.semantic_id, selector)
                && t.at(*pf).is_some_and(|s| legible(spec, s, size))
            {
                destinations.push(ti);
            }
        }
    }
    let mut source = None;

    for k in rec.start..rec.frames {
        let watching = in_frame_range(k, spec.frames);
        // Carry the last visible owner into the window, even across clipped frames.
        if !watching && !spec.continuous { continue; }
        if spec.frames.is_some_and(|(_, last)| k > last) && promise.is_none_or(|(pf, _)| k > *pf) { break; }
        let raw_active: Vec<(usize, Snap)> = candidates
            .iter()
            .filter_map(|&ti| {
                let s = rec.tracks[ti].at(k)?;
                legible(spec, s, size).then_some((ti, *s))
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

        if spec.continuous {
            // Hand off on first ink, not track allocation order. A lingering
            // exit can keep its own token but cannot take it back.
            let current = previous.map(|(_, i)| i);
            let owner = active.iter()
                .filter(|(i, s)| s.flags & EXITING == 0 || current.is_none_or(|p| p == *i))
                .max_by_key(|(i, s)| {
                    let arriving = k > rec.start && Some(*i) != current
                        && !rec.tracks[*i].at(k - 1).is_some_and(|s| legible(spec, s, size));
                    (s.flags & EXITING == 0, arriving, Some(*i) == current)
                });
            if let Some(&(ti, _)) = owner {
                // Follow the last visible source even across gaps. A destination
                // already on screen can be the reference, but not at arrival.
                if let Some((pf, _)) = promise && k <= *pf
                    && (k < first || !destinations.contains(&ti) || (source.is_none() && k < *pf))
                {
                    source = Some((k, ti));
                }
                if let Some(prev) = previous.replace((k, ti)) && watching {
                    check_handoff(rec, spec, prev, (k, ti), out);
                }
            }
        }
        if !watching { continue; }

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
            span.note(k, || {
                let owners_desc: Vec<String> = active
                    .iter()
                    .map(|(ti, s)| {
                        let path = &rec.tracks[*ti].path;
                        format!(
                            "{}@({:.1},{:.1} α={:.3})",
                            if spec.continuous { path.clone() } else { short(path) },
                            s.rect[0],
                            s.rect[1],
                            s.effective_op(),
                        )
                    })
                    .collect();
                (
                    short(&rec.tracks[active[0].0].path),
                    format!(
                        "token {:?} painted by {} owners: {}",
                        spec.token,
                        active.len(),
                        owners_desc.join(" + "),
                    ),
                )
            });
        } else {
            span.flush("exclusive-ink", out);
        }
    }
    span.flush("exclusive-ink", out);

    // Promised landing destination check.
    if let Some((pf, dest_sel)) = promise {
        // A separate destination can have taken over before the watched window.
        if spec.continuous && source.is_none_or(|(k, _)| k < first) {
            for &ti in &destinations {
                let frames = &rec.tracks[ti].frames;
                let end = frames.partition_point(|(k, _)| *k < first.min(*pf));
                if let Some(&(k, _)) = frames[..end].iter().rev().find(|(_, s)| legible(spec, s, size))
                    && source.is_none_or(|(old, _)| k > old)
                {
                    source = Some((k, ti));
                }
            }
        }
        let source_words = if spec.continuous {
            source.and_then(|(k, ti)| rec.tracks[ti].words_at(k))
        } else {
            candidates.iter().find_map(|&ti| rec.tracks[ti].words_at(*pf))
        };
        if destinations.is_empty() {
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
            let any_token_ok = destinations.iter().any(|&ti| {
                match rec.tracks[ti].words_at(*pf) {
                    None => true,
                    Some(dw) => dw == sw || dw.contains(sw) || sw.contains(dw) || dw.contains(&spec.token),
                }
            });
            if !any_token_ok {
                out.push(Finding {
                    kind: "exclusive-ink",
                    element: short(&rec.tracks[destinations[0]].path),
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

    let mut span = FindingSpan::default();

    for k in rec.start..rec.frames {
        if !in_frame_range(k, gate.frames) {
            continue;
        }
        let Some((dep_ti, dep_snap)) = dep_tracks.iter().find_map(|&ti| {
            let s = rec.tracks[ti].at(k)?;
            (s.effective_op() > gate.alpha_floor && area(&on_window(&s.vis, size)) >= 1.0)
                .then_some((ti, *s))
        }) else {
            span.flush("premature-reveal", out);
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
            span.note(k, || (short(&rec.tracks[dep_ti].path), why));
        } else {
            span.flush("premature-reveal", out);
        }
    }

    span.flush("premature-reveal", out);
}

#[doc(hidden)] pub fn check(rec: &Recording, out: &mut Vec<Finding>) {
    for spec in &rec.witnesses.exclusive_ink {
        check_exclusive_spec(rec, spec, out);
    }
    for gate in &rec.witnesses.reveal_gates {
        check_reveal_gate(rec, gate, out);
    }
}
