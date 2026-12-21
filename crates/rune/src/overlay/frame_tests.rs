use super::{
    Gate, LoopGate, Turn, is_awaiting_frame, is_frameless, polls_only_when_drawing, record_presented,
    retained_reveal_presents, turn, wants_more,
};

/// A shown overlay present records `frame.first.presented`, stops pre-first-frame totals, and
/// lets `loop_waits` record `input.ready`; a hidden prewarm frame does none of those.
#[test]
fn shown_overlay_present_records_first_presented_mark_and_prewarm_does_not() {
    let _marks = crate::marks::test_scope();
    let has = |name: &str| crate::marks::marks().iter().any(|(n, _)| *n == name);

    // Prewarm draws while hidden: must not record `frame.first.presented` or stop totals.
    record_presented(true, false);
    assert!(!has("frame.first.presented"), "a hidden prewarm frame must not record frame.first.presented");
    assert!(crate::marks::counting(), "a hidden prewarm frame must not stop startup totals");

    // A shown overlay present records `frame.first.presented` and lets `input.ready` follow.
    record_presented(false, false);
    assert!(has("frame.first.presented"), "a shown overlay present must record frame.first.presented");
    assert!(!crate::marks::counting(), "a shown overlay present must stop startup totals");
    crate::marks::loop_waits();
    assert!(has("input.ready"), "input.ready follows once an overlay presents");

    // Retained macOS panels expose their prewarmed pixels on reveal without drawing again.
    assert!(retained_reveal_presents(true, false, true));
    assert!(!retained_reveal_presents(false, false, true));
    assert!(!retained_reveal_presents(true, true, true));
    assert!(!retained_reveal_presents(true, false, false));
}

#[test]
fn layer_frame_callback_gates_present_stops_poll_and_releases_on_device_loss() {
    let now = crate::time::now();
    let base = Gate {
        prewarm: false,
        occluded: false,
        awaiting_frame: true,
        dirty: true,
        idle: false,
        retry: None,
        missed_this_turn: false,
        held: false,
    };

    // While a layer frame callback is outstanding, a dirty or animating overlay skips acquire and
    // present instead of blocking inside vkQueuePresentKHR.
    assert_eq!(turn(base, || now), Turn::AwaitingFrame);
    assert_eq!(turn(Gate { dirty: false, idle: false, ..base }, || now), Turn::AwaitingFrame);
    // A resting overlay still rests without counting a skipped frame.
    assert_eq!(turn(Gate { dirty: false, idle: true, ..base }, || now), Turn::Rest);
    // Once wl_callback.done arrives, drawing resumes immediately.
    assert_eq!(turn(Gate { awaiting_frame: false, ..base }, || now), Turn::Draw);
    // Prewarm draws regardless of frame-callback gating.
    assert_eq!(turn(Gate { prewarm: true, ..base }, || now), Turn::Draw);

    // An animating layer overlay awaiting its callback returns more = false (no ControlFlow::Poll);
    // other non-macOS surfaces without a pending callback keep polling while animating.
    assert!(!wants_more(false, true));
    assert!(!wants_more(true, true));
    assert!(wants_more(false, false));
    assert!(!wants_more(true, false));

    // Device loss clears the wait: if the device died before/during present, nothing was committed
    // so the callback will never arrive and the surface must fall through to teardown.
    assert!(is_awaiting_frame(false, false));
    assert!(!is_awaiting_frame(true, false));
    assert!(!is_awaiting_frame(false, true));
    assert!(!is_awaiting_frame(true, true));

    // Awaiting a frame callback counts as frameless and polls-only while drawing.
    assert!(is_frameless(true, false, true));
    assert!(!is_frameless(true, false, false));
    assert!(polls_only_when_drawing(true, false, true));
    assert!(!polls_only_when_drawing(true, false, false));
}

#[test]
fn overlay_loop_gate_allows_clean_frame_and_rejects_every_blocker() {
    let clean = LoopGate::default();
    assert!(clean.allowed(), "clean shown overlay frame may take loop-only path");

    let cases = [
        ("dirty", LoopGate { dirty: true, ..clean }),
        ("input_waiting", LoopGate { input_waiting: true, ..clean }),
        ("hidden", LoopGate { hidden: true, ..clean }),
        ("prewarm", LoopGate { prewarm: true, ..clean }),
        ("first_surface_frame", LoopGate { first_surface_frame: true, ..clean }),
        ("awaiting_frame", LoopGate { awaiting_frame: true, ..clean }),
        ("has_compositor", LoopGate { has_compositor: true, ..clean }),
        ("app_wake_pending", LoopGate { app_wake_pending: true, ..clean }),
        ("native_blocking", LoopGate { native_blocking: true, ..clean }),
    ];
    for (name, gate) in cases {
        assert!(!gate.allowed(), "{name} must fall back to an ordinary overlay frame");
    }
}

#[test]
fn overlay_rotating_icon_takes_loop_step_and_falls_back_on_input_wake_configure_and_host_blockers() {
    use std::cell::Cell;
    use std::time::Duration;

    use super::super::presence::Presence;
    use super::super::sizing::WaylandResizeEvent;
    use super::super::{AppSpec, Overlay, OverlaySpec};
    use crate::{Color, Cx, El, Icon, LoopSpec, Tx, el};

    const SPINNER: Icon = Icon {
        name: "panel-spinner",
        view: 16.0,
        body: r#"<path d="M8 2 A6 6 0 1 1 2 8" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
    };

    #[derive(Default)]
    struct PanelState {
        label: u32,
        polls: u32,
        views: Cell<u32>,
    }

    fn panel_view(s: &PanelState, _: &mut Cx<PanelState>) -> El {
        s.views.set(s.views.get() + 1);
        el().key("root")
            .size(160.0, 48.0)
            .child(
                crate::icon(&SPINNER, 20.0)
                    .key("spin")
                    .absolute(16.0, 12.0)
                    .color(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .child(
                el().key("badge")
                    .absolute(48.0, 12.0)
                    .size(12.0 + s.label as f32, 12.0)
                    .fill(Color::WHITE),
            )
    }

    fn counting_poll(s: &mut PanelState, _: f64, _: &mut Tx) -> bool {
        s.polls += 1;
        false
    }

    let app = AppSpec {
        poll: Some(counting_poll),
        ..AppSpec::new("spinner-panel", (160.0, 48.0), PanelState::default, panel_view)
    };
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("spinner-panel", app.size, panel_view).options(Default::default()),
        PanelState::default(),
        &app,
    );
    overlay.rt.set_system_reduced_motion(false);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.resume_live();

    let frame_dt = Duration::from_micros(16_667);
    let mut now = crate::time::now();
    overlay.clock = crate::frame::clock::FrameClock::new(now);

    // 1. First frame of a new surface takes an ordinary frame even if dirty were cleared.
    overlay.dirty = false;
    assert!(!overlay.loop_gate(false, true, false).allowed(), "first surface frame must decline loop-only");
    let first = overlay.step_runtime_frame(now, false, true, false);
    assert!(first.animating, "rotating icon keeps overlay animating");
    assert!(first.looped.is_none(), "first frame of a new surface runs an ordinary frame");

    let polls0 = overlay.rt.state.polls;
    let views0 = overlay.rt.state.views.get();
    let commits0 = overlay.rt.stats.commits;
    let paints0 = overlay.rt.core().paint_count();
    let glyph_angle = |ov: &Overlay<PanelState>| -> f32 {
        ov.rt
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .expect("spinner glyph instance")
            .params[0]
    };
    let mut prev_angle = glyph_angle(&overlay);

    // 2. Steady frames with only the rotating icon take RuntimeCore::loop_step: zero poll,
    //    zero view rebuild, zero commits, zero paint walk, while advancing the rotation angle.
    for _ in 0..4 {
        now += frame_dt;
        let step = overlay.step_runtime_frame(now, false, false, false);
        assert!(step.animating, "rotation loop stays animating");
        assert!(step.looped.as_ref().is_some_and(|p| !p.is_empty()), "steady frame must take loop_step");
        let next_angle = glyph_angle(&overlay);
        assert_ne!(next_angle, prev_angle, "loop_step must advance the rotating icon angle");
        prev_angle = next_angle;
    }
    assert_eq!(overlay.rt.state.polls, polls0, "loop_step must skip poll");
    assert_eq!(overlay.rt.state.views.get(), views0, "loop_step must skip view rebuild");
    assert_eq!(overlay.rt.stats.commits, commits0, "loop_step must skip commits");
    assert_eq!(overlay.rt.core().paint_count(), paints0, "loop_step must skip full-tree paint walk");

    // 3. Input (pointer move / click) marks dirty -> next frame takes an ordinary frame, then
    //    steady frames resume loop_step.
    overlay.left_button(true, Some((20.0, 20.0)));
    assert!(overlay.dirty);
    now += frame_dt;
    let after_input = overlay.step_runtime_frame(now, false, false, false);
    assert!(after_input.looped.is_none(), "input must force an ordinary frame");
    assert!(overlay.rt.state.polls > polls0, "ordinary frame after input runs poll");
    now += frame_dt;
    let resumed_after_input = overlay.step_runtime_frame(now, false, false, false);
    assert!(resumed_after_input.looped.is_some(), "steady frame after input resumes loop_step");

    // 4. Handle wake mutating state -> ordinary frame, then resumes loop_step.
    let views_before_wake = overlay.rt.state.views.get();
    let paints_before_wake = overlay.rt.core().paint_count();
    overlay.apply_wake(false, vec![Box::new(|s: &mut PanelState, tx: &mut Tx| {
        s.label += 1;
        tx.instant();
        true
    })]);
    assert!(overlay.dirty);
    now += frame_dt;
    let after_wake = overlay.step_runtime_frame(now, false, false, false);
    assert!(after_wake.looped.is_none(), "state wake must force an ordinary frame");
    assert!(overlay.rt.state.views.get() > views_before_wake, "ordinary frame after wake rebuilds view");
    assert!(overlay.rt.core().paint_count() > paints_before_wake, "ordinary frame after wake repaints");
    now += frame_dt;
    let resumed_after_wake = overlay.step_runtime_frame(now, false, false, false);
    assert!(resumed_after_wake.looped.is_some(), "steady frame after wake resumes loop_step");

    // 5. Configure (Wayland configure resize / dirty) -> ordinary frame, then resumes loop_step.
    overlay.wayland_resize.step(WaylandResizeEvent::RequestResize((180, 48)));
    assert!(overlay.loop_gate(false, false, false).awaiting_frame, "pending Wayland resize blocks loop-only");
    assert!(!overlay.loop_gate(false, false, false).allowed());
    overlay.wayland_resize.step(WaylandResizeEvent::Configured((180, 48)));
    overlay.dirty = true;
    now += frame_dt;
    let after_configure = overlay.step_runtime_frame(now, false, false, false);
    assert!(after_configure.looped.is_none(), "configure must force an ordinary frame");
    now += frame_dt;
    let resumed_after_configure = overlay.step_runtime_frame(now, false, false, false);
    assert!(resumed_after_configure.looped.is_some(), "steady frame after configure resumes loop_step");

    // 6. In-flight app wake gate, Wayland frame callback, prewarm, hidden, and native blockers
    //    each decline loop-only frames.
    let wake_gate = crate::window::WakeGate::new();
    let waker = wake_gate.waker(|| true);
    overlay.core.app_woken = Some(wake_gate.clone());
    waker();
    assert!(overlay.loop_gate(false, false, false).app_wake_pending);
    now += frame_dt;
    let during_wake_flight = overlay.step_runtime_frame(now, false, false, false);
    assert!(during_wake_flight.looped.is_none(), "in-flight app wake must force an ordinary frame");
    wake_gate.clear();

    overlay.core.layer_frame_pending = true;
    assert!(!overlay.loop_gate(false, false, false).allowed(), "awaiting Wayland frame callback blocks loop-only");
    overlay.core.layer_frame_pending = false;

    assert!(!overlay.loop_gate(true, false, false).allowed(), "prewarm blocks loop-only");
    assert!(!overlay.loop_gate(false, false, true).allowed(), "native blocker blocks loop-only");

    overlay.presence = Presence::Hidden { release_at: None };
    assert!(!overlay.loop_gate(false, false, false).allowed(), "hidden overlay blocks loop-only");
    overlay.presence = Presence::Shown { occluded: true };
    assert!(!overlay.loop_gate(false, false, false).allowed(), "occluded overlay blocks loop-only");
    overlay.presence = Presence::Shown { occluded: false };

    // Final check: once blockers clear, steady loop-only frames resume cleanly.
    now += frame_dt;
    let final_step = overlay.step_runtime_frame(now, false, false, false);
    assert!(final_step.looped.is_some(), "steady overlay resumes loop_step once blockers clear");
}

#[test]
fn overlay_idle_after_stays_false_during_tooltip_fade_and_rests_on_landing() {
    use std::time::Duration;
    use crate::{Cx, El, Env, HelpLook, Runtime, col, el};

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(false).delay(0.5).fade(0.1, 0.1, 1.0));
        col()
            .key("root")
            .size(320.0, 160.0)
            .child(el().key("btn").size(120.0, 32.0).help("Overlay tooltip"))
    }

    let mut rt = Runtime::new((), view, (320.0, 160.0), Env::new(false, 1.0));
    rt.set_live_visible(true);
    let wall_start = crate::time::now();
    let check_120hz = |rt: &mut Runtime<()>| -> (bool, bool) {
        rt.wall_start = Some(wall_start);
        let now = wall_start + Duration::from_secs_f64(rt.clock);
        let next_tick = Some(now + Duration::from_millis(6));
        let timer_wants = crate::window::timer_wants_frame_core(rt.core(), next_tick);
        let idle = super::idle_after(rt.core(), false, next_tick);
        rt.wall_start = None;
        (timer_wants, idle)
    };

    rt.frame(0.0);
    rt.pointer_move(40.0, 16.0);
    rt.frame(0.01);
    assert!(!rt.frame(0.50), "tooltip fade must not set RuntimeCore::animating = true");
    assert!(rt.core().tooltip_fading());
    assert!(!super::idle_after(rt.core(), false, None), "idle_after must be false mid-fade with next_tick = None");
    let (timer_wants0, idle_120hz0) = check_120hz(&mut rt);
    assert!(!timer_wants0, "120 Hz mid-vblank precedes 8.33 ms RESUME_STEP fade wake");
    assert!(!idle_120hz0, "idle_after must be false mid-fade under 120 Hz next_tick");

    // Intermediate overlay-only fade tick stays non-idle under both None and 120 Hz next_tick.
    let build_gen0 = rt.tree.build_gen;
    let paint0 = rt.core().paint_count();
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.tree.build_gen, build_gen0);
    assert_eq!(rt.core().paint_count(), paint0 + 1);
    assert!(rt.core().tooltip_fading());
    assert!(!super::idle_after(rt.core(), false, None));
    let (timer_wants1, idle_120hz1) = check_120hz(&mut rt);
    assert!(!timer_wants1);
    assert!(!idle_120hz1);

    // Landing frame completes the fade and returns idle_after == true.
    assert!(!rt.frame(0.12));
    assert_eq!(rt.tree.build_gen, build_gen0);
    assert!(!rt.core().tooltip_fading());
    assert_eq!(rt.core().motion_wake_deadline(), None);
    assert!(super::idle_after(rt.core(), false, None), "idle_after must return true on landing");
    let (timer_wants_land, idle_120hz_land) = check_120hz(&mut rt);
    assert!(!timer_wants_land);
    assert!(idle_120hz_land, "idle_after must return true on landing under 120 Hz next_tick");
}
