//! Tests for playground stage time controls (`1×`, `½×`, `¼×`, `⅒×`, pause, frame step, reset)
//! and `Tx::t()`.

use super::time::{STEP_FRAME, TIME_SCALES};
use super::*;
use crate::App;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<El>() == 160);
const _: () = assert!(std::mem::size_of::<Tx>() <= 400);

fn send(rt: &mut Runtime<Real>, req: Request) {
    rt.update(move |_, tx| tx.cold_mut().playground.push(req));
    rt.frame(0.0);
}

#[test]
fn stage_time_defaults_to_1x_unpaused_for_normal_stories() {
    let mut rt = runtime(Some(Some("Lab".into())));
    assert_eq!(rt.time_scale, 1.0);
    assert_eq!(shows(&rt, "playground-time-scale-label"), "1×");
    assert_eq!(
        find(&rt, "playground-time-pause").and_then(|e| e.label).as_deref(),
        Some("Pause animations"),
    );
    assert!(find(&rt, "playground-time-step").is_none(), "step button stays hidden while playing");

    let t0 = rt.t;
    rt.frame(DT);
    rt.frame(DT);
    assert!((rt.t - (t0 + 2.0 * DT)).abs() < 1e-9, "normal story runs at 1×: got {}", rt.t - t0);
}

#[test]
fn stage_time_presets_scale_without_compounding_across_commits() {
    let mut rt = runtime(Some(Some("Lab".into())));
    for &(idx, label, scale) in &[(1usize, "½×", 0.5_f32), (2, "¼×", 0.25), (3, "⅒×", 0.1), (0, "1×", 1.0)] {
        assert_eq!(TIME_SCALES[idx].0, label);
        assert_eq!(TIME_SCALES[idx].2, scale);
        send(&mut rt, Request::TimeScale(idx));
        assert_eq!(rt.time_scale, scale);
        assert_eq!(shows(&rt, "playground-time-scale-label"), label);

        // Trigger a story view commit via pointer press; stage scale must not compound.
        tap(&mut rt, "bump");
        assert_eq!(rt.time_scale, scale, "commit must not compound {label} time scale");

        let t0 = rt.t;
        for _ in 0..4 {
            rt.frame(DT);
        }
        let expected = 4.0 * DT * f64::from(scale);
        assert!(
            ((rt.t - t0) - expected).abs() < 1e-9,
            "{label}: expected dt {expected}, got {}",
            rt.t - t0,
        );
    }

    // Out-of-range preset index is ignored without panicking or changing current scale.
    send(&mut rt, Request::TimeScale(2));
    send(&mut rt, Request::TimeScale(99));
    assert_eq!(rt.time_scale, 0.25);
    assert_eq!(shows(&rt, "playground-time-scale-label"), "¼×");
}

#[derive(Default)]
struct Fader {
    dim: bool,
}

fn fader_view(s: &Fader, _: &mut Cx<Fader>) -> El {
    col().w_full().h_full()
        .child(el().key("dot").size(40.0, 40.0).fill(Color::WHITE).opacity(if s.dim { 0.0 } else { 1.0 }))
        .child(el().key("dim").size(40.0, 20.0).on_press(|s: &mut Fader| s.dim = !s.dim))
}

#[test]
fn pause_freezes_motion_and_step_advances_one_frame_at_selected_speed() {
    let story = Story::new("Motion/Fader", Fader::default, fader_view);
    let mut rt = runtime_with(base().story(story), Some(Some("Fader".into())), true);
    rt.frame(DT);

    // Start an opacity animation via input.
    tap(&mut rt, "dim");
    rt.frame(DT);
    let mid = find(&rt, "dot").expect("dot").opacity;
    assert!(mid < 1.0 && mid > 0.0, "expected mid-flight opacity, got {mid}");

    // Pause via the toolbar button.
    tap(&mut rt, "playground-time-pause");
    assert_eq!(rt.time_scale, 0.0);
    assert!(!rt.animating, "paused stage should not report animating");
    assert_eq!(
        find(&rt, "playground-time-pause").and_then(|e| e.label).as_deref(),
        Some("Resume animations"),
    );
    assert!(find(&rt, "playground-time-step").is_some(), "step button appears while paused");

    let frozen_t = rt.t;
    let frozen_o = find(&rt, "dot").expect("dot").opacity;
    for _ in 0..10 {
        let animating = rt.frame(DT);
        assert!(!animating);
    }
    assert_eq!(rt.t, frozen_t, "clock stays frozen while paused");
    assert_eq!(find(&rt, "dot").expect("dot").opacity, frozen_o, "transition stays frozen while paused");

    // Step one frame via the step button (at 1× speed).
    tap(&mut rt, "playground-time-step");
    assert!((rt.t - (frozen_t + STEP_FRAME)).abs() < 1e-9);
    assert_eq!(rt.time_scale, 0.0, "stepping keeps the stage paused");
    assert!(!rt.animating, "host stays idle after single stepped frame");
    let stepped_o = find(&rt, "dot").expect("dot").opacity;
    assert!(stepped_o < frozen_o, "opacity should advance toward 0 on step: {frozen_o} -> {stepped_o}");

    // Idle frames after stepping stay frozen.
    let after_btn = rt.t;
    rt.frame(DT);
    rt.frame(DT);
    assert_eq!(rt.t, after_btn);

    // Step one frame via `.` in Region::List.
    assert_eq!(region(&rt), Region::List);
    letter(&mut rt, ".");
    assert!((rt.t - (after_btn + STEP_FRAME)).abs() < 1e-9);

    // Step one frame via `.` in Region::Side.
    press(&mut rt, Key::Right);
    assert_eq!(region(&rt), Region::Side);
    let before_side = rt.t;
    letter(&mut rt, ".");
    assert!((rt.t - (before_side + STEP_FRAME)).abs() < 1e-9);

    // Change speed preset to ¼× while paused: stays paused, steps at ¼× frame delta.
    send(&mut rt, Request::TimeScale(2));
    assert_eq!(rt.time_scale, 0.0);
    let before_quarter = rt.t;
    letter(&mut rt, ".");
    assert!((rt.t - (before_quarter + STEP_FRAME * 0.25)).abs() < 1e-9);

    // Multiple steps queued in one frame accumulate cleanly.
    let before_multi = rt.t;
    rt.update(|_, tx| {
        tx.cold_mut().playground.push(Request::StepFrame);
        tx.cold_mut().playground.push(Request::StepFrame);
    });
    rt.frame(0.0);
    assert!((rt.t - (before_multi + 2.0 * STEP_FRAME * 0.25)).abs() < 1e-9);

    // Resuming via the pause button restores the selected ¼× speed, not 1×.
    tap(&mut rt, "playground-time-pause");
    assert_eq!(rt.time_scale, 0.25);
    assert!(find(&rt, "playground-time-step").is_none());

    // Request::StepFrame while playing is a no-op.
    let t_play = rt.t;
    send(&mut rt, Request::StepFrame);
    assert_eq!(rt.t, t_play);
}

#[derive(Default)]
struct DotTrigger {
    fired: u32,
}

fn dot_trigger_view(s: &DotTrigger, _: &mut Cx<DotTrigger>) -> El {
    text(format!("dot {}", s.fired)).key("dot-trigger")
}

#[test]
fn period_key_passes_through_when_playing_in_stage_or_claimed_by_trigger() {
    #[allow(clippy::type_complexity)]
    const KEYS_SCENES: &[(&str, fn(&mut Real))] = &[("Main", |_| {})];
    let mut spec = AppSpec::new("keys", (800.0, 500.0), Real::default, view);
    spec.scenes = KEYS_SCENES;
    spec.on_key = Some(|s, ev, _| match &ev.key {
        Key::Text(t) => {
            s.typed.push_str(t);
            true
        }
        _ => false,
    });
    let story = Story::new("Custom/Dot", DotTrigger::default, dot_trigger_view)
        .trigger('.', "Dot", |s, _| s.fired += 1);
    let pg = Playground::<Real>::new().enabled(true).story(story);
    let mut rt = App::new(spec).playground(pg).headless_runtime((800.0, 500.0), Env::new(false, 1.0));
    rt.open_playground("Main", None);

    // While playing in Region::List, `.` passes through to the stage's on_key.
    letter(&mut rt, ".");
    assert_eq!(rt.playground_state::<Real>().expect("scene").typed, ".");

    // While paused in Region::Stage, `.` still passes through and does not step time.
    send(&mut rt, Request::Paused(true));
    press_with(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
    assert_eq!(region(&rt), Region::Stage);
    let frozen = rt.t;
    letter(&mut rt, ".");
    assert_eq!(rt.t, frozen, "stage focus keeps `.` for the story");
    assert_eq!(rt.playground_state::<Real>().expect("scene").typed, "..");

    // A story trigger on `.` takes precedence over frame stepping even while paused.
    escape(&mut rt);
    rt.open_playground("Dot", None);
    let frozen_dot = rt.t;
    letter(&mut rt, ".");
    rt.frame(0.0);
    assert_eq!(rt.t, frozen_dot, "story `.` trigger wins over frame stepping");
    assert_eq!(own_state::<DotTrigger>(&rt).fired, 1);
}

fn half_view(_: &Lab, cx: &mut Cx<Lab>) -> El {
    cx.time_scale(0.5);
    text("half").key("half")
}

fn side_half_view(_: &Lab, _: &mut Cx<Lab>) -> El {
    text("plain").key("plain")
}

fn side_half(_: &Lab, cx: &mut Cx<Lab>) -> El {
    cx.time_scale(0.5);
    text("side-half").key("side-half")
}

#[test]
fn stage_time_multiplies_story_and_side_time_scale_and_restores_app_scale() {
    let pg = base()
        .story(Story::new("Motion/Half", Lab::default, half_view))
        .story(Story::new("Motion/SideHalf", Lab::default, side_half_view).side(side_half));
    let mut rt = runtime_with(pg, None, true);
    rt.time_scale = 0.8;
    rt.frame(0.0);

    rt.open_playground("Half", None);
    assert_eq!(rt.time_scale, 0.5, "story 0.5× times default stage 1×");

    send(&mut rt, Request::TimeScale(2)); // ¼×
    assert_eq!(rt.time_scale, 0.125, "story 0.5× times stage 0.25×");

    // Replay preserves stage ¼× without compounding.
    letter(&mut rt, "r");
    assert_eq!(rt.time_scale, 0.125);

    // Stepping while paused multiplies story scale × stage scale.
    send(&mut rt, Request::Paused(true));
    assert_eq!(rt.time_scale, 0.0);
    let t0 = rt.t;
    letter(&mut rt, ".");
    assert!((rt.t - (t0 + STEP_FRAME * 0.125)).abs() < 1e-9);
    send(&mut rt, Request::Paused(false));
    assert_eq!(rt.time_scale, 0.125);

    // Switching to a normal story resets story factor to app's 0.8× while keeping stage 0.25×.
    rt.open_playground("Lab", None);
    assert!((rt.time_scale - 0.2).abs() < 1e-6, "expected 0.8 * 0.25 = 0.2, got {}", rt.time_scale);

    // A story whose side view calls cx.time_scale(0.5) also multiplies with stage 0.25×.
    rt.open_playground("SideHalf", None);
    assert_eq!(rt.time_scale, 0.125);

    // Closing the playground restores the app's original 0.8× scale.
    escape(&mut rt);
    assert!(!is_open(&rt));
    assert_eq!(rt.time_scale, 0.8);
}

#[test]
fn reset_and_speed_button_work_across_popup_menu_modes() {
    let mut rt = runtime(Some(Some("Lab".into())));
    send(&mut rt, Request::TimeScale(3)); // ⅒×
    send(&mut rt, Request::Paused(true));
    assert_eq!(rt.time_scale, 0.0);
    assert_eq!(shows(&rt, "playground-time-scale-label"), "⅒×");

    tap(&mut rt, "playground-time-scale");
    if crate::popup_menu_supported() {
        let menu = rt.popup_menu().expect("native speed picker menu");
        for id in ["0", "1", "2", "3", "reset"] {
            assert!(menu.find(id).is_some(), "missing menu item {id:?}");
        }
        // Pick ¼×: speed updates while staying paused.
        rt.resolve_popup(Some("2")).expect("pick ¼× speed preset");
        rt.frame(0.0);
        assert!(rt.popup_menu().is_none());
        assert_eq!(shows(&rt, "playground-time-scale-label"), "¼×");
        assert_eq!(rt.time_scale, 0.0);

        // Pick reset: restores 1× and unpauses.
        tap(&mut rt, "playground-time-scale");
        rt.resolve_popup(Some("reset")).expect("pick reset speed item");
        rt.frame(0.0);
        assert!(rt.popup_menu().is_none());
    } else {
        // Without native pop-up menus, pressing cycles ⅒× -> 1×.
        assert_eq!(shows(&rt, "playground-time-scale-label"), "1×");
        send(&mut rt, Request::ResetTime);
    }

    assert_eq!(rt.time_scale, 1.0);
    assert_eq!(shows(&rt, "playground-time-scale-label"), "1×");
    assert!(find(&rt, "playground-time-step").is_none());
}

#[derive(Default)]
struct PollClock {
    samples: Vec<(f64, f64, f64)>,
}

fn poll_clock_view(_: &PollClock, _: &mut Cx<PollClock>) -> El {
    text("poll-clock").key("poll-clock")
}

fn poll_clock_tick(s: &mut PollClock, clock: f64, tx: &mut Tx) -> bool {
    s.samples.push((clock, tx.clock(), tx.t()));
    tx.wake_after(Duration::ZERO);
    false
}

#[test]
fn tx_t_tracks_scaled_time_pauses_and_steps_in_poll() {
    let default_tx = Tx::default();
    assert_eq!(default_tx.t(), 0.0);
    assert!(default_tx.cold.is_none(), "reading Tx::t() must not allocate TxCold");

    let story = Story::new("Motion/PollClock", PollClock::default, poll_clock_view).poll(poll_clock_tick);
    let mut rt = runtime_with(base().story(story), Some(Some("PollClock".into())), true);

    // At 1×, tx.t() advances at DT per frame alongside tx.clock() == clock.
    rt.frame(DT);
    rt.frame(DT);
    rt.frame(DT);
    let samples = &own_state::<PollClock>(&rt).samples;
    let a = samples[samples.len() - 2];
    let b = samples[samples.len() - 1];
    assert_eq!(a.0, a.1);
    assert_eq!(b.0, b.1);
    assert!(((b.1 - a.1) - DT).abs() < 1e-9);
    assert!(((b.2 - a.2) - DT).abs() < 1e-9, "1× tx.t() delta: {}", b.2 - a.2);

    // At ¼×, tx.clock() still advances by DT while tx.t() advances by 0.25 * DT.
    send(&mut rt, Request::TimeScale(2));
    rt.frame(DT);
    rt.frame(DT);
    let samples = &own_state::<PollClock>(&rt).samples;
    let a = samples[samples.len() - 2];
    let b = samples[samples.len() - 1];
    assert!(((b.1 - a.1) - DT).abs() < 1e-9);
    assert!(((b.2 - a.2) - DT * 0.25).abs() < 1e-9, "¼× tx.t() delta: {}", b.2 - a.2);

    // While paused, tx.clock() keeps advancing while tx.t() stays frozen.
    send(&mut rt, Request::Paused(true));
    rt.frame(DT);
    let paused_t = own_state::<PollClock>(&rt).samples.last().expect("sample").2;
    let paused_clock = own_state::<PollClock>(&rt).samples.last().expect("sample").1;
    rt.frame(DT);
    rt.frame(DT);
    let later = *own_state::<PollClock>(&rt).samples.last().expect("sample");
    assert!(later.1 > paused_clock + DT, "unscaled tx.clock() still advances while paused");
    assert_eq!(later.2, paused_t, "scaled tx.t() freezes while paused");

    // Stepping one frame while paused advances rt.t immediately and wakes the next poll with it.
    letter(&mut rt, ".");
    assert_eq!(rt.wake_deadline(), Some(rt.clock), "step schedules immediate poll wake");
    rt.frame(DT);
    let after_step = *own_state::<PollClock>(&rt).samples.last().expect("sample");
    assert!(
        ((after_step.2 - paused_t) - STEP_FRAME * 0.25).abs() < 1e-9,
        "poll saw stepped tx.t() delta {}",
        after_step.2 - paused_t,
    );
    rt.frame(DT);
    let after_hold = *own_state::<PollClock>(&rt).samples.last().expect("sample");
    assert_eq!(after_hold.2, after_step.2, "tx.t() holds again after stepped poll");

    // Plain non-playground app also sees scaled Tx::t() under Cx::time_scale.
    let mut app_spec = AppSpec::new(
        "plain-t",
        (200.0, 100.0),
        PollClock::default,
        |_, cx: &mut Cx<PollClock>| {
            cx.time_scale(0.5);
            el()
        },
    );
    app_spec.poll = Some(poll_clock_tick);
    let mut plain = App::new(app_spec).headless_runtime((200.0, 100.0), Env::new(false, 1.0));
    plain.frame(0.0);
    plain.frame(DT);
    plain.frame(DT);
    let s = &plain.state.samples;
    let p0 = s[s.len() - 2];
    let p1 = s[s.len() - 1];
    assert!(((p1.1 - p0.1) - DT).abs() < 1e-9);
    assert!(((p1.2 - p0.2) - DT * 0.5).abs() < 1e-9);
}

#[test]
fn stage_controls_fit_inside_default_sidebar_with_size_presets() {
    let pg = base().sizes(&[("Desktop Wide", (1280.0, 800.0))]);
    let mut rt = runtime_with(pg, Some(Some("Lab".into())), true);
    send(&mut rt, Request::Size(1));
    send(&mut rt, Request::Paused(true));
    for key in [
        "playground-time-pause",
        "playground-time-step",
        "playground-time-scale",
        "playground-reduce-motion",
        "playground-theme",
    ] {
        let r = find(&rt, key).unwrap_or_else(|| panic!("missing {key}")).rect;
        assert!(r[2] >= CONTROL - 0.5, "{key} squished to width {}", r[2]);
        assert!(r[0] + r[2] <= SIDEBAR + 0.5, "{key} overflowed sidebar: right={}", r[0] + r[2]);
    }
}
