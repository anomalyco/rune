//! Host, zero-rebuild, click-through hover suppression, user-drag pause/resume, wake coalescing,
//! and headless continuous tracking tests for `OverlayPlacement::FollowPointer`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

use super::app::{AppOverlayDefaults, OverlayHost};
use super::headless::HeadlessOverlay;
use super::input::{PositionEvent, PositionOwner};
use super::tests::present;
use super::*;
use crate::desktop::displays::VirtualDesktop;
use crate::input::pointer_observer::{FollowMode, Observer};
use crate::app::{AppSpec, Args};
use crate::{
    ContentSizing, Cx, DisplayTarget, El, OverlayInput, OverlayOptions, OverlayPlacement,
    OverlaySpec, OverlaySupport,
};

fn badge_view(hovered: &u32, _: &mut Cx<u32>) -> El {
    crate::el()
        .key("badge")
        .size(120.0, 40.0)
        .on_hover(|count: &mut u32| {
            *count += 1;
        })
        .child(crate::text(format!("h={hovered}")))
}

#[test]
fn click_through_follow_pointer_moves_with_zero_rebuilds_zero_draws_and_no_hover() {
    let app = AppSpec::new("coord-badge", (120.0, 40.0), || 0u32, badge_view);
    let spec = OverlaySpec::new("coord-badge", app.size, badge_view).options(OverlayOptions {
        placement: Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
        input: OverlayInput::None,
        ..Default::default()
    });
    let (mut overlay, _) = Overlay::new(spec, 0u32, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 2.0);

    // Initial present settles the overlay; afterward dirty == false and idle == true.
    let now = crate::time::now();
    present(&mut overlay, now);
    assert!(!overlay.dirty);
    assert!(overlay.idle);
    let commits_after_show = overlay.rt.stats.commits;
    assert_eq!(commits_after_show, 1);

    // Simulate 50 continuous repositions (including pointer coordinates directly over the clamped
    // badge at (20, 20) inside the overlay's 120x40 bounds).
    for i in 0..50 {
        let origin = (100.0 + i as f32 * 8.0, 200.0 + i as f32 * 4.0);
        overlay.origin_moved(origin);
        overlay.observe_pointer(20.0, 20.0);

        assert!(!overlay.dirty, "step {i}: click-through follow move must not mark dirty");
        assert!(overlay.idle, "step {i}: click-through follow move must stay idle");
        assert!(
            !overlay.rt.has_input_waiting(),
            "step {i}: OverlayInput::None must not queue hover input",
        );

        let gate = frame::Gate {
            prewarm: false,
            occluded: false,
            awaiting_frame: false,
            dirty: overlay.dirty
                || overlay.rt.has_input_waiting()
                || overlay.rt.core().has_pending_after_presented(),
            idle: overlay.idle,
            retry: overlay.backoff.deadline(),
            missed_this_turn: overlay.turn_frame.missed(),
            held: overlay.frame_hold.is_holding(),
        };
        assert_eq!(
            frame::turn(gate, || now),
            frame::Turn::Rest,
            "step {i}: zero draws must be scheduled during continuous click-through tracking",
        );
    }

    assert_eq!(overlay.rt.stats.commits, commits_after_show, "zero view rebuilds across 50 moves");
    assert_eq!(overlay.rt.pointer(), None, "hover must stay suppressed under OverlayInput::None");
    assert_eq!(overlay.rt.state, 0, "hover callback must never fire on a click-through badge");
}

#[test]
fn interactive_overlay_still_receives_hover_in_observe_pointer() {
    let app = AppSpec::new("interactive-follow", (120.0, 40.0), || 0u32, badge_view);
    let spec =
        OverlaySpec::new("interactive-follow", app.size, badge_view).options(OverlayOptions {
            placement: Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
            input: OverlayInput::Regions,
            ..Default::default()
        });
    let (mut overlay, _) = Overlay::new(spec, 0u32, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    present(&mut overlay, crate::time::now());
    assert!(!overlay.dirty);

    // Under OverlayInput::Regions, observing the pointer inside the overlay still dispatches hover.
    overlay.observe_pointer(20.0, 20.0);
    assert!(overlay.dirty, "interactive overlay must mark dirty when pointer enters");
    assert_eq!(overlay.rt.pointer(), Some((20.0, 20.0)));
}

#[test]
fn user_window_drag_pauses_follow_pointer_until_set_placement_or_refollow() {
    let mut owner = PositionOwner::default();
    assert!(owner.is_managed());

    // User drags the overlay via `.window_drag()`.
    owner.step(PositionEvent::DragStarted);
    owner.step(PositionEvent::WindowMoved);
    owner.step(PositionEvent::LeftReleased);
    assert_eq!(owner, PositionOwner::User, "user drag must pause managed pointer tracking");

    // Non-placement requests (resize, disabling follow_pointer) keep User ownership.
    let app = AppSpec::new("drag-pause", (120.0, 40.0), || 0u32, badge_view);
    let spec = OverlaySpec::new("drag-pause", app.size, badge_view).options(OverlayOptions {
        placement: Some(OverlayPlacement::FollowPointer { offset: (12.0, 12.0) }),
        input: OverlayInput::Regions,
        ..Default::default()
    });
    let (overlay, handle) = Overlay::new(spec, 0u32, &app);
    let take_req = || std::mem::take(&mut *crate::sync::lock_unpoisoned(&overlay.shared.core.requests));

    handle.resize((160.0, 48.0));
    assert!(!owner.apply_requests(&take_req()));
    assert_eq!(owner, PositionOwner::User);

    // Explicit `set_placement(Some(FollowPointer { .. }))` reclaims Managed and re-places.
    handle.set_placement(Some(OverlayPlacement::FollowPointer { offset: (20.0, 20.0) }));
    assert!(owner.apply_requests(&take_req()));
    assert_eq!(owner, PositionOwner::Managed);

    // Drag again, then resume via `refollow_pointer()`.
    owner.step(PositionEvent::DragMoved);
    assert_eq!(owner, PositionOwner::User);
    handle.refollow_pointer();
    let _ = owner.apply_requests(&take_req());
    assert_eq!(owner, PositionOwner::Managed, "refollow_pointer must resume FollowPointer tracking");
}

#[test]
fn follow_mode_derivation_and_continuous_wake_coalescing() {
    let base = OverlayOptions::default();
    assert_eq!(FollowMode::from_options(&base), FollowMode::None);
    assert!(!FollowMode::None.is_active());
    assert!(!FollowMode::None.needs_displays());

    let at_ptr = OverlayOptions {
        placement: Some(OverlayPlacement::AtPointer { offset: (8.0, 8.0) }),
        ..Default::default()
    };
    assert_eq!(FollowMode::from_options(&at_ptr), FollowMode::None);

    let cross_only = OverlayOptions {
        display: DisplayTarget::UnderPointer,
        follow_pointer: true,
        ..Default::default()
    };
    assert_eq!(FollowMode::from_options(&cross_only), FollowMode::DisplayChange);
    assert!(FollowMode::DisplayChange.is_active());
    assert!(FollowMode::DisplayChange.needs_displays());

    let follow_within = OverlayOptions {
        placement: Some(OverlayPlacement::FollowPointer { offset: (8.0, 8.0) }),
        follow_pointer: false,
        ..Default::default()
    };
    assert_eq!(FollowMode::from_options(&follow_within), FollowMode::Continuous);
    assert!(FollowMode::Continuous.is_active());
    assert!(!FollowMode::Continuous.needs_displays());

    let follow_cross = OverlayOptions {
        display: DisplayTarget::UnderPointer,
        follow_pointer: true,
        placement: Some(OverlayPlacement::FollowPointer { offset: (8.0, 8.0) }),
        ..Default::default()
    };
    assert_eq!(FollowMode::from_options(&follow_cross), FollowMode::Continuous);

    // High-rate mouse packet burst under FollowMode::Continuous coalesces to one wake per turn.
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let observer = Observer::new(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    })));
    observer.configure([0, 0, 0, 0], Vec::new(), FollowMode::Continuous);
    for i in 1..=500 {
        observer.observe((100 + i, 200 + i));
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "500 moves before drain must coalesce to 1 wake");
    assert_eq!(observer.take(), Some((600, 700)));
    observer.observe((600, 700));
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "stationary point must not re-wake");
    observer.observe((605, 705));
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert_eq!(observer.take(), Some((605, 705)));
}

#[test]
fn headless_follow_pointer_tracks_clamps_across_displays_migrates_and_centers_when_absent() {
    fn fit_badge(wide: &bool, _: &mut Cx<bool>) -> El {
        let w = if *wide { 240.0 } else { 120.0 };
        crate::el().key("fit-badge").size(w, 40.0)
    }

    let script = json!({
        "displays": [
            {"id": 1, "frame": [0, 0, 1000, 600], "scale": 1, "primary": true},
            {"id": 2, "frame": [1000, 0, 1000, 600], "scale": 2}
        ],
        "pointer": [200, 150],
        "events": []
    });
    let mut desktop = VirtualDesktop::from_script(Some(&script), 1.0).unwrap();
    let app_spec = AppSpec::new("host", (400.0, 300.0), || (), |_: &(), _| crate::el());

    // 1. Within-display FollowPointer on Primary (follow_pointer: false): tracks continuously,
    //    clamps to nearest edge when cursor crosses to display 2, and re-clamps on Fit* growth.
    let spec = OverlaySpec::new("badge", (120.0, 40.0), fit_badge)
        .sizing(ContentSizing::Fit)
        .options(OverlayOptions {
            display: DisplayTarget::Primary,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (10.0, 12.0) }),
            input: OverlayInput::None,
            ..Default::default()
        });
    let (host, handle) = OverlayHost::new(spec, false, &app_spec, AppOverlayDefaults::default());
    let mut ov = HeadlessOverlay::prepare(
        host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();
    assert_eq!(handle.capabilities().global_pointer, OverlaySupport::Unsupported);

    ov.drain(&desktop, 0.0);
    assert_eq!(ov.frame(), [210.0, 162.0, 120.0, 40.0]);

    // Move pointer within Primary -> updates immediately on next drain.
    desktop.pointer = Some((400.0, 300.0));
    ov.drain(&desktop, 0.016);
    assert_eq!(ov.frame(), [410.0, 312.0, 120.0, 40.0]);

    // Move pointer onto Display 2 (x = 1500, y = 250) -> pins cleanly to Primary's right edge
    // (1000 - 120 = 880), NOT centered (440)!
    desktop.pointer = Some((1500.0, 250.0));
    ov.drain(&desktop, 0.032);
    assert_eq!(ov.frame(), [880.0, 262.0, 120.0, 40.0]);

    // Live FitBoth growth from 120 -> 240 re-clamps against the right edge (1000 - 240 = 760).
    handle.update(|wide, _| *wide = true);
    ov.drain(&desktop, 0.048);
    assert_eq!(ov.frame(), [760.0, 262.0, 240.0, 40.0]);

    // Absent pointer (`None`) centers cleanly on Primary: ((1000 - 240)/2, (600 - 40)/2) = (380, 280).
    desktop.pointer = None;
    ov.drain(&desktop, 0.064);
    assert_eq!(ov.frame(), [380.0, 280.0, 240.0, 40.0]);

    // 2. UnderPointer with follow_pointer: false opens on the pointer's initial display (Display 1),
    //    then stays pinned to Display 1's right edge when the cursor crosses onto Display 2.
    let pinned_spec = OverlaySpec::new("pinned-under-ptr", (100.0, 40.0), fit_badge).options(
        OverlayOptions {
            display: DisplayTarget::UnderPointer,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (10.0, 10.0) }),
            input: OverlayInput::None,
            ..Default::default()
        },
    );
    let (pinned_host, _) =
        OverlayHost::new(pinned_spec, false, &app_spec, AppOverlayDefaults::default());
    let mut pinned = HeadlessOverlay::prepare(
        pinned_host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();
    desktop.pointer = Some((150.0, 100.0));
    pinned.drain(&desktop, 0.08);
    assert_eq!(pinned.frame(), [160.0, 110.0, 100.0, 40.0]);

    desktop.pointer = Some((1350.0, 200.0));
    pinned.drain(&desktop, 0.09);
    assert_eq!(
        pinned.frame(),
        [900.0, 210.0, 100.0, 40.0],
        "UnderPointer with follow_pointer: false must stay pinned to Display 1's edge instead of migrating",
    );

    // 3. Cross-display + within-display tracking (`UnderPointer` + `follow_pointer: true`)
    //    migrates smoothly onto Display 2 when the cursor crosses monitors.
    let cross_spec = OverlaySpec::new("cross-badge", (100.0, 40.0), fit_badge).options(
        OverlayOptions {
            display: DisplayTarget::UnderPointer,
            follow_pointer: true,
            placement: Some(OverlayPlacement::FollowPointer { offset: (10.0, 10.0) }),
            input: OverlayInput::None,
            ..Default::default()
        },
    );
    let (cross_host, _) = OverlayHost::new(cross_spec, false, &app_spec, AppOverlayDefaults::default());
    let mut cross = HeadlessOverlay::prepare(
        cross_host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();
    desktop.pointer = Some((150.0, 100.0));
    cross.drain(&desktop, 0.1);
    assert_eq!(cross.frame(), [160.0, 110.0, 100.0, 40.0]);

    desktop.pointer = Some((1350.0, 200.0));
    cross.drain(&desktop, 0.116);
    assert_eq!(cross.frame(), [1360.0, 210.0, 100.0, 40.0]);

    // 3. One-shot `VirtualDesktop::place` treats `FollowPointer` like `AtPointer` (centers when
    //    pointer is on another display).
    let req_follow = crate::windows::PlaceRequest::new(
        DisplayTarget::Primary,
        OverlayPlacement::FollowPointer { offset: (10.0, 10.0) },
    );
    let req_at = crate::windows::PlaceRequest::new(
        DisplayTarget::Primary,
        OverlayPlacement::AtPointer { offset: (10.0, 10.0) },
    );
    assert_eq!(desktop.place(&req_follow, (100.0, 40.0)), desktop.place(&req_at, (100.0, 40.0)));
}

#[test]
fn pointer_edge_policy_headless_live_switch_zero_rebuilds_fit_resize_and_pinning() {
    use crate::PointerEdgePolicy;

    fn fit_card(wide: &bool, _: &mut Cx<bool>) -> El {
        let (w, h) = if *wide { (260.0, 120.0) } else { (120.0, 40.0) };
        crate::el().key("card").size(w, h)
    }

    let script = json!({
        "displays": [
            { "id": 1, "name": "Primary", "frame": [0, 0, 1000, 600], "scale": 1.0, "primary": true },
            { "id": 2, "name": "Right",   "frame": [1000, 0, 1000, 600], "scale": 1.0, "primary": false }
        ],
        "pointer": [900, 540],
        "events": []
    });
    let mut desktop = VirtualDesktop::from_script(Some(&script), 1.0).unwrap();
    let app_spec = AppSpec::new("host", (400.0, 300.0), || (), |_: &(), _| crate::el());

    // 1. Live `set_pointer_edge` on a Fixed + OverlayInput::None overlay moves with 0 view rebuilds.
    let fixed_spec = OverlaySpec::new("indicator", (120.0, 40.0), badge_view)
        .pointer_edge(PointerEdgePolicy::Clamp)
        .options(OverlayOptions {
            display: DisplayTarget::Primary,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
            input: OverlayInput::None,
            ..Default::default()
        });
    let (fixed_host, fixed_handle) =
        OverlayHost::new(fixed_spec, 0u32, &app_spec, AppOverlayDefaults::default());
    assert_eq!(fixed_handle.pointer_edge(), PointerEdgePolicy::Clamp);
    let mut fixed = HeadlessOverlay::prepare(
        fixed_host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();
    fixed.drain(&desktop, 0.0);
    // Clamped at bottom-right: (1000 - 120 = 880, 540 + 16 = 556 fits since 556 + 40 = 596 <= 600).
    assert_eq!(fixed.frame(), [880.0, 556.0, 120.0, 40.0]);
    let commits_before = fixed.rt().stats.commits;

    // Switch live to Flip: X flips to 900 - 16 - 120 = 764, Y stays 556; 0 view rebuilds.
    fixed_handle.set_pointer_edge(PointerEdgePolicy::Flip);
    assert_eq!(fixed_handle.pointer_edge(), PointerEdgePolicy::Flip);
    fixed.drain(&desktop, 0.016);
    assert_eq!(fixed.frame(), [764.0, 556.0, 120.0, 40.0]);
    assert_eq!(fixed.rt().stats.commits, commits_before, "live Flip switch must cause 0 view rebuilds");

    // Switch live to AllowOverflow: preserves 1:1 pointer + offset (916, 556) even past right edge; 0 rebuilds.
    fixed_handle.set_pointer_edge(PointerEdgePolicy::AllowOverflow);
    assert_eq!(fixed_handle.pointer_edge(), PointerEdgePolicy::AllowOverflow);
    fixed.drain(&desktop, 0.032);
    assert_eq!(fixed.frame(), [916.0, 556.0, 120.0, 40.0]);
    assert_eq!(fixed.rt().stats.commits, commits_before, "live AllowOverflow switch must cause 0 view rebuilds");

    // Pointer crosses onto Display 2 while follow_pointer: false -> stays pinned to Primary's edge + offset (1016, 216).
    desktop.pointer = Some((1500.0, 200.0));
    fixed.drain(&desktop, 0.048);
    assert_eq!(fixed.frame(), [1016.0, 216.0, 120.0, 40.0]);
    assert_eq!(fixed.rt().stats.commits, commits_before, "AllowOverflow tracking must stay at 0 rebuilds");

    // 2. ContentSizing::Fit + Flip re-evaluates flip when content grows at the same pointer position.
    desktop.pointer = Some((820.0, 460.0));
    let fit_spec = OverlaySpec::new("fit-card", (120.0, 40.0), fit_card)
        .sizing(ContentSizing::Fit)
        .pointer_edge(PointerEdgePolicy::Flip)
        .options(OverlayOptions {
            display: DisplayTarget::Primary,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
            input: OverlayInput::None,
            ..Default::default()
        });
    let (fit_host, fit_handle) =
        OverlayHost::new(fit_spec, false, &app_spec, AppOverlayDefaults::default());
    assert_eq!(fit_handle.pointer_edge(), PointerEdgePolicy::Flip);
    let mut fit_ov = HeadlessOverlay::prepare(
        fit_host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();

    // Compact (120x40) at (820, 460) + (16, 16) = (836, 476): fits directly (956 <= 1000, 516 <= 600).
    fit_ov.drain(&desktop, 0.064);
    assert_eq!(fit_ov.frame(), [836.0, 476.0, 120.0, 40.0]);

    // Grow to (260x120) at the same pointer (820, 460): primary (836 + 260 = 1096 > 1000) overflows X
    // while Y (476 + 120 = 596 <= 600) still fits -> flips X to 820 - 16 - 260 = 544, keeps Y = 476!
    fit_handle.update(|wide, _| *wide = true);
    fit_ov.drain(&desktop, 0.08);
    assert_eq!(fit_ov.frame(), [544.0, 476.0, 260.0, 120.0]);

    // 3. UnderPointer + follow_pointer: false + AllowOverflow stays pinned to Display 1 when cursor moves to Display 2.
    desktop.pointer = Some((150.0, 100.0));
    let pinned_spec = OverlaySpec::new("pinned-overflow", (100.0, 40.0), badge_view)
        .pointer_edge(PointerEdgePolicy::AllowOverflow)
        .options(OverlayOptions {
            display: DisplayTarget::UnderPointer,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (10.0, 10.0) }),
            input: OverlayInput::None,
            ..Default::default()
        });
    let (pinned_host, _) =
        OverlayHost::new(pinned_spec, 0u32, &app_spec, AppOverlayDefaults::default());
    let mut pinned = HeadlessOverlay::prepare(
        pinned_host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();
    pinned.drain(&desktop, 0.1);
    assert_eq!(pinned.frame(), [160.0, 110.0, 100.0, 40.0]);

    desktop.pointer = Some((1350.0, 200.0));
    pinned.drain(&desktop, 0.116);
    assert_eq!(
        pinned.frame(),
        [1010.0, 210.0, 100.0, 40.0],
        "AllowOverflow with follow_pointer: false must pin to Display 1's edge + offset instead of drifting onto Display 2",
    );
}

#[test]
fn allow_overflow_past_monitor_border_and_live_set_pointer_edge_stay_pinned_on_display_one() {
    use crate::PointerEdgePolicy;

    let script = json!({
        "displays": [
            { "id": 1, "name": "Primary", "frame": [0, 0, 1000, 600], "scale": 1.0, "primary": true },
            { "id": 2, "name": "Right",   "frame": [1000, 0, 1000, 600], "scale": 1.0, "primary": false }
        ],
        "pointer": [200, 200],
        "events": []
    });
    let mut desktop = VirtualDesktop::from_script(Some(&script), 1.0).unwrap();
    let app_spec = AppSpec::new("host", (400.0, 300.0), || (), |_: &(), _| crate::el());

    let spec = OverlaySpec::new("overflow-pin", (200.0, 100.0), badge_view)
        .pointer_edge(PointerEdgePolicy::AllowOverflow)
        .options(OverlayOptions {
            display: DisplayTarget::UnderPointer,
            follow_pointer: false,
            placement: Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
            input: OverlayInput::None,
            ..Default::default()
        });
    let (host, handle) = OverlayHost::new(spec, 0u32, &app_spec, AppOverlayDefaults::default());
    let mut ov = HeadlessOverlay::prepare(
        host,
        &Args::default(),
        false,
        true,
        None,
        1.0,
        true,
        Arc::new(|| {}),
    )
    .unwrap();

    // Open on Display 1 at (200, 200) -> [216, 216, 200, 100].
    ov.drain(&desktop, 0.0);
    assert_eq!(ov.frame(), [216.0, 216.0, 200.0, 100.0]);
    let commits = ov.rt().stats.commits;

    // Push pointer to (990, 200) near Display 1's right border: AllowOverflow places the entire
    // 200x100 window at [1006, 216, 200, 100] (>50%, in fact 100%, inside Display 2's bounds).
    desktop.pointer = Some((990.0, 200.0));
    ov.drain(&desktop, 0.016);
    assert_eq!(ov.frame(), [1006.0, 216.0, 200.0, 100.0]);

    // Cursor now moves onto Display 2 at (1400, 250): must stay pinned to Display 1's right edge
    // + offset [1016, 266, 200, 100] instead of drifting to Display 2 [1416, 266].
    desktop.pointer = Some((1400.0, 250.0));
    ov.drain(&desktop, 0.032);
    assert_eq!(ov.frame(), [1016.0, 266.0, 200.0, 100.0]);

    // Live set_pointer_edge(Flip) while cursor is STILL on Display 2 must stay pinned on Display 1
    // ([800, 266, 200, 100]) rather than migrating onto Display 2, with 0 view rebuilds.
    handle.set_pointer_edge(PointerEdgePolicy::Flip);
    ov.drain(&desktop, 0.048);
    assert_eq!(
        ov.frame(),
        [800.0, 266.0, 200.0, 100.0],
        "live set_pointer_edge(Flip) must preserve Display 1 pin when follow_pointer is false",
    );
    assert_eq!(ov.rt().stats.commits, commits);

    // Live set_pointer_edge(Clamp) and back to AllowOverflow while cursor stays on Display 2.
    handle.set_pointer_edge(PointerEdgePolicy::Clamp);
    ov.drain(&desktop, 0.064);
    assert_eq!(ov.frame(), [800.0, 266.0, 200.0, 100.0]);
    handle.set_pointer_edge(PointerEdgePolicy::AllowOverflow);
    ov.drain(&desktop, 0.080);
    assert_eq!(ov.frame(), [1016.0, 266.0, 200.0, 100.0]);
    assert_eq!(ov.rt().stats.commits, commits);
}

#[test]
fn headless_resolve_frame_and_callbacks_guard_non_finite_hide_and_close() {
    use super::headless::{HeadlessDesktop, HeadlessDisplay};

    struct BadDesktop;
    impl HeadlessDesktop for BadDesktop {
        fn display_count(&self) -> usize { 1 }
        fn display_at(&self, _idx: usize) -> HeadlessDisplay {
            HeadlessDisplay { id: 1, frame: [f64::NAN, f64::from(f32::MAX), f64::INFINITY, -50.0], primary: true }
        }
        fn primary_display_id(&self) -> u32 { 1 }
        fn pointer(&self) -> Option<(f64, f64)> { Some((f64::NAN, 10.0)) }
    }

    let script = json!({
        "displays": [{ "id": 1, "name": "Primary", "frame": [0, 0, 1000, 600], "scale": 1.0, "primary": true }],
        "pointer": [200, 200],
        "events": []
    });
    let desktop = VirtualDesktop::from_script(Some(&script), 1.0).unwrap();
    let app_spec = AppSpec::new("host", (400.0, 300.0), || (), |_: &(), _| crate::el());
    let spec = OverlaySpec::new("headless-guard", (200.0, 100.0), badge_view)
        .sizing(ContentSizing::FitHeight)
        .options(OverlayOptions::default());
    let (host, handle) = OverlayHost::new(spec, 0u32, &app_spec, AppOverlayDefaults::default());
    let mut ov = HeadlessOverlay::prepare(host, &Args::default(), false, true, None, 1.0, true, Arc::new(|| {})).unwrap();

    handle.resize((f32::NAN, f32::INFINITY));
    handle.set_placement(Some(OverlayPlacement::Rect { x: f32::NAN, y: f32::MAX, width: f32::NAN, height: -5.0 }));
    ov.drain(&BadDesktop, 0.0);
    for bad_scale in [f32::NAN, 0.0, -2.0, f32::INFINITY] {
        ov.resolve_frame(&desktop, 2.0);
        assert_eq!(ov.rt().window_scale(), 2.0);
        ov.resolve_frame(&BadDesktop, bad_scale);
        let f = ov.frame();
        assert!(f.into_iter().all(f32::is_finite));
        assert_eq!((f[0], f[1], f[2]), (0.0, f32::MAX, 1.0));
        assert!(f[3] >= 1.0);
        assert_eq!(ov.rt().window_scale(), 1.0);
    }

    let discarded = Arc::new(AtomicUsize::new(0));
    let requeued = Arc::new(AtomicUsize::new(0));
    let (d, r) = (discarded.clone(), requeued.clone());
    handle.after_presented(move |_, outcome, tx| {
        assert!(matches!(outcome, crate::PresentedOutcome::Discarded));
        d.fetch_add(1, Ordering::Relaxed);
        tx.after_presented(move |_: &mut u32, next_outcome, _| {
            assert!(matches!(next_outcome, crate::PresentedOutcome::Presented(None)));
            r.fetch_add(1, Ordering::Relaxed);
        });
    });
    handle.hide();
    ov.drain(&desktop, 0.016);
    assert!(!ov.drawing());
    assert_eq!((discarded.load(Ordering::Relaxed), requeued.load(Ordering::Relaxed)), (1, 0));
    assert!(ov.rt().has_pending_after_presented());

    let hidden = Arc::new(AtomicUsize::new(0));
    let h = hidden.clone();
    handle.after_hidden(move |_, _| { h.fetch_add(1, Ordering::Relaxed); });
    ov.drain(&desktop, 0.032);
    ov.drain(&desktop, 0.048);
    assert_eq!((hidden.load(Ordering::Relaxed), requeued.load(Ordering::Relaxed)), (1, 0));

    handle.show();
    ov.drain(&desktop, 0.064);
    assert!(ov.drawing());
    let pending_ids = ov.rt_mut().take_after_presented();
    assert_eq!(pending_ids.len(), 1);
    for id in pending_ids {
        ov.with_driver(&mut |rt, app| {
            let _ = rt.deliver_after_presented(app, id, crate::PresentedOutcome::Presented(None));
        });
    }
    assert_eq!(requeued.load(Ordering::Relaxed), 1);
    let h = hidden.clone();
    handle.after_hidden(move |_, _| { h.fetch_add(1, Ordering::Relaxed); });
    ov.rt_mut().shell_request = Some(crate::el::Shell::Close);
    ov.drain(&desktop, 0.080);
    assert!(!ov.drawing());
    assert_eq!(hidden.load(Ordering::Relaxed), 2);

    let captures = Arc::new(AtomicUsize::new(0));
    let c = captures.clone();
    handle.update(move |_, tx| {
        tx.capture_frame(move |_: &mut u32, res, _| {
            assert!(matches!(res, Err(crate::CaptureError::WindowClosed)));
            c.fetch_add(1, Ordering::Relaxed);
        });
    });
    ov.drain(&desktop, 0.096);
    assert_eq!(captures.load(Ordering::Relaxed), 0);
    let d = discarded.clone();
    handle.after_presented(move |_, outcome, _| {
        assert!(matches!(outcome, crate::PresentedOutcome::Discarded));
        d.fetch_add(1, Ordering::Relaxed);
    });
    handle.close();
    ov.drain(&desktop, 0.112);
    assert!(ov.finished());
    assert_eq!(discarded.load(Ordering::Relaxed), 2);
    assert_eq!(captures.load(Ordering::Relaxed), 1);
}
