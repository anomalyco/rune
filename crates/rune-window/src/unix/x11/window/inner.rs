//! X11 window handle (`X11Window`, `X11WindowState`) and [`PlatformWindow`] implementation.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use rune_x11::{
    self as x11, ReplyError,
    sync, xinput,
    xproto::{self, ConfigureWindowAux, EventMask, InputFocus, PropMode},
};

use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Size};
use crate::event_loop::OsError;
use crate::icon::Icon;
use crate::unix::poll_loop::WakePipe;
use crate::platform::x11::{
    X11CapturedSerial, X11MapOrVisibleAction, X11NetWmStateAtoms, X11NetWmStateTransport,
    X11PressKind, build_initial_net_wm_state_atoms, pack_x11_press_serial,
    step_x11_mapped_or_visible, sync_unmapped_net_wm_state_atoms, unpack_x11_press_serial,
    x11_net_wm_state_transport,
};
use crate::window::{
    CursorGrabMode, Fullscreen, Theme, WindowAttributes, WindowButtons, WindowLevel,
};

use super::super::connection::XConnection;
use super::super::cursor::{X11CursorCache, free_cursor};
use super::super::hints::{
    adjust_size_for_dpi, build_normal_hints, initial_x11_position, move_to_fullscreen_monitor,
    pack_net_wm_icon, set_motif_decorations, window_type_atom,
};
use super::super::sync_counter::SyncCounter;
use super::super::xim::ImeRequest;

pub(crate) use crate::platform::x11::X11Visibility as Visibility;

/// Cached X11 hidden/minimized flag: `_NET_WM_STATE` contains `_NET_WM_STATE_HIDDEN`.
pub(crate) const HIDDEN_EWMH: u8 = 1 << 0;
/// Cached X11 hidden/minimized flag: ICCCM `WM_STATE` is `IconicState` (`3`).
pub(crate) const HIDDEN_ICONIC: u8 = 1 << 1;
/// Cached X11 hidden/minimized flag: window was externally unmapped (`UnmapNotify`).
pub(crate) const HIDDEN_UNMAPPED: u8 = 1 << 2;
pub(crate) const HIDDEN_MASK: u8 = HIDDEN_EWMH | HIDDEN_ICONIC | HIDDEN_UNMAPPED;
/// Last emitted `WindowEvent::Occluded` edge; preserved across `set_visible` clears.
const OCCLUDED_REPORTED: u8 = 1 << 3;
pub(crate) const OCCLUDED_OBSCURED: u8 = 1 << 4; // VisibilityNotify VisibilityFullyObscured (2)
const OCCLUDED_MASK: u8 = HIDDEN_MASK | OCCLUDED_OBSCURED;
/// ICCCM §4.1.3.1 `WM_STATE` value for an iconified window.
pub(crate) const WM_STATE_ICONIC: u32 = 3;

/// Shared mutable X11 window state synchronized between event dispatch and [`X11Window`].
pub(crate) struct X11WindowState {
    pub(crate) parent: xproto::Window,
    pub(crate) inner_size: PhysicalSize<u32>,
    pub(crate) inner_position: PhysicalPosition<i32>,
    pub(crate) initial_position: Option<(i32, i32)>,
    pub(crate) scale_factor: f64,
    pub(crate) title: String,
    pub(crate) resizable: bool,
    pub(crate) decorated: bool,
    pub(crate) enabled_buttons: WindowButtons,
    pub(crate) min_inner_size: Option<Size>,
    pub(crate) max_inner_size: Option<Size>,
    pub(crate) resize_increments: Option<Size>,
    pub(crate) base_size: Option<Size>,
    pub(crate) aspect_ratio: Option<(i32, i32)>,
    pub(crate) visibility: Visibility,
    pub(crate) has_focus: bool,
    pub(crate) pending_focus: bool,
    pub(crate) desired_fullscreen: Option<Option<Fullscreen>>,
    pub(crate) theme: Option<Theme>,
    pub(crate) cursor: Cursor,
    pub(crate) cursor_visible: bool,
    pub(crate) transient_cursor: Option<xproto::Cursor>,
    pub(crate) cursor_grab: CursorGrabMode,
    pub(crate) locked_cursor_pos: Option<(i16, i16)>,
}

/// Shared inner X11 window owned by both [`X11Window`] and the event loop's window map.
pub(crate) struct X11WindowInner {
    pub(crate) xwindow: xproto::Window,
    pub(crate) visual_id: xproto::Visualid,
    pub(crate) colormap: xproto::Colormap,
    pub(crate) xconn: Arc<XConnection>,
    pub(crate) cursor_cache: Arc<X11CursorCache>,
    pub(crate) state: Mutex<X11WindowState>,
    pub(crate) wm_state_changed: AtomicBool,
    pub(crate) hidden_state: AtomicU8,
    pub(crate) redraw_requested: AtomicBool,
    pub(crate) dnd_feedback_managed: AtomicBool,
    pub(crate) dnd_feedback: crate::platform::x11::X11DndFeedbackState,
    pub(crate) dnd_hover_root: AtomicU64,
    pub(crate) dnd_drop_root: AtomicU64,
    pub(crate) latest_press: AtomicU64,
    pub(crate) dnd_offer_reading: AtomicBool, pub(crate) dnd_offer: Mutex<crate::platform::x11::X11DndOfferChannel>,
    pub(crate) sync_counter: Mutex<Option<SyncCounter>>,
    pub(crate) ime_tx: Sender<ImeRequest>,
    pub(crate) wake_pipe: Arc<WakePipe>,
}

impl X11WindowInner {
    pub(crate) fn create(
        xconn: Arc<XConnection>,
        cursor_cache: Arc<X11CursorCache>,
        ime_tx: Sender<ImeRequest>,
        wake_pipe: Arc<WakePipe>,
        attrs: WindowAttributes,
    ) -> Result<Arc<Self>, OsError> {
        let xcb = xconn.xcb();
        let atoms = xconn.atoms();
        let screen = xconn.default_root();
        let parent = attrs.x11.embed_parent_window.unwrap_or(screen.root);
        let scale_factor = xconn.primary_monitor().map_or(1.0, |m| m.scale_factor());

        let (depth, visual_id) = pick_visual(screen, attrs.x11.visual_id, attrs.transparent);
        let colormap = xcb
            .generate_id()
            .map_err(|e| OsError::new(format!("X11 colormap id failed: {e}")))?;
        xcb.create_colormap(xproto::ColormapAlloc::NONE, colormap, screen.root, visual_id)
            .map_err(|e| OsError::new(format!("X11 create_colormap failed: {e}")))?
            .ignore_error();
        let free_cmap = || {
            if let Ok(c) = xcb.free_colormap(colormap) {
                c.ignore_error();
            }
            xcb.flush().ok();
        };

        let phys_size = attrs
            .inner_size
            .map(|s| s.to_physical::<u32>(scale_factor))
            .unwrap_or_else(|| PhysicalSize::new(800, 600));
        let width = phys_size.width.max(1).min(u16::MAX as u32) as u16;
        let height = phys_size.height.max(1).min(u16::MAX as u32) as u16;
        let initial_pos = initial_x11_position(attrs.position, attrs.fullscreen.as_ref(), scale_factor);
        let (x, y) = initial_pos.unwrap_or((0, 0));

        let xwindow = xcb.generate_id().map_err(|e| {
            free_cmap();
            OsError::new(format!("X11 window id failed: {e}"))
        })?;

        let event_mask = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::VISIBILITY_CHANGE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::PROPERTY_CHANGE
            | EventMask::FOCUS_CHANGE;

        let aux = xproto::CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colormap)
            .override_redirect(u32::from(attrs.x11.override_redirect))
            .event_mask(event_mask);

        xcb.create_window(
            depth,
            xwindow,
            parent,
            x,
            y,
            width,
            height,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            visual_id,
            &aux,
        )
        .map_err(|e| {
            free_cmap();
            OsError::new(format!("X11 create_window failed: {e}"))
        })?
        .check()
        .map_err(|e| {
            free_cmap();
            OsError::new(format!("X11 create_window rejected: {e}"))
        })?;

        // Select XI2 events on this window.
        let xi_mask = xinput::XIEventMask::BUTTON_PRESS
            | xinput::XIEventMask::BUTTON_RELEASE
            | xinput::XIEventMask::MOTION
            | xinput::XIEventMask::ENTER
            | xinput::XIEventMask::LEAVE
            | xinput::XIEventMask::FOCUS_IN
            | xinput::XIEventMask::FOCUS_OUT
            | xinput::XIEventMask::TOUCH_BEGIN
            | xinput::XIEventMask::TOUCH_UPDATE
            | xinput::XIEventMask::TOUCH_END;
        xconn.select_xinput_events(xwindow, 1 /* XIAllMasterDevices */, xi_mask);

        // Create XSync counter before mapping when XSync >= 3.0 is available.
        let sync_counter =
            if xconn.sync_supported() { SyncCounter::create(xcb, atoms, xwindow) } else { None };
        let mut protocols = vec![atoms.WM_DELETE_WINDOW, atoms._NET_WM_PING];
        if sync_counter.is_some() {
            protocols.push(atoms._NET_WM_SYNC_REQUEST);
        }
        xcb.change_property32(
            PropMode::REPLACE,
            xwindow,
            atoms.WM_PROTOCOLS,
            xproto::AtomEnum::ATOM,
            &protocols,
        ).ok();

        // Advertise XDND v5 support.
        xcb.change_property32(
            PropMode::REPLACE,
            xwindow,
            atoms.XdndAware,
            xproto::AtomEnum::ATOM,
            &[5],
        ).ok();

        // Set _NET_WM_PID.
        xcb.change_property32(
            PropMode::REPLACE,
            xwindow,
            atoms._NET_WM_PID,
            xproto::AtomEnum::CARDINAL,
            &[std::process::id()],
        ).ok();

        // Set WM_CLASS.
        let instance = attrs.x11.instance_name.as_deref().unwrap_or("rune");
        let class = attrs.x11.general_name.as_deref().unwrap_or("Rune");
        let wm_class = format!("{instance}\0{class}\0");
        xcb.change_property8(
            PropMode::REPLACE,
            xwindow,
            atoms.WM_CLASS,
            xproto::AtomEnum::STRING,
            wm_class.as_bytes(),
        ).ok();

        // Set _NET_WM_WINDOW_TYPE.
        let types: Vec<xproto::Atom> = if attrs.x11.window_types.is_empty() {
            vec![atoms._NET_WM_WINDOW_TYPE_NORMAL]
        } else {
            attrs.x11.window_types.iter().map(|&t| window_type_atom(atoms, t)).collect()
        };
        xcb.change_property32(
            PropMode::REPLACE,
            xwindow,
            atoms._NET_WM_WINDOW_TYPE,
            xproto::AtomEnum::ATOM,
            &types,
        ).ok();

        if let Some(token) = attrs.activation_token {
            xcb.change_property8(
                PropMode::REPLACE,
                xwindow,
                atoms._NET_STARTUP_ID,
                atoms.UTF8_STRING,
                token.as_str().as_bytes(),
            ).ok();
        }

        let inner = Arc::new(Self {
            xwindow,
            visual_id,
            colormap,
            xconn: Arc::clone(&xconn),
            cursor_cache,
            state: Mutex::new(X11WindowState {
                parent,
                inner_size: PhysicalSize::new(u32::from(width), u32::from(height)),
                inner_position: PhysicalPosition::new(i32::from(x), i32::from(y)),
                initial_position: initial_pos.map(|(ix, iy)| (i32::from(ix), i32::from(iy))),
                scale_factor,
                title: attrs.title.clone(),
                resizable: attrs.resizable,
                decorated: attrs.decorations,
                enabled_buttons: attrs.enabled_buttons,
                min_inner_size: attrs.min_inner_size,
                max_inner_size: attrs.max_inner_size,
                resize_increments: attrs.resize_increments,
                base_size: attrs.x11.base_size,
                aspect_ratio: None,
                visibility: if attrs.visible { Visibility::YesWait } else { Visibility::No },
                has_focus: false,
                pending_focus: attrs.visible && attrs.active,
                desired_fullscreen: attrs.fullscreen.clone().map(Some),
                theme: attrs.preferred_theme,
                cursor: attrs.cursor.clone(),
                cursor_visible: true,
                transient_cursor: None,
                cursor_grab: CursorGrabMode::None,
                locked_cursor_pos: None,
            }),
            wm_state_changed: AtomicBool::new(false),
            hidden_state: AtomicU8::new(0),
            redraw_requested: AtomicBool::new(true),
            dnd_feedback_managed: AtomicBool::new(false),
            dnd_feedback: crate::platform::x11::X11DndFeedbackState::default(),
            dnd_hover_root: AtomicU64::new(0),
            dnd_drop_root: AtomicU64::new(0),
            latest_press: AtomicU64::new(0),
            dnd_offer_reading: AtomicBool::new(false), dnd_offer: Mutex::default(),
            sync_counter: Mutex::new(sync_counter),
            ime_tx,
            wake_pipe,
        });

        inner.apply_title(&attrs.title);
        if !attrs.decorations {
            set_motif_decorations(xcb, atoms, xwindow, false);
        }
        inner.apply_normal_hints();
        if let Some(icon) = attrs.window_icon {
            inner.apply_window_icon(Some(icon));
        }
        let initial_states = build_initial_net_wm_state_atoms(
            &inner.net_wm_state_atoms(),
            attrs.maximized,
            attrs.window_level,
            attrs.fullscreen.is_some(),
        );
        if !initial_states.is_empty() {
            xcb.change_property32(
                PropMode::REPLACE,
                xwindow,
                atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM,
                &initial_states,
            )
            .ok();
        }
        inner.apply_cursor(&attrs.cursor, true);

        if attrs.visible {
            xcb.map_window(xwindow).ok();
        }
        xcb.flush().ok();
        Ok(inner)
    }

    pub(crate) fn apply_title(&self, title: &str) {
        let xcb = self.xconn.xcb();
        let atoms = self.xconn.atoms();
        xcb.change_property8(
            PropMode::REPLACE,
            self.xwindow,
            xproto::AtomEnum::WM_NAME,
            xproto::AtomEnum::STRING,
            title.as_bytes(),
        ).ok();
        xcb.change_property8(
            PropMode::REPLACE,
            self.xwindow,
            atoms._NET_WM_NAME,
            atoms.UTF8_STRING,
            title.as_bytes(),
        ).ok();
    }

    pub(crate) fn apply_normal_hints(&self) {
        let hints = build_normal_hints(&self.state.lock().unwrap_or_else(|e| e.into_inner()));
        hints.set_normal_hints(self.xconn.xcb(), self.xwindow).ok();
    }

    /// Recomputes `WM_NORMAL_HINTS` with absolute `new_scale_factor` and scales current physical
    /// dimensions by relative `new / old`.
    pub(crate) fn adjust_for_dpi(&self, old_scale: f64, new_scale: f64) -> PhysicalSize<u32> {
        let (new_w, new_h) = {
            let mut st = self.state.lock().unwrap();
            let (w, h) = adjust_size_for_dpi(old_scale, new_scale, st.inner_size.width, st.inner_size.height);
            let (w, h) = (super::clamp_x11_dim_u16(w), super::clamp_x11_dim_u16(h));
            st.scale_factor = new_scale;
            st.inner_size = PhysicalSize::new(w, h);
            (w, h)
        };
        self.apply_normal_hints();
        self.xconn.xcb().configure_window(
            self.xwindow,
            &ConfigureWindowAux::new().width(new_w).height(new_h),
        ).ok();
        self.xconn.xcb().flush().ok();
        PhysicalSize::new(new_w, new_h)
    }

    pub(crate) fn apply_window_icon(&self, icon: Option<Icon>) {
        let xcb = self.xconn.xcb();
        let atoms = self.xconn.atoms();
        match icon {
            Some(icon) => {
                let words = pack_net_wm_icon(&icon);
                xcb.change_property32(
                    PropMode::REPLACE,
                    self.xwindow,
                    atoms._NET_WM_ICON,
                    xproto::AtomEnum::CARDINAL,
                    &words,
                ).ok();
            }
            None => {
                xcb.delete_property(self.xwindow, atoms._NET_WM_ICON).ok();
            }
        }
    }

    fn net_wm_state_atoms(&self) -> X11NetWmStateAtoms {
        let atoms = self.xconn.atoms();
        X11NetWmStateAtoms {
            maximized_horz: atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            maximized_vert: atoms._NET_WM_STATE_MAXIMIZED_VERT,
            above: atoms._NET_WM_STATE_ABOVE,
            below: atoms._NET_WM_STATE_BELOW,
            fullscreen: atoms._NET_WM_STATE_FULLSCREEN,
        }
    }

    /// Serializes `_NET_WM_STATE` property read-modify-write updates under `self.state` so
    /// concurrent hidden-window, modal, skip-taskbar, and `set_visible(true)` updates cannot race,
    /// and bails out without replacing the property if reading the existing atoms fails or returns
    /// a truncated/mismatched reply.
    pub(crate) fn try_update_net_wm_state_property_locked(
        &self,
        _state: &X11WindowState,
        add: &[xproto::Atom],
        remove: &[xproto::Atom],
    ) -> Result<(), ReplyError> {
        let xcb = self.xconn.xcb();
        let atoms = self.xconn.atoms();
        let reply = xcb
            .get_property(
                false,
                self.xwindow,
                atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM,
                0,
                1024,
            )?
            .reply()?;
        let Some(existing) = parse_net_wm_state_reply(&reply) else {
            return Ok(());
        };
        let updated = sync_unmapped_net_wm_state_atoms(&existing, add, remove);
        xcb.change_property32(
            PropMode::REPLACE,
            self.xwindow,
            atoms._NET_WM_STATE,
            xproto::AtomEnum::ATOM,
            &updated,
        )?
        .check()?;
        xcb.flush()?;
        Ok(())
    }

    pub(crate) fn update_unmapped_net_wm_state_locked(
        &self,
        state: &X11WindowState,
        add: &[xproto::Atom],
        remove: &[xproto::Atom],
    ) {
        self.try_update_net_wm_state_property_locked(state, add, remove).ok();
    }

    pub(crate) fn apply_maximized(&self, maximized: bool) {
        let atoms = self.xconn.atoms();
        let st = self.state.lock().unwrap();
        if x11_net_wm_state_transport(st.visibility) == X11NetWmStateTransport::Property {
            let max_atoms = [atoms._NET_WM_STATE_MAXIMIZED_HORZ, atoms._NET_WM_STATE_MAXIMIZED_VERT];
            if maximized {
                self.update_unmapped_net_wm_state_locked(&st, &max_atoms, &[]);
            } else {
                self.update_unmapped_net_wm_state_locked(&st, &[], &max_atoms);
            }
            return;
        }
        drop(st);
        self.send_net_wm_state(
            u32::from(maximized),
            atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            atoms._NET_WM_STATE_MAXIMIZED_VERT,
        );
    }

    pub(crate) fn apply_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let (pos, size) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.inner_position, st.inner_size)
        };
        move_to_fullscreen_monitor(self.xconn.xcb(), self.xwindow, fullscreen.as_ref(), pos, size);
        let atoms = self.xconn.atoms();
        self.send_net_wm_state(
            u32::from(fullscreen.is_some()),
            atoms._NET_WM_STATE_FULLSCREEN,
            0,
        );
    }

    pub(crate) fn apply_window_level(&self, level: WindowLevel) {
        let atoms = self.xconn.atoms();
        let st = self.state.lock().unwrap();
        if x11_net_wm_state_transport(st.visibility) == X11NetWmStateTransport::Property {
            match level {
                WindowLevel::AlwaysOnTop => {
                    self.update_unmapped_net_wm_state_locked(
                        &st,
                        &[atoms._NET_WM_STATE_ABOVE],
                        &[atoms._NET_WM_STATE_BELOW],
                    );
                }
                WindowLevel::AlwaysOnBottom => {
                    self.update_unmapped_net_wm_state_locked(
                        &st,
                        &[atoms._NET_WM_STATE_BELOW],
                        &[atoms._NET_WM_STATE_ABOVE],
                    );
                }
                WindowLevel::Normal => {
                    self.update_unmapped_net_wm_state_locked(
                        &st,
                        &[],
                        &[atoms._NET_WM_STATE_ABOVE, atoms._NET_WM_STATE_BELOW],
                    );
                }
            }
            return;
        }
        drop(st);
        self.send_net_wm_state(
            u32::from(level == WindowLevel::AlwaysOnTop),
            atoms._NET_WM_STATE_ABOVE,
            0,
        );
        self.send_net_wm_state(
            u32::from(level == WindowLevel::AlwaysOnBottom),
            atoms._NET_WM_STATE_BELOW,
            0,
        );
    }

    pub(super) fn send_net_wm_state(&self, action: u32, prop1: xproto::Atom, prop2: xproto::Atom) {
        let root = self.xconn.default_root().root;
        let atoms = self.xconn.atoms();
        self.xconn.send_client_msg(
            self.xwindow,
            root,
            atoms._NET_WM_STATE,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            [action, prop1, prop2, 1, 0],
        );
        self.xconn.xcb().flush().ok();
    }

    pub(crate) fn apply_cursor(&self, cursor: &Cursor, visible: bool) {
        if let Some((cursor_id, is_transient)) =
            self.cursor_cache.resolve(&self.xconn, cursor, visible)
        {
            self.xconn
                .xcb()
                .change_window_attributes(
                    self.xwindow,
                    &xproto::ChangeWindowAttributesAux::new().cursor(cursor_id),
                )
                .ok();
            // Store ONLY non-cached transient custom cursors in `transient_cursor`, freeing
            // whichever transient cursor was previously installed (never a cached theme cursor).
            let prev_transient = {
                let mut st = self.state.lock().unwrap();
                std::mem::replace(&mut st.transient_cursor, is_transient.then_some(cursor_id))
            };
            if let Some(old_id) = prev_transient {
                free_cursor(self.xconn.xcb(), old_id);
            }
            self.xconn.xcb().flush().ok();
        }
    }

    pub(crate) fn request_x11_focus(&self) {
        let atoms = self.xconn.atoms();
        let root = self.xconn.default_root().root;
        if self.xconn.hint_is_supported(atoms._NET_ACTIVE_WINDOW) {
            self.xconn.send_client_msg(
                self.xwindow,
                root,
                atoms._NET_ACTIVE_WINDOW,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                [1, x11::CURRENT_TIME, 0, 0, 0],
            );
        } else {
            self.xconn.xcb().set_input_focus(
                InputFocus::POINTER_ROOT,
                self.xwindow,
                x11::CURRENT_TIME,
            ).ok();
        }
        self.xconn.xcb().flush().ok();
    }

    pub(crate) fn mark_wm_state_changed(&self) {
        self.wm_state_changed.store(true, Ordering::Release);
    }

    pub(crate) fn take_wm_state_changed(&self) -> bool {
        self.wm_state_changed.swap(false, Ordering::AcqRel)
    }

    #[inline]
    pub(crate) fn is_minimized(&self) -> bool {
        (self.hidden_state.load(Ordering::Acquire) & HIDDEN_MASK) != 0
    }

    #[inline]
    pub(crate) fn set_hidden_flag(&self, flag: u8, on: bool) -> Option<bool> {
        update_hidden_flag(&self.hidden_state, flag, on)
    }

    pub(crate) fn note_sync_request(&self, value: sync::Int64) {
        if let Some(sc) = self.sync_counter.lock().unwrap().as_mut() {
            sc.state.note_request(value);
        }
    }

    pub(crate) fn note_sync_configure(&self) {
        if let Some(sc) = self.sync_counter.lock().unwrap().as_mut() {
            sc.state.note_configure();
        }
    }

    pub(crate) fn ack_sync_request(&self) -> bool {
        let ack = self
            .sync_counter
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|sc| sc.state.take_post_present_ack().map(|v| (sc.counter, v)));
        if let Some((counter, val)) = ack {
            SyncCounter::send_ack(self.xconn.xcb(), counter, val);
            true
        } else {
            false
        }
    }

    pub(crate) fn has_pending_sync_configure(&self) -> bool {
        self.sync_counter
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|sc| sc.state.has_pending_configure())
    }

    pub(crate) fn finish_sync_turn(&self) {
        let ack = self
            .sync_counter
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|sc| sc.state.finish_turn().map(|v| (sc.counter, v)));
        if let Some((counter, val)) = ack {
            SyncCounter::send_ack(self.xconn.xcb(), counter, val);
        }
    }

    pub(crate) fn destroy_sync_counter(&self) {
        if let Some(sc) = self.sync_counter.lock().unwrap().take() {
            sc.destroy(self.xconn.xcb());
        }
    }

    pub(crate) fn apply_mapped_or_visible_state(
        state: &Mutex<X11WindowState>,
    ) -> X11MapOrVisibleAction {
        let mut guard = state.lock().unwrap();
        let st = &mut *guard;
        step_x11_mapped_or_visible(
            &mut st.visibility,
            &mut st.desired_fullscreen,
            &mut st.pending_focus,
        )
    }

    pub(crate) fn finish_mapped_or_visible(&self, action: X11MapOrVisibleAction) {
        match action {
            X11MapOrVisibleAction::Unmap => {
                self.xconn.xcb().unmap_window(self.xwindow).ok();
                self.xconn.xcb().flush().ok();
            }
            X11MapOrVisibleAction::Apply { fullscreen, focus } => {
                if let Some(fs) = fullscreen {
                    self.apply_fullscreen(fs);
                }
                if focus {
                    self.request_x11_focus();
                }
            }
        }
    }

    pub(crate) fn on_mapped_or_visible(&self) {
        self.finish_mapped_or_visible(Self::apply_mapped_or_visible_state(&self.state));
    }

    pub(crate) fn record_press_serial(&self, kind: X11PressKind) -> u32 {
        static NEXT_X11_PRESS_SERIAL: AtomicU32 = AtomicU32::new(1);
        let serial = loop {
            let s = NEXT_X11_PRESS_SERIAL.fetch_add(1, Ordering::Relaxed);
            if s != 0 {
                break s;
            }
        };
        self.latest_press.store(pack_x11_press_serial(serial, kind), Ordering::Release);
        serial
    }

    pub(crate) fn clear_press_serial(&self) {
        self.latest_press.store(0, Ordering::Release);
    }

    pub(crate) fn latest_press_serial(&self) -> Option<X11CapturedSerial> {
        unpack_x11_press_serial(self.latest_press.load(Ordering::Acquire))
    }
}

/// Updates occlusion/hidden bits and reconciles `OCCLUDED_REPORTED`, returning `Some(occluded)`
/// only when `OCCLUDED_MASK` differs from the last reported edge.
pub(crate) fn update_hidden_flag(hidden_state: &AtomicU8, flag: u8, on: bool) -> Option<bool> {
    let mut prev = hidden_state.load(Ordering::Acquire);
    loop {
        let updated = if on { prev | flag } else { prev & !flag };
        let now_occluded = (updated & OCCLUDED_MASK) != 0;
        let was_reported = (prev & OCCLUDED_REPORTED) != 0;
        let next = if now_occluded { updated | OCCLUDED_REPORTED } else { updated & !OCCLUDED_REPORTED };
        if next == prev {
            return None;
        }
        match hidden_state.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return (now_occluded != was_reported).then_some(now_occluded),
            Err(cur) => prev = cur,
        }
    }
}

/// Clamps physical dimensions to `i32::MAX` so `hints::cast_size_to_hint` never wraps `u32` into
/// negative `WM_NORMAL_HINTS` values.
#[inline]
pub(crate) fn clamp_hint_size(size: Size) -> Size {
    match size {
        Size::Physical(p) => Size::Physical(PhysicalSize::new(
            p.width.min(i32::MAX as u32),
            p.height.min(i32::MAX as u32),
        )),
        other => other,
    }
}

/// Parses a `_NET_WM_STATE` `GetPropertyReply`.
///
/// Returns `Some(Vec::new())` when the property is absent (`type_ == NONE && format == 0`),
/// `Some(atoms)` for a complete 32-bit `ATOM` list, and `None` for truncated or mismatched
/// replies so callers never overwrite unrelated atoms on read failure.
pub(crate) fn parse_net_wm_state_reply(reply: &xproto::GetPropertyReply) -> Option<Vec<u32>> {
    if reply.type_ == u32::from(xproto::AtomEnum::NONE) && reply.format == 0 {
        return Some(Vec::new());
    }
    if reply.type_ != u32::from(xproto::AtomEnum::ATOM)
        || reply.format != 32
        || reply.bytes_after != 0
    {
        return None;
    }
    Some(reply.value32()?.collect())
}

fn pick_visual(
    screen: &xproto::Screen,
    requested: Option<u32>,
    transparent: bool,
) -> (u8, xproto::Visualid) {
    if let Some(vis_id) = requested {
        for d in &screen.allowed_depths {
            if d.visuals.iter().any(|v| v.visual_id == vis_id) {
                return (d.depth, vis_id);
            }
        }
    }
    if transparent {
        for d in &screen.allowed_depths {
            if d.depth == 32 {
                if let Some(v) = d.visuals.iter().find(|v| v.class == xproto::VisualClass::TRUE_COLOR)
                {
                    return (32, v.visual_id);
                }
            }
        }
    }
    (screen.root_depth, screen.root_visual)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::{HIDDEN_EWMH, HIDDEN_ICONIC, HIDDEN_MASK, HIDDEN_UNMAPPED, update_hidden_flag};

    #[test]
    fn hidden_state_preserves_pending_occluded_false_across_set_visible_clear() {
        let state = AtomicU8::new(0);
        // Initial with_visible(false) -> set_visible(true) -> MapNotify stays silent.
        state.fetch_and(!HIDDEN_UNMAPPED, Ordering::AcqRel);
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, false), None);
        assert_eq!(state.load(Ordering::Acquire) & HIDDEN_MASK, 0);

        // External UnmapNotify emits Occluded(true); set_visible clears HIDDEN_UNMAPPED
        // (keeping is_minimized false) while preserving OCCLUDED_REPORTED until MapNotify.
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, true), Some(true));
        assert_ne!(state.load(Ordering::Acquire) & HIDDEN_MASK, 0);
        state.fetch_and(!HIDDEN_UNMAPPED, Ordering::AcqRel);
        assert_eq!(state.load(Ordering::Acquire) & HIDDEN_MASK, 0);
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, false), Some(false));
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, false), None);

        // Overlapping flags never duplicate Occluded(true) or emit Occluded(false) early.
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, true), Some(true));
        state.fetch_and(!HIDDEN_UNMAPPED, Ordering::AcqRel);
        assert_eq!(update_hidden_flag(&state, HIDDEN_EWMH, true), None);
        assert_eq!(update_hidden_flag(&state, HIDDEN_UNMAPPED, false), None);
        assert_eq!(update_hidden_flag(&state, HIDDEN_ICONIC, true), None);
        assert_eq!(update_hidden_flag(&state, HIDDEN_EWMH, false), None);
        assert_eq!(update_hidden_flag(&state, HIDDEN_ICONIC, false), Some(false));
    }
}
