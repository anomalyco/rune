//! Primary-connection X11 window-manager, overlay, and display query operations.
//!
//! Executes directly on `rune-window`'s `XConnection` (`XCBConnection`) with atoms interned once
//! at connection startup — eliminating secondary `x11rb::connect(None)` sockets, cross-socket
//! ordering syncs, and `dlopen("libX11.so.6")` hacks.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, OnceLock, Weak};

use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ClipOrdering, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, InputFocus, MapState, PropMode, Rectangle, StackMode, WindowClass,
    WindowWrapper,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

use crate::platform::x11::{X11WmProperties, XWindow};
use crate::window::WindowLevel;

use super::connection::XConnection;
use super::window::X11WindowInner;

const CORE_POINTER: u32 = 2;
const NET_WM_STATE_REMOVE: u32 = 0;
const NET_WM_STATE_ADD: u32 = 1;
const NET_WM_STATE_SOURCE_APPLICATION: u32 = 1;

static PRIMARY_XCONN: OnceLock<Mutex<Option<Weak<XConnection>>>> = OnceLock::new();

/// Registers the default fallback `XConnection` for display-global queries (called only after
/// `X11EventLoop::new` finishes initializing cleanly).
pub(crate) fn register_primary_xconn(xconn: &Arc<XConnection>) {
    let slot = PRIMARY_XCONN.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(xconn));
}

pub(crate) fn primary_xconn() -> Option<Arc<XConnection>> {
    let slot = PRIMARY_XCONN.get()?;
    slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(Weak::upgrade)
}

fn existing_atoms(xcb: &XCBConnection, xwindow: u32, property: u32) -> Result<Vec<u32>, ReplyError> {
    let reply = xcb.get_property(false, xwindow, property, AtomEnum::ATOM, 0, 64)?.reply()?;
    if reply.format != 32 {
        return Ok(Vec::new());
    }
    Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
}

fn merge_atom(existing: &[u32], atom: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(existing.len() + 1);
    let mut seen = false;
    for &item in existing {
        if item != 0 && !out.contains(&item) {
            if item == atom {
                seen = true;
            }
            out.push(item);
        }
    }
    if atom != 0 && !seen {
        out.push(atom);
    }
    out
}

fn remove_atom(existing: &[u32], atom: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(existing.len());
    for &item in existing {
        if item != 0 && item != atom && !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn property_u32s(
    reply: &xproto::GetPropertyReply,
    expected_type: AtomEnum,
    reject_truncated: bool,
) -> Option<Vec<u32>> {
    if reply.type_ != u32::from(expected_type) || reply.format != 32 {
        return None;
    }
    if reject_truncated && reply.bytes_after != 0 {
        return None;
    }
    Some(reply.value32()?.collect())
}

pub(crate) fn ungrab_pointer(inner: &X11WindowInner) {
    let xcb = inner.xconn.xcb();
    xcb.ungrab_pointer(x11rb::CURRENT_TIME).ok();
    xcb.sync().ok();
}

pub(crate) fn set_aspect_ratio(inner: &X11WindowInner, ratio: Option<(i32, i32)>) {
    inner.state.lock().unwrap().aspect_ratio = ratio;
    inner.apply_normal_hints();
    inner.xconn.xcb().flush().ok();
}

pub(crate) fn set_transient_for(
    inner: &X11WindowInner,
    parent_xid: XWindow,
    modal: bool,
) -> Result<(), bool> {
    if parent_xid == 0 || parent_xid == inner.xwindow {
        return Err(true);
    }
    let xcb = inner.xconn.xcb();
    let atoms = inner.xconn.atoms();
    match xcb.get_window_attributes(parent_xid) {
        Ok(cookie) => match cookie.reply() {
            Ok(_) => {}
            Err(ReplyError::X11Error(_)) => return Err(true),
            Err(ReplyError::ConnectionError(_)) => return Err(false),
        },
        Err(_) => return Err(false),
    }
    let res = (|| -> Result<(), ReplyError> {
        xcb.change_property32(
            PropMode::REPLACE,
            inner.xwindow,
            atoms.WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[parent_xid],
        )?
        .check()?;
        if modal {
            let current = existing_atoms(xcb, inner.xwindow, atoms._NET_WM_STATE)?;
            let updated = merge_atom(&current, atoms._NET_WM_STATE_MODAL);
            xcb.change_property32(
                PropMode::REPLACE,
                inner.xwindow,
                atoms._NET_WM_STATE,
                AtomEnum::ATOM,
                &updated,
            )?
            .check()?;
        }
        xcb.flush()?;
        Ok(())
    })();
    match res {
        Ok(()) => Ok(()),
        Err(ReplyError::X11Error(_)) => Err(true),
        Err(ReplyError::ConnectionError(_)) => Err(false),
    }
}

pub(crate) fn set_skip_taskbar(
    inner: &X11WindowInner,
    skip: Option<bool>,
    level: Option<WindowLevel>,
    before_remap: bool,
) {
    let xcb = inner.xconn.xcb();
    let atoms = inner.xconn.atoms();
    let level_atom = match level {
        Some(WindowLevel::AlwaysOnTop) => atoms._NET_WM_STATE_ABOVE,
        Some(WindowLevel::AlwaysOnBottom) => atoms._NET_WM_STATE_BELOW,
        _ => 0,
    };
    if skip.is_none() && level_atom == 0 {
        return;
    }

    let write_property = || -> Result<(), ReplyError> {
        let current = existing_atoms(xcb, inner.xwindow, atoms._NET_WM_STATE)?;
        let mut updated = match skip {
            Some(true) => merge_atom(&current, atoms._NET_WM_STATE_SKIP_TASKBAR),
            Some(false) => remove_atom(&current, atoms._NET_WM_STATE_SKIP_TASKBAR),
            None => merge_atom(&current, 0),
        };
        if level_atom != 0 {
            updated = merge_atom(&updated, level_atom);
        }
        xcb.change_property32(
            PropMode::REPLACE,
            inner.xwindow,
            atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &updated,
        )?
        .check()?;
        xcb.flush()?;
        Ok(())
    };

    if !before_remap {
        write_property().ok();
        return;
    }

    let Some(attrs) = xcb.get_window_attributes(inner.xwindow).ok().and_then(|c| c.reply().ok()) else {
        return;
    };
    if attrs.map_state == MapState::UNMAPPED {
        write_property().ok();
    } else if let Some(skip_val) = skip {
        let root = inner.xconn.default_root().root;
        let action = if skip_val { NET_WM_STATE_ADD } else { NET_WM_STATE_REMOVE };
        let event = ClientMessageEvent::new(
            32,
            inner.xwindow,
            atoms._NET_WM_STATE,
            [action, atoms._NET_WM_STATE_SKIP_TASKBAR, 0, NET_WM_STATE_SOURCE_APPLICATION, 0],
        );
        if let Ok(cookie) = xcb.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        ) {
            cookie.check().ok();
        }
        xcb.flush().ok();
    }
}

pub(crate) fn set_appmenu_on(
    xconn: &XConnection,
    xwindow: XWindow,
    service_and_path: Option<(&str, &str)>,
) -> bool {
    let xcb = xconn.xcb();
    let atoms = xconn.atoms();
    match service_and_path {
        Some((service_name, object_path)) => (|| -> Result<(), ReplyError> {
            xcb.change_property8(
                PropMode::REPLACE,
                xwindow,
                atoms._KDE_NET_WM_APPMENU_SERVICE_NAME,
                atoms.UTF8_STRING,
                service_name.as_bytes(),
            )?
            .check()?;
            xcb.change_property8(
                PropMode::REPLACE,
                xwindow,
                atoms._KDE_NET_WM_APPMENU_OBJECT_PATH,
                atoms.UTF8_STRING,
                object_path.as_bytes(),
            )?
            .check()?;
            xcb.flush()?;
            Ok(())
        })()
        .is_ok(),
        None => {
            if let Ok(c) = xcb.delete_property(xwindow, atoms._KDE_NET_WM_APPMENU_SERVICE_NAME) {
                c.ignore_error();
            }
            if let Ok(c) = xcb.delete_property(xwindow, atoms._KDE_NET_WM_APPMENU_OBJECT_PATH) {
                c.ignore_error();
            }
            xcb.flush().is_ok()
        }
    }
}

pub(crate) fn set_appmenu(inner: &X11WindowInner, service_and_path: Option<(&str, &str)>) -> bool {
    set_appmenu_on(&inner.xconn, inner.xwindow, service_and_path)
}

pub(crate) fn has_gtk_window_menu(inner: &X11WindowInner) -> bool {
    inner.xconn.hint_is_supported(inner.xconn.atoms()._GTK_SHOW_WINDOW_MENU)
}

pub(crate) fn show_window_menu_at(
    inner: &X11WindowInner,
    window_offset: Option<(i32, i32)>,
) -> bool {
    let atoms = inner.xconn.atoms();
    if !inner.xconn.hint_is_supported(atoms._GTK_SHOW_WINDOW_MENU) {
        return false;
    }
    let xcb = inner.xconn.xcb();
    let root = inner.xconn.default_root().root;
    let coords = match window_offset {
        Some((x, y)) => {
            let Some(to) = xcb
                .translate_coordinates(
                    inner.xwindow,
                    root,
                    x.clamp(-32768, 32767) as i16,
                    y.clamp(-32768, 32767) as i16,
                )
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                return false;
            };
            if !to.same_screen {
                return false;
            }
            (i32::from(to.dst_x), i32::from(to.dst_y))
        }
        None => {
            let Some(p) = xcb.query_pointer(root).ok().and_then(|c| c.reply().ok()) else {
                return false;
            };
            if !p.same_screen {
                return false;
            }
            (i32::from(p.root_x), i32::from(p.root_y))
        }
    };
    inner.xconn.send_client_msg(
        inner.xwindow,
        root,
        atoms._GTK_SHOW_WINDOW_MENU,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        [CORE_POINTER, coords.0 as u32, coords.1 as u32, 0, 0],
    );
    xcb.flush().is_ok()
}

pub(crate) fn activate_startup(
    inner: &X11WindowInner,
    active_data: [u32; 5],
    startup_chunks: &[(bool, [u8; 20])],
) -> bool {
    let xcb = inner.xconn.xcb();
    let atoms = inner.xconn.atoms();
    let screen = inner.xconn.default_root();

    (|| -> Result<(), x11rb::errors::ReplyOrIdError> {
        let active_event =
            ClientMessageEvent::new(32, inner.xwindow, atoms._NET_ACTIVE_WINDOW, active_data);
        xcb.send_event(
            false,
            screen.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            active_event,
        )?
        .ignore_error();

        let sender = WindowWrapper::create_window(
            xcb,
            screen.root_depth,
            screen.root,
            -100,
            -100,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().override_redirect(1),
        )?;
        for &(is_begin, data) in startup_chunks {
            let msg_type = if is_begin {
                atoms._NET_STARTUP_INFO_BEGIN
            } else {
                atoms._NET_STARTUP_INFO
            };
            let ev = ClientMessageEvent::new(8, sender.window(), msg_type, data);
            xcb.send_event(false, screen.root, EventMask::PROPERTY_CHANGE, ev)?.ignore_error();
        }
        drop(sender);
        xcb.flush()?;
        Ok(())
    })()
    .is_ok()
}

pub(crate) fn read_wm_properties(inner: &X11WindowInner) -> Option<X11WmProperties> {
    let xcb = inner.xconn.xcb();
    let atoms = inner.xconn.atoms();
    let root = inner.xconn.default_root().root;
    let xwindow = inner.xwindow;

    (|| -> Result<X11WmProperties, ReplyError> {
        let p_supported = xcb.get_property(false, root, atoms._NET_SUPPORTED, AtomEnum::ATOM, 0, 4096)?;
        let p_extents = xcb.get_property(false, xwindow, atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, 0, 8)?;
        let p_edges = xcb.get_property(false, xwindow, atoms._GTK_EDGE_CONSTRAINTS, AtomEnum::CARDINAL, 0, 4)?;
        let p_allowed = xcb.get_property(false, xwindow, atoms._NET_WM_ALLOWED_ACTIONS, AtomEnum::ATOM, 0, 256)?;
        let p_wm_state = xcb.get_property(false, xwindow, atoms._NET_WM_STATE, AtomEnum::ATOM, 0, 64)?;
        let p_workarea = xcb.get_property(false, root, atoms._NET_WORKAREA, AtomEnum::CARDINAL, 0, 256)?;
        let p_desktop = xcb.get_property(false, root, atoms._NET_CURRENT_DESKTOP, AtomEnum::CARDINAL, 0, 4)?;
        let q_tree = xcb.query_tree(xwindow)?;
        let q_geom = xcb.get_geometry(xwindow)?;
        let q_pos = xcb.translate_coordinates(xwindow, root, 0, 0)?;

        let net_supported = property_u32s(&p_supported.reply()?, AtomEnum::ATOM, false);
        let frame_extents = property_u32s(&p_extents.reply()?, AtomEnum::CARDINAL, true);
        let client_edge_constraints = property_u32s(&p_edges.reply()?, AtomEnum::CARDINAL, true);
        let allowed_actions = property_u32s(&p_allowed.reply()?, AtomEnum::ATOM, false);
        let wm_state = property_u32s(&p_wm_state.reply()?, AtomEnum::ATOM, false);
        let net_workarea = property_u32s(&p_workarea.reply()?, AtomEnum::CARDINAL, false);
        let current_desktop = property_u32s(&p_desktop.reply()?, AtomEnum::CARDINAL, true)
            .and_then(|v| (v.len() == 1).then_some(v[0]));
        let parent = q_tree.reply()?.parent;
        let has_wm_frame = parent != 0 && parent != root;
        let geom = q_geom.reply()?;
        let pos = q_pos.reply()?;

        let frame_edge_constraints = if has_wm_frame {
            let reply =
                xcb.get_property(false, parent, atoms._GTK_EDGE_CONSTRAINTS, AtomEnum::CARDINAL, 0, 4)?.reply()?;
            property_u32s(&reply, AtomEnum::CARDINAL, true)
        } else {
            None
        };

        Ok(X11WmProperties {
            net_supported,
            frame_extents,
            client_edge_constraints,
            frame_edge_constraints,
            wm_state,
            allowed_actions,
            net_workarea,
            current_desktop,
            has_wm_frame,
            root_x: i32::from(pos.dst_x),
            root_y: i32::from(pos.dst_y),
            width: u32::from(geom.width),
            height: u32::from(geom.height),
            atom_gtk_edge_constraints: atoms._GTK_EDGE_CONSTRAINTS,
            atom_gtk_show_window_menu: atoms._GTK_SHOW_WINDOW_MENU,
            atom_action_minimize: atoms._NET_WM_ACTION_MINIMIZE,
            atom_action_maximize_horz: atoms._NET_WM_ACTION_MAXIMIZE_HORZ,
            atom_action_maximize_vert: atoms._NET_WM_ACTION_MAXIMIZE_VERT,
            atom_action_fullscreen: atoms._NET_WM_ACTION_FULLSCREEN,
            atom_action_close: atoms._NET_WM_ACTION_CLOSE,
            atom_state_maximized_horz: atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            atom_state_maximized_vert: atoms._NET_WM_STATE_MAXIMIZED_VERT,
            atom_state_fullscreen: atoms._NET_WM_STATE_FULLSCREEN,
        })
    })()
    .ok()
}

pub(crate) fn set_input_shape_on(
    xconn: &XConnection,
    xwindow: XWindow,
    rects: Option<&[(i16, i16, u16, u16)]>,
) -> bool {
    if !xconn.shape_supported() {
        return false;
    }
    let xcb = xconn.xcb();
    let ok = match rects {
        None => xcb
            .shape_mask(SO::SET, SK::INPUT, xwindow, 0, 0, x11rb::NONE)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some(),
        Some(slice) => {
            let xrects: Vec<Rectangle> = slice
                .iter()
                .map(|&(x, y, width, height)| Rectangle { x, y, width, height })
                .collect();
            xcb.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, xwindow, 0, 0, &xrects)
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
        }
    };
    if ok {
        xcb.flush().ok();
    }
    ok
}

pub(crate) fn set_input_shape_rects(
    inner: &X11WindowInner,
    rects: Option<&[(i16, i16, u16, u16)]>,
) -> bool {
    set_input_shape_on(&inner.xconn, inner.xwindow, rects)
}

pub(crate) fn set_input_focus_on(xconn: &XConnection, xwindow: XWindow) -> bool {
    xconn
        .xcb()
        .set_input_focus(InputFocus::PARENT, xwindow, x11rb::CURRENT_TIME)
        .ok()
        .and_then(|r| r.check().ok())
        .is_some()
}

pub(crate) fn set_input_focus(inner: &X11WindowInner) -> bool {
    set_input_focus_on(&inner.xconn, inner.xwindow)
}

pub(crate) fn raise_above(inner: &X11WindowInner) {
    let xcb = inner.xconn.xcb();
    xcb.configure_window(inner.xwindow, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .ok();
    xcb.flush().ok();
}

pub(crate) fn root_geometry_on(xconn: &XConnection, xwindow: XWindow) -> Option<(i32, i32, u32, u32)> {
    let xcb = xconn.xcb();
    let root = xconn.default_root().root;
    let p = xcb.translate_coordinates(xwindow, root, 0, 0).ok()?.reply().ok()?;
    let g = xcb.get_geometry(xwindow).ok()?.reply().ok()?;
    Some((i32::from(p.dst_x), i32::from(p.dst_y), u32::from(g.width), u32::from(g.height)))
}

pub(crate) fn root_geometry(inner: &X11WindowInner) -> Option<(i32, i32, u32, u32)> {
    root_geometry_on(&inner.xconn, inner.xwindow)
}

pub(crate) fn root_origin_on(xconn: &XConnection, xwindow: XWindow) -> Option<(i32, i32)> {
    let root = xconn.default_root().root;
    let p = xconn.xcb().translate_coordinates(xwindow, root, 0, 0).ok()?.reply().ok()?;
    Some((i32::from(p.dst_x), i32::from(p.dst_y)))
}

pub(crate) fn raise_windows_in_order_on(xconn: &XConnection, xwindows: &[XWindow]) {
    let xcb = xconn.xcb();
    for &id in xwindows {
        xcb.configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
    }
    xcb.flush().ok();
}

pub(crate) fn query_root_pointer() -> Option<(i32, i32)> {
    let xconn = primary_xconn()?;
    let root = xconn.default_root().root;
    let p = xconn.xcb().query_pointer(root).ok()?.reply().ok()?;
    p.same_screen.then_some((i32::from(p.root_x), i32::from(p.root_y)))
}

pub(crate) fn randr_output_crtc(output: u32) -> Option<u32> {
    let xconn = primary_xconn()?;
    let crtc = xconn.xcb().randr_get_output_info(output, x11rb::CURRENT_TIME).ok()?.reply().ok()?.crtc;
    (crtc != 0).then_some(crtc)
}

pub(crate) fn work_area_raw() -> Option<(Vec<u32>, Option<u32>)> {
    let xconn = primary_xconn()?;
    let xcb = xconn.xcb();
    let atoms = xconn.atoms();
    let root = xconn.default_root().root;
    let p_workarea = xcb.get_property(false, root, atoms._NET_WORKAREA, AtomEnum::CARDINAL, 0, 256).ok()?;
    let p_desktop = xcb.get_property(false, root, atoms._NET_CURRENT_DESKTOP, AtomEnum::CARDINAL, 0, 4).ok()?;
    let workarea = property_u32s(&p_workarea.reply().ok()?, AtomEnum::CARDINAL, false)?;
    let desktop = property_u32s(&p_desktop.reply().ok()?, AtomEnum::CARDINAL, true)
        .and_then(|v| (v.len() == 1).then_some(v[0]));
    Some((workarea, desktop))
}

pub(crate) fn xsettings_and_resources(screen: Option<usize>) -> Option<(Option<Vec<u8>>, Option<String>)> {
    let xconn = primary_xconn()?;
    let xcb = xconn.xcb();
    let atoms = xconn.atoms();
    let info = xconn.screen_info(screen)?;
    let screen_idx = screen.unwrap_or_else(|| xconn.default_screen_index());
    let root = info.root;

    let xsettings_bytes = (|| -> Option<Vec<u8>> {
        let sel_name = format!("_XSETTINGS_S{screen_idx}");
        let sel_atom = xcb.intern_atom(true, sel_name.as_bytes()).ok()?.reply().ok()?.atom;
        if sel_atom == x11rb::NONE {
            return None;
        }
        let owner = xcb.get_selection_owner(sel_atom).ok()?.reply().ok()?.owner;
        if owner == x11rb::NONE {
            return None;
        }
        let reply = xcb
            .get_property(false, owner, atoms._XSETTINGS_SETTINGS, AtomEnum::ANY, 0, 1 << 16)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value)
    })();

    let resources = xcb
        .get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|reply| String::from_utf8_lossy(&reply.value).into_owned());

    Some((xsettings_bytes, resources))
}