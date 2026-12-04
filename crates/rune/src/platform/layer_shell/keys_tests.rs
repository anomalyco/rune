use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use wayland_client::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use crate::el::Align;
use crate::overlay::keys::{KeyHold, KeyHoldEvent};
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{push_str, push_u32, send_msg, u32_at};
use crate::{KeyPolicy, OverlayOptions};

#[derive(Default)]
struct SurfaceLog {
    layer_id: u32,
    configured: bool,
    before_first_commit: Vec<u32>,
    after_first_commit: Vec<u32>,
}

/// Spawns a mock Wayland compositor advertising `wl_compositor`, `zwlr_layer_shell_v1` at
/// `shell_version`, and `wl_seat`. Records every `zwlr_layer_surface_v1.set_keyboard_interactivity`
/// (opcode 4) before each surface's first `wl_surface.commit` (opcode 6), and replies with
/// `zwlr_layer_surface_v1.configure` on that initial commit.
type CommitLog = Arc<Mutex<Vec<Vec<u32>>>>;

fn spawn_interactivity_compositor(
    server: UnixStream,
    shell_version: u32,
) -> (CommitLog, CommitLog, std::thread::JoinHandle<()>) {
    let (first_commits, post_commits, _seat_id, handle) =
        spawn_interactivity_compositor_with_seat(server, shell_version);
    (first_commits, post_commits, handle)
}

fn spawn_interactivity_compositor_with_seat(
    mut server: UnixStream,
    shell_version: u32,
) -> (
    CommitLog,
    CommitLog,
    Arc<std::sync::atomic::AtomicU32>,
    std::thread::JoinHandle<()>,
) {
    let first_commits = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
    let post_commits = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
    let seat_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let first_out = first_commits.clone();
    let post_out = post_commits.clone();
    let seat_out = seat_id.clone();

    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut logs = Vec::<SurfaceLog>::new();
        let mut active_layers = HashMap::<u32, usize>::new();
        let mut active_surfaces = HashMap::<u32, usize>::new();
        let mut serial = 1u32;
        let mut header = [0u8; 8];

        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.insert(reg_id);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", shell_version),
                    (3, "wl_seat", 8),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if payload.len() >= new_id_off + 4 {
                    let new_id = u32_at(&payload, new_id_off);
                    if name == 2 {
                        shells.insert(new_id);
                    } else if name == 3 {
                        seat_out.store(new_id, std::sync::atomic::Ordering::Release);
                        // Pointer (1) | Keyboard (2)
                        send_msg(&mut server, new_id, 0, &3u32.to_ne_bytes()).ok();
                    }
                }
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let layer_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                let idx = logs.len();
                logs.push(SurfaceLog { layer_id, ..SurfaceLog::default() });
                active_layers.insert(layer_id, idx);
                active_surfaces.insert(surface_id, idx);
            } else if shells.contains(&sender_id) && opcode == 1 {
                shells.remove(&sender_id);
            } else if opcode == 4 && payload.len() >= 4 && let Some(&idx) = active_layers.get(&sender_id) {
                let mode = u32_at(&payload, 0);
                let log = &mut logs[idx];
                if log.configured {
                    log.after_first_commit.push(mode);
                } else {
                    log.before_first_commit.push(mode);
                }
            } else if (opcode == 7 && active_layers.remove(&sender_id).is_some())
                || (opcode == 0 && active_surfaces.remove(&sender_id).is_some())
            {
            } else if opcode == 6 && let Some(&idx) = active_surfaces.get(&sender_id) {
                let log = &mut logs[idx];
                if !log.configured {
                    log.configured = true;
                    first_out.lock().unwrap().push(log.before_first_commit.clone());
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, serial);
                    serial += 1;
                    push_u32(&mut cfg, 200);
                    push_u32(&mut cfg, 100);
                    send_msg(&mut server, log.layer_id, 0, &cfg).ok();
                }
            }
        }

        let mut post = post_out.lock().unwrap();
        for log in logs {
            post.push(log.after_first_commit);
        }
    });

    (first_commits, post_commits, seat_id, handle)
}

fn drain_until_configured(host: &Connection, layer: &mut super::LayerSurface) {
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    for _ in 0..100 {
        if let Some(guard) = host.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `guard.connection_fd()` is the live socket fd owned by `host` for this poll.
            #[allow(unsafe_code)]
            let ret = unsafe { libc::poll(&mut pfd, 1, 10) };
            if ret > 0 && (pfd.revents & libc::POLLIN != 0) {
                guard.read().ok();
            }
        }
        let _ = layer.dispatch();
        if layer.is_configured() {
            // Drain any trailing bytes queued from the initial handshake.
            if let Some(guard) = host.prepare_read() {
                let mut pfd = libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `guard.connection_fd()` is the live socket fd owned by `host` for this poll.
                #[allow(unsafe_code)]
                let ret = unsafe { libc::poll(&mut pfd, 1, 0) };
                if ret > 0 && (pfd.revents & libc::POLLIN != 0) {
                    guard.read().ok();
                    let _ = layer.dispatch();
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(layer.is_configured(), "layer surface should receive initial configure");
}

fn test_placement() -> Placement {
    Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    }
}

#[test]
fn a_surface_made_holding_the_keys_asks_for_them_in_its_first_commit_and_once() -> std::io::Result<()> {
    // Version 4 compositor supports Exclusive (1) and OnDemand (2).
    {
        let (client, server) = UnixStream::pair()?;
        let (first_commits, _post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let placement = test_placement();

        let exclusive = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };
        let l1 = super::LayerSurface::new(display, "excl-held", placement, false, &exclusive, None, true)
            .expect("configured exclusive surface");
        drop(l1);

        let on_demand = OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() };
        let l2 = super::LayerSurface::new(display, "ondemand-held", placement, false, &on_demand, None, true)
            .expect("configured on-demand held surface");
        drop(l2);

        let l2b = super::LayerSurface::new(display, "ondemand-unheld", placement, false, &on_demand, None, false)
            .expect("configured on-demand unheld surface");
        drop(l2b);

        let none = OverlayOptions { keys: KeyPolicy::None, ..Default::default() };
        let l3 = super::LayerSurface::new(display, "none-held", placement, false, &none, None, true)
            .expect("configured none surface");
        drop(l3);

        let l4 = super::LayerSurface::new(display, "excl-unheld", placement, false, &exclusive, None, false)
            .expect("configured unheld exclusive surface");
        drop(l4);

        drop(host);
        server_thread.join().unwrap();
        assert_eq!(
            *first_commits.lock().unwrap(),
            vec![
                vec![1], // Exclusive held, once, before first commit
                vec![2], // OnDemand held, once, before first commit
                vec![2], // OnDemand unheld commits OnDemand on v4 so click-to-focus works on show
                vec![0], // KeyPolicy::None stays None
                vec![0], // Exclusive with hold_keys = false starts at None
            ],
        );
    }

    // Version 3 compositor: Exclusive (1) works; OnDemand (v4-only) stays None (0).
    {
        let (client, server) = UnixStream::pair()?;
        let (first_commits, _post_commits, server_thread) = spawn_interactivity_compositor(server, 3);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let placement = test_placement();

        let exclusive = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };
        let l1 = super::LayerSurface::new(display, "excl-v3", placement, false, &exclusive, None, true)
            .expect("configured exclusive v3 surface");
        drop(l1);

        let l1b = super::LayerSurface::new(display, "excl-v3-unheld", placement, false, &exclusive, None, false)
            .expect("configured unheld exclusive v3 surface");
        drop(l1b);

        let on_demand = OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() };
        let l2 = super::LayerSurface::new(display, "ondemand-v3", placement, false, &on_demand, None, true)
            .expect("configured on-demand v3 surface");
        drop(l2);

        let l2b = super::LayerSurface::new(display, "ondemand-v3-unheld", placement, false, &on_demand, None, false)
            .expect("configured unheld on-demand v3 surface");
        drop(l2b);

        drop(host);
        server_thread.join().unwrap();
        assert_eq!(
            *first_commits.lock().unwrap(),
            vec![
                vec![1], // Exclusive held works on v3
                vec![0], // Exclusive unheld starts at None on v3
                vec![0], // OnDemand held must not send v4 enum on v3
                vec![0], // OnDemand unheld must not send v4 enum on v3
            ],
        );
    }

    Ok(())
}

#[test]
fn on_demand_starts_interactive_on_v4_releases_to_none_and_re_enables_on_request_keys() -> std::io::Result<()> {
    // Version 4: OnDemand starts at OnDemand (2) on show, drops to None (0) on release_keys,
    // and returns to OnDemand (2) on request_keys.
    {
        let (client, server) = UnixStream::pair()?;
        let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let placement = test_placement();
        let options = OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() };

        let mut layer = super::LayerSurface::new(display, "ondemand-v4", placement, false, &options, None, false)
            .expect("initial on-demand surface");
        let _ = layer.release_keys();
        let _ = layer.request_keys();
        drop(layer);

        drop(host);
        server_thread.join().unwrap();
        assert_eq!(*first_commits.lock().unwrap(), vec![vec![2]]);
        assert_eq!(*post_commits.lock().unwrap(), vec![vec![0, 2]]);
    }

    // Version 3: OnDemand stays None (0) and request_keys / release_keys send no extra updates.
    {
        let (client, server) = UnixStream::pair()?;
        let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 3);
        let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let placement = test_placement();
        let options = OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() };

        let mut layer = super::LayerSurface::new(display, "ondemand-v3", placement, false, &options, None, false)
            .expect("initial on-demand v3 surface");
        assert!(!layer.request_keys());
        assert!(!layer.release_keys());
        drop(layer);

        drop(host);
        server_thread.join().unwrap();
        assert_eq!(*first_commits.lock().unwrap(), vec![vec![0]]);
        assert_eq!(*post_commits.lock().unwrap(), vec![Vec::<u32>::new()]);
    }

    Ok(())
}

#[test]
fn a_surface_made_in_place_of_one_that_held_the_keys_comes_up_holding_them() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = test_placement();
    let options = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };

    // 1. Initial show: surface starts with None, then takes the keys.
    let mut hold = KeyHold::default();
    let mut first = super::LayerSurface::new(display, "move-1", placement, false, &options, None, hold.is_held())
        .expect("initial layer surface");
    hold.step(KeyHoldEvent::Take);
    let _ = first.request_keys();

    // 2. Display move recreates the layer surface while shown with no new request_keys: the
    //    replacement comes up holding exclusive keys in its first commit.
    drop(first);
    let mut moved = super::LayerSurface::new(display, "move-2", placement, false, &options, None, hold.is_held())
        .expect("recreated layer surface");

    // 3. After release_keys clears the hold, a subsequent recreation comes up with None.
    let _ = moved.release_keys();
    hold.step(KeyHoldEvent::Release);
    drop(moved);
    let after_release = super::LayerSurface::new(display, "move-3", placement, false, &options, None, hold.is_held())
        .expect("layer surface after release");
    drop(after_release);

    drop(host);
    server_thread.join().unwrap();
    assert_eq!(
        *first_commits.lock().unwrap(),
        vec![
            vec![0], // initial show without request_keys
            vec![1], // recreated while holding keys: Exclusive in first commit
            vec![0], // recreated after release_keys: None
        ],
    );
    assert_eq!(
        *post_commits.lock().unwrap(),
        vec![
            vec![1], // explicit request_keys on first surface
            vec![0], // explicit release_keys on recreated surface
            vec![],  // no follow-up interactivity changes on third surface
        ],
    );
    Ok(())
}

#[test]
fn stalled_exclusive_layer_releases_keys_and_blurs_on_resume_without_leave() -> std::io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let (client, server) = UnixStream::pair()?;
    let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = test_placement();
    let options = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };

    let mut layer = super::LayerSurface::new(display, "excl-stall", placement, false, &options, None, true)
        .expect("exclusive layer surface");
    for _ in 0..100 {
        if !first_commits.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    layer.watch_exclusive_keys_with_stall(
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }),
        true,
        Duration::from_millis(60),
    );
    // Simulate active focus with a compositor that emits no synthetic wl_keyboard.leave.
    layer.state.keyboard_focus = super::keyboard::FocusState::Focused;

    let mut released = false;
    for _ in 0..100 {
        if layer.key_watchdog.as_ref().is_some_and(super::key_watchdog::KeyWatchdog::is_released_pending)
            && wakes.load(Ordering::Relaxed) >= 1
        {
            released = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(released, "watchdog should release exclusive keys and wake loop after stall timeout");

    // When the event loop resumes, dispatch() reconciles focus and emits blur once.
    let changes = layer.dispatch();
    assert!(
        changes.input.iter().any(|ev| matches!(ev, super::Input::Focus(false))),
        "resuming after watchdog release must deliver blur even without wl_keyboard.leave"
    );
    assert!(!layer.has_keyboard_focus());

    drop(layer);
    drop(host);
    server_thread.join().unwrap();
    assert_eq!(*first_commits.lock().unwrap(), vec![vec![1]]);
    assert_eq!(*post_commits.lock().unwrap(), vec![vec![0]]);
    Ok(())
}

#[test]
fn exclusive_layer_with_release_keys_on_stall_false_keeps_keys_without_watchdog() -> std::io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let (client, server) = UnixStream::pair()?;
    let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = test_placement();
    let options = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        release_keys_on_stall: false,
        ..Default::default()
    };

    let mut layer = super::LayerSurface::new(display, "excl-no-wd", placement, false, &options, None, true)
        .expect("exclusive layer surface");
    for _ in 0..100 {
        if !first_commits.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    layer.watch_exclusive_keys_with_stall(
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }),
        true,
        Duration::from_millis(40),
    );
    assert!(layer.key_watchdog.is_none(), "opt-out overlay must never spawn a watchdog thread");
    let _ = layer.request_keys();
    assert!(layer.key_watchdog.is_none(), "request_keys must not spawn a watchdog when opted out");

    // Stalled with unread configure on the socket for well past the stall interval.
    std::thread::sleep(Duration::from_millis(160));
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    drop(layer);
    drop(host);
    server_thread.join().unwrap();
    assert_eq!(*first_commits.lock().unwrap(), vec![vec![1]]);
    assert_eq!(*post_commits.lock().unwrap(), vec![vec![1]]);
    Ok(())
}

#[test]
fn stalled_exclusive_layer_keeps_keys_while_secure_field_focused_then_releases() -> std::io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (first_commits, post_commits, seat_id, server_thread) =
        spawn_interactivity_compositor_with_seat(server, 4);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = test_placement();
    let options = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };

    let mut layer = super::LayerSurface::new(display, "excl-secure", placement, false, &options, None, true)
        .expect("exclusive layer surface");
    drain_until_configured(&host, &mut layer);
    layer.state.keyboard_focus = super::keyboard::FocusState::Focused;

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    layer.set_secure_focus(true);
    layer.watch_exclusive_keys_with_stall(
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }),
        true,
        Duration::from_millis(50),
    );

    // Send unread compositor event while the loop is stalled and a secure field holds focus.
    let sid = seat_id.load(Ordering::Acquire);
    assert_ne!(sid, 0, "seat must be bound");
    let mut name_payload = Vec::new();
    push_str(&mut name_payload, "seat0");
    send_msg(&mut server_tx, sid, 1, &name_payload)?;

    std::thread::sleep(Duration::from_millis(180));
    assert!(
        !layer.key_watchdog.as_ref().is_some_and(super::key_watchdog::KeyWatchdog::is_released_pending),
        "watchdog must not release exclusive keys while a secure field has focus"
    );
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // Once focus leaves the secure field, the stalled loop releases keys as usual.
    layer.set_secure_focus(false);
    let mut released = false;
    for _ in 0..100 {
        if layer.key_watchdog.as_ref().is_some_and(super::key_watchdog::KeyWatchdog::is_released_pending)
            && wakes.load(Ordering::Relaxed) >= 1
        {
            released = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(released, "watchdog should release exclusive keys and wake loop after leaving the secure field");

    let changes = layer.dispatch();
    assert!(changes.input.iter().any(|ev| matches!(ev, super::Input::Focus(false))));
    assert!(!layer.has_keyboard_focus());

    drop(layer);
    drop(server_tx);
    drop(host);
    server_thread.join().unwrap();
    assert_eq!(*first_commits.lock().unwrap(), vec![vec![1]]);
    assert_eq!(*post_commits.lock().unwrap(), vec![vec![0]]);
    Ok(())
}

#[test]
fn idle_exclusive_layer_wakes_neither_watchdog_nor_loop() -> std::io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let (client, server) = UnixStream::pair()?;
    let (first_commits, post_commits, server_thread) = spawn_interactivity_compositor(server, 4);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = test_placement();
    let options = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };

    let mut layer = super::LayerSurface::new(display, "excl-idle", placement, false, &options, None, true)
        .expect("exclusive layer surface");
    drain_until_configured(&host, &mut layer);

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    layer.watch_exclusive_keys_with_stall(
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }),
        true,
        Duration::from_millis(50),
    );

    std::thread::sleep(Duration::from_millis(180));
    let wd = layer.key_watchdog.as_ref().expect("watchdog spawned");
    assert_eq!(wd.poll_returns(), 0, "idle exclusive layer must not wake the watchdog");
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "idle exclusive layer must not wake the loop");
    assert!(!wd.is_released_pending(), "idle exclusive layer must keep exclusive keys");

    drop(layer);
    drop(host);
    server_thread.join().unwrap();
    assert_eq!(*first_commits.lock().unwrap(), vec![vec![1]]);
    assert_eq!(*post_commits.lock().unwrap(), vec![Vec::<u32>::new()]);
    Ok(())
}

#[test]
fn xkb_virtual_modifiers_distinguish_super_hyper_and_meta_in_layer_shell() {
    use xkbcommon::xkb;

    const MOD1: u32 = 1 << 3;
    const MOD3: u32 = 1 << 5;
    const MOD4: u32 = 1 << 6;

    let compile = |symbols_body: &str| {
        let map_str = format!(
            r#"xkb_keymap {{
                xkb_keycodes "test" {{
                    minimum = 8;
                    maximum = 255;
                    <CAPS> = 66;
                    <LALT> = 64;
                    <LWIN> = 133;
                    <AD01> = 24;
                }};
                xkb_types "test" {{
                    virtual_modifiers Alt, Super, Hyper, Meta;
                    type "ONE_LEVEL" {{
                        modifiers = none;
                        level_name[Level1] = "Any";
                    }};
                }};
                xkb_compat "test" {{
                    virtual_modifiers Alt, Super, Hyper, Meta;
                    interpret Alt_L+AnyOf(all) {{ virtualModifier = Alt; action = SetMods(modifiers=modMapMods); }};
                    interpret Super_L+AnyOf(all) {{ virtualModifier = Super; action = SetMods(modifiers=modMapMods); }};
                    interpret Hyper_L+AnyOf(all) {{ virtualModifier = Hyper; action = SetMods(modifiers=modMapMods); }};
                    interpret Meta_L+AnyOf(all) {{ virtualModifier = Meta; action = SetMods(modifiers=modMapMods); }};
                }};
                xkb_symbols "test" {{
                    key <AD01> {{ [ q ] }};
                    {symbols_body}
                }};
            }};"#
        );
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_string(&ctx, map_str, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)
            .expect("valid synthetic xkb keymap")
    };

    // 1. caps:hyper (Super=Mod4, Hyper=Mod3, Alt=Mod1): Hyper does NOT set Mods::logo.
    {
        let keymap = compile(r#"
            key <LALT> { [ Alt_L ] };
            key <LWIN> { [ Super_L ] };
            key <CAPS> { [ Hyper_L ] };
            modifier_map Mod1 { <LALT> };
            modifier_map Mod3 { <CAPS> };
            modifier_map Mod4 { <LWIN> };
        "#);
        let masks = crate::input::xkb_mods::resolve_keymap_masks(&keymap);
        let mut st = xkb::State::new(&keymap);

        st.update_mask(MOD3, 0, 0, 0, 0, 0);
        let mods = super::key_mods(&st, masks);
        let ext = super::key_modifier_state(&st, masks);
        assert!(!mods.logo, "Hyper on Mod3 must not set Mods::logo");
        assert!(ext.hyper() && !ext.xkb_meta());

        st.update_mask(MOD4, 0, 0, 0, 0, 0);
        let mods = super::key_mods(&st, masks);
        let ext = super::key_modifier_state(&st, masks);
        assert!(mods.logo, "Super on Mod4 must set Mods::logo");
        assert!(!ext.hyper() && !ext.xkb_meta());

        st.update_mask(MOD1, 0, 0, 0, 0, 0);
        let mods = super::key_mods(&st, masks);
        assert!(mods.alt && !mods.logo, "Alt on Mod1 must set Mods::alt on every libxkbcommon");

        st.update_mask(MOD3 | MOD4, 0, 0, 0, 0, 0);
        assert!(super::key_mods(&st, masks).logo);
        assert!(super::key_modifier_state(&st, masks).hyper());
    }

    // 2. altwin:hyper_win (Super unmapped, Hyper=Mod4): Mod4 reports hyper(), NOT Mods::logo.
    {
        let keymap = compile(r#"
            key <LALT> { [ Alt_L ] };
            key <LWIN> { [ Hyper_L ] };
            modifier_map Mod1 { <LALT> };
            modifier_map Mod4 { <LWIN> };
        "#);
        let masks = crate::input::xkb_mods::resolve_keymap_masks(&keymap);
        let mut st = xkb::State::new(&keymap);
        st.update_mask(MOD4, 0, 0, 0, 0, 0);
        assert!(!super::key_mods(&st, masks).logo, "Hyper on Mod4 must not falsely set Mods::logo");
        assert!(super::key_modifier_state(&st, masks).hyper());
        assert!(!super::key_modifier_state(&st, masks).xkb_meta());
    }

    // 3. altwin:meta_win (Super unmapped, Meta=Mod4, Alt=Mod1): Mod4 reports xkb_meta(), NOT Mods::logo.
    {
        let keymap = compile(r#"
            key <LALT> { [ Alt_L ] };
            key <LWIN> { [ Meta_L ] };
            modifier_map Mod1 { <LALT> };
            modifier_map Mod4 { <LWIN> };
        "#);
        let masks = crate::input::xkb_mods::resolve_keymap_masks(&keymap);
        let mut st = xkb::State::new(&keymap);
        st.update_mask(MOD4, 0, 0, 0, 0, 0);
        let mods = super::key_mods(&st, masks);
        let ext = super::key_modifier_state(&st, masks);
        assert!(!mods.logo && !mods.alt, "Meta on Mod4 must not set Mods::logo or Mods::alt");
        assert!(ext.xkb_meta() && !ext.hyper());

        st.update_mask(MOD1, 0, 0, 0, 0, 0);
        assert!(super::key_mods(&st, masks).alt);
        assert!(!super::key_modifier_state(&st, masks).xkb_meta());
    }

    // 4. LevelThree (AltGraph) on Mod5 and ScrollLock on Mod3 work via forward probing, even on
    //    libxkbcommon < 1.8 where mod_name_is_active("LevelThree"/"ScrollLock") always returns 0.
    {
        const MOD5: u32 = 1 << 7;
        let map_str = r#"xkb_keymap {
            xkb_keycodes "test" {
                minimum = 8;
                maximum = 255;
                <LALT> = 64;
                <RALT> = 108;
                <SCLK> = 78;
                <LWIN> = 133;
                <AD01> = 24;
            };
            xkb_types "test" {
                virtual_modifiers Alt, Super, LevelThree, ScrollLock;
                type "ONE_LEVEL" {
                    modifiers = none;
                    level_name[Level1] = "Any";
                };
            };
            xkb_compat "test" {
                virtual_modifiers Alt, Super, LevelThree, ScrollLock;
                interpret Alt_L+AnyOf(all) { virtualModifier = Alt; action = SetMods(modifiers=modMapMods); };
                interpret Super_L+AnyOf(all) { virtualModifier = Super; action = SetMods(modifiers=modMapMods); };
                interpret ISO_Level3_Shift+AnyOf(all) { virtualModifier = LevelThree; action = SetMods(modifiers=modMapMods); };
                interpret Scroll_Lock+AnyOf(all) { virtualModifier = ScrollLock; action = LockMods(modifiers=modMapMods); };
            };
            xkb_symbols "test" {
                key <AD01> { [ q ] };
                key <LALT> { [ Alt_L ] };
                key <LWIN> { [ Super_L ] };
                key <RALT> { [ ISO_Level3_Shift ] };
                key <SCLK> { [ Scroll_Lock ] };
                modifier_map Mod1 { <LALT> };
                modifier_map Mod3 { <SCLK> };
                modifier_map Mod4 { <LWIN> };
                modifier_map Mod5 { <RALT> };
            };
        };"#;
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &ctx,
            map_str.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::COMPILE_NO_FLAGS,
        )
        .expect("valid xkb keymap with LevelThree and ScrollLock");
        let masks = crate::input::xkb_mods::resolve_keymap_masks(&keymap);
        assert_eq!(masks.alt, MOD1);
        assert_eq!(masks.super_mod, MOD4);
        assert_eq!(masks.alt_graph, MOD5);
        assert_eq!(masks.scroll_lock, MOD3);

        let mut st = xkb::State::new(&keymap);
        st.update_mask(MOD5, 0, 0, 0, 0, 0);
        assert!(super::key_modifier_state(&st, masks).alt_graph());
        assert!(!super::key_modifier_state(&st, masks).scroll_lock());

        st.update_mask(0, 0, MOD3, 0, 0, 0);
        assert!(super::key_modifier_state(&st, masks).scroll_lock());
        assert!(!super::key_modifier_state(&st, masks).alt_graph());
    }

    // 5. Minimal keymap without any virtual modifier declarations falls back to Mod1/Mod4/Mod5.
    {
        const MOD5: u32 = 1 << 7;
        let map_str = r#"xkb_keymap {
            xkb_keycodes "test" {
                minimum = 8;
                maximum = 255;
                <LALT> = 64;
                <LWIN> = 133;
                <AD01> = 24;
            };
            xkb_types "test" {
                type "ONE_LEVEL" {
                    modifiers = none;
                    level_name[Level1] = "Any";
                };
            };
            xkb_compat "test" {};
            xkb_symbols "test" {
                key <AD01> { [ q ] };
                key <LALT> { [ Alt_L ] };
                key <LWIN> { [ Super_L ] };
                modifier_map Mod1 { <LALT> };
                modifier_map Mod4 { <LWIN> };
            };
        };"#;
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &ctx,
            map_str.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::COMPILE_NO_FLAGS,
        )
        .expect("valid minimal xkb keymap without vmods");
        let masks = crate::input::xkb_mods::resolve_keymap_masks(&keymap);
        assert_eq!(masks.alt, MOD1);
        assert_eq!(masks.super_mod, MOD4);
        assert_eq!(masks.alt_graph, MOD5);
    }
}

#[test]
fn a_keyboard_surface_reuses_the_compiled_keymap_until_the_seat_sends_another() {
    use xkbcommon::xkb;

    const SHIFT: u32 = 1 << 0;
    const MOD3: u32 = 1 << 5;
    const MOD4: u32 = 1 << 6;

    let keymap_src = |ad01_syms: &str, extra_symbols: &str| {
        format!(
            r#"xkb_keymap {{
                xkb_keycodes "test" {{
                    minimum = 8;
                    maximum = 255;
                    <LFSH> = 50;
                    <CAPS> = 66;
                    <LALT> = 64;
                    <LWIN> = 133;
                    <AD01> = 24;
                }};
                xkb_types "test" {{
                    virtual_modifiers Alt, Super, Hyper, Meta;
                    type "ONE_LEVEL" {{
                        modifiers = none;
                        level_name[Level1] = "Any";
                    }};
                    type "ALPHABETIC" {{
                        modifiers = Shift;
                        map[Shift] = Level2;
                        level_name[Level1] = "Base";
                        level_name[Level2] = "Caps";
                    }};
                }};
                xkb_compat "test" {{
                    virtual_modifiers Alt, Super, Hyper, Meta;
                    interpret Alt_L+AnyOf(all) {{ virtualModifier = Alt; action = SetMods(modifiers=modMapMods); }};
                    interpret Super_L+AnyOf(all) {{ virtualModifier = Super; action = SetMods(modifiers=modMapMods); }};
                    interpret Hyper_L+AnyOf(all) {{ virtualModifier = Hyper; action = SetMods(modifiers=modMapMods); }};
                    interpret Meta_L+AnyOf(all) {{ virtualModifier = Meta; action = SetMods(modifiers=modMapMods); }};
                }};
                xkb_symbols "test" {{
                    key <LFSH> {{ [ Shift_L ] }};
                    key <LALT> {{ [ Alt_L ] }};
                    key <LWIN> {{ [ Super_L ] }};
                    key <AD01> {{ type = "ALPHABETIC", [ {ad01_syms} ] }};
                    modifier_map Shift {{ <LFSH> }};
                    modifier_map Mod1 {{ <LALT> }};
                    modifier_map Mod4 {{ <LWIN> }};
                    {extra_symbols}
                }};
            }};"#
        )
    };

    let us = keymap_src("q, Q", "");
    let azerty = keymap_src(
        "a, A",
        r#"
            key <CAPS> { [ Hyper_L ] };
            modifier_map Mod3 { <CAPS> };
        "#,
    );
    let key_ad01 = xkb::Keycode::new(24);

    super::keymap::clear_cache_for_test();
    assert_eq!(super::keymap::compilations_for_test(), 0);

    // Same seat payload twice compiles once and hands back the same xkb_keymap handle.
    let first = super::keymap::compile_keymap(us.clone()).expect("first us keymap");
    let second = super::keymap::compile_keymap(us.clone()).expect("cached us keymap");
    assert_eq!(super::keymap::compilations_for_test(), 1, "second surface must reuse cached keymap");
    assert_eq!(first.keymap.get_raw_ptr(), second.keymap.get_raw_ptr());
    assert!(first.mod_masks.super_active(MOD4));
    assert!(!first.mod_masks.hyper_active(MOD3));

    // Each surface still keeps an independent xkb::State over the shared xkb::Keymap.
    let mut state_a = xkb::State::new(&first.keymap);
    let state_b = xkb::State::new(&second.keymap);
    state_a.update_mask(SHIFT, 0, 0, 0, 0, 0);
    assert_eq!(state_a.key_get_one_sym(key_ad01).raw(), 'Q' as u32);
    assert_eq!(state_b.key_get_one_sym(key_ad01).raw(), 'q' as u32);

    // An uncompilable payload returns None and leaves the cached entry intact.
    assert!(super::keymap::compile_keymap("not a valid xkb keymap".to_owned()).is_none());
    assert_eq!(super::keymap::compilations_for_test(), 2);
    let after_bad = super::keymap::compile_keymap(us.clone()).expect("preserved us keymap");
    assert_eq!(super::keymap::compilations_for_test(), 2, "failed compile must not evict cached keymap");
    assert_eq!(after_bad.keymap.get_raw_ptr(), first.keymap.get_raw_ptr());

    // A layout change compiles the new payload, replaces the entry, updates modifier masks,
    // and produces the new layout's keysym. Keep `first` alive so the allocator cannot reuse
    // its address for `next`.
    let next = super::keymap::compile_keymap(azerty.clone()).expect("azerty keymap");
    assert_eq!(super::keymap::compilations_for_test(), 3);
    assert_ne!(next.keymap.get_raw_ptr(), first.keymap.get_raw_ptr());
    assert!(next.mod_masks.hyper_active(MOD3), "new keymap must refresh cached modifier masks");
    let next_state = xkb::State::new(&next.keymap);
    assert_eq!(next_state.key_get_one_sym(key_ad01).raw(), 'a' as u32);

    let next_cached = super::keymap::compile_keymap(azerty.clone()).expect("cached azerty keymap");
    assert_eq!(super::keymap::compilations_for_test(), 3);
    assert_eq!(next_cached.keymap.get_raw_ptr(), next.keymap.get_raw_ptr());

    // Cache is thread-local (libxkbcommon refcounts are not atomic), so another thread's
    // compilations do not touch this thread's cache or counter.
    let us_other = us.clone();
    std::thread::spawn(move || {
        super::keymap::clear_cache_for_test();
        let compiled = super::keymap::compile_keymap(us_other).expect("worker keymap");
        assert_eq!(super::keymap::compilations_for_test(), 1);
        let st = xkb::State::new(&compiled.keymap);
        assert_eq!(st.key_get_one_sym(key_ad01).raw(), 'q' as u32);
    })
    .join()
    .unwrap();
    assert_eq!(super::keymap::compilations_for_test(), 3);

    drop(state_a);
    drop(state_b);
    drop(first);
    drop(second);
    drop(after_bad);
    drop(next_state);
    drop(next);
    drop(next_cached);
}
