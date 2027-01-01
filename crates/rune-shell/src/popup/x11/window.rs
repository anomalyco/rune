//! Native `rune_x11::XcbConn` window creation, EWMH popup-menu hints, RandR /
//! `_NET_WORKAREA` queries, pointer/keyboard grabbing, keyboard-mapping cache, and socket `Watch`
//! management for [`super::X11PopupBackend`].

use std::ffi::c_void;
use std::os::fd::AsRawFd;

use rune_x11::{
    Event as XEvent, XcbConn,
    xproto::{
        AtomEnum, ChangeWindowAttributesAux, ColormapAlloc, EventMask, KeyButMask, NotifyDetail,
        NotifyMode, VisualClass,
    },
};

use crate::platform::layer_shell::Watch;
use crate::runtime::Waker;

#[doc(hidden)] pub mod lifecycle;

use super::geometry::{X11WorkArea, intersect_net_workarea, pick_x11_monitor};
use super::keys::lookup_x11_keysym;

/// Interned EWMH atoms used on X11 `override_redirect` popup windows.
#[doc(hidden)] pub struct X11PopupAtoms {
    pub wm_window_type: u32,
    pub wm_window_type_popup_menu: u32,
    pub wm_window_type_tooltip: u32,
    pub wm_state: u32,
    pub wm_state_skip_taskbar: u32,
    pub wm_state_skip_pager: u32,
    pub net_workarea: u32,
    pub net_current_desktop: u32,
}

impl X11PopupAtoms {
    fn intern(conn: &XcbConn) -> Option<Self> {
        let c_type = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE").ok()?;
        let c_popup = conn
            .intern_atom(false, b"_NET_WM_WINDOW_TYPE_POPUP_MENU")
            .ok()?;
        let c_tooltip = conn
            .intern_atom(false, b"_NET_WM_WINDOW_TYPE_TOOLTIP")
            .ok()?;
        let c_state = conn.intern_atom(false, b"_NET_WM_STATE").ok()?;
        let c_skip_tb = conn
            .intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR")
            .ok()?;
        let c_skip_pg = conn.intern_atom(false, b"_NET_WM_STATE_SKIP_PAGER").ok()?;
        let c_workarea = conn.intern_atom(false, b"_NET_WORKAREA").ok()?;
        let c_desktop = conn.intern_atom(false, b"_NET_CURRENT_DESKTOP").ok()?;
        Some(Self {
            wm_window_type: c_type.reply().ok()?.atom,
            wm_window_type_popup_menu: c_popup.reply().ok()?.atom,
            wm_window_type_tooltip: c_tooltip.reply().ok()?.atom,
            wm_state: c_state.reply().ok()?.atom,
            wm_state_skip_taskbar: c_skip_tb.reply().ok()?.atom,
            wm_state_skip_pager: c_skip_pg.reply().ok()?.atom,
            net_workarea: c_workarea.reply().ok()?.atom,
            net_current_desktop: c_desktop.reply().ok()?.atom,
        })
    }
}

/// Cached core X11 keyboard mapping (`GetKeyboardMapping`) refreshed on `MappingNotify`.
#[derive(Default)]
struct X11KeyboardMapping {
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: Vec<u32>,
}

impl X11KeyboardMapping {
    fn refresh(&mut self, conn: &XcbConn) {
        let min = conn.setup().min_keycode;
        let max = conn.setup().max_keycode;
        if max < min {
            return;
        }
        let count = max - min + 1;
        if let Ok(cookie) = conn.get_keyboard_mapping(min, count)
            && let Ok(reply) = cookie.reply()
        {
            self.min_keycode = min;
            self.keysyms_per_keycode = reply.keysyms_per_keycode;
            self.keysyms = reply.keysyms;
        }
    }

    fn lookup(&self, keycode: u8, shift: bool, caps_lock: bool) -> (Option<u32>, Option<u32>) {
        lookup_x11_keysym(
            self.min_keycode,
            self.keysyms_per_keycode,
            &self.keysyms,
            keycode,
            shift,
            caps_lock,
        )
    }
}

/// Private XCB display connection and shared X11 popup resources owned by [`super::X11PopupBackend`].
#[doc(hidden)] pub struct X11PopupConnection {
    // Declared FIRST so `Watch::drop` stops and joins its `poll(2)` thread strictly BEFORE
    // `conn` closes the underlying XCB socket FD.
    watch: Option<Watch>,
    pub(super) conn: XcbConn,
    screen: usize,
    root: u32,
    visual: u32,
    depth: u8,
    colormap: u32,
    owns_colormap: bool,
    translucent: bool,
    has_shape: bool,
    atoms: X11PopupAtoms,
    keymap: X11KeyboardMapping,
    observed_parent: Option<u32>,
    pub(super) dnd: Option<Box<super::dnd::X11PopupDnd>>,
}

impl X11PopupConnection {
    #[doc(hidden)] pub fn connect(preferred_screen: Option<usize>) -> Option<Self> {
        let (conn, default_screen) = XcbConn::connect(None).ok()?;
        let screen = preferred_screen
            .filter(|&s| s < conn.setup().roots.len())
            .unwrap_or(default_screen);
        let root_screen = conn.setup().roots.get(screen)?;
        let root = root_screen.root;

        // Prefer a 32-bit TrueColor ARGB visual for rounded/translucent popups; fall back cleanly
        // to the screen's root visual if no 32-bit visual is advertised.
        let argb_visual = root_screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .map(|v| v.visual_id);

        let (visual, depth, colormap, owns_colormap, translucent) = if let Some(vis) = argb_visual {
            let cmap = conn.generate_id().ok()?;
            if conn
                .create_colormap(ColormapAlloc::NONE, cmap, root, vis)
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
            {
                (vis, 32, cmap, true, true)
            } else {
                (
                    root_screen.root_visual,
                    root_screen.root_depth,
                    root_screen.default_colormap,
                    false,
                    false,
                )
            }
        } else {
            (
                root_screen.root_visual,
                root_screen.root_depth,
                root_screen.default_colormap,
                false,
                false,
            )
        };

        let has_shape = conn
            .shape_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 1));
        let atoms = X11PopupAtoms::intern(&conn)?;
        let mut keymap = X11KeyboardMapping::default();
        keymap.refresh(&conn);

        Some(Self {
            watch: None,
            conn,
            screen,
            root,
            visual,
            depth,
            colormap,
            owns_colormap,
            translucent,
            has_shape,
            atoms,
            keymap,
            observed_parent: None,
            dnd: None,
        })
    }

    #[doc(hidden)] pub fn raw_xcb_ptr(&self) -> *mut c_void {
        self.conn.get_raw_xcb_connection()
    }

    #[doc(hidden)] pub const fn screen(&self) -> usize {
        self.screen
    }

    #[doc(hidden)] pub const fn visual(&self) -> u32 {
        self.visual
    }

    #[doc(hidden)] pub const fn is_translucent(&self) -> bool {
        self.translucent
    }

    #[doc(hidden)] pub fn refresh_keymap(&mut self) {
        self.keymap.refresh(&self.conn);
    }

    #[doc(hidden)] pub fn lookup_keysym(
        &self,
        keycode: u8,
        shift: bool,
        caps_lock: bool,
    ) -> (Option<u32>, Option<u32>) {
        self.keymap.lookup(keycode, shift, caps_lock)
    }

    #[doc(hidden)] pub fn sync_watch(&mut self, active: bool, wake: Option<Waker>) {
        if active {
            if self.watch.is_none()
                && let Some(w) = wake
            {
                self.watch = Some(Watch::spawn(self.conn.as_raw_fd(), w));
            }
        } else {
            self.watch = None;
        }
    }

    #[doc(hidden)] pub fn observe_parent(&mut self, parent_xid: u32) {
        if self.observed_parent == Some(parent_xid) {
            return;
        }
        self.unobserve_parent();
        // Per-client event mask on `parent_xid` (independent of winit's connection): notifies us
        // of parent moves (`ConfigureNotify`), hides/minimizes (`UnmapNotify`), closes
        // (`DestroyNotify`), and deactivation (`FocusOut`).
        let aux = ChangeWindowAttributesAux::new()
            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::FOCUS_CHANGE);
        if self
            .conn
            .change_window_attributes(parent_xid, &aux)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some()
        {
            self.observed_parent = Some(parent_xid);
            self.conn.flush().ok();
        }
    }

    #[doc(hidden)] pub fn unobserve_parent(&mut self) {
        if let Some(prev) = self.observed_parent.take() {
            let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT);
            self.conn.change_window_attributes(prev, &aux).ok();
            self.conn.flush().ok();
        }
    }

    #[doc(hidden)] pub fn window_root_origin(&self, xid: u32) -> Option<(i32, i32)> {
        let reply = self
            .conn
            .translate_coordinates(xid, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        reply
            .same_screen
            .then_some((i32::from(reply.dst_x), i32::from(reply.dst_y)))
    }

    /// Queries RandR monitors + `_NET_WORKAREA` and returns the usable physical pixel bounds for
    /// `probe`, falling back to the root screen dimensions if RandR is unavailable.
    #[doc(hidden)] pub fn work_area_for_probe(&self, probe: (i32, i32)) -> X11WorkArea {
        let monitors: Vec<X11WorkArea> = self
            .conn
            .randr_get_monitors(self.root, true)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.monitors
                    .iter()
                    .map(|m| {
                        X11WorkArea::from_xywh(
                            i32::from(m.x),
                            i32::from(m.y),
                            u32::from(m.width),
                            u32::from(m.height),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let monitor = pick_x11_monitor(probe, &monitors).unwrap_or_else(|| {
            self.conn
                .setup()
                .roots
                .get(self.screen)
                .map_or(X11WorkArea::new(0, 0, 0, 0), |s| {
                    X11WorkArea::from_xywh(
                        0,
                        0,
                        u32::from(s.width_in_pixels),
                        u32::from(s.height_in_pixels),
                    )
                })
        });

        let net_wa = self.query_net_workarea();
        intersect_net_workarea(monitor, net_wa)
    }

    fn query_net_workarea(&self) -> Option<X11WorkArea> {
        if self.atoms.net_workarea == 0 {
            return None;
        }
        let desktop = if self.atoms.net_current_desktop != 0 {
            self.conn
                .get_property(
                    false,
                    self.root,
                    self.atoms.net_current_desktop,
                    AtomEnum::CARDINAL,
                    0,
                    1,
                )
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().and_then(|mut it| it.next()))
                .unwrap_or(0) as usize
        } else {
            0
        };
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms.net_workarea,
                AtomEnum::CARDINAL,
                0,
                1024,
            )
            .ok()?
            .reply()
            .ok()?;
        let vals: Vec<u32> = reply.value32()?.collect();
        let base = desktop.saturating_mul(4);
        let slice = vals.get(base..base + 4).or_else(|| vals.get(0..4))?;
        Some(X11WorkArea::from_xywh(
            slice[0] as i32,
            slice[1] as i32,
            slice[2],
            slice[3],
        ))
    }

    /// Non-blocking drain of all queued X11 events; returns `Err(())` if the X server connection
    /// dropped.
    #[doc(hidden)] pub fn poll_events(&self, out: &mut Vec<XEvent>) -> Result<(), ()> {
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(ev)) => out.push(ev),
                Ok(None) => {
                    if let Some(watch) = &self.watch {
                        watch.turned();
                    }
                    return Ok(());
                }
                Err(_) => return Err(()),
            }
        }
    }
}

impl Drop for X11PopupConnection {
    fn drop(&mut self) {
        self.watch = None;
        self.unobserve_parent();
        self.ungrab_input();
        if self.owns_colormap {
            self.conn.free_colormap(self.colormap).ok();
        }
        self.conn.flush().ok();
    }
}

/// Converts X11's `KeyButMask` into the compact bitmask expected by
/// [`super::keys::decode_x11_modifiers`].
#[doc(hidden)] pub fn key_but_mask_bits(mask: KeyButMask) -> u16 {
    let mut bits = 0u16;
    if mask.contains(KeyButMask::SHIFT) {
        bits |= 1 << 0;
    }
    if mask.contains(KeyButMask::LOCK) {
        bits |= 1 << 1;
    }
    if mask.contains(KeyButMask::CONTROL) {
        bits |= 1 << 2;
    }
    if mask.contains(KeyButMask::MOD1) {
        bits |= 1 << 3;
    }
    if mask.contains(KeyButMask::MOD2) {
        bits |= 1 << 4;
    }
    if mask.contains(KeyButMask::MOD4) {
        bits |= 1 << 6;
    }
    if mask.contains(KeyButMask::MOD5) {
        bits |= 1 << 7;
    }
    bits
}

#[doc(hidden)] pub fn notify_mode_u8(mode: NotifyMode) -> u8 {
    match mode {
        NotifyMode::NORMAL => 0,
        NotifyMode::GRAB => 1,
        NotifyMode::UNGRAB => 2,
        NotifyMode::WHILE_GRABBED => 3,
        _ => 255,
    }
}

#[doc(hidden)] pub fn notify_detail_u8(detail: NotifyDetail) -> u8 {
    match detail {
        NotifyDetail::ANCESTOR => 0,
        NotifyDetail::VIRTUAL => 1,
        NotifyDetail::INFERIOR => 2,
        NotifyDetail::NONLINEAR => 3,
        NotifyDetail::NONLINEAR_VIRTUAL => 4,
        NotifyDetail::POINTER => 5,
        NotifyDetail::POINTER_ROOT => 6,
        NotifyDetail::NONE => 7,
        _ => 255,
    }
}

/// Reads the latest monotonic pointer, touch, or key press recorded by `rune-window` on `parent`.
pub(super) fn read_parent_press(
    parent: Option<&crate::WindowHandle>,
) -> Option<(u32, crate::popup::PopupInputKind)> {
    use winit::platform::x11::{WindowExtX11, X11PressKind};
    let window = parent?.native_window()?;
    let (serial, kind) = window.x11_last_press_serial()?;
    let kind = match kind {
        X11PressKind::Pointer => crate::popup::PopupInputKind::Pointer,
        X11PressKind::Touch => crate::popup::PopupInputKind::Touch,
        X11PressKind::Keyboard => crate::popup::PopupInputKind::Keyboard,
    };
    Some((serial, kind))
}
