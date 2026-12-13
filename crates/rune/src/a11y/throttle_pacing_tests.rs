//! Tests for Trace 5 (`anomalyco/opencode-rune#3653`) accessibility pacing fixes:
//! 1. `live_width` springs bump `live_layout_gen` (NOT `live_text_gen`) and are paced rather than
//!    `urgent_non_commit`, while genuine `LiveText` mutations remain urgent.
//! 2. Post-dispatch cooldown (`record_sync_finished`) and adaptive pacing intervals
//!    (`SYNC_INTERVAL.max(last_sync_dur * 2)` capped at `MAX_ADAPTIVE_INTERVAL`) prevent slow UIA
//!    dispatches from expiring their own cooldown and firing on every frame.
//! 3. `Stamp::animating` flipping `true -> false` without geometry, visibility, commit, text, or
//!    scroll changes skips `walk_cached` + `dispatch`, while real layout springs settling still
//!    publish their final bounds.

use std::time::Duration;

use super::{
    Effect, Event, MAX_ADAPTIVE_INTERVAL, SYNC_INTERVAL, State, adaptive_interval,
    step_with_interval,
};
use crate::a11y::AccessibilityLink;
use crate::{Cx, El, Env, Live as LiveValue, LiveText, Runtime, Spring, col, el, text};

#[test]
fn live_width_spring_bumps_live_layout_gen_only_and_is_paced_while_live_text_stays_urgent() {
    struct App {
        live_w: LiveValue<f32>,
        live_status: LiveText,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("root")
            .size(360.0, 200.0)
            .child(
                el().key("bar")
                    .role("button")
                    .label("Sidebar")
                    .live_width(s.live_w.smooth(Spring::new(0.25, 0.0)))
                    .h(24.0),
            )
            .child(text("ready").key("status").live_text(&s.live_status).h(20.0))
    }

    let live_w = LiveValue::new(80.0_f32);
    let live_status = LiveText::new("ready");
    let mut rt = Runtime::new(
        App {
            live_w: live_w.clone(),
            live_status: live_status.clone(),
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "LiveLayout");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    let text_gen0 = rt.core().frame.live_text_gen;
    let layout_gen0 = rt.core().frame.live_layout_gen;

    // Triggering a `live_width` spring must advance `live_layout_gen` ONLY (not `live_text_gen`),
    // arm `a11y_motion_active`, and stay non-urgent (`a11y_urgent() == false`).
    live_w.set(220.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().frame.live_text_gen,
        text_gen0,
        "live_width spring must not increment live_text_gen",
    );
    assert!(
        rt.core().frame.live_layout_gen > layout_gen0,
        "live_width spring must increment live_layout_gen",
    );
    assert!(rt.core().a11y_motion_active());
    assert!(
        !rt.core().a11y_urgent(),
        "geometry-only live_width spring must not trigger urgent_non_commit",
    );

    // First frame enters Cooldown; follow-up spring ticks within the interval are paced (None).
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());
    assert_eq!(throttle, State::Cooldown { last_sync: t0 });

    let layout_gen1 = rt.core().frame.live_layout_gen;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().frame.live_text_gen, text_gen0);
    assert!(rt.core().frame.live_layout_gen > layout_gen1);
    assert!(!rt.core().a11y_urgent());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16))
            .is_none(),
        "consecutive live_width spring ticks inside cooldown must be paced",
    );
    assert_eq!(throttle.deadline(), Some(t0 + SYNC_INTERVAL));

    // Genuine LiveText mutation still increments `live_text_gen` and flushes urgently at 0 ms.
    let t_text = t0 + Duration::from_millis(24);
    live_status.set("streaming...");
    rt.frame(1.0 / 60.0);
    assert!(rt.core().frame.live_text_gen > text_gen0);
    assert!(
        rt.core().a11y_urgent(),
        "genuine LiveText mutation must remain urgent",
    );
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_text).is_some(),
        "LiveText mutation must flush immediately during active live_width spring",
    );

    // Let the spring settle; the settled geometry update is detected via `Stamp::live_layout`.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_motion_active());
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_text + SYNC_INTERVAL)
        .expect("settled live_width geometry must emit final bounds");
    assert!(
        settled
            .nodes
            .iter()
            .any(|(_, n)| n.author_id() == Some("bar")
                && n.bounds().is_some_and(|b| (b.width() - 220.0).abs() < 1.0)),
        "settled tree update must carry final 220 px width for bar",
    );
}

#[test]
fn post_dispatch_cooldown_and_adaptive_interval_prevent_slow_sync_self_trigger() {
    assert_eq!(adaptive_interval(Duration::ZERO), SYNC_INTERVAL);
    assert_eq!(adaptive_interval(Duration::from_millis(20)), SYNC_INTERVAL);
    assert_eq!(
        adaptive_interval(Duration::from_millis(55)),
        Duration::from_millis(110),
    );
    assert_eq!(
        adaptive_interval(Duration::from_millis(101)),
        Duration::from_millis(202),
    );
    assert_eq!(
        adaptive_interval(Duration::from_millis(200)),
        MAX_ADAPTIVE_INTERVAL,
    );

    let t0 = crate::time::now();
    let mut state = State::default();

    // First motion frame syncs at `t0`.
    let fx: Vec<_> = step_with_interval(
        &mut state,
        Event::Turn {
            now: t0,
            motion: true,
            streaming: false,
            urgent: false,
        },
        SYNC_INTERVAL,
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);

    // Dispatch took 55 ms: record completion time AFTER dispatch returns.
    let dispatch_dur = Duration::from_millis(55);
    let t_done = t0 + dispatch_dur;
    state.record_sync_finished(t_done);
    assert_eq!(state, State::Cooldown { last_sync: t_done });

    let interval = adaptive_interval(dispatch_dur);
    assert_eq!(interval, Duration::from_millis(110));

    // Next frame arrives 16 ms after dispatch finished (71 ms after `t0`, which would have been
    // nearly expired under a pre-dispatch 80 ms timestamp). Must NOT fire immediately!
    let t_next = t_done + Duration::from_millis(16);
    assert!(
        step_with_interval(
            &mut state,
            Event::Turn {
                now: t_next,
                motion: true,
                streaming: false,
                urgent: false,
            },
            interval,
        )
        .is_empty(),
        "post-dispatch adaptive cooldown must prevent back-to-back syncs",
    );
    assert_eq!(state.deadline(), Some(t_done + interval));

    // Still held at 100 ms after dispatch finished.
    assert!(
        step_with_interval(
            &mut state,
            Event::Turn {
                now: t_done + Duration::from_millis(100),
                motion: true,
                streaming: false,
                urgent: false,
            },
            interval,
        )
        .is_empty(),
    );

    // Flushes cleanly once the full adaptive post-dispatch cooldown elapses.
    let fx: Vec<_> = step_with_interval(
        &mut state,
        Event::Turn {
            now: t_done + interval,
            motion: true,
            streaming: false,
            urgent: false,
        },
        interval,
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Cooldown { last_sync: t_done + interval });
}

#[test]
fn animating_flag_flip_without_geometry_change_skips_full_walk_and_dispatch() {
    struct App {
        hot: bool,
        wide: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("root")
            .size(300.0, 200.0)
            .child(
                el().key("badge")
                    .role("button")
                    .label("Status")
                    .w(if s.wide { 180.0 } else { 100.0 })
                    .h(30.0)
                    .opacity(if s.hot { 0.5 } else { 1.0 }),
            )
    }

    let mut rt = Runtime::new(
        App {
            hot: false,
            wide: false,
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.a11y_activate("Anim");
    assert!(rt.a11y_update().is_some());

    // 1. Paint-only color spring: initial commit updates once with `animating == true`.
    rt.update(|s, tx| {
        s.hot = true;
        tx.motion(Spring::new(0.2, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().animating);
    assert!(rt.a11y_update().is_some());

    // Run until color spring settles (`animating: true -> false`) with zero geometry change.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().animating {
            break;
        }
    }
    assert!(!rt.core().animating);
    assert!(
        rt.a11y_update().is_none(),
        "animating true -> false without geometry/commit/text/scroll change must not rebuild tree",
    );

    // 2. Real layout spring: initial commit captures intermediate width while `animating == true`,
    //    and settling (`animating: true -> false`) DOES emit the final settled bounds.
    rt.update(|s, tx| {
        s.wide = true;
        tx.motion(Spring::new(0.25, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().animating);
    assert!(rt.a11y_update().is_some());

    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().animating {
            break;
        }
    }
    assert!(!rt.core().animating);
    let settled = rt
        .a11y_update()
        .expect("layout spring settling must emit updated final bounds");
    assert!(
        settled
            .nodes
            .iter()
            .any(|(_, n)| n.author_id() == Some("badge")
                && n.bounds().is_some_and(|b| (b.width() - 180.0).abs() < 1.0)),
    );
}