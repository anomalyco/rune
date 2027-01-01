use std::path::PathBuf;
use std::sync::Arc;

use super::icon::{VisualCandidate, choose_drag_visual, prepare_x11_icon, rgba_to_premultiplied_bgra};
use super::machine::{
    ASK_FINISH_TIMEOUT, DROP_FINISH_TIMEOUT, Effect, Event, MAX_CONCURRENT_INCR,
    STATUS_BEFORE_DROP_TIMEOUT, STATUS_TIMEOUT, State, TargetInfo, X11_ATOM_TYPE,
    X11_INTEGER_TYPE, step,
};
use super::protocol::{
    TARGET_UTF8_STRING, XDND_VERSION, XdndAction, XdndAtoms, decode_enter_flags, decode_finished,
    decode_position_coords, decode_status, encode_drop, encode_enter, encode_leave, encode_position,
    parse_xdnd_aware_version, point_in_rect, x11_offers_from_item,
};
use crate::Mods;
use crate::drag_out::{DragImage, DragItem, DragOperations, DragOutcome};
use crate::platform::wayland::drag_source::mime::{
    MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, encode_uri_list,
};
use crate::platform::wayland::drop::uri::parse_uri_list;

fn test_atoms() -> XdndAtoms {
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

const ATOM_URI_LIST: u32 = 400;
const ATOM_TEXT_UTF8: u32 = 401;
const ATOM_CUSTOM: u32 = 402;
const ATOM_PNG: u32 = 403;

fn target(window: u32) -> TargetInfo {
    TargetInfo { window, proxy: window, version: XDND_VERSION }
}

#[test]
fn xdnd_enter_position_status_drop_leave_finished_wire_encoding_roundtrips() {
    let atoms = test_atoms();

    // XdndAware version parsing clamps above v5 and rejects v0 / empty.
    assert_eq!(parse_xdnd_aware_version(&[]), None);
    assert_eq!(parse_xdnd_aware_version(&[0]), None);
    assert_eq!(parse_xdnd_aware_version(&[3]), Some(3));
    assert_eq!(parse_xdnd_aware_version(&[5]), Some(5));
    assert_eq!(parse_xdnd_aware_version(&[9]), Some(5));

    // XdndEnter <= 3 types clears bit 0 and packs atoms directly into l[2..5].
    let enter3 = encode_enter(77, 5, &[ATOM_URI_LIST, ATOM_TEXT_UTF8]);
    assert_eq!(enter3[0], 77);
    assert_eq!(decode_enter_flags(enter3[1]), (5, false));
    assert_eq!(&enter3[2..5], &[ATOM_URI_LIST, ATOM_TEXT_UTF8, 0]);

    // XdndEnter > 3 types sets bit 0 (XdndTypeList) and still fills l[2..5] with the first 3.
    let enter4 = encode_enter(77, 4, &[ATOM_URI_LIST, ATOM_TEXT_UTF8, ATOM_CUSTOM, ATOM_PNG]);
    assert_eq!(decode_enter_flags(enter4[1]), (4, true));
    assert_eq!(&enter4[2..5], &[ATOM_URI_LIST, ATOM_TEXT_UTF8, ATOM_CUSTOM]);

    // XdndPosition packs root (x, y) into l[2], timestamp into l[3], action into l[4].
    let pos = encode_position(77, 1920, 1080, 9999, atoms.action_move);
    assert_eq!(pos[0], 77);
    assert_eq!(pos[1], 0);
    assert_eq!(decode_position_coords(pos[2]), (1920, 1080));
    assert_eq!(pos[3], 9999);
    assert_eq!(pos[4], atoms.action_move);

    // XdndStatus decodes accepted, want_position, suppression rectangle, and action atom.
    let rect_xy = (100u32 << 16) | 200u32;
    let rect_wh = (320u32 << 16) | 240u32;
    let status = decode_status([55, 0b01, rect_xy, rect_wh, atoms.action_link], &atoms);
    assert_eq!(status.target, 55);
    assert!(status.accepted);
    assert!(!status.want_position);
    assert_eq!(status.suppress_rect, Some([100, 200, 320, 240]));
    assert_eq!(status.action, XdndAction::Link);
    assert!(point_in_rect(100, 200, [100, 200, 320, 240]));
    assert!(point_in_rect(419, 439, [100, 200, 320, 240]));
    assert!(!point_in_rect(420, 200, [100, 200, 320, 240]));

    // want_position == true suppresses rect caching; rejected status clears action.
    let want_pos = decode_status([55, 0b11, rect_xy, rect_wh, atoms.action_copy], &atoms);
    assert!(want_pos.want_position);
    assert_eq!(want_pos.suppress_rect, None);
    let rejected = decode_status([55, 0, rect_xy, rect_wh, atoms.action_copy], &atoms);
    assert!(!rejected.accepted);
    assert_eq!(rejected.action, XdndAction::None);

    // XdndLeave and XdndDrop wire layouts.
    assert_eq!(encode_leave(77), [77, 0, 0, 0, 0]);
    assert_eq!(encode_drop(77, 4242), [77, 0, 4242, 0, 0]);

    // XdndFinished v5 accepted + action, v5 rejected, and v4 compatibility.
    let fin_ok = decode_finished([55, 1, atoms.action_move, 0, 0], 5, &atoms);
    assert_eq!((fin_ok.target, fin_ok.accepted, fin_ok.action), (55, true, XdndAction::Move));
    let fin_rej = decode_finished([55, 0, atoms.action_copy, 0, 0], 5, &atoms);
    assert_eq!((fin_rej.target, fin_rej.accepted, fin_rej.action), (55, false, XdndAction::None));
    let fin_v4 = decode_finished([55, 0, 0, 0, 0], 4, &atoms);
    assert_eq!((fin_v4.target, fin_v4.accepted, fin_v4.action), (55, true, XdndAction::None));
}

#[test]
fn action_atoms_modifiers_action_list_and_finished_outcomes_map_cleanly() {
    let atoms = test_atoms();

    // Roundtrip all action atoms.
    for action in [
        XdndAction::None,
        XdndAction::Copy,
        XdndAction::Move,
        XdndAction::Link,
        XdndAction::Ask,
        XdndAction::Private,
    ] {
        assert_eq!(XdndAction::from_atom(action.to_atom(&atoms), &atoms), action);
    }
    assert_eq!(XdndAction::from_atom(9999, &atoms), XdndAction::None);

    // Modifier resolution across Copy | Move | Link.
    let all = DragOperations::ALL;
    assert_eq!(XdndAction::resolve_for_mods(all, Mods::default()), XdndAction::Copy);
    assert_eq!(XdndAction::resolve_for_mods(all, Mods { shift: true, ..Mods::default() }), XdndAction::Move);
    assert_eq!(XdndAction::resolve_for_mods(all, Mods { ctrl: true, ..Mods::default() }), XdndAction::Copy);
    assert_eq!(XdndAction::resolve_for_mods(all, Mods { alt: true, ..Mods::default() }), XdndAction::Link);
    assert_eq!(
        XdndAction::resolve_for_mods(all, Mods { ctrl: true, shift: true, ..Mods::default() }),
        XdndAction::Link,
    );
    assert_eq!(XdndAction::resolve_for_mods(DragOperations::ASK, Mods::default()), XdndAction::Ask);

    // XdndActionList / XdndActionDescription for explicit Copy|Move and Ask-only.
    let (cm_atoms, cm_desc) = XdndAction::action_list(DragOperations::COPY | DragOperations::MOVE, &atoms);
    assert_eq!(cm_atoms, vec![atoms.action_copy, atoms.action_move]);
    assert_eq!(cm_desc, b"Copy\0Move\0");
    let (ask_atoms, ask_desc) = XdndAction::action_list(DragOperations::ASK, &atoms);
    assert_eq!(ask_atoms, vec![atoms.action_copy, atoms.action_move, atoms.action_link]);
    assert_eq!(ask_desc, b"Copy\0Move\0Link\0");

    // Finished outcomes: v5 explicit Copy/Move/Link, v5 rejected, v4 status fallback, and
    // winit's XdndActionPrivate fallback.
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::Link, XdndAction::Copy, all, 5),
        DragOutcome::Linked,
    );
    assert_eq!(
        XdndAction::finished_outcome(false, XdndAction::Move, XdndAction::Move, all, 5),
        DragOutcome::NotAccepted,
    );
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::None, XdndAction::Move, all, 4),
        DragOutcome::Moved,
    );
    assert_eq!(
        XdndAction::finished_outcome(
            true,
            XdndAction::Private,
            XdndAction::Private,
            DragOperations::COPY | DragOperations::MOVE,
            5,
        ),
        DragOutcome::Copied,
    );
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::Move, XdndAction::Copy, all, 5),
        DragOutcome::Moved,
    );
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::None, XdndAction::Move, all, 5),
        DragOutcome::MovedInferred,
    );
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::Private, XdndAction::Private, DragOperations::MOVE, 5),
        DragOutcome::MovedInferred,
    );
    assert_eq!(
        XdndAction::finished_outcome(true, XdndAction::Private, XdndAction::Private, DragOperations::LINK, 5),
        DragOutcome::Linked,
    );
}

#[test]
fn x11_offers_and_uri_list_encoding_and_wayland_drop_decoding_roundtrip() {
    let paths = vec![
        PathBuf::from("/home/user/Report Final #1?.pdf"),
        PathBuf::from("/tmp/50%_off & more.txt"),
        PathBuf::from("relative/skipped.txt"),
    ];
    let encoded = encode_uri_list(&paths);
    assert_eq!(
        std::str::from_utf8(&encoded).unwrap(),
        "file:///home/user/Report%20Final%20%231%3F.pdf\r\nfile:///tmp/50%25_off%20%26%20more.txt\r\n",
    );
    // Roundtrip through Wayland/RFC 2483 drop URI decoder (comments, localhost, foreign host, NUL).
    let mut mixed = b"# comment\r\n\r\n".to_vec();
    mixed.extend_from_slice(&encoded);
    mixed.extend_from_slice(b"file://localhost/var/log/a%20b.log\r\nfile://remote.example/skip\r\nhttps://example.com/skip\r\n\0");
    assert_eq!(
        parse_uri_list(&mixed),
        vec![
            PathBuf::from("/home/user/Report Final #1?.pdf"),
            PathBuf::from("/tmp/50%_off & more.txt"),
            PathBuf::from("/var/log/a b.log"),
        ],
    );

    // X11 offer assembly preserves custom MIME precedence and appends UTF8_STRING for text.
    let item = DragItem::new()
        .file("/tmp/a.txt")
        .png(b"PNG".as_slice())
        .text("hello x11")
        .data("application/x-rune-custom", b"payload".as_slice())
        .data("text/uri-list", b"sftp://host/override.txt\r\n".as_slice());
    let offers = x11_offers_from_item(&item);
    let mimes: Vec<&str> = offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        mimes,
        vec![
            "application/x-rune-custom",
            MIME_URI_LIST,
            MIME_PNG,
            MIME_TEXT_UTF8,
            MIME_TEXT_PLAIN,
            TARGET_UTF8_STRING,
        ],
    );
    assert_eq!(offers[1].bytes.as_ref(), b"sftp://host/override.txt\r\n");
    assert_eq!(offers[5].bytes.as_ref(), b"hello x11");
}

#[test]
fn xdnd_v5_happy_path_enter_position_status_drop_selection_finished() {
    let atoms = test_atoms();
    let mut state = State::Idle;
    let uri_bytes: Arc<[u8]> = Arc::from(b"file:///tmp/demo.txt\r\n".as_slice());
    let custom_bytes: Arc<[u8]> = Arc::from(b"custom-bytes".as_slice());
    let start_fx = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 1,
            origin_window: 10,
            source_window: 20,
            timestamp: 1234,
            offered_ops: DragOperations::COPY | DragOperations::MOVE | DragOperations::LINK,
            within_app: false,
            offers: vec![(ATOM_URI_LIST, uri_bytes.clone()), (ATOM_CUSTOM, custom_bytes.clone())],
            max_direct_bytes: 65_536,
        },
    );
    assert!(start_fx.is_empty());
    assert_eq!(state.active_drag_id(), Some(1));

    // Move onto target 500 with Shift held -> Enter + Position(Move).
    let fx = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 150,
            root_y: 250,
            timestamp: 2000,
            mods: Mods { shift: true, ..Mods::default() },
            target: Some(target(500)),
            is_own_window: false,
        },
    );
    assert_eq!(
        fx,
        vec![
            Effect::MoveDragIcon { root_x: 150, root_y: 250 },
            Effect::SendEnter {
                target: target(500),
                source_window: 20,
                type_atoms: vec![ATOM_URI_LIST, ATOM_CUSTOM],
            },
            Effect::SendPosition {
                target: target(500),
                source_window: 20,
                root_x: 150,
                root_y: 250,
                timestamp: 2000,
                action: XdndAction::Move,
            },
            Effect::ScheduleTimeout(STATUS_TIMEOUT),
            Effect::Flush,
        ],
    );

    // Target accepts with Move and sets a suppression rect.
    let status_fx = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: false,
            suppress_rect: Some([100, 200, 100, 100]),
            action: XdndAction::Move,
        },
    );
    assert_eq!(status_fx, [Effect::ActionChanged { drag_id: 1, action: Some(crate::drag_out::DragOperation::Move) }]);

    // Motion inside suppress_rect with same modifier sends only MoveDragIcon (no XdndPosition).
    let inside_fx = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 160,
            root_y: 260,
            timestamp: 2010,
            mods: Mods { shift: true, ..Mods::default() },
            target: Some(target(500)),
            is_own_window: false,
        },
    );
    assert_eq!(inside_fx, vec![Effect::MoveDragIcon { root_x: 160, root_y: 260 }]);

    // Modifier changes to Alt (Link) -> sends XdndPosition(Link) even inside suppress_rect.
    let mod_fx = step(
        &mut state,
        &atoms,
        Event::ModifiersChanged {
            root_x: 160,
            root_y: 260,
            timestamp: 2020,
            mods: Mods { alt: true, ..Mods::default() },
        },
    );
    assert_eq!(
        mod_fx,
        vec![
            Effect::SendPosition {
                target: target(500),
                source_window: 20,
                root_x: 160,
                root_y: 260,
                timestamp: 2020,
                action: XdndAction::Link,
            },
            Effect::ScheduleTimeout(STATUS_TIMEOUT),
            Effect::Flush,
        ],
    );
    let _ = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Link,
        },
    );

    // Button release -> ungrab & hide icon, send XdndDrop, schedule finish timeout.
    let drop_fx = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 2050 });
    assert_eq!(
        drop_fx,
        vec![
            Effect::UngrabAndHideIcon,
            Effect::SendDrop { target: target(500), source_window: 20, timestamp: 2050 },
            Effect::ScheduleTimeout(DROP_FINISH_TIMEOUT),
            Effect::Flush,
        ],
    );

    // Target requests TARGETS, TIMESTAMP, text/uri-list, custom MIME, and an unknown atom.
    let targets_fx = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 500,
            selection: atoms.selection,
            target_atom: atoms.targets,
            property: 700,
            time: 2050,
        },
    );
    let expected_atoms: Vec<u8> = [atoms.targets, atoms.timestamp, ATOM_URI_LIST, ATOM_CUSTOM]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    assert_eq!(
        targets_fx,
        vec![
            Effect::ReplySelectionDirect {
                requestor: 500,
                selection: atoms.selection,
                target_atom: atoms.targets,
                property: 700,
                time: 2050,
                format: 32,
                data_type: X11_ATOM_TYPE,
                bytes: expected_atoms,
            },
            Effect::Flush,
        ],
    );

    let ts_fx = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 500,
            selection: atoms.selection,
            target_atom: atoms.timestamp,
            property: 0, // obsolete client omits property -> falls back to target_atom
            time: 2050,
        },
    );
    assert_eq!(
        ts_fx[0],
        Effect::ReplySelectionDirect {
            requestor: 500,
            selection: atoms.selection,
            target_atom: atoms.timestamp,
            property: atoms.timestamp,
            time: 2050,
            format: 32,
            data_type: X11_INTEGER_TYPE,
            bytes: 1234u32.to_ne_bytes().to_vec(),
        },
    );

    let uri_fx = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 500,
            selection: atoms.selection,
            target_atom: ATOM_URI_LIST,
            property: 701,
            time: 2050,
        },
    );
    assert_eq!(
        uri_fx[0],
        Effect::ReplySelectionDirect {
            requestor: 500,
            selection: atoms.selection,
            target_atom: ATOM_URI_LIST,
            property: 701,
            time: 2050,
            format: 8,
            data_type: ATOM_URI_LIST,
            bytes: uri_bytes.to_vec(),
        },
    );

    let unknown_fx = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 500,
            selection: atoms.selection,
            target_atom: 9999,
            property: 702,
            time: 2050,
        },
    );
    assert_eq!(
        unknown_fx[0],
        Effect::RefuseSelection { requestor: 500, selection: atoms.selection, target_atom: 9999, time: 2050 },
    );

    // XdndFinished(accepted, Link) completes with Linked and resets to Idle.
    let fin_fx = step(
        &mut state,
        &atoms,
        Event::XdndFinished { target: 500, accepted: true, action: XdndAction::Link },
    );
    assert_eq!(
        fin_fx,
        vec![Effect::Complete { drag_id: 1, outcome: DragOutcome::Linked }, Effect::Flush],
    );
    assert!(state.is_idle());
}

#[test]
fn position_coalescing_target_switching_stale_status_and_waiting_drop_behave_per_spec() {
    let atoms = test_atoms();
    let mut state = State::Idle;
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 2,
            origin_window: 10,
            source_window: 20,
            timestamp: 100,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(ATOM_TEXT_UTF8, Arc::from(b"hi".as_slice()))],
            max_direct_bytes: 4096,
        },
    );

    // Enter target 500 -> waiting_status = true.
    let _ = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 10,
            root_y: 10,
            timestamp: 101,
            mods: Mods::default(),
            target: Some(target(500)),
            is_own_window: false,
        },
    );
    // Two rapid moves while waiting_status == true coalesce without sending XdndPosition.
    let m1 = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 20,
            root_y: 20,
            timestamp: 102,
            mods: Mods::default(),
            target: Some(target(500)),
            is_own_window: false,
        },
    );
    let m2 = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 30,
            root_y: 40,
            timestamp: 103,
            mods: Mods::default(),
            target: Some(target(500)),
            is_own_window: false,
        },
    );
    assert_eq!(m1, vec![Effect::MoveDragIcon { root_x: 20, root_y: 20 }]);
    assert_eq!(m2, vec![Effect::MoveDragIcon { root_x: 30, root_y: 40 }]);

    // XdndStatus arrives -> flushes ONLY the latest coalesced position (30, 40).
    let flush_pos = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    );
    assert_eq!(
        flush_pos,
        vec![
            Effect::ActionChanged { drag_id: 2, action: Some(crate::drag_out::DragOperation::Copy) },
            Effect::SendPosition {
                target: target(500),
                source_window: 20,
                root_x: 30,
                root_y: 40,
                timestamp: 103,
                action: XdndAction::Copy,
            },
            Effect::ScheduleTimeout(STATUS_TIMEOUT),
            Effect::Flush,
        ],
    );

    // Move to target 600 -> sends XdndLeave(500), XdndEnter(600), XdndPosition(600).
    let switch_fx = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 500,
            root_y: 500,
            timestamp: 104,
            mods: Mods::default(),
            target: Some(target(600)),
            is_own_window: false,
        },
    );
    assert!(switch_fx.contains(&Effect::SendLeave { target: target(500), source_window: 20 }));
    assert!(switch_fx.iter().any(|e| matches!(e, Effect::SendEnter { target: t, .. } if t.window == 600)));

    // Stale XdndStatus from 500 is ignored.
    assert!(step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 500,
            accepted: true,
            want_position: true,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    )
    .is_empty());

    // Release button BEFORE 600's first XdndStatus arrives -> WaitingStatusOnDrop.
    let wait_fx = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 110 });
    assert_eq!(
        wait_fx,
        vec![
            Effect::UngrabAndHideIcon,
            Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT),
            Effect::Flush,
        ],
    );

    // Late XdndStatus(accepted) from 600 triggers XdndDrop!
    let drop_fx = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 600,
            accepted: true,
            want_position: false,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    );
    assert_eq!(
        drop_fx,
        vec![
            Effect::SendDrop { target: target(600), source_window: 20, timestamp: 110 },
            Effect::ScheduleTimeout(DROP_FINISH_TIMEOUT),
            Effect::Flush,
        ],
    );
    let fin_fx = step(
        &mut state,
        &atoms,
        Event::XdndFinished { target: 600, accepted: true, action: XdndAction::Copy },
    );
    assert!(fin_fx.contains(&Effect::Complete { drag_id: 2, outcome: DragOutcome::Copied }));
    assert!(state.is_idle());
}

#[test]
fn within_app_muting_escape_ask_timeout_and_incr_chunking_work_cleanly() {
    let atoms = test_atoms();

    // 1. !within_app mutes own Rune windows (no XdndEnter sent, release reports NotAccepted).
    let mut state = State::Idle;
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 3,
            origin_window: 10,
            source_window: 20,
            timestamp: 1,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(ATOM_URI_LIST, Arc::from(b"file:///a\r\n".as_slice()))],
            max_direct_bytes: 1024,
        },
    );
    let muted = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 50,
            root_y: 50,
            timestamp: 2,
            mods: Mods::default(),
            target: Some(target(10)),
            is_own_window: true,
        },
    );
    assert!(!muted.iter().any(|e| matches!(e, Effect::SendEnter { .. })));
    let rel = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    assert!(rel.contains(&Effect::Complete { drag_id: 3, outcome: DragOutcome::NotAccepted }));
    assert!(state.is_idle());

    // 2. within_app allows own Rune window and resolves winit's XdndActionPrivate to Copied.
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 4,
            origin_window: 10,
            source_window: 20,
            timestamp: 1,
            offered_ops: DragOperations::COPY,
            within_app: true,
            offers: vec![(ATOM_URI_LIST, Arc::from(b"file:///a\r\n".as_slice()))],
            max_direct_bytes: 1024,
        },
    );
    let own_enter = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 50,
            root_y: 50,
            timestamp: 2,
            mods: Mods::default(),
            target: Some(target(10)),
            is_own_window: true,
        },
    );
    assert!(own_enter.iter().any(|e| matches!(e, Effect::SendEnter { target: t, .. } if t.window == 10)));
    let _ = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 10,
            accepted: true,
            want_position: false,
            suppress_rect: None,
            action: XdndAction::Private,
        },
    );
    let _ = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    let own_fin = step(
        &mut state,
        &atoms,
        Event::XdndFinished { target: 10, accepted: true, action: XdndAction::Private },
    );
    assert!(own_fin.contains(&Effect::Complete { drag_id: 4, outcome: DragOutcome::Copied }));

    // 3. Large payload triggers ICCCM INCR transfer + chunked PropertyDeleted + 0-byte EOF,
    //    and caps concurrent INCR transfers at MAX_CONCURRENT_INCR.
    let big: Arc<[u8]> = Arc::from(vec![0xABu8; 2500]);
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 5,
            origin_window: 10,
            source_window: 20,
            timestamp: 1,
            offered_ops: DragOperations::ASK,
            within_app: false,
            offers: vec![(ATOM_PNG, big.clone())],
            max_direct_bytes: 1024,
        },
    );
    let _ = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 1,
            root_y: 1,
            timestamp: 2,
            mods: Mods::default(),
            target: Some(target(700)),
            is_own_window: false,
        },
    );
    let _ = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: 700,
            accepted: true,
            want_position: false,
            suppress_rect: None,
            action: XdndAction::Ask,
        },
    );
    let ask_drop = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    assert!(ask_drop.contains(&Effect::ScheduleTimeout(ASK_FINISH_TIMEOUT)));

    let incr_start = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 700,
            selection: atoms.selection,
            target_atom: ATOM_PNG,
            property: 800,
            time: 3,
        },
    );
    assert_eq!(
        incr_start[0],
        Effect::StartSelectionIncr {
            requestor: 700,
            selection: atoms.selection,
            target_atom: ATOM_PNG,
            property: 800,
            time: 3,
            total_len: 2500,
        },
    );
    // 3 chunks: 1024, 1024, 452, then 0-byte EOF.
    let mut received = Vec::new();
    for expected_len in [1024usize, 1024, 452, 0] {
        let fx = step(&mut state, &atoms, Event::PropertyDeleted { window: 700, property: 800 });
        match &fx[0] {
            Effect::WriteIncrChunk { bytes, .. } => {
                assert_eq!(bytes.len(), expected_len);
                received.extend_from_slice(bytes);
            }
            other => panic!("expected WriteIncrChunk, got {other:?}"),
        }
    }
    assert_eq!(received.as_slice(), big.as_ref());

    // Cap concurrent INCR transfers at MAX_CONCURRENT_INCR.
    for i in 0..MAX_CONCURRENT_INCR {
        let fx = step(
            &mut state,
            &atoms,
            Event::SelectionRequest {
                requestor: 700 + i as u32,
                selection: atoms.selection,
                target_atom: ATOM_PNG,
                property: 900 + i as u32,
                time: 4,
            },
        );
        assert!(matches!(fx[0], Effect::StartSelectionIncr { .. }));
    }
    let overflow = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: 999,
            selection: atoms.selection,
            target_atom: ATOM_PNG,
            property: 999,
            time: 4,
        },
    );
    assert!(matches!(overflow[0], Effect::RefuseSelection { requestor: 999, .. }));

    // Timeout cancels cleanly without hanging.
    let timed_out = step(&mut state, &atoms, Event::Timeout);
    assert!(timed_out.contains(&Effect::Complete { drag_id: 5, outcome: DragOutcome::Cancelled }));
    assert!(state.is_idle());

    // 4. Escape reports Escaped; SelectionClear, OriginWindowClosed, DisplayLost, and Shutdown report Cancelled.
    for (id, ev, expected_outcome, expect_flush) in [
        (6, Event::EscapePressed, DragOutcome::Escaped, true),
        (7, Event::SelectionClear, DragOutcome::Cancelled, true),
        (8, Event::OriginWindowClosed { window: 10 }, DragOutcome::Cancelled, true),
        (9, Event::DisplayLost, DragOutcome::Cancelled, false),
        (10, Event::Shutdown, DragOutcome::Cancelled, true),
    ] {
        let _ = step(
            &mut state,
            &atoms,
            Event::Start {
                drag_id: id,
                origin_window: 10,
                source_window: 20,
                timestamp: 1,
                offered_ops: DragOperations::COPY,
                within_app: false,
                offers: vec![(ATOM_TEXT_UTF8, Arc::from(b"x".as_slice()))],
                max_direct_bytes: 1024,
            },
        );
        let fx = step(&mut state, &atoms, ev);
        assert!(fx.contains(&Effect::Complete { drag_id: id, outcome: expected_outcome }));
        assert_eq!(fx.contains(&Effect::Flush), expect_flush);
        assert!(state.is_idle());
    }
}

#[test]
fn x11_icon_prep_scales_hotspot_premultiplies_bgra_and_selects_visual() {
    let rgba = [255, 128, 0, 128, 10, 20, 30, 255];
    let bgra = rgba_to_premultiplied_bgra(&rgba);
    // Pixel 0: (255,128,0,128) -> premul RGB (128, 64, 0) -> BGRA [0, 64, 128, 128]
    assert_eq!(&bgra[0..4], &[0, 64, 128, 128]);
    // Pixel 1: opaque (10,20,30,255) -> BGRA [30, 20, 10, 255]
    assert_eq!(&bgra[4..8], &[30, 20, 10, 255]);

    let img = DragImage::rgba(40, 20, &[255, 0, 0, 255].repeat(800))
        .unwrap()
        .size(20.0, 10.0)
        .hotspot(5.0, 4.0);
    #[cfg(feature = "png")]
    {
        let prepared = prepare_x11_icon(&img, [0.0, 0.0, 100.0, 40.0], (50.0, 20.0), 2.0).unwrap();
        assert_eq!((prepared.width, prepared.height), (40, 20));
        assert_eq!(prepared.hotspot, (10, 8));
    }
    #[cfg(not(feature = "png"))]
    {
        assert!(prepare_x11_icon(&img, [0.0, 0.0, 100.0, 40.0], (50.0, 20.0), 2.0).is_none());
    }

    let visuals = [
        VisualCandidate { visual_id: 1, depth: 24, true_color: true, rgb_masks: (0xff0000, 0xff00, 0xff) },
        VisualCandidate { visual_id: 2, depth: 32, true_color: true, rgb_masks: (0xff0000, 0xff00, 0xff) },
    ];
    assert_eq!(choose_drag_visual(true, &visuals, 1), Some((2, 32)));
    assert_eq!(choose_drag_visual(true, &visuals[..1], 1), Some((1, 24)));
    assert_eq!(choose_drag_visual(false, &visuals, 1), None);
}

#[test]
fn x11_distinguishes_escape_from_refused_and_unaccepted_drops() {
    let atoms = test_atoms();
    let start = |id: u64| Event::Start {
        drag_id: id,
        origin_window: 10,
        source_window: 20,
        timestamp: 1,
        offered_ops: DragOperations::COPY,
        within_app: false,
        offers: vec![(ATOM_TEXT_UTF8, Arc::from(b"tab".as_slice()))],
        max_direct_bytes: 1024,
    };
    let hover_target = |t: TargetInfo| Event::PointerMotion {
        root_x: 40,
        root_y: 40,
        timestamp: 2,
        mods: Mods::default(),
        target: Some(t),
        is_own_window: false,
    };

    // 1. Escape while hovering an accepting target sends Leave and reports Escaped.
    let mut state = State::Idle;
    let _ = step(&mut state, &atoms, start(101));
    let _ = step(&mut state, &atoms, hover_target(target(500)));
    let _ = step(&mut state, &atoms, Event::XdndStatus {
        target: 500, accepted: true, want_position: false, suppress_rect: None, action: XdndAction::Copy,
    });
    let esc = step(&mut state, &atoms, Event::EscapePressed);
    assert!(esc.contains(&Effect::UngrabAndHideIcon));
    assert!(esc.contains(&Effect::SendLeave { target: target(500), source_window: 20 }));
    assert!(esc.contains(&Effect::Complete { drag_id: 101, outcome: DragOutcome::Escaped }));
    assert!(state.is_idle());

    // 2. Release over a target whose XdndStatus refused before release -> NotAccepted.
    let _ = step(&mut state, &atoms, start(102));
    let _ = step(&mut state, &atoms, hover_target(target(501)));
    let _ = step(&mut state, &atoms, Event::XdndStatus {
        target: 501, accepted: false, want_position: false, suppress_rect: None, action: XdndAction::None,
    });
    let rel = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    assert!(rel.contains(&Effect::SendLeave { target: target(501), source_window: 20 }));
    assert!(rel.contains(&Effect::Complete { drag_id: 102, outcome: DragOutcome::NotAccepted }));
    assert!(state.is_idle());

    // 3. Release while awaiting first XdndStatus, then target refuses -> NotAccepted.
    let _ = step(&mut state, &atoms, start(103));
    let _ = step(&mut state, &atoms, hover_target(target(502)));
    let _ = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    let late_refuse = step(&mut state, &atoms, Event::XdndStatus {
        target: 502, accepted: false, want_position: false, suppress_rect: None, action: XdndAction::None,
    });
    assert!(late_refuse.contains(&Effect::SendLeave { target: target(502), source_window: 20 }));
    assert!(late_refuse.contains(&Effect::Complete { drag_id: 103, outcome: DragOutcome::NotAccepted }));
    assert!(state.is_idle());

    // 4. Release over accepting target, then v5 XdndFinished with accepted=false -> NotAccepted.
    let _ = step(&mut state, &atoms, start(104));
    let _ = step(&mut state, &atoms, hover_target(target(503)));
    let _ = step(&mut state, &atoms, Event::XdndStatus {
        target: 503, accepted: true, want_position: false, suppress_rect: None, action: XdndAction::Copy,
    });
    let _ = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    let fin = step(&mut state, &atoms, Event::XdndFinished {
        target: 503, accepted: false, action: XdndAction::None,
    });
    assert!(fin.contains(&Effect::Complete { drag_id: 104, outcome: DragOutcome::NotAccepted }));
    assert!(state.is_idle());

    // 5. Timeout while waiting for first XdndStatus still reports Cancelled (abort, not NotAccepted).
    let _ = step(&mut state, &atoms, start(105));
    let _ = step(&mut state, &atoms, hover_target(target(504)));
    let _ = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 3 });
    let to = step(&mut state, &atoms, Event::Timeout);
    assert!(to.contains(&Effect::Complete { drag_id: 105, outcome: DragOutcome::Cancelled }));
    assert!(state.is_idle());
}
