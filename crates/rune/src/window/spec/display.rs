//! Display geometry, resize edges/anchors, placement, and process run options.

#[derive(Clone, Debug)]
pub(crate) struct PlaceRequest {
    pub display: crate::DisplayTarget,
    pub placement: crate::OverlayPlacement,
    #[cfg(not(target_arch = "wasm32"))]
    pub pointer: Option<(i32, i32)>,
    /// The caller's target, before sampling the pointer; headless runs resolve this.
    pub requested: crate::DisplayTarget,
}

impl PlaceRequest {
    pub fn new(display: crate::DisplayTarget, placement: crate::OverlayPlacement) -> Self {
        #[allow(unused_mut)] // Only desktop hosts can sample a pointer's display.
        let mut request = Self {
            requested: display.clone(),
            display,
            placement,
            #[cfg(not(target_arch = "wasm32"))]
            pointer: None,
        };
        if request.display == crate::DisplayTarget::UnderPointer {
            #[cfg(target_os = "macos")]
            { request.display = crate::platform::macos::pointer_display().map_or(crate::DisplayTarget::Primary,
                |id| crate::DisplayTarget::Native(crate::NativeDisplayId::MacOS(id))); }
            #[cfg(target_os = "windows")]
            { request.pointer = crate::platform::win32::pointer_position(); }
            #[cfg(x11)]
            { request.pointer = crate::platform::x11::overlay::pointer_position(); }
        }
        request
    }

    pub fn at(size: (f32, f32)) -> crate::overlay::Placement {
        crate::overlay::Placement { size, edge: crate::ScreenEdge::Top, margin: 0.0, align: crate::Align::Center, inset: 0.0 }
    }
}

/// Which edge or corner of a window an interactive pointer resize drags
/// ([`El::window_resize`](crate::El::window_resize),
/// [`Tx::drag_resize_window`](crate::Tx::drag_resize_window)).
///
/// Maps directly to `winit::window::ResizeDirection` (Win32 sizing borders, X11
/// `_NET_WM_MOVERESIZE`, Wayland `xdg_toplevel.resize`).
///
/// ```
/// use rune::{ResizeEdge, el};
///
/// # let _ =
/// el().pin(None, None, Some(0.0), Some(0.0))
///     .size(12.0, 12.0)
///     .window_resize(ResizeEdge::SouthEast)
/// # ;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResizeEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeEdge {
    /// The default hover cursor for a bare [`El::window_resize`](crate::El::window_resize) region.
    pub(crate) const fn cursor(self) -> crate::el::Cursor {
        match self {
            ResizeEdge::North | ResizeEdge::South => crate::el::Cursor::ResizeNs,
            ResizeEdge::East | ResizeEdge::West => crate::el::Cursor::ResizeEw,
            ResizeEdge::NorthWest | ResizeEdge::SouthEast => crate::el::Cursor::ResizeNwse,
            ResizeEdge::NorthEast | ResizeEdge::SouthWest => crate::el::Cursor::ResizeNesw,
        }
    }
}

impl From<ResizeEdge> for winit::window::ResizeDirection {
    fn from(edge: ResizeEdge) -> Self {
        match edge {
            ResizeEdge::North => Self::North,
            ResizeEdge::South => Self::South,
            ResizeEdge::East => Self::East,
            ResizeEdge::West => Self::West,
            ResizeEdge::NorthEast => Self::NorthEast,
            ResizeEdge::NorthWest => Self::NorthWest,
            ResizeEdge::SouthEast => Self::SouthEast,
            ResizeEdge::SouthWest => Self::SouthWest,
        }
    }
}

/// Which edge or corner of a window stays fixed when Rune resizes it
/// ([`App::fit_content_height`](crate::App::fit_content_height),
/// [`Tx::resize_window`](crate::Tx::resize_window),
/// [`Tx::resize_window_instant`](crate::Tx::resize_window_instant),
/// [`WindowHandle::resize`](crate::WindowHandle::resize),
/// [`WindowHandle::resize_instant`](crate::WindowHandle::resize_instant)).
///
/// Defaults to [`ResizeAnchor::TopLeft`], keeping the top-left corner fixed as the window grows
/// rightward and downward. Use [`ResizeAnchor::Bottom`] (or [`ResizeAnchor::BottomLeft`] /
/// [`ResizeAnchor::BottomRight`]) for a bottom-anchored panel whose height grows upward.
///
/// Honoured on macOS (including spring-animated resizes), Windows (in one atomic `SetWindowPos`),
/// X11, and headless virtual desktops. Ignored on Wayland (where compositors own window positions)
/// and web.
///
/// ```no_run
/// use rune::{AppSpec, ResizeAnchor, WindowSpec, el};
///
/// let spec = WindowSpec::new("launcher", AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
///     .fit_content_height()
///     .resize_anchor(ResizeAnchor::Bottom);
/// let _ = spec;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResizeAnchor {
    /// Keep the top and left edges fixed (default).
    #[default]
    TopLeft,
    /// Keep the top edge fixed and preserve the horizontal centre when width changes.
    Top,
    /// Keep the top and right edges fixed.
    TopRight,
    /// Keep the left edge fixed and preserve the vertical centre when height changes.
    Left,
    /// Keep the centre fixed, growing and shrinking symmetrically.
    Center,
    /// Keep the right edge fixed and preserve the vertical centre when height changes.
    Right,
    /// Keep the bottom and left edges fixed.
    BottomLeft,
    /// Keep the bottom edge fixed and preserve the horizontal centre when width changes.
    Bottom,
    /// Keep the bottom and right edges fixed.
    BottomRight,
}

impl ResizeAnchor {
    /// Whether the right edge stays pinned when width changes.
    pub(crate) const fn pins_right(self) -> bool {
        matches!(self, Self::TopRight | Self::Right | Self::BottomRight)
    }

    /// Whether the horizontal centre stays pinned when width changes.
    pub(crate) const fn centers_x(self) -> bool {
        matches!(self, Self::Top | Self::Center | Self::Bottom)
    }

    /// Whether the bottom edge stays pinned when height changes.
    pub(crate) const fn pins_bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::Bottom | Self::BottomRight)
    }

    /// Whether the vertical centre stays pinned when height changes.
    pub(crate) const fn centers_y(self) -> bool {
        matches!(self, Self::Left | Self::Center | Self::Right)
    }

    /// Vertical anchor fraction for aligning a `fit_content_height` root inside its viewport:
    /// `0.0` at the top, `0.5` centred, `1.0` at the bottom.
    pub(crate) const fn vertical_fraction(self) -> f32 {
        if self.pins_bottom() {
            1.0
        } else if self.centers_y() {
            0.5
        } else {
            0.0
        }
    }
}

/// Process-level settings applied once, before constructing the native event loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// macOS: no Dock icon/default menu and no activation at launch. Ignored elsewhere.
    pub accessory: bool,
    /// Process-level CPU-first launch mode applied before constructing the event loop.
    ///
    /// On macOS, [`CpuFirst::Only`](crate::CpuFirst::Only) skips background Metal `prewarm_gpu()`
    /// when every window in `run_windows*` opens on the CPU renderer. `RUNE_CPU_FIRST` overrides
    /// this setting at runtime.
    pub cpu_first: crate::CpuFirst,
}

impl RunOptions {
    /// Default process-level run options (`accessory: false`, `cpu_first: CpuFirst::Auto`).
    pub const fn new() -> Self {
        Self {
            accessory: false,
            cpu_first: crate::CpuFirst::Auto,
        }
    }

    /// Sets [`Self::accessory`]: on macOS, launch with no Dock icon, no default menu, and no
    /// activation. Ignored elsewhere.
    pub const fn accessory(mut self, accessory: bool) -> Self {
        self.accessory = accessory;
        self
    }

    /// Sets [`Self::cpu_first`]: process-level CPU-first launch mode applied before the event loop
    /// starts (`RUNE_CPU_FIRST` overrides it at runtime).
    pub const fn cpu_first(mut self, mode: crate::CpuFirst) -> Self {
        self.cpu_first = mode;
        self
    }
}

/// A display in desktop physical-pixel coordinates (origins may be negative).
/// Headless runs provide one deterministic virtual display.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// Display identity for overlay targeting (live OS monitor handle, or a synthetic
    /// [`DisplayId::from_raw`](crate::DisplayId::from_raw) identity in headless runs and tests).
    pub id: Option<crate::DisplayId>,
    pub name: Option<String>,
    pub position: (i32, i32),
    pub size: (u32, u32),
    pub scale: f64,
    pub primary: bool,
}

impl Display {
    pub fn native_id(&self) -> Option<crate::NativeDisplayId> { self.id.as_ref().and_then(|id| id.native_id()) }

    /// (x, y, width, height) in the native global, top-left coordinate space. macOS uses
    /// CGDisplayBounds points; Windows/X11 use desktop pixels; Wayland uses compositor
    /// logical coordinates. Keep the origin in this space; scale only local offsets.
    pub fn native_bounds(&self) -> [f64; 4] {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id() { return crate::platform::macos::display_bounds(id); }
        native_bounds_for(self.native_id(), self.position, self.size, self.scale)
    }

    /// Usable work area as `(origin, size)` in the same physical desktop-pixel coordinates as
    /// [`position`](Self::position) and [`size`](Self::size).
    ///
    /// - On macOS, queries `NSScreen.visibleFrame` (excluding the menu bar and Dock) for this
    ///   display on the main thread and converts it to top-down physical pixels.
    /// - On Windows, queries `GetMonitorInfoW`'s `rcWork` (excluding the taskbar and docked
    ///   app bars) for this display's `HMONITOR`, matching the region used by edge-placed
    ///   overlays.
    /// - On X11, intersects root `_NET_WORKAREA` with this monitor's bounds.
    /// - If the display is no longer available, off the main thread on macOS, or on Wayland,
    ///   web, and headless virtual displays, returns `(self.position, self.size)`.
    ///
    /// ```no_run
    /// rune::run_windows(|displays| {
    ///     for display in displays {
    ///         let ((x, y), (w, h)) = display.work_area();
    ///         let _ = (x, y, w, h);
    ///     }
    ///     Vec::<rune::AnyWindowSpec>::new()
    /// });
    /// ```
    pub fn work_area(&self) -> ((i32, i32), (u32, u32)) {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id()
            && let Some(work) = crate::platform::macos::display_work_area(id)
        {
            return work;
        }
        #[cfg(target_os = "windows")]
        if let Some(work) = self
            .id
            .as_ref()
            .and_then(crate::DisplayId::monitor)
            .and_then(crate::platform::win32::work_area)
        {
            return work;
        }
        #[cfg(x11)]
        if matches!(
            self.native_id(),
            Some(crate::NativeDisplayId::X11Crtc(_) | crate::NativeDisplayId::X11Output(_))
        ) && let Some(work) = crate::platform::x11::wm_state::work_area(self.position, self.size)
        {
            return work;
        }
        (self.position, self.size)
    }

    /// Whether this display can represent wide-gamut colours (Display P3).
    ///
    /// On macOS, queries `NSScreen.canRepresentDisplayGamut(.p3)` for this display; returns
    /// `false` on other platforms, off the main thread, or for headless virtual displays.
    pub fn wide_color(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id() {
            return crate::platform::macos::display_wide_color(id);
        }
        false
    }
}

pub(crate) fn native_bounds_for(
    native_id: Option<crate::NativeDisplayId>,
    position: (i32, i32),
    size: (u32, u32),
    scale: f64,
) -> [f64; 4] {
    let divisor = if matches!(native_id, Some(crate::NativeDisplayId::Wayland(_))) { scale } else { 1.0 };
    [f64::from(position.0), f64::from(position.1), f64::from(size.0) / divisor, f64::from(size.1) / divisor]
}

/// Converts an AppKit bottom-up `NSScreen.visibleFrame` rectangle `[x, y, w, h]` (in global
/// points, relative to the primary screen's bottom-left with height `primary_height`) into
/// top-down physical desktop pixels `((x, y), (w, h))` matching `Display::position` and
/// `Display::size`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_visible_frame_to_work_area(
    primary_height: f64,
    visible_frame: [f64; 4],
    scale: f64,
) -> ((i32, i32), (u32, u32)) {
    let scale = if scale > 0.0 && scale.is_finite() { scale } else { 1.0 };
    let [vx, vy, raw_w, raw_h] = visible_frame;
    let (vw, vh) = (raw_w.max(0.0), raw_h.max(0.0));
    let top_y = primary_height - vy - vh;
    let x = (vx * scale).round() as i32;
    let y = (top_y * scale).round() as i32;
    let w = (vw * scale).round() as u32;
    let h = (vh * scale).round() as u32;
    ((x, y), (w, h))
}

/// A window's place on the desktop, in physical pixels: what to save to reopen it there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowPlacement {
    /// The frame's top-left, the space `WindowOptions::position` takes.
    pub position: (i32, i32),
    /// The content's top-left.
    pub content_position: (i32, i32),
    /// The content's size, the space `WindowOptions::physical_size` takes.
    pub content_size: (u32, u32),
    /// Physical pixels per point on the window's display.
    pub scale: f64,
    pub maximized: bool,
    pub minimized: bool,
    pub full_screen: bool,
    /// While the window is maximized or minimized, the frame restoring it returns to, as
    /// `position` and `content_size` give a frame: the system's own record on Windows
    /// (`GetWindowPlacement`), which follows the window to another display (Win+Shift+Arrow).
    /// None otherwise, and where the system keeps no such record (macOS, Linux).
    pub restore: Option<((i32, i32), (u32, u32))>,
    /// The display the window is on (the one with the most of it): its position and size, as
    /// `Display::position` and `Display::size` give them.
    pub display: Option<((i32, i32), (u32, u32))>,
    /// The usable work area of the display the window is on (excluding menu bar, Dock,
    /// taskbar, and docked panels), in the same physical desktop-pixel coordinates as
    /// `display` and [`Display::work_area`]. Falls back to `display` where the OS does not
    /// expose a work area.
    pub work_area: Option<((i32, i32), (u32, u32))>,
}

/// How a window opens or reopens (`App::maximized`, `App::full_screen`, and state captured before hiding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenAs {
    #[default]
    Normal,
    Maximized,
    /// Full screen; leaving it returns to the frame, `maximized` or not.
    FullScreen { maximized: bool },
}

impl OpenAs {
    pub(crate) fn maximized(self, on: bool) -> OpenAs {
        match (self, on) {
            (OpenAs::FullScreen { .. }, maximized) => OpenAs::FullScreen { maximized },
            (_, true) => OpenAs::Maximized,
            (_, false) => OpenAs::Normal,
        }
    }

    pub(crate) fn full_screen(self, on: bool) -> OpenAs {
        match (self, on) {
            (OpenAs::FullScreen { maximized: true }, false) => OpenAs::Maximized,
            (OpenAs::FullScreen { maximized: false }, false) => OpenAs::Normal,
            (OpenAs::Normal, true) => OpenAs::FullScreen { maximized: false },
            (OpenAs::Maximized, true) => OpenAs::FullScreen { maximized: true },
            (state, _) => state,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn maximizes(self) -> bool {
        matches!(self, OpenAs::Maximized | OpenAs::FullScreen { maximized: true })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn full_screens(self) -> bool {
        matches!(self, OpenAs::FullScreen { .. })
    }
}
