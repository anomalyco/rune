//! Declarative app-supplied motion invariants and continuous cell metrics over a [`Recording`].
//!
//! Apps attach static semantic tags with [`crate::El::motion_fact`] (e.g. `"panel.open"`,
//! `"status.idle"`) and assert invariants across every recorded frame without leaking domain
//! concepts into Rune.

use std::collections::HashSet;

use super::check::{Finding, LIVE, Recording, Snap, VIRTUAL, excursion, loops, overlap, rule, seen, series, short, user_input_between};

/// Minimum effective opacity for a mounted element's `motion_fact` to count as visible.
const FACT_OP: f32 = 0.15;

/// A declarative temporal or spatial invariant evaluated over a [`Recording`].
#[derive(Clone, Copy, Debug)]
pub enum Invariant {
    /// No frame has two or more of `facts` visible (`op >= 0.15`) simultaneously.
    MutualExclusion { name: &'static str, facts: &'static [&'static str] },
    /// Whenever `antecedent` is visible (`op >= 0.15`), `consequent` must also be visible on that frame.
    Implies { name: &'static str, antecedent: &'static str, consequent: &'static str },
    /// Every visible `upper` element stays above every visible `lower` element (`upper.bottom <= lower.top + 1.0`).
    VerticalOrder { name: &'static str, upper: &'static str, lower: &'static str },
    /// No element carrying `fact` changes rect (`> 0.5 pt`) or words more than `within_s` seconds after `event`.
    QuiescentAfter { name: &'static str, fact: &'static str, event: &'static str, within_s: f64 },
    /// Screen-space vertical excursion of any element carrying `fact` stays `<= max_pt`.
    MaxExcursion { name: &'static str, fact: &'static str, max_pt: f32 },
}

/// Continuous motion-quality metrics for one recorded cell.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellMetrics {
    pub max_excursion_pt: f32,
    pub max_step_pt: f32,
    pub ink_overlap_frames: usize,
    pub transient_flaps: usize,
    pub hitch_ms_per_s: f32,
}

fn visible_fact_snaps(rec: &Recording, k: usize, fact: &str) -> Vec<(usize, Snap)> {
    let mut out = Vec::new();
    if let Some(frame_map) = rec.frame_facts.get(k) {
        if let Some(ids) = frame_map.get(fact) {
            for &i in ids {
                if let Some(&s) = rec.tracks[i].at(k)
                    && s.op >= FACT_OP
                    && seen(&s, rec.size)
                {
                    out.push((i, s));
                }
            }
        }
        return out;
    }
    for (i, t) in rec.tracks.iter().enumerate() {
        if t.facts.contains(&fact)
            && let Some(&s) = t.at(k)
            && s.op >= FACT_OP
            && seen(&s, rec.size)
        {
            out.push((i, s));
        }
    }
    out
}

fn tracks_with_fact(rec: &Recording, fact: &str) -> Vec<usize> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    for frame_map in &rec.frame_facts {
        if let Some(ids) = frame_map.get(fact) {
            for &i in ids {
                if seen_ids.insert(i) {
                    out.push(i);
                }
            }
        }
    }
    for (i, t) in rec.tracks.iter().enumerate() {
        if t.facts.contains(&fact) && seen_ids.insert(i) {
            out.push(i);
        }
    }
    out
}

/// Evaluates `invariants` over `rec` and returns a [`Finding`] of kind `"invariant"` for each violation.
pub fn check_invariants(rec: &Recording, invariants: &[Invariant]) -> Vec<Finding> {
    let mut out = Vec::new();
    let hz = if rec.hz > 0.0 { rec.hz } else { 60.0 };

    for inv in invariants {
        match *inv {
            Invariant::MutualExclusion { name, facts } => {
                let mut active = false;
                for k in rec.start..rec.frames {
                    let present: Vec<&str> = facts
                        .iter()
                        .copied()
                        .filter(|f| !visible_fact_snaps(rec, k, f).is_empty())
                        .collect();
                    if present.len() >= 2 {
                        if !active {
                            active = true;
                            out.push(Finding {
                                kind: "invariant",
                                element: name.to_owned(),
                                frame: k,
                                detail: format!("mutual exclusion violated: {} visible simultaneously", present.join(" + ")),
                            });
                        }
                    } else {
                        active = false;
                    }
                }
            }
            Invariant::Implies { name, antecedent, consequent } => {
                let mut active = false;
                for k in rec.start..rec.frames {
                    let ant = !visible_fact_snaps(rec, k, antecedent).is_empty();
                    let con = !visible_fact_snaps(rec, k, consequent).is_empty();
                    if ant && !con {
                        if !active {
                            active = true;
                            out.push(Finding {
                                kind: "invariant",
                                element: name.to_owned(),
                                frame: k,
                                detail: format!("implication violated: `{antecedent}` visible without `{consequent}`"),
                            });
                        }
                    } else {
                        active = false;
                    }
                }
            }
            Invariant::VerticalOrder { name, upper, lower } => {
                let mut active = false;
                for k in rec.start..rec.frames {
                    let ups = visible_fact_snaps(rec, k, upper);
                    let lows = visible_fact_snaps(rec, k, lower);
                    let violation = ups.iter().find_map(|(_, u)| {
                        let u_bot = u.rect[1] + u.rect[3];
                        lows.iter().find_map(|(_, l)| (u_bot > l.rect[1] + 1.0).then_some((u_bot, l.rect[1])))
                    });
                    if let Some((u_bot, l_top)) = violation {
                        if !active {
                            active = true;
                            out.push(Finding {
                                kind: "invariant",
                                element: name.to_owned(),
                                frame: k,
                                detail: format!("vertical order violated: `{upper}` bottom ({u_bot:.1}) > `{lower}` top ({l_top:.1})"),
                            });
                        }
                    } else {
                        active = false;
                    }
                }
            }
            Invariant::QuiescentAfter { name, fact, event, within_s } => {
                let track_ids = tracks_with_fact(rec, fact);
                let mut ev_frames: Vec<usize> = rec
                    .inputs
                    .iter()
                    .filter(|(_, what)| what == event)
                    .map(|(k, _)| *k)
                    .collect();
                ev_frames.sort_unstable();
                ev_frames.dedup();
                for ev_k in ev_frames {
                    let deadline = ev_k + (within_s * hz).round().max(0.0) as usize;
                    let until = rec
                        .inputs
                        .iter()
                        .map(|(k, _)| *k)
                        .filter(|&k| k > ev_k)
                        .min()
                        .unwrap_or(rec.frames)
                        .min(rec.frames);
                    'ev: for &ti in &track_ids {
                        let t = &rec.tracks[ti];
                        if let Some((wk, new_w)) = t.words.iter().find(|(wk, _)| *wk > deadline && *wk < until) {
                            let carries = rec.frame_facts.is_empty()
                                || rec.frame_facts.get(*wk).and_then(|m| m.get(fact)).is_some_and(|v| v.contains(&ti));
                            if carries {
                                out.push(Finding {
                                    kind: "invariant",
                                    element: name.to_owned(),
                                    frame: *wk,
                                    detail: format!(
                                        "`{fact}` ({}) changed words to \"{}\" {:.2} s after `{event}` (> {within_s:.2} s)",
                                        short(&t.path),
                                        new_w.chars().take(32).collect::<String>(),
                                        (*wk - ev_k) as f64 / hz
                                    ),
                                });
                                break 'ev;
                            }
                        }
                        for w in t.frames.windows(2) {
                            let ((ka, sa), (kb, sb)) = (w[0], w[1]);
                            if kb != ka + 1 || kb <= deadline || kb >= until {
                                continue;
                            }
                            let carries = rec.frame_facts.is_empty()
                                || rec.frame_facts.get(kb).and_then(|m| m.get(fact)).is_some_and(|v| v.contains(&ti));
                            if !carries || (sa.op < FACT_OP && sb.op < FACT_OP) {
                                continue;
                            }
                            let delta = (0..4).map(|a| (sb.rect[a] - sa.rect[a]).abs()).fold(0.0f32, f32::max);
                            if delta > 0.5 {
                                out.push(Finding {
                                    kind: "invariant",
                                    element: name.to_owned(),
                                    frame: kb,
                                    detail: format!(
                                        "`{fact}` ({}) moved {delta:.1} pt {:.2} s after `{event}` (> {within_s:.2} s)",
                                        short(&t.path),
                                        (kb - ev_k) as f64 / hz
                                    ),
                                });
                                break 'ev;
                            }
                        }
                    }
                }
            }
            Invariant::MaxExcursion { name, fact, max_pt } => {
                for ti in tracks_with_fact(rec, fact) {
                    let t = &rec.tracks[ti];
                    let Some((exc, k0, k1)) = excursion::max_track_excursion(rec, t) else { continue };
                    if exc > max_pt {
                        out.push(Finding {
                            kind: "invariant",
                            element: name.to_owned(),
                            frame: k0,
                            detail: format!(
                                "`{fact}` ({}) excursion {exc:.1} pt > {max_pt:.1} pt over frames {k0}–{k1}",
                                short(&t.path)
                            ),
                        });
                    }
                }
            }
        }
    }
    out.sort_by_key(|f| (f.frame, f.kind));
    out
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

    let hitch_ms_per_s = if rec.frame_cpu_ms.is_empty() || rec.hz <= 0.0 {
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

#[cfg(test)]
#[path = "invariant_tests.rs"]
mod tests;
