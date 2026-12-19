//! Unit tests for `focus_only` during active animation, `announce_only` (skipping full tree
//! rebuilds), and pre-build `BoundsMode::DeferInMotion` slot suppression.

use std::time::Duration;

use rune_a11y::UpdateKind;

use super::*;
use crate::a11y::throttle::{GEOMETRY_SETTLE_DEBOUNCE, State as ThrottleState};
use crate::a11y::tree::update::{last_announce_only, last_prebuild_deferred};
use crate::runtime::AnimSource;
use crate::Spring;

#[test]
fn focus_only_fires_during_active_motion_defer_and_flushes_bounds_on_settle() {
    struct App {
        live_w: LiveValue<f32>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        row()
            .key("root")
            .size(600.0, 200.0)
            .child(
                el().key("sidebar")
                    .role("region")
                    .label("Sidebar")
                    .live_width(s.live_w.smooth(Spring::new(0.4, 0.0)))
                    .h(200.0),
            )
            .child(
                col()
                    .size(300.0, 200.0)
                    .child(el().key("btn-a").role("button").label("A").focusable(true).size(100.0, 24.0))
                    .child(el().key("btn-b").role("button").label("B").focusable(true).size(100.0, 24.0))
                    .child(el().key("btn-c").role("button").label("C").focusable(true).size(100.0, 24.0)),
            )
    }

    let live_w = LiveValue::new(80.0_f32);
    let mut rt = Runtime::new(App { live_w: live_w.clone() }, view, (600.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = ThrottleState::default();
    let mut mirror = TreeMirror::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "FocusDefer");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    mirror.apply(init);
    mirror.assert_matches_full(&rt, "initial");
    let btn_b_id = mirror.by_key("btn-b").unwrap().0;
    let init_w = mirror.by_key("sidebar").unwrap().1.bounds().unwrap().width();

    // Non-spatial animation with unchanged drawn_gen still takes the focus_only fast path on Emit.
    rt.core_mut().set_anim_state_for_test(true, AnimSource::CARET_PULSE, true);
    focus_no_commit(&mut rt, "btn-a", true);
    let emit_focus = rt.a11y_update().expect("focus during caret pulse");
    assert_eq!(emit_focus.kind, UpdateKind::FocusOnly);
    assert!(emit_focus.nodes.is_empty());
    assert!(rt.core().a11y_last_walk_stats().focus_only);
    mirror.apply(emit_focus);
    rt.core_mut().set_anim_state_for_test(false, 0, false);

    // Start live_width spring and defer non-urgent geometry ticks.
    live_w.set(220.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let t_defer = t0 + Duration::from_millis(16);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_defer).is_none());
    assert!(throttle.is_deferred());

    // Move focus mid-spring: FocusOnly fires without rebuilding the tree while keeping sidebar bounds deferred.
    focus_no_commit(&mut rt, "btn-b", true);
    let t_focus = t_defer + Duration::from_millis(16);
    let mid = link
        .update_paced(rt.core_mut(), &mut throttle, t_focus)
        .expect("focus move mid-spring must flush immediately");
    assert_eq!(mid.kind, UpdateKind::FocusOnly);
    assert!(mid.nodes.is_empty());
    assert_eq!(mid.focus, btn_b_id);
    assert!(throttle.is_deferred());
    let stats = rt.core().a11y_last_walk_stats();
    assert!(stats.focus_only);
    assert_eq!(stats.nodes_visited, 0);
    mirror.apply(mid);
    assert_eq!(mirror.by_key("sidebar").unwrap().1.bounds().unwrap().width(), init_w);

    // Once settled and trailing debounce expires, final sidebar bounds flush with full parity.
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if !rt.core().has_live_size_springs() && !rt.core().animating {
            break;
        }
    }
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_focus + GEOMETRY_SETTLE_DEBOUNCE)
        .expect("settle flush must emit deferred bounds");
    mirror.apply(settled);
    mirror.assert_matches_full(&rt, "post-focus-only settle");
    assert!((mirror.by_key("sidebar").unwrap().1.bounds().unwrap().width() - 220.0).abs() < 1.0);
}

#[test]
fn announce_only_skips_tree_walk_and_drains_queued_announcements() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().key("root").size(320.0, 400.0);
        for i in 0..12 {
            root = root.child(memo(format!("bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root
    }

    let mut rt = Runtime::new((), view, (320.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Single announcement updates only ANNOUNCER without walking or rebuilding the tree.
    let _ = rt.update_if(|_, tx| {
        tx.announce("Saved", LiveRegion::Polite);
        false
    });
    let u1 = step_and_assert(&mut rt, &mut link, &mut mirror, "single polite announce");
    assert!(last_announce_only(), "expected announce_only fast path");
    assert_eq!(u1.nodes.len(), 1);
    assert_eq!(u1.nodes[0].0, ANNOUNCER);
    let st = rt.core().a11y_last_walk_stats();
    assert_eq!(st.nodes_visited, 0);
    assert_eq!(st.content_hashed, 0);

    // Same-frame Assertive + Polite queue drains cleanly without walking the tree and schedules a wake.
    let _ = rt.update_if(|_, tx| {
        tx.announce("First polite", LiveRegion::Polite);
        tx.announce("Urgent alert", LiveRegion::Assertive);
        false
    });
    let u2 = step_and_assert(&mut rt, &mut link, &mut mirror, "queued assertive");
    assert!(last_announce_only());
    assert_eq!(u2.nodes.len(), 1);
    assert!(rt.core().wake_deadline().is_some());
    assert_eq!(mirror.nodes.get(&ANNOUNCER).and_then(Node::live), Some(Live::Assertive));

    let u3 = step_and_assert(&mut rt, &mut link, &mut mirror, "queued polite");
    assert!(last_announce_only());
    assert_eq!(u3.nodes.len(), 1);
    assert_eq!(mirror.nodes.get(&ANNOUNCER).and_then(Node::live), Some(Live::Polite));
    assert!(link.service(&mut rt, "Window").is_none());
}

#[test]
fn prebuild_defer_in_motion_skips_bounds_only_slots_and_flushes_on_settle() {
    struct S {
        sidebar_w: f32,
        clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut items = col().size(400.0, 500.0);
        for i in 0..16 {
            items = items.child(
                el().key(format!("btn-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(160.0, 16.0),
            );
        }
        for i in 0..4 {
            items = items.child(
                text(format!("Selectable line {i}"))
                    .key(format!("sel-{i}"))
                    .size(200.0, 18.0)
                    .selectable(true),
            );
        }
        row()
            .key("root")
            .size(800.0, 560.0)
            .child(el().key("sidebar").size(s.sidebar_w, 560.0))
            .child(
                col()
                    .size(500.0, 560.0)
                    .child(
                        el().key("action")
                            .role("button")
                            .label(format!("Clicks {}", s.clicks))
                            .size(120.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut S| s.clicks += 1),
                    )
                    .child(items),
            )
    }

    let mut rt = Runtime::new(S { sidebar_w: 80.0, clicks: 0 }, view, (800.0, 560.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = ThrottleState::default();
    let mut mirror = TreeMirror::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Prebuild");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    mirror.apply(init);
    mirror.assert_matches_full(&rt, "initial");
    let btn0_id = mirror.by_key("btn-0").unwrap().0;
    let init_x0 = mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0;

    rt.update(|s, tx| {
        s.sidebar_w = 240.0;
        tx.motion(Spring::new(0.4, 0.0));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (ax, ay) = rt.find("action").expect("action");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);

    let t_urg = t0 + Duration::from_millis(50);
    let mid = link.update_paced(rt.core_mut(), &mut throttle, t_urg).expect("urgent mid-motion");
    assert!(
        last_prebuild_deferred() >= 16,
        "expected >= 16 bounds-only slots skipped before build_with_reuse, got {}",
        last_prebuild_deferred(),
    );
    assert!(!mid.nodes.iter().any(|(id, _)| *id == btn0_id));
    mirror.apply(mid);
    assert_eq!(mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0, init_x0);

    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_urg + GEOMETRY_SETTLE_DEBOUNCE)
        .expect("settle flush");
    assert_eq!(last_prebuild_deferred(), 0);
    mirror.apply(settled);
    mirror.assert_matches_full(&rt, "settled");
    let final_x0 = mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0;
    assert!((final_x0 - (init_x0 + 160.0)).abs() < 0.5);
}
