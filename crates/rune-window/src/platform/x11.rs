//! Linux X11 window and event-loop configuration and extension traits.

#![forbid(unsafe_code)]

use crate::dpi::Size;
use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{Window, WindowAttributes, WindowLevel};

macro_rules! if_x11 {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
        { $then }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11")))]
        { $fallback }
    }};
}

pub use super::x11_dnd::{
    X11_DND_READ_IDLE_TIMEOUT, X11DndAction, X11DndOfferEvent, X11DndReadError,
    X11PromisedDragGuard,
};
#[allow(unused_imports)]
pub(crate) use super::x11_dnd::{
    ActiveX11Read, ActiveX11ReadPhase, OpenX11Offer, PositionDecision, X11_DND_MAX_MIME_LEN,
    X11_DND_MAX_OFFER_MIMES, X11_DND_MAX_PREVIEW_BYTES, X11_DND_PREVIEW_IDLE_TIMEOUT,
    X11DndFeedbackState, X11DndOfferChannel, X11IncrReceiver,
    X11IncrStep, decode_xdnd_position_root, lookup_x11_promised_drag, matches_x11_offer_notify,
    pack_dnd_drop_root, plan_dnd_enter_cleanup, unpack_dnd_drop_root, x11_dnd_long_length,
};

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
use crate::unix::x11::{X11Window, connection::XConnection, ops as x11_ops};

/// X11 visual identifier (`VisualID`).
pub type XVisualID = u32;

/// X11 window XID.
pub type XWindow = u32;

/// Kind of user press/down input event captured on an X11 window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X11PressKind {
    Pointer,
    Touch,
    Keyboard,
}

/// Press/down input serial captured synchronously by `rune-window`'s primary X11 event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct X11CapturedSerial {
    pub serial: u32,
    pub kind: X11PressKind,
}

/// Connection-bound handle to the exact `XConnection` that created a window.
///
/// Holding this handle guarantees follow-up X11 requests (appmenu properties, overlay input SHAPE
/// regions, input focus, stacking order, root geometry) always target the originating connection
/// even if another `X11EventLoop` is constructed later.
#[derive(Clone)]
pub struct X11ConnectionHandle {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
    xconn: std::sync::Arc<XConnection>,
}

impl X11ConnectionHandle {
    /// Sets or clears `_KDE_NET_WM_APPMENU_*` properties for `xwindow` on this connection.
    pub fn set_appmenu(&self, xwindow: XWindow, service_and_path: Option<(&str, &str)>) -> bool {
        if_x11!(x11_ops::set_appmenu_on(&self.xconn, xwindow, service_and_path), else {
            let _ = (xwindow, service_and_path);
            false
        })
    }

    /// Sets X11 SHAPE input rectangles (`None` resets to full window) for `xwindow`.
    pub fn set_input_shape_rects(
        &self,
        xwindow: XWindow,
        rects: Option<&[(i16, i16, u16, u16)]>,
    ) -> bool {
        if_x11!(x11_ops::set_input_shape_on(&self.xconn, xwindow, rects), else {
            let _ = (xwindow, rects);
            false
        })
    }

    /// Sets X11 keyboard input focus (`InputFocus::PARENT`) on `xwindow`.
    pub fn set_input_focus(&self, xwindow: XWindow) -> bool {
        if_x11!(x11_ops::set_input_focus_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            false
        })
    }

    /// Returns `(root_x, root_y, width, height)` for `xwindow` on this connection.
    pub fn root_geometry(&self, xwindow: XWindow) -> Option<(i32, i32, u32, u32)> {
        if_x11!(x11_ops::root_geometry_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            None
        })
    }

    /// Returns `(root_x, root_y)` for `xwindow` on this connection.
    pub fn root_origin(&self, xwindow: XWindow) -> Option<(i32, i32)> {
        if_x11!(x11_ops::root_origin_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            None
        })
    }

    /// Raises each window in `xwindows` in stacking order (`StackMode::ABOVE`) on this connection.
    pub fn raise_windows_in_order(&self, xwindows: &[XWindow]) {
        if_x11!(x11_ops::raise_windows_in_order_on(&self.xconn, xwindows), else {
            let _ = xwindows;
        })
    }
}

/// Raw EWMH / GTK window-manager properties read in one pipelined round-trip on the primary X11
/// connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11WmProperties {
    pub net_supported: Option<Vec<u32>>,
    pub frame_extents: Option<Vec<u32>>,
    pub client_edge_constraints: Option<Vec<u32>>,
    pub frame_edge_constraints: Option<Vec<u32>>,
    pub wm_state: Option<Vec<u32>>,
    pub allowed_actions: Option<Vec<u32>>,
    pub net_workarea: Option<Vec<u32>>,
    pub current_desktop: Option<u32>,
    pub has_wm_frame: bool,
    pub root_x: i32,
    pub root_y: i32,
    pub width: u32,
    pub height: u32,
    pub atom_gtk_edge_constraints: u32,
    pub atom_gtk_show_window_menu: u32,
    pub atom_action_minimize: u32,
    pub atom_action_maximize_horz: u32,
    pub atom_action_maximize_vert: u32,
    pub atom_action_fullscreen: u32,
    pub atom_action_close: u32,
    pub atom_state_maximized_horz: u32,
    pub atom_state_maximized_vert: u32,
    pub atom_state_fullscreen: u32,
}

/// EWMH `_NET_WM_WINDOW_TYPE` hint values.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WindowType {
    Desktop,
    Dock,
    Toolbar,
    Menu,
    Utility,
    Splash,
    Dialog,
    DropdownMenu,
    PopupMenu,
    Tooltip,
    Notification,
    Combo,
    Dnd,
    #[default]
    Normal,
}

/// X11-specific window creation options stored in [`WindowAttributes::x11`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct X11WindowAttributes {
    pub visual_id: Option<XVisualID>,
    pub screen_id: Option<i32>,
    pub general_name: Option<String>,
    pub instance_name: Option<String>,
    pub override_redirect: bool,
    pub window_types: Vec<WindowType>,
    pub base_size: Option<Size>,
    pub embed_parent_window: Option<XWindow>,
}

/// X11-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtX11 {
    fn with_x11_visual(self, visual_id: XVisualID) -> Self;
    fn with_x11_screen(self, screen_id: i32) -> Self;
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
    fn with_override_redirect(self, override_redirect: bool) -> Self;
    fn with_x11_window_type(self, x11_window_types: Vec<WindowType>) -> Self;
    fn with_base_size<S: Into<Size>>(self, base_size: S) -> Self;
    fn with_embed_parent_window(self, parent_window_id: XWindow) -> Self;
}

impl WindowAttributesExtX11 for WindowAttributes {
    fn with_x11_visual(mut self, visual_id: XVisualID) -> Self { self.x11.visual_id = Some(visual_id); self }
    fn with_x11_screen(mut self, screen_id: i32) -> Self { self.x11.screen_id = Some(screen_id); self }
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.x11.general_name = Some(general.into());
        self.x11.instance_name = Some(instance.into());
        self
    }
    fn with_override_redirect(mut self, override_redirect: bool) -> Self { self.x11.override_redirect = override_redirect; self }
    fn with_x11_window_type(mut self, x11_window_types: Vec<WindowType>) -> Self { self.x11.window_types = x11_window_types; self }
    fn with_base_size<S: Into<Size>>(mut self, base_size: S) -> Self { self.x11.base_size = Some(base_size.into()); self }
    fn with_embed_parent_window(mut self, parent_window_id: XWindow) -> Self { self.x11.embed_parent_window = Some(parent_window_id); self }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
#[inline]
fn as_x11_window(window: &Window) -> Option<&X11Window> {
    window.inner.as_x11()
}

/// X11-specific methods on [`Window`].
pub trait WindowExtX11 {
    fn x11_window_id(&self) -> Option<XWindow>;
    fn x11_visual_id(&self) -> Option<XVisualID>;
    fn x11_screen_id(&self) -> Option<usize>;
    fn x11_connection_handle(&self) -> Option<X11ConnectionHandle>;
    fn x11_ungrab_pointer(&self);
    fn set_x11_aspect_ratio(&self, ratio: Option<(i32, i32)>);
    fn set_x11_transient_for(&self, parent_xid: XWindow, modal: bool) -> Result<(), bool>;
    fn set_x11_skip_taskbar(&self, skip: Option<bool>, level: Option<WindowLevel>, before_remap: bool);
    fn set_x11_appmenu(&self, service_and_path: Option<(&str, &str)>) -> bool;
    fn has_x11_gtk_window_menu(&self) -> bool;
    fn show_x11_window_menu_at_root_or_offset(&self, window_offset: Option<(i32, i32)>) -> bool;
    fn activate_x11_startup(&self, active_data: [u32; 5], startup_chunks: &[(bool, [u8; 20])]) -> bool;
    fn read_x11_wm_properties(&self) -> Option<X11WmProperties>;
    fn has_x11_shape_extension(&self) -> bool;
    fn set_x11_input_shape_rects(&self, rects: Option<&[(i16, i16, u16, u16)]>) -> bool;
    fn set_x11_input_focus(&self) -> bool;
    fn raise_x11_above(&self);
    fn x11_root_geometry(&self) -> Option<(i32, i32, u32, u32)>;
    fn take_wm_state_changed(&self) -> bool;
    fn ack_sync_request(&self) -> bool;
    /// Marks whether the host supplies explicit XDND drop acceptance via [`Self::set_x11_dnd_feedback`].
    fn set_x11_dnd_feedback_managed(&self, managed: bool);
    /// Updates the hovered XDND acceptance for this window and flushes any deferred `XdndStatus`.
    fn set_x11_dnd_feedback(&self, accepted: bool);
    /// Updates the hovered XDND acceptance only when the window's position generation still
    /// matches `generation`, preventing stale feedback from an earlier `XdndPosition`.
    fn set_x11_dnd_feedback_for_gen(&self, accepted: bool, generation: u64);
    /// Updates the hovered XDND acceptance and chosen action (`None` rejects) only when the
    /// window's position generation still matches `generation`.
    fn set_x11_dnd_feedback_action_for_gen(&self, action: Option<X11DndAction>, generation: u64);
    /// Returns the window's monotonic X11 XDND position/session feedback generation.
    fn x11_dnd_feedback_gen(&self) -> u64;
    /// Returns the latched root-window coordinates `(x, y)` of an active promised `XdndPosition`.
    fn x11_dnd_hover_root_position(&self) -> Option<(i32, i32)>;
    /// Returns the latched root-window coordinates `(x, y)` of an accepted promised XDND drop.
    fn x11_dnd_drop_root_position(&self) -> Option<(i32, i32)>;
    /// Configures whether this window inspects local-file (`text/uri-list`) and/or arbitrary
    /// external MIME-offer XDND drags.
    fn set_x11_dnd_offer_interest(&self, files: bool, mimes: bool);
    /// Drains queued [`X11DndOfferEvent`]s for this window.
    fn take_x11_dnd_offer_events(&self) -> Vec<X11DndOfferEvent>;
    /// Starts a bounded, `INCR`-capable `XdndSelection` read for `mime` on the open drop offer.
    fn request_x11_dnd_offer_read(&self, read_id: u64, mime: &str, max_bytes: usize);
    /// Cancels any in-flight `XdndSelection` MIME-offer read on this window.
    fn cancel_x11_dnd_offer_read(&self);
    /// Finishes (with `Some(action)`) or rejects (`None`) the open XDND MIME-offer drop.
    fn finish_x11_dnd_offer(&self, action: Option<X11DndAction>);
    /// Returns the latest press/down serial (pointer button press, touch begin, or fresh key press)
    /// captured synchronously on this X11 window, or `None` if none is active.
    fn x11_latest_press_serial(&self) -> Option<X11CapturedSerial>;
}

impl WindowExtX11 for Window {
    fn x11_window_id(&self) -> Option<XWindow> {
        if_x11!(as_x11_window(self).map(|w| w.inner.xwindow), else None)
    }
    fn x11_visual_id(&self) -> Option<XVisualID> {
        if_x11!(as_x11_window(self).map(|w| w.inner.visual_id), else None)
    }
    fn x11_screen_id(&self) -> Option<usize> {
        if_x11!(as_x11_window(self).map(|w| w.inner.xconn.default_screen_index()), else None)
    }
    fn x11_connection_handle(&self) -> Option<X11ConnectionHandle> {
        if_x11!(
            as_x11_window(self).map(|w| X11ConnectionHandle {
                xconn: std::sync::Arc::clone(&w.inner.xconn),
            }),
            else None
        )
    }
    fn x11_ungrab_pointer(&self) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::ungrab_pointer(&w.inner); }, else ())
    }
    fn set_x11_aspect_ratio(&self, ratio: Option<(i32, i32)>) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::set_aspect_ratio(&w.inner, ratio); }, else { let _ = ratio; })
    }
    fn set_x11_transient_for(&self, parent_xid: XWindow, modal: bool) -> Result<(), bool> {
        if_x11!(
            as_x11_window(self).map_or(Err(false), |w| x11_ops::set_transient_for(&w.inner, parent_xid, modal)),
            else { let _ = (parent_xid, modal); Err(false) }
        )
    }
    fn set_x11_skip_taskbar(&self, skip: Option<bool>, level: Option<WindowLevel>, before_remap: bool) {
        if_x11!(
            if let Some(w) = as_x11_window(self) { x11_ops::set_skip_taskbar(&w.inner, skip, level, before_remap); },
            else { let _ = (skip, level, before_remap); }
        )
    }
    fn set_x11_appmenu(&self, service_and_path: Option<(&str, &str)>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::set_appmenu(&w.inner, service_and_path)),
            else { let _ = service_and_path; false }
        )
    }
    fn has_x11_gtk_window_menu(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| x11_ops::has_gtk_window_menu(&w.inner)), else false)
    }
    fn show_x11_window_menu_at_root_or_offset(&self, window_offset: Option<(i32, i32)>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::show_window_menu_at(&w.inner, window_offset)),
            else { let _ = window_offset; false }
        )
    }
    fn activate_x11_startup(&self, active_data: [u32; 5], startup_chunks: &[(bool, [u8; 20])]) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::activate_startup(&w.inner, active_data, startup_chunks)),
            else { let _ = (active_data, startup_chunks); false }
        )
    }
    fn read_x11_wm_properties(&self) -> Option<X11WmProperties> {
        if_x11!(as_x11_window(self).and_then(|w| x11_ops::read_wm_properties(&w.inner)), else None)
    }
    fn has_x11_shape_extension(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| w.inner.xconn.shape_supported()), else false)
    }
    fn set_x11_input_shape_rects(&self, rects: Option<&[(i16, i16, u16, u16)]>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::set_input_shape_rects(&w.inner, rects)),
            else { let _ = rects; false }
        )
    }
    fn set_x11_input_focus(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| x11_ops::set_input_focus(&w.inner)), else false)
    }
    fn raise_x11_above(&self) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::raise_above(&w.inner); }, else ())
    }
    fn x11_root_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        if_x11!(as_x11_window(self).and_then(|w| x11_ops::root_geometry(&w.inner)), else None)
    }
    fn take_wm_state_changed(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| w.inner.take_wm_state_changed()), else false)
    }
    fn ack_sync_request(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| w.inner.ack_sync_request()), else false)
    }
    fn set_x11_dnd_feedback_managed(&self, managed: bool) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.set_dnd_feedback_managed(managed); }, else { let _ = managed; })
    }
    fn set_x11_dnd_feedback(&self, accepted: bool) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.set_dnd_feedback(accepted, None); }, else { let _ = accepted; })
    }
    fn set_x11_dnd_feedback_for_gen(&self, accepted: bool, generation: u64) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.set_dnd_feedback(accepted, Some(generation)); }, else { let _ = (accepted, generation); })
    }
    fn set_x11_dnd_feedback_action_for_gen(&self, action: Option<X11DndAction>, generation: u64) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.set_dnd_feedback_action(action, Some(generation)); }, else { let _ = (action, generation); })
    }
    fn x11_dnd_feedback_gen(&self) -> u64 {
        if_x11!(as_x11_window(self).map_or(0, |w| w.inner.dnd_feedback_gen()), else 0)
    }
    fn x11_dnd_hover_root_position(&self) -> Option<(i32, i32)> {
        if_x11!(as_x11_window(self).and_then(|w| w.inner.dnd_hover_root_position()), else None)
    }
    fn x11_dnd_drop_root_position(&self) -> Option<(i32, i32)> {
        if_x11!(as_x11_window(self).and_then(|w| w.inner.dnd_drop_root_position()), else None)
    }
    fn set_x11_dnd_offer_interest(&self, files: bool, mimes: bool) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.set_dnd_offer_interest(files, mimes); }, else { let _ = (files, mimes); })
    }
    fn take_x11_dnd_offer_events(&self) -> Vec<X11DndOfferEvent> {
        if_x11!(as_x11_window(self).map_or_else(Vec::new, |w| w.inner.take_dnd_offer_events()), else Vec::new())
    }
    fn request_x11_dnd_offer_read(&self, read_id: u64, mime: &str, max_bytes: usize) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.request_dnd_offer_read(read_id, mime, max_bytes); }, else { let _ = (read_id, mime, max_bytes); })
    }
    fn cancel_x11_dnd_offer_read(&self) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.cancel_dnd_offer_read(); }, else ())
    }
    fn finish_x11_dnd_offer(&self, action: Option<X11DndAction>) {
        if_x11!(if let Some(w) = as_x11_window(self) { w.inner.finish_dnd_offer(action); }, else { let _ = action; })
    }
    fn x11_latest_press_serial(&self) -> Option<X11CapturedSerial> {
        if_x11!(as_x11_window(self).and_then(|w| w.inner.latest_press_serial()), else None)
    }
}

/// X11-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtX11 {
    fn is_x11(&self) -> bool;
}

impl ActiveEventLoopExtX11 for ActiveEventLoop {
    fn is_x11(&self) -> bool { if_x11!(self.inner.is_x11(), else false) }
}

/// X11-specific methods on [`EventLoop`].
pub trait EventLoopExtX11 {
    fn is_x11(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtX11 for EventLoop<T> {
    #[inline]
    fn is_x11(&self) -> bool { if_x11!(self.inner.is_x11(), else false) }
}

/// X11-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtX11 {
    fn with_x11(&mut self) -> &mut Self;
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtX11 for EventLoopBuilder<T> {
    fn with_x11(&mut self) -> &mut Self {
        self.unix.backend = UnixBackendPreference::X11;
        self
    }
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.unix.any_thread = any_thread;
        self
    }
}

/// X11-specific monitor identifier accessors on [`MonitorHandle`].
pub trait MonitorHandleExtX11 {
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtX11 for MonitorHandle {
    fn native_id(&self) -> u32 {
        match *self.native_id_info() {
            MonitorNativeId::X11(id) => id,
            _ => 0,
        }
    }
}

pub fn x11_query_root_pointer() -> Option<(i32, i32)> {
    if_x11!(x11_ops::query_root_pointer(), else None)
}
pub fn x11_randr_output_crtc(output: u32) -> Option<u32> {
    if_x11!(x11_ops::randr_output_crtc(output), else { let _ = output; None })
}
pub fn x11_work_area_raw() -> Option<(Vec<u32>, Option<u32>)> {
    if_x11!(x11_ops::work_area_raw(), else None)
}
pub fn x11_xsettings_and_resources(screen: Option<usize>) -> Option<(Option<Vec<u8>>, Option<String>)> {
    if_x11!(x11_ops::xsettings_and_resources(screen), else { let _ = screen; None })
}

#[cfg_attr(
    not(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        feature = "x11",
    )),
    allow(dead_code)
)]
mod protocol_state {
    use crate::dpi::{PhysicalPosition, PhysicalSize};
    use crate::window::{Fullscreen, WindowLevel};

    /// X11 wire-protocol `SendEvent` bit in `response_type` (`0x80`).
    pub(crate) const X11_SEND_EVENT_MASK: u8 = 0x80;

    /// Outcome of evaluating an X11 `ConfigureNotify` event against cached window geometry.
    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub(crate) struct X11ConfigureOutcome {
        pub(crate) new_size: PhysicalSize<u32>,
        pub(crate) new_pos: PhysicalPosition<i32>,
        pub(crate) resized: bool,
        pub(crate) moved: bool,
    }

    /// Evaluates an X11 `ConfigureNotify` event per ICCCM §4.1.5 / §4.2.3.
    ///
    /// Trusts `(ev_x, ev_y)` directly ONLY when the event is synthetic
    /// (`(response_type & 0x80) != 0`), `override_redirect` is set, or the window's parent is the
    /// root window. Otherwise calls `translate_root_origin` (outside any window-state mutex) to
    /// resolve root-relative coordinates, suppressing bogus parent-relative `(0, 0)` moves on
    /// reparented resizes while still emitting genuine top-left resize origin moves. Preserves
    /// `current_pos` when `translate_root_origin` returns `None`.
    pub(crate) fn evaluate_x11_configure_notify(
        response_type: u8,
        override_redirect: bool,
        is_root_parent: bool,
        ev_x: i16,
        ev_y: i16,
        ev_width: u16,
        ev_height: u16,
        current_size: PhysicalSize<u32>,
        current_pos: PhysicalPosition<i32>,
        translate_root_origin: impl FnOnce() -> Option<(i32, i32)>,
    ) -> X11ConfigureOutcome {
        let is_synthetic = (response_type & X11_SEND_EVENT_MASK) != 0;
        let new_size = PhysicalSize::new(u32::from(ev_width).max(1), u32::from(ev_height).max(1));
        let new_pos = if is_synthetic || override_redirect || is_root_parent {
            PhysicalPosition::new(i32::from(ev_x), i32::from(ev_y))
        } else if let Some((root_x, root_y)) = translate_root_origin() {
            PhysicalPosition::new(root_x, root_y)
        } else {
            current_pos
        };
        X11ConfigureOutcome {
            new_size,
            new_pos,
            resized: current_size != new_size,
            moved: current_pos != new_pos,
        }
    }

    /// Visibility lifecycle for deferred X11 focus and fullscreen application.
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub(crate) enum X11Visibility {
        No,
        YesWait,
        Yes,
    }

    /// Action returned by [`step_x11_mapped_or_visible`] on `MapNotify` or `VisibilityNotify`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum X11MapOrVisibleAction {
        /// Window is hidden (`X11Visibility::No`) and must be unmapped immediately.
        Unmap,
        /// Window is mapped/visible; apply any drained fullscreen or focus request.
        Apply {
            fullscreen: Option<Option<Fullscreen>>,
            focus: bool,
        },
    }

    /// Advances X11 visibility state when `MapNotify` or `VisibilityNotify` arrives.
    ///
    /// - `No` -> `Unmap` (preserves deferred fullscreen and focus state).
    /// - `YesWait` -> transitions to `Yes` and drains `(desired_fullscreen.take(), mem::take(pending_focus))`.
    /// - `Yes` -> idempotent for fullscreen, draining any newly queued `pending_focus`.
    pub(crate) fn step_x11_mapped_or_visible(
        visibility: &mut X11Visibility,
        desired_fullscreen: &mut Option<Option<Fullscreen>>,
        pending_focus: &mut bool,
    ) -> X11MapOrVisibleAction {
        match *visibility {
            X11Visibility::No => X11MapOrVisibleAction::Unmap,
            X11Visibility::YesWait => {
                *visibility = X11Visibility::Yes;
                X11MapOrVisibleAction::Apply {
                    fullscreen: desired_fullscreen.take(),
                    focus: std::mem::take(pending_focus),
                }
            }
            X11Visibility::Yes => X11MapOrVisibleAction::Apply {
                fullscreen: None,
                focus: std::mem::take(pending_focus),
            },
        }
    }

    /// Returns `true` when `set_fullscreen` must defer sending a `_NET_WM_STATE` `ClientMessage`
    /// until the window finishes mapping (`No` or `YesWait`).
    #[inline]
    pub(crate) const fn should_defer_x11_fullscreen(visibility: X11Visibility) -> bool {
        !matches!(visibility, X11Visibility::Yes)
    }

    /// Atom IDs for EWMH `_NET_WM_STATE` values configured before map and while unmapped.
    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub(crate) struct X11NetWmStateAtoms {
        pub(crate) maximized_horz: u32,
        pub(crate) maximized_vert: u32,
        pub(crate) above: u32,
        pub(crate) below: u32,
        pub(crate) fullscreen: u32,
    }

    /// Transport selected for `_NET_WM_STATE` updates based on window visibility.
    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub(crate) enum X11NetWmStateTransport {
        /// Window is unmapped (`X11Visibility::No`): mutate `_NET_WM_STATE` property in-place.
        Property,
        /// Window is mapping or mapped (`YesWait` / `Yes`): send EWMH `ClientMessage`.
        ClientMessage,
    }

    /// Chooses direct `_NET_WM_STATE` property writes while unmapped vs EWMH `ClientMessage`s once
    /// mapping or mapped.
    #[inline]
    pub(crate) const fn x11_net_wm_state_transport(
        visibility: X11Visibility,
    ) -> X11NetWmStateTransport {
        match visibility {
            X11Visibility::No => X11NetWmStateTransport::Property,
            X11Visibility::YesWait | X11Visibility::Yes => X11NetWmStateTransport::ClientMessage,
        }
    }

    /// Builds the deduplicated initial `_NET_WM_STATE` `ATOM[]` property list to set before
    /// `map_window`, avoiding pre-map `ClientMessage`s that window managers drop.
    pub(crate) fn build_initial_net_wm_state_atoms(
        atoms: &X11NetWmStateAtoms,
        maximized: bool,
        window_level: WindowLevel,
        fullscreen: bool,
    ) -> Vec<u32> {
        let mut out = Vec::with_capacity(4);
        let mut push_unique = |atom: u32| {
            if atom != 0 && !out.contains(&atom) {
                out.push(atom);
            }
        };
        if maximized {
            push_unique(atoms.maximized_horz);
            push_unique(atoms.maximized_vert);
        }
        match window_level {
            WindowLevel::AlwaysOnTop => push_unique(atoms.above),
            WindowLevel::AlwaysOnBottom => push_unique(atoms.below),
            WindowLevel::Normal => {}
        }
        if fullscreen {
            push_unique(atoms.fullscreen);
        }
        out
    }

    /// Merges `add` atoms and removes `remove` atoms against `existing` `_NET_WM_STATE` property
    /// atoms while unmapped (`X11Visibility::No`), preserving unrelated atoms such as
    /// `_NET_WM_STATE_MODAL` and `_NET_WM_STATE_SKIP_TASKBAR` without duplicates.
    pub(crate) fn sync_unmapped_net_wm_state_atoms(
        existing: &[u32],
        add: &[u32],
        remove: &[u32],
    ) -> Vec<u32> {
        let mut out = Vec::with_capacity(existing.len() + add.len());
        for &atom in existing {
            if atom != 0 && !remove.contains(&atom) && !out.contains(&atom) {
                out.push(atom);
            }
        }
        for &atom in add {
            if atom != 0 && !out.contains(&atom) {
                out.push(atom);
            }
        }
        out
    }

    /// Packs a non-zero X11 press serial and [`super::X11PressKind`] into an atomic `u64` slot
    /// (`0` represents no active press serial).
    #[inline]
    pub(crate) const fn pack_x11_press_serial(serial: u32, kind: super::X11PressKind) -> u64 {
        if serial == 0 {
            return 0;
        }
        let tag: u64 = match kind {
            super::X11PressKind::Pointer => 1,
            super::X11PressKind::Touch => 2,
            super::X11PressKind::Keyboard => 3,
        };
        ((serial as u64) << 8) | tag
    }

    /// Unpacks a packed X11 press serial stored by [`pack_x11_press_serial`].
    #[inline]
    pub(crate) const fn unpack_x11_press_serial(packed: u64) -> Option<super::X11CapturedSerial> {
        let kind = match packed & 0xFF {
            1 => super::X11PressKind::Pointer,
            2 => super::X11PressKind::Touch,
            3 => super::X11PressKind::Keyboard,
            _ => return None,
        };
        let serial = (packed >> 8) as u32;
        if serial == 0 {
            return None;
        }
        Some(super::X11CapturedSerial { serial, kind })
    }
}

#[allow(unused_imports)]
pub(crate) use self::protocol_state::{
    X11_SEND_EVENT_MASK, X11ConfigureOutcome, X11MapOrVisibleAction, X11NetWmStateAtoms,
    X11NetWmStateTransport, X11Visibility, build_initial_net_wm_state_atoms,
    evaluate_x11_configure_notify, pack_x11_press_serial, should_defer_x11_fullscreen,
    step_x11_mapped_or_visible, sync_unmapped_net_wm_state_atoms, unpack_x11_press_serial,
    x11_net_wm_state_transport,
};

#[cfg(test)]
#[path = "x11_tests.rs"]
mod tests;