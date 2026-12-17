//! Scripted action completion contracts (`missing-effect`), post-semantic-end host sleep drain
//! verification (`wake-after-drain`), and active post-setup frame CPU/submission budgets
//! (`frame-deadline`).

use std::fmt::Write as _;

use super::recording::seen_eff;
use super::witness::{ActionContract, ExpectedEffect, matches_selector};
use super::{Finding, Recording, short};

fn selector_of(effect: &ExpectedEffect) -> &str {
    match effect {
        ExpectedEffect::GeometryDelta { selector, .. }
        | ExpectedEffect::ClipDelta { selector, .. }
        | ExpectedEffect::PresenceChange { selector, .. }
        | ExpectedEffect::OpacityDelta { selector, .. }
        | ExpectedEffect::AnyPresentedChange { selector } => selector,
    }
}

fn check_action(rec: &Recording, contract: &ActionContract, out: &mut Vec<Finding>) {
    let sel = selector_of(&contract.effect);
    let matching: Vec<usize> = rec
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| matches_selector(&t.path, &t.semantic_id, sel))
        .map(|(i, _)| i)
        .collect();

    let w_start = contract.at_frame;
    let w_end = contract
        .at_frame
        .saturating_add(contract.within_frames)
        .min(rec.frames.saturating_sub(1));
    let base_k = w_start.saturating_sub(1);

    if matching.is_empty() {
        out.push(Finding {
            kind: "missing-effect",
            element: short(sel),
            frame: w_start,
            detail: format!(
                "action {:?} target {:?} never existed in recording",
                contract.action, sel,
            ),
        });
        return;
    }

    let ever_mounted = matching.iter().any(|&ti| {
        (base_k..=w_end).any(|k| rec.tracks[ti].at(k).is_some())
    });
    if !ever_mounted && !matches!(contract.effect, ExpectedEffect::PresenceChange { mounted: false, .. }) {
        out.push(Finding {
            kind: "missing-effect",
            element: short(&rec.tracks[matching[0]].path),
            frame: w_start,
            detail: format!(
                "action {:?} target {:?} never mounted during frames {w_start}..={w_end}",
                contract.action, sel,
            ),
        });
        return;
    }

    let satisfied = (w_start..=w_end).any(|k| {
        matching.iter().any(|&ti| {
            let t = &rec.tracks[ti];
            let base = t.at(base_k);
            let cur = t.at(k);
            match &contract.effect {
                ExpectedEffect::GeometryDelta { min_delta_pt, .. } => {
                    if let (Some(a), Some(b)) = (base, cur) {
                        (0..4).any(|ax| (b.rect[ax] - a.rect[ax]).abs() >= *min_delta_pt)
                    } else {
                        false
                    }
                }
                ExpectedEffect::ClipDelta { min_delta_pt, .. } => {
                    if let (Some(a), Some(b)) = (base, cur) {
                        (0..4).any(|ax| (b.vis[ax] - a.vis[ax]).abs() >= *min_delta_pt)
                    } else {
                        false
                    }
                }
                ExpectedEffect::PresenceChange { mounted, .. } => {
                    let was_vis = base.is_some_and(|s| seen_eff(s, rec.size));
                    let now_vis = cur.is_some_and(|s| seen_eff(s, rec.size));
                    if *mounted { !was_vis && now_vis } else { was_vis && !now_vis }
                }
                ExpectedEffect::OpacityDelta { min_delta, .. } => {
                    let a_op = base.map_or(0.0, |s| s.effective_op());
                    let b_op = cur.map_or(0.0, |s| s.effective_op());
                    (b_op - a_op).abs() >= *min_delta
                }
                ExpectedEffect::AnyPresentedChange { .. } => {
                    let was_vis = base.is_some_and(|s| seen_eff(s, rec.size));
                    let now_vis = cur.is_some_and(|s| seen_eff(s, rec.size));
                    if was_vis != now_vis {
                        return true;
                    }
                    if t.words.iter().chain(&t.edits).any(|(wk, _)| *wk > base_k && *wk <= k) {
                        return true;
                    }
                    if let (Some(a), Some(b)) = (base, cur) {
                        (0..4).any(|ax| (b.rect[ax] - a.rect[ax]).abs() >= 0.5 || (b.vis[ax] - a.vis[ax]).abs() >= 0.5)
                            || (b.effective_op() - a.effective_op()).abs() >= 0.02
                    } else {
                        false
                    }
                }
            }
        })
    });

    if !satisfied {
        out.push(Finding {
            kind: "missing-effect",
            element: short(&rec.tracks[matching[0]].path),
            frame: w_start,
            detail: format!(
                "action {:?} produced no presented transition on {:?} within frames {w_start}..={w_end}",
                contract.action, sel,
            ),
        });
    }
}

fn check_wake_after_drain(rec: &Recording, out: &mut Vec<Finding>) {
    let Some(end_k) = rec.semantic_end else { return };
    if rec.drain_ticks == 0 {
        return;
    }
    let required = rec.drain_ticks;
    let avail = rec.frames.saturating_sub(end_k);

    let mut bad_ticks: Vec<(usize, String)> = Vec::new();
    for k in end_k..rec.frames.min(end_k.saturating_add(required)) {
        let awake = rec.awake.get(k).copied().unwrap_or(false);
        let meta = rec.frame_meta.get(k);
        let scrolled_why = rec.scrolled.get(k).map_or(0, |s| s.1);
        let commit_why = meta.map_or(scrolled_why, |m| m.commit_why | scrolled_why);
        let animating = meta.is_some_and(|m| m.animating || m.wake_sources != 0);
        let pending = meta.is_some_and(|m| m.has_pending_wakes);
        let deadline = meta.and_then(|m| m.wake_deadline_s);

        if awake || animating || commit_why != 0 || pending || deadline.is_some() {
            let mut reasons = Vec::new();
            if awake {
                reasons.push(String::from("awake=true"));
            }
            if animating {
                reasons.push(format!(
                    "animating({})",
                    meta.and_then(|m| m.wake_reason.as_deref()).unwrap_or("active"),
                ));
            } else if let Some(why) = meta.and_then(|m| m.wake_reason.as_deref()) {
                reasons.push(format!("wake_why={why}"));
            }
            if commit_why != 0 {
                reasons.push(format!("commit={commit_why:#x}"));
            }
            if pending {
                reasons.push(String::from("pending_wake"));
            }
            if let Some(dl) = deadline {
                reasons.push(format!("deadline={dl:.4}s"));
            }
            bad_ticks.push((k, reasons.join(", ")));
        }
    }

    if let Some((first_k, first_why)) = bad_ticks.first() {
        out.push(Finding {
            kind: "wake-after-drain",
            element: String::from("window"),
            frame: *first_k,
            detail: format!(
                "{} non-sleeping tick(s) in {required}-tick drain window after semantic_end @{end_k}; first @{first_k}: {first_why}",
                bad_ticks.len(),
            ),
        });
    } else if avail < required {
        out.push(Finding {
            kind: "wake-after-drain",
            element: String::from("window"),
            frame: end_k,
            detail: format!(
                "recorded only {avail} quiet tick(s) after semantic_end @{end_k}; {required} consecutive zero-wake ticks required",
            ),
        });
    }
}

fn check_frame_deadline(rec: &Recording, out: &mut Vec<Finding>) {
    let Some(budget_ms) = rec.frame_budget_ms else { return };
    if rec.frame_cpu_ms.is_empty() {
        return;
    }
    let start_k = rec.start.max(1);
    let fallback_all = rec.awake.is_empty() && rec.frame_meta.is_empty() && rec.scrolled.is_empty();

    let mut active: Vec<(usize, f32)> = Vec::new();
    for k in start_k..rec.frame_cpu_ms.len().min(rec.frames) {
        let ms = rec.frame_cpu_ms[k];
        if !ms.is_finite() {
            continue;
        }
        let is_active = fallback_all
            || rec.awake.get(k).copied().unwrap_or(false)
            || rec.frame_meta.get(k).is_some_and(|m| m.animating || m.commit_why != 0 || m.script_step.is_some())
            || rec.scrolled.get(k).is_some_and(|&(scr, why)| scr || why != 0)
            || rec.inputs.iter().any(|&(ik, _)| ik == k);
        if is_active {
            active.push((k, ms));
        }
    }
    if active.is_empty() {
        return;
    }

    let mut sorted: Vec<f32> = active.iter().map(|&(_, ms)| ms).collect();
    rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| {
        rune_core::sort::f32_sort_key(*a) < rune_core::sort::f32_sort_key(*b)
    });
    let p50 = sorted[sorted.len() / 2];
    let p99_idx = ((0.99 * sorted.len() as f64).floor() as usize).min(sorted.len() - 1);
    let p99 = sorted[p99_idx];
    let max_ms = *sorted.last().unwrap_or(&0.0);

    let spikes: Vec<(usize, f32)> = active
        .into_iter()
        .filter(|&(_, ms)| ms > budget_ms)
        .collect();

    if !spikes.is_empty() || p99 > budget_ms {
        let first_frame = spikes.first().map_or(start_k, |&(k, _)| k);
        let mut spike_list = String::new();
        for (idx, &(sk, sms)) in spikes.iter().take(12).enumerate() {
            if idx > 0 {
                spike_list.push_str(", ");
            }
            write!(spike_list, "@{sk}:{sms:.2}ms").ok();
        }
        if spikes.len() > 12 {
            write!(spike_list, ", +{} more", spikes.len() - 12).ok();
        }
        out.push(Finding {
            kind: "frame-deadline",
            element: String::from("window"),
            frame: first_frame,
            detail: format!(
                "{} post-setup active miss(es) over {:.3} ms budget (p50={p50:.2} ms, p99={p99:.2} ms, max={max_ms:.2} ms): [{spike_list}]",
                spikes.len(),
                budget_ms,
            ),
        });
    }
}

#[doc(hidden)] pub fn check(rec: &Recording, out: &mut Vec<Finding>) {
    for contract in &rec.witnesses.actions {
        check_action(rec, contract, out);
    }
    check_wake_after_drain(rec, out);
    check_frame_deadline(rec, out);
}
