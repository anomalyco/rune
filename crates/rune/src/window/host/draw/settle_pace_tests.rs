use std::time::Duration;

use super::machine::{
    PresentTiming, SettlePaceAction, UNPACED_PROBE_INTERVAL, UNPACED_STREAK, UnpacedMode,
    UnpacedPresent,
};
use crate::PresentedOutcome;
use crate::time::Instant;
use crate::window::host::after_presented::has_wayland_presented_feedback;
use crate::window::surface::TIMER_FRAME;
use crate::window::surface::poll_pace::VSyncGrid;

fn grid_60hz(anchor: Instant) -> VSyncGrid {
    VSyncGrid {
        timebase: anchor,
        interval: TIMER_FRAME,
    }
}

fn grid_240hz(anchor: Instant) -> VSyncGrid {
    VSyncGrid {
        timebase: anchor,
        interval: Duration::from_nanos(1_000_000_000 / 240),
    }
}

fn enter_unpaced_60hz(t0: Instant) -> (UnpacedPresent, Instant) {
    let mut pace = UnpacedPresent::default();
    let mut now = t0;
    for step in 0..=UNPACED_STREAK {
        pace.on_frame_begin(step == 0);
        let _action = pace.on_present_non_idle(PresentTiming {
            frame_start: now,
            post_acquire: now,
            submitted: now + Duration::from_micros(200),
            grid: grid_60hz(now),
            external_wake: step == 0,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        now += Duration::from_micros(200);
    }
    assert!(matches!(pace.mode(), UnpacedMode::Unpaced { .. }));
    (pace, now)
}

#[test]
fn unpaced_present_bounds_feedbackless_60hz_and_schedules_zero_idle_redraws() {
    let t0 = crate::time::now();
    for work in [Duration::from_micros(500), Duration::from_millis(8)] {
        let mut pace = UnpacedPresent::default();
        let grid = grid_60hz(t0);
        let mut now = t0;
        let end_1s = t0 + Duration::from_secs(1);
        let end_2s = t0 + Duration::from_secs(2);

        // Initial external wake starts the animation at t0.
        pace.on_frame_begin(true);
        let mut scheduled_first_sec = 0u32;
        let mut scheduled_second_sec = 0u32;
        let mut next_action = pace.on_present_non_idle(PresentTiming {
            frame_start: now,
            post_acquire: now,
            submitted: now + work,
            grid,
            external_wake: true,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        now += work;

        loop {
            match next_action {
                SettlePaceAction::ImmediateRedraw => {}
                SettlePaceAction::DeferUntil(at) => {
                    assert_eq!(pace.deadline(), Some(at));
                    assert!(at > now, "deferred deadline must be strictly in the future");
                    if at > end_2s {
                        break;
                    }
                    now = at;
                    assert!(pace.take_due(now), "deadline must fire at due instant");
                    assert_eq!(pace.deadline(), None);
                }
            }
            if now > end_2s {
                break;
            }
            if now <= end_1s {
                scheduled_first_sec += 1;
            } else {
                scheduled_second_sec += 1;
            }
            pace.on_frame_begin(false);
            let frame_start = now;
            let submitted = frame_start + work;
            next_action = pace.on_present_non_idle(PresentTiming {
                frame_start,
                post_acquire: frame_start,
                submitted,
                grid: grid_60hz(frame_start),
                external_wake: false,
                vsync_enabled: true,
                compositor_wait_armed: false,
            });
            now = submitted;
        }

        assert!(
            matches!(pace.mode(), UnpacedMode::Unpaced { .. }),
            "feedbackless loop must engage Unpaced mode (work={work:?})"
        );
        assert!(
            scheduled_first_sec <= 61,
            "first second must schedule <= 61 frames at 60 Hz (work={work:?}), got {scheduled_first_sec}"
        );
        assert!(
            (59..=61).contains(&scheduled_second_sec),
            "steady second must schedule 59..=61 frames at 60 Hz (work={work:?}), got {scheduled_second_sec}"
        );

        // Settling idle clears any pending deadline and schedules 0 self-redraws.
        pace.on_idle();
        assert_eq!(
            pace.deadline(),
            None,
            "idle window must arm zero self-redraw deadlines"
        );
        assert!(!pace.take_due(end_2s + Duration::from_secs(10)));
    }
}

#[test]
fn unpaced_present_bounds_feedbackless_60hz_with_3ms_acquire_dispatch_delay() {
    let t0 = crate::time::now();
    let cases = [
        (
            Duration::from_micros(1_500),
            Duration::from_micros(1_500),
            Duration::from_micros(500),
        ),
        (
            Duration::ZERO,
            Duration::from_millis(3),
            Duration::from_millis(2),
        ),
        (
            Duration::from_millis(3),
            Duration::ZERO,
            Duration::from_millis(4),
        ),
    ];

    for (dispatch_delay, acquire_delay, work) in cases {
        let mut pace = UnpacedPresent::default();
        let grid = grid_60hz(t0);
        let mut now = t0;
        let end_1s = t0 + Duration::from_secs(1);
        let end_2s = t0 + Duration::from_secs(2);

        pace.on_frame_begin(true);
        let mut scheduled_first_sec = 0u32;
        let mut scheduled_second_sec = 0u32;
        let first_post_acquire = now + acquire_delay;
        let first_submitted = first_post_acquire + work;
        let mut next_action = pace.on_present_non_idle(PresentTiming {
            frame_start: now,
            post_acquire: first_post_acquire,
            submitted: first_submitted,
            grid,
            external_wake: true,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        now = first_submitted;

        loop {
            match next_action {
                SettlePaceAction::ImmediateRedraw => {
                    now += dispatch_delay;
                }
                SettlePaceAction::DeferUntil(at) => {
                    assert_eq!(pace.deadline(), Some(at));
                    assert!(at > now, "deferred deadline must be strictly in the future");
                    if at > end_2s {
                        break;
                    }
                    now = at;
                    assert!(pace.take_due(now), "deadline must fire at due instant");
                    assert_eq!(pace.deadline(), None);
                    now += dispatch_delay;
                }
            }
            if now > end_2s {
                break;
            }
            if now <= end_1s {
                scheduled_first_sec += 1;
            } else {
                scheduled_second_sec += 1;
            }
            pace.on_frame_begin(false);
            let frame_start = now;
            let post_acquire = frame_start + acquire_delay;
            let submitted = post_acquire + work;
            next_action = pace.on_present_non_idle(PresentTiming {
                frame_start,
                post_acquire,
                submitted,
                grid: grid_60hz(frame_start),
                external_wake: false,
                vsync_enabled: true,
                compositor_wait_armed: false,
            });
            now = submitted;
        }

        assert!(
            matches!(pace.mode(), UnpacedMode::Unpaced { .. }),
            "3 ms dispatch/acquire delay must still engage Unpaced mode (dispatch={dispatch_delay:?}, acquire={acquire_delay:?}, work={work:?})"
        );
        assert!(
            scheduled_first_sec <= 61,
            "first second must schedule <= 61 frames with 3 ms delay (dispatch={dispatch_delay:?}, acquire={acquire_delay:?}, work={work:?}), got {scheduled_first_sec}"
        );
        assert!(
            (59..=61).contains(&scheduled_second_sec),
            "steady second must schedule 59..=61 frames with 3 ms delay (dispatch={dispatch_delay:?}, acquire={acquire_delay:?}, work={work:?}), got {scheduled_second_sec}"
        );

        pace.on_idle();
        assert_eq!(
            pace.deadline(),
            None,
            "idle window must arm zero self-redraw deadlines"
        );
    }
}

#[test]
fn unpaced_present_allows_immediate_input_wake_and_ignores_external_bursts() {
    let t0 = crate::time::now();
    let grid = grid_60hz(t0);
    let mut pace = UnpacedPresent::default();

    // Rapid external input bursts (1 ms apart) must never trip Unpaced mode.
    for i in 0..8u32 {
        let start = t0 + Duration::from_millis(u64::from(i));
        pace.on_frame_begin(true);
        let action = pace.on_present_non_idle(PresentTiming {
            frame_start: start,
            post_acquire: start,
            submitted: start + Duration::from_micros(300),
            grid,
            external_wake: true,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        assert_eq!(action, SettlePaceAction::ImmediateRedraw);
        assert_eq!(pace.mode(), UnpacedMode::Authoritative);
        assert_eq!(pace.deadline(), None);
    }

    // Drive feedbackless self-redraws into Unpaced mode.
    let (mut pace, now) = enter_unpaced_60hz(t0 + Duration::from_millis(20));
    let pending = pace.deadline().expect("deferred deadline armed");

    // Input arrives 4 ms later (well before `pending`): wakes immediately and cancels old deadline.
    let input_at = now + Duration::from_millis(4);
    assert!(input_at < pending);
    pace.on_frame_begin(true);
    assert_eq!(
        pace.deadline(),
        None,
        "immediate input wake must cancel stale deferred deadline"
    );
    let after_input = pace.on_present_non_idle(PresentTiming {
        frame_start: input_at,
        post_acquire: input_at,
        submitted: input_at + Duration::from_micros(300),
        grid: grid_60hz(input_at),
        external_wake: true,
        vsync_enabled: true,
        compositor_wait_armed: false,
    });
    assert_eq!(
        after_input,
        SettlePaceAction::DeferUntil(pending),
        "after an early input frame, self-redraws stay locked to the next grid tick"
    );
}

#[test]
fn unpaced_present_exits_immediately_on_compositor_callback_before_probe() {
    let t0 = crate::time::now();

    // 1. Authoritative Wayland/compositor callback arrives on frame 1 of Unpaced (long before
    //    the 120-frame fallback probe): exits immediately and reports the cancelled deadline so
    //    the host wakes right away without stalling.
    let (mut wayland_cb, now) = enter_unpaced_60hz(t0);
    assert_eq!(wayland_cb.mode(), UnpacedMode::Unpaced { paced_frames: 0 });
    assert!(wayland_cb.deadline().is_some());
    assert!(
        wayland_cb.on_compositor_feedback(),
        "cancelling a deferred self-redraw deadline must request an immediate handoff redraw"
    );
    assert_eq!(wayland_cb.mode(), UnpacedMode::Authoritative);
    assert_eq!(wayland_cb.deadline(), None);

    // Follow-up frame stays in Authoritative mode and requests immediately (zero double-pacing).
    let handoff_start = now + Duration::from_millis(1);
    wayland_cb.on_frame_begin(false);
    let act = wayland_cb.on_present_non_idle(PresentTiming {
        frame_start: handoff_start,
        post_acquire: handoff_start,
        submitted: handoff_start + Duration::from_micros(500),
        grid: grid_60hz(handoff_start),
        external_wake: false,
        vsync_enabled: true,
        compositor_wait_armed: false,
    });
    assert_eq!(act, SettlePaceAction::ImmediateRedraw);
    assert_eq!(wayland_cb.mode(), UnpacedMode::Authoritative);
    assert_eq!(wayland_cb.deadline(), None);

    // 2. Late compositor callback arriving while idle exits Unpaced cleanly without requesting a
    //    spurious redraw (zero idle redraws).
    let (mut idle_cb, _) = enter_unpaced_60hz(t0);
    idle_cb.on_idle();
    assert_eq!(idle_cb.deadline(), None);
    assert!(
        !idle_cb.on_compositor_feedback(),
        "late compositor callback while idle must never wake an idle window"
    );
    assert_eq!(idle_cb.mode(), UnpacedMode::Authoritative);
    assert_eq!(idle_cb.deadline(), None);

    // 3. Direct DXGI Slot wait exits Unpaced on frame 1 with zero pending deadline.
    let (mut dxgi_wait, now) = enter_unpaced_60hz(t0);
    dxgi_wait.on_compositor_wait(now);
    assert_eq!(dxgi_wait.mode(), UnpacedMode::Authoritative);
    assert_eq!(dxgi_wait.deadline(), None);
}

#[test]
fn wayland_presented_none_feedback_exits_unpaced_immediately() {
    let t0 = crate::time::now();
    let (mut pace, _) = enter_unpaced_60hz(t0);
    let pending = pace.deadline().expect("deferred deadline armed");

    // Empty and Discarded-only Wayland feedback batches must not trigger compositor handoff.
    assert!(!has_wayland_presented_feedback(&[]));
    let discarded = [(1, PresentedOutcome::Discarded)];
    let woke_on_discard =
        has_wayland_presented_feedback(&discarded) && pace.on_compositor_feedback();
    assert!(!woke_on_discard);
    assert_eq!(pace.mode(), UnpacedMode::Unpaced { paced_frames: 0 });
    assert_eq!(pace.deadline(), Some(pending));

    // A valid Wayland `Presented(None)` event (timestamp conversion unavailable) still proves
    // authoritative compositor feedback and exits Unpaced immediately without waiting for probe.
    let presented_none = [(2, PresentedOutcome::Presented(None))];
    let woke_on_presented_none =
        has_wayland_presented_feedback(&presented_none) && pace.on_compositor_feedback();
    assert!(
        woke_on_presented_none,
        "Presented(None) compositor feedback must cancel deferred deadline and request redraw"
    );
    assert_eq!(pace.mode(), UnpacedMode::Authoritative);
    assert_eq!(pace.deadline(), None);

    // Mixed batch (`Discarded` + `Presented(None)`) and timestamped `Presented(Some(_))` also
    // report compositor feedback.
    assert!(has_wayland_presented_feedback(&[
        (3, PresentedOutcome::Discarded),
        (4, PresentedOutcome::Presented(None)),
    ]));
    assert!(has_wayland_presented_feedback(&[(
        5,
        PresentedOutcome::Presented(Some(t0)),
    )]));

    // Late `Presented(None)` arriving while idle exits Unpaced without requesting a redraw.
    let (mut idle_pace, _) = enter_unpaced_60hz(t0);
    idle_pace.on_idle();
    let woke_while_idle = has_wayland_presented_feedback(&[(6, PresentedOutcome::Presented(None))])
        && idle_pace.on_compositor_feedback();
    assert!(
        !woke_while_idle,
        "late Presented(None) while idle must never wake an idle window"
    );
    assert_eq!(idle_pace.mode(), UnpacedMode::Authoritative);
    assert_eq!(idle_pace.deadline(), None);
}

#[test]
fn unpaced_present_hands_control_back_without_double_pacing_when_compositor_resumes() {
    let t0 = crate::time::now();

    // 1. Explicit Win32 DXGI Slot wait hands back immediately with zero pending deadline.
    let (mut dxgi, now) = enter_unpaced_60hz(t0);
    let act = dxgi.on_present_non_idle(PresentTiming {
        frame_start: now,
        post_acquire: now,
        submitted: now + Duration::from_micros(200),
        grid: grid_60hz(now),
        external_wake: false,
        vsync_enabled: true,
        compositor_wait_armed: true,
    });
    assert_eq!(act, SettlePaceAction::ImmediateRedraw);
    assert_eq!(dxgi.mode(), UnpacedMode::Authoritative);
    assert_eq!(dxgi.deadline(), None);

    // 2. Wayland wl_surface.frame callback resumes holding RedrawRequested after deadline fires.
    let (mut wayland, _) = enter_unpaced_60hz(t0);
    let due = wayland.deadline().expect("deferred");
    assert!(wayland.take_due(due));
    wayland.on_frame_begin(false);
    let held_start = due + Duration::from_millis(12);
    let act = wayland.on_present_non_idle(PresentTiming {
        frame_start: held_start,
        post_acquire: held_start,
        submitted: held_start + Duration::from_millis(1),
        grid: grid_60hz(held_start),
        external_wake: false,
        vsync_enabled: true,
        compositor_wait_armed: false,
    });
    assert_eq!(act, SettlePaceAction::ImmediateRedraw);
    assert_eq!(wayland.mode(), UnpacedMode::Authoritative);
    assert_eq!(wayland.deadline(), None);

    // 3. Fallback periodic probe catches in-phase restored compositor pacing when no explicit
    //    compositor callback arrived.
    let (mut probe, _) = enter_unpaced_60hz(t0);
    let mut due = probe.deadline().expect("deferred");
    let mut probe_triggered = false;
    for _ in 0..=UNPACED_PROBE_INTERVAL {
        assert!(probe.take_due(due));
        probe.on_frame_begin(false);
        let act = probe.on_present_non_idle(PresentTiming {
            frame_start: due,
            post_acquire: due,
            submitted: due + Duration::from_micros(300),
            grid: grid_60hz(due),
            external_wake: false,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        match act {
            SettlePaceAction::DeferUntil(next) => due = next,
            SettlePaceAction::ImmediateRedraw => {
                assert_eq!(probe.mode(), UnpacedMode::Probing);
                probe_triggered = true;
                break;
            }
        }
    }
    assert!(
        probe_triggered,
        "must periodically probe for restored compositor feedback"
    );
    probe.on_frame_begin(false);
    let real_vsync = due + TIMER_FRAME;
    let handoff = probe.on_present_non_idle(PresentTiming {
        frame_start: real_vsync,
        post_acquire: real_vsync,
        submitted: real_vsync + Duration::from_micros(500),
        grid: grid_60hz(real_vsync),
        external_wake: false,
        vsync_enabled: true,
        compositor_wait_armed: false,
    });
    assert_eq!(handoff, SettlePaceAction::ImmediateRedraw);
    assert_eq!(probe.mode(), UnpacedMode::Authoritative);
    assert_eq!(probe.deadline(), None);

    // 4. Display/surface change immediately resets Unpaced back to Authoritative.
    let (mut moved, _) = enter_unpaced_60hz(t0);
    moved.on_display_changed();
    assert_eq!(moved.mode(), UnpacedMode::Authoritative);
    assert_eq!(moved.deadline(), None);
}

#[test]
fn hardware_fifo_high_refresh_and_no_vsync_never_false_trigger_unpaced() {
    let t0 = crate::time::now();

    // 1. Hardware 3-image FIFO swap chain: frame 0 external, self #1 fills free image in 1 ms,
    //    self #2 blocks on VBlank for 14 ms -> stays Authoritative with zero software deadlines.
    let mut fifo = UnpacedPresent::default();
    fifo.on_frame_begin(true);
    assert_eq!(
        fifo.on_present_non_idle(PresentTiming {
            frame_start: t0,
            post_acquire: t0,
            submitted: t0 + Duration::from_millis(1),
            grid: grid_60hz(t0),
            external_wake: true,
            vsync_enabled: true,
            compositor_wait_armed: false,
        }),
        SettlePaceAction::ImmediateRedraw
    );
    let t1 = t0 + Duration::from_millis(1);
    fifo.on_frame_begin(false);
    assert_eq!(
        fifo.on_present_non_idle(PresentTiming {
            frame_start: t1,
            post_acquire: t1,
            submitted: t1 + Duration::from_millis(1),
            grid: grid_60hz(t1),
            external_wake: false,
            vsync_enabled: true,
            compositor_wait_armed: false,
        }),
        SettlePaceAction::ImmediateRedraw
    );
    let t2 = t1 + Duration::from_millis(1);
    fifo.on_frame_begin(false);
    assert_eq!(
        fifo.on_present_non_idle(PresentTiming {
            frame_start: t2,
            post_acquire: t2 + Duration::from_millis(14),
            submitted: t2 + Duration::from_millis(15),
            grid: grid_60hz(t2),
            external_wake: false,
            vsync_enabled: true,
            compositor_wait_armed: false,
        }),
        SettlePaceAction::ImmediateRedraw
    );
    assert_eq!(fifo.mode(), UnpacedMode::Authoritative);
    assert_eq!(fifo.deadline(), None);

    // 2. Real 240 Hz display on its validated 240 Hz refresh grid: compositor waits ~3.2 ms per
    //    frame (>= period / 2 and inter-present matches 4.167 ms), so it stays Authoritative.
    let mut hz240 = UnpacedPresent::default();
    let mut now = t0;
    for i in 0..20u32 {
        let external = i == 0;
        hz240.on_frame_begin(external);
        let start = if external {
            now
        } else {
            now + Duration::from_micros(3_200)
        };
        let submitted = start + Duration::from_micros(967);
        let act = hz240.on_present_non_idle(PresentTiming {
            frame_start: start,
            post_acquire: start,
            submitted,
            grid: grid_240hz(start),
            external_wake: external,
            vsync_enabled: true,
            compositor_wait_armed: false,
        });
        assert_eq!(act, SettlePaceAction::ImmediateRedraw);
        now = submitted;
    }
    assert_eq!(hz240.mode(), UnpacedMode::Authoritative);

    // 3. Explicit App::vsync(false) is never throttled.
    let mut no_vsync = UnpacedPresent::default();
    let mut now = t0;
    for i in 0..10u32 {
        no_vsync.on_frame_begin(i == 0);
        let act = no_vsync.on_present_non_idle(PresentTiming {
            frame_start: now,
            post_acquire: now,
            submitted: now + Duration::from_micros(200),
            grid: grid_60hz(now),
            external_wake: i == 0,
            vsync_enabled: false,
            compositor_wait_armed: false,
        });
        assert_eq!(act, SettlePaceAction::ImmediateRedraw);
        assert_eq!(no_vsync.deadline(), None);
        now += Duration::from_micros(200);
    }
}
#[test]
fn unchanged_active_redraw_deadline_allows_earlier_external_frame() {
    let now = crate::time::now();
    let grid = grid_240hz(now);
    let mut pace = UnpacedPresent::default();
    pace.on_keep_active_unchanged(now, grid);
    let due = pace.deadline().expect("unchanged frame needs another tick");
    assert_eq!(due, now + grid.interval);
    assert!(!pace.take_due(now));

    pace.on_frame_begin(true);
    assert_eq!(pace.deadline(), None);
    assert!(!pace.take_due(due));

    pace.on_keep_active_unchanged(due, grid);
    assert!(pace.take_due(due + grid.interval));
    assert_eq!(pace.deadline(), None);
}

#[test]
fn hz_to_millihertz_converts_valid_rates_and_rejects_invalid_values() {
    assert_eq!(super::hz_to_millihertz(60.0), Some(60_000));
    assert_eq!(super::hz_to_millihertz(144.0), Some(144_000));
    assert_eq!(super::hz_to_millihertz(119.88), Some(119_880));
    assert_eq!(super::hz_to_millihertz(0.0), None);
    assert_eq!(super::hz_to_millihertz(-0.0), None);
    assert_eq!(super::hz_to_millihertz(-60.0), None);
    assert_eq!(super::hz_to_millihertz(f64::NAN), None);
    assert_eq!(super::hz_to_millihertz(f64::INFINITY), None);
    assert_eq!(super::hz_to_millihertz(f64::NEG_INFINITY), None);
    assert_eq!(super::hz_to_millihertz(1e-9), None);
    assert_eq!(super::hz_to_millihertz(f64::MAX), None);
}

#[test]
fn on_drag_holds_macos_display_link_and_win11_compositor_pacer_warm_with_zero_duplicate_presents() {
    use super::super::quiet::{UnchangedPacing, settle_unchanged_core};
    use super::super::settle::evaluate_window_keep_active;
    use super::gesture_pacing_eligible;
    use crate::el::{Drag, col, el};
    use crate::platform::display_link_machine::{DisplayLinkCore, LinkState};
    use crate::window::surface::Presented;
    use crate::{Color, Cx, El, Env, Runtime};
    use rune_present::pacing::compositor_clock::{CompositorPacer, CompositorPacerState};

    assert!(gesture_pacing_eligible(true, false, false, false, true));
    assert!(!gesture_pacing_eligible(false, false, false, false, true));
    assert!(!gesture_pacing_eligible(true, true, false, false, true));
    assert!(!gesture_pacing_eligible(true, false, true, false, true));
    assert!(!gesture_pacing_eligible(true, false, false, true, true));
    assert!(!gesture_pacing_eligible(true, false, false, false, false));

    let config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 300,
        height: 300,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        col().size(300.0, 300.0).child(
            el().key("pad")
                .size(300.0, 300.0)
                .on_drag(|x: &mut f32, d: &mut Drag, _| {
                    *x = d.dx;
                })
                .child(el().key("knob").size(24.0, 24.0).offset(*x, 0.0).fill(Color::WHITE)),
        )
    }

    let period = Duration::from_nanos(1_000_000_000 / 120);
    let work = Duration::from_micros(500);
    let mut rt = Runtime::new(0.0f32, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.frame(0.0);
    let mut presented: Option<Presented> = None;
    let mut idle = Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(idle);

    let mut dl = DisplayLinkCore::new(period);
    let _ = dl.start();
    let mut pacer = CompositorPacer::new(Some(120.0));
    let mut now = crate::time::now();
    let (mut presents, mut duplicate_presents, mut skips, mut moves, mut seq) = (0u32, 0u32, 0u32, 0u32, 0u64);

    // 60 Hz drag updates against 120 Hz display ticks: 5 moving presents, 5 unchanged skips.
    for tick in 1..=10u64 {
        now += period;
        seq += 1;
        let is_move = tick % 2 == 1;
        if is_move {
            moves += 1;
            rt.pointer_move(50.0 + moves as f32 * 6.0, 50.0);
        }
        let (dl_opp, dl_rb) = dl.claim_with_rollback(Some(now + period * 3 / 2), now);
        assert!(dl_opp.target().is_some());
        let (cp_adm, cp_rb) = pacer.claim(seq, !is_move, now);
        assert!(cp_adm.admitted());
        let animating = rt.frame(period.as_secs_f64());
        let gesture_active = gesture_pacing_eligible(rt.core().input_gesture_active(), false, false, false, true);
        assert!(gesture_active);
        if !is_move && presented.as_ref().is_some_and(|p| p.unchanged_tick_core(rt.core(), &config)) {
            dl.unclaim(dl_rb);
            pacer.unclaim(cp_rb);
            let (action, settled_idle) = settle_unchanged_core(
                &mut presented, &mut idle, rt.core(), animating, false, None, gesture_active,
                false, false, false, 1, true, false, true,
            );
            assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
            assert!(!settled_idle);
            assert_eq!(dl.state(), LinkState::Active);
            assert_eq!(pacer.state(), CompositorPacerState::Active);
            skips += 1;
            continue;
        }
        if !is_move { duplicate_presents += 1; }
        presents += 1;
        let submitted = now + work;
        dl.presented(submitted);
        pacer.note_presented(Some(seq), submitted);
        idle = Presented::settle_core(&mut presented, rt.core(), &config, animating, None, true, false);
        let (eval_idle, keep_active) = evaluate_window_keep_active(rt.core(), animating, false, None, gesture_active, false);
        assert!(idle && eval_idle && keep_active);
        assert_eq!(dl.state(), LinkState::Active);
        assert_eq!(pacer.state(), CompositorPacerState::Active);
    }
    assert_eq!((presents, duplicate_presents, skips), (5, 0, 5));

    // Holding stationary past 200 ms stops keeping both pacers active with zero extra presents.
    let mut expired = false;
    for _ in 0..32 {
        now += period;
        seq += 1;
        let (dl_opp, dl_rb) = dl.claim_with_rollback(Some(now + period * 3 / 2), now);
        assert!(dl_opp.target().is_some());
        let (cp_adm, cp_rb) = pacer.claim(seq, true, now);
        assert!(cp_adm.admitted());
        let animating = rt.frame(period.as_secs_f64());
        assert!(presented.as_ref().is_some_and(|p| p.unchanged_tick_core(rt.core(), &config)));
        dl.unclaim(dl_rb);
        pacer.unclaim(cp_rb);
        let gesture_active = gesture_pacing_eligible(rt.core().input_gesture_active(), false, false, false, true);
        let (action, settled_idle) = settle_unchanged_core(
            &mut presented, &mut idle, rt.core(), animating, false, None, gesture_active,
            false, false, false, 1, true, false, true,
        );
        if gesture_active {
            assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
            assert!(!settled_idle);
        } else {
            assert_eq!(action, UnchangedPacing::CoastToIdle);
            assert!(settled_idle);
            let _ = dl.coast();
            pacer.coast_immediate();
            expired = true;
            break;
        }
    }
    assert!(expired);
    assert!(matches!(dl.state(), LinkState::Coasting { .. }));
    assert_eq!(pacer.state(), CompositorPacerState::Idle);
}

#[test]
fn unphased_continuous_scroll_holds_macos_pacing_across_short_gaps_and_settles() {
    use super::super::quiet::{UnchangedPacing, settle_unchanged_core};
    use super::gesture_pacing_eligible;
    use crate::el::{col, el};
    use crate::platform::display_link_machine::{
        DisplayLinkCore, LinkEffect, LinkState, UnphasedScrollAction, classify_unphased_scroll,
        unphased_scroll_grace,
    };
    use crate::window::surface::Presented;
    use crate::{Cx, El, Env, GesturePhase, Runtime, ScrollSpec, WheelEvent};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(el().size(200.0, 4000.0))
    }

    let config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 200,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 3,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let period = Duration::from_nanos(1_000_000_000 / 120);
    let grace = unphased_scroll_grace(period);
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_host_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    rt.frame(period.as_secs_f64());
    let mut presented: Option<Presented> = None;
    let mut idle = Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(idle);

    let mut dl = DisplayLinkCore::new(period);
    let _ = dl.start();
    let t0 = crate::time::now();
    let mut now = t0;

    // Non-continuous (notched) unphased wheel never arms the continuous-scroll grace window.
    assert_eq!(classify_unphased_scroll(false, 0.0, -1.0, false, false), UnphasedScrollAction::Ignore);
    assert_eq!(dl.unphased_scroll_hold_deadline(now), None);

    // Continuous unphased pixel scroll arriving every 2 refreshes (60 Hz mouse on 120 Hz display)
    // keeps pacing active across 1- and 2-tick quiet gaps without flipping wheel_gesture_active.
    let mut last_wheel = now;
    for tick in 0..6u32 {
        now = t0 + period * tick;
        if tick % 2 == 0 {
            last_wheel = now;
            rt.wheel_event(WheelEvent::new(0.0, -30.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true).notch(false));
            assert!(!rt.core().wheel_gesture_active(), "unphased scroll must not mark phased gesture active");
            assert_eq!(classify_unphased_scroll(true, 0.0, -30.0, false, false), UnphasedScrollAction::Hold);
            dl.note_precise_scroll(now, true);
            dl.note_unphased_precise_scroll(now);
            let animating = rt.frame(period.as_secs_f64());
            dl.presented(now + Duration::from_millis(1));
            idle = Presented::settle_core(&mut presented, rt.core(), &config, animating, None, true, false);
        }
        let due = dl.unphased_scroll_hold_deadline(now);
        assert_eq!(due, Some(last_wheel + grace));
        let keep = gesture_pacing_eligible(
            rt.core().input_gesture_active() || due.is_some(),
            false, false, false, true,
        );
        assert!(keep, "tick {tick} must stay warm within grace window");
        assert_eq!(dl.state(), LinkState::Active);
    }

    // Two quiet ticks after the last wheel event stay warm (16.7 ms < 25 ms) with zero presents;
    // the tick once `grace` elapses drops the hold and pauses CADisplayLink immediately.
    let mut settled_at = None;
    for step_idx in 1..=6u32 {
        let check = last_wheel + period * step_idx;
        let animating = rt.frame(period.as_secs_f64());
        let hold = dl.has_unphased_precise_scroll_hold(check);
        let keep = gesture_pacing_eligible(rt.core().input_gesture_active() || hold, false, false, false, true);
        let (action, settled_idle) = settle_unchanged_core(
            &mut presented, &mut idle, rt.core(), animating, false, None, keep,
            false, false, false, 1, true, false, true,
        );
        if step_idx <= 2 {
            assert!(hold && keep, "must survive 2-refresh gap at step {step_idx}");
            assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
            assert!(!settled_idle);
        } else if !hold {
            assert_eq!(dl.unphased_scroll_hold_deadline(check), None);
            assert_eq!(action, UnchangedPacing::CoastToIdle);
            assert!(settled_idle);
            assert_eq!(dl.coast_immediate().into_iter().collect::<Vec<_>>(), vec![LinkEffect::StopLink]);
            assert_eq!(dl.state(), LinkState::Stopped);
            settled_at = Some(step_idx);
            break;
        }
    }
    assert_eq!(settled_at, Some(3), "120 Hz hold must settle on the 3rd refresh (~25 ms)");

    // Phased trackpad end (`note_precise_scroll(_, false)` / `clear`) and `stop()` clear immediately.
    let _ = dl.start();
    dl.note_unphased_precise_scroll(now);
    assert!(dl.unphased_scroll_hold_deadline(now).is_some());
    dl.note_precise_scroll(now + Duration::from_millis(1), false);
    assert_eq!(dl.unphased_scroll_hold_deadline(now + Duration::from_millis(1)), None);

    dl.note_unphased_precise_scroll(now);
    dl.clear_unphased_precise_scroll();
    assert_eq!(dl.unphased_scroll_hold_deadline(now), None);

    dl.note_unphased_precise_scroll(now);
    let _ = dl.stop();
    assert_eq!(dl.unphased_scroll_hold_deadline(now), None);
}

#[test]
fn quiet_timer_frame_preserves_unphased_scroll_hold_until_expiry_and_respects_gates() {
    use super::super::quiet::{UnchangedPacing, settle_unchanged_core_with_hold};
    use super::gesture_pacing_eligible;
    use crate::el::{col, el};
    use crate::platform::display_link_machine::{DisplayLinkCore, LinkState, unphased_scroll_grace};
    use crate::window::surface::Presented;
    use crate::{Env, Runtime};

    let period = Duration::from_nanos(1_000_000_000 / 120);
    let grace = unphased_scroll_grace(period);
    let mut rt = Runtime::new((), |_: &(), _| col().child(el().size(10.0, 10.0)), (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut dl = DisplayLinkCore::new(period);
    let _ = dl.start();
    let t0 = crate::time::now();
    dl.note_unphased_precise_scroll(t0);
    let mid = t0 + period;
    let expired = t0 + grace;
    let mut presented: Option<Presented> = None;
    let mut idle = true;

    // Unchanged quiet timer frame (quiet_tick = false) inside grace keeps link active (no StopQuiet).
    let hold_mid = gesture_pacing_eligible(dl.has_unphased_precise_scroll_hold(mid), false, false, false, true);
    assert!(hold_mid);
    let (action, settled) = settle_unchanged_core_with_hold(
        &mut presented, &mut idle, rt.core(), false, false, None, false, hold_mid, false, false, false, 1, true, false, false,
    );
    assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
    assert!(!settled);
    assert_eq!(dl.state(), LinkState::Active);
    assert_eq!(dl.unphased_scroll_hold_deadline(mid), Some(expired));

    // Phased gesture without unphased hold remains suppressed when quiet_tick = false.
    let (action, _) = settle_unchanged_core_with_hold(
        &mut presented, &mut idle, rt.core(), false, false, None, true, false, false, false, false, 1, true, false, false,
    );
    assert_eq!(action, UnchangedPacing::StopQuiet);

    // Gating flags (hidden, live_resize, async_pending, !platform_paced/native_blocking) still stop.
    for (hidden, live_resize, async_pending, platform_paced) in [
        (true, false, false, true),
        (false, true, false, true),
        (false, false, true, true),
        (false, false, false, false),
    ] {
        let hold = gesture_pacing_eligible(dl.has_unphased_precise_scroll_hold(mid), hidden, live_resize, async_pending, platform_paced);
        assert!(!hold);
        let (action, _) = settle_unchanged_core_with_hold(
            &mut presented, &mut idle, rt.core(), false, false, None, false, hold, false, hidden, async_pending, 1, true, false, false,
        );
        assert_eq!(action, UnchangedPacing::StopQuiet);
    }

    // Once grace elapses, quiet_tick = false returns StopQuiet and clears/stops the link cleanly.
    assert!(!dl.has_unphased_precise_scroll_hold(expired));
    let (action, _) = settle_unchanged_core_with_hold(
        &mut presented, &mut idle, rt.core(), false, false, None, false, false, false, false, false, 1, true, false, false,
    );
    assert_eq!(action, UnchangedPacing::StopQuiet);
    let _ = dl.stop();
    assert_eq!(dl.state(), LinkState::Stopped);
    assert_eq!(dl.unphased_scroll_hold_deadline(expired), None);
}

#[test]
fn unchanged_cooldown_paces_autovsync_to_refresh_hz_without_idle_wake() {
    use crate::window::surface::poll_pace::validated_refresh_interval;

    let t0 = crate::time::now();
    let interval_165 = validated_refresh_interval(super::hz_to_millihertz(165.0));
    assert_eq!(interval_165, Duration::from_nanos(1_000_000_000_000 / 165_000));
    let grid_165 = VSyncGrid { timebase: t0, interval: interval_165 };

    // Keep-active unchanged uses the validated monitor refresh interval (~6.06 ms), not 60 Hz.
    let mut pace = UnpacedPresent::default();
    pace.on_keep_active_unchanged(t0, grid_165);
    assert_eq!(pace.deadline(), Some(t0 + interval_165));

    // Silent cooldown after StopQuiet/CoastToIdle arms no idle event-loop wakeup.
    pace.on_idle();
    pace.arm_unchanged_cooldown(t0, grid_165);
    assert_eq!(pace.deadline(), None);
    assert_eq!(pace.unchanged_cooldown_until, Some(t0 + interval_165));

    // Repeated early non-input wakes promote into one fixed deadline without extending it.
    assert!(pace.defer_unchanged_cooldown(t0 + Duration::from_micros(1_370)));
    assert_eq!(pace.deadline(), Some(t0 + interval_165));
    assert!(pace.defer_unchanged_cooldown(t0 + Duration::from_micros(2_740)));
    assert_eq!(pace.deadline(), Some(t0 + interval_165));
    assert!(!pace.take_due(t0 + Duration::from_millis(3)));

    // Once the refresh period elapses, take_due releases the redraw and clears cooldown state.
    assert!(pace.take_due(t0 + interval_165));
    assert_eq!(pace.deadline(), None);
    assert_eq!(pace.unchanged_cooldown_until, None);

    // Fresh input clears cooldown immediately; slow frames past the deadline do not defer.
    pace.arm_unchanged_cooldown(t0, grid_165);
    pace.clear_unchanged_cooldown();
    assert!(!pace.defer_unchanged_cooldown(t0 + Duration::from_millis(1)));
    pace.arm_unchanged_cooldown(t0, grid_165);
    assert!(!pace.defer_unchanged_cooldown(t0 + Duration::from_millis(7)));
    assert_eq!(pace.unchanged_cooldown_until, None);

    // Frame begin, present, compositor feedback, and display change all clear the cooldown.
    pace.arm_unchanged_cooldown(t0, grid_165);
    pace.on_frame_begin(true);
    assert_eq!(pace.unchanged_cooldown_until, None);
    pace.arm_unchanged_cooldown(t0, grid_165);
    let _ = pace.on_present_non_idle(PresentTiming {
        frame_start: t0, post_acquire: t0, submitted: t0 + Duration::from_micros(500),
        grid: grid_165, external_wake: true, vsync_enabled: true, compositor_wait_armed: false,
    });
    assert_eq!(pace.unchanged_cooldown_until, None);
    pace.arm_unchanged_cooldown(t0, grid_165);
    assert!(!pace.on_compositor_feedback());
    assert_eq!(pace.unchanged_cooldown_until, None);
    pace.arm_unchanged_cooldown(t0, grid_165);
    pace.on_display_changed();
    assert_eq!(pace.unchanged_cooldown_until, None);
}

#[test]
fn unchanged_cooldown_only_engages_for_vsync_swap_interval_modes() {
    use rune_gpu::PresentMode as M;
    for m in [M::AutoVsync, M::Fifo, M::FifoRelaxed] { assert!(super::win32_unchanged_cooldown_present_mode(m)); }
    for m in [M::Mailbox, M::Immediate, M::AutoNoVsync] { assert!(!super::win32_unchanged_cooldown_present_mode(m)); }
}
