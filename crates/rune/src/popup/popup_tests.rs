use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::WindowHandle;
use crate::runtime::RuntimeCore;

use super::host::{BackendEvent, BackendOpenRequest, PopupBackend, PresentOutcome};
use super::{
    CommitOrigin, DismissPhase, MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST,
    PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupDismissReason, PopupEffect,
    PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHost, PopupId,
    PopupInputKind, PopupNotification, PopupOutcome, PopupParent, PopupPlacement, PopupSerial,
    PopupSpec, PopupState, RepositionPhase, SerialTracker, SerialValidation, sanitize_scale_factor,
    step,
};

#[derive(Clone, Debug, PartialEq)]
enum MockOp {
    Open {
        id: PopupId,
        parent_popup: Option<PopupId>,
        scale: f32,
        grab: Option<(u32, u32)>,
    },
    CommitConfigured {
        id: PopupId,
        serial: u32,
        width: f32,
        height: f32,
        scale: f32,
        instances: usize,
    },
    PresentFrame {
        id: PopupId,
        width: f32,
        height: f32,
        scale: f32,
        instances: usize,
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
    ReleaseSerialGuard,
    SurfaceDropped(PopupId),
    Destroy(PopupId),
    Shutdown,
}

#[derive(Default)]
struct MockShared {
    supported: bool,
    needs_runtime: bool,
    ops: Vec<MockOp>,
    destroyed: Vec<PopupId>,
    pending_events: VecDeque<BackendEvent>,
    latest_wire_serial: Option<(u32, u32, PopupInputKind)>,
    peek_wire_serial: Option<(u32, u32, PopupInputKind)>,
    force_open_error: Option<PopupFallbackReason>,
    force_commit_error: Option<PopupFallbackReason>,
    force_present_error: Option<PopupFallbackReason>,
    force_scale_error: Option<PopupFallbackReason>,
    defer_commit: bool,
    defer_present: bool,
    defer_for_frame_cb: bool,
    last_families: Option<(String, String)>,
    last_system_dark: Option<bool>,
    last_srgb_blend: Option<bool>,
    last_env_scale: Option<f32>,
    last_instances: usize,
    last_first_rect: Option<[f32; 4]>,
    drop_grab_on_open: bool,
    reposition_error: Option<PopupFallbackReason>,
    waker_set_count: usize,
    has_waker: bool,
    serial_guard_held: bool,
    serial_guard_releases: usize,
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
        (
            Box::new(Self {
                shared: shared.clone(),
            }),
            shared,
        )
    }
}

impl PopupBackend for MockBackend {
    fn is_supported(&self, _: Option<&WindowHandle>, _: f32) -> bool {
        self.shared.borrow().supported
    }
    fn needs_runtime(&self) -> bool {
        self.shared.borrow().needs_runtime
    }
    fn attach_parent(&mut self, _: &WindowHandle) {
        self.shared.borrow_mut().serial_guard_held = false;
    }
    fn release_serial_guard(&mut self) {
        let mut s = self.shared.borrow_mut();
        s.serial_guard_held = false;
        s.serial_guard_releases += 1;
        s.ops.push(MockOp::ReleaseSerialGuard);
    }
    fn set_waker(&mut self, _: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        let mut s = self.shared.borrow_mut();
        s.waker_set_count += 1;
        s.has_waker = waker.is_some();
    }
    fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        self.shared.borrow().peek_wire_serial
    }
    fn latest_input_serial(
        &mut self,
        _: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        let mut s = self.shared.borrow_mut();
        if s.latest_wire_serial.is_some() {
            s.serial_guard_held = true;
        }
        s.latest_wire_serial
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
        if req.grab.is_some() {
            s.serial_guard_held = true;
        }
        Ok(req.grab.is_some() && !s.drop_grab_on_open)
    }
    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        let instances = if let Some(r) = rt {
            let (sans, mono) = r.text.families();
            s.last_families = Some((sans.to_owned(), mono.to_owned()));
            s.last_system_dark = Some(r.env.system_dark);
            s.last_srgb_blend = Some(r.srgb_blend());
            s.last_env_scale = Some(r.env.scale);
            s.last_instances = r.instances.len();
            s.last_first_rect = r.instances.first().map(|i| i.rect);
            r.instances.len()
        } else {
            0
        };
        s.ops.push(MockOp::CommitConfigured {
            id,
            serial,
            width: rect.width(),
            height: rect.height(),
            scale: scale_factor,
            instances,
        });
        if let Some(err) = s.force_commit_error {
            return Err(err);
        }
        if s.defer_commit {
            return Ok(if s.defer_for_frame_cb {
                PresentOutcome::DeferredForFrameCallback
            } else {
                PresentOutcome::Deferred
            });
        }
        Ok(PresentOutcome::Presented)
    }
    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        let instances = if let Some(r) = rt {
            let (sans, mono) = r.text.families();
            s.last_families = Some((sans.to_owned(), mono.to_owned()));
            s.last_system_dark = Some(r.env.system_dark);
            s.last_srgb_blend = Some(r.srgb_blend());
            s.last_env_scale = Some(r.env.scale);
            s.last_instances = r.instances.len();
            s.last_first_rect = r.instances.first().map(|i| i.rect);
            r.instances.len()
        } else {
            0
        };
        s.ops.push(MockOp::PresentFrame {
            id,
            width: rect.width(),
            height: rect.height(),
            scale: scale_factor,
            instances,
        });
        if let Some(err) = s.force_present_error {
            return Err(err);
        }
        if s.defer_present {
            return Ok(if s.defer_for_frame_cb {
                PresentOutcome::DeferredForFrameCallback
            } else {
                PresentOutcome::Deferred
            });
        }
        Ok(PresentOutcome::Presented)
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
    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::SetBufferScale {
            id,
            scale: scale_factor,
        });
        if let Some(err) = s.force_scale_error {
            return Err(err);
        }
        Ok(())
    }
    fn destroy(&mut self, id: PopupId) {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::SurfaceDropped(id));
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
    PopupPlacement::below(
        PopupAnchorRect::new(40.0, 20.0, 120.0, 32.0),
        (180.0, 120.0),
        4.0,
    )
}

fn host_with_mock() -> (PopupHost, Rc<RefCell<MockShared>>) {
    let (backend, shared) = MockBackend::new();
    (PopupHost::with_mock_backend(backend), shared)
}

fn map_popup(
    host: &mut PopupHost,
    shared: &Rc<RefCell<MockShared>>,
    id: PopupId,
    rect: PopupAnchorRect,
    serial: u32,
) {
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured { id, serial, rect });
    let _ = host.poll_events();
}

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
        target_os = "macos",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    assert_eq!(
        outcome,
        PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotAvailable)
    );
    #[cfg(not(any(
        target_os = "macos",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    assert_eq!(
        outcome,
        PopupOutcome::FallbackInWindow(PopupFallbackReason::UnsupportedPlatform)
    );
}

#[path = "host_input_tests.rs"]
mod host_input_tests;

#[path = "host_surface_tests.rs"]
mod host_surface_tests;
