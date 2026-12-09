//! Phase 1b `PopupHost` retained `El`, buffer-commit failure, fractional-scale fallback, and
//! immediate `serial_guard` release unit tests.

use std::cell::Cell;

use crate::{Color, el};

use super::*;

#[test]
fn host_parent_closed_releases_serial_guard_immediately_and_blocks_resurrection() {
    let (mut host, shared) = host_with_mock();

    assert_eq!(
        host.open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab)),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::MissingSerial)
    );

    // Capturing a wire serial acquires the guard; handle_parent_closed() MUST release it
    // immediately (without waiting for rebind or Drop) AND keep pre-close serial rejected.
    shared.borrow_mut().latest_wire_serial = Some((1, 500, PopupInputKind::Pointer));
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(500));
    assert!(shared.borrow().serial_guard_held);
    let popup = host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab))
        .into_handle()
        .expect("grabbed popup");
    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        1,
    );

    host.handle_parent_closed();
    assert!(
        !shared.borrow().serial_guard_held,
        "serial_guard must drop immediately on parent close"
    );
    assert_eq!(shared.borrow().serial_guard_releases, 1);
    assert!(!host.has_live_popups());
    // Surface dropped before native destroy, and serial guard released in handle_parent_closed.
    let ops = shared.borrow().ops.clone();
    let sd = ops
        .iter()
        .position(|o| *o == MockOp::SurfaceDropped(popup.id()))
        .expect("surf drop");
    let ds = ops
        .iter()
        .position(|o| *o == MockOp::Destroy(popup.id()))
        .expect("destroy");
    let rg = ops
        .iter()
        .position(|o| *o == MockOp::ReleaseSerialGuard)
        .expect("release guard");
    assert!(sd < ds && ds < rg);

    assert_eq!(
        host.latest_serial(),
        None,
        "pre-close wire serial must not resurrect"
    );
    shared.borrow_mut().latest_wire_serial = Some((1, 501, PopupInputKind::Pointer));
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(501));

    // Pre-configure popup_done rejects grab serial; button release never records a grab serial.
    let s2 = host.record_input_serial(1, 88, PopupInputKind::Pointer);
    let grabbed = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s2),
        )
        .into_handle()
        .expect("grabbed");
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PopupDone { id: grabbed.id() });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::SerialInvalidated { serial: s2 }));
    assert_eq!(
        host.open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s2)
        ),
        PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial)
    );

    let r = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("open");
    host.invalidate_serials();
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerButton {
            id: r.id(),
            seat: 2,
            serial: 600,
            pressed: false,
            x: 5.0,
            y: 5.0,
        });
    let _ = host.poll_events();
    assert_eq!(host.latest_serial(), None);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerButton {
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
fn host_retained_el_renders_on_configure_only_repaints_when_dirty_and_falls_back_on_commit_error() {
    let (mut host, shared) = host_with_mock();
    let builds = Rc::new(Cell::new(0u32));
    let builds_cb = Rc::clone(&builds);

    let h = host
        .open_with(&PopupSpec::new(sample_placement()), move |rect, _scale| {
            builds_cb.set(builds_cb.get() + 1);
            el().size(rect.width(), rect.height()).fill(Color::WHITE)
        })
        .into_handle()
        .expect("open_with");
    assert_eq!(builds.get(), 0, "builder stays lazy until first configure");

    let rect = PopupAnchorRect::new(12.0, 24.0, 180.0, 120.0);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: h.id(),
            serial: 7,
            rect,
        });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Placed {
        id: h.id(),
        rect,
        scale_factor: 1.0,
        configure_serial: 7,
    }));
    assert_eq!(builds.get(), 1);
    assert!(shared.borrow().ops.iter().any(|op| matches!(
        op,
        MockOp::CommitConfigured { id, serial: 7, instances, .. } if *id == h.id() && *instances > 0
    )));

    // Clean idle poll_events performs ZERO GPU repaints (Rule 16).
    let op_count = shared.borrow().ops.len();
    assert!(host.poll_events().is_empty());
    assert_eq!(shared.borrow().ops.len(), op_count);
    assert_eq!(builds.get(), 1);

    // Explicit request_redraw repaints on next poll_events.
    assert!(host.request_redraw(h.id()));
    let _ = host.poll_events();
    assert_eq!(builds.get(), 2);
    assert!(shared.borrow().ops.iter().any(|op| matches!(
        op,
        MockOp::PresentFrame { id, instances, .. } if *id == h.id() && *instances > 0
    )));

    // Static one-shot El keeps its painted instances across a resize relayout.
    let h_static = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("static");
    assert!(host.set_content(h_static.id(), el().w_full().h_full().fill(Color::WHITE)));
    map_popup(&mut host, &shared, h_static.id(), rect, 8);
    let bigger = PopupAnchorRect::new(12.0, 24.0, 240.0, 150.0);
    map_popup(&mut host, &shared, h_static.id(), bigger, 9);
    let last_static_instances = shared.borrow().ops.iter().rev().find_map(|op| match *op {
        MockOp::CommitConfigured {
            id,
            serial: 9,
            instances,
            ..
        } if id == h_static.id() => Some(instances),
        _ => None,
    });
    assert!(
        last_static_instances.unwrap_or(0) > 0,
        "static El must survive resize relayout"
    );
    host.dismiss_all(PopupDismissReason::Programmatic);

    // Failed initial buffer commit NEVER transitions to Mapped, emits FallbackRequired + Dismissed.
    shared.borrow_mut().force_commit_error = Some(PopupFallbackReason::SurfaceCreationFailed);
    let s = host.record_input_serial(1, 90, PopupInputKind::Pointer);
    let failing = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s),
        )
        .into_handle()
        .expect("opened pending configure");
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: failing.id(),
            serial: 10,
            rect,
        });
    let notes = host.poll_events();
    assert!(
        !notes
            .iter()
            .any(|n| matches!(n, PopupNotification::Placed { .. }))
    );
    assert!(notes.contains(&PopupNotification::FallbackRequired {
        id: failing.id(),
        reason: PopupFallbackReason::SurfaceCreationFailed,
    }));
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: failing.id(),
        reason: PopupDismissReason::SurfaceFailed,
    }));
    assert!(host.state(failing.id()).is_none());
    shared.borrow_mut().force_commit_error = None;

    // Dynamic fractional scale without wp_viewporter cascades children & falls back cleanly.
    let parent = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("parent");
    map_popup(&mut host, &shared, parent.id(), rect, 11);
    let child = host
        .open(&PopupSpec::nested(parent.id(), sample_placement()))
        .into_handle()
        .expect("child");
    map_popup(&mut host, &shared, child.id(), rect, 12);
    shared.borrow_mut().destroyed.clear();
    shared.borrow_mut().force_scale_error = Some(PopupFallbackReason::UnsupportedFractionalScale);
    host.set_scale_factor(1.5);
    assert_eq!(shared.borrow().destroyed, vec![child.id(), parent.id()]);
    let notes = host.take_notifications();
    assert!(notes.contains(&PopupNotification::FallbackRequired {
        id: parent.id(),
        reason: PopupFallbackReason::UnsupportedFractionalScale,
    }));
    assert!(!host.has_live_popups());
}

#[test]
fn host_nested_parent_relative_hit_test_focus_guard_and_reposition() {
    let (mut host, shared) = host_with_mock();
    host.set_scale_factor(1.5);
    host.set_waker(|| {});
    assert!(shared.borrow().has_waker && shared.borrow().waker_set_count == 1);
    host.clear_waker();
    assert!(!shared.borrow().has_waker && shared.borrow().waker_set_count == 2);

    let root = host
        .open(&PopupSpec::new(sample_placement()).dismiss_on_parent_deactivate(false))
        .into_handle()
        .expect("root");
    let root_rect = PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0);
    map_popup(&mut host, &shared, root.id(), root_rect, 11);
    assert!(shared.borrow().ops.contains(&MockOp::CommitConfigured {
        id: root.id(),
        serial: 11,
        width: 180.0,
        height: 120.0,
        scale: 1.5,
        instances: 0,
    }));

    let sub = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).dismiss_on_parent_deactivate(true))
        .into_handle()
        .expect("sub");
    map_popup(
        &mut host,
        &shared,
        sub.id(),
        PopupAnchorRect::new(184.0, 10.0, 140.0, 90.0),
        12,
    );
    assert_eq!(
        host.root_relative_rect(sub.id()),
        Some(PopupAnchorRect::new(224.0, 66.0, 140.0, 90.0))
    );

    host.handle_parent_pointer_press(250.0, 90.0);
    assert!(host.state(root.id()).is_some() && host.state(sub.id()).is_some());
    host.handle_parent_pointer_press(60.0, 80.0);
    assert!(host.state(root.id()).is_some() && host.state(sub.id()).is_none());

    let sub2 = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).dismiss_on_parent_deactivate(true))
        .into_handle()
        .expect("sub2");
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: sub2.id(),
            focused: true,
        });
    host.handle_parent_focus_changed(false);
    assert!(host.state(sub2.id()).is_some());
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: sub2.id(),
            focused: false,
        });
    let _ = host.poll_events();
    host.handle_parent_focus_changed(false);
    assert!(host.state(sub2.id()).is_none() && host.state(root.id()).is_some());

    host.set_scale_factor(2.0);
    assert!(shared.borrow().ops.contains(&MockOp::SetBufferScale {
        id: root.id(),
        scale: 2.0
    }));
    shared.borrow_mut().reposition_error = Some(PopupFallbackReason::RepositionUnsupported);
    assert_eq!(
        host.reposition(root.id(), sample_placement()),
        Err(PopupFallbackReason::RepositionUnsupported)
    );
    shared.borrow_mut().reposition_error = None;
    let tok = host
        .reposition(
            root.id(),
            PopupPlacement::at_point(10.0, 10.0, (200.0, 100.0)),
        )
        .expect("reposition");
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Repositioned {
            id: root.id(),
            token: tok,
        });
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: root.id(),
            serial: 13,
            rect: PopupAnchorRect::new(10.0, 10.0, 200.0, 100.0),
        });
    assert!(
        host.poll_events()
            .iter()
            .any(|n| matches!(n, PopupNotification::Repositioned { token, .. } if *token == tok))
    );
}
