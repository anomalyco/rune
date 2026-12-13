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
    Effect, Event, MAX_ADAPTIVE_INTERVAL, MOTION_MAX_DEFER, SYNC_INTERVAL, State,
    adaptive_interval, step_with_interval,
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

    // Geometry-only live_width spring enters Defer without Frame-0 SyncNow or an 80 ms timer;
    // deadline() exposes strictly the 1000 ms safety cap.
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_none());
    assert_eq!(throttle, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

    let layout_gen1 = rt.core().frame.live_layout_gen;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().frame.live_text_gen, text_gen0);
    assert!(rt.core().frame.live_layout_gen > layout_gen1);
    assert!(!rt.core().a11y_urgent());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16))
            .is_none(),
        "consecutive live_width spring ticks must remain deferred",
    );
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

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

    // First streaming frame syncs at `t0`.
    let fx: Vec<_> = step_with_interval(
        &mut state,
        Event::Turn {
            now: t0,
            motion: false,
            streaming: true,
            urgent: false,
        },
        SYNC_INTERVAL,
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);

    // Full sync took 55 ms: record completion time AFTER tree update + dispatch return.
    let dispatch_dur = Duration::from_millis(55);
    let t_done = t0 + dispatch_dur;
    state.record_sync_finished(t_done);
    assert_eq!(state, State::Cooldown { last_sync: t_done });

    let interval = adaptive_interval(dispatch_dur);
    assert_eq!(interval, Duration::from_millis(110));

    // Next frame arrives 16 ms after sync finished (71 ms after `t0`, which would have been
    // nearly expired under a pre-dispatch 80 ms timestamp). Must NOT fire immediately!
    let t_next = t_done + Duration::from_millis(16);
    assert!(
        step_with_interval(
            &mut state,
            Event::Turn {
                now: t_next,
                motion: false,
                streaming: true,
                urgent: false,
            },
            interval,
        )
        .is_empty(),
        "post-dispatch adaptive cooldown must prevent back-to-back syncs",
    );
    assert_eq!(state.deadline(), Some(t_done + interval));

    // Still held at 100 ms after sync finished.
    assert!(
        step_with_interval(
            &mut state,
            Event::Turn {
                now: t_done + Duration::from_millis(100),
                motion: false,
                streaming: true,
                urgent: false,
            },
            interval,
        )
        .is_empty(),
    );

    // Flushes cleanly once the full adaptive post-sync cooldown elapses.
    let fx: Vec<_> = step_with_interval(
        &mut state,
        Event::Turn {
            now: t_done + interval,
            motion: false,
            streaming: true,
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

#[test]
fn motion_defer_holds_past_80ms_without_timer_honors_1000ms_cap_and_flushes_urgent_semantic() {
    use crate::a11y::tree::dirty_state;
    use crate::{LiveRegion, TextEdit, text_input};

    struct App {
        live_w: LiveValue<f32>,
        modal_open: bool,
        edit: TextEdit,
        slider_val: f64,
        checked: bool,
        selected: bool,
        expanded: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col()
            .key("root")
            .size(360.0, 280.0)
            .child(
                el().key("pane")
                    .role("region")
                    .label("Pane")
                    .live_width(s.live_w.smooth(Spring::new(0.4, 0.0)))
                    .h(40.0),
            )
            .child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("editor")
                    .label("Editor")
                    .single_line()
                    .w(200.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
            .child(
                el().key("vol")
                    .role("slider")
                    .label("Volume")
                    .range_value(s.slider_val, 0.0, 100.0)
                    .size(120.0, 20.0),
            )
            .child(
                el().key("chk")
                    .role("checkbox")
                    .label("Mute")
                    .checked(s.checked)
                    .size(80.0, 20.0),
            )
            .child(
                el().key("tab-item")
                    .role("tab")
                    .label("Details")
                    .focus_selected(s.selected)
                    .size(80.0, 20.0),
            )
            .child(
                el().key("disclosure")
                    .role("button")
                    .label("Options")
                    .expanded(s.expanded)
                    .size(80.0, 20.0),
            );
        if s.modal_open {
            root = root.child(
                el().key("menu")
                    .role("dialog")
                    .label("Menu")
                    .size(160.0, 80.0)
                    .modal(true, |s: &mut App| s.modal_open = false),
            );
        }
        root
    }

    let live_w = LiveValue::new(100.0_f32);
    let mut rt = Runtime::new(
        App {
            live_w: live_w.clone(),
            modal_open: false,
            edit: TextEdit::default(),
            slider_val: 25.0,
            checked: false,
            selected: false,
            expanded: false,
        },
        view,
        (360.0, 280.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "MotionDefer");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    // Start a geometry-only live_width spring: dirty_state reports geometry_dirty only.
    live_w.set(240.0);
    rt.frame(1.0 / 60.0);
    let d = dirty_state(rt.core().semantic_view());
    assert!(!d.urgent_semantic_dirty);
    assert!(d.geometry_dirty);

    // Frame 0 through 999 ms stay deferred with ZERO mid-animation fires; deadline is strictly
    // the 1000 ms safety cap (never 80 ms).
    for ms in [0u64, 16, 80, 160, 500, 999] {
        rt.frame(1.0 / 60.0);
        // Keep the spring perpetually active for the cap test.
        if ms == 500 {
            live_w.set(120.0);
        }
        assert!(
            link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(ms))
                .is_none(),
            "geometry-only motion at +{ms} ms must hold in Defer without mid-animation flush",
        );
        assert!(throttle.is_deferred());
        assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));
    }

    // At 1000 ms (MOTION_MAX_DEFER), perpetual motion flushes once so screen readers never starve.
    let t_cap = t0 + MOTION_MAX_DEFER;
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap).is_some(),
        "1000 ms perpetual-motion safety cap must flush",
    );
    assert_eq!(throttle, State::Defer { cap_due: t_cap + MOTION_MAX_DEFER });
    assert_eq!(throttle.deadline(), Some(t_cap + MOTION_MAX_DEFER));

    // Urgent semantic & interactive control changes flush immediately (0 ms) during motion:
    // focus, input edit, slider value, checkbox toggle, selection, non-modal expanded, modal,
    // and announcement.
    live_w.set(240.0);
    let _ = rt.update_if(|_, tx| {
        tx.focus("editor", true);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(8))
            .is_some(),
        "focus change must flush immediately during deferred motion",
    );

    rt.update(|s, _| {
        s.edit.text.push_str("abc");
        s.edit.anchor = 3;
        s.edit.focus = 3;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(16))
            .is_some(),
        "focused input edit must flush immediately during deferred motion",
    );

    rt.update(|s, _| s.slider_val = 75.0);
    rt.frame(1.0 / 60.0);
    assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(20))
            .is_some(),
        "slider numeric value change must flush immediately during deferred motion",
    );

    rt.update(|s, _| s.checked = true);
    rt.frame(1.0 / 60.0);
    assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(24))
            .is_some(),
        "checkbox toggled change must flush immediately during deferred motion",
    );

    rt.update(|s, _| s.selected = true);
    rt.frame(1.0 / 60.0);
    assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(28))
            .is_some(),
        "selected state change must flush immediately during deferred motion",
    );

    rt.update(|s, _| s.expanded = true);
    rt.frame(1.0 / 60.0);
    assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(32))
            .is_some(),
        "non-modal expanded/collapsed toggle must flush immediately during deferred motion",
    );

    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(36))
            .is_some(),
        "modal open must flush immediately during deferred motion",
    );

    let _ = rt.update_if(|_, tx| {
        tx.announce("Menu opened", LiveRegion::Polite);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(40))
            .is_some(),
        "Tx::announce must flush immediately during deferred motion",
    );

    // Close modal and settle motion: clearing motion flushes final bounds and returns to Rest.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    let _ = link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(44));
    live_w.set(200.0);
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(56))
            .is_none(),
    );
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_non_streaming_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_non_streaming_motion_active());
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_cap + Duration::from_millis(72))
        .expect("clearing motion must flush deferred geometry immediately");
    assert_eq!(throttle, State::Rest);
    assert!(
        settled
            .nodes
            .iter()
            .any(|(_, n)| n.author_id() == Some("pane")
                && n.bounds().is_some_and(|b| (b.width() - 200.0).abs() < 1.0)),
    );
}

#[test]
fn full_sync_duration_measures_tree_update_plus_dispatch_for_adaptive_interval() {
    use std::cell::Cell;

    struct S {
        content: String,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(320.0, 160.0)
            .child(
                text(s.content.clone())
                    .key("stream")
                    .w_full()
                    .wrap()
                    .font(crate::tok::type_::BODY)
                    .reveal(0.25),
            )
    }

    let mut rt = Runtime::new(
        S {
            content: "hello".to_owned(),
        },
        view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let mut last_sync_dur = Duration::ZERO;
    let base = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "FullSyncDur");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, base).is_some());

    // Simulate a streaming sync where tree building took 45 ms and OS push_update took 15 ms
    // (60 ms total -> adaptive_interval = 120 ms, NOT 80 ms from the 15 ms dispatch alone).
    rt.update(|s, _| s.content.push_str(" world"));
    rt.frame(1.0 / 120.0);
    assert!(rt.core().a11y_streaming_active());

    let clock = Cell::new(base);
    let calls = Cell::new(0u8);
    let synced = link.sync_paced_with(
        rt.core_mut(),
        &mut throttle,
        &mut last_sync_dur,
        || {
            let c = calls.get();
            calls.set(c + 1);
            if c == 0 {
                // Before `update_paced_with_interval`: returns `base`.
                clock.get()
            } else {
                // After `update_paced_with_interval` (45 ms) + `dispatch` (15 ms) = +60 ms.
                clock.get() + Duration::from_millis(60)
            }
        },
        |_rt, _update| {
            // Even if dispatch itself took only 15 ms, total sync work was 45 ms + 15 ms = 60 ms.
        },
    );
    assert!(synced);
    assert_eq!(last_sync_dur, Duration::from_millis(60));
    assert_eq!(adaptive_interval(last_sync_dur), Duration::from_millis(120));
    assert_eq!(
        throttle,
        State::Cooldown {
            last_sync: base + Duration::from_millis(60)
        },
    );

    // Follow-up streaming commit 90 ms after completion is STILL held because adaptive_interval
    // reflects the full 60 ms sync (120 ms cooldown), not the 15 ms dispatch alone (80 ms).
    rt.update(|s, _| s.content.push_str(" again"));
    rt.frame(1.0 / 120.0);
    let t_mid = base + Duration::from_millis(150);
    let synced_mid = link.sync_paced_with(
        rt.core_mut(),
        &mut throttle,
        &mut last_sync_dur,
        || t_mid,
        |_rt, _update| {},
    );
    assert!(
        !synced_mid,
        "90 ms after 60 ms full sync must stay held inside 120 ms adaptive interval",
    );
    assert_eq!(throttle.deadline(), Some(base + Duration::from_millis(180)));
}
