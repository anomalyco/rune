use std::path::PathBuf;

use super::*;
use crate::drag_out::{DragImage, DragItem, DragOutcome};
use crate::machine::Seq;
use crate::platform::wayland::drag_source::icon::prepare_icon_with_viewport;
use crate::platform::wayland::drag_source::machine as src_machine;
use crate::platform::wayland::drag_source::mime::{
    DND_ACTION_COPY, DND_ACTION_MOVE, dnd_action_mask, offers_from_item,
};
use crate::platform::wayland::drop::machine::{
    self as drop_machine, DND_ACTION_ASK, Effect as DropEffect, Event as DropEvent, OfferSet,
    ReadOutcome, ReadPhase, SelectedAction, State as DropState, parse_uri_list,
};
use crate::window::FileStep;

#[test]
fn drag_serial_records_only_press_and_touch_down_on_overlay_surface() {
    let mut serial = DragSerial::default();
    assert_eq!(serial.get(), None);

    // Press outside overlay (e.g. outside-press catcher) is ignored.
    serial.step(DragSerialEvent::PointerButton { serial: 10, inside_overlay: false, pressed: true });
    assert_eq!(serial.get(), None);

    // Button release on overlay does not record a drag serial.
    serial.step(DragSerialEvent::PointerButton { serial: 11, inside_overlay: true, pressed: false });
    assert_eq!(serial.get(), None);

    // Pointer press inside overlay records its serial.
    serial.step(DragSerialEvent::PointerButton { serial: 42, inside_overlay: true, pressed: true });
    assert_eq!(serial.get(), Some(42));

    // Subsequent release does NOT clobber the recorded press serial.
    serial.step(DragSerialEvent::PointerButton { serial: 43, inside_overlay: true, pressed: false });
    assert_eq!(serial.get(), Some(42));

    // Touch down outside overlay does not clobber it either.
    serial.step(DragSerialEvent::TouchDown { serial: 50, inside_overlay: false });
    assert_eq!(serial.get(), Some(42));

    // Touch down inside overlay updates the drag serial.
    serial.step(DragSerialEvent::TouchDown { serial: 77, inside_overlay: true });
    assert_eq!(serial.get(), Some(77));

    // Reset clears the serial on teardown.
    serial.step(DragSerialEvent::Reset);
    assert_eq!(serial.get(), None);
}

#[test]
fn data_device_release_is_used_only_on_v2_and_above() {
    assert!(!uses_data_device_release(0));
    assert!(!uses_data_device_release(1), "wl_data_device v1 has no release request");
    assert!(uses_data_device_release(2));
    assert!(uses_data_device_release(3));
}

#[test]
fn enter_routing_distinguishes_foreign_rejected_and_accepted_surfaces() {
    // Foreign surface (another window/overlay/catcher) must never send accept(None).
    assert_eq!(classify_enter(false, true, false), EnterRouting::ForeignSurface);
    assert_eq!(classify_enter(false, false, false), EnterRouting::ForeignSurface);
    assert_eq!(classify_enter(false, true, true), EnterRouting::ForeignSurface);

    // Own surface with input disabled or muted self-drag rejects explicitly.
    assert_eq!(classify_enter(true, false, false), EnterRouting::RejectOwnSurface);
    assert_eq!(classify_enter(true, true, true), EnterRouting::RejectOwnSurface);

    // Own interactive surface without self-drag mute accepts eligible offers.
    assert_eq!(classify_enter(true, true, false), EnterRouting::AcceptOwnSurface);
}

#[test]
fn data_device_sync_creates_only_for_live_interactive_surface_with_seat_and_manager() {
    assert_eq!(sync_data_device(false, true, true, true, true), DataDeviceSync::Create);
    assert_eq!(sync_data_device(true, true, true, true, true), DataDeviceSync::Keep);

    // Missing any requirement prevents creation or triggers teardown.
    assert_eq!(sync_data_device(false, false, true, true, true), DataDeviceSync::Keep);
    assert_eq!(sync_data_device(false, true, false, true, true), DataDeviceSync::Keep);
    assert_eq!(sync_data_device(false, true, true, false, true), DataDeviceSync::Keep);
    assert_eq!(sync_data_device(false, true, true, true, false), DataDeviceSync::Keep);

    assert_eq!(sync_data_device(true, false, true, true, true), DataDeviceSync::Destroy);
    assert_eq!(sync_data_device(true, true, false, true, true), DataDeviceSync::Destroy);
    assert_eq!(sync_data_device(true, true, true, true, false), DataDeviceSync::Destroy);
}

#[test]
fn layer_shell_drop_filters_non_uri_offers_and_parses_local_file_uris() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = DropState::Idle;

    // Offer 1 carries an unsupported MIME -> rejected on enter.
    offers.insert(1, 3);
    offers.add_mime(1, "application/octet-stream");
    let info1 = offers.take(1);
    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Enter {
        serial: 100,
        surface: 10,
        target: Some(1),
        x: 12.0,
        y: 18.0,
        offer: info1,
    }).into_iter().collect();
    assert!(matches!(state, DropState::Rejected { offer: 1 }));
    assert!(effects.iter().any(|e| matches!(e, DropEffect::AcceptOffer { offer: 1, mime: None, .. })));
    assert!(effects.iter().any(|e| matches!(e, DropEffect::SetActions { offer: 1, actions: 0, preferred: 0 })));

    // Offer 2 carries text/uri-list -> accepted, read, hovered, moved, and dropped.
    offers.insert(2, 3);
    offers.add_mime(2, "text/plain");
    offers.add_mime(2, "text/uri-list");
    offers.set_action(2, SelectedAction::Copy);
    let info2 = offers.take(2);
    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Enter {
        serial: 101,
        surface: 10,
        target: Some(1),
        x: 20.0,
        y: 30.0,
        offer: info2,
    }).into_iter().collect();
    let attempt = effects.iter().find_map(|e| match e {
        DropEffect::StartRead { offer: 2, attempt, phase: ReadPhase::Enter, .. } => Some(*attempt),
        _ => None,
    }).expect("enter starts eager uri-list read");

    let payload = b"# comment\r\nfile:///tmp/hello%20world.png\r\nhttps://example.com/skip\r\nfile://localhost/tmp/doc.txt\r\n\0";
    assert_eq!(
        parse_uri_list(payload),
        vec![PathBuf::from("/tmp/hello world.png"), PathBuf::from("/tmp/doc.txt")],
    );

    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::ReadComplete {
        attempt,
        outcome: ReadOutcome::Bytes(payload.to_vec()),
    }).into_iter().collect();
    assert!(effects.iter().any(|e| matches!(
        e,
        DropEffect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::EnterWith { paths, at: (x, y), .. },
        } if *paths == vec![PathBuf::from("/tmp/hello world.png"), PathBuf::from("/tmp/doc.txt")]
            && (*x, *y) == (20.0, 30.0)
    )));

    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Motion { x: 45.0, y: 55.0 })
        .into_iter()
        .collect();
    assert!(effects.iter().any(|e| matches!(
        e,
        DropEffect::EnqueueStep { surface: 10, token: 1, step: FileStep::MoveWith { at: (x, y), .. } }
            if (*x, *y) == (45.0, 55.0)
    )));

    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Drop)
        .into_iter()
        .collect();
    assert!(effects.iter().any(|e| matches!(
        e,
        DropEffect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropWith { paths, at: (x, y), operation: Some(crate::DragOperation::Copy), .. },
        } if paths.len() == 2 && (*x, *y) == (45.0, 55.0)
    )));
    assert!(effects.iter().any(|e| matches!(e, DropEffect::FinishOffer(2))));
    assert!(effects.iter().any(|e| matches!(e, DropEffect::DestroyOffer(2))));
    assert_eq!(state, DropState::Idle);
}

#[test]
fn layer_shell_drop_rejects_ask_action_without_finishing_on_v3() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = DropState::Idle;

    offers.insert(9, 3);
    offers.add_mime(9, "text/uri-list");
    offers.set_action(9, SelectedAction::from_wayland_mask(DND_ACTION_ASK));
    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 5.0,
        y: 5.0,
        offer: offers.take(9),
    }).into_iter().collect();
    let attempt = effects.iter().find_map(|e| match e {
        DropEffect::StartRead { attempt, .. } => Some(*attempt),
        _ => None,
    }).unwrap();
    let _ = drop_machine::step(&mut seq, &mut state, DropEvent::ReadComplete {
        attempt,
        outcome: ReadOutcome::Bytes(b"file:///tmp/a.txt\r\n".to_vec()),
    });
    let effects: Vec<_> = drop_machine::step(&mut seq, &mut state, DropEvent::Drop)
        .into_iter()
        .collect();
    assert!(!effects.iter().any(|e| matches!(e, DropEffect::FinishOffer(_))));
    assert!(effects.iter().any(|e| matches!(
        e,
        DropEffect::EnqueueStep { step: FileStep::Leave, .. }
    )));
}

#[test]
fn layer_shell_drag_source_mutes_self_drop_unless_within_app_and_scales_icon_with_viewport() {
    let item = DragItem::new()
        .file("/tmp/clip.png")
        .allow_move()
        .image(DragImage::rgba(30, 15, &[255u8; 30 * 15 * 4]).unwrap());
    let offers = offers_from_item(&item);
    let mask = dnd_action_mask(item.operations());
    assert_eq!(mask, DND_ACTION_COPY | DND_ACTION_MOVE);
    assert!(offers.iter().any(|o| o.mime == "text/uri-list"));

    // Fractional scale (1.5x) icon uses wp_viewport logical destination (20x10).
    #[cfg(feature = "png")]
    {
        let icon = prepare_icon_with_viewport(
            item.drag_image().unwrap(),
            [0.0, 0.0, 100.0, 50.0],
            (50.0, 25.0),
            1.5,
            true,
        )
        .unwrap();
        assert_eq!(icon.buffer_scale, 1);
        assert_eq!(icon.viewport_size, Some((20, 10)));
        assert_eq!(icon.offset, (-10, -5));
    }
    #[cfg(not(feature = "png"))]
    {
        assert!(prepare_icon_with_viewport(
            item.drag_image().unwrap(),
            [0.0, 0.0, 100.0, 50.0],
            (50.0, 25.0),
            1.5,
            true,
        )
        .is_none());
    }

    let mut src = src_machine::State::Idle;
    let effects = src_machine::step(&mut src, src_machine::Event::Start {
        drag_id: 1,
        seat: 0,
        origin_surface: 10,
        serial: 42,
        version: 3,
        within_app: false,
        offers,
        actions_mask: mask,
        with_icon: true,
    });
    assert!(effects.iter().any(|e| matches!(
        e,
        src_machine::Effect::StartDrag { drag_id: 1, serial: 42, actions_mask: Some(m), with_icon: true, .. }
            if *m == (DND_ACTION_COPY | DND_ACTION_MOVE)
    )));
    assert_eq!(src.active_seat_within_app(), Some((0, false)));
    assert_eq!(classify_enter(true, true, true), EnterRouting::RejectOwnSurface);

    let _ = src_machine::step(&mut src, src_machine::Event::Action { drag_id: 1, mask: DND_ACTION_MOVE });
    let _ = src_machine::step(&mut src, src_machine::Event::DropPerformed { drag_id: 1 });
    let done_effects = src_machine::step(&mut src, src_machine::Event::Finished { drag_id: 1 });
    assert!(done_effects.iter().any(|e| matches!(
        e,
        src_machine::Effect::Complete { drag_id: 1, outcome: DragOutcome::Moved }
    )));
    assert_eq!(src, src_machine::State::Idle);
}