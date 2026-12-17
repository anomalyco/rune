use std::time::Duration;

use super::{HookTable, SYNC_TIMEOUT, SyncOutcome};

#[test]
fn teardown_sync_timeout_is_bounded() {
    assert!(SYNC_TIMEOUT >= Duration::from_millis(50));
    assert!(SYNC_TIMEOUT <= Duration::from_secs(1));
    assert_ne!(SyncOutcome::Answered, SyncOutcome::TimedOut);
}

#[test]
fn hook_table_runs_in_slot_order_is_idempotent_and_skips_unregistered_slots() {
    use std::cell::RefCell;

    thread_local! {
        static LOG: RefCell<Vec<(&'static str, usize)>> = const { RefCell::new(Vec::new()) };
    }
    fn first(v: usize) { LOG.with(|l| l.borrow_mut().push(("first", v))); }
    fn first_dup(v: usize) { LOG.with(|l| l.borrow_mut().push(("first_dup", v))); }
    fn third(v: usize) { LOG.with(|l| l.borrow_mut().push(("third", v))); }

    let table: HookTable<fn(usize), 4> = HookTable::new();
    table.for_each(|hook| hook(1));
    table.call_one(2, |hook| hook(2));
    table.call_one(99, |hook| hook(99));
    LOG.with(|l| assert!(l.borrow().is_empty()));

    table.register(2, third);
    table.register(0, first);
    table.register(0, first_dup);
    table.register(99, first_dup);

    table.call_one(1, |hook| hook(7));
    table.call_one(2, |hook| hook(8));
    table.for_each(|hook| hook(9));
    table.for_each(|hook| hook(10));

    LOG.with(|l| {
        assert_eq!(
            *l.borrow(),
            vec![("third", 8), ("first", 9), ("third", 9), ("first", 10), ("third", 10)],
        );
        l.borrow_mut().clear();
    });
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire_tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::thread;
    use std::time::Duration;

    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle, XlibDisplayHandle};
    use rune_core::linux_wayland::Connection;

    use super::super::{SyncOutcome, sync_connection, sync_display};

    fn read_sync_callback_id(server: &mut UnixStream) -> std::io::Result<u32> {
        let mut buf = [0u8; 12];
        server.read_exact(&mut buf)?;
        let obj_id = u32::from_ne_bytes(buf[0..4].try_into().unwrap());
        let size_op = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
        let opcode = size_op & 0xffff;
        let cb_id = u32::from_ne_bytes(buf[8..12].try_into().unwrap());
        assert_eq!(obj_id, 1, "wl_display object id");
        assert_eq!(opcode, 0, "wl_display.sync opcode");
        Ok(cb_id)
    }

    fn send_callback_done(server: &mut UnixStream, callback_id: u32, serial: u32) -> std::io::Result<()> {
        let mut msg = [0u8; 12];
        msg[0..4].copy_from_slice(&callback_id.to_ne_bytes());
        msg[4..8].copy_from_slice(&(12u32 << 16).to_ne_bytes());
        msg[8..12].copy_from_slice(&serial.to_ne_bytes());
        server.write_all(&msg)
    }

    #[test]
    fn non_wayland_display_handle_returns_not_wayland() {
        let xlib = RawDisplayHandle::Xlib(XlibDisplayHandle::new(None, 0));
        assert_eq!(sync_display(xlib, Duration::from_millis(50)), SyncOutcome::NotWayland);
    }

    #[test]
    fn sync_display_completes_when_compositor_answers_wl_callback_done() -> std::io::Result<()> {
        let (client, mut server) = UnixStream::pair()?;
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let peer = thread::spawn(move || -> std::io::Result<()> {
            let cb_id = read_sync_callback_id(&mut server)?;
            send_callback_done(&mut server, cb_id, 7)?;
            Ok(())
        });
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.backend().display_ptr().cast()).expect("non-null wl_display"),
        ));
        let outcome = sync_display(display, Duration::from_millis(500));
        peer.join().expect("server thread panicked")?;
        assert_eq!(outcome, SyncOutcome::Answered);
        Ok(())
    }

    #[test]
    fn sync_connection_fails_promptly_when_compositor_closes_socket() -> std::io::Result<()> {
        let (client, server) = UnixStream::pair()?;
        let Ok(conn) = Connection::from_socket(client) else {
            return Ok(());
        };
        drop(server);
        let started = crate::time::now();
        let outcome = sync_connection(&conn, Duration::from_secs(2));
        assert_eq!(outcome, SyncOutcome::Failed);
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[test]
    fn sync_connection_times_out_cleanly_when_compositor_is_silent() -> std::io::Result<()> {
        let (client, _silent_server) = UnixStream::pair()?;
        let Ok(conn) = Connection::from_socket(client) else {
            return Ok(());
        };
        let started = crate::time::now();
        let outcome = sync_connection(&conn, Duration::from_millis(40));
        assert_eq!(outcome, SyncOutcome::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(30));
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[test]
    fn mark_display_dead_and_shutdown_globals_cover_transient_and_foreign() -> std::io::Result<()> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use rune_core::linux_wayland::globals::{GlobalListContents, registry_queue_init};
        use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
        use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
        use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
        use rune_core::linux_wayland::{Dispatch, Proxy, QueueHandle};
        use winit::raw_window_handle::{RawWindowHandle, WaylandWindowHandle};

        use super::super::{mark_display_dead, shutdown_globals};
        use crate::platform::wayland::transient;
        use crate::platform::wayland::wire_test_support::{
            push_str, push_u32, send_done, send_msg, u32_at,
        };
        use crate::window::spec::TransientOutcome;

        #[derive(Default)]
        struct HostState;
        impl Dispatch<WlRegistry, GlobalListContents> for HostState {
            fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl Dispatch<WlCompositor, ()> for HostState {
            fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl Dispatch<WlSurface, ()> for HostState {
            fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        fn spawn_compositor(mut server: UnixStream) -> (Arc<AtomicUsize>, thread::JoinHandle<()>) {
            let destroys = Arc::new(AtomicUsize::new(0));
            let destroys_bg = Arc::clone(&destroys);
            let handle = thread::spawn(move || {
                let mut registries = Vec::<u32>::new();
                let mut importer_id = 0u32;
                let mut exporter_id = 0u32;
                let mut children = Vec::<u32>::new();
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
                        let reg_id = u32_at(&payload, 0);
                        registries.push(reg_id);
                        for (name, iface, ver) in [
                            (1u32, "wl_compositor", 6u32),
                            (2, "zxdg_importer_v2", 1),
                            (3, "zxdg_exporter_v2", 1),
                        ] {
                            let mut p = Vec::new();
                            push_u32(&mut p, name);
                            push_str(&mut p, iface);
                            push_u32(&mut p, ver);
                            send_msg(&mut server, reg_id, 0, &p).ok();
                        }
                    } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                        send_done(&mut server, u32_at(&payload, 0), 0).ok();
                    } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                        let name = u32_at(&payload, 0);
                        let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                        if payload.len() >= off + 4 {
                            let bound = u32_at(&payload, off);
                            if name == 2 {
                                importer_id = bound;
                            } else if name == 3 {
                                exporter_id = bound;
                            }
                        }
                    } else if (sender == importer_id && importer_id != 0)
                        || (sender == exporter_id && exporter_id != 0)
                    {
                        if opcode == 0 {
                            destroys_bg.fetch_add(1, Ordering::AcqRel);
                        } else if opcode == 1 && payload.len() >= 4 {
                            children.push(u32_at(&payload, 0));
                        }
                    } else if children.contains(&sender) && opcode == 0 {
                        destroys_bg.fetch_add(1, Ordering::AcqRel);
                    }
                }
            });
            (destroys, handle)
        }

        shutdown_globals();
        let (c1, s1) = UnixStream::pair()?;
        let (c2, s2) = UnixStream::pair()?;
        let (destroys1, t1) = spawn_compositor(s1);
        let (destroys2, t2) = spawn_compositor(s2);
        let (Ok(host1), Ok(host2)) = (Connection::from_socket(c1), Connection::from_socket(c2)) else {
            return Ok(());
        };
        let (g1, q1) = registry_queue_init::<HostState>(&host1).expect("host1 globals");
        let (g2, q2) = registry_queue_init::<HostState>(&host2).expect("host2 globals");
        let comp1 = g1.bind::<WlCompositor, _, _>(&q1.handle(), 1..=6, ()).expect("comp1");
        let comp2 = g2.bind::<WlCompositor, _, _>(&q2.handle(), 1..=6, ()).expect("comp2");
        let surf1 = comp1.create_surface(&q1.handle(), ());
        let surf2 = comp2.create_surface(&q2.handle(), ());
        q1.flush().expect("flush 1");
        q2.flush().expect("flush 2");

        let ptr1 = host1.display().id().as_ptr() as usize;
        let ptr2 = host2.display().id().as_ptr() as usize;
        let disp1 = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host1.display().id().as_ptr().cast()).expect("disp1"),
        ));
        let disp2 = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host2.display().id().as_ptr().cast()).expect("disp2"),
        ));
        let win1 = RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(surf1.id().as_ptr().cast()).expect("surf1"),
        ));
        let win2 = RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(surf2.id().as_ptr().cast()).expect("surf2"),
        ));

        let (guard1, out1) = transient::wire::attach_raw(disp1, win1, None, transient::wire::RawParent::Foreign("h1"), false);
        let (guard2, out2) = transient::wire::attach_raw(disp2, win2, None, transient::wire::RawParent::Foreign("h2"), false);
        assert_eq!(out1, TransientOutcome::Applied);
        assert_eq!(out2, TransientOutcome::Applied);
        #[cfg(target_os = "linux")]
        {
            crate::platform::wayland::foreign::wire::window_focus_raw(disp1, win1, true);
            assert!(crate::platform::wayland::foreign::wire::has_controller(ptr1));
        }

        // Only ptr1 is marked dead; ptr2 remains live until shutdown_globals tears it down cleanly.
        mark_display_dead(ptr1);
        assert!(transient::wire::is_display_dead(ptr1));
        assert!(!transient::wire::is_display_dead(ptr2));
        #[cfg(target_os = "linux")]
        assert!(crate::platform::wayland::foreign::wire::is_display_dead(ptr1));

        drop(guard2);
        shutdown_globals();
        assert!(!transient::wire::has_controller(ptr1));
        assert!(!transient::wire::has_controller(ptr2));
        #[cfg(target_os = "linux")]
        assert!(!crate::platform::wayland::foreign::wire::has_controller(ptr1));
        drop(guard1);

        host1.roundtrip().expect("roundtrip 1");
        host2.roundtrip().expect("roundtrip 2");
        assert_eq!(destroys1.load(Ordering::Acquire), 0, "dead display must send zero destroys");
        assert!(destroys2.load(Ordering::Acquire) >= 2, "live display must destroy imported + importer");

        drop((surf1, comp1, g1, q1, host1, surf2, comp2, g2, q2, host2));
        t1.join().unwrap();
        t2.join().unwrap();
        Ok(())
    }

    #[test]
    fn display_liveness_survives_address_reuse_and_over_64_cycles() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use super::super::{display_liveness, mark_display_dead, mark_display_live};

        // Null display pointer is always dead.
        assert!(!display_liveness(0).load(Ordering::Acquire));
        assert!(!mark_display_live(0).load(Ordering::Acquire));
        mark_display_dead(0);

        let reused_ptr = 0xdead_0001_usize;
        let sibling_ptr = 0xdead_0002_usize;
        let sibling_token = mark_display_live(sibling_ptr);
        let mut dead_tokens: Vec<Arc<AtomicBool>> = Vec::new();

        // Exercise > 64 display lifetimes reusing the exact same heap address.
        for cycle in 0..80 {
            let live = if cycle % 2 == 0 {
                mark_display_live(reused_ptr)
            } else {
                display_liveness(reused_ptr)
            };
            let shared = display_liveness(reused_ptr);
            assert!(Arc::ptr_eq(&live, &shared));
            assert!(live.load(Ordering::Acquire));
            assert!(sibling_token.load(Ordering::Acquire));
            for old in &dead_tokens {
                assert!(
                    !old.load(Ordering::Acquire),
                    "reusing display address on cycle {cycle} must never resurrect prior dead tokens",
                );
            }
            mark_display_dead(reused_ptr);
            assert!(!live.load(Ordering::Acquire));
            assert!(sibling_token.load(Ordering::Acquire));
            dead_tokens.push(live);
        }

        // Replacing an unmarked live entry with `mark_display_live` also retires the old token.
        let prev = display_liveness(reused_ptr);
        assert!(prev.load(Ordering::Acquire));
        let fresh = mark_display_live(reused_ptr);
        assert!(!prev.load(Ordering::Acquire));
        assert!(fresh.load(Ordering::Acquire));
        for old in &dead_tokens {
            assert!(!old.load(Ordering::Acquire));
        }

        mark_display_dead(reused_ptr);
        mark_display_dead(sibling_ptr);
        assert!(!fresh.load(Ordering::Acquire));
        assert!(!sibling_token.load(Ordering::Acquire));
    }

    /// Mock Wayland compositor advertising globals for all foreign-display holders:
    /// `wl_compositor`, `zwp_primary_selection_device_manager_v1`, `wl_seat`, `wp_presentation`,
    /// `zxdg_output_manager_v1`, `wl_output`, `xdg_activation_v1`, and `wl_shm`.
    fn spawn_all_holders_compositor(
        mut server: UnixStream,
    ) -> (
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        thread::JoinHandle<()>,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use crate::platform::wayland::wire_test_support::{
            push_str, push_u32, send_done, send_msg, u32_at,
        };

        let armed = Arc::new(AtomicBool::new(false));
        let post_mark_msgs = Arc::new(AtomicUsize::new(0));
        let armed_bg = Arc::clone(&armed);
        let post_bg = Arc::clone(&post_mark_msgs);
        let handle = thread::spawn(move || {
            let mut registries = Vec::<u32>::new();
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
                if armed_bg.load(Ordering::Acquire) && !(sender == 1 && opcode == 0) {
                    post_bg.fetch_add(1, Ordering::AcqRel);
                }
                if sender == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg_id = u32_at(&payload, 0);
                    registries.push(reg_id);
                    for (name, iface, ver) in [
                        (1u32, "wl_compositor", 4u32),
                        (2, "zwp_primary_selection_device_manager_v1", 1),
                        (3, "wl_seat", 5),
                        (4, "wp_presentation", 1),
                        (5, "zxdg_output_manager_v1", 3),
                        (6, "wl_output", 4),
                        (7, "xdg_activation_v1", 1),
                        (8, "wl_shm", 1),
                        (9, "org_kde_kwin_appmenu_manager", 2),
                    ] {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg_id, 0, &p).ok();
                    }
                } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                    send_done(&mut server, u32_at(&payload, 0), 0).ok();
                } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                    if payload.len() >= off + 4 && name == 4 {
                        let bound = u32_at(&payload, off);
                        // Mandatory `wp_presentation.clock_id` event sent immediately on bind.
                        send_msg(&mut server, bound, 0, &1u32.to_ne_bytes()).ok();
                    }
                }
            }
        });
        (armed, post_mark_msgs, handle)
    }

    #[allow(unsafe_code)]
    fn run_all_foreign_holders_teardown(disconnect_host_first: bool) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        use rune_core::linux_wayland::backend::{Backend, ObjectId};
        use rune_core::linux_wayland::globals::{GlobalListContents, registry_queue_init};
        use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
        use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
        use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
        use rune_core::linux_wayland::{Dispatch, Proxy, QueueHandle};
        use winit::raw_window_handle::{RawWindowHandle, WaylandWindowHandle};

        use super::super::{mark_display_dead, mark_display_live, shutdown_globals};
        use crate::open_url::Link;
        use crate::platform::activation::{Activator, ActivatorSlot};
        use crate::platform::wayland::{presentation, primary_selection};

        #[derive(Default)]
        struct HostState;
        impl Dispatch<WlRegistry, GlobalListContents> for HostState {
            fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl Dispatch<WlCompositor, ()> for HostState {
            fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl Dispatch<WlSurface, ()> for HostState {
            fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        shutdown_globals();
        let (client, server) = UnixStream::pair()?;
        let (armed, post_mark_msgs, comp_thread) = spawn_all_holders_compositor(server);
        let Ok(host) = Connection::from_socket(client) else {
            drop(comp_thread);
            return Ok(());
        };
        let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
        let comp = globals.bind::<WlCompositor, _, _>(&host_queue.handle(), 1..=4, ()).expect("comp");
        let surf = comp.create_surface(&host_queue.handle(), ());
        host_queue.flush().expect("flush host");

        let display_raw_ptr = host.backend().display_ptr();
        let display_ptr = display_raw_ptr as usize;
        let liveness = mark_display_live(display_ptr);
        assert!(liveness.load(Ordering::Acquire));
        let disp = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(display_raw_ptr.cast()).expect("non-null wl_display"),
        ));
        let win = RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(surf.id().as_ptr().cast()).expect("non-null wl_surface"),
        ));

        // 1. primary_selection::wire::Controller
        primary_selection::wire::ensure_for_display(disp);
        assert!(primary_selection::wire::has_controller(display_ptr));

        // 2. presentation::wire::DisplayController + SurfacePresentation
        let surf_pres = presentation::wire::SurfacePresentation::from_raw_handles(disp, win)
            .expect("presentation bound");
        assert!(presentation::wire::has_controller(display_ptr));

        // 2b. wayland::appmenu::SurfaceAppMenu (org_kde_kwin_appmenu on SharedGlobals)
        let mut surf_appmenu = crate::platform::wayland::appmenu::SurfaceAppMenu::from_raw_handles(disp, win)
            .expect("appmenu bound");
        assert!(surf_appmenu.set_address(":1.77", "/MenuBar/1"));

        // 4a. platform::activation::Activator (with a pending external-link token for FlushAll)
        // SAFETY: `host` owns the live `wl_display` while binding; `mark_display_dead` runs
        // before `host` drops so teardown never touches freed display memory.
        let guest_act = Connection::from_backend(unsafe { Backend::from_foreign_display(display_raw_ptr) });
        let guest_act_backend = guest_act.backend();
        // SAFETY: `surf` is a live `wl_surface` created on `host` and alive across binding.
        let surf_id_1 = unsafe { ObjectId::from_ptr(WlSurface::interface(), surf.id().as_ptr()) }
            .expect("surface id 1");
        let guest_surf_1 = WlSurface::from_id(&guest_act, surf_id_1).expect("guest surf 1");
        let mut activator = Activator::from_connection(guest_act, guest_surf_1).expect("activator bound");
        let pending_launch = activator.request_external_link(
            Link { url: "https://example.com/teardown".into(), same_tab: false, redact_logs: false, opened: None },
            None,
            true,
            crate::time::now(),
        );
        assert!(pending_launch.is_empty(), "external link token request should stay pending");

        // 4b. platform::activation::bind::PendingBind (via ActivatorSlot::Binding)
        // SAFETY: `host` owns the live `wl_display` while binding; `mark_display_dead` runs
        // before `host` drops so teardown never touches freed display memory.
        let guest_bind = Connection::from_backend(unsafe { Backend::from_foreign_display(display_raw_ptr) });
        // SAFETY: `surf` is a live `wl_surface` created on `host` and alive across binding.
        let surf_id_2 = unsafe { ObjectId::from_ptr(WlSurface::interface(), surf.id().as_ptr()) }
            .expect("surface id 2");
        let guest_surf_2 = WlSurface::from_id(&guest_bind, surf_id_2).expect("guest surf 2");
        let mut pending_slot = ActivatorSlot::default();
        assert!(pending_slot.request_flash_from_connection(
            guest_bind,
            guest_surf_2,
            Duration::from_secs(5),
            crate::time::now(),
        ));

        // 5. platform::cpu_frames::wayland::Frames (with live WlShmPool + WlBuffer + mmap)
        #[cfg(target_os = "linux")]
        let cpu_frames = {
            let mut frames = crate::platform::cpu_frames::Frames::new_wayland_for_test(
                display_raw_ptr.cast(),
                surf.id().as_ptr().cast(),
                (64, 64),
                true,
            )
            .expect("cpu frames bound");
            assert!(frames.begin((64, 64)).is_some(), "allocate shm pool buffer");
            frames
        };

        // Flush all bind traffic and verify the compositor connection is clean (`last_error == None`).
        host.roundtrip().expect("barrier before mark_display_dead");
        assert!(host.backend().last_error().is_none(), "clean live display has no last_error");

        mark_display_dead(display_ptr);
        assert!(!liveness.load(Ordering::Acquire));

        if disconnect_host_first {
            // Simulate a clean `wl_display_disconnect` while every foreign holder still survives.
            drop((surf, comp, globals, host_queue, host));
            comp_thread.join().expect("compositor thread panicked");

            // Prove `foreign_connection_is_dead` stays `false` after a clean disconnect, so the
            // generation-scoped liveness token is what prevents post-disconnect libwayland calls.
            assert!(
                guest_act_backend.last_error().is_none(),
                "clean host wl_display_disconnect leaves guest backend last_error == None",
            );

            // Simulate `Host::drop` flushing pending activation links before `Activator::drop`.
            let flushed = activator.flush_external_links();
            assert_eq!(flushed.len(), 1);
            assert!(flushed[0].1.is_none());
            activator.cancel();

            shutdown_globals();
            assert!(!primary_selection::wire::has_controller(display_ptr));
            assert!(!presentation::wire::has_controller(display_ptr));
            assert!(!surf_appmenu.set_address(":1.77", "/MenuBar/2"));
            surf_appmenu.clear_address();
            drop(surf_appmenu);
            drop(surf_pres);
            drop(activator);
            drop(guest_act_backend);
            drop(pending_slot);
            #[cfg(target_os = "linux")]
            drop(cpu_frames);
        } else {
            armed.store(true, Ordering::Release);

            let flushed = activator.flush_external_links();
            assert_eq!(flushed.len(), 1);
            assert!(flushed[0].1.is_none());
            activator.cancel();

            shutdown_globals();
            assert!(!primary_selection::wire::has_controller(display_ptr));
            assert!(!presentation::wire::has_controller(display_ptr));
            assert!(!surf_appmenu.set_address(":1.77", "/MenuBar/2"));
            surf_appmenu.clear_address();
            drop(surf_appmenu);
            drop(surf_pres);
            drop(activator);
            drop(guest_act_backend);
            drop(pending_slot);
            #[cfg(target_os = "linux")]
            drop(cpu_frames);

            host.roundtrip().expect("barrier after dead holder drops");
            assert_eq!(
                post_mark_msgs.load(Ordering::Acquire),
                0,
                "marked-dead foreign holders must send zero protocol requests on flush/drop",
            );

            drop((surf, comp, globals, host_queue, host));
            comp_thread.join().expect("compositor thread panicked");
        }
        Ok(())
    }

    #[test]
    fn mark_display_dead_skips_protocol_destroys_for_all_foreign_holders() -> std::io::Result<()> {
        run_all_foreign_holders_teardown(false)
    }

    #[test]
    fn ready_display_tracks_live_generation_thread_locally_and_clears_on_dead_or_shutdown() {
        use super::super::{
            mark_display_dead, mark_display_live, mark_display_ready, ready_display,
            shutdown_globals,
        };

        const PTR: usize = 0xdead_0099;
        assert_eq!(ready_display(), None);
        mark_display_ready(0);
        mark_display_ready(PTR);
        assert_eq!(ready_display(), None, "unmarked display must not become ready");

        let _gen1 = mark_display_live(PTR);
        mark_display_ready(PTR);
        assert_eq!(ready_display(), Some(PTR));
        // Thread-local: other threads never observe the UI thread's `wl_display*`.
        assert_eq!(thread::spawn(ready_display).join().unwrap(), None);

        // New generation at the same address retires the prior ready token immediately.
        let _gen2 = mark_display_live(PTR);
        assert_eq!(ready_display(), None);
        mark_display_ready(PTR);
        assert_eq!(ready_display(), Some(PTR));

        // Cross-thread `mark_display_dead` invalidates the token without waiting for UI-thread clear.
        thread::spawn(move || mark_display_dead(PTR)).join().unwrap();
        assert_eq!(ready_display(), None);
        mark_display_ready(PTR);
        assert_eq!(ready_display(), None, "dead display must not become ready");

        // `shutdown_globals` clears the calling thread's ready display entry.
        let _gen3 = mark_display_live(PTR);
        mark_display_ready(PTR);
        assert_eq!(ready_display(), Some(PTR));
        shutdown_globals();
        assert_eq!(ready_display(), None);
        mark_display_dead(PTR);
    }

    #[test]
    fn mark_display_dead_survives_clean_host_disconnect_for_all_foreign_holders() -> std::io::Result<()> {
        run_all_foreign_holders_teardown(true)
    }
}
