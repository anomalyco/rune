use rune::{Key, KeyEvent, Mods};

use super::{
    DEFAULT_COMMIT_PROGRESS, DEFAULT_COMMIT_VELOCITY, DEFAULT_MAX_SCRIM_OPACITY,
    DEFAULT_TRANSITION_SECS, DEFAULT_UNDERLAY_PARALLAX, NavigationDirection, NavigationEffect,
    NavigationEvent, NavigationKeyAction, NavigationPhase, NavigationStackState,
    NavigationSwipeConfig, decode_navigation_key, page_offsets,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Home,
    List,
    Detail(u32),
    Settings,
}

fn collect<T>(effects: rune::machine::Effects<T>) -> Vec<T> {
    effects.into_iter().collect()
}

#[test]
fn push_pop_replace_pop_to_and_pop_to_root() {
    assert!(NavigationStackState::<Route>::with_entries(vec![]).is_none());

    let mut nav = NavigationStackState::new(Route::Home);
    assert_eq!(nav.root(), &Route::Home);
    assert_eq!(nav.top(), &Route::Home);
    assert_eq!(nav.previous(), None);
    assert_eq!(nav.depth(), 1);
    assert!(!nav.can_pop());
    assert!(nav.phase().is_idle());
    assert_eq!(nav.pop(), None);
    assert!(nav.pop_to_root().is_empty());

    let eff = collect(nav.push_at(Route::List, 1.0));
    assert_eq!(nav.entries(), &[Route::Home, Route::List]);
    assert_eq!(nav.previous(), Some(&Route::Home));
    assert_eq!(nav.depth(), 2);
    assert!(nav.can_pop());
    assert_eq!(nav.last_direction(), Some(NavigationDirection::Push));
    assert!(matches!(nav.phase(), NavigationPhase::Pushing { from: Route::Home, .. }));
    assert_eq!(nav.underlay(), Some(&Route::Home));
    assert!(eff.iter().any(|e| matches!(e, NavigationEffect::Pushed(Route::List))));
    assert!(eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));
    assert!(eff.iter().any(|e| matches!(e, NavigationEffect::FocusTop)));

    let (attempt_list, due_list) = nav.due().expect("push emits due timer");
    assert!((due_list - (1.0 + DEFAULT_TRANSITION_SECS)).abs() < 1e-6);

    // Pushing again mid-transition invalidates the older Attempt.
    drop(nav.push_at(Route::Detail(1), 1.1));
    assert!(!nav.finish_transition(attempt_list));
    assert!(!nav.phase().is_idle());

    drop(nav.push_at(Route::Detail(2), 1.2));
    drop(nav.push_at(Route::Detail(1), 1.3));
    assert_eq!(nav.depth(), 5);

    // Replace swaps only the top page and settles to Idle.
    let replaced = nav.replace(Route::Settings);
    assert_eq!(replaced, Route::Detail(1));
    assert_eq!(nav.top(), &Route::Settings);
    assert_eq!(nav.depth(), 5);
    assert_eq!(nav.last_direction(), Some(NavigationDirection::Replace));
    assert!(nav.phase().is_idle());

    // pop_to matches the topmost occurrence (no-op for missing or current top).
    assert!(nav.pop_to(&Route::Detail(99)).is_empty());
    assert!(nav.pop_to(&Route::Settings).is_empty());
    let popped = nav.pop_to(&Route::List);
    assert_eq!(popped, vec![Route::Detail(1), Route::Detail(2), Route::Settings]);
    assert_eq!(nav.entries(), &[Route::Home, Route::List]);
    assert_eq!(nav.last_direction(), Some(NavigationDirection::Pop));
    assert!(matches!(nav.phase(), NavigationPhase::Popping { removed: Route::Settings, .. }));
    assert_eq!(nav.underlay(), Some(&Route::List));

    // pop_to_root drains everything above root.
    drop(nav.push(Route::Detail(7)));
    drop(nav.push(Route::Settings));
    let drained = nav.pop_to_root();
    assert_eq!(drained, vec![Route::List, Route::Detail(7), Route::Settings]);
    assert_eq!(nav.entries(), &[Route::Home]);
    assert!(!nav.can_pop());

    // Polling before due leaves phase running; at/after due settles back to Idle.
    assert!(!nav.poll(0.1));
    assert!(nav.is_transitioning());
    assert!(nav.poll(DEFAULT_TRANSITION_SECS));
    assert!(nav.phase().is_idle());
    assert!(!nav.poll(10.0));
}

#[test]
fn root_swipe_is_noop() {
    let mut nav = NavigationStackState::new(Route::Home);
    assert!(nav.begin_swipe(390.0, 0.0).is_empty());
    assert!(!nav.is_swiping());
    assert_eq!(nav.swipe_progress(), 0.0);
    assert_eq!(nav.swipe_offset(), 0.0);
    assert!(nav.update_swipe(200.0, 390.0, 0.05).is_empty());
    assert!(nav.end_swipe(Some(900.0), false, 0.1).is_empty());
    assert_eq!(nav.entries(), &[Route::Home]);
}

#[test]
fn edge_swipe_partial_release_cancels_and_snaps_back() {
    let mut nav = NavigationStackState::with_entries(vec![Route::Home, Route::Detail(1)])
        .expect("non-empty");
    let start = collect(nav.step(NavigationEvent::SwipeStart { width: 400.0, now: 1.0 }));
    assert_eq!(start, vec![NavigationEffect::SwipeLiveChanged { offset: 0.0, progress: 0.0 }]);
    assert!(nav.is_swiping());
    assert_eq!(nav.underlay(), Some(&Route::Home));

    // Move slowly to 25% (below default 35% threshold, low velocity 100 pt/s < 300 pt/s).
    let mv = collect(nav.step(NavigationEvent::SwipeMove {
        offset: 100.0,
        width: 400.0,
        now: 2.0,
    }));
    assert_eq!(mv, vec![NavigationEffect::SwipeLiveChanged { offset: 100.0, progress: 0.25 }]);
    assert!((nav.swipe_progress() - 0.25).abs() < 1e-6);
    assert!((nav.swipe_velocity() - 100.0).abs() < 1e-3);

    let end = collect(nav.step(NavigationEvent::SwipeEnd {
        velocity: None,
        cancelled: false,
        now: 2.02,
    }));
    assert_eq!(nav.depth(), 2);
    assert_eq!(nav.top(), &Route::Detail(1));
    assert!(matches!(nav.phase(), NavigationPhase::CancellingSwipe { .. }));
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::SwipeCancelled { .. })));
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    let (_, due) = nav.due().expect("cancel swipe schedules settle wake");
    assert!(nav.poll(due));
    assert!(nav.phase().is_idle());
}

#[test]
fn edge_swipe_past_progress_threshold_commits_slow_release() {
    let mut nav = NavigationStackState::with_entries(vec![Route::Home, Route::Detail(2)])
        .expect("non-empty");
    drop(nav.begin_swipe(400.0, 0.0));
    drop(nav.update_swipe(160.0, 400.0, 2.0)); // 40% >= 35%, 80 pt/s slow drag
    let end = collect(nav.end_swipe(None, false, 2.5)); // paused > 120ms, velocity decays to 0
    assert_eq!(nav.entries(), &[Route::Home]);
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::SwipeCommitted { progress, velocity } if (*progress - 0.40).abs() < 1e-6 && *velocity == 0.0)));
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::Popped(Route::Detail(2)))));
    assert!(matches!(
        nav.phase(),
        NavigationPhase::Popping { removed: Route::Detail(2), start_progress, .. }
            if (*start_progress - 0.40).abs() < 1e-6
    ));
}

#[test]
fn edge_swipe_fast_flick_commits_below_progress_threshold() {
    let mut nav = NavigationStackState::with_entries(vec![Route::Home, Route::Detail(3)])
        .expect("non-empty");
    drop(nav.begin_swipe(400.0, 0.0));
    // 60 pt in 0.05 s = 1200 pt/s, only 15% of width (< 35%, >= 5% min_flick_progress).
    drop(nav.update_swipe(60.0, 400.0, 0.05));
    assert!((nav.swipe_velocity() - 1200.0).abs() < 1e-2);
    let end = collect(nav.end_swipe(None, false, 0.06));
    assert_eq!(nav.entries(), &[Route::Home]);
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::SwipeCommitted { .. })));
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::Popped(Route::Detail(3)))));
}

#[test]
fn edge_swipe_pause_before_lift_does_not_flick_pop() {
    let mut nav = NavigationStackState::with_entries(vec![Route::Home, Route::Detail(4)])
        .expect("non-empty");
    drop(nav.begin_swipe(400.0, 0.0));
    drop(nav.update_swipe(60.0, 400.0, 0.05)); // fast 1200 pt/s, 15%
    // User pauses for 200 ms before lifting finger.
    let end = collect(nav.end_swipe(None, false, 0.25));
    assert_eq!(nav.entries(), &[Route::Home, Route::Detail(4)]);
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::SwipeCancelled { velocity, .. } if *velocity == 0.0)));
}

#[test]
fn edge_swipe_cancelled_or_flicked_back_does_not_pop() {
    let mut nav = NavigationStackState::with_entries(vec![Route::Home, Route::Detail(5)])
        .expect("non-empty");
    drop(nav.begin_swipe(400.0, 0.0));
    drop(nav.update_swipe(320.0, 400.0, 0.1)); // 80% progress
    let end = collect(nav.end_swipe(Some(800.0), true, 0.12));
    assert_eq!(nav.depth(), 2, "explicit cancel never pops even past threshold");
    assert!(end.iter().any(|e| matches!(e, NavigationEffect::SwipeCancelled { .. })));

    // Strong flick back toward starting edge cancels even past commit_progress.
    drop(nav.begin_swipe(400.0, 1.0));
    drop(nav.update_swipe(200.0, 400.0, 1.2)); // 50% progress
    let end2 = collect(nav.end_swipe(Some(-DEFAULT_COMMIT_VELOCITY - 50.0), false, 1.22));
    assert_eq!(nav.depth(), 2, "flick back cancels pop");
    assert!(end2.iter().any(|e| matches!(e, NavigationEffect::SwipeCancelled { .. })));

    // Zero-distance jitter below min_flick_progress never flick-pops.
    let cfg = NavigationSwipeConfig::default();
    assert!(!cfg.should_commit(0.01, 1500.0));
    assert!(cfg.should_commit(DEFAULT_COMMIT_PROGRESS, 0.0));
    assert!(!cfg.should_commit(f32::NAN, f32::INFINITY));
}

#[test]
fn reduced_motion_settles_transitions_immediately() {
    let mut nav = NavigationStackState::new(Route::Home).with_reduced_motion(true);
    let push_eff = collect(nav.push_at(Route::List, 1.0));
    assert!(nav.phase().is_idle());
    assert!(!push_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    // Swipe commit and cancel settle straight to Idle under reduced motion.
    drop(nav.begin_swipe(300.0, 2.0));
    assert!(nav.is_swiping());
    drop(nav.update_swipe(30.0, 300.0, 2.5));
    let cancel_eff = collect(nav.end_swipe(Some(0.0), false, 2.55));
    assert!(nav.phase().is_idle());
    assert!(!cancel_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    drop(nav.begin_swipe(300.0, 3.0));
    drop(nav.update_swipe(180.0, 300.0, 3.5));
    let commit_eff = collect(nav.end_swipe(Some(0.0), false, 3.55));
    assert_eq!(nav.entries(), &[Route::Home]);
    assert!(nav.phase().is_idle());
    assert!(!commit_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    // Turning reduced motion on mid-transition settles immediately.
    drop(nav.step(NavigationEvent::SetReducedMotion(false)));
    drop(nav.push_at(Route::Settings, 4.0));
    assert!(nav.is_transitioning());
    drop(nav.step(NavigationEvent::SetReducedMotion(true)));
    assert!(nav.phase().is_idle());
}

#[test]
fn page_offsets_and_key_decoding_handle_ltr_rtl_and_modifiers() {
    let cfg = NavigationSwipeConfig::default();
    let start = page_offsets(0.0, 400.0, cfg, false);
    assert_eq!(start.top_x, 0.0);
    assert!((start.underlay_x - (-400.0 * DEFAULT_UNDERLAY_PARALLAX)).abs() < 1e-4);
    assert!((start.scrim_opacity - DEFAULT_MAX_SCRIM_OPACITY).abs() < 1e-6);

    let mid_rtl = page_offsets(0.5, 400.0, cfg, true);
    assert!((mid_rtl.top_x - (-200.0)).abs() < 1e-4);
    assert!((mid_rtl.underlay_x - (400.0 * DEFAULT_UNDERLAY_PARALLAX * 0.5)).abs() < 1e-4);
    assert!((mid_rtl.scrim_opacity - DEFAULT_MAX_SCRIM_OPACITY * 0.5).abs() < 1e-6);

    let end = page_offsets(1.0, 400.0, cfg, false);
    assert_eq!(end.top_x, 400.0);
    assert_eq!(end.underlay_x, 0.0);
    assert_eq!(end.scrim_opacity, 0.0);

    let back = KeyEvent { key: Key::BrowserBack, mods: Mods::default() };
    assert_eq!(decode_navigation_key(&back), Some(NavigationKeyAction::Back));
    let modded = KeyEvent { key: Key::BrowserBack, mods: Mods { ctrl: true, ..Mods::default() } };
    assert_eq!(decode_navigation_key(&modded), None);
    let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
    assert_eq!(decode_navigation_key(&esc), None);
}

#[test]
fn focus_generation_tracks_active_page_changes_only() {
    let mut nav = NavigationStackState::new(Route::Home);
    assert_eq!(nav.focus_generation(), 0);

    // No-op pops and settles do not advance focus_generation.
    assert!(nav.pop().is_none());
    assert!(nav.pop_to_root().is_empty());
    assert!(!nav.settle());
    assert_eq!(nav.focus_generation(), 0);

    // Push advances focus_generation and emits FocusTop; poll/settle/reduced_motion do not.
    let push_eff = collect(nav.push_at(Route::List, 1.0));
    assert!(push_eff.iter().any(|e| matches!(e, NavigationEffect::FocusTop)));
    assert_eq!(nav.focus_generation(), 1);
    assert!(nav.poll(10.0));
    drop(nav.set_reduced_motion(false));
    assert_eq!(nav.focus_generation(), 1);

    // Cancelled edge swipe leaves focus_generation unchanged.
    drop(nav.begin_swipe(400.0, 11.0));
    drop(nav.update_swipe(40.0, 400.0, 11.2));
    let cancel_eff = collect(nav.end_swipe(Some(0.0), false, 11.25));
    assert!(!cancel_eff.iter().any(|e| matches!(e, NavigationEffect::FocusTop)));
    assert_eq!(nav.focus_generation(), 1);
    assert!(nav.settle());
    assert_eq!(nav.focus_generation(), 1);

    // Replace advances focus_generation.
    let rep_eff = collect(nav.replace_with_effects(Route::Settings));
    assert!(rep_eff.iter().any(|e| matches!(e, NavigationEffect::FocusTop)));
    assert_eq!(nav.focus_generation(), 2);

    // Committed swipe pop advances focus_generation and emits FocusTop.
    drop(nav.begin_swipe(400.0, 12.0));
    drop(nav.update_swipe(220.0, 400.0, 12.3));
    let commit_eff = collect(nav.end_swipe(Some(0.0), false, 12.4));
    assert!(commit_eff.iter().any(|e| matches!(e, NavigationEffect::FocusTop)));
    assert_eq!(nav.focus_generation(), 3);
}

#[test]
fn navigation_stack_overflowing_deadline_settles_without_wedging() {
    let mut nav = NavigationStackState::new(Route::Home).with_transition_duration(f64::MAX);
    let push_eff = collect(nav.push_at(Route::List, f64::MAX));
    assert!(nav.phase().is_idle());
    assert!(!push_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    drop(nav.begin_swipe(400.0, f64::MAX));
    drop(nav.update_swipe(40.0, 400.0, f64::MAX));
    let cancel_eff = collect(nav.end_swipe(Some(0.0), false, f64::MAX));
    assert!(nav.phase().is_idle());
    assert!(!cancel_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    let pop_eff = collect(nav.pop_at(f64::MAX));
    assert!(nav.phase().is_idle());
    assert!(!pop_eff.iter().any(|e| matches!(e, NavigationEffect::WakeAt { .. })));

    let attempt = nav.seq.next();
    nav.phase = NavigationPhase::Pushing { from: Route::Home, attempt, due: f64::INFINITY };
    assert!(nav.poll(0.0));
    assert!(nav.phase().is_idle());
}

#[test]
fn update_swipe_ignores_non_monotonic_timestamps() {
    let mut nav = NavigationStackState::new(Route::Home);
    drop(nav.push_at(Route::List, 0.0));
    assert!(nav.settle());
    drop(nav.begin_swipe(400.0, 1.0));
    drop(nav.update_swipe(20.0, 400.0, 1.02));
    let v_before = match nav.phase() {
        &NavigationPhase::Swiping { velocity, last_time, last_move_time, .. } => {
            assert_eq!(last_time, 1.02);
            assert_eq!(last_move_time, 1.02);
            velocity
        }
        other => panic!("expected swiping, got {other:?}"),
    };
    assert!((v_before - 1000.0).abs() < 1e-2);

    drop(nav.update_swipe(35.0, 400.0, 0.5));
    drop(nav.update_swipe(40.0, 400.0, f64::NAN));
    match nav.phase() {
        &NavigationPhase::Swiping { velocity, last_time, last_move_time, offset, progress, .. } => {
            assert_eq!(last_time, 1.02);
            assert_eq!(last_move_time, 1.02);
            assert_eq!(velocity, v_before);
            assert_eq!(offset, 20.0);
            assert!((progress - 0.05).abs() < 1e-6);
        }
        other => panic!("expected swiping, got {other:?}"),
    }
}

#[test]
fn update_swipe_backward_timestamp_does_not_spike_velocity_on_next_sample() {
    let mut nav = NavigationStackState::new(Route::Home);
    drop(nav.push_at(Route::List, 0.0));
    assert!(nav.settle());

    // Slow drag: 0 -> 40 pt over 1.0 s = 40 pt/s (10% progress, well below commit thresholds).
    drop(nav.begin_swipe(400.0, 1.0));
    drop(nav.update_swipe(40.0, 400.0, 2.0));
    assert!((nav.swipe_velocity() - 40.0).abs() < 1e-2);

    // Out-of-order backward and NaN samples must not rewind prev_offset to 0.0.
    drop(nav.update_swipe(0.0, 400.0, 0.5));
    drop(nav.update_swipe(0.0, 400.0, f64::NAN));
    assert_eq!(nav.swipe_offset(), 40.0);
    assert!((nav.swipe_velocity() - 40.0).abs() < 1e-2);

    // Next valid forward sample: 40 -> 41 pt over 0.02 s = 50 pt/s; EMA = 40*0.35 + 50*0.65 = 46.5.
    drop(nav.update_swipe(41.0, 400.0, 2.02));
    assert_eq!(nav.swipe_offset(), 41.0);
    assert!(
        (nav.swipe_velocity() - 46.5).abs() < 1e-1,
        "expected ~46.5 pt/s without spike, got {}",
        nav.swipe_velocity(),
    );
    drop(nav.end_swipe(None, false, 2.02));
    assert_eq!(nav.depth(), 2, "backward timestamp must not cause a false velocity commit");

    // NaN timestamp right at t = 0.0 (matching last_time) also leaves offset/baseline untouched.
    assert!(nav.settle());
    drop(nav.begin_swipe(400.0, 0.0));
    drop(nav.update_swipe(120.0, 400.0, f64::NAN));
    assert_eq!(nav.swipe_offset(), 0.0);
    assert_eq!(nav.swipe_velocity(), 0.0);
}