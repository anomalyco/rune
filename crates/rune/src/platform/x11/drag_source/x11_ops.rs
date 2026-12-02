//! Low-level X11 server queries and grabs for the XDND v5 drag-source wire driver:
//! atom interning, server timestamp acquisition, Escape keycode discovery, winit pointer ungrab,
//! and window-tree `XdndAware` / `XdndProxy` target lookup.

#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, GrabStatus, KeyButMask,
    MapState, PropMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::icon::PreparedX11Icon;
use super::icon::window::DragIconWindow;
use super::machine::TargetInfo;
use super::protocol::{XdndAction, XdndAtoms, parse_xdnd_aware_version};
use crate::Mods;
use crate::platform::wayland::pipe::timeout_ms;

const XK_ESCAPE: u32 = 0xFF1B;
const MAX_TREE_DEPTH: usize = 64;

pub(super) fn intern_xdnd_atoms(conn: &RustConnection) -> Option<XdndAtoms> {
    let c_aware = conn.intern_atom(false, b"XdndAware").ok()?;
    let c_sel = conn.intern_atom(false, b"XdndSelection").ok()?;
    let c_enter = conn.intern_atom(false, b"XdndEnter").ok()?;
    let c_pos = conn.intern_atom(false, b"XdndPosition").ok()?;
    let c_status = conn.intern_atom(false, b"XdndStatus").ok()?;
    let c_types = conn.intern_atom(false, b"XdndTypeList").ok()?;
    let c_alist = conn.intern_atom(false, b"XdndActionList").ok()?;
    let c_adesc = conn.intern_atom(false, b"XdndActionDescription").ok()?;
    let c_drop = conn.intern_atom(false, b"XdndDrop").ok()?;
    let c_leave = conn.intern_atom(false, b"XdndLeave").ok()?;
    let c_fin = conn.intern_atom(false, b"XdndFinished").ok()?;
    let c_proxy = conn.intern_atom(false, b"XdndProxy").ok()?;
    let c_copy = conn.intern_atom(false, b"XdndActionCopy").ok()?;
    let c_move = conn.intern_atom(false, b"XdndActionMove").ok()?;
    let c_link = conn.intern_atom(false, b"XdndActionLink").ok()?;
    let c_ask = conn.intern_atom(false, b"XdndActionAsk").ok()?;
    let c_priv = conn.intern_atom(false, b"XdndActionPrivate").ok()?;
    let c_targets = conn.intern_atom(false, b"TARGETS").ok()?;
    let c_ts = conn.intern_atom(false, b"TIMESTAMP").ok()?;
    let c_incr = conn.intern_atom(false, b"INCR").ok()?;

    Some(XdndAtoms {
        aware: c_aware.reply().ok()?.atom,
        selection: c_sel.reply().ok()?.atom,
        enter: c_enter.reply().ok()?.atom,
        position: c_pos.reply().ok()?.atom,
        status: c_status.reply().ok()?.atom,
        type_list: c_types.reply().ok()?.atom,
        action_list: c_alist.reply().ok()?.atom,
        action_description: c_adesc.reply().ok()?.atom,
        drop: c_drop.reply().ok()?.atom,
        leave: c_leave.reply().ok()?.atom,
        finished: c_fin.reply().ok()?.atom,
        proxy: c_proxy.reply().ok()?.atom,
        action_copy: c_copy.reply().ok()?.atom,
        action_move: c_move.reply().ok()?.atom,
        action_link: c_link.reply().ok()?.atom,
        action_ask: c_ask.reply().ok()?.atom,
        action_private: c_priv.reply().ok()?.atom,
        targets: c_targets.reply().ok()?.atom,
        timestamp: c_ts.reply().ok()?.atom,
        incr: c_incr.reply().ok()?.atom,
    })
}

pub(super) fn acquire_timestamp(conn: &RustConnection, window: u32, prop: u32) -> u32 {
    if conn.change_property8(PropMode::REPLACE, window, prop, AtomEnum::STRING, &[]).is_err() {
        return x11rb::CURRENT_TIME;
    }
    if conn.flush().is_err() {
        return x11rb::CURRENT_TIME;
    }
    let deadline = Instant::now() + Duration::from_millis(100);
    let fd = conn.stream().as_raw_fd();
    loop {
        while let Ok(Some(ev)) = conn.poll_for_event() {
            if let XEvent::PropertyNotify(pn) = ev
                && pn.window == window
                && pn.atom == prop
            {
                return pn.time;
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return x11rb::CURRENT_TIME;
        }
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: `fd` is the live X11 connection socket owned by `conn`.
        let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
        if ret <= 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return x11rb::CURRENT_TIME;
        }
    }
}

pub(super) fn find_escape_keycode(conn: &RustConnection) -> Option<u8> {
    let min = conn.setup().min_keycode;
    let max = conn.setup().max_keycode;
    if max < min {
        return None;
    }
    let count = max - min + 1;
    let reply = conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
    let per = usize::from(reply.keysyms_per_keycode);
    if per == 0 {
        return None;
    }
    for (idx, chunk) in reply.keysyms.chunks_exact(per).enumerate() {
        if chunk.contains(&XK_ESCAPE) {
            return u8::try_from(usize::from(min) + idx).ok();
        }
    }
    None
}

pub(super) fn mods_from_mask(mask: KeyButMask) -> Mods {
    Mods {
        shift: mask.contains(KeyButMask::SHIFT),
        ctrl: mask.contains(KeyButMask::CONTROL),
        alt: mask.contains(KeyButMask::MOD1),
        logo: mask.contains(KeyButMask::MOD4),
        ..Mods::default()
    }
}

/// Releases winit's implicit ButtonPress pointer grab synchronously on the UI thread so our
/// private X11 connection can call `GrabPointer` without `AlreadyGrabbed`.
pub(super) fn ungrab_winit_pointer(window: &winit::window::Window) {
    let Ok(display) = window.display_handle() else { return };
    match display.as_raw() {
        RawDisplayHandle::Xlib(handle) => {
            let Some(dpy) = handle.display else { return };
            type XUngrabPointerFn = unsafe extern "C" fn(*mut std::ffi::c_void, std::ffi::c_ulong) -> std::ffi::c_int;
            type XSyncFn = unsafe extern "C" fn(*mut std::ffi::c_void, std::ffi::c_int) -> std::ffi::c_int;
            static XLIB: OnceLock<Option<(XUngrabPointerFn, XSyncFn)>> = OnceLock::new();
            let fns = XLIB.get_or_init(|| {
                // SAFETY: looks up standard Xlib symbols already loaded by winit (or loads libX11.so.6).
                unsafe {
                    let mut ungrab = libc::dlsym(libc::RTLD_DEFAULT, c"XUngrabPointer".as_ptr());
                    let mut sync = libc::dlsym(libc::RTLD_DEFAULT, c"XSync".as_ptr());
                    if ungrab.is_null() || sync.is_null() {
                        let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                        if !lib.is_null() {
                            ungrab = libc::dlsym(lib, c"XUngrabPointer".as_ptr());
                            sync = libc::dlsym(lib, c"XSync".as_ptr());
                        }
                    }
                    if ungrab.is_null() || sync.is_null() {
                        return None;
                    }
                    Some((
                        std::mem::transmute::<*mut std::ffi::c_void, XUngrabPointerFn>(ungrab),
                        std::mem::transmute::<*mut std::ffi::c_void, XSyncFn>(sync),
                    ))
                }
            });
            if let Some((ungrab, sync)) = *fns {
                // SAFETY: called on the UI thread with winit's live Xlib Display pointer.
                unsafe {
                    ungrab(dpy.as_ptr(), 0);
                    sync(dpy.as_ptr(), 0);
                }
            }
        }
        RawDisplayHandle::Xcb(handle) => {
            let Some(conn_ptr) = handle.connection else { return };
            // SAFETY: non-owning borrow of winit's live xcb_connection_t on the UI thread;
            // `should_drop == false` ensures libxcb does not disconnect it.
            if let Ok(xcb) = unsafe {
                x11rb::xcb_ffi::XCBConnection::from_raw_xcb_connection(conn_ptr.as_ptr(), false)
            } {
                let _ = xcb.ungrab_pointer(x11rb::CURRENT_TIME);
                let _ = xcb.sync();
            }
        }
        _ => {}
    }
}

/// Walks the X11 window tree from `root` at `(root_x, root_y)` to find the first XDND-aware
/// target window (skipping `source_window` and `icon_window`), validating `XdndProxy` if set.
pub(super) fn find_xdnd_target(
    conn: &RustConnection,
    root: u32,
    root_x: i16,
    root_y: i16,
    source_window: u32,
    icon_window: u32,
    atoms: &XdndAtoms,
) -> Option<TargetInfo> {
    let mut cur = topmost_child_at(conn, root, root_x, root_y, source_window, icon_window)?;
    for _ in 0..MAX_TREE_DEPTH {
        if let Some(info) = query_xdnd_aware(conn, cur, atoms) {
            return Some(info);
        }
        let tr = conn.translate_coordinates(root, cur, root_x, root_y).ok()?.reply().ok()?;
        let next = tr.child;
        if next == 0 || next == cur || next == source_window || next == icon_window {
            break;
        }
        cur = next;
    }
    None
}

fn topmost_child_at(
    conn: &RustConnection,
    root: u32,
    root_x: i16,
    root_y: i16,
    skip_a: u32,
    skip_b: u32,
) -> Option<u32> {
    let tr = conn.translate_coordinates(root, root, root_x, root_y).ok()?.reply().ok()?;
    let child = tr.child;
    if child == 0 {
        return Some(root);
    }
    if child != skip_a && child != skip_b {
        return Some(child);
    }
    // Our click-through drag preview window was topmost at `(root_x, root_y)`; walk root's
    // children top-to-bottom (reverse of `query_tree` order) to find the window beneath it.
    let tree = conn.query_tree(root).ok()?.reply().ok()?;
    for &win in tree.children.iter().rev() {
        if win == skip_a || win == skip_b {
            continue;
        }
        let Ok(attr_c) = conn.get_window_attributes(win) else { continue };
        let Ok(geom_c) = conn.get_geometry(win) else { continue };
        let (Ok(attr), Ok(geom)) = (attr_c.reply(), geom_c.reply()) else { continue };
        if attr.map_state != MapState::VIEWABLE {
            continue;
        }
        let x0 = i32::from(geom.x);
        let y0 = i32::from(geom.y);
        let x1 = x0 + i32::from(geom.width) + 2 * i32::from(geom.border_width);
        let y1 = y0 + i32::from(geom.height) + 2 * i32::from(geom.border_width);
        let px = i32::from(root_x);
        let py = i32::from(root_y);
        if px >= x0 && px < x1 && py >= y0 && py < y1 {
            return Some(win);
        }
    }
    Some(root)
}

fn query_xdnd_aware(conn: &RustConnection, window: u32, atoms: &XdndAtoms) -> Option<TargetInfo> {
    // Check XdndProxy first per XDND v4/v5: proxy must point back to itself and hold XdndAware.
    if let Ok(c) = conn.get_property(false, window, atoms.proxy, AtomEnum::WINDOW, 0, 1)
        && let Ok(r) = c.reply()
        && r.format == 32
        && let Some(proxy) = r.value32().and_then(|mut it| it.next())
        && proxy != 0
        && proxy != window
        && let Ok(cp) = conn.get_property(false, proxy, atoms.proxy, AtomEnum::WINDOW, 0, 1)
        && let Ok(rp) = cp.reply()
        && rp.format == 32
        && rp.value32().and_then(|mut it| it.next()) == Some(proxy)
        && let Some(version) = read_aware_version(conn, proxy, atoms.aware)
    {
        return Some(TargetInfo { window, proxy, version });
    }
    let version = read_aware_version(conn, window, atoms.aware)?;
    Some(TargetInfo { window, proxy: window, version })
}

fn read_aware_version(conn: &RustConnection, window: u32, aware_atom: u32) -> Option<u32> {
    let reply = conn
        .get_property(false, window, aware_atom, AtomEnum::ATOM, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if reply.format != 32 {
        return None;
    }
    let vals: Vec<u32> = reply.value32()?.collect();
    parse_xdnd_aware_version(&vals)
}

pub(super) struct SessionSetup {
    pub(super) conn: RustConnection,
    pub(super) root: u32,
    pub(super) source_window: u32,
    pub(super) atoms: XdndAtoms,
    pub(super) offers: Vec<(u32, Arc<[u8]>)>,
    pub(super) timestamp: u32,
    pub(super) max_direct_bytes: usize,
    pub(super) escape_keycode: Option<u8>,
    pub(super) icon_window: Option<DragIconWindow>,
    pub(super) initial_pointer: (i16, i16, Mods),
}

pub(super) fn cleanup_setup(setup: SessionSetup) {
    let _ = setup.conn.ungrab_pointer(x11rb::CURRENT_TIME);
    let _ = setup.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
    if let Some(icon) = setup.icon_window {
        icon.destroy(&setup.conn);
    }
    let _ = setup.conn.destroy_window(setup.source_window);
    let _ = setup.conn.flush();
}

pub(super) fn setup_session(
    window: &winit::window::Window,
    _origin_window: u32,
    screen_hint: Option<usize>,
    offered_ops: crate::drag_out::DragOperations,
    offers_raw: &[crate::platform::wayland::drag_source::mime::OfferedMime],
    icon: Option<&PreparedX11Icon>,
) -> Option<SessionSetup> {
    let (conn, default_screen) = x11rb::connect(None).ok()?;
    let screen_index = screen_hint
        .filter(|&s| s < conn.setup().roots.len())
        .unwrap_or(default_screen);
    let screen = conn.setup().roots.get(screen_index)?;
    let root = screen.root;
    let root_depth = screen.root_depth;
    let root_visual = screen.root_visual;

    let atoms = intern_xdnd_atoms(&conn)?;

    // Intern all offered MIME/target atoms in one pipelined batch.
    let offer_cookies: Vec<_> = offers_raw
        .iter()
        .map(|o| conn.intern_atom(false, o.mime.as_bytes()))
        .collect::<Result<_, _>>()
        .ok()?;
    let mut offers = Vec::with_capacity(offers_raw.len());
    for (cookie, offer) in offer_cookies.into_iter().zip(offers_raw.iter()) {
        let atom = cookie.reply().ok()?.atom;
        if atom != 0 && !offers.iter().any(|(a, _)| *a == atom) {
            offers.push((atom, offer.bytes.clone()));
        }
    }
    if offers.is_empty() {
        return None;
    }

    // Create dedicated unmapped source window owning XdndSelection and receiving XDND replies.
    let source_window = conn.generate_id().ok()?;
    let aux = CreateWindowAux::new()
        .override_redirect(1)
        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE);
    conn.create_window(
        root_depth,
        source_window,
        root,
        -100,
        -100,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        root_visual,
        &aux,
    )
    .ok()?;

    // Write XdndTypeList, XdndActionList, and XdndActionDescription onto source_window.
    let type_atoms: Vec<u32> = offers.iter().map(|(a, _)| *a).collect();
    let _ = conn.change_property32(
        PropMode::REPLACE,
        source_window,
        atoms.type_list,
        AtomEnum::ATOM,
        &type_atoms,
    );
    let (action_atoms, action_desc) = XdndAction::action_list(offered_ops, &atoms);
    if !action_atoms.is_empty() {
        let _ = conn.change_property32(
            PropMode::REPLACE,
            source_window,
            atoms.action_list,
            AtomEnum::ATOM,
            &action_atoms,
        );
        let _ = conn.change_property8(
            PropMode::REPLACE,
            source_window,
            atoms.action_description,
            AtomEnum::STRING,
            &action_desc,
        );
    }

    let timestamp = acquire_timestamp(&conn, source_window, atoms.timestamp);

    // Claim XdndSelection ownership and verify per ICCCM.
    conn.set_selection_owner(source_window, atoms.selection, timestamp).ok()?;
    let owner = conn.get_selection_owner(atoms.selection).ok()?.reply().ok()?.owner;
    if owner != source_window {
        let _ = conn.destroy_window(source_window);
        let _ = conn.flush();
        return None;
    }

    // Release winit's implicit ButtonPress pointer grab on the UI thread before our private
    // connection grabs the pointer (otherwise GrabPointer fails with AlreadyGrabbed).
    ungrab_winit_pointer(window);

    let grab = conn
        .grab_pointer(
            false,
            source_window,
            EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE | EventMask::BUTTON_PRESS,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x11rb::CURRENT_TIME,
        )
        .ok()?
        .reply()
        .ok()?;
    if grab.status != GrabStatus::SUCCESS {
        let _ = conn.destroy_window(source_window);
        let _ = conn.flush();
        return None;
    }

    // Best-effort keyboard grab for Escape cancellation and modifier updates.
    let _ = conn.grab_keyboard(
        false,
        source_window,
        x11rb::CURRENT_TIME,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
    );

    // Confirm primary button is still pressed; if already released during handoff, cancel cleanly.
    let ptr = conn.query_pointer(root).ok()?.reply().ok()?;
    if !ptr.mask.contains(KeyButMask::BUTTON1) {
        let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = conn.destroy_window(source_window);
        let _ = conn.flush();
        return None;
    }

    let escape_keycode = find_escape_keycode(&conn);
    let icon_window = icon.and_then(|img| {
        DragIconWindow::create(&conn, screen_index, img, ptr.root_x, ptr.root_y)
    });
    let max_direct_bytes = (conn.maximum_request_bytes() / 4).clamp(4096, 262_144);
    let _ = conn.flush();

    Some(SessionSetup {
        conn,
        root,
        source_window,
        atoms,
        offers,
        timestamp,
        max_direct_bytes,
        escape_keycode,
        icon_window,
        initial_pointer: (ptr.root_x, ptr.root_y, mods_from_mask(ptr.mask)),
    })
}

