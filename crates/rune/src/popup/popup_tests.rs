use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::WindowHandle;

use super::host::{BackendEvent, BackendOpenRequest, PopupBackend};
use super::{
    DismissPhase, MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST,
    PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupDismissReason, PopupEffect,
    PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHost, PopupId,
    PopupInputKind, PopupNotification, PopupOutcome, PopupParent, PopupPlacement, PopupSerial,
    PopupSpec, PopupState, RepositionPhase, SerialTracker, SerialValidation, sanitize_scale_factor,
    step,
};

#[derive(Clone, Debug, PartialEq)]
enum MockOp {
    Open { id: PopupId, parent_popup: Option<PopupId>, scale: f32, grab: Option<(u32, u32)> },
    AckConfigure { id: PopupId, serial: u32, width: f32, height: f32 },
    Reposition { id: PopupId, token: u32, size: (f32, f32), scale: f32 },
    SetBufferScale { id: PopupId, scale: f32 },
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
    peek_wire_serial: Option<(u32, u32, PopupInputKind)>,
    force_open_error: Option<PopupFallbackReason>,
    drop_grab_on_open: bool,
    reposition_error: Option<PopupFallbackReason>,
    waker_set_count: usize,
    has_waker: bool,
}

struct MockBackend {
    shared: Rc<RefCell<MockShared>>,
}

impl MockBackend {
    fn new() -> (Box<dyn PopupBackend>, Rc<RefCell<MockShared>>) {
        let shared = Rc::new(RefCell::new(MockShared { supported: true, ..Default::default() }));
        (Box::new(Self { shared: shared.clone() }), shared)
    }
}

impl PopupBackend for MockBackend {
    fn is_supported(&self, _: Option<&WindowHandle>) -> bool { self.shared.borrow().supported }
    fn attach_parent(&mut self, _: &WindowHandle) {}
    fn set_waker(&mut self, _: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        let mut s = self.shared.borrow_mut();
        s.waker_set_count += 1;
        s.has_waker = waker.is_some();
    }
    fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        self.shared.borrow().peek_wire_serial
    }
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
        });
        if let Some(err) = s.force_open_error {
            return Err(err);
        }
        Ok(req.grab.is_some() && !s.drop_grab_on_open)
    }
    fn ack_configure(&mut self, id: PopupId, serial: u32, width: f32, height: f32) {
        self.shared.borrow_mut().ops.push(MockOp::AckConfigure { id, serial, width, height });
    }
    fn reposition(
        &mut self,
        _: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Reposition { id, token, size: placement.size(), scale: scale_factor });
        if let Some(err) = s.reposition_error {
            return Err(err);
        }
        Ok(())
    }
    fn set_buffer_scale(&mut self, id: PopupId, scale_factor: f32) {
        self.shared.borrow_mut().ops.push(MockOp::SetBufferScale { id, scale: scale_factor });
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

fn map_popup(host: &mut PopupHost, shared: &Rc<RefCell<MockShared>>, id: PopupId, rect: PopupAnchorRect, serial: u32) {
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured { id, serial, rect });
    let _ = host.poll_events();
}

#[test]
fn state_machine_full_lifecycle_uses_explicit_subphase_enums() {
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
    let eff: Vec<_> = step(&mut state, PopupEvent::Configured { rect, serial: 101, scale_factor: None })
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

    let moved = PopupPlacement::above(PopupAnchorRect::new(40.0, 300.0, 120.0, 32.0), (200.0, 90.0), 4.0);
    let eff: Vec<_> = step(&mut state, PopupEvent::RepositionRequested { placement: moved, token: 7 })
        .into_iter()
        .collect();
    assert_eq!(eff, vec![PopupEffect::SendReposition { placement: moved, token: 7 }]);
    assert!(matches!(state, PopupState::Repositioning { token: 7, phase: RepositionPhase::AwaitingToken, .. }));

    // Stale token ignored; reactive configure stays in AwaitingToken.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 6 }).is_empty());
    assert!(matches!(state, PopupState::Repositioning { phase: RepositionPhase::AwaitingToken, .. }));
    let _ = step(&mut state, PopupEvent::Configured { rect: PopupAnchorRect::new(42.0, 56.0, 180.0, 120.0), serial: 102, scale_factor: None });
    assert!(matches!(state, PopupState::Repositioning { phase: RepositionPhase::AwaitingToken, .. }));

    // Matching token moves to TokenAcked; next configure completes Repositioned.
    assert!(step(&mut state, PopupEvent::Repositioned { token: 7 }).is_empty());
    assert!(matches!(state, PopupState::Repositioning { phase: RepositionPhase::TokenAcked, .. }));
    let final_rect = PopupAnchorRect::new(40.0, 206.0, 200.0, 90.0);
    let eff: Vec<_> = step(&mut state, PopupEvent::Configured { rect: final_rect, serial: 103, scale_factor: Some(1.5) })
        .into_iter()
        .collect();
    assert!(eff.contains(&PopupEffect::NotifyRepositioned {
        token: 7,
        rect: final_rect,
        scale_factor: 1.5,
        configure_serial: 103,
    }));

    let eff: Vec<_> = step(&mut state, PopupEvent::DismissRequested { reason: PopupDismissReason::Escape, live_children: 0 })
        .into_iter()
        .collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);
    assert!(matches!(state, PopupState::Dismissing { phase: DismissPhase::DestroyingNative, .. }));

    let eff: Vec<_> = step(&mut state, PopupEvent::NativeDestroyed).into_iter().collect();
    assert_eq!(
        eff,
        vec![
            PopupEffect::NotifyDismissed { reason: PopupDismissReason::Escape },
            PopupEffect::RestoreParentKeyboardFocus,
        ]
    );
    assert_eq!(state, PopupState::Dismissed { reason: PopupDismissReason::Escape });
}

#[test]
fn state_machine_dismiss_phase_waits_for_all_children() {
    let mut state = PopupState::Closed;
    let _ = step(&mut state, PopupEvent::Open {
        parent: PopupParent::RootWindow,
        requested: sample_placement(),
        scale_factor: 1.0,
        grab_attached: true,
        trigger_serial: None,
        return_focus_on_dismiss: true,
    });
    let eff: Vec<_> = step(&mut state, PopupEvent::DismissRequested { reason: PopupDismissReason::Programmatic, live_children: 2 })
        .into_iter()
        .collect();
    assert_eq!(eff, vec![PopupEffect::CascadeDismissChildren { reason: PopupDismissReason::ParentPopupDismissed }]);
    assert!(matches!(state, PopupState::Dismissing { phase: DismissPhase::AwaitingChildren { remaining: 2 }, .. }));
    assert!(step(&mut state, PopupEvent::NativeDestroyed).is_empty());

    assert!(step(&mut state, PopupEvent::ChildDismissed).is_empty());
    assert!(matches!(state, PopupState::Dismissing { phase: DismissPhase::AwaitingChildren { remaining: 1 }, .. }));

    let eff: Vec<_> = step(&mut state, PopupEvent::ChildDismissed).into_iter().collect();
    assert_eq!(eff, vec![PopupEffect::DestroyNativePopup]);
    assert!(matches!(state, PopupState::Dismissing { phase: DismissPhase::DestroyingNative, .. }));
}

#[test]
fn state_machine_pre_configure_popup_done_and_reposition_rejected() {
    let mut state = PopupState::Closed;
    let serial = PopupSerial::new(2, 999, 1, PopupInputKind::Pointer);
    let _ = step(&mut state, PopupEvent::Open {
        parent: PopupParent::RootWindow,
        requested: sample_placement(),
        scale_factor: 1.0,
        grab_attached: true,
        trigger_serial: Some(serial),
        return_focus_on_dismiss: true,
    });
    let eff: Vec<_> = step(&mut state, PopupEvent::CompositorPopupDone { live_children: 0 }).into_iter().collect();
    assert_eq!(eff, vec![PopupEffect::InvalidateSerial { serial }, PopupEffect::DestroyNativePopup]);
    let done: Vec<_> = step(&mut state, PopupEvent::NativeDestroyed).into_iter().collect();
    assert!(done.contains(&PopupEffect::NotifyDismissed { reason: PopupDismissReason::GrabRejected }));

    let mut s2 = PopupState::Closed;
    let _ = step(&mut s2, PopupEvent::Open {
        parent: PopupParent::RootWindow,
        requested: sample_placement(),
        scale_factor: 1.0,
        grab_attached: false,
        trigger_serial: None,
        return_focus_on_dismiss: false,
    });
    let rect = PopupAnchorRect::new(10.0, 20.0, 100.0, 50.0);
    let _ = step(&mut s2, PopupEvent::Configured { rect, serial: 5, scale_factor: None });
    assert!(step(&mut s2, PopupEvent::ScaleChanged { scale_factor: f32::NAN }).is_empty());
    let scaled: Vec<_> = step(&mut s2, PopupEvent::ScaleChanged { scale_factor: 2.0 }).into_iter().collect();
    assert_eq!(scaled, vec![PopupEffect::UpdateBufferScale { scale_factor: 2.0 }]);
    let _ = step(&mut s2, PopupEvent::RepositionRequested { placement: sample_placement(), token: 4 });
    assert!(step(&mut s2, PopupEvent::RepositionRejected).is_empty());
    assert!(matches!(s2, PopupState::Mapped { configure_serial: 5, rect: r, .. } if r == rect));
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

    // Flip reverts when both sides constrained -> slide -> resize.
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

    // Negative vs positive gravity on oversized slide.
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
    for (scale, expected) in [(1.0_f32, (101, 51)), (1.25, (126, 64)), (1.5, (152, 77)), (2.0, (202, 102))] {
        assert_eq!(PopupPlacement::at_point(10.0, 10.0, (101.0, 51.0)).resolve_in_bounds(area, scale).physical_size(), expected);
    }
}

#[test]
fn host_enforces_mapped_parent_and_topmost_grab_stack() {
    let (mut host, shared) = host_with_mock();
    let s1 = host.record_input_serial(1, 10, PopupInputKind::Pointer);
    let r = PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0);

    let root = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("root popup");

    // Unmapped (PendingConfigure) parent popup cannot parent a nested child yet.
    assert_eq!(
        host.open(&PopupSpec::nested(root.id(), sample_placement())),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentPopupNotMapped)
    );
    map_popup(&mut host, &shared, root.id(), r, 1);

    // Second grabbing root while `root` is topmost violates topmost grab stack.
    assert_eq!(
        host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::GrabNotTopmost)
    );

    // Valid grabbing chain: root -> c1 -> gc.
    let c1 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("child 1");
    map_popup(&mut host, &shared, c1.id(), r, 2);
    let gc = host
        .open(&PopupSpec::nested(c1.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
        .into_handle()
        .expect("grandchild");
    map_popup(&mut host, &shared, gc.id(), r, 3);

    // Sibling grabbing submenu under `root` while `gc` is topmost is rejected (`GrabNotTopmost`),
    // while `PreferGrab` degrades cleanly to an ungrabbed popup.
    assert_eq!(
        host.open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::GrabNotTopmost)
    );
    let ungrabbed_sib = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::PreferGrab).trigger_serial(s1))
        .into_handle()
        .expect("prefer grab degrades when not topmost");
    assert!(!ungrabbed_sib.grab_attached());
    host.dismiss(ungrabbed_sib.id(), PopupDismissReason::Programmatic);

    // Dismissing `c1` cascades `[gc, c1]`, restoring `root` to top of the grab stack so `c2` can grab.
    host.dismiss(c1.id(), PopupDismissReason::Programmatic);
    let c2 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s1))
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
    let root = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("root");
    map_popup(&mut host, &shared, root.id(), r, 1);
    let c1 = host.open(&PopupSpec::nested(root.id(), sample_placement())).into_handle().expect("c1");
    map_popup(&mut host, &shared, c1.id(), r, 2);
    let gc = host.open(&PopupSpec::nested(c1.id(), sample_placement())).into_handle().expect("gc");
    map_popup(&mut host, &shared, gc.id(), r, 3);
    let c2 = host.open(&PopupSpec::nested(root.id(), sample_placement())).into_handle().expect("c2");

    assert_eq!(host.children_of(PopupParent::Popup(root.id())), vec![c1.id(), c2.id()]);
    host.dismiss(root.id(), PopupDismissReason::Programmatic);
    assert_eq!(shared.borrow().destroyed, vec![c2.id(), gc.id(), c1.id(), root.id()]);
    assert!(!host.has_live_popups());
}

#[test]
fn host_grab_policies_stale_serial_and_no_resurrection_on_close() {
    let (mut host, shared) = host_with_mock();

    assert_eq!(
        host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::MissingSerial)
    );

    let pref = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::PreferGrab))
        .into_handle()
        .expect("prefer grab degrades");
    assert!(!pref.grab_attached());
    map_popup(&mut host, &shared, pref.id(), PopupAnchorRect::new(0.0, 0.0, 100.0, 60.0), 1);

    let s = host.record_input_serial(1, 42, PopupInputKind::Pointer);
    assert_eq!(
        host.open(&PopupSpec::nested(pref.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotGrabbed)
    );
    host.dismiss_all(PopupDismissReason::Programmatic);

    // Pre-close wire serial MUST NOT resurrect after handle_parent_closed()!
    shared.borrow_mut().latest_wire_serial = Some((1, 500, PopupInputKind::Pointer));
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(500));
    host.handle_parent_closed();
    assert_eq!(host.latest_serial(), None, "pre-close wire serial must not resurrect");

    // A genuinely new wire serial is accepted.
    shared.borrow_mut().latest_wire_serial = Some((1, 501, PopupInputKind::Pointer));
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(501));

    // Pre-configure popup_done rejects grab serial and blocks reuse.
    let s2 = host.record_input_serial(1, 88, PopupInputKind::Pointer);
    let grabbed = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s2))
        .into_handle()
        .expect("grabbed");
    shared.borrow_mut().pending_events.push_back(BackendEvent::PopupDone { id: grabbed.id() });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::SerialInvalidated { serial: s2 }));
    assert_eq!(
        host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab).trigger_serial(s2)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial)
    );

    // Button release on popup MUST NOT record a grab serial; press DOES.
    let r = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("open");
    host.invalidate_serials();
    shared.borrow_mut().pending_events.push_back(BackendEvent::PointerButton {
        id: r.id(),
        seat: 2,
        serial: 600,
        pressed: false,
        x: 5.0,
        y: 5.0,
    });
    let _ = host.poll_events();
    assert_eq!(host.latest_serial(), None, "button release must not become a grab serial");

    shared.borrow_mut().pending_events.push_back(BackendEvent::PointerButton {
        id: r.id(),
        seat: 2,
        serial: 601,
        pressed: true,
        x: 5.0,
        y: 5.0,
    });
    let _ = host.poll_events();
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(601));
}

#[test]
fn host_nested_parent_relative_hit_test_focus_guard_and_child_deactivate() {
    let (mut host, shared) = host_with_mock();
    host.set_scale_factor(1.5);
    host.set_waker(|| {});
    assert!(shared.borrow().has_waker && shared.borrow().waker_set_count == 1);
    host.clear_waker();
    assert!(!shared.borrow().has_waker && shared.borrow().waker_set_count == 2);

    // Root configured at (40, 56) size 180x120; opts OUT of deactivation dismissal.
    let root = host
        .open(&PopupSpec::new(sample_placement()).dismiss_on_parent_deactivate(false))
        .into_handle()
        .expect("root");
    let root_rect = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    map_popup(&mut host, &shared, root.id(), root_rect, 11);
    assert!(shared.borrow().ops.contains(&MockOp::AckConfigure { id: root.id(), serial: 11, width: 180.0, height: 120.0 }));

    // Nested child configured at parent-relative (184, 10) -> root-relative (224, 66) size 140x90.
    let sub = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).dismiss_on_parent_deactivate(true))
        .into_handle()
        .expect("sub");
    map_popup(&mut host, &shared, sub.id(), PopupAnchorRect::new(184.0, 10.0, 140.0, 90.0), 12);
    assert_eq!(host.root_relative_rect(sub.id()), Some(PopupAnchorRect::new(224.0, 66.0, 140.0, 90.0)));

    // Click inside nested submenu at root-relative (250, 90) keeps BOTH root and submenu open!
    host.handle_parent_pointer_press(250.0, 90.0);
    assert!(host.state(root.id()).is_some() && host.state(sub.id()).is_some());

    // Click inside root at (60, 80) dismisses ONLY the nested submenu.
    host.handle_parent_pointer_press(60.0, 80.0);
    assert!(host.state(root.id()).is_some() && host.state(sub.id()).is_none());

    // Re-open child with dismiss_on_parent_deactivate = true under root with false.
    let sub2 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).dismiss_on_parent_deactivate(true))
        .into_handle()
        .expect("sub2");
    // Queued wl_keyboard.enter prevents false deactivation.
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus { id: sub2.id(), focused: true });
    host.handle_parent_focus_changed(false);
    assert!(host.state(sub2.id()).is_some());

    // Once keyboard focus leaves, deactivation dismisses child even though root stays open!
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus { id: sub2.id(), focused: false });
    let _ = host.poll_events();
    host.handle_parent_focus_changed(false);
    assert!(host.state(sub2.id()).is_none());
    assert!(host.state(root.id()).is_some());

    // Scale update + reposition flow.
    host.set_scale_factor(2.0);
    assert!(shared.borrow().ops.contains(&MockOp::SetBufferScale { id: root.id(), scale: 2.0 }));
    shared.borrow_mut().reposition_error = Some(PopupFallbackReason::RepositionUnsupported);
    assert_eq!(host.reposition(root.id(), sample_placement()), Err(PopupFallbackReason::RepositionUnsupported));
    shared.borrow_mut().reposition_error = None;
    let tok = host.reposition(root.id(), PopupPlacement::at_point(10.0, 10.0, (200.0, 100.0))).expect("reposition");
    shared.borrow_mut().pending_events.push_back(BackendEvent::Repositioned { id: root.id(), token: tok });
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured { id: root.id(), serial: 13, rect: PopupAnchorRect::new(10.0, 10.0, 200.0, 100.0) });
    assert!(host.poll_events().iter().any(|n| matches!(n, PopupNotification::Repositioned { token, .. } if *token == tok)));
}

#[test]
fn host_notifications_bounded_and_preserve_critical_events() {
    let (mut host, shared) = host_with_mock();
    let root = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("root");
    map_popup(&mut host, &shared, root.id(), PopupAnchorRect::new(0.0, 0.0, 100.0, 60.0), 1);

    // Flood beyond MAX_NOTIFICATIONS_PER_HOST with pointer buttons + one Dismissed at the start.
    let child = host.open(&PopupSpec::nested(root.id(), sample_placement())).into_handle().expect("child");
    host.dismiss(child.id(), PopupDismissReason::Escape);
    for i in 0..(MAX_NOTIFICATIONS_PER_HOST + 40) {
        shared.borrow_mut().pending_events.push_back(BackendEvent::PointerButton {
            id: root.id(),
            seat: 1,
            serial: i as u32,
            pressed: false,
            x: 1.0,
            y: 1.0,
        });
    }
    let notes = host.poll_events();
    assert_eq!(notes.len(), MAX_NOTIFICATIONS_PER_HOST);
    assert!(notes.contains(&PopupNotification::Dismissed { id: child.id(), reason: PopupDismissReason::Escape }));
}

#[test]
fn host_child_focus_bubbles_limits_and_drop() {
    let (mut host, shared) = host_with_mock();
    let r = PopupAnchorRect::new(0.0, 0.0, 80.0, 40.0);
    let root = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("root");
    map_popup(&mut host, &shared, root.id(), r, 1);
    let child = host.open(&PopupSpec::nested(root.id(), sample_placement())).into_handle().expect("child");
    shared.borrow_mut().pending_events.push_back(BackendEvent::KeyboardFocus { id: child.id(), focused: true });
    let _ = host.poll_events();
    assert!(host.handle_escape());
    assert!(!host.take_parent_focus_restore());
    assert!(host.handle_escape());
    assert!(host.take_parent_focus_restore());

    // Depth & max-popup ceilings.
    let base = host.open(&PopupSpec::new(sample_placement())).into_handle().expect("base");
    map_popup(&mut host, &shared, base.id(), r, 2);
    let mut parent = base.id();
    for i in 1..MAX_POPUP_DEPTH {
        let next = host.open(&PopupSpec::nested(parent, sample_placement())).into_handle().expect("depth");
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