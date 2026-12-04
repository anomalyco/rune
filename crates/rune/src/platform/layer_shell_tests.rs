use super::{feed_compose, modifier_keysym, named_keysym, read_keymap_fd};
use crate::platform::layer_shell_machine::keyboard::MAX_KEYMAP_BYTES;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{Key, MediaKey};

#[test]
fn special_keysyms_are_named_keys() {
    for (symbol, key) in [
        (0xffe5, Key::CapsLock), (0xff7f, Key::NumLock), (0xff14, Key::ScrollLock), (0xff7e, Key::ModeChange), (0xfe08, Key::GroupNext),
        (0xff13, Key::Pause), (0xff6b, Key::Pause), (0xff67, Key::ContextMenu),
        (0xff61, Key::PrintScreen), (0xff15, Key::PrintScreen), (0xff63, Key::Insert),
        (0xffbe, Key::Function(1)), (0xffd5, Key::Function(24)), (0xff55, Key::PageUp),
        (xkbcommon::xkb::keysyms::KEY_XF86Back, Key::BrowserBack),
        (xkbcommon::xkb::keysyms::KEY_XF86Forward, Key::BrowserForward),
    ] {
        assert_eq!(named_keysym(symbol), Some(key), "keysym {symbol:#x}");
    }
    for (symbol, media) in [
        (xkbcommon::xkb::keysyms::KEY_XF86AudioPlay, MediaKey::Play),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioPause, MediaKey::Pause),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioNext, MediaKey::Next),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioPrev, MediaKey::Previous),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioStop, MediaKey::Stop),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioForward, MediaKey::FastForward),
        (xkbcommon::xkb::keysyms::KEY_XF86AudioRewind, MediaKey::Rewind),
    ] {
        assert_eq!(named_keysym(symbol), Some(Key::Media(media)), "media keysym {symbol:#x}");
    }
    assert_eq!(named_keysym(0x61), None);
    for symbol in [0xfe03, 0xfe04, 0xfe05] {
        assert_eq!(modifier_keysym(symbol, Some(symbol)), Some(crate::Modifier::AltGraph), "keysym {symbol:#x}");
        assert_eq!(named_keysym(symbol), None, "AltGraph routes via ModifierKeys, not Key");
    }
    assert_eq!(modifier_keysym(0xffed, Some(0xffed)), Some(crate::Modifier::HyperLeft));
    assert_eq!(modifier_keysym(0xffee, Some(0xffee)), Some(crate::Modifier::HyperRight));
    assert_eq!(modifier_keysym(0xffe7, Some(0xffe7)), Some(crate::Modifier::MetaLeft));
    assert_eq!(modifier_keysym(0xffe8, Some(0xffe8)), Some(crate::Modifier::MetaRight));
    // Shifted Alt_L/Alt_R producing Meta_L/Meta_R must stay AltLeft/AltRight, not override to Meta.
    assert_eq!(modifier_keysym(0xffe7, Some(0xffe9)), None);
    assert_eq!(modifier_keysym(0xffe8, Some(0xffea)), None);
    assert_eq!(modifier_keysym(0xffe9, Some(0xffe9)), None);
}

#[test]
fn keypad_keysyms_map_to_named_keys_and_produce_key_events() {
    use xkbcommon::xkb::keysyms;
    use crate::platform::layer_shell_machine::keyboard::key_event_from;
    use crate::{KeyEvent, Mods, PhysicalKeyCode};

    let none = Mods::default();
    let ctrl = Mods { ctrl: true, cmd: true, ..Default::default() };

    for (symbol, expected, utf32, text, physical) in [
        (keysyms::KEY_KP_Tab, Key::Tab, '\t' as u32, "\t", None),
        (keysyms::KEY_KP_Enter, Key::Enter, '\r' as u32, "\r", Some(PhysicalKeyCode::NumpadEnter)),
        (keysyms::KEY_KP_F1, Key::Function(1), 0, "", None),
        (keysyms::KEY_KP_F2, Key::Function(2), 0, "", None),
        (keysyms::KEY_KP_F3, Key::Function(3), 0, "", None),
        (keysyms::KEY_KP_F4, Key::Function(4), 0, "", None),
        (keysyms::KEY_KP_Home, Key::Home, 0, "", Some(PhysicalKeyCode::Numpad7)),
        (keysyms::KEY_KP_Left, Key::Left, 0, "", Some(PhysicalKeyCode::Numpad4)),
        (keysyms::KEY_KP_Up, Key::Up, 0, "", Some(PhysicalKeyCode::Numpad8)),
        (keysyms::KEY_KP_Right, Key::Right, 0, "", Some(PhysicalKeyCode::Numpad6)),
        (keysyms::KEY_KP_Down, Key::Down, 0, "", Some(PhysicalKeyCode::Numpad2)),
        (keysyms::KEY_KP_Page_Up, Key::PageUp, 0, "", Some(PhysicalKeyCode::Numpad9)),
        (keysyms::KEY_KP_Page_Down, Key::PageDown, 0, "", Some(PhysicalKeyCode::Numpad3)),
        (keysyms::KEY_KP_End, Key::End, 0, "", Some(PhysicalKeyCode::Numpad1)),
        (keysyms::KEY_KP_Insert, Key::Insert, 0, "", Some(PhysicalKeyCode::Numpad0)),
        (keysyms::KEY_KP_Delete, Key::Delete, 0x7f, "\x7f", Some(PhysicalKeyCode::NumpadDecimal)),
    ] {
        let named = named_keysym(symbol);
        assert_eq!(named.as_ref(), Some(&expected), "keysym {symbol:#x}");
        assert_eq!(
            key_event_from(named.clone(), utf32, text.to_owned(), none, physical),
            Some(KeyEvent { key: expected.clone(), mods: none }),
            "plain key event for {symbol:#x}",
        );
        assert_eq!(
            key_event_from(named, utf32, text.to_owned(), ctrl, physical),
            Some(KeyEvent { key: expected, mods: ctrl }),
            "ctrl key event for {symbol:#x}",
        );
    }

    // Typing or unmapped keypad keysyms stay None in named_keysym.
    for symbol in [keysyms::KEY_KP_Space, keysyms::KEY_KP_Begin, keysyms::KEY_KP_0, keysyms::KEY_KP_9] {
        assert_eq!(named_keysym(symbol), None, "keysym {symbol:#x}");
    }
}

#[test]
fn read_keymap_fd_ignores_and_preserves_shared_file_offset() -> std::io::Result<()> {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};

    let payload = b"xkb_keymap { xkb_keycodes {}; };\0";
    let size = payload.len() as u32;
    let path = std::env::temp_dir().join(format!("rune-keymap-fd-test-{}", std::process::id()));
    {
        let mut writer = OpenOptions::new().create(true).truncate(true).write(true).open(&path)?;
        writer.write_all(payload)?;
    }
    let mut shared = File::open(&path)?;
    std::fs::remove_file(&path)?;

    // First bind reads the complete keymap without moving the shared open file description's offset.
    let first = read_keymap_fd(shared.try_clone()?.into(), size);
    assert_eq!(first.as_deref(), Some("xkb_keymap { xkb_keycodes {}; };"));
    assert_eq!(shared.stream_position()?, 0);

    // Second bind on the same shared open file description still reads the full keymap.
    let second = read_keymap_fd(shared.try_clone()?.into(), size);
    assert_eq!(second.as_deref(), Some("xkb_keymap { xkb_keycodes {}; };"));
    assert_eq!(shared.stream_position()?, 0);

    // Another client advancing the shared offset to EOF does not break a later bind.
    let mut drained = Vec::new();
    shared.read_to_end(&mut drained)?;
    assert_eq!(shared.stream_position()?, u64::from(size));
    let after_eof = read_keymap_fd(shared.try_clone()?.into(), size);
    assert_eq!(after_eof.as_deref(), Some("xkb_keymap { xkb_keycodes {}; };"));
    assert_eq!(shared.stream_position()?, u64::from(size));

    // A mid-file offset is likewise ignored and preserved.
    shared.seek(SeekFrom::Start(5))?;
    let after_seek = read_keymap_fd(shared.try_clone()?.into(), size);
    assert_eq!(after_seek.as_deref(), Some("xkb_keymap { xkb_keycodes {}; };"));
    assert_eq!(shared.stream_position()?, 5);

    // Empty, truncated, and over-cap sizes are rejected cleanly.
    assert_eq!(read_keymap_fd(shared.try_clone()?.into(), 0), None);
    assert_eq!(read_keymap_fd(shared.try_clone()?.into(), size + 1), None);
    assert_eq!(read_keymap_fd(shared.try_clone()?.into(), MAX_KEYMAP_BYTES + 1), None);

    Ok(())
}

#[test]
fn xkb_compose_feeds_dead_keys_and_resets_after_composed_or_cancelled() {
    use xkbcommon::xkb;
    use crate::platform::layer_shell_machine::keyboard::ComposeOutcome;

    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let table_src = concat!(
        "<dead_acute> <a> : \"á\" aacute\n",
        "<dead_acute> <A> : \"Á\" Aacute\n",
        "<dead_acute> <dead_acute> : \"´\" acute\n",
    );
    let table = xkb::compose::Table::new_from_buffer(
        &context,
        table_src.as_bytes(),
        "en_US.UTF-8",
        xkb::compose::FORMAT_TEXT_V1,
        xkb::compose::COMPILE_NO_FLAGS,
    )
    .expect("in-memory compose table");
    let mut compose = xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS);

    let dead_acute = xkb::Keysym::new(xkb::keysyms::KEY_dead_acute);
    let shift = xkb::Keysym::new(xkb::keysyms::KEY_Shift_L);
    let key_a = xkb::Keysym::new('a' as u32);
    let key_cap_a = xkb::Keysym::new('A' as u32);
    let key_q = xkb::Keysym::new('q' as u32);

    // Dead key + a -> Composing then Composed("á"), then plain a -> Nothing.
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composing);
    assert_eq!(feed_compose(&mut compose, key_a), ComposeOutcome::Composed(Some("á".into())));
    assert_eq!(feed_compose(&mut compose, key_a), ComposeOutcome::Nothing);

    // Modifier between dead key and letter is ignored by xkb compose and keeps Composing alive.
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composing);
    assert_eq!(feed_compose(&mut compose, shift), ComposeOutcome::Nothing);
    assert_eq!(feed_compose(&mut compose, key_cap_a), ComposeOutcome::Composed(Some("Á".into())));

    // Double dead key emits the standalone acute accent.
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composing);
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composed(Some("´".into())));

    // Invalid follow-up cancels compose and leaves the next key uncomposed.
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composing);
    assert_eq!(feed_compose(&mut compose, key_q), ComposeOutcome::Cancelled);
    assert_eq!(feed_compose(&mut compose, key_a), ComposeOutcome::Nothing);

    // Explicit reset (focus loss / keymap change / command chord) clears a pending dead key.
    assert_eq!(feed_compose(&mut compose, dead_acute), ComposeOutcome::Composing);
    compose.reset();
    assert_eq!(feed_compose(&mut compose, key_a), ComposeOutcome::Nothing);
}

#[test]
fn xkb_compose_table_is_cached_per_locale_and_states_reset_independently() {
    use xkbcommon::xkb;
    use crate::platform::layer_shell_machine::compose_cache::{MAX_LOCALES, TableCache};
    use crate::platform::layer_shell_machine::keyboard::ComposeOutcome;

    // Real locale path: two overlay shows for the same locale compile at most one XKB table.
    super::compose::clear_cache_for_test();
    let before = super::compose::table_compilations();
    let _first = super::compose::state_for_locale("C");
    let after_first = super::compose::table_compilations();
    assert_eq!(after_first, before + 1, "first show compiles the locale table once");
    let _second = super::compose::state_for_locale("C");
    assert_eq!(super::compose::table_compilations(), after_first, "second show reuses the cached table");
    super::compose::warm_for_test("C");
    assert_eq!(super::compose::table_compilations(), after_first, "warm on cached locale does not recompile");

    // Two surfaces sharing one cached table keep independent dead-key composition state.
    let table_src = "<dead_acute> <a> : \"á\" aacute\n";
    let mut cache: TableCache<xkb::compose::Table> = TableCache::new(MAX_LOCALES);
    let mut compiles = 0usize;
    let mut build = |locale: &str| {
        compiles += 1;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::compose::Table::new_from_buffer(
            &context,
            table_src.as_bytes(),
            locale,
            xkb::compose::FORMAT_TEXT_V1,
            xkb::compose::COMPILE_NO_FLAGS,
        )
        .ok()
    };
    let table_a = cache.resolve("en_US.UTF-8", &mut build).expect("first cached table");
    let table_b = cache.resolve("en_US.UTF-8", &mut build).expect("reused cached table");
    assert_eq!(compiles, 1, "same locale must share one compiled xkb::compose::Table");

    let mut surface_a = xkb::compose::State::new(&table_a, xkb::compose::STATE_NO_FLAGS);
    let mut surface_b = xkb::compose::State::new(&table_b, xkb::compose::STATE_NO_FLAGS);
    let dead_acute = xkb::Keysym::new(xkb::keysyms::KEY_dead_acute);
    let key_a = xkb::Keysym::new('a' as u32);

    assert_eq!(feed_compose(&mut surface_a, dead_acute), ComposeOutcome::Composing);
    assert_eq!(feed_compose(&mut surface_b, key_a), ComposeOutcome::Nothing);
    surface_b.reset();
    assert_eq!(feed_compose(&mut surface_a, key_a), ComposeOutcome::Composed(Some("á".into())));
}

#[test]
fn xkb_compose_table_compilations_tracks_only_calling_thread_and_its_workers() {
    // This thread's off-thread warm worker must count into this thread's total once.
    super::compose::clear_cache_for_test();
    let before_warm = super::compose::table_compilations();
    super::compose::warm_for_test("C");
    let _ = super::compose::state_for_locale("C");
    let after_warm = super::compose::table_compilations();
    assert_eq!(after_warm, before_warm + 1, "calling thread's warm worker must count once");

    // Compilations on another thread (both sync and off-thread warm) must not move this thread's count.
    std::thread::spawn(|| {
        super::compose::clear_cache_for_test();
        let start = super::compose::table_compilations();
        super::compose::warm_for_test("C");
        let _ = super::compose::state_for_locale("C");
        assert_eq!(super::compose::table_compilations(), start + 1);
    })
    .join()
    .unwrap();
    assert_eq!(
        super::compose::table_compilations(),
        after_warm,
        "another thread's warm worker must not increment this thread's count",
    );

    std::thread::spawn(|| {
        super::compose::clear_cache_for_test();
        let start = super::compose::table_compilations();
        let _ = super::compose::state_for_locale("C");
        assert_eq!(super::compose::table_compilations(), start + 1);
    })
    .join()
    .unwrap();
    assert_eq!(
        super::compose::table_compilations(),
        after_warm,
        "another thread's synchronous compile must not increment this thread's count",
    );
}

#[test]
#[allow(unsafe_code)]
fn has_pending_events_tracks_foreign_queue_until_dispatched_and_false_when_closed() -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use wayland_backend::client::Backend;
    use wayland_client::protocol::wl_callback::{self, WlCallback};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
    use crate::el::Align;
    use crate::overlay::{Placement, ScreenEdge};
    use crate::OverlayOptions;

    #[derive(Default)]
    struct CbState(usize);
    impl Dispatch<WlCallback, ()> for CbState {
        fn event(state: &mut Self, _: &WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            state.0 += 1;
        }
    }

    // 1. A host Connection reading an event into a foreign guest queue makes
    //    `guest_queue.prepare_read().is_none()` true until `dispatch_pending` drains it, and
    //    checking an empty queue drops the guard without blocking the host's next read.
    {
        let (client, mut server) = UnixStream::pair()?;
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        // SAFETY: `host` owns the `wl_display` and outlives `guest`.
        let guest = Connection::from_backend(unsafe { Backend::from_foreign_display(host.backend().display_ptr()) });
        let mut host_queue = host.new_event_queue::<CbState>();
        let mut guest_queue = guest.new_event_queue::<CbState>();

        assert!(guest_queue.prepare_read().is_some(), "empty foreign queue has no pending events");

        let guest_cb = guest.display().sync(&guest_queue.handle(), ());
        send_msg(&mut server, guest_cb.id().protocol_id(), 0, &1u32.to_ne_bytes())?;
        host_read_once(&host);

        assert!(guest_queue.prepare_read().is_none(), "host read into foreign queue must mark events pending");

        let mut guest_state = CbState::default();
        guest_queue.dispatch_pending(&mut guest_state).expect("dispatch guest queue");
        assert_eq!(guest_state.0, 1);
        assert!(guest_queue.prepare_read().is_some(), "drained foreign queue must report no pending events");

        // Checking the drained queue immediately cancelled its read guard, so the host's next
        // read completes without blocking.
        let host_cb = host.display().sync(&host_queue.handle(), ());
        send_msg(&mut server, host_cb.id().protocol_id(), 0, &2u32.to_ne_bytes())?;
        host_read_once(&host);
        let mut host_state = CbState::default();
        host_queue.dispatch_pending(&mut host_state).expect("dispatch host queue");
        assert_eq!(host_state.0, 1);
    }

    // 2. End-to-end `LayerSurface::has_pending_events` and `is_live` over a mock compositor:
    //    false when idle, true after a host read queues an event until `dispatch` drains it,
    //    and false once the compositor closes the surface even if another event is queued.
    {
        let (client, mut server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let server_thread = std::thread::spawn(move || {
            let mut registry_id = 0u32;
            let mut shell_id = 0u32;
            let mut header = [0u8; 8];
            while server.read_exact(&mut header).is_ok() {
                let sender_id = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let size = (word1 >> 16) as usize;
                let opcode = (word1 & 0xffff) as u16;
                if size < 8 { break; }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() { break; }
                if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                    registry_id = u32_at(&payload, 0);
                    let mut p1 = Vec::new();
                    push_u32(&mut p1, 1);
                    push_str(&mut p1, "wl_compositor");
                    push_u32(&mut p1, 6);
                    send_msg(&mut server, registry_id, 0, &p1).ok();
                    let mut p2 = Vec::new();
                    push_u32(&mut p2, 2);
                    push_str(&mut p2, "zwlr_layer_shell_v1");
                    push_u32(&mut p2, 4);
                    send_msg(&mut server, registry_id, 0, &p2).ok();
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    let cb_id = u32_at(&payload, 0);
                    send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
                } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let str_len = u32_at(&payload, 4) as usize;
                    let str_padded = (str_len + 3) & !3;
                    let new_id_off = 8 + str_padded + 4;
                    if name == 2 && payload.len() >= new_id_off + 4 {
                        shell_id = u32_at(&payload, new_id_off);
                    }
                } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                    let layer_id = u32_at(&payload, 0);
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, 1);
                    push_u32(&mut cfg, 200);
                    push_u32(&mut cfg, 100);
                    send_msg(&mut server, layer_id, 0, &cfg).ok();
                }
            }
        });

        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let placement = Placement { size: (200.0, 100.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
        let options = OverlayOptions::default();
        let mut layer = super::LayerSurface::new(display, "test-pending", placement, false, &options, None, false)
            .expect("layer surface");
        while !layer.is_configured() && layer.is_live() {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        assert!(layer.is_configured());
        assert!(layer.is_live());
        assert!(!layer.has_pending_events(), "idle layer surface must report no pending events");

        // Host reads a wl_surface.preferred_buffer_scale event into the layer's foreign queue.
        let surface_proto_id = layer.surface.id().protocol_id();
        send_msg(&mut server_tx, surface_proto_id, 2, &2u32.to_ne_bytes())?;
        host_read_once(&host);
        assert!(layer.has_pending_events(), "queued event must make has_pending_events return true");

        let changes = layer.dispatch();
        assert_eq!(changes.scale, Some(crate::platform::layer_shell_machine::scale::SurfaceScale::Integer(2)));
        assert!(!layer.has_pending_events(), "dispatch must clear pending events");

        // Compositor closes the layer surface (zwlr_layer_surface_v1.closed opcode 1).
        // It waits for a wl_display.sync roundtrip before reporting Closed so an unplug's
        // wl_registry.global_remove can overtake it.
        let layer_proto_id = layer.layer().id().protocol_id();
        send_msg(&mut server_tx, layer_proto_id, 1, &[])?;
        host_read_once(&host);
        assert!(layer.has_pending_events());
        let changes = layer.dispatch();
        assert_eq!(changes.closed, None, "close waits for the sync sent after it");
        assert!(layer.is_live(), "surface stays live while waiting for the close sync");
        host_read_once(&host);
        assert!(layer.has_pending_events(), "sync answer must register as pending");
        let changes = layer.dispatch();
        assert_eq!(changes.closed, Some(crate::platform::layer_shell_machine::readiness::CloseKind::Closed));
        assert!(!layer.is_live());
        assert_eq!(layer.close_reason(), None, "compositor close leaves close_reason None so overlay reports compositor closed");
        assert!(!layer.has_pending_events(), "closed surface must never report pending events");

        // Even if another event lands in the queue after close, has_pending_events stays false.
        send_msg(&mut server_tx, surface_proto_id, 2, &3u32.to_ne_bytes())?;
        host_read_once(&host);
        assert!(!layer.has_pending_events());

        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();
    }
    Ok(())
}

#[test]
fn watch_exits_after_one_wake_on_closed_socket() -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let (client, server) = UnixStream::pair()?;
    drop(server);
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    let watch = super::Watch::spawn(client.as_raw_fd(), Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    watch.join();
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn display_error_reports_dead_connection_and_none_when_live() -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use wayland_client::{Connection, Proxy};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

    let (client, _server) = UnixStream::pair()?;
    let Ok(live) = Connection::from_socket(client) else { return Ok(()); };
    let live_ptr = NonNull::new(live.display().id().as_ptr().cast()).expect("wl_display");
    assert_eq!(super::display_error(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(live_ptr))), None);

    let (client, server) = UnixStream::pair()?;
    drop(server);
    let Ok(dead) = Connection::from_socket(client) else { return Ok(()); };
    let queue = dead.new_event_queue::<super::State>();
    queue.flush().ok();
    if let Some(guard) = queue.prepare_read() {
        guard.read().ok();
    }
    let dead_ptr = NonNull::new(dead.display().id().as_ptr().cast()).expect("wl_display");
    let err = super::display_error(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(dead_ptr)));
    assert!(err.is_some(), "expected socket error from dead display");
    Ok(())
}

fn spawn_mock_compositor(mut server: std::os::unix::net::UnixStream) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let shell_destroyed = Arc::new(AtomicBool::new(false));
    let destroyed = shell_destroyed.clone();
    let handle = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                let mut p1 = Vec::new();
                push_u32(&mut p1, 1);
                push_str(&mut p1, "wl_compositor");
                push_u32(&mut p1, 6);
                send_msg(&mut server, registry_id, 0, &p1).ok();
                let mut p2 = Vec::new();
                push_u32(&mut p2, 2);
                push_str(&mut p2, "zwlr_layer_shell_v1");
                push_u32(&mut p2, 4);
                send_msg(&mut server, registry_id, 0, &p2).ok();
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if name == 2 && payload.len() >= new_id_off + 4 {
                    shell_id = u32_at(&payload, new_id_off);
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender_id == shell_id && shell_id != 0 && opcode == 1 {
                destroyed.store(true, Ordering::Release);
            }
        }
    });
    (shell_destroyed, handle)
}

#[test]
fn drop_destroys_all_proxies_and_drains_queued_events_so_event_queue_does_not_leak() -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use wayland_client::{Connection, Proxy};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
    use crate::el::Align;
    use crate::overlay::{Placement, ScreenEdge};
    use crate::OverlayOptions;

    let placement = Placement { size: (200.0, 100.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
    let options = OverlayOptions::default();

    // Case 1: queued undispatched events (including `wl_callback.done` from `request_frame`) and
    // replaced frame callbacks must not retain any proxy `ObjectData` / `QueueHandle` after drop.
    {
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let (shell_destroyed, server_thread) = spawn_mock_compositor(server);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let mut layer = super::LayerSurface::new(display, "test-queued", placement, false, &options, None, false)
            .expect("layer surface");
        while !layer.is_configured() && layer.is_live() {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        let conn_probe = layer.globals.conn().clone();

        // Requesting a second frame callback destroys the previous pending one immediately.
        layer.request_frame();
        let cb1 = layer.state.frame_callback.as_ref().unwrap().1.clone();
        let cb1_weak = Arc::downgrade(cb1.object_data().unwrap());
        let cb1_id = cb1.id();
        drop(cb1);
        layer.request_frame();
        assert!(conn_probe.object_info(cb1_id).is_err(), "replaced frame callback must be destroyed");
        assert!(cb1_weak.upgrade().is_none(), "replaced frame callback data must be freed");

        let cb2 = layer.state.frame_callback.as_ref().unwrap().1.clone();
        let cb2_id = cb2.id();
        let cb2_proto_id = cb2_id.protocol_id();
        let surface_id = layer.surface.id();
        let surface_proto_id = surface_id.protocol_id();
        let layer_id = layer.layer().id();
        let shell = layer.globals.layer_shell().expect("shell");
        let shell_id = shell.id();
        let compositor_id = layer.globals.compositor().id();
        let registry_id = layer.globals.registry_id();
        let weaks = [
            ("registry", layer.globals.registry_object_data().unwrap()),
            ("compositor", Arc::downgrade(layer.globals.compositor().object_data().unwrap())),
            ("shell", Arc::downgrade(shell.object_data().unwrap())),
            ("surface", Arc::downgrade(layer.surface.object_data().unwrap())),
            ("layer", Arc::downgrade(layer.layer().object_data().unwrap())),
            ("frame_callback", Arc::downgrade(cb2.object_data().unwrap())),
        ];
        drop(shell);
        drop(cb2);

        // Queue `wl_callback.done` and `wl_surface.preferred_buffer_scale` into `EventQueueInner`
        // without calling `layer.dispatch()`, then drop `layer` while `conn_probe` keeps the
        // backend alive so any proxy `Drop` forgot to destroy stays visible.
        send_msg(&mut server_tx, cb2_proto_id, 0, &42u32.to_ne_bytes())?;
        send_msg(&mut server_tx, surface_proto_id, 2, &2u32.to_ne_bytes())?;
        let guard = host.prepare_read().or_else(|| {
            host.backend().dispatch_inner_queue().ok();
            host.prepare_read()
        });
        if let Some(guard) = guard {
            guard.read().ok();
        }
        let moved = conn_probe.backend().dispatch_inner_queue().unwrap();
        assert!(moved >= 2, "expected both events to be queued into EventQueueInner before drop");

        drop(layer);

        for (name, weak) in &weaks {
            assert!(weak.upgrade().is_none(), "{name} ObjectData still alive after LayerSurface::drop");
        }
        for (name, id) in [
            ("registry", registry_id), ("compositor", compositor_id), ("shell", shell_id),
            ("surface", surface_id), ("layer", layer_id), ("frame_callback", cb2_id),
        ] {
            assert!(conn_probe.object_info(id).is_err(), "{name} proxy still alive after LayerSurface::drop");
        }
        drop(conn_probe);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();
        assert!(shell_destroyed.load(Ordering::Acquire), "Drop must send zwlr_layer_shell_v1.destroy on v3+");
    }

    // Case 2: an unanswered pending `wl_surface.frame` callback at `Drop` is explicitly destroyed.
    {
        let (client, server) = UnixStream::pair()?;
        let (shell_destroyed, server_thread) = spawn_mock_compositor(server);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let mut layer = super::LayerSurface::new(display, "test-pending-cb", placement, false, &options, None, false)
            .expect("configured layer surface");
        let conn_probe = layer.globals.conn().clone();
        layer.request_frame();
        let cb = layer.state.frame_callback.as_ref().unwrap().1.clone();
        let cb_id = cb.id();
        let cb_weak = Arc::downgrade(cb.object_data().unwrap());
        drop(cb);

        drop(layer);

        assert!(conn_probe.object_info(cb_id).is_err(), "pending frame callback proxy must be destroyed on drop");
        assert!(cb_weak.upgrade().is_none(), "pending frame callback ObjectData must be freed on drop");
        drop(conn_probe);
        drop(host);
        server_thread.join().unwrap();
        assert!(shell_destroyed.load(Ordering::Acquire), "Drop must send zwlr_layer_shell_v1.destroy on v3+");
    }
    Ok(())
}

#[test]
fn layer_shell_maps_diagonal_and_bidirectional_resize_cursors() {
    use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
    use crate::el::Cursor;
    assert_eq!(super::shape(Cursor::ResizeColumn), Shape::ColResize);
    assert_eq!(super::shape(Cursor::ResizeRow), Shape::RowResize);
    assert_eq!(super::shape(Cursor::ResizeEw), Shape::EwResize);
    assert_eq!(super::shape(Cursor::ResizeNs), Shape::NsResize);
    assert_eq!(super::shape(Cursor::ResizeNwse), Shape::NwseResize);
    assert_eq!(super::shape(Cursor::ResizeNesw), Shape::NeswResize);
    assert_eq!(super::shape(Cursor::ResizeN), Shape::NResize);
    assert_eq!(super::shape(Cursor::ResizeE), Shape::EResize);
    assert_eq!(super::shape(Cursor::ResizeS), Shape::SResize);
    assert_eq!(super::shape(Cursor::ResizeW), Shape::WResize);
    assert_eq!(super::shape(Cursor::Alias), Shape::Alias);
    assert_eq!(super::shape(Cursor::Copy), Shape::Copy);
    assert_eq!(super::shape(Cursor::Wait), Shape::Wait);
    assert_eq!(super::shape(Cursor::AllScroll), Shape::AllScroll);
}

#[test]
fn layer_surface_fail_connection_populates_close_reason_once() -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use wayland_client::{Connection, Proxy};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

    let (client, server) = UnixStream::pair()?;
    let (_destroyed, server_thread) = spawn_mock_compositor(server);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = crate::overlay::Placement {
        size: (100.0, 40.0), edge: crate::ScreenEdge::Top, margin: 0.0, align: crate::Align::Center, inset: 0.0,
    };
    let options = crate::OverlayOptions::default();
    let mut layer = super::LayerSurface::new(display, "test-close-reason", placement, false, &options, None, false)
        .expect("configured layer surface");
    assert_eq!(layer.close_reason(), None);
    layer.fail_connection(Some("broken pipe".into()));
    assert!(!layer.is_live());
    assert_eq!(layer.close_reason(), Some("the display connection failed: broken pipe"));
    // Repeated failure on an already-closed surface does not overwrite the initial reason.
    layer.fail_connection(Some("later error".into()));
    assert_eq!(layer.close_reason(), Some("the display connection failed: broken pipe"));
    drop(layer);
    drop(host);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn activation_token_names_keyboard_enter_and_touch_down_serials_on_our_surface() -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};
    use wayland_client::{Connection, Proxy};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
    use crate::el::Align;
    use crate::overlay::{Placement, ScreenEdge};
    use crate::{KeyPolicy, OverlayOptions};

    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let recorded_serials = Arc::new(Mutex::new(Vec::new()));
    let serials_out = recorded_serials.clone();

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut activation_id = 0u32;
        let mut token_id = 0u32;
        let mut pending_serial: Option<(u32, u32)> = None;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wl_seat", 8),
                    (4, "xdg_activation_v1", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if payload.len() >= new_id_off + 4 {
                    let new_id = u32_at(&payload, new_id_off);
                    if name == 2 {
                        shell_id = new_id;
                    } else if name == 3 {
                        // Pointer (1) | Keyboard (2) | Touch (4)
                        send_msg(&mut server, new_id, 0, &7u32.to_ne_bytes()).ok();
                    } else if name == 4 {
                        activation_id = new_id;
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender_id == activation_id && activation_id != 0 && opcode == 1 && payload.len() >= 4 {
                token_id = u32_at(&payload, 0);
                pending_serial = None;
            } else if sender_id == token_id && token_id != 0 && opcode == 0 && payload.len() >= 8 {
                pending_serial = Some((u32_at(&payload, 0), u32_at(&payload, 4)));
            } else if sender_id == token_id && token_id != 0 && opcode == 3 {
                serials_out.lock().unwrap().push(pending_serial.take());
                let mut done = Vec::new();
                push_str(&mut done, "mock-token");
                send_msg(&mut server, token_id, 0, &done).ok();
            }
        }
    });

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement { size: (200.0, 100.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
    let options = OverlayOptions { keys: KeyPolicy::Exclusive, ..OverlayOptions::default() };
    let mut layer = super::LayerSurface::new(display, "test-activation", placement, true, &options, None, false)
        .expect("layer surface");
    while !layer.is_configured() && layer.is_live() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    assert!(layer.is_configured());

    let seat_id = layer.seat.as_ref().expect("bound wl_seat").id().protocol_id();
    let keyboard_id = layer.state.keyboard.as_ref().expect("bound wl_keyboard").id().protocol_id();
    let touch_id = layer.state.touch.as_ref().expect("bound wl_touch").id().protocol_id();
    let surface_id = layer.surface.id().protocol_id();
    let other_surface = layer.globals.compositor().create_surface(&layer.queue.handle(), ());
    let other_surface_id = other_surface.id().protocol_id();

    fn finish_token(host: &Connection, pending: &mut super::PendingActivationToken) -> Option<String> {
        loop {
            match pending.dispatch() {
                crate::platform::layer_shell_machine::activation::TokenPoll::Done(token) => return token,
                crate::platform::layer_shell_machine::activation::TokenPoll::Pending => host_read_once(host),
            }
        }
    }

    // 1. Before any focus or input event, no set_serial is sent.
    let mut t1 = layer.start_activation_token().expect("started");
    assert_eq!(finish_token(&host, &mut t1).as_deref(), Some("mock-token"));

    // 2. wl_keyboard.enter on our surface before any press supplies its serial.
    let mut enter_ours = Vec::new();
    push_u32(&mut enter_ours, 41);
    push_u32(&mut enter_ours, surface_id);
    push_u32(&mut enter_ours, 0);
    send_msg(&mut server_tx, keyboard_id, 1, &enter_ours)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    let mut t2 = layer.start_activation_token().expect("started");
    assert_eq!(finish_token(&host, &mut t2).as_deref(), Some("mock-token"));

    // 3. wl_keyboard.enter on another surface must not overwrite ours.
    let mut enter_other = Vec::new();
    push_u32(&mut enter_other, 42);
    push_u32(&mut enter_other, other_surface_id);
    push_u32(&mut enter_other, 0);
    send_msg(&mut server_tx, keyboard_id, 1, &enter_other)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    let mut t3 = layer.start_activation_token().expect("started");
    assert_eq!(finish_token(&host, &mut t3).as_deref(), Some("mock-token"));

    // 4. wl_touch.down on our surface updates the activation serial.
    let mut touch_down = Vec::new();
    push_u32(&mut touch_down, 55);
    push_u32(&mut touch_down, 100);
    push_u32(&mut touch_down, surface_id);
    push_u32(&mut touch_down, 0);
    push_u32(&mut touch_down, 10 << 8);
    push_u32(&mut touch_down, 12 << 8);
    send_msg(&mut server_tx, touch_id, 0, &touch_down)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    let mut t4 = layer.start_activation_token().expect("started");
    assert_eq!(finish_token(&host, &mut t4).as_deref(), Some("mock-token"));

    assert_eq!(
        *recorded_serials.lock().unwrap(),
        vec![
            None,
            Some((41, seat_id)),
            Some((41, seat_id)),
            Some((55, seat_id)),
        ],
    );

    other_surface.destroy();
    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn request_frame_reports_done_id_in_changes_only_after_compositor_answers() -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
    use wayland_client::{Connection, Proxy};

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (_shell_destroyed, server_thread) = spawn_mock_compositor(server);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = crate::overlay::Placement {
        edge: crate::ScreenEdge::Top,
        margin: 0.0,
        align: crate::Align::Center,
        inset: 0.0,
        size: (120.0, 40.0),
    };
    let options = crate::OverlayOptions::default();
    let mut layer = super::LayerSurface::new(display, "test-frame-done", placement, false, &options, None, false)
        .expect("layer surface");
    while !layer.is_configured() && layer.is_live() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }

    let frame_id = layer.request_frame().expect("request_frame returns callback id");
    assert!(!layer.frame_ready());
    // Before wl_callback.done arrives, Changes::frame_done is empty.
    assert!(layer.dispatch().frame_done.is_empty());

    let cb_proto_id = layer.state.frame_callback.as_ref().unwrap().1.id().protocol_id();
    send_msg(&mut server_tx, cb_proto_id, 0, &99u32.to_ne_bytes())?;
    host_read_once(&host);
    let changes = layer.dispatch();
    assert!(layer.frame_ready());
    assert_eq!(changes.frame_done, vec![frame_id]);
    assert!(layer.dispatch().frame_done.is_empty(), "frame_done drains once");

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}