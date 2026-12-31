//! Window identifiers, creation attributes, chrome/WM state types, and the [`Window`] handle.

use std::fmt;

use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use rune_alloc::bitflags;

use crate::backend::{WindowBackend, WindowInner};
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event_loop::{ExternalError, NotSupportedError};
use crate::monitor::{MonitorHandle, VideoModeHandle};
use crate::platform::{
    MacOSWindowAttributes, WaylandWindowAttributes, WebWindowAttributes, WindowsWindowAttributes,
    X11WindowAttributes,
};

pub use crate::cursor::{BadImage, Cursor, CursorIcon, CustomCursor, CustomCursorSource};
pub use crate::icon::{BadIcon, Icon};

/// Unique identifier for a live window within an event loop.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u64);

impl WindowId {
    /// Returns a dummy identifier useful in tests and headless stubs.
    #[inline]
    pub const fn dummy() -> Self {
        Self(0)
    }
}

impl From<u64> for WindowId {
    #[inline]
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl From<WindowId> for u64 {
    #[inline]
    fn from(id: WindowId) -> Self {
        id.0
    }
}

/// Correlation serial for asynchronous windowing requests such as startup activation tokens.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AsyncRequestSerial(pub u64);

impl AsyncRequestSerial {
    /// Creates a serial from a raw counter value.
    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
}

bitflags! {
    /// Standard title-bar window control buttons.
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub struct WindowButtons: u32 {
        const CLOSE = 1 << 0;
        const MINIMIZE = 1 << 1;
        const MAXIMIZE = 1 << 2;
    }
}

impl Default for WindowButtons {
    fn default() -> Self {
        Self::all()
    }
}

/// Stacking z-order level of a top-level window.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WindowLevel {
    AlwaysOnBottom,
    #[default]
    Normal,
    AlwaysOnTop,
}

/// Window light or dark appearance theme.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Theme {
    Light,
    Dark,
}

/// Fullscreen presentation mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fullscreen {
    /// Exclusive display mode switch on a monitor.
    Exclusive(VideoModeHandle),
    /// Borderless fullscreen on the specified monitor (or current monitor if `None`).
    Borderless(Option<MonitorHandle>),
}

/// Semantic hint for OS Input Method Editors and on-screen keyboards.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImePurpose {
    #[default]
    Normal,
    Password,
    Terminal,
}

/// Edge or corner from which an interactive OS window resize starts.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum ResizeDirection {
    East,
    North,
    NorthEast,
    NorthWest,
    South,
    SouthEast,
    SouthWest,
    West,
}

impl From<ResizeDirection> for CursorIcon {
    fn from(direction: ResizeDirection) -> Self {
        match direction {
            ResizeDirection::East => Self::EResize,
            ResizeDirection::North => Self::NResize,
            ResizeDirection::NorthEast => Self::NeResize,
            ResizeDirection::NorthWest => Self::NwResize,
            ResizeDirection::South => Self::SResize,
            ResizeDirection::SouthEast => Self::SeResize,
            ResizeDirection::SouthWest => Self::SwResize,
            ResizeDirection::West => Self::WResize,
        }
    }
}

/// Pointer confinement or lock mode inside a window.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum CursorGrabMode {
    #[default]
    None,
    Confined,
    Locked,
}

/// Attention request urgency for dock bounce / taskbar flash / X11 urgency hint.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum UserAttentionType {
    Critical,
    #[default]
    Informational,
}

/// Opaque XDG/X11 startup-notification activation token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActivationToken {
    token: String,
}

impl ActivationToken {
    /// Wraps a raw startup-notification token string.
    #[inline]
    pub fn from_raw(token: String) -> Self {
        Self { token }
    }

    /// Consumes the token and returns the underlying raw string.
    #[inline]
    pub fn into_raw(self) -> String {
        self.token
    }

    /// Borrows the raw token string.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.token
    }
}

/// Tiled edges reported by Wayland `xdg_toplevel` v2+ configure state.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub struct WaylandTiledEdges {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

impl WaylandTiledEdges {
    /// Creates a [`WaylandTiledEdges`] value from `[top, right, bottom, left]`.
    #[inline]
    pub const fn from_array(edges: [bool; 4]) -> Self {
        Self { top: edges[0], right: edges[1], bottom: edges[2], left: edges[3] }
    }

    /// Returns `[top, right, bottom, left]`.
    #[inline]
    pub const fn to_array(self) -> [bool; 4] {
        [self.top, self.right, self.bottom, self.left]
    }
}

bitflags! {
    /// Compositor window-management capabilities reported by Wayland `xdg_toplevel` v5+.
    #[derive(Default, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct WaylandWmCapabilities: u16 {
        const WINDOW_MENU = 1 << 0;
        const MAXIMIZE = 1 << 1;
        const FULLSCREEN = 1 << 2;
        const MINIMIZE = 1 << 3;
    }
}

crate::impl_flags_debug!(WindowButtons, WaylandWmCapabilities);

/// Confirmed Wayland `xdg_toplevel` / `xdg-decoration` configure snapshot.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub struct WaylandWmState {
    /// `true` when `xdg-decoration` negotiated server-side decorations.
    pub server_decorations: bool,
    /// Tiled edges (`Some` on `xdg_toplevel` v2+, `None` below v2).
    pub tiled_edges: Option<WaylandTiledEdges>,
    /// Supported compositor capabilities (`Some` on `xdg_toplevel` v5+, `None` below v5).
    pub capabilities: Option<WaylandWmCapabilities>,
}

impl WaylandWmState {
    /// Converts to the compact tuple `(server_decorations, tiled_edges, capability_bits)`.
    #[inline]
    pub const fn to_tuple(self) -> (bool, Option<[bool; 4]>, Option<u16>) {
        let edges = match self.tiled_edges {
            Some(e) => Some(e.to_array()),
            None => None,
        };
        let caps = match self.capabilities {
            Some(c) => Some(c.bits()),
            None => None,
        };
        (self.server_decorations, edges, caps)
    }
}

/// Complete specification used to create a new platform window.
#[derive(Debug, Clone)]
pub struct WindowAttributes {
    pub inner_size: Option<Size>,
    pub min_inner_size: Option<Size>,
    pub max_inner_size: Option<Size>,
    pub position: Option<Position>,
    pub resizable: bool,
    pub enabled_buttons: WindowButtons,
    pub title: String,
    pub maximized: bool,
    pub fullscreen: Option<Fullscreen>,
    pub visible: bool,
    pub transparent: bool,
    pub blur: bool,
    pub decorations: bool,
    pub window_level: WindowLevel,
    pub window_icon: Option<Icon>,
    pub preferred_theme: Option<Theme>,
    pub resize_increments: Option<Size>,
    pub content_protected: bool,
    pub active: bool,
    pub cursor: Cursor,
    pub activation_token: Option<ActivationToken>,
    /// macOS AppKit creation options.
    pub macos: MacOSWindowAttributes,
    /// Win32 creation options.
    pub windows: WindowsWindowAttributes,
    /// Wayland creation options.
    pub wayland: WaylandWindowAttributes,
    /// X11 creation options.
    pub x11: X11WindowAttributes,
    /// Web (`wasm32`) creation options.
    pub web: WebWindowAttributes,
}

impl Default for WindowAttributes {
    fn default() -> Self {
        Self {
            inner_size: None,
            min_inner_size: None,
            max_inner_size: None,
            position: None,
            resizable: true,
            enabled_buttons: WindowButtons::all(),
            title: String::from("Rune window"),
            maximized: false,
            fullscreen: None,
            visible: true,
            transparent: false,
            blur: false,
            decorations: true,
            window_level: WindowLevel::Normal,
            window_icon: None,
            preferred_theme: None,
            resize_increments: None,
            content_protected: false,
            active: true,
            cursor: Cursor::default(),
            activation_token: None,
            macos: MacOSWindowAttributes::default(),
            windows: WindowsWindowAttributes::default(),
            wayland: WaylandWindowAttributes::default(),
            x11: X11WindowAttributes::default(),
            web: WebWindowAttributes::default(),
        }
    }
}

impl WindowAttributes {
    /// Creates default window attributes.
    #[inline]
    pub fn new() -> Self { Self::default() }
    #[inline]
    pub fn with_inner_size<S: Into<Size>>(mut self, size: S) -> Self { self.inner_size = Some(size.into()); self }
    #[inline]
    pub fn with_min_inner_size<S: Into<Size>>(mut self, min_size: S) -> Self { self.min_inner_size = Some(min_size.into()); self }
    #[inline]
    pub fn with_max_inner_size<S: Into<Size>>(mut self, max_size: S) -> Self { self.max_inner_size = Some(max_size.into()); self }
    #[inline]
    pub fn with_position<P: Into<Position>>(mut self, position: P) -> Self { self.position = Some(position.into()); self }
    #[inline]
    pub fn with_resizable(mut self, resizable: bool) -> Self { self.resizable = resizable; self }
    #[inline]
    pub fn with_enabled_buttons(mut self, buttons: WindowButtons) -> Self { self.enabled_buttons = buttons; self }
    #[inline]
    pub fn with_title<T: Into<String>>(mut self, title: T) -> Self { self.title = title.into(); self }
    #[inline]
    pub fn with_fullscreen(mut self, fullscreen: Option<Fullscreen>) -> Self { self.fullscreen = fullscreen; self }
    #[inline]
    pub fn with_maximized(mut self, maximized: bool) -> Self { self.maximized = maximized; self }
    #[inline]
    pub fn with_visible(mut self, visible: bool) -> Self { self.visible = visible; self }
    #[inline]
    pub fn with_transparent(mut self, transparent: bool) -> Self { self.transparent = transparent; self }
    /// Returns whether transparent background compositing is requested.
    #[inline]
    pub const fn transparent(&self) -> bool { self.transparent }
    #[inline]
    pub fn with_blur(mut self, blur: bool) -> Self { self.blur = blur; self }
    #[inline]
    pub fn with_decorations(mut self, decorations: bool) -> Self { self.decorations = decorations; self }
    #[inline]
    pub fn with_window_level(mut self, level: WindowLevel) -> Self { self.window_level = level; self }
    #[inline]
    pub fn with_window_icon(mut self, window_icon: Option<Icon>) -> Self { self.window_icon = window_icon; self }
    #[inline]
    pub fn with_theme(mut self, theme: Option<Theme>) -> Self { self.preferred_theme = theme; self }
    #[inline]
    pub fn with_resize_increments<S: Into<Size>>(mut self, resize_increments: S) -> Self { self.resize_increments = Some(resize_increments.into()); self }
    #[inline]
    pub fn with_content_protected(mut self, protected: bool) -> Self { self.content_protected = protected; self }
    #[inline]
    pub fn with_active(mut self, active: bool) -> Self { self.active = active; self }
    #[inline]
    pub fn with_cursor(mut self, cursor: impl Into<Cursor>) -> Self { self.cursor = cursor.into(); self }
}

/// Owned handle to a live OS window backed directly by the target platform handle.
pub struct Window {
    pub(crate) inner: WindowInner,
}

impl Window {
    /// Returns default attributes for constructing a new window.
    #[inline]
    pub fn default_attributes() -> WindowAttributes { WindowAttributes::default() }
    /// Wraps the concrete target platform window handle.
    #[inline]
    pub(crate) fn from_inner(inner: WindowInner) -> Self { Self { inner } }
    #[inline]
    pub fn id(&self) -> WindowId { self.inner.id() }
    #[inline]
    pub fn scale_factor(&self) -> f64 { self.inner.scale_factor() }
    #[inline]
    pub fn request_redraw(&self) { self.inner.request_redraw(); }
    #[inline]
    pub fn pre_present_notify(&self) { self.inner.pre_present_notify(); }
    #[inline]
    pub fn cancel_present_notify(&self) { self.inner.cancel_present_notify(); }
    #[inline]
    pub fn reset_dead_keys(&self) { self.inner.reset_dead_keys(); }
    #[inline]
    pub fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> { self.inner.inner_position() }
    #[inline]
    pub fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> { self.inner.outer_position() }
    #[inline]
    pub fn set_outer_position<P: Into<Position>>(&self, position: P) { self.inner.set_outer_position(position.into()); }
    #[inline]
    pub fn inner_size(&self) -> PhysicalSize<u32> { self.inner.inner_size() }
    #[inline]
    pub fn request_inner_size<S: Into<Size>>(&self, size: S) -> Option<PhysicalSize<u32>> { self.inner.request_inner_size(size.into()) }
    #[inline]
    pub fn outer_size(&self) -> PhysicalSize<u32> { self.inner.outer_size() }
    #[inline]
    pub fn set_min_inner_size<S: Into<Size>>(&self, min_size: Option<S>) { self.inner.set_min_inner_size(min_size.map(Into::into)); }
    #[inline]
    pub fn set_max_inner_size<S: Into<Size>>(&self, max_size: Option<S>) { self.inner.set_max_inner_size(max_size.map(Into::into)); }
    #[inline]
    pub fn resize_increments(&self) -> Option<PhysicalSize<u32>> { self.inner.resize_increments() }
    #[inline]
    pub fn set_resize_increments<S: Into<Size>>(&self, increments: Option<S>) { self.inner.set_resize_increments(increments.map(Into::into)); }
    #[inline]
    pub fn set_title(&self, title: &str) { self.inner.set_title(title); }
    #[inline]
    pub fn title(&self) -> String { self.inner.title() }
    #[inline]
    pub fn set_transparent(&self, transparent: bool) { self.inner.set_transparent(transparent); }
    #[inline]
    pub fn set_blur(&self, blur: bool) { self.inner.set_blur(blur); }
    #[inline]
    pub fn set_visible(&self, visible: bool) { self.inner.set_visible(visible); }
    #[inline]
    pub fn is_visible(&self) -> Option<bool> { self.inner.is_visible() }
    #[inline]
    pub fn set_resizable(&self, resizable: bool) { self.inner.set_resizable(resizable); }
    #[inline]
    pub fn is_resizable(&self) -> bool { self.inner.is_resizable() }
    #[inline]
    pub fn set_enabled_buttons(&self, buttons: WindowButtons) { self.inner.set_enabled_buttons(buttons); }
    #[inline]
    pub fn enabled_buttons(&self) -> WindowButtons { self.inner.enabled_buttons() }
    #[inline]
    pub fn set_minimized(&self, minimized: bool) { self.inner.set_minimized(minimized); }
    #[inline]
    pub fn is_minimized(&self) -> Option<bool> { self.inner.is_minimized() }
    #[inline]
    pub fn set_maximized(&self, maximized: bool) { self.inner.set_maximized(maximized); }
    #[inline]
    pub fn is_maximized(&self) -> bool { self.inner.is_maximized() }
    #[inline]
    pub fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) { self.inner.set_fullscreen(fullscreen); }
    #[inline]
    pub fn fullscreen(&self) -> Option<Fullscreen> { self.inner.fullscreen() }
    #[inline]
    pub fn set_decorations(&self, decorations: bool) { self.inner.set_decorations(decorations); }
    #[inline]
    pub fn is_decorated(&self) -> bool { self.inner.is_decorated() }
    #[inline]
    pub fn set_window_level(&self, level: WindowLevel) { self.inner.set_window_level(level); }
    #[inline]
    pub fn set_window_icon(&self, window_icon: Option<Icon>) { self.inner.set_window_icon(window_icon); }
    #[inline]
    pub fn set_ime_cursor_area<P: Into<Position>, S: Into<Size>>(&self, position: P, size: S) { self.inner.set_ime_cursor_area(position.into(), size.into()); }
    #[inline]
    pub fn set_ime_allowed(&self, allowed: bool) { self.inner.set_ime_allowed(allowed); }
    #[inline]
    pub fn set_ime_purpose(&self, purpose: ImePurpose) { self.inner.set_ime_purpose(purpose); }
    #[inline]
    pub fn set_ime_private(&self, private: bool) { self.inner.set_ime_private(private); }
    #[inline]
    pub fn focus_window(&self) { self.inner.focus_window(); }
    #[inline]
    pub fn has_focus(&self) -> bool { self.inner.has_focus() }
    #[inline]
    pub fn request_user_attention(&self, request_type: Option<UserAttentionType>) { self.inner.request_user_attention(request_type); }
    #[inline]
    pub fn set_theme(&self, theme: Option<Theme>) { self.inner.set_theme(theme); }
    #[inline]
    pub fn theme(&self) -> Option<Theme> { self.inner.theme() }
    #[inline]
    pub fn set_content_protected(&self, protected: bool) { self.inner.set_content_protected(protected); }
    #[inline]
    pub fn set_cursor(&self, cursor: impl Into<Cursor>) { self.inner.set_cursor(cursor.into()); }
    #[inline]
    pub fn set_cursor_icon(&self, icon: CursorIcon) { self.inner.set_cursor(Cursor::Icon(icon)); }
    #[inline]
    pub fn set_cursor_position<P: Into<Position>>(&self, position: P) -> Result<(), ExternalError> { self.inner.set_cursor_position(position.into()) }
    #[inline]
    pub fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> { self.inner.set_cursor_grab(mode) }
    #[inline]
    pub fn set_cursor_visible(&self, visible: bool) { self.inner.set_cursor_visible(visible); }
    #[inline]
    pub fn drag_window(&self) -> Result<(), ExternalError> { self.inner.drag_window() }
    #[inline]
    pub fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), ExternalError> { self.inner.drag_resize_window(direction) }
    #[inline]
    pub fn show_window_menu(&self, position: impl Into<Position>) { self.inner.show_window_menu(position.into()); }
    #[inline]
    pub fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> { self.inner.set_cursor_hittest(hittest) }
    /// Sets the window's pointer input region as surface-local logical `[x, y, width, height]`
    /// rectangles. `None` restores input across the full window; `Some(&[])` passes all input
    /// through. Currently supported on Wayland.
    #[inline]
    pub fn set_input_region(&self, rects: Option<&[[i32; 4]]>) -> Result<(), ExternalError> { self.inner.set_input_region(rects) }
    #[inline]
    pub fn current_monitor(&self) -> Option<MonitorHandle> { self.inner.current_monitor() }
    #[inline]
    pub fn available_monitors(&self) -> impl Iterator<Item = MonitorHandle> { self.inner.available_monitors().into_iter() }
    #[inline]
    pub fn primary_monitor(&self) -> Option<MonitorHandle> { self.inner.primary_monitor() }
}

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> { self.inner.window_handle() }
}

impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { self.inner.display_handle() }
}

impl fmt::Debug for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Window").field("id", &self.id()).finish_non_exhaustive()
    }
}