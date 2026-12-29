//! Display geometry, resize edges/anchors, placement, and process run options.

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct PlaceRequest {
    pub display: crate::DisplayTarget,
    pub placement: crate::OverlayPlacement,
    #[cfg(not(target_arch = "wasm32"))]
    pub pointer: Option<(i32, i32)>,
    /// The caller's target, before sampling the pointer; headless runs resolve this.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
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
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            { request.pointer = crate::platform::x11::overlay::pointer_position(); }
        }
        request
    }

    pub fn at(size: (f32, f32)) -> crate::overlay::Placement {
        crate::overlay::Placement { size, edge: crate::ScreenEdge::Top, margin: 0.0, align: crate::Align::Center, inset: 0.0 }
    }
}

pub use rune_el::window::resize::{ResizeAnchor, ResizeEdge};

#[cfg(all(not(any(target_os = "ios", target_os = "android")), any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "macos")))))]
#[doc(hidden)] pub const fn resize_direction(edge: ResizeEdge) -> winit::window::ResizeDirection {
    match edge {
        ResizeEdge::North => winit::window::ResizeDirection::North,
        ResizeEdge::South => winit::window::ResizeDirection::South,
        ResizeEdge::East => winit::window::ResizeDirection::East,
        ResizeEdge::West => winit::window::ResizeDirection::West,
        ResizeEdge::NorthEast => winit::window::ResizeDirection::NorthEast,
        ResizeEdge::NorthWest => winit::window::ResizeDirection::NorthWest,
        ResizeEdge::SouthEast => winit::window::ResizeDirection::SouthEast,
        ResizeEdge::SouthWest => winit::window::ResizeDirection::SouthWest,
    }
}

/// Process-level settings applied once, before constructing the native event loop.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunOptions {
    /// macOS: no Dock icon/default menu and no activation at launch. Ignored elsewhere.
    pub accessory: bool,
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
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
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

    /// Safe-area insets in logical points, in `[top, right, bottom, left]` order (matching
    /// [`Cx::safe_area`](crate::Cx::safe_area)).
    ///
    /// On macOS 12+, queries `NSScreen.safeAreaInsets` on the main thread (for example,
    /// `safe_area()[0]` gives the hardware camera-housing inset on notched MacBooks). Returns
    /// `[0.0; 4]` when there is no inset, off the main thread, on macOS < 12, on other platforms,
    /// or for headless virtual displays.
    pub fn safe_area(&self) -> [f32; 4] {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id() {
            return crate::platform::macos::display_safe_area(id);
        }
        [0.0; 4]
    }

    /// Unobstructed rectangle to the left of the camera housing (`NSScreen.auxiliaryTopLeftArea`,
    /// macOS 12+) as `[x, y, width, height]` in global top-down logical points, matching
    /// [`native_bounds`](Self::native_bounds) (usable directly as
    /// [`OverlayPlacement::Rect`](crate::OverlayPlacement::Rect) on `DisplayTarget::Primary`, or
    /// subtract `native_bounds()`'s origin for display-local points).
    ///
    /// Returns `None` when the display has no camera housing (empty rect), on macOS < 12, off the
    /// main thread, on other platforms, or for headless virtual displays.
    pub fn auxiliary_top_left_area(&self) -> Option<[f64; 4]> {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id() {
            return crate::platform::macos::display_auxiliary_top_left_area(id);
        }
        None
    }

    /// Unobstructed rectangle to the right of the camera housing
    /// (`NSScreen.auxiliaryTopRightArea`, macOS 12+) as `[x, y, width, height]` in global top-down
    /// logical points, matching [`native_bounds`](Self::native_bounds).
    ///
    /// Returns `None` when the display has no camera housing (empty rect), on macOS < 12, off the
    /// main thread, on other platforms, or for headless virtual displays.
    pub fn auxiliary_top_right_area(&self) -> Option<[f64; 4]> {
        #[cfg(target_os = "macos")]
        if let Some(crate::NativeDisplayId::MacOS(id)) = self.native_id() {
            return crate::platform::macos::display_auxiliary_top_right_area(id);
        }
        None
    }
}

#[doc(hidden)] pub fn native_bounds_for(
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
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn macos_visible_frame_to_work_area(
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

/// Sanitizes AppKit `NSEdgeInsets` `(top, left, bottom, right)` in logical points into
/// `[top, right, bottom, left]` order matching [`Cx::safe_area`](crate::Cx::safe_area).
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn macos_safe_area_insets(top: f64, left: f64, bottom: f64, right: f64) -> [f32; 4] {
    let clean = |v: f64| if v.is_finite() { v.max(0.0) as f32 } else { 0.0 };
    [clean(top), clean(right), clean(bottom), clean(left)]
}

/// Converts an AppKit bottom-up `NSScreen` rectangle `[x, y, w, h]` (in global points relative to
/// the primary screen's bottom-left with height `primary_height`) into top-down global logical
/// points `[x, y, w, h]` matching [`Display::native_bounds`]. Returns `None` for empty or
/// non-finite rectangles (such as `NSZeroRect` on displays without a camera housing).
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn macos_appkit_rect_to_top_down_points(
    primary_height: f64,
    rect: [f64; 4],
) -> Option<[f64; 4]> {
    let [x, y, w, h] = rect;
    if !primary_height.is_finite()
        || !x.is_finite()
        || !y.is_finite()
        || !(w > 0.0 && w.is_finite())
        || !(h > 0.0 && h.is_finite())
    {
        return None;
    }
    Some([x, primary_height - y - h, w, h])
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

/// How a restored window frame (from [`App::window_placement`](crate::App::window_placement),
/// [`WindowSpec::window_placement`](crate::WindowSpec::window_placement),
/// [`SharedWindowSpec::window_placement`](crate::SharedWindowSpec::window_placement), or a
/// recreated hidden window) is handled when it lies outside the connected displays.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OffscreenPlacement {
    /// Keep the saved position when a connected display shows a grabbable portion of the frame's
    /// top strip (or full-display overlap for full-screen windows); otherwise drop the position
    /// so the OS opens the window at its default spot while keeping the saved size.
    #[default]
    Drop,
    /// Pick the connected display with the largest overlap with the saved frame, or the nearest
    /// display by edge-to-edge distance when disjoint, shrink the frame proportionally to fit its
    /// usable work area (or full bounds when full-screen) if oversized, and shift the origin
    /// inside it before the window is created.
    ///
    /// A frame already completely inside the chosen display's target area is left untouched.
    /// When shrinking an oversized frame, the window's configured `aspect_ratio` is preserved if
    /// set (otherwise the saved frame's aspect ratio), and `min_size` is respected whenever the
    /// target area can hold it. If no valid display is connected or the saved coordinates are
    /// non-finite, the position is dropped.
    ClampToNearest,
}

/// How a window opens or reopens (`App::maximized`, `App::full_screen`, and state captured before hiding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum OpenAs {
    #[default]
    Normal,
    Maximized,
    /// Full screen; leaving it returns to the frame, `maximized` or not.
    FullScreen { maximized: bool },
}

impl OpenAs {
    #[doc(hidden)] pub fn maximized(self, on: bool) -> OpenAs {
        match (self, on) {
            (OpenAs::FullScreen { .. }, maximized) => OpenAs::FullScreen { maximized },
            (_, true) => OpenAs::Maximized,
            (_, false) => OpenAs::Normal,
        }
    }

    #[doc(hidden)] pub fn full_screen(self, on: bool) -> OpenAs {
        match (self, on) {
            (OpenAs::FullScreen { maximized: true }, false) => OpenAs::Maximized,
            (OpenAs::FullScreen { maximized: false }, false) => OpenAs::Normal,
            (OpenAs::Normal, true) => OpenAs::FullScreen { maximized: false },
            (OpenAs::Maximized, true) => OpenAs::FullScreen { maximized: true },
            (state, _) => state,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn maximizes(self) -> bool {
        matches!(self, OpenAs::Maximized | OpenAs::FullScreen { maximized: true })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn full_screens(self) -> bool {
        matches!(self, OpenAs::FullScreen { .. })
    }
}

impl<S: 'static> super::WindowSpec<S> {
    /// Open this window full screen on `display`, like
    /// [`App::full_screen_on`](crate::App::full_screen_on).
    pub fn full_screen_on(mut self, display: crate::DisplayTarget) -> Self {
        self.app = self.app.full_screen_on(display);
        self
    }

    /// Sets how a restored window frame is handled when it lies outside the connected displays,
    /// like [`App::offscreen_placement`](crate::App::offscreen_placement).
    pub fn offscreen_placement(mut self, policy: OffscreenPlacement) -> Self {
        self.app = self.app.offscreen_placement(policy);
        self
    }
}
