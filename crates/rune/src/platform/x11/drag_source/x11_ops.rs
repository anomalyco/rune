//! Low-level X11 server queries and grabs for the XDND v5 drag-source wire driver:
//! atom interning, server timestamp acquisition, Escape keycode discovery, winit pointer ungrab,
//! and window-tree `XdndAware` / `XdndProxy` target lookup.

#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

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
use super::protocol::{TARGET_XDS, XdndAction, XdndAtoms, parse_xds_destination, parse_xdnd_aware_version};
use super::setup::{GrabSessionOps, PointerGrabOutcome, SourceWindowSpec, acquire_drag_session};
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
    let deadline = crate::time::now() + Duration::from_millis(100);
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
        let rem = deadline.saturating_duration_since(crate::time::now());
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
                xcb.ungrab_pointer(x11rb::CURRENT_TIME).ok();
                xcb.sync().ok();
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

pub(super) struct XdsState {
    pub(super) xds_atom: u32,
    pub(super) text_plain_atom: u32,
    pub(super) promise: crate::drag_out::PromisedFile,
}

pub(super) struct SessionSetup {
    pub(super) conn: RustConnection,
    pub(super) root: u32,
    pub(super) source_window: u32,
    pub(super) atoms: XdndAtoms,
    pub(super) offers: Vec<(u32, Arc<[u8]>)>,
    pub(super) lazy_offers: Vec<(u32, crate::platform::wayland::drag_source::mime::LazyPayload)>,
    pub(super) xds: Option<XdsState>,
    pub(super) timestamp: u32,
    pub(super) max_direct_bytes: usize,
    pub(super) escape_keycode: Option<u8>,
    pub(super) icon_window: Option<DragIconWindow>,
    pub(super) initial_pointer: (i16, i16, Mods),
}

pub(super) fn cleanup_setup(setup: SessionSetup) {
    setup.conn.ungrab_pointer(x11rb::CURRENT_TIME).ok();
    setup.conn.ungrab_keyboard(x11rb::CURRENT_TIME).ok();
    setup.conn.unmap_window(setup.source_window).ok();
    if let Some(icon) = setup.icon_window {
        icon.destroy(&setup.conn);
    }
    setup.conn.destroy_window(setup.source_window).ok();
    setup.conn.flush().ok();
}

struct X11GrabOps<'a> {
    conn: &'a RustConnection,
    window: &'a winit::window::Window,
    root: u32,
    atoms: &'a XdndAtoms,
    offered_ops: crate::drag_out::DragOperations,
    offers: &'a [(u32, Arc<[u8]>)],
}

impl GrabSessionOps for X11GrabOps<'_> {
    fn create_source_window(&mut self, spec: SourceWindowSpec) -> Option<u32> {
        let source_window = self.conn.generate_id().ok()?;
        let mut aux = CreateWindowAux::new()
            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE);
        if spec.override_redirect {
            aux = aux.override_redirect(1);
        }
        let class = if spec.input_only {
            WindowClass::INPUT_ONLY
        } else {
            WindowClass::INPUT_OUTPUT
        };
        self.conn
            .create_window(
                0,
                source_window,
                self.root,
                spec.x,
                spec.y,
                spec.width,
                spec.height,
                0,
                class,
                0,
                &aux,
            )
            .ok()?
            .check()
            .ok()?;
        Some(source_window)
    }

    fn write_xdnd_properties(&mut self, source_window: u32) {
        let type_atoms: Vec<u32> = self.offers.iter().map(|(a, _)| *a).collect();
        self.conn
            .change_property32(
                PropMode::REPLACE,
                source_window,
                self.atoms.type_list,
                AtomEnum::ATOM,
                &type_atoms,
            )
            .ok();
        let (action_atoms, action_desc) = XdndAction::action_list(self.offered_ops, self.atoms);
        if !action_atoms.is_empty() {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    source_window,
                    self.atoms.action_list,
                    AtomEnum::ATOM,
                    &action_atoms,
                )
                .ok();
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    source_window,
                    self.atoms.action_description,
                    AtomEnum::STRING,
                    &action_desc,
                )
                .ok();
        }
    }

    fn acquire_timestamp(&mut self, source_window: u32) -> u32 {
        acquire_timestamp(self.conn, source_window, self.atoms.timestamp)
    }

    fn claim_selection(&mut self, source_window: u32, timestamp: u32) -> bool {
        if self.conn.set_selection_owner(source_window, self.atoms.selection, timestamp).is_err() {
            return false;
        }
        self.conn
            .get_selection_owner(self.atoms.selection)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner == source_window)
    }

    fn map_source_window(&mut self, source_window: u32) -> bool {
        self.conn
            .map_window(source_window)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some()
    }

    fn ungrab_origin_pointer(&mut self) {
        ungrab_winit_pointer(self.window);
    }

    fn grab_pointer(&mut self, grab_window: u32) -> PointerGrabOutcome {
        let status = self
            .conn
            .grab_pointer(
                false,
                grab_window,
                EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE | EventMask::BUTTON_PRESS,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.status);
        match status {
            Some(GrabStatus::SUCCESS) => PointerGrabOutcome::Success,
            Some(GrabStatus::NOT_VIEWABLE) => PointerGrabOutcome::NotViewable,
            Some(GrabStatus::ALREADY_GRABBED) => PointerGrabOutcome::AlreadyGrabbed,
            _ => PointerGrabOutcome::Other,
        }
    }

    fn grab_keyboard(&mut self, grab_window: u32) {
        self.conn
            .grab_keyboard(
                false,
                grab_window,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .ok();
    }

    fn query_root_pointer(&mut self) -> Option<(i16, i16, Mods, bool)> {
        let ptr = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((
            ptr.root_x,
            ptr.root_y,
            mods_from_mask(ptr.mask),
            ptr.mask.contains(KeyButMask::BUTTON1),
        ))
    }

    fn ungrab_input(&mut self) {
        self.conn.ungrab_pointer(x11rb::CURRENT_TIME).ok();
        self.conn.ungrab_keyboard(x11rb::CURRENT_TIME).ok();
    }

    fn destroy_source_window(&mut self, source_window: u32) {
        self.conn.unmap_window(source_window).ok();
        self.conn.destroy_window(source_window).ok();
        self.conn.flush().ok();
    }
}

pub(super) fn setup_session(
    window: &winit::window::Window,
    _origin_window: u32,
    screen_hint: Option<usize>,
    offered_ops: crate::drag_out::DragOperations,
    offers_raw: &[crate::platform::wayland::drag_source::mime::OfferedMime],
    single_promise: Option<crate::drag_out::PromisedFile>,
    icon: Option<&PreparedX11Icon>,
) -> Option<SessionSetup> {
    let (conn, default_screen) = x11rb::connect(None).ok()?;
    let screen_index = screen_hint
        .filter(|&s| s < conn.setup().roots.len())
        .unwrap_or(default_screen);
    let root = conn.setup().roots.get(screen_index)?.root;

    let atoms = intern_xdnd_atoms(&conn)?;
    let text_plain_cookie = conn.intern_atom(false, b"text/plain").ok()?;

    // Intern all offered MIME/target atoms in one pipelined batch.
    let offer_cookies: Vec<_> = offers_raw
        .iter()
        .map(|o| conn.intern_atom(false, o.mime.as_bytes()))
        .collect::<Result<_, _>>()
        .ok()?;
    let text_plain_atom = text_plain_cookie.reply().ok()?.atom;
    let mut offers = Vec::with_capacity(offers_raw.len());
    let mut lazy_offers = Vec::new();
    let mut xds_atom = None;
    for (cookie, offer) in offer_cookies.into_iter().zip(offers_raw.iter()) {
        let atom = cookie.reply().ok()?.atom;
        if atom != 0 && !offers.iter().any(|(a, _)| *a == atom) {
            offers.push((atom, offer.bytes.clone()));
            if let Some(lazy) = &offer.lazy {
                lazy_offers.push((atom, lazy.clone()));
            }
            if offer.mime == TARGET_XDS {
                xds_atom = Some(atom);
            }
        }
    }
    if offers.is_empty() {
        return None;
    }

    let mut ops = X11GrabOps {
        conn: &conn,
        window,
        root,
        atoms: &atoms,
        offered_ops,
        offers: &offers,
    };
    let acquired = acquire_drag_session(&mut ops)?;

    let xds = if let (Some(atom), Some(promise)) = (xds_atom, single_promise)
        && text_plain_atom != 0
    {
        // Per XDS v0, initialize the source window's `XdndDirectSave0` property with the sanitized
        // leaf filename so XDS-capable file managers can rewrite it with the full destination URI.
        conn.change_property8(
            PropMode::REPLACE,
            acquired.source_window,
            atom,
            text_plain_atom,
            promise.name().as_bytes(),
        )
        .ok();
        Some(XdsState { xds_atom: atom, text_plain_atom, promise })
    } else {
        None
    };

    let escape_keycode = find_escape_keycode(&conn);
    let (root_x, root_y, _) = acquired.initial_pointer;
    let icon_window = icon.and_then(|img| {
        DragIconWindow::create(&conn, screen_index, img, root_x, root_y)
    });
    let max_direct_bytes = (conn.maximum_request_bytes() / 4).clamp(4096, 262_144);
    conn.flush().ok();

    Some(SessionSetup {
        conn,
        root,
        source_window: acquired.source_window,
        atoms,
        offers,
        lazy_offers,
        xds,
        timestamp: acquired.timestamp,
        max_direct_bytes,
        escape_keycode,
        icon_window,
        initial_pointer: acquired.initial_pointer,
    })
}

/// Handles an XDS (`XdndDirectSave0`) `SelectionRequest` off the UI thread.
///
/// Returns `true` if `sr` targeted XDS and a reply (`"S"` success, `"E"` error, or `"F"` fallback)
/// was sent, `false` otherwise.
pub(super) fn handle_xds_selection(
    setup: &SessionSetup,
    sr: &x11rb::protocol::xproto::SelectionRequestEvent,
) -> bool {
    let Some(xds) = &setup.xds else { return false };
    if sr.selection != setup.atoms.selection || sr.target != xds.xds_atom {
        return false;
    }
    let dest_prop = if sr.property == x11rb::NONE { sr.target } else { sr.property };
    let status: u8 = setup
        .conn
        .get_property(false, setup.source_window, xds.xds_atom, AtomEnum::ANY, 0, 1024)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|reply| parse_xds_destination(&reply.value))
        .map_or(b'F', |dest| match xds.promise.fulfill_to(&dest) {
            Ok(()) => b'S',
            Err(_) => b'E',
        });
    let write_ok = setup
        .conn
        .change_property8(PropMode::REPLACE, sr.requestor, dest_prop, xds.text_plain_atom, &[status])
        .is_ok();
    let notify = x11rb::protocol::xproto::SelectionNotifyEvent {
        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: sr.time,
        requestor: sr.requestor,
        selection: sr.selection,
        target: sr.target,
        property: if write_ok { dest_prop } else { x11rb::NONE },
    };
    setup.conn.send_event(false, sr.requestor, EventMask::NO_EVENT, notify).ok();
    setup.conn.flush().ok();
    true
}

/// If `target_atom` corresponds to a lazy promised-file offer, resolves its bytes now and returns
/// `Some(resolved)`; returns `None` for eager offers.
pub(super) fn resolve_lazy_offer(
    setup: &SessionSetup,
    target_atom: u32,
) -> Option<Option<Arc<[u8]>>> {
    let (_, producer) = setup.lazy_offers.iter().find(|(a, _)| *a == target_atom)?;
    Some(producer.resolve())
}

