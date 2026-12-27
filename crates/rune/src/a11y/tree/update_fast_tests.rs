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

#[test]
fn range_value_only_skips_sibling_scan_and_matches_full_build() {
    use crate::a11y::tree::dirty_state;
    use crate::a11y::tree::stamp::last_stamp_stats;
    use crate::a11y::tree::update::last_range_value_only;

    const DT: f64 = 1.0 / 60.0;
    struct S {
        progress: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let bar = el()
            .key("lamp")
            .size(96.0, 24.0)
            .role("progressbar")
            .label("Copying")
            .range_value(0.0, 0.0, 1.0)
            .live_range_value(&s.progress);
        col()
            .key("root")
            .size(560.0, 640.0)
            .child(bar)
            .children((0..200usize).map(|i| {
                el().size(40.0 + ((i * 71) % 470) as f32, 1.0)
                    .key(format!("value-{i}"))
            }))
    }

    let progress = LiveValue::new(0.0_f32);
    let mut rt = Runtime::new(
        S { progress: progress.clone() },
        view,
        (560.0, 640.0),
        Env::new(true, 1.25),
    );
    rt.frame(0.0);

    // Inactive accessibility must not accumulate dirty range node IDs.
    progress.set(0.125);
    rt.frame(DT);
    assert!(rt.core().frame.live.dirty_ranges().is_empty());

    let (mut link, mut mirror) = activate_mirror(&mut rt);
    assert_eq!(mirror.by_key("lamp").unwrap().1.numeric_value(), Some(0.125));
    assert!(!dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);

    let commits = rt.stats.commits;
    for (step, &val) in [0.25_f32, 0.75, 0.25, 1.5, -0.25, 0.25].iter().enumerate() {
        progress.set(val);
        rt.frame(DT * (step as f64 + 2.0));
        assert_eq!(rt.stats.commits, commits);
        assert!(dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
        let upd = link
            .service(&mut rt, "Window")
            .unwrap_or_else(|| panic!("step {step}: expected range update for {val}"));
        assert_eq!(upd.kind, UpdateKind::Incremental);
        assert_eq!(upd.nodes.len(), 1);
        assert_eq!(upd.nodes[0].1.author_id(), Some("lamp"));
        assert!(last_range_value_only(), "step {step}: expected range_value_only fast path");
        let st = rt.core().a11y_last_walk_stats();
        assert_eq!((st.nodes_visited, st.content_hashed, st.geom_hashed), (0, 0, 0));
        let ss = last_stamp_stats();
        assert!(ss.cache_hit, "step {step}: stamp cache must hit on range-only tick");
        assert_eq!(ss.stamp_scan_nodes, 0);
        assert!(!ss.urgent_recomputed);
        assert!(!dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
        assert!(rt.core().frame.live.dirty_ranges().is_empty());
        mirror.apply(upd);
        mirror.assert_matches_full(&rt, &format!("range step {step} ({val})"));
        assert_eq!(mirror.by_key("lamp").unwrap().1.numeric_value(), Some(f64::from(val)));
    }

    // Idle frame and rejected NaN write stay unchanged without scanning siblings.
    assert!(!progress.set(f32::NAN));
    rt.frame(DT);
    assert!(link.service(&mut rt, "Window").is_none());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().stamp_scan_nodes, 0);

    // Intermediate updates coalesce to the latest value on the fast path.
    progress.set(0.5);
    rt.frame(DT);
    progress.set(0.75);
    rt.frame(DT);
    let coalesced = link.service(&mut rt, "Window").expect("coalesced update");
    assert!(last_range_value_only());
    assert_eq!(coalesced.nodes.len(), 1);
    mirror.apply(coalesced);
    mirror.assert_matches_full(&rt, "coalesced range update");
    assert_eq!(mirror.by_key("lamp").unwrap().1.numeric_value(), Some(0.75));

    // Coalescing back to the already-sent value clears urgency with no redundant delta.
    progress.set(0.1);
    rt.frame(DT);
    progress.set(0.75);
    rt.frame(DT);
    assert!(link.service(&mut rt, "Window").is_none());
    assert!(last_range_value_only());
    assert!(!dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(rt.core().frame.live.dirty_ranges().is_empty());
    mirror.assert_matches_full(&rt, "round-trip coalesced range update");
}

#[test]
fn range_value_only_falls_back_on_combined_mutations_reparent_remount_and_delayed_worker() {
    use crate::a11y::tree::update::last_range_value_only;

    const DT: f64 = 1.0 / 60.0;
    struct S {
        progress: LiveValue<f32>,
        caption: LiveText,
        label: &'static str,
        wrapped: bool,
        show_bar: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(400.0, 300.0)
            .child(text("0%").key("caption").live_text(&s.caption).size(80.0, 18.0))
            .child(el().key("btn-a").role("button").label("A").focusable(true).size(60.0, 20.0))
            .child(el().key("btn-b").role("button").label("B").focusable(true).size(60.0, 20.0));
        if s.show_bar {
            let bar = el()
                .key("bar")
                .role("progressbar")
                .label(s.label)
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.progress)
                .size(96.0, 24.0);
            root = if s.wrapped {
                root.child(col().key("wrap").size(120.0, 32.0).child(bar))
            } else {
                root.child(bar)
            };
        }
        root.children((0..20usize).map(|i| el().key(format!("p-{i}")).size(20.0, 1.0)))
    }

    let progress = LiveValue::new(0.0_f32);
    let caption = LiveText::new("0%");
    let mut rt = Runtime::new(
        S {
            progress: progress.clone(),
            caption: caption.clone(),
            label: "Copying",
            wrapped: false,
            show_bar: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Delayed read spanning LiveText + live_range_value falls back and delivers both.
    caption.set("50%");
    rt.frame(DT);
    progress.set(0.5);
    rt.frame(DT);
    let u_text = link.service(&mut rt, "Window").expect("delayed text + range");
    assert!(!last_range_value_only());
    mirror.apply(u_text);
    mirror.assert_matches_full(&rt, "delayed text + range");
    assert_eq!(mirror.by_key("caption").unwrap().1.value(), Some("50%"));
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(0.5));
    assert!(rt.core().frame.live.dirty_ranges().is_empty());

    // Combined live_range_value + focus move falls back and delivers both.
    let btn_b_id = mirror.by_key("btn-b").unwrap().0;
    progress.set(0.6);
    rt.frame(DT);
    focus_no_commit(&mut rt, "btn-b", true);
    let u_focus = link.service(&mut rt, "Window").expect("focus + range");
    assert!(!last_range_value_only());
    mirror.apply(u_focus);
    mirror.assert_matches_full(&rt, "focus + range");
    assert_eq!(mirror.focus, Some(btn_b_id));
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(f64::from(0.6_f32)));

    // Combined live_range_value + commit falls back and keeps parity.
    progress.set(0.7);
    rt.update(|s, _| s.label = "Done");
    rt.frame(DT);
    let u_commit = link.service(&mut rt, "Window").expect("commit + range");
    assert!(!last_range_value_only());
    mirror.apply(u_commit);
    mirror.assert_matches_full(&rt, "commit + range");
    assert_eq!(mirror.by_key("bar").unwrap().1.label(), Some("Done"));
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(f64::from(0.7_f32)));

    // Reparenting falls back cleanly (instant so the old bar's default opacity exit does not
    // stay in `scene.exiting()` across the post-remount `RangeValueOnly` check below).
    rt.update(|s, tx| {
        s.wrapped = true;
        tx.instant();
    });
    progress.set(0.8);
    rt.frame(DT);
    let u_reparent = link.service(&mut rt, "Window").expect("reparent + range");
    assert!(!last_range_value_only());
    mirror.apply(u_reparent);
    mirror.assert_matches_full(&rt, "reparent + range");
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(f64::from(0.8_f32)));

    // Unmount and same-key remount fall back, then subsequent isolated updates reuse the fast path.
    rt.update(|s, tx| {
        s.show_bar = false;
        tx.instant();
    });
    progress.set(0.85);
    rt.frame(DT);
    let u_unmount = link.service(&mut rt, "Window").expect("unmount");
    assert!(!last_range_value_only());
    mirror.apply(u_unmount);
    mirror.assert_matches_full(&rt, "unmount bar");
    assert!(mirror.by_key("bar").is_none());

    rt.update(|s, tx| {
        s.show_bar = true;
        tx.instant();
    });
    rt.frame(DT);
    let u_remount = link.service(&mut rt, "Window").expect("remount");
    assert!(!last_range_value_only());
    mirror.apply(u_remount);
    mirror.assert_matches_full(&rt, "remount bar");
    assert!(rt.core().scene.exiting().is_empty());

    progress.set(0.95);
    rt.frame(DT);
    let u_fast = link.service(&mut rt, "Window").expect("post-remount fast range");
    assert!(last_range_value_only());
    assert_eq!(rt.core().a11y_last_walk_stats().nodes_visited, 0);
    mirror.apply(u_fast);
    mirror.assert_matches_full(&rt, "post-remount fast range");
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(f64::from(0.95_f32)));

    // Delayed batch worker receives the final value when batches queue and intermediate updates coalesce.
    struct SyncTarget;
    impl crate::a11y::tree::TreeCommitTarget for SyncTarget {
        fn commit_full(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
            _apply_diff: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            apply_reset(&mut shared.write());
        }
        fn commit_delta(
            &mut self,
            shared: &mut rune_a11y::SharedA11yTree,
            apply: &mut dyn FnMut(
                &mut rune_a11y::A11yTree,
                &mut dyn rune_a11y::BridgeChangeHandler,
            ),
        ) {
            apply(&mut shared.write(), &mut rune_a11y::NoopChangeHandler);
        }
    }
    let mut delayed_rt = Runtime::new(
        LiveValue::new(0.0_f32),
        |p: &LiveValue<f32>, _: &mut Cx<LiveValue<f32>>| {
            col().key("root").size(200.0, 60.0).child(
                el().key("lamp")
                    .role("progressbar")
                    .label("Copy")
                    .range_value(0.0, 0.0, 1.0)
                    .live_range_value(p)
                    .size(100.0, 20.0),
            )
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    delayed_rt.frame(0.0);
    let mut dlink = AccessibilityLink::new();
    dlink.activate();
    let _ = dlink.receive_core(delayed_rt.core_mut(), "Delayed");
    let mut worker_tree = rune_a11y::SharedA11yTree::empty();
    let mut target = SyncTarget;
    let init = dlink.prepare_batch(delayed_rt.core_mut()).expect("initial batch");
    let _ = init.batch.commit_to_target(&mut worker_tree, &mut target, None);
    let lamp_id = delayed_rt
        .accessibility_tree()
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("lamp"))
        .map(|(id, _)| *id)
        .expect("lamp id");
    delayed_rt.state.set(0.25);
    delayed_rt.frame(DT);
    let b1 = dlink.prepare_batch(delayed_rt.core_mut()).expect("batch 1");
    assert!(last_range_value_only());
    delayed_rt.state.set(0.5);
    delayed_rt.frame(DT);
    delayed_rt.state.set(0.75);
    delayed_rt.frame(DT);
    let b2 = dlink.prepare_batch(delayed_rt.core_mut()).expect("batch 2");
    assert!(last_range_value_only());
    let _ = b1.batch.commit_to_target(&mut worker_tree, &mut target, None);
    let _ = b2.batch.commit_to_target(&mut worker_tree, &mut target, None);
    assert_eq!(
        worker_tree.read().entry(lamp_id).and_then(|e| e.node.numeric_value()),
        Some(0.75),
    );
}

#[test]
fn range_value_only_overflow_and_ineligible_nodes_fall_back_cleanly() {
    use crate::a11y::tree::update::last_range_value_only;
    use crate::runtime::motion::live_latch::MAX_DIRTY_RANGE_NODES;

    const DT: f64 = 1.0 / 60.0;
    let total = MAX_DIRTY_RANGE_NODES + 2;
    struct S {
        bars: Vec<LiveValue<f32>>,
        hidden_bar: LiveValue<f32>,
        a11y_hidden_bar: LiveValue<f32>,
        inert_bar: LiveValue<f32>,
        secure_bar: LiveValue<f32>,
        inherited_secure_bar: LiveValue<f32>,
        live_bar: LiveValue<f32>,
        nested_bar: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(400.0, 600.0);
        for (i, b) in s.bars.iter().enumerate() {
            root = root.child(
                el().key(format!("b-{i}"))
                    .role("progressbar")
                    .label(format!("B{i}"))
                    .range_value(0.0, 0.0, 1.0)
                    .live_range_value(b)
                    .size(80.0, 8.0),
            );
        }
        root.child(
            el().key("hidden-bar")
                .role("progressbar")
                .label("Hidden")
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.hidden_bar)
                .hidden(true)
                .size(80.0, 8.0),
        )
        .child(
            el().key("a11y-hidden-bar")
                .role("progressbar")
                .label("A11yHidden")
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.a11y_hidden_bar)
                .a11y_hidden()
                .size(80.0, 8.0),
        )
        .child(
            el().key("inert-bar")
                .role("progressbar")
                .label("Inert")
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.inert_bar)
                .inert()
                .size(80.0, 8.0),
        )
        .child(
            el().key("secure-bar")
                .role("progressbar")
                .label("Secure")
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.secure_bar)
                .secure()
                .size(80.0, 8.0),
        )
        .child(
            col().key("secure-ancestor")
                .size(80.0, 8.0)
                .secure()
                .child(
                    el().key("inherited-secure-bar")
                        .role("progressbar")
                        .label("InheritedSecure")
                        .range_value(0.0, 0.0, 1.0)
                        .live_range_value(&s.inherited_secure_bar)
                        .size(80.0, 8.0),
                ),
        )
        .child(
            el().key("live-bar")
                .role("progressbar")
                .label("Live")
                .live_region(LiveRegion::Polite)
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.live_bar)
                .size(80.0, 8.0),
        )
        .child(
            row()
                .key("nested-bar")
                .role("progressbar")
                .label("Nested")
                .range_value(0.0, 0.0, 1.0)
                .live_range_value(&s.nested_bar)
                .size(80.0, 8.0)
                .child(el().size(40.0, 8.0)),
        )
    }

    let bars: Vec<LiveValue<f32>> = (0..total).map(|_| LiveValue::new(0.0_f32)).collect();
    let hidden_bar = LiveValue::new(0.0_f32);
    let a11y_hidden_bar = LiveValue::new(0.0_f32);
    let inert_bar = LiveValue::new(0.0_f32);
    let secure_bar = LiveValue::new(0.0_f32);
    let inherited_secure_bar = LiveValue::new(0.0_f32);
    let live_bar = LiveValue::new(0.0_f32);
    let nested_bar = LiveValue::new(0.0_f32);
    let mut rt = Runtime::new(
        S {
            bars: bars.clone(),
            hidden_bar: hidden_bar.clone(),
            a11y_hidden_bar: a11y_hidden_bar.clone(),
            inert_bar: inert_bar.clone(),
            secure_bar: secure_bar.clone(),
            inherited_secure_bar: inherited_secure_bar.clone(),
            live_bar: live_bar.clone(),
            nested_bar: nested_bar.clone(),
        },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Exactly MAX_DIRTY_RANGE_NODES updates hit the fast path.
    for b in &bars[..MAX_DIRTY_RANGE_NODES] {
        b.set(0.25);
    }
    rt.frame(DT);
    let u_cap = link.service(&mut rt, "Window").expect("at-capacity range batch");
    assert!(last_range_value_only());
    assert_eq!(u_cap.nodes.len(), MAX_DIRTY_RANGE_NODES);
    assert_eq!(rt.core().a11y_last_walk_stats().nodes_visited, 0);
    mirror.apply(u_cap);
    mirror.assert_matches_full(&rt, "at-capacity range batch");

    // 17 (MAX_DIRTY_RANGE_NODES + 1) sequential updates to one ID deduplicate without overflowing.
    let dedup_final = (MAX_DIRTY_RANGE_NODES + 1) as f32 / 32.0;
    for step in 1..=MAX_DIRTY_RANGE_NODES + 1 {
        bars[0].set(step as f32 / 32.0);
        rt.frame(DT);
    }
    assert_eq!(rt.core().frame.live.dirty_ranges().len(), 1);
    assert!(!rt.core().frame.live.dirty_range_overflow());
    let u_dedup = link.service(&mut rt, "Window").expect("deduplicated range batch");
    assert!(last_range_value_only());
    assert_eq!(u_dedup.nodes.len(), 1);
    assert_eq!(u_dedup.nodes[0].1.author_id(), Some("b-0"));
    assert_eq!(rt.core().a11y_last_walk_stats().nodes_visited, 0);
    assert!(rt.core().frame.live.dirty_ranges().is_empty());
    assert!(!rt.core().frame.live.dirty_range_overflow());
    mirror.apply(u_dedup);
    mirror.assert_matches_full(&rt, "deduplicated range batch");
    assert_eq!(mirror.by_key("b-0").unwrap().1.numeric_value(), Some(f64::from(dedup_final)));

    // Inherited `.secure()` ancestor falls back off `RangeValueOnly` without leaking into the tree.
    inherited_secure_bar.set(0.625);
    rt.frame(DT);
    if let Some(u) = link.service(&mut rt, "Window") {
        assert!(!u.nodes.iter().any(|(_, n)| n.numeric_value() == Some(0.625)));
        mirror.apply(u);
    }
    assert!(!last_range_value_only());
    assert!(rt.core().frame.live.dirty_ranges().is_empty());
    assert!(mirror.by_key("inherited-secure-bar").is_none());
    assert!(mirror.nodes.values().all(|n| n.numeric_value() != Some(0.625)));
    mirror.assert_matches_full(&rt, "inherited secure range");

    // Exceeding MAX_DIRTY_RANGE_NODES overflows cleanly to the full/incremental path.
    for b in &bars {
        b.set(0.5);
    }
    rt.frame(DT);
    let u_over = link.service(&mut rt, "Window").expect("overflow range batch");
    assert!(!last_range_value_only());
    assert!(rt.core().frame.live.dirty_ranges().is_empty());
    assert!(!rt.core().frame.live.dirty_range_overflow());
    mirror.apply(u_over);
    mirror.assert_matches_full(&rt, "overflow range batch");
    for i in 0..total {
        assert_eq!(mirror.by_key(&format!("b-{i}")).unwrap().1.numeric_value(), Some(0.5));
    }

    // Hidden, a11y-hidden, inert, secure, live-region, and non-leaf nodes all fall back cleanly.
    for (name, live, must_emit) in [
        ("hidden", &hidden_bar, false),
        ("a11y-hidden", &a11y_hidden_bar, false),
        ("inert", &inert_bar, false),
        ("secure", &secure_bar, false),
        ("live-region", &live_bar, true),
        ("nested", &nested_bar, true),
    ] {
        live.set(0.75);
        rt.frame(DT);
        if let Some(u) = link.service(&mut rt, "Window") {
            assert!(!last_range_value_only(), "{name}: expected fallback");
            mirror.apply(u);
        } else {
            assert!(!must_emit, "{name}: expected TreeUpdate");
        }
        assert!(rt.core().frame.live.dirty_ranges().is_empty());
        mirror.assert_matches_full(&rt, &format!("ineligible {name}"));
    }
    assert!(mirror.by_key("hidden-bar").is_none());
    assert!(mirror.by_key("a11y-hidden-bar").is_none());
    assert!(mirror.by_key("inert-bar").is_none());

    // Mixing one eligible node with one ineligible node in the same batch falls back cleanly for both.
    bars[0].set(0.875);
    inert_bar.set(0.875);
    rt.frame(DT);
    let u_mix = link.service(&mut rt, "Window").expect("mixed eligible + inert");
    assert!(!last_range_value_only());
    mirror.apply(u_mix);
    mirror.assert_matches_full(&rt, "mixed eligible + inert");
    assert_eq!(mirror.by_key("b-0").unwrap().1.numeric_value(), Some(0.875));
    assert!(mirror.by_key("inert-bar").is_none());
}

#[test]
fn anchored_select_inside_popover_with_non_monotonic_slots_keeps_sticky_lookup_aligned() {
    use rune_a11y::{Action, ActionData, ActionRequest, Point, TreeId};

    use crate::{Align, ScrollSpec, Side};

    struct App {
        popover_open: bool,
        select_open: bool,
        anchor_y: f32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut scroller = col()
            .key("side-scroll")
            .scroll(ScrollSpec { stick_bottom: false })
            .size(120.0, 120.0);
        for i in 0..8 {
            scroller = scroller.child(el().key(format!("sc-row-{i}")).size(100.0, 40.0));
        }
        let mut root = col()
            .key("root")
            .size(500.0, 800.0)
            .child(scroller)
            .child(el().key("spacer").size(20.0, s.anchor_y))
            .child(
                el().key("pop-trigger")
                    .role("button")
                    .label("Open popover")
                    .focusable(true)
                    .size(120.0, 28.0),
            );
        if s.popover_open {
            let mut select_wrap = col().key("select-wrap").size(160.0, 32.0).child(
                el().key("select-trigger")
                    .role("combobox")
                    .label("Choose option")
                    .focusable(true)
                    .size(160.0, 28.0),
            );
            if s.select_open {
                let mut list = col()
                    .key("select-list")
                    .role("listbox")
                    .label("Options")
                    .size(160.0, 200.0)
                    .anchored("select-trigger", Side::Bottom, Align::Start, 4.0);
                for i in 0..10 {
                    list = list.child(
                        el().key(format!("opt-{i}"))
                            .role("option")
                            .label(format!("Option {i}"))
                            .focusable(true)
                            .size(140.0, 20.0),
                    );
                }
                select_wrap = select_wrap.child(list);
            }
            let mut pop = col()
                .key("popover")
                .role("dialog")
                .label("Popover")
                .size(220.0, 220.0)
                .anchored("pop-trigger", Side::Bottom, Align::Start, 4.0)
                .child(select_wrap);
            for i in 0..4 {
                pop = pop.child(
                    el().key(format!("after-{i}"))
                        .role("button")
                        .label(format!("After {i}"))
                        .focusable(true)
                        .size(140.0, 24.0),
                );
            }
            root = root.child(pop);
        }
        root
    }

    let assert_all_sticky_tracked = |rt: &Runtime<App>, mirror: &TreeMirror, phase: &str| {
        let view = rt.core().semantic_view();
        let tree = view.a11y().expect("active a11y tree");
        let sticky = tree.sticky_nodes_for_test();
        assert!(sticky.len() > 8, "{phase}: expected > 8 sticky nodes, got {}", sticky.len());
        assert!(
            !sticky.is_sorted_by_key(|&(si, _)| si),
            "{phase}: expected non-monotonic sticky slot indices to exercise DFS binary search"
        );
        for i in 0..10 {
            let key = format!("opt-{i}");
            let id = mirror.by_key(&key).unwrap_or_else(|| panic!("{phase}: missing {key}")).0;
            assert!(
                tree.has_sticky_geom_for_test(id),
                "{phase}: sticky_geom missed {key} ({id:?})"
            );
        }
        for i in 0..4 {
            let key = format!("after-{i}");
            let id = mirror.by_key(&key).unwrap_or_else(|| panic!("{phase}: missing {key}")).0;
            assert!(
                tree.has_sticky_geom_for_test(id),
                "{phase}: sticky_geom missed {key} ({id:?})"
            );
        }
    };
    let screen_y0 = |rt: &Runtime<App>, mirror: &TreeMirror, key: &str| -> f64 {
        let id = mirror.by_key(key).unwrap().0;
        let view = rt.core().semantic_view();
        let shared = view.a11y().unwrap().shared.read();
        shared.node_by_id(id).unwrap().bounding_box().unwrap().y0
    };

    let mut rt = Runtime::new(
        App {
            popover_open: true,
            select_open: false,
            anchor_y: 20.0,
        },
        view,
        (500.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Open the anchored select inside the already-mounted anchored popover: the new listbox
    // options allocate higher slot indices earlier in DFS preorder than the existing `after-*`
    // sticky siblings, making `sticky_nodes` non-monotonic by slot index (> 8 sticky entries).
    rt.update(|s, _| s.select_open = true);
    rt.frame(1.0 / 60.0);
    let u_open = step_and_assert(&mut rt, &mut link, &mut mirror, "open select inside popover");
    assert!(!u_open.nodes.is_empty());
    assert_all_sticky_tracked(&rt, &mirror, "after open");
    let opt9_y0 = screen_y0(&rt, &mirror, "opt-9");
    let after3_y0 = screen_y0(&rt, &mirror, "after-3");

    // Scrolling an unrelated viewport runs `prepare_scroll_batch`: because every `opt-*` and
    // `after-*` node is recorded in `sticky_geom`, none of them are spuriously re-emitted.
    let scroller_id = mirror.by_key("side-scroll").unwrap().0;
    rt.a11y_action(&ActionRequest {
        action: Action::SetScrollOffset,
        target_tree: TreeId::ROOT,
        target_node: scroller_id,
        data: Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 32.0 })),
    });
    rt.frame(1.0 / 60.0);
    let u_scroll = step_and_assert(&mut rt, &mut link, &mut mirror, "scroll unrelated viewport");
    assert_eq!(
        u_scroll.nodes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![scroller_id],
        "stationary sticky nodes must not be re-emitted on unrelated scroll"
    );

    // Shift the outer popover anchor by +40 pt to exercise bounds-only geom-patch sticky tracking
    // on both the newly inserted listbox options and the out-of-order trailing siblings.
    rt.update(|s, tx| {
        tx.instant();
        s.anchor_y = 60.0;
    });
    rt.frame(1.0 / 60.0);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "shift popover anchor");
    assert_all_sticky_tracked(&rt, &mirror, "after anchor shift");
    let opt9_y1 = screen_y0(&rt, &mirror, "opt-9");
    let after3_y1 = screen_y0(&rt, &mirror, "after-3");
    assert!(
        ((opt9_y1 - opt9_y0) - 40.0).abs() < 1e-3,
        "opt-9 screen y0 must shift by +40 pt: {opt9_y0} -> {opt9_y1}"
    );
    assert!(
        ((after3_y1 - after3_y0) - 40.0).abs() < 1e-3,
        "after-3 screen y0 must shift by +40 pt: {after3_y0} -> {after3_y1}"
    );

    // A second unrelated scroll confirms `collect_geom_patch_slots` kept `sticky_geom` updated.
    rt.a11y_action(&ActionRequest {
        action: Action::SetScrollOffset,
        target_tree: TreeId::ROOT,
        target_node: scroller_id,
        data: Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 64.0 })),
    });
    rt.frame(1.0 / 60.0);
    let u_scroll2 = step_and_assert(&mut rt, &mut link, &mut mirror, "second unrelated scroll");
    assert_eq!(
        u_scroll2.nodes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![scroller_id],
        "sticky_geom after geom patch must prevent spurious sticky rebuilds"
    );

    // Close and reopen the select to exercise freed-slot reuse and incremental `copy_subtree`.
    rt.update(|s, _| s.select_open = false);
    rt.frame(1.0 / 60.0);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "close select inside popover");
    assert!(mirror.by_key("opt-9").is_none());
    assert!(mirror.by_key("after-3").is_some());

    rt.update(|s, _| s.select_open = true);
    rt.frame(1.0 / 60.0);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "reopen select inside popover");
    assert_all_sticky_tracked(&rt, &mirror, "after reopen");
}
