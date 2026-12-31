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
            button: crate::PointerButton::Primary,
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
            button: crate::PointerButton::Primary,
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

#[test]
fn host_open_with_preserves_font_epoch_and_inherits_active_families() {
    // 1. Thread with active custom font families: opening & configuring a popup MUST NOT overwrite
    //    fonts or bump `font_epoch()`, and MUST inherit the active families.
    let _guard = crate::text::with_families("PopupCustomSans", "PopupCustomMono");
    let epoch_before = crate::text::font_epoch();
    let (mut host, shared) = host_with_mock();
    let h = host
        .open_with(&PopupSpec::new(sample_placement()), |rect, _| {
            el().size(rect.width(), rect.height()).fill(Color::WHITE)
        })
        .into_handle()
        .expect("open_with");
    map_popup(
        &mut host,
        &shared,
        h.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );
    assert_eq!(
        crate::text::font_epoch(),
        epoch_before,
        "opening a popup must not mutate process-wide/thread-local fonts or bump font_epoch"
    );
    assert_eq!(
        shared.borrow().last_families,
        Some(("PopupCustomSans".to_owned(), "PopupCustomMono".to_owned()))
    );

    // 2. Fresh thread where THREAD_FONTS is None: font_epoch() also stays unchanged.
    std::thread::spawn(|| {
        let before = crate::text::font_epoch();
        let (mut host, shared) = host_with_mock();
        let h = host
            .open_with(&PopupSpec::new(sample_placement()), |rect, _| {
                el().size(rect.width(), rect.height()).fill(Color::WHITE)
            })
            .into_handle()
            .expect("open_with");
        map_popup(
            &mut host,
            &shared,
            h.id(),
            PopupAnchorRect::new(0.0, 0.0, 140.0, 90.0),
            1,
        );
        assert_eq!(crate::text::font_epoch(), before);
    })
    .join()
    .expect("fresh thread");
}

#[test]
fn host_static_el_relayouts_after_srgb_blend_and_syncs_system_dark() {
    let (mut host, shared) = host_with_mock();
    let h = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("open");
    assert!(host.set_content(h.id(), el().w_full().h_full().fill(Color::WHITE)));
    map_popup(
        &mut host,
        &shared,
        h.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );
    assert_eq!(shared.borrow().last_srgb_blend, Some(true));
    assert_eq!(shared.borrow().last_system_dark, Some(true));
    assert_eq!(shared.borrow().last_first_rect.map(|r| r[2]), Some(180.0));

    // Toggle srgb_blend and system_dark (forces view rebuild in Runtime): cloned static El must
    // stay non-empty and propagate both flags immediately.
    host.set_srgb_blend(false);
    host.set_system_dark(false);
    let _ = host.poll_events();
    assert_eq!(shared.borrow().last_srgb_blend, Some(false));
    assert_eq!(shared.borrow().last_system_dark, Some(false));
    assert!(
        shared.borrow().last_instances > 0,
        "static El must not go blank on srgb_blend rebuild"
    );
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((180.0, 120.0))
    );

    // Change scale factor (also forces a full view rebuild): static El stays non-empty at 2.0x.
    host.set_scale_factor(2.0);
    assert_eq!(shared.borrow().last_env_scale, Some(2.0));
    assert!(
        shared.borrow().last_instances > 0,
        "static El must not go blank on scale rebuild"
    );
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((360.0, 240.0))
    );

    // Resize after both srgb_blend and scale rebuilds still relays out to 260x140 @ 2.0x = 520x280.
    map_popup(
        &mut host,
        &shared,
        h.id(),
        PopupAnchorRect::new(0.0, 0.0, 260.0, 140.0),
        2,
    );
    assert!(shared.borrow().last_instances > 0);
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((520.0, 280.0)),
        "static El must relayout on resize after srgb_blend and scale rebuilds"
    );
}

#[test]
fn host_transient_deferred_misses_retry_on_frame_ready_without_dismissing() {
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().defer_commit = true;
    let rect = PopupAnchorRect::new(10.0, 20.0, 180.0, 120.0);
    let root = host
        .open_with(&PopupSpec::new(sample_placement()), |r, _| {
            el().size(r.width(), r.height()).fill(Color::WHITE)
        })
        .into_handle()
        .expect("root");

    // Initial configure deferred: stays PendingCommit (not Mapped), not dismissed, no double try.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: root.id(),
            serial: 1,
            rect,
        });
    let notes = host.poll_events();
    assert!(
        notes.is_empty(),
        "transient defer must emit neither Placed nor Dismissed: {notes:?}"
    );
    assert!(
        host.state(root.id())
            .is_some_and(|s| s.is_open() && !s.is_mapped())
    );
    let commit_attempts = shared
        .borrow()
        .ops
        .iter()
        .filter(|o| matches!(o, MockOp::CommitConfigured { id, serial: 1, .. } if *id == root.id()))
        .count();
    assert_eq!(
        commit_attempts, 1,
        "must not retry twice in the same poll_events turn"
    );

    // Once compositor answers FrameReady and surface clears transient miss, commit completes.
    shared.borrow_mut().defer_commit = false;
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::FrameReady { id: root.id() });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Placed {
        id: root.id(),
        rect,
        scale_factor: 1.0,
        configure_serial: 1,
    }));
    assert!(host.state(root.id()).is_some_and(PopupState::is_mapped));

    // Mapped repaint deferred while child is open: keeps both root & child alive, retries on FrameReady.
    let child = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("child");
    shared.borrow_mut().defer_present = true;
    assert!(host.request_redraw(root.id()));
    assert!(host.poll_events().is_empty());
    assert!(host.state(root.id()).is_some() && host.state(child.id()).is_some());

    shared.borrow_mut().defer_present = false;
    let before_present = shared
        .borrow()
        .ops
        .iter()
        .filter(|o| matches!(o, MockOp::PresentFrame { id, .. } if *id == root.id()))
        .count();
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::FrameReady { id: root.id() });
    assert!(host.poll_events().is_empty());
    let after_present = shared
        .borrow()
        .ops
        .iter()
        .filter(|o| matches!(o, MockOp::PresentFrame { id, .. } if *id == root.id()))
        .count();
    assert_eq!(after_present, before_present + 1);
}

#[test]
fn host_fractional_scale_authority_keeps_layout_and_buffer_scale_matched() {
    let (mut host, shared) = host_with_mock();
    let seen_scale = Rc::new(Cell::new(0.0_f32));
    let seen_cb = Rc::clone(&seen_scale);
    let h = host
        .open_with(&PopupSpec::new(sample_placement()), move |rect, scale| {
            seen_cb.set(scale);
            el().size(rect.width(), rect.height()).fill(Color::WHITE)
        })
        .into_handle()
        .expect("open_with");

    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PreferredFractionalScale {
            id: h.id(),
            scale_factor: 1.25,
        });
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: h.id(),
            serial: 1,
            rect: PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        });
    let _ = host.poll_events();
    assert_eq!(seen_scale.get(), 1.25);
    assert_eq!(shared.borrow().last_env_scale, Some(1.25));
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((225.0, 150.0))
    );

    // Parent integer set_scale_factor(2.0) and legacy PreferredScale(3.0) MUST NOT override an
    // active wp_fractional_scale_v1 scale (neither layout scale nor buffer scale changes).
    shared.borrow_mut().ops.clear();
    host.set_scale_factor(2.0);
    assert_eq!(
        host.scale_factor(),
        2.0,
        "host default scale updates for future popups"
    );
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PreferredScale {
            id: h.id(),
            scale_factor: 3.0,
        });
    assert!(host.request_redraw(h.id()));
    let _ = host.poll_events();
    assert!(
        !shared
            .borrow()
            .ops
            .iter()
            .any(|op| matches!(op, MockOp::SetBufferScale { .. }))
    );
    assert_eq!(seen_scale.get(), 1.25);
    assert_eq!(shared.borrow().last_env_scale, Some(1.25));
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((225.0, 150.0))
    );
    assert!(shared.borrow().ops.iter().any(|op| matches!(
        op,
        MockOp::PresentFrame { id, scale, .. } if *id == h.id() && (*scale - 1.25).abs() < 1e-5
    )));

    // A newer wp_fractional_scale_v1 update (1.5x) updates BOTH layout and buffer scale together.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PreferredFractionalScale {
            id: h.id(),
            scale_factor: 1.5,
        });
    let _ = host.poll_events();
    assert_eq!(seen_scale.get(), 1.5);
    assert_eq!(shared.borrow().last_env_scale, Some(1.5));
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((270.0, 180.0))
    );
}

#[test]
fn host_reposition_during_mapped_pending_commit_emits_send_reposition_and_completes() {
    let (mut host, shared) = host_with_mock();
    let r1 = PopupAnchorRect::new(10.0, 20.0, 180.0, 120.0);
    let h = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("open");
    map_popup(&mut host, &shared, h.id(), r1, 1);

    // Defer a reactive reconfigure so the already-mapped popup rests in PendingCommit(Reconfigure).
    shared.borrow_mut().defer_commit = true;
    let r2 = PopupAnchorRect::new(12.0, 22.0, 190.0, 120.0);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: h.id(),
            serial: 2,
            rect: r2,
        });
    let _ = host.poll_events();
    assert!(host.has_pending_frames());
    assert!(matches!(
        host.state(h.id()),
        Some(PopupState::PendingCommit {
            origin: CommitOrigin::Reconfigure { .. },
            ..
        })
    ));

    // Rejected reposition during mapped PendingCommit reverts cleanly back to Reconfigure.
    shared.borrow_mut().reposition_error = Some(PopupFallbackReason::RepositionUnsupported);
    let moved = PopupPlacement::at_point(40.0, 50.0, (200.0, 100.0));
    assert_eq!(
        host.reposition(h.id(), moved),
        Err(PopupFallbackReason::RepositionUnsupported)
    );
    assert!(matches!(
        host.state(h.id()),
        Some(PopupState::PendingCommit {
            origin: CommitOrigin::Reconfigure { .. },
            ..
        })
    ));
    shared.borrow_mut().reposition_error = None;

    // Valid reposition during mapped PendingCommit MUST emit MockOp::Reposition (SendReposition)
    // and complete token once FrameReady + Repositioned + Configured commit!
    let token = host
        .reposition(h.id(), moved)
        .expect("reposition during PendingCommit");
    assert!(shared.borrow().ops.iter().any(|op| matches!(
        op,
        MockOp::Reposition { id, token: t, .. } if *id == h.id() && *t == token
    )));
    shared.borrow_mut().defer_commit = false;
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::FrameReady { id: h.id() });
    let _ = host.poll_events();
    assert!(matches!(
        host.state(h.id()),
        Some(PopupState::Repositioning { token: t, phase: RepositionPhase::AwaitingToken, .. }) if *t == token
    ));
    let r3 = PopupAnchorRect::new(40.0, 50.0, 200.0, 100.0);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Repositioned { id: h.id(), token });
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: h.id(),
            serial: 3,
            rect: r3,
        });
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Repositioned {
        id: h.id(),
        token,
        rect: r3,
        scale_factor: 1.0,
        configure_serial: 3,
    }));
    assert!(!host.has_pending_frames());
}

#[test]
fn backend_parent_move_deactivate_and_close_dismiss_with_exact_reasons() {
    // 1. ParentMoved dismisses nested chains topmost-first with ParentMoved.
    let (mut host, shared) = host_with_mock();
    let root = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("root");
    map_popup(
        &mut host,
        &shared,
        root.id(),
        PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        1,
    );
    let child = host
        .open(&PopupSpec::nested(root.id(), sample_placement()))
        .into_handle()
        .expect("child");
    map_popup(
        &mut host,
        &shared,
        child.id(),
        PopupAnchorRect::new(120.0, 0.0, 100.0, 60.0),
        2,
    );
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::ParentMoved);
    let notes = host.poll_events();
    assert!(!host.has_live_popups());
    let child_idx = notes
        .iter()
        .position(|n| {
            matches!(
                n,
                PopupNotification::Dismissed {
                    id,
                    reason: PopupDismissReason::ParentMoved
                } if *id == child.id()
            )
        })
        .expect("child dismissed on ParentMoved");
    let root_idx = notes
        .iter()
        .position(|n| {
            matches!(
                n,
                PopupNotification::Dismissed {
                    id,
                    reason: PopupDismissReason::ParentMoved
                } if *id == root.id()
            )
        })
        .expect("root dismissed on ParentMoved");
    assert!(
        child_idx < root_idx,
        "nested popup must dismiss before parent"
    );

    // 1b. ParentMovedPopup dismisses only the targeted popup and keeps a reactive sibling open.
    let reactive = host
        .open(&PopupSpec::new(sample_placement().reactive(true)))
        .into_handle()
        .expect("reactive");
    map_popup(&mut host, &shared, reactive.id(), PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0), 10);
    let non_reactive = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("non_reactive");
    map_popup(&mut host, &shared, non_reactive.id(), PopupAnchorRect::new(0.0, 90.0, 120.0, 80.0), 11);
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::ParentMovedPopup { id: non_reactive.id() });
    let notes = host.poll_events();
    assert_eq!(host.live_ids(), vec![reactive.id()]);
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::ParentMoved }
            if *id == non_reactive.id()
    )));
    host.dismiss_all(PopupDismissReason::Programmatic);
    let _ = host.take_notifications();
    // 2. ParentDeactivated clears popup keyboard focus, invalidates serials, and respects
    // dismiss_on_parent_deactivate without falsely restoring parent focus.
    let s1 = host.record_input_serial(1, 50, PopupInputKind::Pointer);
    let dismissible = host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
        )
        .into_handle()
        .expect("dismissible");
    let sticky = host
        .open(&PopupSpec::new(sample_placement()).dismiss_on_parent_deactivate(false))
        .into_handle()
        .expect("sticky");
    map_popup(
        &mut host,
        &shared,
        dismissible.id(),
        PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        3,
    );
    map_popup(
        &mut host,
        &shared,
        sticky.id(),
        PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        4,
    );
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: dismissible.id(),
            focused: true,
        });
    let _ = host.poll_events();
    assert!(host.owns_keyboard_focus());

    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::ParentDeactivated);
    let notes = host.poll_events();
    assert!(!host.owns_keyboard_focus());
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: dismissible.id(),
        reason: PopupDismissReason::ParentDeactivated,
    }));
    assert!(
        !notes.contains(&PopupNotification::RestoreParentFocus),
        "deactivation must not restore parent focus"
    );
    assert!(
        host.state(sticky.id()).is_some(),
        "popup opting out of parent deactivate stays open"
    );

    // 3. ParentMinimized dismisses even sticky popups WITHOUT releasing serial_guard so restoring
    // the parent window keeps grab serials working.
    let releases_before_min = shared.borrow().serial_guard_releases;
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::ParentMinimized);
    let notes = host.poll_events();
    assert!(!host.has_live_popups());
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: sticky.id(),
        reason: PopupDismissReason::ParentClosed,
    }));
    assert_eq!(
        shared.borrow().serial_guard_releases,
        releases_before_min,
        "minimize must keep parent serial/subclass guard attached for post-restore grabs"
    );

    // 4. ParentClosed dismisses open popups AND releases serial guard immediately.
    let reopened = host
        .open(&PopupSpec::new(sample_placement()).dismiss_on_parent_deactivate(false))
        .into_handle()
        .expect("reopened");
    map_popup(
        &mut host,
        &shared,
        reopened.id(),
        PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        5,
    );
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::ParentClosed);
    let notes = host.poll_events();
    assert!(!host.has_live_popups());
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: reopened.id(),
        reason: PopupDismissReason::ParentClosed,
    }));
    assert_eq!(
        shared.borrow().serial_guard_releases,
        releases_before_min + 1
    );
}

#[test]
fn passive_popup_forwards_passive_flag_to_backend_open_request() {
    let (mut host, shared) = host_with_mock();

    let passive = host
        .open(&PopupSpec::new(sample_placement()).passive(true))
        .into_handle()
        .expect("passive popup");
    let interactive = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("interactive popup");

    let ops = shared.borrow().ops.clone();
    assert!(ops.iter().any(|op| {
        matches!(
            op,
            MockOp::Open {
                id,
                passive: true,
                ..
            } if *id == passive.id()
        )
    }));
    assert!(ops.iter().any(|op| {
        matches!(
            op,
            MockOp::Open {
                id,
                passive: false,
                ..
            } if *id == interactive.id()
        )
    }));
}
