use std::path::PathBuf;

use super::machine::{Effect, Event, MAX_CONCURRENT_WRITERS, SourceAction, State, step};
use super::mime::{
    DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, MIME_PNG, MIME_TEXT_PLAIN,
    MIME_TEXT_UTF8, MIME_URI_LIST, assemble_offers, dnd_action_mask, encode_uri_list,
    offers_from_item, offers_from_item_with_portal,
};
use crate::drag_out::{DragItem, DragOperation, DragOperations, DragOutcome};

#[test]
fn uri_list_encodes_rfc2483_paths_and_roundtrips_through_drop_decoder() {
    let paths = vec![
        PathBuf::from("/home/user/My File #1?.txt"),
        PathBuf::from("/tmp/100%_done.png"),
        PathBuf::from("relative/ignored.txt"),
    ];
    let encoded = encode_uri_list(&paths);
    assert_eq!(
        std::str::from_utf8(&encoded).unwrap(),
        "file:///home/user/My%20File%20%231%3F.txt\r\nfile:///tmp/100%25_done.png\r\n"
    );
    let decoded = crate::platform::wayland::drop::uri::parse_uri_list(&encoded);
    assert_eq!(decoded, vec![paths[0].clone(), paths[1].clone()]);
}

#[test]
fn assemble_offers_preserves_custom_order_and_overrides_colliding_builtins() {
    let custom = [
        ("x-special/gnome-copied-files", b"copy\nsftp://host/file.txt".as_slice()),
        ("text/uri-list", b"sftp://host/file.txt\r\n".as_slice()),
        ("application/x-kde-cutselection", b"0".as_slice()),
    ];
    let paths = [PathBuf::from("/local/fallback.txt")];
    let offers = assemble_offers(custom, &paths, Some(b"PNGDATA"), Some("hello"));
    let mimes: Vec<&str> = offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        mimes,
        vec![
            "x-special/gnome-copied-files",
            "text/uri-list",
            "application/x-kde-cutselection",
            MIME_PNG,
            MIME_TEXT_UTF8,
            MIME_TEXT_PLAIN,
        ]
    );
    // Explicit custom text/uri-list wins over built-in paths encoding with no duplicates.
    assert_eq!(offers[1].bytes.as_ref(), b"sftp://host/file.txt\r\n");
    assert_eq!(offers[4].bytes.as_ref(), b"hello");
    assert_eq!(offers[5].bytes.as_ref(), b"hello");
}

#[test]
fn offers_from_drag_item_lets_custom_data_override_colliding_builtins_matching_macos_and_windows() {
    let item = DragItem::new()
        .file("/local/file.txt")
        .png(b"builtin-png".as_slice())
        .text("builtin-text")
        .data("x-special/gnome-copied-files", "copy
sftp://host/file.txt")
        .data("text/uri-list", "sftp://host/file.txt
")
        .data("image/png", b"override-png".as_slice())
        .data("text/plain;charset=utf-8", "override-utf8");
    let offers = offers_from_item(&item);
    let mimes: Vec<&str> = offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        mimes,
        vec![
            "x-special/gnome-copied-files",
            "text/uri-list",
            "image/png",
            "text/plain;charset=utf-8",
            "text/plain",
        ]
    );
    assert_eq!(offers[1].bytes.as_ref(), b"sftp://host/file.txt
");
    assert_eq!(offers[2].bytes.as_ref(), b"override-png");
    assert_eq!(offers[3].bytes.as_ref(), b"override-utf8");
    assert_eq!(offers[4].bytes.as_ref(), b"builtin-text");
}

#[test]
fn assemble_offers_falls_back_to_paths_for_text_when_plain_text_absent() {
    let paths = [PathBuf::from("/a/one.txt"), PathBuf::from("/b/two.txt")];
    let offers = assemble_offers([], &paths, None, None);
    assert_eq!(offers[0].mime, MIME_URI_LIST);
    assert_eq!(offers[1].mime, MIME_TEXT_UTF8);
    assert_eq!(offers[1].bytes.as_ref(), b"/a/one.txt\n/b/two.txt");
    assert_eq!(offers[2].mime, MIME_TEXT_PLAIN);
}

#[test]
fn dnd_action_mask_maps_copy_move_and_ask_ignoring_link() {
    assert_eq!(dnd_action_mask(DragOperations::NONE), DND_ACTION_NONE);
    assert_eq!(dnd_action_mask(DragOperations::COPY), DND_ACTION_COPY);
    assert_eq!(dnd_action_mask(DragOperations::MOVE), DND_ACTION_MOVE);
    assert_eq!(dnd_action_mask(DragOperations::ASK), DND_ACTION_ASK);
    assert_eq!(dnd_action_mask(DragOperations::LINK), DND_ACTION_NONE);
    assert_eq!(
        dnd_action_mask(DragOperations::COPY | DragOperations::MOVE),
        DND_ACTION_COPY | DND_ACTION_MOVE,
    );
    assert_eq!(
        dnd_action_mask(DragOperations::COPY | DragOperations::MOVE | DragOperations::LINK | DragOperations::ASK),
        DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
    );
    assert_eq!(SourceAction::from_wayland_mask(DND_ACTION_COPY), SourceAction::Copy);
    assert_eq!(SourceAction::from_wayland_mask(DND_ACTION_MOVE), SourceAction::Move);
    assert_eq!(SourceAction::from_wayland_mask(DND_ACTION_ASK), SourceAction::Ask);
    assert_eq!(SourceAction::from_wayland_mask(DND_ACTION_NONE), SourceAction::None);
    assert_eq!(
        SourceAction::Copy.finished_outcome(DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK),
        DragOutcome::Copied,
    );
    assert_eq!(
        SourceAction::Move.finished_outcome(DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK),
        DragOutcome::Moved,
    );
    assert_eq!(SourceAction::None.finished_outcome(DND_ACTION_COPY), DragOutcome::Copied);
    assert_eq!(
        SourceAction::None.finished_outcome(DND_ACTION_COPY | DND_ACTION_MOVE),
        DragOutcome::Copied,
    );
    assert_eq!(SourceAction::None.finished_outcome(DND_ACTION_MOVE), DragOutcome::MovedInferred);
    assert_eq!(SourceAction::None.finished_outcome(DND_ACTION_NONE), DragOutcome::Cancelled);
    assert_eq!(
        SourceAction::Ask.finished_outcome(DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK),
        DragOutcome::Copied,
    );
    assert_eq!(
        SourceAction::Ask.finished_outcome(DND_ACTION_MOVE | DND_ACTION_ASK),
        DragOutcome::MovedInferred,
    );
    assert_eq!(SourceAction::Ask.finished_outcome(DND_ACTION_ASK), DragOutcome::Cancelled);
}

#[test]
fn v3_drag_lifecycle_drop_send_and_finish_delivers_action_outcome() {
    let mut state = State::Idle;
    let offers = assemble_offers([], &[], None, Some("hi"));
    let effects = step(&mut state, Event::Start {
        drag_id: 1, seat: 7, origin_surface: 42, serial: 99, version: 3,
        within_app: false, offers, actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE, with_icon: true,
    });
    assert_eq!(state.active_seat_within_app(), Some((7, false)));
    assert!(matches!(&effects[0], Effect::StartDrag { actions_mask: Some(3), with_icon: true, .. }));
    assert_eq!(effects[1], Effect::Flush);

    assert!(step(&mut state, Event::Target { drag_id: 1, mime: Some(MIME_TEXT_UTF8.into()) }).is_empty());
    assert_eq!(step(&mut state, Event::Action { drag_id: 1, mask: DND_ACTION_MOVE }), [Effect::ActionChanged { drag_id: 1, action: Some(DragOperation::Move) }]);
    assert!(step(&mut state, Event::Action { drag_id: 1, mask: DND_ACTION_MOVE }).is_empty());
    assert!(step(&mut state, Event::DropPerformed { drag_id: 1 }).is_empty());
    assert!(matches!(state, State::Dropped(_)));

    // Send after DropPerformed still writes the payload.
    let send_fx = step(&mut state, Event::Send { drag_id: 1, mime: MIME_TEXT_UTF8.into(), fd_id: 10 });
    assert!(matches!(&send_fx[0], Effect::WritePipe { drag_id: 1, fd_id: 10, payload } if payload.as_bytes() == Some(b"hi".as_slice())));

    // Unknown MIME closes fd immediately.
    let unknown_fx = step(&mut state, Event::Send { drag_id: 1, mime: "application/unknown".into(), fd_id: 11 });
    assert_eq!(unknown_fx, vec![Effect::CloseFd { fd_id: 11 }]);

    // Finished delivers Moved and tears down once.
    let end_fx = step(&mut state, Event::Finished { drag_id: 1 });
    assert_eq!(
        end_fx,
        vec![
            Effect::CancelWriters { drag_id: 1 },
            Effect::DestroySource { drag_id: 1 },
            Effect::Complete { drag_id: 1, outcome: DragOutcome::Moved },
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
    // Duplicate Finished/Cancelled after Idle are ignored.
    assert!(step(&mut state, Event::Cancelled { drag_id: 1 }).is_empty());
}

#[test]
fn v1_v2_source_skips_set_actions_and_infers_outcome_on_cancelled() {
    let mut state = State::Idle;
    let offers = assemble_offers([], &[], None, Some("v2"));
    let effects = step(&mut state, Event::Start {
        drag_id: 2, seat: 1, origin_surface: 10, serial: 5, version: 2,
        within_app: true, offers, actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    assert!(matches!(&effects[0], Effect::StartDrag { actions_mask: None, .. }));
    let _ = step(&mut state, Event::Send { drag_id: 2, mime: MIME_TEXT_PLAIN.into(), fd_id: 1 });
    let end_fx = step(&mut state, Event::Cancelled { drag_id: 2 });
    assert!(end_fx.contains(&Effect::Complete { drag_id: 2, outcome: DragOutcome::Copied }));
}

#[test]
fn writer_cap_replacement_window_close_and_display_loss_cancel_cleanly() {
    let mut state = State::Idle;
    let offers = assemble_offers([], &[], None, Some("payload"));
    let _ = step(&mut state, Event::Start {
        drag_id: 10, seat: 1, origin_surface: 77, serial: 1, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    for i in 0..MAX_CONCURRENT_WRITERS {
        let fx = step(&mut state, Event::Send { drag_id: 10, mime: MIME_TEXT_PLAIN.into(), fd_id: i as u64 });
        assert!(matches!(fx.as_slice(), [Effect::WritePipe { .. }]));
    }
    // Exceeding MAX_CONCURRENT_WRITERS closes the excess fd immediately.
    let excess = step(&mut state, Event::Send { drag_id: 10, mime: MIME_TEXT_PLAIN.into(), fd_id: 999 });
    assert_eq!(excess, vec![Effect::CloseFd { fd_id: 999 }]);
    // Completing one writer frees a slot.
    assert!(step(&mut state, Event::WriterFinished { drag_id: 10 }).is_empty());
    let freed = step(&mut state, Event::Send { drag_id: 10, mime: MIME_TEXT_PLAIN.into(), fd_id: 1000 });
    assert!(matches!(freed.as_slice(), [Effect::WritePipe { fd_id: 1000, .. }]));

    // Starting a new drag cancels the active drag once before starting the new one.
    let replace_fx = step(&mut state, Event::Start {
        drag_id: 11, seat: 1, origin_surface: 77, serial: 2, version: 3,
        within_app: false, offers, actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    assert!(replace_fx.contains(&Effect::Complete { drag_id: 10, outcome: DragOutcome::Cancelled }));
    assert!(replace_fx.iter().any(|e| matches!(e, Effect::StartDrag { drag_id: 11, .. })));

    // Unrelated window close does not cancel drag 11.
    assert!(step(&mut state, Event::WindowClosed { surface: 999 }).is_empty());
    // Origin window close cancels drag 11 once.
    let close_fx = step(&mut state, Event::WindowClosed { surface: 77 });
    assert!(close_fx.contains(&Effect::Complete { drag_id: 11, outcome: DragOutcome::Cancelled }));
    assert_eq!(state, State::Idle);

    // DisplayLost cancels without flushing.
    let offers2 = assemble_offers([], &[], None, Some("lost"));
    let _ = step(&mut state, Event::Start {
        drag_id: 12, seat: 1, origin_surface: 77, serial: 3, version: 3,
        within_app: false, offers: offers2.clone(), actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    let lost_fx = step(&mut state, Event::DisplayLost);
    assert!(lost_fx.contains(&Effect::Complete { drag_id: 12, outcome: DragOutcome::Cancelled }));
    assert!(!lost_fx.contains(&Effect::Flush));
    assert_eq!(state, State::Idle);

    // Shutdown cancels and flushes cleanly.
    let _ = step(&mut state, Event::Start {
        drag_id: 13, seat: 1, origin_surface: 77, serial: 4, version: 3,
        within_app: false, offers: offers2, actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    let shut_fx = step(&mut state, Event::Shutdown);
    assert!(shut_fx.contains(&Effect::Complete { drag_id: 13, outcome: DragOutcome::Cancelled }));
    assert!(shut_fx.contains(&Effect::Flush));
    assert_eq!(state, State::Idle);
}

#[test]
fn compositor_event_order_variants_and_escape_after_hover_send_behave_per_protocol() {
    // 1. Action arrives before Target; target reads eagerly during hover; modifier flips Copy ->
    //    Move -> None (over non-accepting window) -> Copy before DropPerformed -> Send -> Finished.
    let mut state = State::Idle;
    let offers = assemble_offers([], &[], None, Some("data"));
    let _ = step(&mut state, Event::Start {
        drag_id: 20, seat: 1, origin_surface: 1, serial: 1, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE, with_icon: false,
    });
    assert_eq!(step(&mut state, Event::Action { drag_id: 20, mask: DND_ACTION_COPY }), [Effect::ActionChanged { drag_id: 20, action: Some(DragOperation::Copy) }]);
    assert!(step(&mut state, Event::Target { drag_id: 20, mime: Some(MIME_TEXT_UTF8.into()) }).is_empty());
    let hover_send = step(&mut state, Event::Send { drag_id: 20, mime: MIME_TEXT_UTF8.into(), fd_id: 1 });
    assert!(matches!(hover_send.as_slice(), [Effect::WritePipe { fd_id: 1, .. }]));
    assert!(step(&mut state, Event::WriterFinished { drag_id: 20 }).is_empty());
    assert_eq!(step(&mut state, Event::Action { drag_id: 20, mask: DND_ACTION_MOVE }), [Effect::ActionChanged { drag_id: 20, action: Some(DragOperation::Move) }]);
    assert!(step(&mut state, Event::Target { drag_id: 20, mime: None }).is_empty());
    assert_eq!(step(&mut state, Event::Action { drag_id: 20, mask: DND_ACTION_NONE }), [Effect::ActionChanged { drag_id: 20, action: None }]);
    assert!(step(&mut state, Event::Target { drag_id: 20, mime: Some(MIME_TEXT_UTF8.into()) }).is_empty());
    assert_eq!(step(&mut state, Event::Action { drag_id: 20, mask: DND_ACTION_COPY }), [Effect::ActionChanged { drag_id: 20, action: Some(DragOperation::Copy) }]);
    assert!(step(&mut state, Event::DropPerformed { drag_id: 20 }).is_empty());
    let end_fx = step(&mut state, Event::Finished { drag_id: 20 });
    assert!(end_fx.contains(&Effect::Complete { drag_id: 20, outcome: DragOutcome::Copied }));

    // 2. v3 hover-time Send followed by Escape/Cancelled MUST deliver Cancelled (not Copied).
    let _ = step(&mut state, Event::Start {
        drag_id: 21, seat: 1, origin_surface: 1, serial: 2, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 21, mask: DND_ACTION_COPY });
    let _ = step(&mut state, Event::Send { drag_id: 21, mime: MIME_TEXT_UTF8.into(), fd_id: 2 });
    let cancel_fx = step(&mut state, Event::Cancelled { drag_id: 21 });
    assert!(cancel_fx.contains(&Effect::Complete { drag_id: 21, outcome: DragOutcome::Cancelled }));

    // 3. v3 DropPerformed followed by target refusing (Cancelled instead of Finished) -> NotAccepted.
    let _ = step(&mut state, Event::Start {
        drag_id: 22, seat: 1, origin_surface: 1, serial: 3, version: 3,
        within_app: false, offers, actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 22, mask: DND_ACTION_COPY });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 22 });
    let drop_cancel_fx = step(&mut state, Event::Cancelled { drag_id: 22 });
    assert!(drop_cancel_fx.contains(&Effect::Complete { drag_id: 22, outcome: DragOutcome::NotAccepted }));
    assert_eq!(state, State::Idle);
}

#[test]
fn v3_dnd_finished_without_action_falls_back_safely_to_offered_action() {
    // Reproduces Hyprland <= v0.57.2, which emits target -> (optional send / dnd_drop_performed)
    // -> dnd_finished without ever sending wl_data_source.action.
    let offers = assemble_offers([], &[], None, Some("payload"));

    // 1. Copy-only drag with DropPerformed -> Finished (no Action event) => Copied.
    let mut state = State::Idle;
    let _ = step(&mut state, Event::Start {
        drag_id: 30, seat: 1, origin_surface: 1, serial: 1, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_COPY, with_icon: false,
    });
    let _ = step(&mut state, Event::Target { drag_id: 30, mime: Some(MIME_TEXT_UTF8.into()) });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 30 });
    let fx = step(&mut state, Event::Finished { drag_id: 30 });
    assert!(fx.contains(&Effect::Complete { drag_id: 30, outcome: DragOutcome::Copied }));
    assert_eq!(state, State::Idle);

    // 2. Copy | Move drag with Target -> Send -> Finished (no DropPerformed, no Action) => Copied
    //    (never falsely reports Moved on a Copy | Move drag).
    let _ = step(&mut state, Event::Start {
        drag_id: 31, seat: 1, origin_surface: 1, serial: 2, version: 3,
        within_app: false, offers: offers.clone(),
        actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE, with_icon: false,
    });
    let _ = step(&mut state, Event::Target { drag_id: 31, mime: Some(MIME_TEXT_UTF8.into()) });
    let _ = step(&mut state, Event::Send { drag_id: 31, mime: MIME_TEXT_UTF8.into(), fd_id: 1 });
    let fx = step(&mut state, Event::Finished { drag_id: 31 });
    assert!(fx.contains(&Effect::Complete { drag_id: 31, outcome: DragOutcome::Copied }));
    assert_eq!(state, State::Idle);

    // 3. Move-only drag without Action => Moved (single offered action).
    let _ = step(&mut state, Event::Start {
        drag_id: 32, seat: 1, origin_surface: 1, serial: 3, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_MOVE, with_icon: false,
    });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 32 });
    let fx = step(&mut state, Event::Finished { drag_id: 32 });
    assert!(fx.contains(&Effect::Complete { drag_id: 32, outcome: DragOutcome::MovedInferred }));
    assert_eq!(state, State::Idle);

    // 4. Drag offering neither Copy nor Move (e.g. Link-only on Wayland) without Action => Cancelled.
    let _ = step(&mut state, Event::Start {
        drag_id: 33, seat: 1, origin_surface: 1, serial: 4, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_NONE, with_icon: false,
    });
    let fx = step(&mut state, Event::Finished { drag_id: 33 });
    assert!(fx.contains(&Effect::Complete { drag_id: 33, outcome: DragOutcome::Cancelled }));
    assert_eq!(state, State::Idle);

    // 5. Explicit Cancelled without Action still reports Cancelled (not Copied).
    let _ = step(&mut state, Event::Start {
        drag_id: 34, seat: 1, origin_surface: 1, serial: 5, version: 3,
        within_app: false, offers: offers.clone(),
        actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE, with_icon: false,
    });
    let _ = step(&mut state, Event::Target { drag_id: 34, mime: Some(MIME_TEXT_UTF8.into()) });
    let _ = step(&mut state, Event::Send { drag_id: 34, mime: MIME_TEXT_UTF8.into(), fd_id: 2 });
    let fx = step(&mut state, Event::Cancelled { drag_id: 34 });
    assert!(fx.contains(&Effect::Complete { drag_id: 34, outcome: DragOutcome::Cancelled }));
    assert_eq!(state, State::Idle);

    // 6. Explicit Action(Move) on Copy | Move drag still reports Moved on Finished.
    let _ = step(&mut state, Event::Start {
        drag_id: 35, seat: 1, origin_surface: 1, serial: 6, version: 3,
        within_app: false, offers,
        actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 35, mask: DND_ACTION_MOVE });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 35 });
    let fx = step(&mut state, Event::Finished { drag_id: 35 });
    assert!(fx.contains(&Effect::Complete { drag_id: 35, outcome: DragOutcome::Moved }));
    assert_eq!(state, State::Idle);
}

#[test]
fn v3_ask_action_resolves_after_drop_performed_or_cancels_cleanly() {
    let offers = assemble_offers([], &[], None, Some("ask-payload"));
    let offered = DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK;

    // 1. Ask negotiated before drop -> DropPerformed -> target menu chooses Move -> Send -> Finished => Moved.
    let mut state = State::Idle;
    let start_fx = step(&mut state, Event::Start {
        drag_id: 40, seat: 1, origin_surface: 5, serial: 10, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: offered, with_icon: false,
    });
    assert!(matches!(&start_fx[0], Effect::StartDrag { actions_mask: Some(7), .. }));
    assert_eq!(step(&mut state, Event::Action { drag_id: 40, mask: DND_ACTION_ASK }), [Effect::ActionChanged { drag_id: 40, action: Some(DragOperation::Ask) }]);
    assert!(step(&mut state, Event::DropPerformed { drag_id: 40 }).is_empty());
    assert!(matches!(state, State::Dropped(ref s) if s.selected_action == SourceAction::Ask));
    assert_eq!(step(&mut state, Event::Action { drag_id: 40, mask: DND_ACTION_MOVE }), [Effect::ActionChanged { drag_id: 40, action: Some(DragOperation::Move) }]);
    let send_fx = step(&mut state, Event::Send { drag_id: 40, mime: MIME_TEXT_UTF8.into(), fd_id: 1 });
    assert!(matches!(send_fx.as_slice(), [Effect::WritePipe { fd_id: 1, .. }]));
    let end_fx = step(&mut state, Event::Finished { drag_id: 40 });
    assert!(end_fx.contains(&Effect::Complete { drag_id: 40, outcome: DragOutcome::Moved }));
    assert_eq!(state, State::Idle);

    // 2. Ask negotiated before drop -> DropPerformed -> target menu chooses Copy -> Finished => Copied.
    let _ = step(&mut state, Event::Start {
        drag_id: 41, seat: 1, origin_surface: 5, serial: 11, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: offered, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 41, mask: DND_ACTION_ASK });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 41 });
    let _ = step(&mut state, Event::Action { drag_id: 41, mask: DND_ACTION_COPY });
    let end_fx = step(&mut state, Event::Finished { drag_id: 41 });
    assert!(end_fx.contains(&Effect::Complete { drag_id: 41, outcome: DragOutcome::Copied }));
    assert_eq!(state, State::Idle);

    // 3. Ask negotiated before drop -> DropPerformed -> user cancels menu (Cancelled) => NotAccepted.
    let _ = step(&mut state, Event::Start {
        drag_id: 42, seat: 1, origin_surface: 5, serial: 12, version: 3,
        within_app: false, offers: offers.clone(), actions_mask: offered, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 42, mask: DND_ACTION_ASK });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 42 });
    let cancel_fx = step(&mut state, Event::Cancelled { drag_id: 42 });
    assert!(cancel_fx.contains(&Effect::Complete { drag_id: 42, outcome: DragOutcome::NotAccepted }));
    assert_eq!(state, State::Idle);

    // 4. Unresolved Ask when Finished arrives falls back safely to Copied when Copy was offered.
    let _ = step(&mut state, Event::Start {
        drag_id: 43, seat: 1, origin_surface: 5, serial: 13, version: 3,
        within_app: false, offers, actions_mask: offered, with_icon: false,
    });
    let _ = step(&mut state, Event::Action { drag_id: 43, mask: DND_ACTION_ASK });
    let _ = step(&mut state, Event::DropPerformed { drag_id: 43 });
    let fallback_fx = step(&mut state, Event::Finished { drag_id: 43 });
    assert!(fallback_fx.contains(&Effect::Complete { drag_id: 43, outcome: DragOutcome::Copied }));
    assert_eq!(state, State::Idle);
}

#[test]
fn report_done_delivers_outcome_and_catches_callback_panics() {
    use std::cell::Cell;
    use std::rc::Rc;

    let seen = Rc::new(Cell::new(None));
    let seen_cb = Rc::clone(&seen);
    super::report_done(Box::new(move |out| seen_cb.set(Some(out))), DragOutcome::Moved);
    assert_eq!(seen.get(), Some(DragOutcome::Moved));

    // A panicking user callback must be caught rather than unwinding through Wayland dispatch.
    super::report_done(Box::new(|_| panic!("user drag callback panic")), DragOutcome::Cancelled);
}

#[test]
fn v3_abort_after_drop_performed_still_reports_cancelled() {
    let offers = assemble_offers([], &[], None, Some("payload"));
    for (drag_id, ev) in [
        (50, Event::WindowClosed { surface: 5 }),
        (51, Event::DisplayLost),
        (52, Event::Shutdown),
    ] {
        let mut state = State::Idle;
        let _ = step(&mut state, Event::Start {
            drag_id, seat: 1, origin_surface: 5, serial: 1, version: 3,
            within_app: false, offers: offers.clone(), actions_mask: DND_ACTION_COPY, with_icon: false,
        });
        let _ = step(&mut state, Event::DropPerformed { drag_id });
        let fx = step(&mut state, ev);
        assert!(fx.contains(&Effect::Complete { drag_id, outcome: DragOutcome::Cancelled }));
        assert_eq!(state, State::Idle);
    }
}

#[test]
fn offers_from_item_formats_url_as_crlf_uri_list_with_plain_text_fallback() {
    let item = DragItem::new().url_with_title("https://example.com/docs?q=1", "Example Docs");
    let offers = offers_from_item(&item);
    let mimes: Vec<&str> = offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(mimes, vec![MIME_URI_LIST, MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);
    assert_eq!(offers[0].bytes.as_ref(), b"https://example.com/docs?q=1\r\n");
    assert_eq!(offers[1].bytes.as_ref(), b"https://example.com/docs?q=1");
    assert_eq!(offers[2].bytes.as_ref(), b"https://example.com/docs?q=1");

    // Explicit plain text wins over the URL fallback while keeping text/uri-list intact.
    let custom_text = DragItem::new()
        .url("https://example.com/guide")
        .text("Guide");
    let custom_offers = offers_from_item(&custom_text);
    assert_eq!(custom_offers[0].mime, MIME_URI_LIST);
    assert_eq!(custom_offers[0].bytes.as_ref(), b"https://example.com/guide\r\n");
    assert_eq!(custom_offers[1].bytes.as_ref(), b"Guide");
    assert_eq!(custom_offers[2].bytes.as_ref(), b"Guide");

    // Explicit custom text/uri-list takes precedence without emitting duplicates.
    let overridden = DragItem::new()
        .url("https://example.com/default")
        .data(MIME_URI_LIST, "https://example.com/override\r\n");
    let overridden_offers = offers_from_item(&overridden);
    assert_eq!(
        overridden_offers.iter().filter(|o| o.mime == MIME_URI_LIST).count(),
        1,
    );
    assert_eq!(overridden_offers[0].bytes.as_ref(), b"https://example.com/override\r\n");
}

#[test]
fn offers_from_item_files_only_omits_path_text_but_keeps_explicit_payloads() {
    let default_item = DragItem::new().file("/tmp/report.pdf");
    let default_mimes: Vec<String> = offers_from_item_with_portal(&default_item, false)
        .into_iter()
        .map(|o| o.mime)
        .collect();
    assert_eq!(default_mimes, [MIME_URI_LIST, MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);

    let only = DragItem::new()
        .file("/tmp/report.pdf")
        .file("/tmp/other.pdf")
        .files_only();
    let only_offers = offers_from_item_with_portal(&only, false);
    let only_mimes: Vec<&str> = only_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(only_mimes, [MIME_URI_LIST]);

    let explicit = DragItem::new()
        .file("/tmp/report.pdf")
        .files_only()
        .text("report.pdf")
        .png(b"PNG".as_slice())
        .data("application/x-rune-files-only", b"ok".as_slice());
    let explicit_offers = offers_from_item_with_portal(&explicit, false);
    let explicit_mimes: Vec<&str> = explicit_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        explicit_mimes,
        ["application/x-rune-files-only", MIME_URI_LIST, MIME_PNG, MIME_TEXT_UTF8, MIME_TEXT_PLAIN],
    );
    assert_eq!(explicit_offers[3].bytes.as_ref(), b"report.pdf");
    assert_eq!(explicit_offers[4].bytes.as_ref(), b"report.pdf");

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mixed = DragItem::new()
            .file("/tmp/report.pdf")
            .promise_bytes("extra.txt", || Ok(b"hi".to_vec()))
            .files_only();
        let mixed_offers = offers_from_item_with_portal(&mixed, false);
        let mixed_mimes: Vec<&str> = mixed_offers.iter().map(|o| o.mime.as_str()).collect();
        assert_eq!(mixed_mimes, [MIME_URI_LIST]);
    }
}

#[test]
fn lazy_custom_mime_advertises_both_runs_only_requested_repeats_and_flags_failures() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let uri_calls = Arc::new(AtomicUsize::new(0));
    let gnome_calls = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&uri_calls);
    let g = Arc::clone(&gnome_calls);
    let item = DragItem::new()
        .data_lazy(MIME_URI_LIST, move |out| {
            let n = u.fetch_add(1, Ordering::SeqCst) + 1;
            write!(out, "file:///tmp/{n}\r\n")
        })
        .data_lazy("x-special/gnome-copied-files", move |out| {
            g.fetch_add(1, Ordering::SeqCst);
            out.write_all(b"copy\nfile:///tmp/1")
        })
        .data("application/x-kde-cutselection", b"0".as_slice());

    // Cancel before any read: neither producer runs.
    let offers = offers_from_item_with_portal(&item, false);
    let mut state = State::Idle;
    let start_fx = step(
        &mut state,
        Event::Start {
            drag_id: 1,
            seat: 1,
            origin_surface: 10,
            serial: 7,
            version: 3,
            within_app: false,
            offers: offers.clone(),
            actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE,
            with_icon: false,
        },
    );
    assert!(matches!(
        &start_fx[0],
        Effect::StartDrag { mimes, .. }
            if mimes == &[MIME_URI_LIST, "x-special/gnome-copied-files", "application/x-kde-cutselection"]
    ));
    let cancel_fx = step(&mut state, Event::Cancelled { drag_id: 1 });
    assert!(cancel_fx.contains(&Effect::Complete { drag_id: 1, outcome: DragOutcome::Cancelled }));
    assert_eq!(uri_calls.load(Ordering::SeqCst), 0);
    assert_eq!(gnome_calls.load(Ordering::SeqCst), 0);

    // Hover request followed by drop request re-invokes only the requested producer.
    drop(step(
        &mut state,
        Event::Start {
            drag_id: 2,
            seat: 1,
            origin_surface: 10,
            serial: 8,
            version: 3,
            within_app: false,
            offers: offers.clone(),
            actions_mask: DND_ACTION_COPY | DND_ACTION_MOVE,
            with_icon: false,
        },
    ));
    let hover_fx = step(&mut state, Event::Send { drag_id: 2, mime: MIME_URI_LIST.into(), fd_id: 1 });
    let Effect::WritePipe { payload: hover_payload, .. } = &hover_fx[0] else {
        panic!("expected WritePipe, got {hover_fx:?}");
    };
    assert_eq!(hover_payload.as_bytes(), None);
    assert_eq!(hover_payload.resolve().as_deref(), Some(b"file:///tmp/1\r\n".as_slice()));
    assert!(step(&mut state, Event::WriterFinished { drag_id: 2 }).is_empty());

    drop(step(&mut state, Event::Action { drag_id: 2, mask: DND_ACTION_MOVE }));
    drop(step(&mut state, Event::DropPerformed { drag_id: 2 }));
    let drop_fx = step(&mut state, Event::Send { drag_id: 2, mime: MIME_URI_LIST.into(), fd_id: 2 });
    let Effect::WritePipe { payload: drop_payload, .. } = &drop_fx[0] else {
        panic!("expected WritePipe, got {drop_fx:?}");
    };
    assert_eq!(drop_payload.resolve().as_deref(), Some(b"file:///tmp/2\r\n".as_slice()));
    assert_eq!(uri_calls.load(Ordering::SeqCst), 2);
    assert_eq!(gnome_calls.load(Ordering::SeqCst), 0);

    // A failed writer downgrades `dnd_finished` to `Cancelled` so callers never delete originals.
    assert!(step(&mut state, Event::WriterFailed { drag_id: 2 }).is_empty());
    let fin_fx = step(&mut state, Event::Finished { drag_id: 2 });
    assert!(fin_fx.contains(&Effect::Complete { drag_id: 2, outcome: DragOutcome::Cancelled }));

    // v1/v2 `cancelled` after a failed send also reports `Cancelled` instead of `Copied`.
    drop(step(
        &mut state,
        Event::Start {
            drag_id: 3,
            seat: 1,
            origin_surface: 10,
            serial: 9,
            version: 2,
            within_app: false,
            offers,
            actions_mask: DND_ACTION_COPY,
            with_icon: false,
        },
    ));
    drop(step(&mut state, Event::Send { drag_id: 3, mime: MIME_URI_LIST.into(), fd_id: 3 }));
    drop(step(&mut state, Event::WriterFailed { drag_id: 3 }));
    let v2_fx = step(&mut state, Event::Cancelled { drag_id: 3 });
    assert!(v2_fx.contains(&Effect::Complete { drag_id: 3, outcome: DragOutcome::Cancelled }));
}

#[cfg(unix)]
#[test]
fn offered_stream_spawn_writer_reports_failure_and_ignores_peer_disconnect() {
    use rune_transfer::drag_out::LazyDragData;
    use rune_transfer::pipe::ReadOutcome;
    use rune_transfer::pipe::unix::{CancelToken, make_pipe, read_fd_bounded};
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    // Reader disconnect mid-transfer is not flagged as a producer failure.
    let errs = Arc::new(AtomicUsize::new(0));
    let e = Arc::clone(&errs);
    let item = DragItem::new().lazy_data(
        MIME_URI_LIST,
        LazyDragData::new(|out| {
            let block = vec![b'a'; 64 * 1024];
            for _ in 0..16 {
                out.write_all(&block)?;
            }
            Ok(())
        })
        .on_error(move |_| {
            e.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let payload = offers_from_item_with_portal(&item, false)[0].to_payload();
    let (read_fd, write_fd) = make_pipe().expect("pipe");
    drop(read_fd);
    let (tx, rx) = mpsc::channel();
    let writer = payload
        .spawn_writer("test-wl-disc", write_fd, move |failed| { tx.send(failed).ok(); }, || {})
        .expect("spawn");
    assert!(!rx.recv_timeout(Duration::from_secs(2)).expect("finished"));
    writer.join();
    assert_eq!(errs.load(Ordering::SeqCst), 0);

    // Producer failure invokes `on_error` and reports `failed = true` before peer sees EOF.
    let e = Arc::clone(&errs);
    let bad = DragItem::new().lazy_data(
        MIME_URI_LIST,
        LazyDragData::new(|_| Err(io::Error::other("serialize failed"))).on_error(move |_| {
            e.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let payload = offers_from_item_with_portal(&bad, false)[0].to_payload();
    let (read_fd, write_fd) = make_pipe().expect("pipe");
    let (tx, rx) = mpsc::channel();
    let writer = payload
        .spawn_writer("test-wl-fail", write_fd, move |failed| { tx.send(failed).ok(); }, || {})
        .expect("spawn");
    let cancel = CancelToken::new().expect("cancel");
    assert_eq!(
        read_fd_bounded(read_fd, &cancel, 1024, Duration::from_secs(2)),
        Some(ReadOutcome::Bytes(Vec::new()))
    );
    assert_eq!(rx.try_recv(), Ok(true), "failure must be sent before pipe EOF");
    writer.join();
    assert_eq!(errs.load(Ordering::SeqCst), 1);
}