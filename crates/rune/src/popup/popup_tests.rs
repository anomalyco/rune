use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::WindowHandle;

use super::host::{BackendEvent, BackendOpenRequest, PopupBackend};
use super::{
    MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST, PopupAnchorEdge, PopupAnchorRect,
    PopupConstraintAdjustment, PopupDismissReason, PopupEffect, PopupEvent, PopupFallbackReason,
    PopupGrabPolicy, PopupGravity, PopupHost, PopupId, PopupInputKind, PopupNotification,
    PopupOutcome, PopupParent, PopupPlacement, PopupSerial, PopupSpec, PopupState, SerialTracker,
    SerialValidation, sanitize_scale_factor, step,
};

#[derive(Clone, Debug, PartialEq)]
enum MockOp {
    Open {
        id: PopupId,
        parent_popup: Option<PopupId>,
        scale: f32,
        grab: Option<(u32, u32)>,
        grab_required: bool,
    },
    AckConfigure {
        id: PopupId,
        serial: u32,
        width: f32,
        height: f32,
    },
    Reposition {
        id: PopupId,
        token: u32,
        size: (f32, f32),
        scale: f32,
    },
    SetBufferScale {
        id: PopupId,
        scale: f32,
    },
    Destroy(PopupId),
    Shutdown,
}

#[derive(Default)]
struct MockShared {
    supported: bool,
    ops: Vec<MockOp>,
    destroyed: Vec<PopupId>,
    pending_events: VecDeque<BackendEvent>,
    latest_wire_serial: Option<(u32, u32, PopupInputKind)>,
    force_open_error: Option<PopupFallbackReason>,
    drop_grab_on_open: bool,
    reposition_error: Option<PopupFallbackReason>,
}

struct MockBackend {
    shared: Rc<RefCell<MockShared>>,
}

impl MockBackend {
    fn new() -> (Box<dyn PopupBackend>, Rc<RefCell<MockShared>>) {
        let shared = Rc::new(RefCell::new(MockShared {
            supported: true,
            ..Default::default()
        }));
        (Box::new(Self { shared: shared.clone() }), shared)
    }
}

impl PopupBackend for MockBackend {
    fn is_supported(&self, _: Option<&WindowHandle>) -> bool {
        self.shared.borrow().supported
    }

    fn attach_parent(&mut self, _: &WindowHandle) {}

    fn latest_input_serial(&mut self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        self.shared.borrow().latest_wire_serial
    }

    fn open(
        &mut self,
        _: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Open {
            id: req.id,
            parent_popup: req.parent_popup,
            scale: req.scale_factor,
            grab: req.grab,
            grab_required: req.grab_required,
        });
        if let Some(err) = s.force_open_error {
            return Err(err);
        }
        Ok(req.grab.is_some() && !s.drop_grab_on_open)
    }

    fn ack_configure(&mut self, id: PopupId, serial: u32, width: f32, height: f32) {
        self.shared.borrow_mut().ops.push(MockOp::AckConfigure {
            id,
            serial,
            width,
            height,
        });
    }

    fn reposition(
        &mut self,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Reposition {
            id,
            token,
            size: placement.size(),
            scale: scale_factor,
        });
        if let Some(err) = s.reposition_error {
            return Err(err);
        }
        Ok(())
    }

    fn set_buffer_scale(&mut self, id: PopupId, scale_factor: f32) {
        self.shared.borrow_mut().ops.push(MockOp::SetBufferScale {
            id,
            scale: scale_factor,
        });
    }

    fn destroy(&mut self, id: PopupId) {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Destroy(id));
        s.destroyed.push(id);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        self.shared.borrow_mut().pending_events.drain(..).collect()
    }

    fn shutdown(&mut self) {
        self.shared.borrow_mut().ops.push(MockOp::Shutdown);
    }
}

fn sample_placement() -> PopupPlacement {
    PopupPlacement::below(PopupAnchorRect::new(40.0, 20.0, 120.0, 32.0), (180.0, 120.0), 4.0)
}

fn host_with_mock() -> (PopupHost, Rc<RefCell<MockShared>>) {
    let (backend, shared) = MockBackend::new();
    (PopupHost::with_mock_backend(backend), shared)
}

#[test]
fn state_machine_full_lifecycle_transitions() {
    let mut state = PopupState::Closed;
    let placement = sample_placement();
    let serial = PopupSerial::new(1, 77, 1, PopupInputKind::Pointer);

    // Opening moves Closed -> PendingConfigure with no extra side effects.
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
    assert!(matches!(state, PopupState::PendingConfigure { grab_attached: true, .. }));
    assert!(state.is_open());
    assert!(!state.is_mapped());

    // Duplicate Open while open is a no-op.
    let dup = step(
        &mut state,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: placement,
            scale_factor: 1.0,
            grab_attached: false,
            trigger_serial: None,
            return_focus_on_dismiss: false,
        },
    );
    assert!(dup.is_empty());
    assert_eq!(state.scale_factor(), Some(2.0));

    // Initial configure maps popup and emits ack + geometry + NotifyPlaced.
    let rect = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::Configured { rect, serial: 101, scale_factor: None },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::AckConfigure { serial: 101 },
            PopupEffect::CommitWindowGeometry { width: 180.0, height: 120.0 },
            PopupEffect::NotifyPlaced { rect, scale_factor: 2.0, configure_serial: 101 },
        ]
    );
    assert!(state.is_mapped());
    assert_eq!(state.rect(), Some(rect));

    // Request reposition -> Repositioning.
    let moved = PopupPlacement::above(PopupAnchorRect::new(40.0, 300.0, 120.0, 32.0), (200.0, 90.0), 4.0);
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::RepositionRequested { placement: moved, token: 7 },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PopupEffect::SendReposition { placement: moved, token: 7 }]);
    assert!(matches!(state, PopupState::Repositioning { token: 7, repositioned_acked: false, .. }));

    // Stale repositioned token is ignored.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 6 }).is_empty());
    assert!(matches!(state, PopupState::Repositioning { repositioned_acked: false, .. }));

    // Reactive configure arriving before matching token stays in Repositioning.
    let intermediate = PopupAnchorRect::new(42.0, 56.0, 180.0, 120.0);
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::Configured { rect: intermediate, serial: 102, scale_factor: None },
    )
    .into_iter()
    .collect();
    assert!(eff.contains(&PopupEffect::NotifyPlaced {
        rect: intermediate,
        scale_factor: 2.0,
        configure_serial: 102,
    }));
    assert!(matches!(state, PopupState::Repositioning { repositioned_acked: false, .. }));

    // Matching token + configure returns to Mapped with NotifyRepositioned.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 7 }).is_empty());
    let final_rect = PopupAnchorRect::new(40.0, 206.0, 200.0, 90.0);
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::Configured { rect: final_rect, serial: 103, scale_factor: Some(1.5) },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::AckConfigure { serial: 103 },
            PopupEffect::CommitWindowGeometry { width: 200.0, height: 90.0 },
            PopupEffect::NotifyRepositioned {
                token: 7,
                rect: final_rect,
                scale_factor: 1.5,
                configure_serial: 103,
            },
        ]
    );
    assert!(matches!(state, PopupState::Mapped { scale_factor, .. } if (scale_factor - 1.5).abs() < 1e-6));

    // Dismiss with zero children -> DestroyNativePopup -> NativeDestroyed -> Dismissed + RestoreFocus.
    let eff: Vec<_> = step(
        &mut state,
        PopupEvent::DismissRequested { reason: PopupDismissReason::Escape, live_children: 0 },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);
    assert!(state.is_dismissing());

    let eff: Vec<_> = step(&mut state, PopupEvent::NativeDestroyed).into_iter().collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::NotifyDismissed { reason: PopupDismissReason::Escape },
            PopupEffect::RestoreParentKeyboardFocus,
        ]
    );
    assert_eq!(state, PopupState::Dismissed { reason: PopupDismissReason::Escape });

    // Further events in Dismissed state do nothing.
    assert!(step(&mut state, PopupEvent::ScaleChanged { scale_factor: 3.0 }).is_empty());
    assert!(step(&mut state, PopupEvent::CompositorPopupDone { live_children: 0 }).is_empty());
}

#[test]
fn state_machine_waits_for_all_children_before_destroy() {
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
            reason: PopupDismissReason::ParentPopupDismissed,
        }]
    );
    // Premature NativeDestroyed is ignored while awaiting children.
    assert!(step(&mut state, PopupEvent::NativeDestroyed).is_empty());
    assert!(state.is_dismissing());

    assert!(step(&mut state, PopupEvent::ChildDismissed).is_empty());
    let eff: Vec<_> = step(&mut state, PopupEvent::ChildDismissed).into_iter().collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);
}

#[test]
fn state_machine_pre_configure_popup_done_invalidates_grab_serial() {
    let mut state = PopupState::Closed;
    let serial = PopupSerial::new(2, 999, 1, PopupInputKind::Pointer);
    let _ = step(
        &mut state,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: true,
            trigger_serial: Some(serial),
            return_focus_on_dismiss: true,
        },
    );
    let eff: Vec<_> = step(&mut state, PopupEvent::CompositorPopupDone { live_children: 0 })
        .into_iter()
        .collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::InvalidateSerial { serial },
            PopupEffect::DestroyNativePopup,
        ]
    );
    let done: Vec<_> = step(&mut state, PopupEvent::NativeDestroyed).into_iter().collect();
    assert!(done.contains(&PopupEffect::NotifyDismissed {
        reason: PopupDismissReason::GrabRejected,
    }));
}

#[test]
fn state_machine_reposition_rejected_and_scale_change() {
    let mut state = PopupState::Closed;
    let _ = step(
        &mut state,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: false,
            trigger_serial: None,
            return_focus_on_dismiss: false,
        },
    );
    // Reposition before configure is ignored.
    assert!(step(&mut state, PopupEvent::RepositionRequested {
        placement: sample_placement(),
        token: 1,
    })
    .is_empty());

    let rect = PopupAnchorRect::new(10.0, 20.0, 100.0, 50.0);
    let _ = step(&mut state, PopupEvent::Configured { rect, serial: 5, scale_factor: None });

    // No-op when scale is unchanged (or invalid sanitizing back to 1.0).
    assert!(step(&mut state, PopupEvent::ScaleChanged { scale_factor: 1.0 }).is_empty());
    assert!(step(&mut state, PopupEvent::ScaleChanged { scale_factor: f32::NAN }).is_empty());
    let scaled: Vec<_> = step(&mut state, PopupEvent::ScaleChanged { scale_factor: 2.0 })
        .into_iter()
        .collect();
    assert_eq!(scaled, vec![PopupEffect::UpdateBufferScale { scale_factor: 2.0 }]);

    let _ = step(
        &mut state,
        PopupEvent::RepositionRequested { placement: sample_placement(), token: 4 },
    );
    assert!(step(&mut state, PopupEvent::RepositionRejected).is_empty());
    assert!(matches!(state, PopupState::Mapped { configure_serial: 5, rect: r, .. } if r == rect));
}

#[test]
fn serial_tracker_handles_zero_generations_rejections_and_seat_removal() {
    let mut tracker = SerialTracker::new();
    assert_eq!(tracker.latest(), None);

    // Wayland serial 0 is valid after 32-bit wraparound.
    let s0 = tracker.record(1, 0, PopupInputKind::Pointer);
    assert_eq!(tracker.validate(s0), SerialValidation::Valid);
    assert_eq!(tracker.latest(), Some(s0));

    // Rejecting clears latest and flags explicit token stale.
    tracker.reject(s0);
    assert_eq!(tracker.validate(s0), SerialValidation::Stale);
    assert_eq!(tracker.latest(), None);

    // A freshly recorded wrapped serial clears the old rejection.
    let s0_fresh = tracker.record(1, 0, PopupInputKind::Keyboard);
    assert_eq!(tracker.validate(s0_fresh), SerialValidation::Valid);

    // Generation bump invalidates earlier tokens.
    let g1 = tracker.generation();
    tracker.invalidate_all();
    assert_ne!(tracker.generation(), g1);
    assert_eq!(tracker.validate(s0_fresh), SerialValidation::Stale);

    // Seat removal fails closed by invalidating existing tokens.
    let s_seat3 = tracker.record(3, 55, PopupInputKind::Touch);
    tracker.invalidate_seat(3);
    assert_eq!(tracker.validate(s_seat3), SerialValidation::Stale);
    assert_eq!(tracker.latest(), None);

    // Bounded rejection ring evicts oldest entries beyond cap without growing unbounded.
    for i in 0..32u32 {
        let s = tracker.record(1, 100 + i, PopupInputKind::Pointer);
        tracker.reject(s);
    }
    let newest = PopupSerial::new(1, 131, tracker.generation(), PopupInputKind::Pointer);
    assert_eq!(tracker.validate(newest), SerialValidation::Stale);
}

#[test]
fn placement_flips_and_preserves_gap_at_bottom_and_right_edges() {
    let area = PopupAnchorRect::new(0.0, 0.0, 400.0, 300.0);

    // Near bottom: below (250 + 30 + 6 + 100 = 386 > 300) flips above (250 - 6 - 100 = 144).
    let anchor = PopupAnchorRect::new(20.0, 250.0, 80.0, 30.0);
    let res = PopupPlacement::below(anchor, (120.0, 100.0), 6.0).resolve_in_bounds(area, 1.0);
    assert!(res.flipped_y());
    assert!(!res.flipped_x());
    assert!(!res.is_constrained());
    assert_eq!(res.rect(), PopupAnchorRect::new(20.0, 144.0, 120.0, 100.0));

    // Near right edge: submenu right_of (310 + 70 + 4 + 100 = 484 > 400) flips left (310 - 4 - 100 = 206).
    let row = PopupAnchorRect::new(310.0, 40.0, 70.0, 24.0);
    let sub = PopupPlacement::right_of(row, (100.0, 80.0), 4.0).resolve_in_bounds(area, 2.0);
    assert!(sub.flipped_x());
    assert!(!sub.flipped_y());
    assert_eq!(sub.rect(), PopupAnchorRect::new(206.0, 40.0, 100.0, 80.0));
    assert_eq!(sub.physical_size(), (200, 160));
    assert_eq!(sub.physical_rect(), [412, 80, 200, 160]);
}

#[test]
fn placement_reverts_flip_when_both_sides_constrained_then_slides_and_resizes() {
    // Tight 200pt tall area; anchor centered at y=85..115 leaves 85pt above and 85pt below.
    let area = PopupAnchorRect::new(0.0, 0.0, 300.0, 200.0);
    let anchor = PopupAnchorRect::new(20.0, 85.0, 80.0, 30.0);

    // 140pt popup cannot fit below or above -> flip reverts, slide brings it inside [0..200].
    let slid = PopupPlacement::below(anchor, (120.0, 140.0), 0.0)
        .constraints(PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::SLIDE_Y)
        .resolve_in_bounds(area, 1.0);
    assert!(!slid.flipped_y());
    assert!(slid.slid_y());
    assert!(!slid.resized_y());
    assert_eq!(slid.rect(), PopupAnchorRect::new(20.0, 60.0, 120.0, 140.0));

    // 260pt popup exceeds entire 200pt area -> resize clips to 200pt respecting min_size.
    let resized = PopupPlacement::below(anchor, (120.0, 260.0), 0.0)
        .min_size(60.0, 80.0)
        .constraints(PopupConstraintAdjustment::ALL)
        .resolve_in_bounds(area, 1.5);
    assert!(!resized.flipped_y());
    assert!(resized.resized_y());
    assert!(!resized.is_constrained());
    assert_eq!(resized.rect(), PopupAnchorRect::new(20.0, 0.0, 120.0, 200.0));
    assert_eq!(resized.physical_size(), (180, 300));

    // NONE constraint leaves popup outside bounds and flags is_constrained().
    let unadjusted = PopupPlacement::below(anchor, (120.0, 140.0), 0.0)
        .constraints(PopupConstraintAdjustment::NONE)
        .resolve_in_bounds(area, 1.0);
    assert!(unadjusted.is_constrained());
    assert_eq!(unadjusted.rect().y(), 115.0);
}

#[test]
fn placement_slide_respects_negative_gravity_for_oversized_popup() {
    let area = PopupAnchorRect::new(0.0, 0.0, 100.0, 100.0);
    let anchor = PopupAnchorRect::new(50.0, 50.0, 10.0, 10.0);
    // Oversized 150pt popup with TopLeft (negative) gravity pins its trailing edge to 100.
    let neg = PopupPlacement::new(anchor, (150.0, 40.0))
        .anchor(PopupAnchorEdge::TopLeft)
        .gravity(PopupGravity::BottomLeft)
        .constraints(PopupConstraintAdjustment::SLIDE_X)
        .resolve_in_bounds(area, 1.0);
    assert_eq!(neg.rect().right(), 100.0);
    assert!(neg.is_constrained());

    // Positive gravity pins its leading edge to 0.
    let pos = PopupPlacement::new(anchor, (150.0, 40.0))
        .anchor(PopupAnchorEdge::TopRight)
        .gravity(PopupGravity::BottomRight)
        .constraints(PopupConstraintAdjustment::SLIDE_X)
        .resolve_in_bounds(area, 1.0);
    assert_eq!(pos.rect().x(), 0.0);
    assert!(pos.is_constrained());
}

#[test]
fn placement_validation_and_mixed_dpi_scales() {
    let anchor = PopupAnchorRect::new(10.0, 10.0, 40.0, 20.0);
    assert!(PopupPlacement::new(anchor, (100.0, 50.0)).is_valid());
    assert!(!PopupPlacement::new(anchor, (0.0, 50.0)).is_valid());
    assert!(!PopupPlacement::new(anchor, (100.0, -1.0)).is_valid());
    assert!(!PopupPlacement::new(anchor, (f32::NAN, 50.0)).is_valid());
    assert!(!PopupPlacement::new(PopupAnchorRect::new(0.0, 0.0, -5.0, 10.0), (50.0, 50.0)).is_valid());
    assert!(!PopupPlacement::new(anchor, (50.0, 50.0)).gap_xy(-2.0, 0.0).is_valid());
    assert!(!PopupPlacement::new(anchor, (50.0, 50.0)).parent_size(0.0, 200.0).is_valid());

    assert_eq!(sanitize_scale_factor(0.0), 1.0);
    assert_eq!(sanitize_scale_factor(-1.5), 1.0);
    assert_eq!(sanitize_scale_factor(f32::NAN), 1.0);
    assert_eq!(sanitize_scale_factor(f32::INFINITY), 1.0);
    assert_eq!(sanitize_scale_factor(1.25), 1.25);

    let area = PopupAnchorRect::new(0.0, 0.0, 500.0, 400.0);
    for (scale, expected_px) in [
        (1.0_f32, (101, 51)),
        (1.25, (126, 64)),
        (1.5, (152, 77)),
        (2.0, (202, 102)),
        (3.0, (303, 153)),
    ] {
        let r = PopupPlacement::at_point(10.0, 10.0, (101.0, 51.0)).resolve_in_bounds(area, scale);
        assert_eq!(r.physical_size(), expected_px, "scale {scale}");
    }
}

#[test]
fn host_nested_cascade_destroys_topmost_first() {
    let (mut host, shared) = host_with_mock();
    let s1 = host.record_input_serial(1, 10, PopupInputKind::Pointer);

    let root = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("root popup");
    let c1 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("child 1");
    let gc = host
        .open(&PopupSpec::nested(c1.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("grandchild");
    let c2 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("child 2");

    assert_eq!(host.live_ids(), vec![root.id(), c1.id(), gc.id(), c2.id()]);
    assert_eq!(host.children_of(PopupParent::Popup(root.id())), vec![c1.id(), c2.id()]);

    host.dismiss(root.id(), PopupDismissReason::Programmatic);

    // Strict reverse-topological teardown: c2 (most recent sibling), gc (under c1), c1, then root.
    assert_eq!(shared.borrow().destroyed, vec![c2.id(), gc.id(), c1.id(), root.id()]);
    assert!(!host.has_live_popups());

    let notes = host.take_notifications();
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: gc.id(),
        reason: PopupDismissReason::ParentPopupDismissed,
    }));
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: root.id(),
        reason: PopupDismissReason::Programmatic,
    }));
    assert_eq!(
        notes.iter().filter(|n| matches!(n, PopupNotification::RestoreParentFocus)).count(),
        1
    );
    assert!(host.take_parent_focus_restore());
    assert!(!host.take_parent_focus_restore());
}

#[test]
fn host_grab_policies_and_stale_serial_fallback() {
    let (mut host, shared) = host_with_mock();

    // Missing serial -> RequireGrab falls back explicitly; PreferGrab opens ungrabbed.
    let req_missing = host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab));
    assert_eq!(req_missing, PopupOutcome::FallbackInWindow(PopupFallbackReason::MissingSerial));

    let pref = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::PreferGrab))
        .into_handle()
        .expect("prefer grab degrades to ungrabbed");
    assert!(!pref.grab_attached());

    // Grabbing child under an ungrabbed parent violates xdg_shell: RequireGrab rejects cleanly,
    // PreferGrab degrades to ungrabbed.
    let s = host.record_input_serial(1, 42, PopupInputKind::Pointer);
    let nested_req = host.open(
        &PopupSpec::nested(pref.id(), sample_placement())
            .grab(PopupGrabPolicy::RequireGrab)
            .trigger_serial(s),
    );
    assert_eq!(nested_req, PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotGrabbed));

    let nested_pref = host
        .open(
            &PopupSpec::nested(pref.id(), sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .trigger_serial(s),
        )
        .into_handle()
        .expect("prefer grab degrades under ungrabbed parent");
    assert!(!nested_pref.grab_attached());
    host.dismiss_all(PopupDismissReason::Programmatic);

    // Invalidated serial -> StaleSerial on RequireGrab.
    host.invalidate_serials();
    let stale_out = host.open(
        &PopupSpec::new(sample_placement())
            .grab(PopupGrabPolicy::RequireGrab)
            .trigger_serial(s),
    );
    assert_eq!(stale_out, PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial));

    // Compositor pre-configure popup_done rejects grab serial and blocks reuse.
    let s2 = host.record_input_serial(1, 88, PopupInputKind::Pointer);
    let grabbed = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s2),
        )
        .into_handle()
        .expect("grabbed popup");
    assert!(grabbed.grab_attached());

    shared.borrow_mut().pending_events.push_back(BackendEvent::PopupDone { id: grabbed.id() });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::SerialInvalidated { serial: s2 }));
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: grabbed.id(),
        reason: PopupDismissReason::GrabRejected,
    }));

    let retry = host.open(
        &PopupSpec::new(sample_placement())
            .grab(PopupGrabPolicy::RequireGrab)
            .trigger_serial(s2),
    );
    assert_eq!(retry, PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial));

    // Backend dropping grab when seat disappeared cleans up the surface and returns StaleSerial.
    let s3 = host.record_input_serial(9, 100, PopupInputKind::Keyboard);
    shared.borrow_mut().drop_grab_on_open = true;
    let dropped = host.open(
        &PopupSpec::new(sample_placement())
            .grab(PopupGrabPolicy::RequireGrab)
            .trigger_serial(s3),
    );
    assert_eq!(dropped, PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial));
    assert!(!host.has_live_popups());
}

#[test]
fn host_focus_guard_outside_click_escape_and_reposition() {
    let (mut host, shared) = host_with_mock();
    host.set_scale_factor(1.5);
    let root = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("root");
    let root_rect = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured {
        id: root.id(),
        serial: 11,
        rect: root_rect,
    });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Placed {
        id: root.id(),
        rect: root_rect,
        scale_factor: 1.5,
        configure_serial: 11,
    }));
    assert!(shared.borrow().ops.contains(&MockOp::AckConfigure {
        id: root.id(),
        serial: 11,
        width: 180.0,
        height: 120.0,
    }));
    host.set_scale_factor(2.0);
    assert!(shared.borrow().ops.contains(&MockOp::SetBufferScale {
        id: root.id(),
        scale: 2.0,
    }));
    host.set_scale_factor(1.5);

    // Queue wl_keyboard.enter on the popup before parent reports Focused(false): no false dismiss!
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus {
        id: root.id(),
        focused: true,
    });
    host.handle_parent_focus_changed(false);
    assert!(host.has_live_popups());
    assert!(host.owns_keyboard_focus());

    // Open a nested submenu and map it beside root.
    let sub = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("sub");
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured {
        id: sub.id(),
        serial: 12,
        rect: PopupAnchorRect::new(224.0, 56.0, 140.0, 90.0),
    });
    let _ = host.poll_events();

    // Pointer press inside parent popup dismisses ONLY the child submenu.
    host.handle_parent_pointer_press(60.0, 80.0);
    assert!(host.state(root.id()).is_some());
    assert!(host.state(sub.id()).is_none());

    // Reposition unsupported reverts state cleanly to Mapped and emits notification.
    shared.borrow_mut().reposition_error = Some(PopupFallbackReason::RepositionUnsupported);
    let err = host.reposition(root.id(), sample_placement());
    assert_eq!(err, Err(PopupFallbackReason::RepositionUnsupported));
    assert!(matches!(host.state(root.id()), Some(PopupState::Mapped { .. })));
    assert!(host
        .take_notifications()
        .contains(&PopupNotification::RepositionUnsupported { id: root.id() }));

    // Supported reposition completes on matching token + configure.
    shared.borrow_mut().reposition_error = None;
    let tok = host
        .reposition(root.id(), PopupPlacement::at_point(10.0, 10.0, (200.0, 100.0)))
        .expect("reposition");
    let moved_rect = PopupAnchorRect::new(10.0, 10.0, 200.0, 100.0);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Repositioned { id: root.id(), token: tok });
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured {
        id: root.id(),
        serial: 13,
        rect: moved_rect,
    });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Repositioned {
        id: root.id(),
        token: tok,
        rect: moved_rect,
        scale_factor: 1.5,
        configure_serial: 13,
    }));

    // Once keyboard focus leaves the popup too, parent deactivation dismisses WITHOUT restore.
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus {
        id: root.id(),
        focused: false,
    });
    let _ = host.poll_events();
    let s = host.record_input_serial(1, 5, PopupInputKind::Pointer);
    host.handle_parent_focus_changed(false);
    assert!(!host.has_live_popups());
    assert!(!host.take_parent_focus_restore());
    assert_eq!(
        host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial)
    );
}

#[test]
fn host_child_focus_bubbles_restore_and_escape_dismisses_topmost() {
    let (mut host, shared) = host_with_mock();
    // Ungrabbed root popup + nested child holding keyboard focus.
    let root = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("root");
    let child = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("child");
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus {
        id: child.id(),
        focused: true,
    });
    let _ = host.poll_events();

    // Escape dismisses child first, keeping root open.
    assert!(host.handle_escape());
    assert!(host.state(child.id()).is_none());
    assert!(host.state(root.id()).is_some());
    assert!(!host.take_parent_focus_restore());

    // Dismissing root now restores focus to the parent window because child held focus.
    assert!(host.handle_escape());
    assert!(!host.has_live_popups());
    assert!(host.take_parent_focus_restore());
    assert!(!host.handle_escape());
}

#[test]
fn host_pointer_button_refreshes_serial_and_enforces_limits_and_drop() {
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().latest_wire_serial = Some((2, 700, PopupInputKind::Pointer));
    let root = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab))
        .into_handle()
        .expect("opened using wire serial");

    // Pointer click inside root records a fresh serial usable for a nested grabbing submenu.
    shared.borrow_mut().pending_events.push_back(BackendEvent::PointerButton {
        id: root.id(),
        seat: 2,
        serial: 701,
        pressed: true,
        x: 12.0,
        y: 18.0,
    });
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::PointerButtonOnPopup { serial: 701, pressed: true, .. }
    )));
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(701));

    // Enforce MAX_POPUP_DEPTH.
    let mut parent_id = root.id();
    for _ in 1..MAX_POPUP_DEPTH {
        let next = host
            .open(&PopupSpec::nested(parent_id, sample_placement()))
            .into_handle()
            .expect("within depth limit");
        parent_id = next.id();
    }
    assert_eq!(
        host.open(&PopupSpec::nested(parent_id, sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::NestingLimitExceeded)
    );

    // Enforce MAX_POPUPS_PER_HOST.
    while host.live_ids().len() < MAX_POPUPS_PER_HOST {
        assert!(host.open(&PopupSpec::new(sample_placement())).is_native());
    }
    assert_eq!(
        host.open(&PopupSpec::new(sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::PopupLimitExceeded)
    );

    // Dropping the host tears down all popups and calls shutdown().
    drop(host);
    let s = shared.borrow();
    assert_eq!(s.destroyed.len(), MAX_POPUPS_PER_HOST);
    assert_eq!(s.ops.last(), Some(&MockOp::Shutdown));
}

#[test]
fn host_parent_closed_and_display_lost_never_restore_focus() {
    let (mut host, shared) = host_with_mock();
    let s = host.record_input_serial(1, 1, PopupInputKind::Pointer);
    let _ = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s))
        .into_handle()
        .expect("open");
    host.handle_parent_closed();
    assert!(!host.has_live_popups());
    assert!(!host.take_parent_focus_restore());

    let s2 = host.record_input_serial(1, 2, PopupInputKind::Pointer);
    let _ = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s2))
        .into_handle()
        .expect("open 2");
    shared.borrow_mut().pending_events.push_back(BackendEvent::DisplayLost);
    let _ = host.poll_events();
    assert!(!host.has_live_popups());
    assert!(!host.take_parent_focus_restore());
}

#[test]
fn default_host_returns_explicit_fallback_contract() {
    let mut host = PopupHost::new();
    assert!(!host.is_native_supported());
    let outcome = host.open(&PopupSpec::new(sample_placement()));
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    assert_eq!(outcome, PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotAvailable));
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    assert_eq!(outcome, PopupOutcome::FallbackInWindow(PopupFallbackReason::UnsupportedPlatform));
}