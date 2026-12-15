//! Script inputs a hand eases over a duration, one step a frame.
use super::{Ev, Kind, Pos};
use crate::runtime::RuntimeCore;
use serde_json::Value;

/// The longest a gesture may be eased over, and the most steps it may take: every step is its own
/// event, so a `dur` of 1e300 (or of an hour) built an unbounded event list.
const MAX_GESTURE_SECS: f64 = 600.0;
const MAX_GESTURE_STEPS: usize = 72_000;

/// A gesture's `dur` and the steps it takes, one per 1/120 s, or why the script cannot run it: a
/// `dur` that is negative, NaN, infinite or longer than `MAX_GESTURE_SECS` names the gesture's
/// field instead, as `drag`'s does.
pub(super) fn gesture_steps(dur: f64, gesture: &str) -> Result<(f64, usize), String> {
    if !(dur.is_finite() && (0.0..=MAX_GESTURE_SECS).contains(&dur)) {
        return Err(bad_dur(gesture, dur));
    }
    let dur = dur.max(0.01);
    Ok((dur, ((dur * 120.0).ceil() as usize).clamp(1, MAX_GESTURE_STEPS)))
}

/// Checks that appending `add` expanded events will stay within `max_events` BEFORE allocating.
pub(super) fn check_event_budget(
    current: usize,
    add: usize,
    max_events: Option<usize>,
) -> Result<(), String> {
    if let Some(limit) = max_events
        && current.saturating_add(add) > limit
    {
        return Err(over_budget(current.saturating_add(add), limit));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn bad_dur(gesture: &str, dur: f64) -> String {
    format!("{gesture} \"dur\" must be between 0 and {MAX_GESTURE_SECS} seconds: {dur}")
}

#[cold]
#[inline(never)]
fn over_budget(events: usize, limit: usize) -> String {
    format!("input expanded to {events} events, exceeding the {limit}-event limit")
}

/// `{"type": "scroll"}`: a trackpad swipe, deltas eased over `dur`, then (with "fling") the
/// release velocity.
pub(super) fn swipe(
    out: &mut Vec<Ev>,
    e: &Value,
    t: f64,
    pos: Pos,
    max_events: Option<usize>,
) -> Result<(), String> {
    let (dur, steps) = gesture_steps(e["dur"].as_f64().unwrap_or(0.2), "scroll")?;
    let fling = e["fling"].as_bool().unwrap_or(false);
    check_event_budget(out.len(), steps.saturating_add(1 + usize::from(fling)), max_events)?;
    let dx = e["dx"].as_f64().unwrap_or(0.0) as f32;
    let dy = e["dy"].as_f64().unwrap_or(0.0) as f32;
    out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
    let mut prev = (0.0, 0.0);
    for s in 1..=steps {
        let f = s as f32 / steps as f32;
        let f = f * (2.0 - f);
        out.push(Ev { t: t + dur * s as f64 / steps as f64, kind: Kind::Wheel(dx * f - prev.0, dy * f - prev.1), pos: pos.clone() });
        prev = (dx * f, dy * f);
    }
    if fling {
        let v = |d: f32| 2.0 * d / dur as f32 * 0.25;
        out.push(Ev { t: t + dur + 1e-4, kind: Kind::Fling(v(dx), v(dy)), pos });
    }
    Ok(())
}

/// `{"type": "resize", "dw": …, "dh": …, "dur": …}`: a person dragging the window's corner, one
/// viewport step a frame on a smoothstep hand, as a live resize delivers it.
pub(super) fn resize(
    out: &mut Vec<Ev>,
    e: &Value,
    t: f64,
    max_events: Option<usize>,
) -> Result<(), String> {
    let (dur, steps) = gesture_steps(e["dur"].as_f64().unwrap_or(0.3), "resize")?;
    check_event_budget(out.len(), steps.saturating_add(1), max_events)?;
    let d = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
    for s in 0..=steps {
        let (dw, dh) = if s == 0 {
            (0.0, 0.0)
        } else {
            let f = s as f32 / steps as f32;
            let f = f * f * (3.0 - 2.0 * f);
            (d("dw") * f, d("dh") * f)
        };
        out.push(Ev { t: t + dur * s as f64 / steps as f64, kind: Kind::Resize(dw, dh), pos: Pos::Rel(0.0, 0.0) });
    }
    Ok(())
}

/// One step of a scripted resize: (0, 0) marks where it starts, and content follows at once.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn step_resize(rt: &mut RuntimeCore, from: &mut (f32, f32), (dw, dh): (f32, f32), scale: f32) {
    if (dw, dh) == (0.0, 0.0) { *from = rt.window_viewport(); }
    rt.set_viewport(((from.0 + dw).max(1.0), (from.1 + dh).max(1.0)), scale);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Which gesture the child run below eases, so one child per gesture proves its message.
    const GESTURE_ENV: &str = "RUNE_EASED_INPUT_GESTURE";

    #[test]
    fn a_gesture_duration_is_finite_and_at_most_ten_minutes() {
        for dur in [0.0, 0.01, 0.2, 600.0] {
            assert!(gesture_steps(dur, "scroll").is_ok(), "scroll dur {dur} runs");
        }
        for dur in [600.001, 601.0, 1e9, 1e300, f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -1.0, -1e9] {
            for gesture in ["scroll", "resize", "drag"] {
                let err = gesture_steps(dur, gesture).expect_err("a dur out of range reports");
                assert!(err.starts_with(&format!("{gesture} \"dur\" must be between 0 and 600 seconds:")), "{err}");
            }
        }
    }

    #[test]
    fn a_gesture_takes_one_to_seventy_two_thousand_steps() {
        assert_eq!(gesture_steps(0.0, "scroll"), Ok((0.01, 2)), "a zero dur still steps once a frame");
        assert_eq!(gesture_steps(0.2, "scroll"), Ok((0.2, 24)), "0.2 s at 120 steps a second");
        assert_eq!(gesture_steps(600.0, "resize"), Ok((600.0, 72_000)));
    }

    const GESTURE_DUR_ENV: &str = "RUNE_EASED_INPUT_DUR";

    #[test]
    fn a_gesture_over_ten_minutes_is_an_error_naming_it() {
        // The error ends the run (including negative `drag` durations), so it is read from a child of this test.
        for (gesture, dur) in [("scroll", "601"), ("resize", "601"), ("drag", "601"), ("drag", "-5")] {
            let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["--exact", "tooling::eased_input::tests::a_gesture_over_ten_minutes_ends_the_run", "--ignored", "--test-threads=1", "--nocapture"])
                .env(GESTURE_ENV, gesture)
                .env(GESTURE_DUR_ENV, dur)
                .output()
                .expect("re-run this test binary");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{gesture} with dur {dur} ends the run with the script's status: {stderr}");
            assert!(stderr.contains(&format!("{gesture} \"dur\" must be between 0 and 600 seconds")), "{stderr}");
        }
    }

    #[test]
    #[ignore = "runs in a child of a_gesture_over_ten_minutes_is_an_error_naming_it"]
    fn a_gesture_over_ten_minutes_ends_the_run() {
        let gesture = crate::env::var(GESTURE_ENV).expect("the parent names the gesture");
        let dur: f64 = crate::env::var(GESTURE_DUR_ENV).and_then(|s| s.parse().ok()).unwrap_or(601.0);
        let e = json!({ "dur": dur, "dx": 40.0, "dy": 120.0, "dw": 40.0, "dh": 120.0 });
        let mut out = Vec::new();
        super::super::args::with_process_exit_allowed(|| {
            if gesture == "scroll" {
                swipe(&mut out, &e, 0.0, Pos::Rel(0.0, 0.0), None).unwrap_or_else(|why| super::super::args::die(&why));
            } else if gesture == "resize" {
                resize(&mut out, &e, 0.0, None).unwrap_or_else(|why| super::super::args::die(&why));
            } else {
                out = super::super::script::try_parse_script(json!([{ "type": "drag", "at": [10.0, 10.0], "dx": 40.0, "dur": dur }]))
                    .unwrap_or_else(|why| super::super::args::die(&why));
            }
        });
        println!("a {gesture} with a {dur} s dur pushed {} events", out.len());
    }
}
