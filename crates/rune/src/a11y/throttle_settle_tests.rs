//! Unit tests for trailing 150 ms geometry settle debounce, `SettleCooldown`,
//! non-spatial `AnimSource` filtering, and concurrent `streaming + live_size_springs` deferral.

use std::time::Duration;

use crate::a11y::AccessibilityLink;
use crate::a11y::throttle::{
    Effect, Event, GEOMETRY_SETTLE_DEBOUNCE, MOTION_MAX_DEFER, SYNC_INTERVAL, State, step,
    step_with_interval,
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
