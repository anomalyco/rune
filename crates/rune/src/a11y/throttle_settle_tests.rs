//! Unit tests for trailing 150 ms geometry settle debounce, `SettleCooldown`,
//! non-spatial `AnimSource` filtering, and concurrent `streaming + live_size_springs` deferral.

use std::time::Duration;

use crate::a11y::AccessibilityLink;
use crate::a11y::throttle::{
    Effect, Event, GEOMETRY_SETTLE_DEBOUNCE, MOTION_MAX_DEFER, SYNC_INTERVAL, State,
    adaptive_interval, step, step_with_interval,
};
use crate::runtime::AnimSource;
use crate::{Cx, El, Env, GrowthSpec, Live as LiveValue, Runtime, Spring, col, el, row, text};

#[test]
fn geometry_settle_debounce_coalesces_extends_caps_and_enters_settle_cooldown() {
    assert_eq!(GEOMETRY_SETTLE_DEBOUNCE, Duration::from_millis(150));
    let t0 = crate::time::now();
    let mut state = State::default();
    let turn = |now, motion, urgent, geom| Event::Turn {
        now,
        motion,
        streaming: false,
        urgent,
        geometry_only_dirty: geom,
    };

    // Pure semantic turn at Rest flushes at 0 ms.
    let fx: Vec<_> = step(&mut state, turn(t0, false, false, false)).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);

    // Unsmoothed geometry-only turn (motion == false) enters Defer with 150 ms settle_due.
    assert!(step(&mut state, turn(t0, false, false, true)).is_empty());
    assert_eq!(
        state,
        State::Defer {
            cap_due: t0 + MOTION_MAX_DEFER,
            settle_due: t0 + GEOMETRY_SETTLE_DEBOUNCE,
        }
    );
    assert_eq!(state.deadline(), Some(t0 + GEOMETRY_SETTLE_DEBOUNCE));

    // Repeated geometry-only turn extends settle_due without pushing cap_due.
    let t1 = t0 + Duration::from_millis(60);
    assert!(step(&mut state, turn(t1, false, false, true)).is_empty());
    let expected_settle = t1 + GEOMETRY_SETTLE_DEBOUNCE;
    assert_eq!(
        state,
        State::Defer {
            cap_due: t0 + MOTION_MAX_DEFER,
            settle_due: expected_settle,
        }
    );
    assert_eq!(state.deadline(), Some(expected_settle));

    // Quiet turn 1 ms before settle_due stays deferred without extending settle_due.
    assert!(step(&mut state, turn(expected_settle - Duration::from_millis(1), false, false, false)).is_empty());
    assert_eq!(state.deadline(), Some(expected_settle));

    // Quiet turn at settle_due flushes once into SettleCooldown with no idle wake timer.
    let fx: Vec<_> = step(&mut state, turn(expected_settle, false, false, false)).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::SettleCooldown { last_sync: expected_settle });
    assert_eq!(state.deadline(), None);

    // Back-to-back micro-animation inside SettleCooldown re-enters Defer without Frame-0 sync
    // and respects adaptive backoff interval when larger than GEOMETRY_SETTLE_DEBOUNCE.
    let t_micro = expected_settle + Duration::from_millis(20);
    let slow_interval = Duration::from_millis(250);
    assert!(step_with_interval(&mut state, turn(t_micro, false, false, true), slow_interval).is_empty());
    assert_eq!(
        state,
        State::Defer {
            cap_due: t_micro + MOTION_MAX_DEFER,
            settle_due: expected_settle + slow_interval,
        }
    );

    // Repeated geometry-only turns every 100 ms flush at the 1000 ms hard cap into SettleCooldown.
    let cap = t_micro + MOTION_MAX_DEFER;
    for ms in (100u64..1000).step_by(100) {
        let now = t_micro + Duration::from_millis(ms);
        assert!(step_with_interval(&mut state, turn(now, false, false, true), SYNC_INTERVAL).is_empty());
    }
    let fx: Vec<_> = step(&mut state, turn(cap, false, false, true)).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::SettleCooldown { last_sync: cap });
    assert_eq!(state.deadline(), None);

    // Urgent turn inside SettleCooldown and inside Defer flushes immediately (0 ms).
    let t_u1 = cap + Duration::from_millis(10);
    assert_eq!(step(&mut state, turn(t_u1, false, true, false)).into_iter().collect::<Vec<_>>(), [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert!(step(&mut state, turn(t_u1, false, false, true)).is_empty());
    let t_u2 = t_u1 + Duration::from_millis(10);
    assert_eq!(step(&mut state, turn(t_u2, false, true, false)).into_iter().collect::<Vec<_>>(), [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
}

#[test]
fn non_spatial_anim_sources_do_not_arm_defer_while_unsmoothed_live_offset_does() {
    struct App {
        offset: LiveValue<[f32; 2]>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("root")
            .size(300.0, 120.0)
            .child(
                el().key("mover")
                    .role("button")
                    .label("Mover")
                    .size(80.0, 24.0)
                    .live_offset(&s.offset),
            )
    }

    let offset = LiveValue::new([0.0_f32, 0.0]);
    let mut rt = Runtime::new(App { offset: offset.clone() }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "NonSpatial");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());
    assert_eq!(throttle, State::Rest);

    // Non-spatial AnimSource bits with unchanged drawn_gen must not falsely arm State::Defer.
    let mut now = t0;
    for bit in [
        AnimSource::CARET_PULSE,
        AnimSource::ICON_ANIM,
        AnimSource::LOOP,
        AnimSource::TEXT_FILL,
        AnimSource::VIDEO,
        AnimSource::SHADER_CLOCK,
    ] {
        now += Duration::from_millis(16);
        rt.core_mut().set_anim_state_for_test(true, bit, bit != AnimSource::TEXT_FILL);
        assert!(
            !rt.core().semantic_view().spatial_non_streaming_motion_active(),
            "non-spatial bit {bit} must not report spatial motion",
        );
        let _ = link.update_paced(rt.core_mut(), &mut throttle, now);
        assert!(!throttle.is_deferred(), "non-spatial bit {bit} must not arm State::Defer");
        assert_eq!(throttle, State::Rest);
        assert_eq!(throttle.deadline(), None);
    }
    for bit in [
        AnimSource::TRACKS,
        AnimSource::LIVE,
        AnimSource::SCROLL,
        AnimSource::SCALE_SETTLE,
        AnimSource::TEXT_FLIGHT,
    ] {
        rt.core_mut().set_anim_state_for_test(true, bit, true);
        assert!(
            rt.core().semantic_view().spatial_non_streaming_motion_active(),
            "spatial bit {bit} must report spatial motion",
        );
    }
    rt.core_mut().set_anim_state_for_test(false, 0, false);

    // Unsmoothed live_offset (rt.animating == false, drawn_gen bumped) arms 150 ms trailing Defer.
    let t_move = now + Duration::from_millis(16);
    offset.set([32.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().animating);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_move).is_none());
    assert_eq!(
        throttle,
        State::Defer {
            cap_due: t_move + MOTION_MAX_DEFER,
            settle_due: t_move + GEOMETRY_SETTLE_DEBOUNCE,
        }
    );
    let t_settle = t_move + GEOMETRY_SETTLE_DEBOUNCE;
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_settle).is_some());
    assert_eq!(throttle, State::SettleCooldown { last_sync: t_settle });
}

#[test]
fn concurrent_streaming_and_live_size_springs_stay_deferred_mid_slide() {
    struct SlideStreamApp {
        live_w: LiveValue<f32>,
        content: String,
        clicks: u32,
    }
    fn view(s: &SlideStreamApp, _: &mut Cx<SlideStreamApp>) -> El {
        let mut growth = GrowthSpec::default();
        growth.spring = Spring::new(0.4, 0.0);
        row()
            .key("root")
            .size(640.0, 240.0)
            .child(
                el().key("sidebar")
                    .live_width(s.live_w.smooth(Spring::new(0.4, 0.0)))
                    .h(240.0),
            )
            .child(
                col()
                    .size(400.0, 240.0)
                    .child(
                        el().key("action")
                            .role("button")
                            .label(format!("Clicks {}", s.clicks))
                            .size(120.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut SlideStreamApp| s.clicks += 1),
                    )
                    .child(el().key("sib").role("button").label("Sibling").size(120.0, 24.0))
                    .child(
                        col().key("stack").growth(growth).w_full().child(
                            text(s.content.clone())
                                .key("stream")
                                .w_full()
                                .wrap()
                                .font(crate::tok::type_::BODY)
                                .reveal(0.35),
                        ),
                    ),
            )
    }

    let live_w = LiveValue::new(80.0_f32);
    let mut rt = Runtime::new(
        SlideStreamApp {
            live_w: live_w.clone(),
            content: "seed".to_owned(),
            clicks: 0,
        },
        view,
        (640.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "SlideStream");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    let sib_id = init.nodes.iter().find(|(_, n)| n.author_id() == Some("sib")).unwrap().0;

    // Start live_size_springs AND a streaming commit concurrently.
    live_w.set(220.0);
    rt.update(|s, _| s.content.push_str(" streaming token one"));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_live_size_springs());
    assert!(rt.core().a11y_streaming_active());
    assert!(rt.core().semantic_view().spatial_non_streaming_motion_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0).is_none(),
        "concurrent streaming + live_size_springs must stay in State::Defer instead of emitting mid-slide",
    );
    assert!(throttle.is_deferred());

    // Follow-up streaming token mid-slide also stays deferred.
    rt.update(|s, _| s.content.push_str(" streaming token two"));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_live_size_springs());
    assert!(rt.core().a11y_streaming_active());
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16)).is_none());
    assert!(throttle.is_deferred());

    // Urgent click mid-slide stays in Defer (BoundsMode::DeferInMotion) and suppresses bounds-only sibling.
    let (ax, ay) = rt.find("action").expect("action");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    let mid = link
        .update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(32))
        .expect("urgent click flushes mid-slide");
    assert!(throttle.is_deferred());
    assert!(!mid.nodes.iter().any(|(id, _)| *id == sib_id), "sibling bounds must stay deferred");
}

#[test]
fn settle_cooldown_flushes_non_geometry_and_commit_free_title_immediately() {
    let t0 = crate::time::now();
    let mut state = State::SettleCooldown { last_sync: t0 };
    assert_eq!(state.deadline(), None);
    let fx: Vec<_> = step(
        &mut state,
        Event::Turn {
            now: t0 + Duration::from_millis(10),
            motion: false,
            streaming: false,
            urgent: false,
            geometry_only_dirty: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    struct App {
        offset: LiveValue<[f32; 2]>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().key("root").size(300.0, 120.0).child(
            el().key("mover")
                .role("button")
                .label("Mover")
                .size(80.0, 24.0)
                .live_offset(&s.offset),
        )
    }

    let offset = LiveValue::new([0.0_f32, 0.0]);
    let mut rt = Runtime::new(App { offset: offset.clone() }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Initial");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    let t_move = t0 + Duration::from_millis(16);
    offset.set([24.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_move).is_none());
    let t_settle = t_move + GEOMETRY_SETTLE_DEBOUNCE;
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_settle).is_some());
    assert_eq!(throttle, State::SettleCooldown { last_sync: t_settle });

    // Commit-free Tx::set_title inside SettleCooldown must flush immediately (0 ms) instead of
    // stranding behind a cooldown with deadline() == None.
    let commits_before = rt.stats.commits;
    assert!(!rt.update_if(|_, tx| {
        tx.set_title("Renamed During Cooldown");
        false
    }));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before);
    let upd = link
        .update_paced(rt.core_mut(), &mut throttle, t_settle + Duration::from_millis(10))
        .expect("commit-free Tx::set_title during SettleCooldown must flush immediately");
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
    assert!(
        upd.nodes
            .iter()
            .any(|(id, n)| *id == crate::a11y::tree::ROOT && n.label() == Some("Renamed During Cooldown")),
        "root label must reflect updated window title",
    );
}

#[test]
fn single_movement_followed_by_unchanged_turns_flushes_at_settle_not_cap() {
    struct App {
        offset: LiveValue<[f32; 2]>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().key("root").size(300.0, 120.0).child(
            el().key("mover")
                .role("button")
                .label("Mover")
                .size(80.0, 24.0)
                .live_offset(&s.offset),
        )
    }

    let offset = LiveValue::new([0.0_f32, 0.0]);
    let mut rt = Runtime::new(App { offset: offset.clone() }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "TrailingDebounce");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    let (mover_id, mover_init) = init.nodes.iter().find(|(_, n)| n.author_id() == Some("mover")).unwrap();
    let mover_id = *mover_id;
    let init_x0 = mover_init.bounds().unwrap().x0;

    let t_move = t0 + Duration::from_millis(16);
    offset.set([40.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().animating);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_move).is_none());
    let expected_settle = t_move + GEOMETRY_SETTLE_DEBOUNCE;
    assert_eq!(throttle.deadline(), Some(expected_settle));

    // Unchanged host turns must not push settle_due out toward MOTION_MAX_DEFER (1000 ms).
    for ms in [40u64, 80, 120, 149] {
        rt.frame(1.0 / 60.0);
        assert!(link.update_paced(rt.core_mut(), &mut throttle, t_move + Duration::from_millis(ms)).is_none());
        assert_eq!(
            throttle.deadline(),
            Some(expected_settle),
            "unchanged turn at +{ms} ms must not extend settle_due",
        );
    }

    let flushed = link
        .update_paced(rt.core_mut(), &mut throttle, expected_settle)
        .expect("single movement must flush at 150 ms settle, not 1000 ms cap");
    assert_eq!(throttle, State::SettleCooldown { last_sync: expected_settle });
    let x0_after = flushed
        .nodes
        .iter()
        .find(|(id, _)| *id == mover_id)
        .and_then(|(_, n)| n.bounds())
        .expect("mover bounds emitted on settle")
        .x0;
    assert!((x0_after - (init_x0 + 40.0)).abs() < 0.5);

    // An actual follow-up movement extends settle_due, while a subsequent unchanged turn does not.
    let t_m2 = expected_settle + Duration::from_millis(20);
    offset.set([80.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_m2).is_none());
    let t_m3 = t_m2 + Duration::from_millis(60);
    offset.set([100.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_m3).is_none());
    let expected_settle2 = t_m3 + GEOMETRY_SETTLE_DEBOUNCE;
    assert_eq!(throttle.deadline(), Some(expected_settle2));
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_m3 + Duration::from_millis(80)).is_none());
    assert_eq!(throttle.deadline(), Some(expected_settle2));
    let flushed2 = link
        .update_paced(rt.core_mut(), &mut throttle, expected_settle2)
        .expect("second burst must flush 150 ms after last movement");
    let x0_final = flushed2
        .nodes
        .iter()
        .find(|(id, _)| *id == mover_id)
        .and_then(|(_, n)| n.bounds())
        .expect("final mover bounds emitted")
        .x0;
    assert!((x0_final - (init_x0 + 100.0)).abs() < 0.5);
}

#[test]
fn adaptive_cooldown_deadline_floor_preserved_when_extending_defer() {
    let t0 = crate::time::now();
    let slow_interval = adaptive_interval(Duration::from_millis(55));
    assert_eq!(slow_interval, Duration::from_millis(440));
    let floor = t0 + slow_interval;
    let mut state = State::SettleCooldown { last_sync: t0 };
    let turn = |now, motion, urgent, geom| Event::Turn {
        now,
        motion,
        streaming: false,
        urgent,
        geometry_only_dirty: geom,
    };

    // Re-entering Defer at +16 ms inside SettleCooldown sets settle_due to the 440 ms floor.
    let t_enter = t0 + Duration::from_millis(16);
    let cap = t_enter + MOTION_MAX_DEFER;
    assert!(
        step_with_interval(&mut state, turn(t_enter, true, false, true), slow_interval).is_empty()
    );
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: floor });

    // Follow-up motion frame at +32 ms must not shorten settle_due backward to +182 ms.
    let t_motion = t0 + Duration::from_millis(32);
    assert!(
        step_with_interval(&mut state, turn(t_motion, true, false, true), slow_interval).is_empty()
    );
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: floor });
    assert_eq!(state.deadline(), Some(floor));

    // Follow-up geometry-only turn (even with a smaller interval) also preserves the floor.
    let t_geom = t0 + Duration::from_millis(48);
    assert!(
        step_with_interval(&mut state, turn(t_geom, false, false, true), SYNC_INTERVAL).is_empty()
    );
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: floor });

    // Urgent motion turn at +64 ms flushes immediately while preserving the 440 ms floor.
    let t_urgent = t0 + Duration::from_millis(64);
    let fx: Vec<_> =
        step_with_interval(&mut state, turn(t_urgent, true, true, false), SYNC_INTERVAL)
            .into_iter()
            .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: floor });
    assert_eq!(state.deadline(), Some(floor));

    // Quiet branch stays deferred past +182 ms and flushes once the 440 ms floor is reached.
    let mut quiet = state;
    assert!(step(&mut quiet, turn(t0 + Duration::from_millis(182), false, false, false)).is_empty());
    assert!(step(&mut quiet, turn(floor - Duration::from_millis(1), false, false, false)).is_empty());
    let fx: Vec<_> = step(&mut quiet, turn(floor, false, false, false)).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(quiet, State::SettleCooldown { last_sync: floor });

    // Once now + GEOMETRY_SETTLE_DEBOUNCE exceeds the floor, settle_due extends normally.
    let t_later = t0 + Duration::from_millis(350);
    let extended = t_later + GEOMETRY_SETTLE_DEBOUNCE;
    assert!(extended > floor);
    assert!(
        step_with_interval(&mut state, turn(t_later, true, false, true), slow_interval).is_empty()
    );
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: extended });
    assert_eq!(state.deadline(), Some(extended));
}
