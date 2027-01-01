use std::sync::Arc;

use super::icon::icon_window_origin;
use super::machine::{
    Effect, Event, STATUS_BEFORE_DROP_TIMEOUT, STATUS_TIMEOUT, State, TargetInfo, step,
};
use super::protocol::{
    TARGET_UTF8_STRING, XDND_VERSION, XdndAction, XdndAtoms, decode_position_coords, decode_status,
    encode_position, pack_position_coords, point_in_rect, x11_offers_from_item,
};
use crate::Mods;
use crate::drag_out::{DragItem, DragOperations, DragOutcome};

fn atoms() -> XdndAtoms {
    XdndAtoms {
        aware: 100,
        selection: 101,
        enter: 102,
        position: 103,
        status: 104,
        type_list: 105,
        action_list: 106,
        action_description: 107,
        drop: 108,
        leave: 109,
        finished: 110,
        proxy: 111,
        action_copy: 200,
        action_move: 201,
        action_link: 202,
        action_ask: 203,
        action_private: 204,
        targets: 300,
        timestamp: 301,
        incr: 302,
    }
}

#[test]
fn signed_i16_root_coords_roundtrip_without_clamping_or_clobbering_x() {
    let a = atoms();
    let samples = [i16::MIN, -500, -1, 0, 1, 1920, i16::MAX];
    for x in samples {
        for y in samples {
            let packed = pack_position_coords(x, y);
            let expected = (u32::from(x as u16) << 16) | u32::from(y as u16);
            assert_eq!(packed, expected, "unexpected wire word for ({x}, {y})");
            assert_eq!(decode_position_coords(packed), (x, y), "round-trip failed for ({x}, {y})");

            let msg = encode_position(42, x, y, 777, a.action_copy);
            assert_eq!(msg[0], 42);
            assert_eq!(msg[1], 0);
            assert_eq!(msg[2], expected);
            assert_eq!(decode_position_coords(msg[2]), (x, y));
        }
    }
    // Specifically verify negative y (-1 = 0xFFFF) does not sign-extend into x = 1920.
    assert_eq!(pack_position_coords(1920, -1), 0x0780_FFFF);
    assert_eq!(decode_position_coords(0x0780_FFFF), (1920, -1));
    assert_eq!(pack_position_coords(-1, -1), 0xFFFF_FFFF);
    assert_eq!(decode_position_coords(0xFFFF_FFFF), (-1, -1));
}

#[test]
fn decode_status_sign_extends_negative_suppress_rect_origin() {
    let a = atoms();
    let xy = pack_position_coords(-500, -200);
    let wh = (100u32 << 16) | 50u32;
    let status = decode_status([77, 0b01, xy, wh, a.action_copy], &a);
    let rect = status.suppress_rect.expect("suppress_rect should be present");
    assert_eq!(rect, [-500, -200, 100, 50]);
    assert!(point_in_rect(-500, -200, rect));
    assert!(point_in_rect(-401, -151, rect));
    assert!(!point_in_rect(-400, -151, rect));
    assert!(!point_in_rect(-401, -150, rect));
    assert!(!point_in_rect(-501, -200, rect));

    let min_xy = pack_position_coords(i16::MIN, i16::MIN);
    let max_wh = (u32::from(u16::MAX) << 16) | u32::from(u16::MAX);
    let full = decode_status([77, 0b01, min_xy, max_wh, a.action_move], &a);
    let full_rect = full.suppress_rect.expect("full-range rect");
    assert_eq!(full_rect, [i32::from(i16::MIN), i32::from(i16::MIN), 65_535, 65_535]);
    assert!(point_in_rect(i32::from(i16::MIN), i32::from(i16::MIN), full_rect));
    assert!(point_in_rect(0, 0, full_rect));
    assert!(!point_in_rect(i32::from(i16::MAX), 0, full_rect));
}

#[test]
fn icon_window_origin_saturates_within_i16_bounds() {
    assert_eq!(icon_window_origin(100, 200, (16, 24)), (84, 176));
    assert_eq!(icon_window_origin(-500, -100, (16, 24)), (-516, -124));
    assert_eq!(icon_window_origin(i16::MIN, i16::MIN, (10, 20)), (i16::MIN, i16::MIN));
    assert_eq!(icon_window_origin(i16::MIN + 5, 0, (10, 0)), (i16::MIN, 0));
    assert_eq!(icon_window_origin(i16::MAX, i16::MAX, (-10, -20)), (i16::MAX, i16::MAX));
    assert_eq!(icon_window_origin(i16::MAX - 3, 0, (-10, 0)), (i16::MAX, 0));
}

#[test]
fn status_throttles_thousand_hz_burst_and_honors_negative_suppress_rect() {
    let a = atoms();
    let target = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    let mut state = State::Idle;
    drop(step(
        &mut state,
        &a,
        Event::Start {
            drag_id: 1,
            origin_window: 10,
            source_window: 20,
            timestamp: 1,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(400, Arc::from(b"hi".as_slice()))],
            max_direct_bytes: 4096,
        },
    ));
    let enter = step(
        &mut state,
        &a,
        Event::PointerMotion {
            root_x: -450,
            root_y: -150,
            timestamp: 2,
            mods: Mods::default(),
            target: Some(target),
            is_own_window: false,
        },
    );
    assert!(enter.iter().any(|e| matches!(e, Effect::SendPosition { root_x: -450, root_y: -150, .. })));

    // 1,000 moves while awaiting XdndStatus produce zero additional XdndPosition messages.
    for i in 0..1_000i16 {
        let fx = step(
            &mut state,
            &a,
            Event::PointerMotion {
                root_x: -500 + (i % 80),
                root_y: -190,
                timestamp: 10 + i as u32,
                mods: Mods::default(),
                target: Some(target),
                is_own_window: false,
            },
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::SendPosition { .. })));
    }

    // XdndStatus arrives with a negative suppress_rect covering (-500..=-401, -200..=-151).
    let decoded = decode_status(
        [500, 0b01, pack_position_coords(-500, -200), (100u32 << 16) | 50u32, a.action_copy],
        &a,
    );
    let after_status = step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: decoded.target,
            accepted: decoded.accepted,
            want_position: decoded.want_position,
            suppress_rect: decoded.suppress_rect,
            action: decoded.action,
        },
    );
    // Final pending move (-500 + 999 % 80 = -461, -190) falls inside the negative suppress_rect.
    assert_eq!(after_status, [Effect::ActionChanged { drag_id: 1, action: Some(crate::drag_out::DragOperation::Copy) }]);

    // Leaving the negative suppress_rect sends XdndPosition with the exact negative coordinate.
    let outside = step(
        &mut state,
        &a,
        Event::PointerMotion {
            root_x: -350,
            root_y: -120,
            timestamp: 2000,
            mods: Mods::default(),
            target: Some(target),
            is_own_window: false,
        },
    );
    assert!(outside.iter().any(|e| matches!(
        e,
        Effect::SendPosition { root_x: -350, root_y: -120, timestamp: 2000, .. }
    )));
}

fn start_event(drag_id: u64) -> Event {
    Event::Start {
        drag_id,
        origin_window: 10,
        source_window: 20,
        timestamp: 1,
        offered_ops: DragOperations::COPY,
        within_app: false,
        offers: vec![(400, Arc::from(b"hi".as_slice()))],
        max_direct_bytes: 4096,
    }
}

fn move_event(root_x: i16, root_y: i16, timestamp: u32, target: TargetInfo) -> Event {
    Event::PointerMotion {
        root_x,
        root_y,
        timestamp,
        mods: Mods::default(),
        target: Some(target),
        is_own_window: false,
    }
}

#[test]
fn status_timeout_flushes_pending_motion_clears_stale_acceptance_and_allows_target_switch() {
    let a = atoms();
    let t1 = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    let t2 = TargetInfo { window: 600, proxy: 600, version: XDND_VERSION };
    let mut state = State::Idle;
    drop(step(&mut state, &a, start_event(1)));
    drop(step(&mut state, &a, move_event(10, 10, 2, t1)));
    drop(step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    ));
    let moved = step(&mut state, &a, move_event(20, 20, 3, t1));
    assert!(moved.contains(&Effect::ScheduleTimeout(STATUS_TIMEOUT)));
    assert!(!step(&mut state, &a, move_event(30, 30, 4, t1))
        .iter()
        .any(|e| matches!(e, Effect::SendPosition { .. })));

    // Timeout while dragging flushes the queued move and re-arms the status deadline.
    let flushed = step(&mut state, &a, Event::Timeout);
    assert!(flushed.iter().any(|e| matches!(e, Effect::SendPosition { root_x: 30, root_y: 30, .. })));
    assert!(flushed.contains(&Effect::ScheduleTimeout(STATUS_TIMEOUT)));

    // A second timeout with no pending move clears waiting_status and stale acceptance.
    assert!(step(&mut state, &a, Event::Timeout).is_empty());
    let rel = step(&mut state, &a, Event::ButtonReleased { timestamp: 5 });
    assert!(!rel.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(rel.contains(&Effect::SendLeave { target: t1, source_window: 20 }));
    assert!(rel.contains(&Effect::Complete { drag_id: 1, outcome: DragOutcome::NotAccepted }));

    // Moving to a different target switches immediately even while the old target is stuck waiting.
    drop(step(&mut state, &a, start_event(2)));
    drop(step(&mut state, &a, move_event(10, 10, 10, t1)));
    let switched = step(&mut state, &a, move_event(50, 50, 11, t2));
    assert!(switched.contains(&Effect::SendLeave { target: t1, source_window: 20 }));
    assert!(switched.iter().any(|e| matches!(e, Effect::SendEnter { target, .. } if *target == t2)));
    assert!(switched.contains(&Effect::ScheduleTimeout(STATUS_TIMEOUT)));
}

#[test]
fn release_while_awaiting_status_never_drops_with_stale_acceptance() {
    let a = atoms();
    let t = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    let mut state = State::Idle;
    drop(step(&mut state, &a, start_event(1)));
    drop(step(&mut state, &a, move_event(10, 10, 2, t)));
    drop(step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    ));
    drop(step(&mut state, &a, move_event(20, 20, 3, t)));
    drop(step(&mut state, &a, move_event(30, 30, 4, t)));

    // Release while (20, 20) is in-flight and (30, 30) is queued must NOT drop on stale acceptance.
    let rel = step(&mut state, &a, Event::ButtonReleased { timestamp: 5 });
    assert!(!rel.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(rel.contains(&Effect::UngrabAndHideIcon));
    assert!(rel.contains(&Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT)));

    // Status for (20, 20) flushes the queued release position (30, 30) instead of dropping.
    let mid = step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    );
    assert!(!mid.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(mid.iter().any(|e| matches!(e, Effect::SendPosition { root_x: 30, root_y: 30, .. })));
    assert!(mid.contains(&Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT)));

    // Final status rejecting (30, 30) cancels without dropping.
    let end = step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: 500,
            accepted: false,
            want_position: false,
            suppress_rect: None,
            action: XdndAction::None,
        },
    );
    assert!(!end.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(end.contains(&Effect::SendLeave { target: t, source_window: 20 }));
    assert!(end.contains(&Effect::Complete { drag_id: 1, outcome: DragOutcome::NotAccepted }));

    // Fresh suppress_rect covering the queued release position drops immediately on first status.
    drop(step(&mut state, &a, start_event(2)));
    drop(step(&mut state, &a, move_event(20, 20, 10, t)));
    drop(step(&mut state, &a, move_event(30, 30, 11, t)));
    drop(step(&mut state, &a, Event::ButtonReleased { timestamp: 12 }));
    let suppressed_drop = step(
        &mut state,
        &a,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: false,
            suppress_rect: Some([0, 0, 100, 100]),
            action: XdndAction::Copy,
        },
    );
    assert!(suppressed_drop.iter().any(|e| matches!(e, Effect::SendDrop { target, .. } if *target == t)));

    // Timeout while awaiting post-release status cancels cleanly.
    drop(step(&mut state, &a, start_event(3)));
    drop(step(&mut state, &a, move_event(20, 20, 20, t)));
    drop(step(&mut state, &a, Event::ButtonReleased { timestamp: 21 }));
    let to = step(&mut state, &a, Event::Timeout);
    assert!(to.contains(&Effect::SendLeave { target: t, source_window: 20 }));
    assert!(to.contains(&Effect::Complete { drag_id: 3, outcome: DragOutcome::Cancelled }));
}

#[test]
fn late_status_for_timed_out_position_does_not_authorize_drop() {
    let a = atoms();
    let t1 = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    let t2 = TargetInfo { window: 600, proxy: 600, version: XDND_VERSION };
    let status = |target, accepted, action| Event::XdndStatus {
        target,
        accepted,
        want_position: false,
        suppress_rect: None,
        action,
    };

    // Timeout -> flush P2 (2 in-flight) -> release -> late accept for P1 is discarded; P2 rejects.
    let mut state = State::Idle;
    drop(step(&mut state, &a, start_event(1)));
    drop(step(&mut state, &a, move_event(10, 10, 2, t1)));
    drop(step(&mut state, &a, move_event(20, 20, 3, t1)));
    assert!(step(&mut state, &a, Event::Timeout)
        .iter()
        .any(|e| matches!(e, Effect::SendPosition { root_x: 20, root_y: 20, .. })));
    drop(step(&mut state, &a, Event::ButtonReleased { timestamp: 4 }));
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy)).is_empty());
    let final_fx = step(&mut state, &a, status(500, false, XdndAction::None));
    assert!(!final_fx.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(final_fx.contains(&Effect::Complete { drag_id: 1, outcome: DragOutcome::NotAccepted }));

    // Same race where the target truly dropped P1: late single reply is ignored, drop timeout cancels.
    drop(step(&mut state, &a, start_event(2)));
    drop(step(&mut state, &a, move_event(10, 10, 10, t1)));
    drop(step(&mut state, &a, move_event(20, 20, 11, t1)));
    drop(step(&mut state, &a, Event::Timeout));
    drop(step(&mut state, &a, Event::ButtonReleased { timestamp: 12 }));
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy)).is_empty());
    assert!(step(&mut state, &a, Event::Timeout)
        .contains(&Effect::Complete { drag_id: 2, outcome: DragOutcome::Cancelled }));

    // While dragging, late P1 reply keeps P3 queued until P2 reply arrives; target switch resets count.
    drop(step(&mut state, &a, start_event(3)));
    drop(step(&mut state, &a, move_event(10, 10, 20, t1)));
    drop(step(&mut state, &a, move_event(20, 20, 21, t1)));
    drop(step(&mut state, &a, Event::Timeout));
    drop(step(&mut state, &a, move_event(30, 30, 22, t1)));
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy)).is_empty());
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy))
        .iter()
        .any(|e| matches!(e, Effect::SendPosition { root_x: 30, root_y: 30, .. })));
    drop(step(&mut state, &a, move_event(35, 35, 23, t1)));
    drop(step(&mut state, &a, Event::Timeout));
    drop(step(&mut state, &a, move_event(40, 40, 24, t2)));
    drop(step(&mut state, &a, Event::ButtonReleased { timestamp: 25 }));
    assert!(step(&mut state, &a, status(600, true, XdndAction::Copy))
        .iter()
        .any(|e| matches!(e, Effect::SendDrop { target, .. } if *target == t2)));

    // Unsolicited zero-count reply after rejection cannot overwrite acceptance.
    drop(step(&mut state, &a, start_event(4)));
    drop(step(&mut state, &a, move_event(10, 10, 30, t1)));
    drop(step(&mut state, &a, status(500, false, XdndAction::None)));
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy)).is_empty());
    let rej = step(&mut state, &a, Event::ButtonReleased { timestamp: 31 });
    assert!(!rej.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(rej.contains(&Effect::Complete { drag_id: 4, outcome: DragOutcome::NotAccepted }));

    // Late reply after timeout without pending motion does not restore acceptance on release.
    drop(step(&mut state, &a, start_event(5)));
    drop(step(&mut state, &a, move_event(10, 10, 40, t1)));
    assert!(step(&mut state, &a, Event::Timeout).is_empty());
    assert!(step(&mut state, &a, status(500, true, XdndAction::Copy)).is_empty());
    let rel = step(&mut state, &a, Event::ButtonReleased { timestamp: 41 });
    assert!(!rel.iter().any(|e| matches!(e, Effect::SendDrop { .. })));
    assert!(rel.contains(&Effect::Complete { drag_id: 5, outcome: DragOutcome::NotAccepted }));

    // A consumed post-timeout reply does not eat the status for a subsequent move.
    let mut next = State::Idle;
    drop(step(&mut next, &a, start_event(6)));
    drop(step(&mut next, &a, move_event(10, 10, 50, t1)));
    assert!(step(&mut next, &a, Event::Timeout).is_empty());
    assert!(step(&mut next, &a, status(500, true, XdndAction::Copy)).is_empty());
    drop(step(&mut next, &a, move_event(20, 20, 51, t1)));
    drop(step(&mut next, &a, Event::ButtonReleased { timestamp: 52 }));
    assert!(step(&mut next, &a, status(500, true, XdndAction::Copy))
        .iter()
        .any(|e| matches!(e, Effect::SendDrop { target, .. } if *target == t1)));
}

#[test]
fn x11_offers_files_only_omits_plain_text_and_utf8_string_unless_explicit() {
    let only = DragItem::new().file("/tmp/report.pdf").files_only();
    let only_offers = x11_offers_from_item(&only);
    let only_mimes: Vec<&str> = only_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(only_mimes, ["text/uri-list"]);

    let explicit = DragItem::new()
        .file("/tmp/report.pdf")
        .files_only()
        .text("report.pdf");
    let explicit_offers = x11_offers_from_item(&explicit);
    let explicit_mimes: Vec<&str> = explicit_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        explicit_mimes,
        ["text/uri-list", "text/plain;charset=utf-8", "text/plain", TARGET_UTF8_STRING],
    );
    assert_eq!(explicit_offers[3].bytes.as_ref(), b"report.pdf");
}

#[test]
fn x11_offers_preserves_lazy_custom_mimes_and_utf8_string_alias() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let item = DragItem::new()
        .file("/tmp/ignored.txt")
        .data_lazy("text/uri-list", |out| out.write_all(b"sftp://host/a\r\n"))
        .data_lazy("text/plain;charset=utf-8", move |out| {
            c.fetch_add(1, Ordering::SeqCst);
            out.write_all(b"lazy-text")
        });
    let offers = x11_offers_from_item(&item);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let utf8 = offers.iter().find(|o| o.mime == TARGET_UTF8_STRING).expect("UTF8_STRING");
    assert!(utf8.stream.is_some(), "UTF8_STRING must alias the lazy text producer");
    assert_eq!(utf8.to_payload().resolve().as_deref(), Some(b"lazy-text".as_slice()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(offers.iter().filter(|o| o.mime == "text/uri-list").count(), 1);
    assert!(offers[0].stream.is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn x11_stream_manager_direct_incr_failure_and_disconnect() {
    use super::stream::{StreamManager, StreamRequest};
    use rune_transfer::drag_out::LazyDragData;
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn wait_pump(mgr: &mut StreamManager, wake_rx: &mpsc::Receiver<()>) -> Vec<Effect> {
        let deadline = rune_core::time::now() + Duration::from_secs(2);
        loop {
            let fx = mgr.pump();
            if !fx.is_empty() || mgr.active_len() == 0 {
                return fx;
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            assert!(!rem.is_zero(), "timed out waiting for X11 stream wake");
            wake_rx.recv_timeout(rem.min(Duration::from_millis(50))).ok();
        }
    }

    let req = |requestor, property| StreamRequest {
        requestor,
        selection: 100,
        target_atom: 200,
        property,
        time: 7,
    };

    // 1. Exact chunk_size payload completes as a single direct reply; repeat request re-invokes.
    let (wake_tx, wake_rx) = mpsc::channel();
    let mut mgr = StreamManager::new(Arc::new(move || { wake_tx.send(()).ok(); }));
    let runs = Arc::new(AtomicUsize::new(0));
    let r = Arc::clone(&runs);
    let small = LazyDragData::new(move |out| {
        let n = r.fetch_add(1, Ordering::SeqCst) + 1;
        write!(out, "ok-{n}")
    });
    for expected in [b"ok-1".as_slice(), b"ok-2".as_slice()] {
        assert!(mgr.start(req(10, 0), small.clone(), 4).is_empty());
        let fx = wait_pump(&mut mgr, &wake_rx);
        assert!(matches!(
            &fx[0],
            Effect::ReplySelectionDirect { property: 200, bytes, .. } if bytes.as_slice() == expected
        ));
    }
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert!(!mgr.has_failed());

    // 2. Multi-chunk payload streams via INCR and ends with a 0-byte terminator.
    let payload: Vec<u8> = (0u8..100).collect();
    let p = payload.clone();
    let large = LazyDragData::new(move |out| out.write_all(&p));
    assert!(mgr.start(req(11, 300), large, 32).is_empty());
    let start_fx = wait_pump(&mut mgr, &wake_rx);
    assert!(matches!(start_fx[0], Effect::StartSelectionIncr { requestor: 11, property: 300, .. }));
    let mut received = Vec::new();
    loop {
        let mut fx = mgr.on_property_deleted(11, 300).expect("owned by stream");
        if fx.is_empty() {
            fx = wait_pump(&mut mgr, &wake_rx);
        }
        let Effect::WriteIncrChunk { bytes, .. } = &fx[0] else {
            panic!("expected WriteIncrChunk, got {fx:?}");
        };
        if bytes.is_empty() {
            break;
        }
        assert!(bytes.len() <= 32);
        received.extend_from_slice(bytes);
    }
    assert_eq!(received, payload);
    assert_eq!(mgr.active_len(), 0);
    assert!(mgr.on_property_deleted(11, 300).is_none());

    // 3. Requestor disconnect (`cancel_window`) stops a backpressured producer without error.
    let disc_errs = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    let de = Arc::clone(&disc_errs);
    let st = Arc::clone(&stopped);
    let huge = LazyDragData::new(move |out| {
        let block = [0x33u8; 64];
        for _ in 0..10_000 {
            if let Err(err) = out.write_all(&block) {
                st.store(true, Ordering::SeqCst);
                return Err(err);
            }
        }
        Ok(())
    })
    .on_error(move |_| {
        de.fetch_add(1, Ordering::SeqCst);
    });
    assert!(mgr.start(req(12, 301), huge, 64).is_empty());
    let fx = wait_pump(&mut mgr, &wake_rx);
    assert!(matches!(fx[0], Effect::StartSelectionIncr { requestor: 12, .. }));
    mgr.cancel_window(12);
    assert_eq!(mgr.active_len(), 0);
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(disc_errs.load(Ordering::SeqCst), 0);
    assert!(!mgr.has_failed());

    // 4. Mid-stream INCR failure omits the 0-byte terminator and downgrades the outcome.
    let fail_errs = Arc::new(AtomicUsize::new(0));
    let fe = Arc::clone(&fail_errs);
    let mid_fail = LazyDragData::new(|out| {
        out.write_all(&[1u8; 40])?;
        Err(io::Error::other("mid-stream boom"))
    })
    .on_error(move |_| {
        fe.fetch_add(1, Ordering::SeqCst);
    });
    assert!(mgr.start(req(13, 302), mid_fail, 16).is_empty());
    let fx = wait_pump(&mut mgr, &wake_rx);
    assert!(matches!(fx[0], Effect::StartSelectionIncr { requestor: 13, .. }));
    let mut saw_terminator = false;
    while mgr.active_len() > 0 {
        let mut step_fx = mgr.on_property_deleted(13, 302).unwrap_or_default();
        if step_fx.is_empty() && mgr.active_len() > 0 {
            step_fx = wait_pump(&mut mgr, &wake_rx);
        }
        for eff in step_fx {
            if let Effect::WriteIncrChunk { bytes, .. } = eff
                && bytes.is_empty()
            {
                saw_terminator = true;
            }
        }
    }
    assert!(!saw_terminator, "failed INCR stream must omit 0-byte terminator");
    assert_eq!(fail_errs.load(Ordering::SeqCst), 1);
    assert!(mgr.has_failed());
    assert_eq!(mgr.finalize_outcome(DragOutcome::Moved), DragOutcome::Cancelled);

    // 5. Small failure before exceeding one chunk refuses cleanly with zero bytes sent.
    let (wake_tx2, wake_rx2) = mpsc::channel();
    let mut mgr2 = StreamManager::new(Arc::new(move || { wake_tx2.send(()).ok(); }));
    let early_fail = LazyDragData::new(|out| {
        out.write_all(b"part")?;
        Err(io::Error::other("early boom"))
    });
    assert!(mgr2.start(req(14, 303), early_fail, 64).is_empty());
    let fx = wait_pump(&mut mgr2, &wake_rx2);
    assert!(matches!(fx[0], Effect::RefuseSelection { requestor: 14, .. }));
    assert!(mgr2.has_failed());
}

#[test]
fn xdnd_status_emits_deduplicated_action_changes_and_clears_on_leave_and_timeout() {
    use crate::drag_out::DragOperation;

    let a = atoms();
    let t1 = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    let mut state = State::Idle;
    let _ = step(&mut state, &a, Event::Start {
        drag_id: 7,
        origin_window: 10,
        source_window: 20,
        timestamp: 1,
        offered_ops: DragOperations::ALL | DragOperations::ASK,
        within_app: false,
        offers: vec![(a.targets, Arc::from(b"x".as_slice()))],
        max_direct_bytes: 4096,
    });
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 10, root_y: 10, timestamp: 2, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    let status = |accepted, action| Event::XdndStatus {
        target: 500, accepted, want_position: true, suppress_rect: None, action,
    };
    let fx1 = step(&mut state, &a, status(true, XdndAction::Move));
    assert_eq!(fx1, [Effect::ActionChanged { drag_id: 7, action: Some(DragOperation::Move) }]);

    // Send another position and repeat Move -> deduplicated.
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 12, root_y: 10, timestamp: 3, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    assert!(step(&mut state, &a, status(true, XdndAction::Move)).is_empty());

    // Change to Copy, then Link.
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 14, root_y: 10, timestamp: 4, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    assert_eq!(
        step(&mut state, &a, status(true, XdndAction::Copy)),
        [Effect::ActionChanged { drag_id: 7, action: Some(DragOperation::Copy) }],
    );
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 16, root_y: 10, timestamp: 5, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    assert_eq!(
        step(&mut state, &a, status(true, XdndAction::Link)),
        [Effect::ActionChanged { drag_id: 7, action: Some(DragOperation::Link) }],
    );

    // Status timeout resets accepted action to None.
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 18, root_y: 10, timestamp: 6, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    assert_eq!(
        step(&mut state, &a, Event::Timeout),
        [Effect::ActionChanged { drag_id: 7, action: None }],
    );

    // Re-accept with Copy (draining the prior timed-out reply first), then leave target -> None.
    let _ = step(&mut state, &a, Event::PointerMotion {
        root_x: 20, root_y: 10, timestamp: 7, mods: Mods::default(),
        target: Some(t1), is_own_window: false,
    });
    let _ = step(&mut state, &a, status(true, XdndAction::Copy));
    let _ = step(&mut state, &a, status(true, XdndAction::Copy));
    let leave = step(&mut state, &a, Event::PointerMotion {
        root_x: 200, root_y: 200, timestamp: 8, mods: Mods::default(),
        target: None, is_own_window: false,
    });
    assert!(leave.contains(&Effect::ActionChanged { drag_id: 7, action: None }));
}
