use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use rune_wayland::Connection;
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::dnd_tests::{DndWire, WireLog, fixed_u32, placement, spawn_dnd_compositor};
use super::{Input, LayerSurface};
use crate::platform::wayland::drop::wire::app_drag::{
    install_for_display_surface, pump_display, take_file_steps_for_display,
};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg};
use crate::window::FileStep;
use crate::{DragOperation, DragOperations, DropFeedback, OverlayInput, OverlayOptions};

fn send_uri_enter(
    tx: &mut UnixStream,
    dev_id: u32,
    surface_id: u32,
    offer: u32,
    serial: u32,
    x: f32,
    y: f32,
) {
    let copy_move = 1u32 | 2u32;
    send_msg(tx, dev_id, 0, &offer.to_ne_bytes()).unwrap(); // data_offer
    let mut mime = Vec::new();
    push_str(&mut mime, "text/uri-list");
    send_msg(tx, offer, 0, &mime).unwrap(); // offer
    send_msg(tx, offer, 1, &copy_move.to_ne_bytes()).unwrap(); // source_actions(Copy|Move)
    send_msg(tx, offer, 2, &1u32.to_ne_bytes()).unwrap(); // action(Copy)
    let mut enter = Vec::new();
    push_u32(&mut enter, serial);
    push_u32(&mut enter, surface_id);
    push_u32(&mut enter, fixed_u32(x));
    push_u32(&mut enter, fixed_u32(y));
    push_u32(&mut enter, offer);
    send_msg(tx, dev_id, 1, &enter).unwrap(); // enter
}

fn arm_move_hover(
    conn: &Connection,
    tx: &mut UnixStream,
    log: &WireLog,
    dev_id: u32,
    surface_id: u32,
    offer: u32,
    serial: u32,
    expected_path: &str,
    mut pump_sibling: impl FnMut(),
    target: &mut LayerSurface,
) {
    send_uri_enter(tx, dev_id, surface_id, offer, serial, 12.0, 24.0);
    host_read_once(conn);
    pump_sibling();
    log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferReceive { offer_id, .. } if *offer_id == offer))
    });
    let expected = vec![PathBuf::from(expected_path)];
    let mut got_enter = false;
    for _ in 0..40 {
        pump_sibling();
        if target.has_pending_events()
            && target.dispatch().input.iter().any(|i| {
                matches!(i, Input::FileDrop(FileStep::EnterWith { paths, .. }) if *paths == expected)
            })
        {
            got_enter = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        got_enter,
        "target overlay must receive EnterWith for offer {offer:#x}"
    );

    let fb = DropFeedback::move_files().accepts(DragOperations::COPY | DragOperations::MOVE);
    target.set_drop_feedback(Some(&fb));
    log.wait_for(|s| {
        s.events.iter().any(|e| {
            matches!(
                e,
                DndWire::OfferSetActions { offer_id, actions: 3, preferred: 2 } if *offer_id == offer
            )
        })
    });

    send_msg(tx, offer, 2, &2u32.to_ne_bytes()).unwrap(); // action(Move)
    host_read_once(conn);
    pump_sibling();
    assert!(target.has_pending_events());
    let changes = target.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::MoveWith {
            operation: Some(DragOperation::Move),
            ..
        })
    )));
}

#[test]
fn layer_shell_move_finish_waits_for_target_delivery_and_cancels_on_close_or_disable() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) =
        spawn_dnd_compositor(server, 3, Some(b"file:///tmp/move.png\r\n".to_vec()));
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions {
        input: OverlayInput::All,
        ..Default::default()
    };
    let mut first =
        LayerSurface::new(display, "dnd-first", placement(), true, &opts, None, false).unwrap();
    let mut second =
        LayerSurface::new(display, "dnd-second", placement(), true, &opts, None, false).unwrap();

    let mut q = conn.new_event_queue::<()>();
    q.roundtrip(&mut ()).ok();
    let (dev_id, second_surface_id) = {
        let s = log.shared.lock().unwrap();
        (s.data_device_id, s.surface_ids[1])
    };
    let _ = first.dispatch();
    let _ = second.dispatch();

    // 1. Sibling pumping a Move drop queues it for `second` without calling finish() or destroy()
    // until `second` actually consumes the queued drop.
    let offer_deliver = 0xff00_0000u32;
    arm_move_hover(
        &conn,
        &mut tx,
        &log,
        dev_id,
        second_surface_id,
        offer_deliver,
        10,
        "/tmp/move.png",
        || {
            assert!(
                !first
                    .dispatch()
                    .input
                    .iter()
                    .any(|i| matches!(i, Input::FileDrop(_)))
            )
        },
        &mut second,
    );
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    assert!(
        !first
            .dispatch()
            .input
            .iter()
            .any(|i| matches!(i, Input::FileDrop(_)))
    );
    assert!(second.has_pending_events());
    q.roundtrip(&mut ()).ok();
    {
        let events = &log.shared.lock().unwrap().events;
        assert!(
            !events.iter().any(
                |e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_deliver)
            ),
            "sibling pump must not call wl_data_offer.finish before target consumes drop: {events:?}",
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_deliver)
            ),
            "offer must stay alive until target consumes drop: {events:?}",
        );
    }
    let changes = second.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::DropWith { paths, operation: Some(DragOperation::Move), .. })
            if *paths == vec![PathBuf::from("/tmp/move.png")]
    )));
    let events = log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_deliver))
            && s.events.iter().any(
                |e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_deliver),
            )
    });
    let finish_idx = events
        .iter()
        .position(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_deliver))
        .unwrap();
    let destroy_idx = events
        .iter()
        .position(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_deliver))
        .unwrap();
    assert!(finish_idx < destroy_idx, "finish must precede destroy");

    // 2. Closing `second` before it consumes a queued Move drop destroys the offer without finish().
    let offer_close = 0xff00_0001u32;
    arm_move_hover(
        &conn,
        &mut tx,
        &log,
        dev_id,
        second_surface_id,
        offer_close,
        20,
        "/tmp/move.png",
        || {
            assert!(
                !first
                    .dispatch()
                    .input
                    .iter()
                    .any(|i| matches!(i, Input::FileDrop(_)))
            )
        },
        &mut second,
    );
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    assert!(
        !first
            .dispatch()
            .input
            .iter()
            .any(|i| matches!(i, Input::FileDrop(_)))
    );
    assert!(second.has_pending_events());
    q.roundtrip(&mut ()).ok();
    assert!(
        !log.shared
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_close))
    );
    drop(second);
    let events = log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_close))
    });
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_close)),
        "closing target before drop delivery must cancel without finish(): {events:?}",
    );

    // 3. Disabling pointer input before consuming a queued Move drop also destroys without finish().
    let mut third =
        LayerSurface::new(display, "dnd-third", placement(), true, &opts, None, false).unwrap();
    log.wait_for(|s| s.surface_ids.len() >= 3);
    let third_surface_id = log.shared.lock().unwrap().surface_ids[2];
    let _ = third.dispatch();
    let offer_disable = 0xff00_0002u32;
    arm_move_hover(
        &conn,
        &mut tx,
        &log,
        dev_id,
        third_surface_id,
        offer_disable,
        30,
        "/tmp/move.png",
        || {
            assert!(
                !first
                    .dispatch()
                    .input
                    .iter()
                    .any(|i| matches!(i, Input::FileDrop(_)))
            )
        },
        &mut third,
    );
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    assert!(
        !first
            .dispatch()
            .input
            .iter()
            .any(|i| matches!(i, Input::FileDrop(_)))
    );
    assert!(third.has_pending_events());
    q.roundtrip(&mut ()).ok();
    assert!(
        !log.shared
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_disable))
    );
    third.set_input(OverlayInput::None);
    let events = log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_disable))
    });
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_disable)),
        "disabling target pointer input before drop delivery must cancel without finish(): {events:?}",
    );

    drop(third);
    drop(first);
    drop(q);
    drop(conn);
    drop(tx);
    handle.join().ok();
}

#[test]
fn layer_shell_shares_data_device_and_routing_with_regular_window_controller() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) =
        spawn_dnd_compositor(server, 3, Some(b"file:///tmp/shared.png\r\n".to_vec()));
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display_ptr = conn.backend().display_ptr() as usize;
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));

    // Create a real passive wl_surface and register it through the regular-window controller first,
    // reproducing Hyprland/KWin where the regular window binds the client's first wl_data_device.
    let passive_opts = OverlayOptions {
        input: OverlayInput::None,
        ..Default::default()
    };
    let win_surface = LayerSurface::new(
        display,
        "dnd-win",
        placement(),
        false,
        &passive_opts,
        None,
        false,
    )
    .unwrap();
    log.wait_for(|s| !s.surface_ids.is_empty());
    let win_surface_id = log.shared.lock().unwrap().surface_ids[0];
    let win_target = install_for_display_surface(display_ptr, win_surface_id, Arc::new(|| {}))
        .expect("regular window drop target");

    let opts = OverlayOptions {
        input: OverlayInput::All,
        ..Default::default()
    };
    let mut overlay = LayerSurface::new(
        display,
        "dnd-overlay",
        placement(),
        true,
        &opts,
        None,
        false,
    )
    .unwrap();
    let mut q = conn.new_event_queue::<()>();
    q.roundtrip(&mut ()).ok();
    let (dev_id, overlay_surface_id, get_device_count) = {
        let s = log.shared.lock().unwrap();
        let count = s
            .events
            .iter()
            .filter(|e| matches!(e, DndWire::GetDataDevice { .. }))
            .count();
        (s.data_device_id, s.surface_ids[1], count)
    };
    assert_ne!(dev_id, 0);
    assert_eq!(
        get_device_count, 1,
        "regular window and overlay must share one wl_data_device"
    );
    let _ = overlay.dispatch();

    // Drag onto the overlay arrives on the single shared device bound by the regular window.
    let offer_overlay = 0xff00_0000u32;
    arm_move_hover(
        &conn,
        &mut tx,
        &log,
        dev_id,
        overlay_surface_id,
        offer_overlay,
        40,
        "/tmp/shared.png",
        || {
            assert!(!pump_display(display_ptr));
            assert!(take_file_steps_for_display(display_ptr, win_surface_id).is_empty());
        },
        &mut overlay,
    );
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    assert!(!pump_display(display_ptr));
    assert!(take_file_steps_for_display(display_ptr, win_surface_id).is_empty());
    assert!(overlay.has_pending_events());
    q.roundtrip(&mut ()).ok();
    assert!(
        !log.shared
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_overlay)),
        "regular window pump must not finish overlay's Move drop early",
    );
    let changes = overlay.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::DropWith { paths, operation: Some(DragOperation::Move), .. })
            if *paths == vec![PathBuf::from("/tmp/shared.png")]
    )));
    log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer_overlay))
            && s.events.iter().any(
                |e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer_overlay),
            )
    });

    // Drag onto the regular window on the same device still delivers only to the regular window.
    let offer_win = 0xff00_0001u32;
    send_uri_enter(&mut tx, dev_id, win_surface_id, offer_win, 50, 8.0, 9.0);
    host_read_once(&conn);
    assert!(
        !overlay
            .dispatch()
            .input
            .iter()
            .any(|i| matches!(i, Input::FileDrop(_)))
    );
    log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::OfferReceive { offer_id, .. } if *offer_id == offer_win))
    });
    let mut got_win_enter = false;
    for _ in 0..40 {
        assert!(
            !overlay
                .dispatch()
                .input
                .iter()
                .any(|i| matches!(i, Input::FileDrop(_)))
        );
        let steps = take_file_steps_for_display(display_ptr, win_surface_id);
        if steps.iter().any(|s| {
            matches!(s, FileStep::EnterWith { paths, .. } if *paths == vec![PathBuf::from("/tmp/shared.png")])
        }) {
            got_win_enter = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        got_win_enter,
        "regular window must still receive EnterWith on shared device"
    );

    // Closing the overlay keeps the shared device alive while the regular window remains open.
    drop(overlay);
    q.roundtrip(&mut ()).ok();
    assert!(
        !log.shared
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|e| matches!(e, DndWire::DataDeviceRelease { .. }))
    );

    drop(win_target);
    log.wait_for(|s| {
        s.events
            .iter()
            .any(|e| matches!(e, DndWire::DataDeviceRelease { device_id } if *device_id == dev_id))
    });

    drop(q);
    drop(win_surface);
    drop(conn);
    drop(tx);
    handle.join().ok();
}
