//! X11 `XCBConnection` wrapper, extension probes (RandR, XSync >= 3.0, XI2, XKB), and helpers.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard};

use rune_x11::{
    self as x11, XcbConn, randr, resource_manager, shape, sync, xinput, xkb,
    xproto::{self, ClientMessageData, ClientMessageEvent},
};

use crate::event_loop::OsError;
use crate::monitor::MonitorHandle;

use super::atoms::Atoms;
use super::xsettings;

/// Maximum `_XSETTINGS_SETTINGS` property length in 32-bit units (`256 KiB`), matching `ops.rs`.
const XSETTINGS_MAX_LONGS: u32 = 1 << 16;

/// X11 extensions prefetched during Wave 1 of [`XConnection::connect`] so Wave 2 version
/// handshakes read their cached major opcodes without extra round-trips.
const STARTUP_EXTENSIONS: [&str; 5] = [
    randr::X11_EXTENSION_NAME,
    shape::X11_EXTENSION_NAME,
    sync::X11_EXTENSION_NAME,
    xinput::X11_EXTENSION_NAME,
    xkb::X11_EXTENSION_NAME,
];

fn query_supported_hints(
    xcb: &XcbConn,
    root: xproto::Window,
    atom: xproto::Atom,
) -> Option<x11::ReplyCookie<'_, xproto::GetPropertyReply>> {
    xcb.get_property(false, root, atom, xproto::AtomEnum::ATOM, 0, 4096).ok()
}

/// Computes the X11 `GetProperty` `long_length` (in 32-bit units) needed to read up to
/// `max_bytes` plus one extra 32-bit word so payloads larger than `max_bytes` are detected.
pub(crate) fn bounded_property_long_length(max_bytes: usize) -> Option<u32> {
    Some(u32::try_from(max_bytes.div_ceil(4)).ok()?.saturating_add(1))
}

/// Returns `Some(reply.value)` only when `reply` is complete (`bytes_after == 0`) and within
/// `max_bytes`.
pub(crate) fn take_bounded_property_bytes(
    reply: xproto::GetPropertyReply,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if reply.bytes_after != 0 || reply.value.len() > max_bytes {
        return None;
    }
    Some(reply.value)
}

/// XKB event and map-part masks requested by [`XConnection::select_xkb_events`].
///
/// `XkbSelectEvents` carries `MapNotify`'s filter in `affect_map`/`map` rather than `select_all`
/// or `details`; leaving them zero keeps the server's map-notify mask empty and suppresses
/// `XkbMapNotify` on `ChangeKeyboardMapping` (`xmodmap`, `xdotool`, Steam OSK).
pub(crate) fn xkb_select_events_masks() -> (xkb::EventType, xkb::MapPart) {
    let events = xkb::EventType::NEW_KEYBOARD_NOTIFY
        | xkb::EventType::MAP_NOTIFY
        | xkb::EventType::STATE_NOTIFY;
    (events, xkb::MapPart::ALL)
}

/// Resolves an `XIQueryVersion` reply into a supported XInput2 `(major, minor)` version,
/// returning `None` for XInput 1.x servers (such as X2Go/nxagent).
#[inline]
pub(crate) const fn supported_xi2_version(
    major_version: u16,
    minor_version: u16,
) -> Option<(u16, u16)> {
    if major_version >= 2 { Some((major_version, minor_version)) } else { None }
}

/// Shared X11 connection state built directly over `rune_x11::XcbConn`.
pub(crate) struct XConnection {
    xcb: XcbConn,
    atoms: Box<Atoms>,
    default_screen: usize,
    timestamp: AtomicU32,
    database: RwLock<resource_manager::Database>,
    randr_version: (u32, u32),
    shape_supported: bool,
    sync_supported: bool,
    xi2_opcode: Option<u8>,
    xi2_version: Option<(u16, u16)>,
    xkb_supported: bool,
    xsettings_screen: Option<xproto::Atom>,
    supported_hints: RwLock<HashSet<xproto::Atom>>,
    pub(crate) monitor_cache: Mutex<Option<Vec<MonitorHandle>>>,
}

impl XConnection {
    pub(crate) fn connect() -> Result<Self, OsError> {
        let (xcb, default_screen) = XcbConn::connect(None)
            .map_err(|e| OsError::new(format!("X11 XcbConn::connect failed: {e}")))?;

        // Wave 1: enqueue every independent startup query before flushing once and awaiting.
        // `prefetch_extensions` appends the five `QueryExtension` requests, flushes the full wave,
        // and awaits their replies while `libxcb` buffers the earlier replies by sequence number.
        let atoms_cookie = Atoms::new(&xcb)
            .map_err(|e| OsError::new(format!("X11 intern atoms failed: {e}")))?;
        let rm_cookie = xcb.query_resource_manager();
        let xsettings_atom_cookie =
            xcb.intern_atom(false, format!("_XSETTINGS_S{default_screen}").as_bytes()).ok();
        xcb.prefetch_extensions(&STARTUP_EXTENSIONS).ok();

        let atoms = atoms_cookie
            .reply()
            .map_err(|e| OsError::new(format!("X11 intern atoms reply failed: {e}")))?;
        let rm_reply =
            rm_cookie.ok().and_then(|cookie| cookie.map(|c| c.reply()).transpose().ok());
        let xsettings_atom = xsettings_atom_cookie.and_then(|c| c.reply().ok()).map(|r| r.atom);

        // Wave 2: enqueue all dependent extension handshakes (cached opcodes, zero extra RTTs),
        // the XSETTINGS selection-owner lookup, and `_NET_SUPPORTED` before flushing once.
        let randr_cookie = xcb
            .extension_information(randr::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .and_then(|_| xcb.randr_query_version(1, 5).ok());
        let shape_cookie = xcb
            .extension_information(shape::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .and_then(|_| xcb.shape_query_version().ok());
        let sync_cookie = xcb
            .extension_information(sync::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .and_then(|_| xcb.sync_initialize(3, 1).ok());
        let xi2_cookie = xcb
            .extension_information(xinput::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .and_then(|info| {
                xcb.xinput_xi_query_version(2, 2).ok().map(|cookie| (info.major_opcode, cookie))
            });
        let xkb_cookie = xcb
            .extension_information(xkb::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .and_then(|_| xcb.xkb_use_extension(1, 0).ok());
        let xsettings_owner_cookie = xsettings_atom
            .and_then(|atom| xcb.get_selection_owner(atom).ok().map(|cookie| (atom, cookie)));
        let root = xcb.setup().roots[default_screen].root;
        let supported_hints_cookie = query_supported_hints(&xcb, root, atoms._NET_SUPPORTED);
        xcb.flush().ok();

        // Overlap local `.Xresources` / `gethostname` fallback reads with the in-flight Wave 2 RTT.
        let database = match rm_reply {
            Some(reply) => XcbConn::resource_database_from_reply(reply.as_ref()),
            None => resource_manager::Database::new_from_data(b""),
        };

        let randr_version = randr_cookie
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |r| (r.major_version, r.minor_version));
        // Probe SHAPE >= 1.1 for input-region masks.
        let shape_supported = shape_cookie
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 1));
        // Probe XSync >= 3.0 gracefully for EWMH `_NET_WM_SYNC_REQUEST`.
        let sync_supported = sync_cookie
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.major_version >= 3);
        // Probe XInput 2.x (requesting 2.2 for smooth scroll, touch, and raw device events).
        // Servers without XI2 (e.g. XInput 1.3 under X2Go/nxagent) fail `XIQueryVersion` or
        // report `major_version < 2`; callers then fall back to core X11 pointer and focus events.
        let xi2 = xi2_cookie.and_then(|(opcode, cookie)| {
            let rep = cookie.reply().ok()?;
            let version = supported_xi2_version(rep.major_version, rep.minor_version)?;
            Some((opcode, version))
        });
        let xi2_opcode = xi2.map(|(opcode, _)| opcode);
        let xi2_version = xi2.map(|(_, version)| version);
        // Probe XKB extension.
        let xkb_supported = xkb_cookie
            .and_then(|c| c.reply().ok())
            .is_some_and(|rep| rep.supported);
        let xsettings_screen = xsettings_owner_cookie.and_then(|(atom, cookie)| {
            let owner = cookie.reply().ok()?.owner;
            if owner != x11::NONE {
                xcb.change_window_attributes(
                    owner,
                    &xproto::ChangeWindowAttributesAux::new()
                        .event_mask(xproto::EventMask::PROPERTY_CHANGE),
                )
                .ok();
                xcb.flush().ok();
            }
            Some(atom)
        });
        let mut supported_hints = HashSet::new();
        if let Some(reply) = supported_hints_cookie.and_then(|c| c.reply().ok())
            && let Some(iter) = reply.value32()
        {
            supported_hints.extend(iter);
        }

        Ok(Self {
            xcb,
            atoms: Box::new(atoms),
            default_screen,
            timestamp: AtomicU32::new(0),
            database: RwLock::new(database),
            randr_version,
            shape_supported,
            sync_supported,
            xi2_opcode,
            xi2_version,
            xkb_supported,
            xsettings_screen,
            supported_hints: RwLock::new(supported_hints),
            monitor_cache: Mutex::new(None),
        })
    }

    #[inline]
    pub(crate) fn xcb(&self) -> &XcbConn {
        &self.xcb
    }

    #[inline]
    pub(crate) fn atoms(&self) -> &Atoms {
        &self.atoms
    }

    #[inline]
    pub(crate) fn default_screen_index(&self) -> usize {
        self.default_screen
    }

    #[inline]
    pub(crate) fn default_root(&self) -> &xproto::Screen {
        &self.xcb.setup().roots[self.default_screen]
    }

    #[inline]
    pub(crate) fn screen_info(&self, screen: Option<usize>) -> Option<&xproto::Screen> {
        let roots = &self.xcb.setup().roots;
        screen.and_then(|s| roots.get(s)).or_else(|| roots.get(self.default_screen))
    }

    #[inline]
    pub(crate) fn randr_version(&self) -> (u32, u32) {
        self.randr_version
    }

    #[inline]
    pub(crate) fn shape_supported(&self) -> bool {
        self.shape_supported
    }

    #[inline]
    pub(crate) fn sync_supported(&self) -> bool {
        self.sync_supported
    }

    #[inline]
    pub(crate) fn xi2_opcode(&self) -> Option<u8> {
        self.xi2_opcode
    }

    #[inline]
    pub(crate) fn xi2_version(&self) -> Option<(u16, u16)> {
        self.xi2_version
    }

    pub(crate) fn set_timestamp(&self, ts: u32) {
        if ts == 0 {
            return;
        }
        let mut last = self.timestamp.load(Ordering::Relaxed);
        loop {
            if (ts as i32).wrapping_sub(last as i32) <= 0 {
                break;
            }
            match self.timestamp.compare_exchange(last, ts, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(cur) => last = cur,
            }
        }
    }

    pub(crate) fn database(&self) -> RwLockReadGuard<'_, resource_manager::Database> {
        self.database.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn reload_database(&self) {
        if let Ok(db) = resource_manager::new_from_default(&self.xcb) {
            *self.database.write().unwrap_or_else(|e| e.into_inner()) = db;
        }
    }

    pub(crate) fn xsettings_dpi(&self) -> Option<f64> {
        let screen_atom = self.xsettings_screen?;
        let owner = self.xcb.get_selection_owner(screen_atom).ok()?.reply().ok()?.owner;
        if owner == x11::NONE {
            return None;
        }
        let reply = self
            .xcb
            .get_property(
                false,
                owner,
                self.atoms._XSETTINGS_SETTINGS,
                self.atoms._XSETTINGS_SETTINGS,
                0,
                XSETTINGS_MAX_LONGS,
            )
            .ok()?
            .reply()
            .ok()?;
        if reply.bytes_after != 0 {
            return None;
        }
        xsettings::parse_xft_dpi(&reply.value).ok().flatten()
    }

    pub(crate) fn refresh_supported_hints(&self) {
        let Some(cookie) =
            query_supported_hints(&self.xcb, self.default_root().root, self.atoms._NET_SUPPORTED)
        else {
            return;
        };
        let Ok(reply) = cookie.reply() else {
            return;
        };
        if let Some(iter) = reply.value32() {
            let mut guard = self.supported_hints.write().unwrap_or_else(|e| e.into_inner());
            guard.clear();
            guard.extend(iter);
        }
    }

    pub(crate) fn hint_is_supported(&self, atom: xproto::Atom) -> bool {
        self.supported_hints.read().unwrap_or_else(|e| e.into_inner()).contains(&atom)
    }

    pub(crate) fn get_property_u32(
        &self,
        window: xproto::Window,
        property: xproto::Atom,
        ty: xproto::Atom,
    ) -> Option<Vec<u32>> {
        let reply = self.xcb.get_property(false, window, property, ty, 0, 1024).ok()?.reply().ok()?;
        Some(reply.value32()?.collect())
    }

    pub(crate) fn get_property_bytes_bounded(
        &self,
        window: xproto::Window,
        property: xproto::Atom,
        ty: xproto::Atom,
        delete: bool,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        let long_len = bounded_property_long_length(max_bytes)?;
        let reply =
            self.xcb.get_property(delete, window, property, ty, 0, long_len).ok()?.reply().ok()?;
        let bytes_after = reply.bytes_after;
        let value = take_bounded_property_bytes(reply, max_bytes);
        if value.is_none() && delete && bytes_after != 0 {
            // X11 `GetProperty(delete = true)` only deletes when `bytes_after == 0`.
            if let Ok(c) = self.xcb.delete_property(window, property) {
                c.ignore_error();
            }
        }
        value
    }

    pub(crate) fn send_client_msg(
        &self,
        window: xproto::Window,
        target: xproto::Window,
        message_type: xproto::Atom,
        event_mask: xproto::EventMask,
        data: [u32; 5],
    ) {
        let ev = ClientMessageEvent {
            response_type: xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window,
            type_: message_type,
            data: ClientMessageData::from(data),
        };
        if let Ok(c) = self.xcb.send_event(false, target, event_mask, ev) {
            c.ignore_error();
        }
    }

    /// Selects XKB state/map/new-keyboard events and enables detectable autorepeat.
    pub(crate) fn select_xkb_events(&self) {
        if !self.xkb_supported {
            return;
        }
        if let Ok(c) = self.xcb.xkb_per_client_flags(
            xkb::ID::USE_CORE_KBD.into(),
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            xkb::BoolCtrl::default(),
            xkb::BoolCtrl::default(),
            xkb::BoolCtrl::default(),
        ) {
            c.reply().ok();
        }
        let details = xkb::SelectEventsAux::new();
        let (events, map_parts) = xkb_select_events_masks();
        if let Ok(c) = self.xcb.xkb_select_events(
            xkb::ID::USE_CORE_KBD.into(),
            xkb::EventType::default(),
            events,
            map_parts,
            map_parts,
            &details,
        ) && let Err(err) = c.check()
        {
            crate::diag_log!(warn, "X11 XKB SelectEvents failed: {err}");
        }
    }

    /// Selects XInput2 events for `device_id` on `window`.
    pub(crate) fn select_xinput_events(
        &self,
        window: xproto::Window,
        device_id: xinput::DeviceId,
        mask: xinput::XIEventMask,
    ) {
        if self.xi2_opcode.is_none() {
            return;
        }
        let masks = [xinput::EventMask { deviceid: device_id, mask: vec![mask] }];
        if let Ok(c) = self.xcb.xinput_xi_select_events(window, &masks) {
            c.ignore_error();
        }
    }
}