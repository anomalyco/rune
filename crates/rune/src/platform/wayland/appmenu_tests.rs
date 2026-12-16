use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rune_core::linux_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use winit::raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};

use super::SurfaceAppMenu;
use crate::platform::wayland::teardown::{mark_display_dead, mark_display_live, shutdown_globals};
use crate::platform::wayland::wire_test_support::{push_str, push_u32, send_done, send_msg, u32_at};

#[derive(Default)]
struct HostState;
impl Dispatch<WlRegistry, GlobalListContents> for HostState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlCompositor, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: <WlCompositor as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: <WlSurface as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[derive(Default)]
struct RecordedWire {
    creates: AtomicUsize,
    manager_releases: AtomicUsize,
    appmenu_releases: AtomicUsize,
    addresses: Mutex<Vec<(String, String)>>,
    post_mark_msgs: AtomicUsize,
    armed: AtomicBool,
}

fn read_wl_str(buf: &[u8], offset: usize) -> Option<(String, usize)> {
    if buf.len() < offset + 4 {
        return None;
    }
    let len = u32_at(buf, offset) as usize;
    let start = offset + 4;
    let padded = (len + 3) & !3;
    if len == 0 || buf.len() < start + padded {
        return None;
    }
    let s = std::str::from_utf8(&buf[start..start + len - 1]).ok()?.to_owned();
    Some((s, start + padded))
}

fn spawn_appmenu_compositor(
    mut server: UnixStream,
    appmenu_version: Option<u32>,
) -> (Arc<RecordedWire>, thread::JoinHandle<()>) {
    let rec = Arc::new(RecordedWire::default());
    let rec_bg = Arc::clone(&rec);
    let handle = thread::spawn(move || {
        let mut registries = Vec::<u32>::new();
        let mut manager_id = 0u32;
        let mut appmenu_ids = Vec::<u32>::new();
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
            if rec_bg.armed.load(Ordering::Acquire) && !(sender == 1 && opcode == 0) {
                rec_bg.post_mark_msgs.fetch_add(1, Ordering::AcqRel);
            }
            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.push(reg_id);
                let mut globals = vec![(1u32, "wl_compositor", 4u32)];
                if let Some(ver) = appmenu_version {
                    globals.push((2, "org_kde_kwin_appmenu_manager", ver));
                }
                for (name, iface, ver) in globals {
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
                if payload.len() >= off + 4 && name == 2 {
                    manager_id = u32_at(&payload, off);
                }
            } else if sender == manager_id && manager_id != 0 {
                if opcode == 0 && payload.len() >= 8 {
                    let new_id = u32_at(&payload, 0);
                    appmenu_ids.push(new_id);
                    rec_bg.creates.fetch_add(1, Ordering::AcqRel);
                } else if opcode == 1 {
                    rec_bg.manager_releases.fetch_add(1, Ordering::AcqRel);
                }
            } else if appmenu_ids.contains(&sender) {
                if opcode == 0 {
                    if let Some((svc, next)) = read_wl_str(&payload, 0)
                        && let Some((path, _)) = read_wl_str(&payload, next)
                    {
                        rec_bg.addresses.lock().unwrap().push((svc, path));
                    }
                } else if opcode == 1 {
                    rec_bg.appmenu_releases.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
    });
    (rec, handle)
}

#[test]
fn absent_kde_appmenu_global_returns_none_without_requests() -> std::io::Result<()> {
    shutdown_globals();
    let (client, server) = UnixStream::pair()?;
    let (rec, comp_thread) = spawn_appmenu_compositor(server, None);
    let Ok(host) = Connection::from_socket(client) else {
        drop(comp_thread);
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let comp = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=4, ()).expect("comp");
    let surf = comp.create_surface(&queue.handle(), ());
    queue.flush().expect("flush");

    let disp_ptr = host.backend().display_ptr();
    let _live = mark_display_live(disp_ptr as usize);
    let disp = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(disp_ptr.cast()).unwrap(),
    ));
    let win = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surf.id().as_ptr().cast()).unwrap(),
    ));

    assert!(SurfaceAppMenu::from_raw_handles(disp, win).is_none());
    host.roundtrip().expect("roundtrip");
    assert_eq!(rec.creates.load(Ordering::Acquire), 0);
    assert!(rec.addresses.lock().unwrap().is_empty());

    mark_display_dead(disp_ptr as usize);
    drop((surf, comp, globals, queue, host));
    comp_thread.join().unwrap();
    Ok(())
}

#[test]
fn kde_appmenu_v2_sets_dedups_updates_and_releases_manager_and_surface() -> std::io::Result<()> {
    shutdown_globals();
    let (client, server) = UnixStream::pair()?;
    let (rec, comp_thread) = spawn_appmenu_compositor(server, Some(2));
    let Ok(host) = Connection::from_socket(client) else {
        drop(comp_thread);
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let comp = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=4, ()).expect("comp");
    let surf = comp.create_surface(&queue.handle(), ());
    queue.flush().expect("flush");

    let disp_ptr = host.backend().display_ptr();
    let _live = mark_display_live(disp_ptr as usize);
    let disp = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(disp_ptr.cast()).unwrap(),
    ));
    let win = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surf.id().as_ptr().cast()).unwrap(),
    ));

    let mut menu = SurfaceAppMenu::from_raw_handles(disp, win).expect("v2 appmenu bound");
    assert!(menu.set_address(":1.42", "/MenuBar/1"));
    assert!(menu.set_address(":1.42", "/MenuBar/1"), "dedup identical address");
    assert!(menu.set_address(":1.42", "/MenuBar/2"));
    menu.clear_address();
    drop(menu);

    host.roundtrip().expect("roundtrip");
    assert_eq!(rec.creates.load(Ordering::Acquire), 1);
    assert_eq!(rec.appmenu_releases.load(Ordering::Acquire), 1);
    assert_eq!(rec.manager_releases.load(Ordering::Acquire), 1);
    assert_eq!(
        *rec.addresses.lock().unwrap(),
        vec![
            (":1.42".to_owned(), "/MenuBar/1".to_owned()),
            (":1.42".to_owned(), "/MenuBar/2".to_owned()),
        ]
    );

    mark_display_dead(disp_ptr as usize);
    drop((surf, comp, globals, queue, host));
    comp_thread.join().unwrap();
    Ok(())
}

#[test]
fn kde_appmenu_v1_teardown_skips_v2_manager_release() -> std::io::Result<()> {
    shutdown_globals();
    let (client, server) = UnixStream::pair()?;
    let (rec, comp_thread) = spawn_appmenu_compositor(server, Some(1));
    let Ok(host) = Connection::from_socket(client) else {
        drop(comp_thread);
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let comp = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=4, ()).expect("comp");
    let surf = comp.create_surface(&queue.handle(), ());
    queue.flush().expect("flush");

    let disp_ptr = host.backend().display_ptr();
    let _live = mark_display_live(disp_ptr as usize);
    let disp = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(disp_ptr.cast()).unwrap(),
    ));
    let win = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surf.id().as_ptr().cast()).unwrap(),
    ));

    let mut menu = SurfaceAppMenu::from_raw_handles(disp, win).expect("v1 appmenu bound");
    assert!(menu.set_address(":1.99", "/MenuBar/7"));
    drop(menu);

    host.roundtrip().expect("roundtrip");
    assert_eq!(rec.creates.load(Ordering::Acquire), 1);
    assert_eq!(rec.appmenu_releases.load(Ordering::Acquire), 1);
    assert_eq!(
        rec.manager_releases.load(Ordering::Acquire),
        0,
        "v1 manager has no release destructor and must not send opcode 1"
    );

    mark_display_dead(disp_ptr as usize);
    drop((surf, comp, globals, queue, host));
    comp_thread.join().unwrap();
    Ok(())
}

#[test]
fn dead_display_forgets_appmenu_proxies_with_zero_post_disconnect_bytes() -> std::io::Result<()> {
    shutdown_globals();
    let (client, server) = UnixStream::pair()?;
    let (rec, comp_thread) = spawn_appmenu_compositor(server, Some(2));
    let Ok(host) = Connection::from_socket(client) else {
        drop(comp_thread);
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let comp = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=4, ()).expect("comp");
    let surf = comp.create_surface(&queue.handle(), ());
    queue.flush().expect("flush");

    let disp_ptr = host.backend().display_ptr();
    let _live = mark_display_live(disp_ptr as usize);
    let disp = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(disp_ptr.cast()).unwrap(),
    ));
    let win = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surf.id().as_ptr().cast()).unwrap(),
    ));

    let mut menu = SurfaceAppMenu::from_raw_handles(disp, win).expect("v2 appmenu bound");
    assert!(menu.set_address(":1.88", "/MenuBar/3"));
    host.roundtrip().expect("barrier before mark_display_dead");

    mark_display_dead(disp_ptr as usize);
    rec.armed.store(true, Ordering::Release);
    assert!(menu.is_dead());
    assert!(!menu.set_address(":1.88", "/MenuBar/4"));
    menu.clear_address();
    drop(menu);

    host.roundtrip().expect("barrier after dead drop");
    assert_eq!(
        rec.post_mark_msgs.load(Ordering::Acquire),
        0,
        "marked-dead SurfaceAppMenu must send zero protocol requests"
    );

    drop((surf, comp, globals, queue, host));
    comp_thread.join().unwrap();
    Ok(())
}