//! Linux X11 window and event-loop configuration and extension traits.

use crate::dpi::Size;
use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{Window, WindowAttributes};

/// X11 visual identifier (`VisualID`).
pub type XVisualID = u32;

/// X11 window XID.
pub type XWindow = u32;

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

/// X11-specific methods on [`Window`].
pub trait WindowExtX11 {
    /// Returns and clears whether `_NET_WM_STATE` changed since the previous poll.
    fn take_wm_state_changed(&self) -> bool;

    /// Acknowledges a pending `_NET_WM_SYNC_REQUEST` counter after presenting a resized frame.
    fn ack_sync_request(&self) -> bool;
}

impl WindowExtX11 for Window {
    fn take_wm_state_changed(&self) -> bool { self.platform().x11_take_wm_state_changed() }
    fn ack_sync_request(&self) -> bool { self.platform().x11_ack_sync_request() }
}

/// X11-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtX11 {
    /// Returns `true` when this event loop is running on X11.
    fn is_x11(&self) -> bool;
}

impl ActiveEventLoopExtX11 for ActiveEventLoop {
    fn is_x11(&self) -> bool { self.platform().is_x11() }
}

/// X11-specific methods on [`EventLoop`].
pub trait EventLoopExtX11 {
    /// Returns `true` when this event loop uses X11.
    fn is_x11(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtX11 for EventLoop<T> {
    #[inline]
    fn is_x11(&self) -> bool {
        self.platform().is_x11()
    }
}

/// X11-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtX11 {
    /// Selects X11 as the preferred Unix display backend (last call wins).
    fn with_x11(&mut self) -> &mut Self;
    /// Allows creating the event loop off the main thread.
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
    /// Returns the X11 RandR CRTC identifier (or `0` off X11).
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