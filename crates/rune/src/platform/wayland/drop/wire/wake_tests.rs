use std::collections::HashSet;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex};

use rune_core::linux_wayland::Connection;
use rune_core::linux_wayland::globals::registry_queue_init;
use rune_core::linux_wayland::protocol::wl_buffer;
use rune_core::linux_wayland::protocol::wl_compositor::{self, WlCompositor};
use rune_core::linux_wayland::protocol::wl_data_device;
use rune_core::linux_wayland::protocol::wl_data_device_manager::{self, WlDataDeviceManager};
use rune_core::linux_wayland::protocol::wl_data_source;
use rune_core::linux_wayland::protocol::wl_registry;
use rune_core::linux_wayland::protocol::wl_seat::WlSeat;
use rune_core::linux_wayland::protocol::wl_shm;
use rune_core::linux_wayland::protocol::wl_shm_pool;
use rune_core::linux_wayland::protocol::wl_surface;

use super::super::app_drag::{AppDragStep, Event as AdEvent};
use super::{
    CONTROLLERS, ClipboardCmd, Controller, QueueState, WakePool, has_clipboard,
    has_pending_wayland_events, mark_display_dead, needs_wayland_wake, owns_clipboard,
    send_clipboard,
};
use crate::ClipboardOffer;
use crate::app_drag::alloc_drag_id;
use crate::drag_out::DragOutcome;
use crate::platform::wayland::drag_source::icon::PreparedIcon;
use crate::platform::wayland::drag_source::mime::OfferedMime;
use crate::platform::wayland::teardown;
use crate::platform::wayland::wire_test_support::{push_str, push_u32, send_done, send_msg, u32_at};
use crate::window::{FileStep, wayland_wake};

static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

fn make_controller(display_ptr: usize) -> std::io::Result<(Controller, UnixStream)> {
    let (client, server) = UnixStream::pair()?;
    let conn = Connection::from_socket(client).expect("socket connection");
    let queue = conn.new_event_queue::<QueueState>();
    let (reply_tx, reply_rx) = mpsc::channel();
    let state = QueueState::new(reply_tx, WakePool::default());
    let ctrl = Controller {
        display_ptr,
        liveness: Arc::new(AtomicBool::new(true)),
        conn,
        globals: None,
        queue,
        state,
        reply_rx,
        clipboard_holds: Vec::new(),
        clipboard_token: 1 << 63,
        clipboard_rx: None,
        display_clipboard: false,
        clipboard_serial: None,
        dead: false,
    };
    Ok((ctrl, server))
}

#[test]
fn dead_controller_with_pending_app_drag_end_or_file_step_still_reports_pending_events()
-> std::io::Result<()> {
    const DISPLAY_PTR: usize = 0xdead_0001;
    let (mut ctrl, _server) = make_controller(DISPLAY_PTR)?;
    let token = ctrl.register(10, Arc::new(|| {}));
    assert!(ctrl.needs_wayland_wake());
    assert!(!ctrl.has_pending_wayland_events());

    let drag_id = alloc_drag_id();
    ctrl.state.step_app_drag(AdEvent::Start {
        drag_id,
        mime: "application/x-rune-app-drag-test".into(),
        seat: 1,
        origin_surface: 10,
        origin_token: token,
        serial: 7,
        manager_version: 3,
    });
    assert!(ctrl.state.app_drag.is_active());

    // Mid-turn display loss marks the controller dead and queues terminal AppDragStep::End.
    ctrl.mark_dead_and_abandon_clipboard(true);
    ctrl.state.on_app_drag_display_lost();
    assert!(ctrl.is_dead());
    assert!(!ctrl.needs_wayland_wake());
    assert!(
        ctrl.has_pending_wayland_events(),
        "queued AppDragStep::End on dead controller must still report pending events",
    );

    super::register_teardown();
    CONTROLLERS.with(|map| {
        map.borrow_mut().insert(DISPLAY_PTR, ctrl);
    });
    assert!(!needs_wayland_wake());
    assert!(has_pending_wayland_events());

    // wayland_wake disarms wake_on_wayland_read while still sending one LayerPending wake to drain.
    let mut wake_state = wayland_wake::State::Watching;
    let effects: Vec<_> = wayland_wake::step(
        &mut wake_state,
        wayland_wake::Event::AboutToWait {
            wake_on_read: needs_wayland_wake(),
            has_pending_events: has_pending_wayland_events(),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        effects,
        vec![wayland_wake::Effect::SetWakeOnRead(false), wayland_wake::Effect::SendWake],
    );
    assert_eq!(wake_state, wayland_wake::State::Inactive);

    assert_eq!(
        super::app_drag::take_app_drag_for_display(DISPLAY_PTR, 10),
        vec![AppDragStep::End { drag_id, outside: false }],
    );
    assert!(!has_pending_wayland_events());

    // Pending FileStep on a dead controller must likewise keep has_pending_wayland_events() true.
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let c = map.get_mut(&DISPLAY_PTR).expect("controller");
        assert!(c.state.windows.push(10, token, FileStep::Leave));
    });
    assert!(!needs_wayland_wake());
    assert!(
        has_pending_wayland_events(),
        "queued FileStep on dead controller must still report pending events",
    );
    assert_eq!(
        super::app_drag::take_file_steps_for_display(DISPLAY_PTR, 10),
        vec![FileStep::Leave],
    );
    assert!(!has_pending_wayland_events());

    CONTROLLERS.with(|map| {
        map.borrow_mut().remove(&DISPLAY_PTR);
    });
    Ok(())
}

#[test]
fn dead_display_unlinks_clipboard_and_fails_queued_commands_without_timeout() -> std::io::Result<()>
{
    let _guard = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    const DISPLAY_PTR: usize = 0xdead_0101;
    let (mut ctrl, _server) = make_controller(DISPLAY_PTR)?;
    let _hold = ctrl.hold_clipboard(Arc::new(|| {}));
    assert!(has_clipboard());
    assert!(ctrl.clipboard_rx.is_some());

    let lost = Arc::new(AtomicUsize::new(0));
    let lost_cb = Arc::clone(&lost);
    let (write_tx, write_rx) = mpsc::channel();
    let write_cancelled = Arc::new(AtomicBool::new(false));
    assert!(send_clipboard(ClipboardCmd::Write {
        offer: ClipboardOffer::new().text("hello").on_lost(move || {
            lost_cb.fetch_add(1, Ordering::AcqRel);
        }),
        secret: false,
        cancelled: Arc::clone(&write_cancelled),
        reply: write_tx,
    }));

    let cancelled_lost = Arc::new(AtomicUsize::new(0));
    let cancelled_lost_cb = Arc::clone(&cancelled_lost);
    let (cwrite_tx, cwrite_rx) = mpsc::channel();
    assert!(send_clipboard(ClipboardCmd::Write {
        offer: ClipboardOffer::new().text("stale").on_lost(move || {
            cancelled_lost_cb.fetch_add(1, Ordering::AcqRel);
        }),
        secret: false,
        cancelled: Arc::new(AtomicBool::new(true)),
        reply: cwrite_tx,
    }));

    let (fmt_tx, fmt_rx) = mpsc::channel();
    assert!(send_clipboard(ClipboardCmd::Formats { reply: fmt_tx }));
    let (read_tx, read_rx) = mpsc::channel();
    assert!(send_clipboard(ClipboardCmd::Read {
        mime: "text/plain".into(),
        max_bytes: 64,
        reply: read_tx,
    }));
    let (clear_tx, clear_rx) = mpsc::channel();
    assert!(send_clipboard(ClipboardCmd::Clear { reply: clear_tx }));

    ctrl.mark_dead_and_abandon_clipboard(true);
    assert!(ctrl.is_dead());
    assert!(ctrl.clipboard_rx.is_none());
    assert!(!has_clipboard());

    assert!(write_cancelled.load(Ordering::Acquire));
    assert_eq!(lost.load(Ordering::Acquire), 1);
    assert!(matches!(write_rx.try_recv(), Ok(Err(_))));
    assert_eq!(cancelled_lost.load(Ordering::Acquire), 0);
    assert_eq!(cwrite_rx.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(fmt_rx.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(read_rx.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(clear_rx.try_recv(), Err(TryRecvError::Disconnected));

    let (late_tx, _late_rx) = mpsc::channel();
    assert!(!send_clipboard(ClipboardCmd::Formats { reply: late_tx }));
    Ok(())
}

fn make_controller_with_manager(display_ptr: usize) -> std::io::Result<(Controller, UnixStream)> {
    let (client, mut server) = UnixStream::pair()?;
    let server_thread = std::thread::spawn(move || {
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }
            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                let mut p = Vec::new();
                push_u32(&mut p, 1);
                push_str(&mut p, "wl_data_device_manager");
                push_u32(&mut p, 3);
                send_msg(&mut server, u32_at(&payload, 0), wl_registry::EVT_GLOBAL_OPCODE, &p).ok();
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
                break;
            }
        }
        server
    });
    let conn = Connection::from_socket(client).expect("socket connection");
    let (globals, queue) = registry_queue_init::<QueueState>(&conn).expect("registry init");
    let server = server_thread.join().expect("mock registry thread");
    let (reply_tx, reply_rx) = mpsc::channel();
    let mut state = QueueState::new(reply_tx, WakePool::default());
    state.manager =
        Some(globals.bind::<WlDataDeviceManager, _, _>(&queue.handle(), 3..=3, ()).expect("mgr"));
    let ctrl = Controller {
        display_ptr,
        liveness: Arc::new(AtomicBool::new(true)),
        conn,
        globals: Some(globals),
        queue,
        state,
        reply_rx,
        clipboard_holds: Vec::new(),
        clipboard_token: 1 << 63,
        clipboard_rx: None,
        display_clipboard: false,
        clipboard_serial: None,
        dead: false,
    };
    Ok((ctrl, server))
}

#[test]
fn mark_display_dead_unlinks_clipboard_before_fire_lost() -> std::io::Result<()> {
    let _guard = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    const DISPLAY_PTR: usize = 0xdead_0104;
    let (mut ctrl, _server) = make_controller_with_manager(DISPLAY_PTR)?;
    let _hold = ctrl.hold_clipboard(Arc::new(|| {}));
    assert!(has_clipboard());

    let owned_lost = Arc::new(AtomicUsize::new(0));
    let owned_lost_cb = Arc::clone(&owned_lost);
    let owned_saw_unlinked = Arc::new(AtomicBool::new(false));
    let owned_saw_unlinked_cb = Arc::clone(&owned_saw_unlinked);
    ctrl.set_test_clipboard(ClipboardOffer::new().text("owned").on_lost(move || {
        owned_lost_cb.fetch_add(1, Ordering::AcqRel);
        let (re_tx, _re_rx) = mpsc::channel();
        // Querying `owns_clipboard` / `needs_wayland_wake` also verifies `CONTROLLERS` is not held.
        let clean = !has_clipboard()
            && !owns_clipboard()
            && !needs_wayland_wake()
            && !send_clipboard(ClipboardCmd::Formats { reply: re_tx });
        owned_saw_unlinked_cb.store(clean, Ordering::Release);
    }));

    let queued_lost = Arc::new(AtomicUsize::new(0));
    let queued_lost_cb = Arc::clone(&queued_lost);
    let queued_saw_unlinked = Arc::new(AtomicBool::new(false));
    let queued_saw_unlinked_cb = Arc::clone(&queued_saw_unlinked);
    let (write_tx, write_rx) = mpsc::channel();
    let write_cancelled = Arc::new(AtomicBool::new(false));
    assert!(send_clipboard(ClipboardCmd::Write {
        offer: ClipboardOffer::new().text("queued").on_lost(move || {
            queued_lost_cb.fetch_add(1, Ordering::AcqRel);
            let (re_tx, _re_rx) = mpsc::channel();
            let clean = !has_clipboard()
                && !owns_clipboard()
                && !send_clipboard(ClipboardCmd::Formats { reply: re_tx });
            queued_saw_unlinked_cb.store(clean, Ordering::Release);
        }),
        secret: false,
        cancelled: Arc::clone(&write_cancelled),
        reply: write_tx,
    }));
    let (fmt_tx, fmt_rx) = mpsc::channel();
    assert!(send_clipboard(ClipboardCmd::Formats { reply: fmt_tx }));

    super::register_teardown();
    CONTROLLERS.with(|map| {
        map.borrow_mut().insert(DISPLAY_PTR, ctrl);
    });
    assert!(owns_clipboard());

    mark_display_dead(DISPLAY_PTR);

    assert!(!has_clipboard());
    assert!(!owns_clipboard());
    assert_eq!(owned_lost.load(Ordering::Acquire), 1);
    assert!(
        owned_saw_unlinked.load(Ordering::Acquire),
        "owned offer on_lost must observe clipboard unlinked, dead, and CONTROLLERS unlocked",
    );
    assert_eq!(queued_lost.load(Ordering::Acquire), 1);
    assert!(
        queued_saw_unlinked.load(Ordering::Acquire),
        "queued write on_lost must observe clipboard unlinked, dead, and CONTROLLERS unlocked",
    );
    assert!(write_cancelled.load(Ordering::Acquire));
    assert!(matches!(write_rx.try_recv(), Ok(Err(_))));
    assert_eq!(fmt_rx.try_recv(), Err(TryRecvError::Disconnected));

    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let c = map.get_mut(&DISPLAY_PTR).expect("controller");
        assert!(c.is_dead());
        assert!(c.clipboard_rx.is_none());
        let _ = c.hold_clipboard(Arc::new(|| {}));
        assert!(!has_clipboard(), "dead controller must not re-link CLIPBOARD");
        map.remove(&DISPLAY_PTR);
    });
    let (late_tx, _late_rx) = mpsc::channel();
    assert!(!send_clipboard(ClipboardCmd::Formats { reply: late_tx }));
    Ok(())
}

#[test]
fn drag_source_on_display_lost_resets_active_state_and_fires_cancelled_without_wire_destroy()
-> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let server_thread = std::thread::spawn(move || {
        let mut registries = HashSet::new();
        let mut managers = HashSet::new();
        let mut devices = HashSet::new();
        let mut sources = HashSet::new();
        let mut compositors = HashSet::new();
        let mut surfaces = HashSet::new();
        let mut shms = HashSet::new();
        let mut pools = HashSet::new();
        let mut buffers = HashSet::new();
        let mut saw_start_drag = false;
        let mut destroy_count = 0usize;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }
            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                let reg = u32_at(&payload, 0);
                registries.insert(reg);
                for (name, iface, ver) in [
                    (1u32, "wl_seat", 5u32),
                    (2, "wl_data_device_manager", 3),
                    (3, "wl_compositor", 4),
                    (4, "wl_shm", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg, wl_registry::EVT_GLOBAL_OPCODE, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if registries.contains(&sender)
                && opcode == wl_registry::REQ_BIND_OPCODE
                && payload.len() >= 8
            {
                let name = u32_at(&payload, 0);
                let new_id_off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= new_id_off + 4 {
                    let id = u32_at(&payload, new_id_off);
                    match name {
                        2 => { managers.insert(id); }
                        3 => { compositors.insert(id); }
                        4 => { shms.insert(id); }
                        _ => {}
                    }
                }
            } else if managers.contains(&sender)
                && opcode == wl_data_device_manager::REQ_CREATE_DATA_SOURCE_OPCODE
                && payload.len() >= 4
            {
                sources.insert(u32_at(&payload, 0));
            } else if managers.contains(&sender)
                && opcode == wl_data_device_manager::REQ_GET_DATA_DEVICE_OPCODE
                && payload.len() >= 8
            {
                devices.insert(u32_at(&payload, 0));
            } else if devices.contains(&sender)
                && opcode == wl_data_device::REQ_START_DRAG_OPCODE
                && payload.len() >= 16
            {
                saw_start_drag = true;
            } else if compositors.contains(&sender)
                && opcode == wl_compositor::REQ_CREATE_SURFACE_OPCODE
                && payload.len() >= 4
            {
                surfaces.insert(u32_at(&payload, 0));
            } else if shms.contains(&sender)
                && opcode == wl_shm::REQ_CREATE_POOL_OPCODE
                && payload.len() >= 8
            {
                pools.insert(u32_at(&payload, 0));
            } else if pools.contains(&sender)
                && opcode == wl_shm_pool::REQ_CREATE_BUFFER_OPCODE
                && payload.len() >= 24
            {
                buffers.insert(u32_at(&payload, 0));
            } else if (sources.contains(&sender) && opcode == wl_data_source::REQ_DESTROY_OPCODE)
                || (surfaces.contains(&sender) && opcode == wl_surface::REQ_DESTROY_OPCODE)
                || (pools.contains(&sender) && opcode == wl_shm_pool::REQ_DESTROY_OPCODE)
                || (buffers.contains(&sender) && opcode == wl_buffer::REQ_DESTROY_OPCODE)
            {
                destroy_count += 1;
            }
        }
        (saw_start_drag, sources.len(), surfaces.len(), destroy_count)
    });

    let conn = Connection::from_socket(client).expect("socket connection");
    let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).expect("registry init");
    let qh = queue.handle();
    let (reply_tx, _reply_rx) = mpsc::channel();
    let mut state = QueueState::new(reply_tx, WakePool::default());
    let manager = globals.bind::<WlDataDeviceManager, _, _>(&qh, 3..=3, ()).expect("manager");
    let seat = globals.bind::<WlSeat, _, _>(&qh, 5..=5, 1u32).expect("seat");
    let device = manager.get_data_device(&seat, &qh, 1u32);
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 4..=4, ()).expect("compositor");
    let origin = compositor.create_surface(&qh, ());

    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let outcomes_cb = Arc::clone(&outcomes);
    let icon = PreparedIcon {
        width: 2,
        height: 2,
        argb8888: vec![0xff; 2 * 2 * 4],
        buffer_scale: 1,
        logical_size: (2, 2),
        viewport_size: None,
        offset: (0, 0),
    };
    let wakers = WakePool::default();
    let mut needs_flush = false;
    state.drag_source.start_drag(
        &manager,
        Some(&globals),
        &device,
        &origin,
        1,
        1,
        42,
        false,
        vec![OfferedMime::eager("text/plain".into(), Arc::from(b"hi".as_slice()))],
        1,
        Some(icon),
        Box::new(move |outcome| outcomes_cb.lock().unwrap().push(outcome)),
        &qh,
        &wakers,
        &mut needs_flush,
    );
    assert!(state.drag_source.is_active());
    assert!(state.drag_source.mutes_drop_in(1));
    queue.flush().expect("flush start_drag");

    state.drag_source.on_display_lost();
    assert!(!state.drag_source.is_active());
    assert!(!state.drag_source.mutes_drop_in(1));
    assert_eq!(*outcomes.lock().unwrap(), vec![DragOutcome::Cancelled]);

    // Repeat calls stay idle and never invoke `on_drag_end` a second time.
    state.drag_source.on_display_lost();
    assert_eq!(*outcomes.lock().unwrap(), vec![DragOutcome::Cancelled]);

    queue.roundtrip(&mut state).expect("roundtrip");
    drop((origin, compositor, device, seat, manager, state, globals, queue, conn));
    let (saw_start_drag, source_count, surface_count, destroy_count) =
        server_thread.join().expect("server thread");
    assert!(saw_start_drag, "expected wl_data_device.start_drag on wire");
    assert_eq!(source_count, 1, "expected one wl_data_source");
    assert_eq!(surface_count, 2, "expected origin and icon wl_surface");
    assert_eq!(destroy_count, 0, "on_display_lost must not emit wire destroy requests");
    Ok(())
}

#[test]
fn display_liveness_token_marks_controller_dead_on_clean_disconnect() -> std::io::Result<()> {
    const DISPLAY_PTR: usize = 0xdead_0103;
    let _live = teardown::mark_display_live(DISPLAY_PTR);
    let (mut ctrl, _server) = make_controller(DISPLAY_PTR)?;
    ctrl.liveness = teardown::display_liveness(DISPLAY_PTR);
    let _token = ctrl.register(10, Arc::new(|| {}));
    assert!(!ctrl.dead);
    assert!(!ctrl.is_dead());
    assert!(ctrl.needs_wayland_wake());

    // Keep `ctrl` outside `CONTROLLERS` so `mark_display_dead` only flips the generation token,
    // mirroring a clean `wl_display_disconnect` where `last_error()` stays `None`.
    teardown::mark_display_dead(DISPLAY_PTR);
    assert!(!ctrl.dead);
    assert!(ctrl.is_dead());
    assert!(!ctrl.needs_wayland_wake());

    // A later display reusing the same address receives a fresh token; this controller stays dead.
    let _reused = teardown::mark_display_live(DISPLAY_PTR);
    assert!(ctrl.is_dead());
    assert!(ctrl.pump());
    assert!(ctrl.dead);

    teardown::mark_display_dead(DISPLAY_PTR);
    Ok(())
}
