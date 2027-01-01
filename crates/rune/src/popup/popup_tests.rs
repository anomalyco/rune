use std::cell::RefCell;
use std::rc::Rc;

use super::host::BackendEvent;
use super::{
    CommitOrigin, DismissPhase, MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH,
    MAX_POPUP_SHADOW_INSETS, MAX_POPUPS_PER_HOST,
    PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupDismissReason, PopupEffect,
    PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHost, PopupId,
    PopupInputKind, PopupNotification, PopupOutcome, PopupParent, PopupPlacement, PopupSerial,
    PopupSpec, PopupState, RepositionPhase, SerialTracker, SerialValidation, sanitize_scale_factor,
    step,
};

#[path = "mock_backend_tests.rs"]
mod mock_backend_tests;
use mock_backend_tests::*;

#[test]
fn state_machine_full_lifecycle_gates_mapped_on_buffer_commit() {
    let mut state = PopupState::Closed;
    let placement = sample_placement();
    let serial = PopupSerial::new(1, 77, 1, PopupInputKind::Pointer);

    let eff = step(
        &mut state,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: placement,
            scale_factor: 2.0,
            grab_attached: true,
            trigger_serial: Some(serial),
            return_focus_on_dismiss: true,
        },
    );
    assert!(eff.is_empty());
    assert!(state.is_open() && !state.is_mapped());

    let rect = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::Configured {
            rect,
            serial: 101,
            scale_factor: None,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::AckConfigure { serial: 101 },
            PopupEffect::CommitWindowGeometry {
                width: 180.0,
                height: 120.0
            },
            PopupEffect::PresentFrame {
                rect,
                scale_factor: 2.0,
                configure_serial: 101
            },
        ]
    );
    // Not Mapped until FrameCommitted matches configure_serial!
    assert!(matches!(
        state,
        PopupState::PendingCommit {
            origin: CommitOrigin::InitialMap,
            ..
        }
    ));
    assert!(!state.is_mapped() && state.rect().is_none());
    assert!(
        step(
            &mut state,
            PopupEvent::FrameCommitted {
                configure_serial: 999
            }
        )
        .is_empty()
    );
    assert!(!state.is_mapped());

    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::FrameCommitted {
            configure_serial: 101,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![PopupEffect::NotifyPlaced {
            rect,
            scale_factor: 2.0,
            configure_serial: 101
        }]
    );
    assert!(state.is_mapped() && state.rect() == Some(rect));

    let moved = PopupPlacement::above(
        PopupAnchorRect::new(40.0, 300.0, 120.0, 32.0),
        (200.0, 90.0),
        4.0,
    );
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::RepositionRequested {
            placement: moved,
            token: 7,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![PopupEffect::SendReposition {
            placement: moved,
            token: 7
        }]
    );
    assert!(matches!(
        state,
        PopupState::Repositioning {
            token: 7,
            phase: RepositionPhase::AwaitingToken,
            ..
        }
    ));

    // Stale token ignored; reactive configure waits for commit and stays in AwaitingToken.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 6 }).is_empty());
    let reactive = PopupAnchorRect::new(42.0, 56.0, 180.0, 120.0);
    let _ = step(
        &mut state,
        PopupEvent::Configured {
            rect: reactive,
            serial: 102,
            scale_factor: None,
        },
    );
    assert!(
        state.is_mapped(),
        "reconfiguring an already-mapped popup preserves is_mapped()"
    );
    let _ = step(
        &mut state,
        PopupEvent::FrameCommitted {
            configure_serial: 102,
        },
    );
    assert!(matches!(
        state,
        PopupState::Repositioning {
            phase: RepositionPhase::AwaitingToken,
            ..
        }
    ));

    // Matching token moves to TokenAcked; configure + FrameCommitted completes Repositioned.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 7 }).is_empty());
    assert!(matches!(
        state,
        PopupState::Repositioning {
            phase: RepositionPhase::TokenAcked,
            ..
        }
    ));
    let final_rect = PopupAnchorRect::new(40.0, 206.0, 200.0, 90.0);
    let _ = step(
        &mut state,
        PopupEvent::Configured {
            rect: final_rect,
            serial: 103,
            scale_factor: Some(1.5),
        },
    );
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::FrameCommitted {
            configure_serial: 103,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![PopupEffect::NotifyRepositioned {
            token: 7,
            rect: final_rect,
            scale_factor: 1.5,
            configure_serial: 103,
        }]
    );

    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::DismissRequested {
            reason: PopupDismissReason::Escape,
            live_children: 0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);
    assert!(matches!(
        state,
        PopupState::Dismissing {
            phase: DismissPhase::DestroyingNative,
            ..
        }
    ));

    let eff: Vec<_> = step(&mut state, PopupEvent::NativeDestroyed)
        .into_iter()
        .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::NotifyDismissed {
                reason: PopupDismissReason::Escape
            },
            PopupEffect::RestoreParentKeyboardFocus,
        ]
    );
    assert_eq!(
        state,
        PopupState::Dismissed {
            reason: PopupDismissReason::Escape
        }
    );
}

#[test]
fn state_machine_dismiss_phase_and_pre_map_popup_done_and_surface_failure() {
    let mut state = PopupState::Closed;
    let _ = step(
        &mut state,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: true,
            trigger_serial: None,
            return_focus_on_dismiss: true,
        },
    );
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::DismissRequested {
            reason: PopupDismissReason::Programmatic,
            live_children: 2,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![PopupEffect::CascadeDismissChildren {
            reason: PopupDismissReason::ParentPopupDismissed
        }]
    );
    assert!(matches!(
        state,
        PopupState::Dismissing {
            phase: DismissPhase::AwaitingChildren { remaining: 2 },
            ..
        }
    ));
    assert!(step(&mut state, PopupEvent::NativeDestroyed).is_empty());
    assert!(step(&mut state, PopupEvent::ChildDismissed).is_empty());
    let eff: Vec<_> = step(&mut state, PopupEvent::ChildDismissed)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);

    // Pre-commit popup_done on PendingCommit(InitialMap) rejects the grab serial.
    let mut s2 = PopupState::Closed;
    let serial = PopupSerial::new(2, 999, 1, PopupInputKind::Pointer);
    let _ = step(
        &mut s2,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: true,
            trigger_serial: Some(serial),
            return_focus_on_dismiss: true,
        },
    );
    let rect = PopupAnchorRect::new(10.0, 20.0, 100.0, 50.0);
    let _ = step(
        &mut s2,
        PopupEvent::Configured {
            rect,
            serial: 5,
            scale_factor: None,
        },
    );
    let eff: Vec<_> = step(
        &mut s2,
        PopupEvent::CompositorPopupDone { live_children: 0 },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::InvalidateSerial { serial },
            PopupEffect::DestroyNativePopup
        ]
    );
    let done: Vec<_> = step(&mut s2, PopupEvent::NativeDestroyed)
        .into_iter()
        .collect();
    assert!(done.contains(&PopupEffect::NotifyDismissed {
        reason: PopupDismissReason::GrabRejected
    }));

    // Scale + RepositionRejected + SurfaceFailed.
    let mut s3 = PopupState::Closed;
    let _ = step(
        &mut s3,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: false,
            trigger_serial: None,
            return_focus_on_dismiss: false,
        },
    );
    let _ = step(
        &mut s3,
        PopupEvent::Configured {
            rect,
            serial: 5,
            scale_factor: None,
        },
    );
    let _ = step(
        &mut s3,
        PopupEvent::FrameCommitted {
            configure_serial: 5,
        },
    );
    assert!(
        step(
            &mut s3,
            PopupEvent::ScaleChanged {
                scale_factor: f32::NAN
            }
        )
        .is_empty()
    );
    assert_eq!(
        step(&mut s3, PopupEvent::ScaleChanged { scale_factor: 2.0 })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![PopupEffect::UpdateBufferScale { scale_factor: 2.0 }]
    );
    let _ = step(
        &mut s3,
        PopupEvent::RepositionRequested {
            placement: sample_placement(),
            token: 4,
        },
    );
    assert!(step(&mut s3, PopupEvent::RepositionRejected).is_empty());
    assert!(matches!(s3, PopupState::Mapped { configure_serial: 5, rect: r, .. } if r == rect));
    let fail_eff: Vec<_> = step(&mut s3, PopupEvent::SurfaceFailed { live_children: 0 })
        .into_iter()
        .collect();
    assert_eq!(fail_eff, vec![PopupEffect::DestroyNativePopup]);
    let _ = step(&mut s3, PopupEvent::NativeDestroyed);
    assert_eq!(
        s3,
        PopupState::Dismissed {
            reason: PopupDismissReason::SurfaceFailed
        }
    );
}

#[test]
fn serial_tracker_handles_zero_generations_rejections_and_seat_removal() {
    let mut tracker = SerialTracker::new();
    let s0 = tracker.record(1, 0, PopupInputKind::Pointer);
    assert_eq!(tracker.validate(s0), SerialValidation::Valid);
    tracker.reject(s0);
    assert_eq!(tracker.validate(s0), SerialValidation::Stale);
    let s0_fresh = tracker.record(1, 0, PopupInputKind::Keyboard);
    assert_eq!(tracker.validate(s0_fresh), SerialValidation::Valid);
    tracker.invalidate_all();
    assert_eq!(tracker.validate(s0_fresh), SerialValidation::Stale);
    let s_seat3 = tracker.record(3, 55, PopupInputKind::Touch);
    tracker.invalidate_seat(3);
    assert_eq!(tracker.validate(s_seat3), SerialValidation::Stale);
    for i in 0..32u32 {
        let s = tracker.record(1, 100 + i, PopupInputKind::Pointer);
        tracker.reject(s);
    }
    let newest = PopupSerial::new(1, 131, tracker.generation(), PopupInputKind::Pointer);
    assert_eq!(tracker.validate(newest), SerialValidation::Stale);
}

#[test]
fn placement_flip_slide_resize_and_mixed_dpi_scales() {
    let area = PopupAnchorRect::new(0.0, 0.0, 400.0, 300.0);
    let anchor = PopupAnchorRect::new(20.0, 250.0, 80.0, 30.0);
    let res = PopupPlacement::below(anchor, (120.0, 100.0), 6.0).resolve_in_bounds(area, 1.0);
    assert!(res.flipped_y() && !res.is_constrained());
    assert_eq!(res.rect(), PopupAnchorRect::new(20.0, 144.0, 120.0, 100.0));

    let row = PopupAnchorRect::new(310.0, 40.0, 70.0, 24.0);
    let sub = PopupPlacement::right_of(row, (100.0, 80.0), 4.0).resolve_in_bounds(area, 2.0);
    assert!(sub.flipped_x());
    assert_eq!(sub.rect(), PopupAnchorRect::new(206.0, 40.0, 100.0, 80.0));
    assert_eq!(sub.physical_size(), (200, 160));
    assert_eq!(sub.physical_rect(), [412, 80, 200, 160]);

    let tight = PopupAnchorRect::new(0.0, 0.0, 300.0, 200.0);
    let mid = PopupAnchorRect::new(20.0, 85.0, 80.0, 30.0);
    let slid = PopupPlacement::below(mid, (120.0, 140.0), 0.0)
        .constraints(PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::SLIDE_Y)
        .resolve_in_bounds(tight, 1.0);
    assert!(!slid.flipped_y() && slid.slid_y() && slid.rect().y() == 60.0);

    let resized = PopupPlacement::below(mid, (120.0, 260.0), 0.0)
        .min_size(60.0, 80.0)
        .constraints(PopupConstraintAdjustment::ALL)
        .resolve_in_bounds(tight, 1.5);
    assert!(resized.resized_y() && resized.rect().height() == 200.0);
    assert_eq!(resized.physical_size(), (180, 300));

    let small = PopupAnchorRect::new(0.0, 0.0, 100.0, 100.0);
    let ctr = PopupAnchorRect::new(50.0, 50.0, 10.0, 10.0);
    let neg = PopupPlacement::new(ctr, (150.0, 40.0))
        .anchor(PopupAnchorEdge::TopLeft)
        .gravity(PopupGravity::BottomLeft)
        .constraints(PopupConstraintAdjustment::SLIDE_X)
        .resolve_in_bounds(small, 1.0);
    assert_eq!(neg.rect().right(), 100.0);

    assert_eq!(sanitize_scale_factor(0.0), 1.0);
    assert_eq!(sanitize_scale_factor(f32::NAN), 1.0);
    assert!(!PopupPlacement::new(anchor, (0.0, 10.0)).is_valid());
    for (scale, expected) in [
        (1.0_f32, (101, 51)),
        (1.25, (126, 64)),
        (1.5, (152, 77)),
        (2.0, (202, 102)),
    ] {
        assert_eq!(
            PopupPlacement::at_point(10.0, 10.0, (101.0, 51.0))
                .resolve_in_bounds(area, scale)
                .physical_size(),
            expected
        );
    }
}

#[test]
fn host_enforces_mapped_parent_and_topmost_grab_stack() {
    let (mut host, shared) = host_with_mock();
    let s1 = host.record_input_serial(1, 10, PopupInputKind::Pointer);
    let r = PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0);

    let root = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("root popup");
    assert_eq!(
        host.open(&PopupSpec::nested(root.id(), sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentPopupNotMapped)
    );
    map_popup(&mut host, &shared, root.id(), r, 1);

    assert_eq!(
        host.open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1)
        ),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::GrabNotTopmost)
    );

    let c1 = host
        .open(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("child 1");
    map_popup(&mut host, &shared, c1.id(), r, 2);
    let gc = host
        .open(
            &PopupSpec::nested(c1.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("grandchild");
    map_popup(&mut host, &shared, gc.id(), r, 3);

    assert_eq!(
        host.open(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1)
        ),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::GrabNotTopmost)
    );
    let ungrabbed_sib = host
        .open(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("prefer grab degrades when not topmost");
    assert!(!ungrabbed_sib.grab_attached());
    host.dismiss(ungrabbed_sib.id(), PopupDismissReason::Programmatic);

    host.dismiss(c1.id(), PopupDismissReason::Programmatic);
    let c2 = host
        .open(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("sibling grabs after c1 dismissed");
    assert!(c2.grab_attached());

    shared.borrow_mut().destroyed.clear();
    host.dismiss(root.id(), PopupDismissReason::Programmatic);
    assert_eq!(shared.borrow().destroyed, vec![c2.id(), root.id()]);
    assert!(host.take_parent_focus_restore());
}

#[test]
fn host_branching_ungrabbed_cascade_destroys_topmost_first() {
    let (mut host, shared) = host_with_mock();
    let r = PopupAnchorRect::new(0.0, 0.0, 100.0, 60.0);
    let root = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("root");
    map_popup(&mut host, &shared, root.id(), r, 1);
    let c1 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("c1");
    map_popup(&mut host, &shared, c1.id(), r, 2);
    let gc = host
        .open(&PopupSpec::nested(c1.id(), sample_placement()))
        .into_handle()
        .expect("gc");
    map_popup(&mut host, &shared, gc.id(), r, 3);
    let c2 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("c2");

    assert_eq!(
        host.children_of(PopupParent::Popup(root.id())),
        vec![c1.id(), c2.id()]
    );
    host.dismiss(root.id(), PopupDismissReason::Programmatic);
    assert_eq!(
        shared.borrow().destroyed,
        vec![c2.id(), gc.id(), c1.id(), root.id()]
    );
    assert!(!host.has_live_popups());
}

#[test]
fn host_notifications_bounded_limits_focus_bubbling_and_default_fallback() {
    let (mut host, shared) = host_with_mock();
    let r = PopupAnchorRect::new(0.0, 0.0, 80.0, 40.0);
    let root = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("root");
    map_popup(&mut host, &shared, root.id(), r, 1);

    let child = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("child");
    host.dismiss(child.id(), PopupDismissReason::Escape);
    for i in 0..(MAX_NOTIFICATIONS_PER_HOST + 40) {
        shared
            .borrow_mut()
            .pending_events
            .push_back(BackendEvent::PointerButton {
                id: root.id(),
                seat: 1,
                serial: i as u32,
                button: crate::PointerButton::Primary,
                pressed: false,
                x: 1.0,
                y: 1.0,
            });
    }
    let notes = host.poll_events();
    assert_eq!(notes.len(), MAX_NOTIFICATIONS_PER_HOST);
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: child.id(),
        reason: PopupDismissReason::Escape,
    }));

    let c_focus = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("cf");
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: c_focus.id(),
            focused: true,
        });
    let _ = host.poll_events();
    assert!(host.handle_escape() && !host.take_parent_focus_restore());
    assert!(host.handle_escape() && host.take_parent_focus_restore());

    let base = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("base");
    map_popup(&mut host, &shared, base.id(), r, 2);
    let mut parent = base.id();
    for i in 1..MAX_POPUP_DEPTH {
        let next = host
            .open(&PopupSpec::nested(parent, sample_placement()))
            .into_handle()
            .expect("depth");
        map_popup(&mut host, &shared, next.id(), r, 10 + i as u32);
        parent = next.id();
    }
    assert_eq!(
        host.open(&PopupSpec::nested(parent, sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::NestingLimitExceeded)
    );
    while host.live_ids().len() < MAX_POPUPS_PER_HOST {
        assert!(host.open(&PopupSpec::new(sample_placement())).is_native());
    }
    assert_eq!(
        host.open(&PopupSpec::new(sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::PopupLimitExceeded)
    );
    drop(host);
    assert_eq!(shared.borrow().ops.last(), Some(&MockOp::Shutdown));

    let mut default_host = PopupHost::new();
    assert!(!default_host.is_native_supported());
    let outcome = default_host.open(&PopupSpec::new(sample_placement()));
    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    ))]
    assert_eq!(
        outcome,
        PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotAvailable)
    );
    #[cfg(not(any(
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )))]
    assert_eq!(
        outcome,
        PopupOutcome::FallbackInWindow(PopupFallbackReason::UnsupportedPlatform)
    );
}

#[test]
fn pointer_cancel_clears_runtime_capture_without_activating_button() {
    use super::PopupAction;
    use crate::{PointerButton, el};

    let (mut host, shared) = host_with_mock();
    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), |ctx| {
            let sender = ctx.sender();
            el().key("btn")
                .size(120.0, 40.0)
                .on_press(sender.on_press("run"))
        })
        .into_handle()
        .expect("open_interactive");
    let id = popup.id();
    map_popup(
        &mut host,
        &shared,
        id,
        PopupAnchorRect::new(0.0, 0.0, 120.0, 40.0),
        1,
    );
    let push = |ev| shared.borrow_mut().pending_events.push_back(ev);
    let btn = |serial, pressed| BackendEvent::PointerButton {
        id,
        seat: 1,
        serial,
        button: PointerButton::Primary,
        pressed,
        x: 20.0,
        y: 20.0,
    };

    // `PointerLeave` preserves held capture; `PointerCancel` clears it without firing `on_press`,
    // including when a stray release arrives afterward.
    push(BackendEvent::PointerEnter { id, x: 20.0, y: 20.0 });
    push(btn(10, true));
    let _ = host.poll_events();
    assert!(host.content_pressing(id));
    push(BackendEvent::PointerLeave { id });
    let _ = host.poll_events();
    assert!(host.content_pressing(id));
    push(BackendEvent::PointerCancel { id });
    let _ = host.poll_events();
    assert!(!host.content_pressing(id));
    assert_eq!(host.content_pointer(id), None);
    assert!(host.drain_actions().is_empty());
    push(btn(11, false));
    let _ = host.poll_events();
    assert!(host.drain_actions().is_empty());

    // Direct `PointerCancel` while hovered clears both capture and hover, and later clicks work.
    push(BackendEvent::PointerEnter { id, x: 20.0, y: 20.0 });
    push(btn(12, true));
    let _ = host.poll_events();
    assert!(host.content_pressing(id));
    push(BackendEvent::PointerCancel { id });
    let _ = host.poll_events();
    assert!(!host.content_pressing(id));
    assert_eq!(host.content_pointer(id), None);
    assert!(host.drain_actions().is_empty());

    push(BackendEvent::PointerEnter { id, x: 20.0, y: 20.0 });
    push(btn(13, true));
    push(btn(14, false));
    let _ = host.poll_events();
    assert_eq!(host.drain_actions(), vec![PopupAction::new(id, "run")]);
}

#[test]
fn popup_spec_native_shadow_and_shadow_insets_defaults_clamping_and_round_trip() {
    let default_spec = PopupSpec::new(sample_placement());
    assert!(default_spec.has_native_shadow());
    assert_eq!(default_spec.get_shadow_insets(), 0.0);

    let custom = PopupSpec::new(sample_placement())
        .native_shadow(false)
        .shadow_insets(18.5);
    assert!(!custom.has_native_shadow());
    assert_eq!(custom.get_shadow_insets(), 18.5);

    // Non-finite and non-positive values clamp to 0.0; values above MAX clamp to MAX.
    for zeroed in [
        0.0_f32,
        -0.0,
        -12.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ] {
        let spec = PopupSpec::new(sample_placement()).shadow_insets(zeroed);
        assert_eq!(spec.get_shadow_insets(), 0.0, "input={zeroed:?}");
    }
    let capped = PopupSpec::new(sample_placement()).shadow_insets(MAX_POPUP_SHADOW_INSETS + 50.0);
    assert_eq!(capped.get_shadow_insets(), MAX_POPUP_SHADOW_INSETS);
}

#[test]
fn host_threads_native_shadow_and_syncs_content_viewport_to_effective_shadow_insets() {
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().needs_runtime = true;

    let observed_translucent = Rc::new(RefCell::new(None));
    let observed_ref = Rc::clone(&observed_translucent);
    let spec = PopupSpec::new(sample_placement())
        .passive(true)
        .native_shadow(false)
        .shadow_insets(16.0);
    let h = host
        .open_with(&spec, move |rect, _| {
            *observed_ref.borrow_mut() = Some(rect);
            crate::el().w(rect.width()).h(rect.height())
        })
        .into_handle()
        .expect("translucent popup");

    assert!(host.popup_supports_transparency(h.id()));
    assert_eq!(host.effective_shadow_insets(h.id()), 16.0);
    assert!(shared.borrow().ops.iter().any(|op| {
        matches!(
            op,
            MockOp::Open {
                id,
                passive: true,
                native_shadow: false,
                shadow_insets,
                ..
            } if *id == h.id() && (*shadow_insets - 16.0).abs() <= f32::EPSILON
        )
    }));

    // Configured rect stays strictly the logical card bounds; PopupContent receives the expanded
    // surface rect (logical + 2*bleed) so client-drawn .padding(bleed) + .elevate() renders cleanly.
    let logical = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    map_popup(&mut host, &shared, h.id(), logical, 1);
    assert_eq!(host.configured_rect(h.id()), Some(logical));
    assert_eq!(
        *observed_translucent.borrow(),
        Some(PopupAnchorRect::new(24.0, 40.0, 212.0, 152.0))
    );

    // On an opaque WSI fallback, transparency is false, effective insets clamp to 0.0, and
    // PopupContent stays at the exact logical card size with zero black border padding.
    shared.borrow_mut().supports_transparency = false;
    let observed_opaque = Rc::new(RefCell::new(None));
    let observed_opaque_ref = Rc::clone(&observed_opaque);
    let h_opaque = host
        .open_with(&spec, move |rect, _| {
            *observed_opaque_ref.borrow_mut() = Some(rect);
            crate::el().w(rect.width()).h(rect.height())
        })
        .into_handle()
        .expect("opaque popup");
    assert!(!host.popup_supports_transparency(h_opaque.id()));
    assert_eq!(host.effective_shadow_insets(h_opaque.id()), 0.0);
    map_popup(&mut host, &shared, h_opaque.id(), logical, 2);
    assert_eq!(host.configured_rect(h_opaque.id()), Some(logical));
    assert_eq!(*observed_opaque.borrow(), Some(logical));

    // Dismissed popups report no transparency and 0.0 effective insets.
    host.dismiss(h.id(), PopupDismissReason::Programmatic);
    assert!(!host.popup_supports_transparency(h.id()));
    assert_eq!(host.effective_shadow_insets(h.id()), 0.0);
}

#[test]
fn compositor_managed_grab_survives_parent_focus_loss_before_popup_enter() {
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().compositor_manages_grab_dismiss = true;
    let _ = host.record_input_serial(1, 42, PopupInputKind::Pointer);

    let spec = PopupSpec::new(sample_placement())
        .grab(PopupGrabPolicy::PreferGrab)
        .dismiss_on_parent_deactivate(true);
    let handle = host.open(&spec).into_handle().expect("grabbing popup");
    assert!(handle.grab_attached());
    assert!(!host.owns_keyboard_focus());

    // Parent receives `wl_keyboard.leave` while the popup is still awaiting initial configure.
    host.handle_parent_focus_changed(false);
    assert!(host.state(handle.id()).is_some());
    assert!(host.take_notifications().is_empty());

    // Still stays open if `wl_keyboard.leave` arrives after mapping but before `enter`.
    map_popup(
        &mut host,
        &shared,
        handle.id(),
        PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0),
        7,
    );
    host.handle_parent_focus_changed(false);
    assert!(host.state(handle.id()).is_some());

    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: handle.id(),
            focused: true,
        });
    let _ = host.poll_events();
    assert!(host.owns_keyboard_focus());

    // Compositor-driven dismissal still closes the popup via `PopupDone`.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PopupDone { id: handle.id() });
    let notes = host.poll_events();
    assert!(host.state(handle.id()).is_none());
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: handle.id(),
        reason: PopupDismissReason::CompositorDone,
    }));
}

#[test]
fn compositor_managed_grab_rejection_and_ungrabbed_still_dismiss_on_focus_loss() {
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().compositor_manages_grab_dismiss = true;
    let _ = host.record_input_serial(1, 51, PopupInputKind::Pointer);

    // Pre-map `PopupDone` queued before `handle_parent_focus_changed(false)` reports GrabRejected.
    let rejected = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .dismiss_on_parent_deactivate(true),
        )
        .into_handle()
        .expect("rejected popup");
    assert!(rejected.grab_attached());
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PopupDone { id: rejected.id() });
    host.handle_parent_focus_changed(false);
    assert!(host.state(rejected.id()).is_none());
    assert!(host.take_notifications().contains(&PopupNotification::Dismissed {
        id: rejected.id(),
        reason: PopupDismissReason::GrabRejected,
    }));

    // Non-grabbing popups still dismiss with `ParentDeactivated` when the parent loses focus.
    let plain = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::None)
                .dismiss_on_parent_deactivate(true),
        )
        .into_handle()
        .expect("plain popup");
    assert!(!plain.grab_attached());
    host.handle_parent_focus_changed(false);
    assert!(host.state(plain.id()).is_none());
    assert!(host.take_notifications().contains(&PopupNotification::Dismissed {
        id: plain.id(),
        reason: PopupDismissReason::ParentDeactivated,
    }));

    // Backends without compositor-managed grabs keep dismissing unfocused grabbing popups.
    shared.borrow_mut().compositor_manages_grab_dismiss = false;
    let _ = host.record_input_serial(1, 52, PopupInputKind::Pointer);
    let local_grab = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .dismiss_on_parent_deactivate(true),
        )
        .into_handle()
        .expect("local grab popup");
    assert!(local_grab.grab_attached());
    host.handle_parent_focus_changed(false);
    assert!(host.state(local_grab.id()).is_none());
    assert!(host.take_notifications().contains(&PopupNotification::Dismissed {
        id: local_grab.id(),
        reason: PopupDismissReason::ParentDeactivated,
    }));
}

#[path = "host_input_tests.rs"]
mod host_input_tests;

#[path = "host_surface_tests.rs"]
mod host_surface_tests;

#[path = "host_motion_tests.rs"]
mod host_motion_tests;

#[path = "host_clipboard_tests.rs"]
mod host_clipboard_tests;

#[path = "host_a11y_tests.rs"]
mod host_a11y_tests;

#[path = "host_touch_tests.rs"]
mod host_touch_tests;

#[path = "host_simulated_tests.rs"]
mod host_simulated_tests;

#[path = "host_shared_tests.rs"]
mod host_shared_tests;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "host_drop_tests.rs"]
mod host_drop_tests;

#[cfg(not(target_arch = "wasm32"))]
#[path = "host_settings_tests.rs"]
mod host_settings_tests;
