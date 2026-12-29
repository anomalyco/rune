//! Window placement observation (`App::on_placement`), restoration (`App::window_placement`),
//! initial centring (`App::centered`), logical desktop positioning (`App::logical_position`,
//! `WindowHandle::set_logical_position`), and macOS mixed-scale physical-position resolution.
//!
//! Unlike `App::on_window_geometry` (which samples every idle turn for Wayland output entry and
//! renderer surface geometry), `App::on_placement` uses a dirty flag set by move, resize, scale,
//! occlusion, and window-state transitions, coalesced once at idle and deduplicated against the
//! last reported `WindowPlacement`. Apps that do not register `on_placement` perform zero native
//! window queries, and apps that register it perform zero queries on idle or animating turns when
//! the window did not move or change state.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, Position, Size};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event_loop::ActiveEventLoop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::window::Window;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::window::WindowAttributes;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::host::Host;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::state::reopen::RestoredSize;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::surface::Win;
use crate::el::Tx;
use crate::windows::{OffscreenPlacement, OpenAs, WindowOptions, WindowPlacement};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod visibility;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use visibility::{clamp_reopen_frame, event_loop_display_areas, filter_reopen_position, size_for_plan};

/// `App::on_placement`'s hook.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub type OnPlacement<S> = fn(&mut S, WindowPlacement, &mut Tx) -> bool;

/// Per-app placement hook and initial placement / logical-position / centring settings owned by `App<S>`.
#[doc(hidden)] pub struct AppPlacement<S> {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_placement: Option<OnPlacement<S>>,
    #[cfg(target_arch = "wasm32")]
    _marker: std::marker::PhantomData<fn(&mut S)>,
    #[doc(hidden)] pub logical_position: Option<(f64, f64)>,
    #[doc(hidden)] pub initial_placement: Option<WindowPlacement>,
    #[doc(hidden)] pub offscreen_placement: OffscreenPlacement,
    #[doc(hidden)] pub full_screen_display: Option<crate::DisplayTarget>,
    #[doc(hidden)] pub centered: bool,
}

impl<S> Default for AppPlacement<S> {
    fn default() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            on_placement: None,
            #[cfg(target_arch = "wasm32")]
            _marker: std::marker::PhantomData,
            logical_position: None,
            initial_placement: None,
            offscreen_placement: OffscreenPlacement::Drop,
            full_screen_display: None,
            centered: false,
        }
    }
}

impl<S> AppPlacement<S> {
    /// Clears any prior `logical_position` or `centered` request when a later `WindowOptions`
    /// sets an explicit physical `position`.
    #[doc(hidden)] pub fn override_from_options(&mut self, options: &WindowOptions) {
        override_from_options_core(
            &mut self.logical_position, &mut self.centered,
            options,
        );
    }
}

#[doc(hidden)] pub fn placement_has_size(placement: &WindowPlacement) -> bool {
    let (w, h) = placement.restore.map(|(_, s)| s).unwrap_or(placement.content_size);
    w > 0 && h > 0
}

/// `scale` when it is positive and finite.
fn valid_scale(scale: f64) -> Option<f64> {
    (scale > 0.0 && scale.is_finite()).then_some(scale)
}

/// Physical `(x, y)` in logical points at `scale`.
fn logical_point((x, y): (i32, i32), scale: f64) -> (f64, f64) {
    (f64::from(x) / scale, f64::from(y) / scale)
}

/// Physical `(w, h)` in logical points at `scale`.
#[doc(hidden)] pub fn logical_size((w, h): (u32, u32), scale: f64) -> (f32, f32) {
    ((f64::from(w) / scale) as f32, (f64::from(h) / scale) as f32)
}

impl WindowPlacement {
    /// Frame top-left in logical desktop points (`position / scale`).
    ///
    /// On macOS, this is the exact top-down global AppKit/CoreGraphics point coordinate regardless
    /// of which display is main or primary, suitable for
    /// [`App::logical_position`](crate::App::logical_position) and
    /// [`WindowHandle::set_logical_position`](crate::WindowHandle::set_logical_position). Falls
    /// back to unscaled `position` if `scale` is non-positive or non-finite.
    pub fn logical_position(&self) -> (f64, f64) {
        logical_point(self.position, valid_scale(self.scale).unwrap_or(1.0))
    }

    /// Content size in logical points (`content_size / scale`). Falls back to unscaled
    /// `content_size` if `scale` is non-positive or non-finite.
    pub fn logical_content_size(&self) -> (f32, f32) {
        logical_size(self.content_size, valid_scale(self.scale).unwrap_or(1.0))
    }

    /// Usable work area of the window's display in logical desktop points (`work_area / scale`).
    /// Falls back to unscaled `work_area` if `scale` is non-positive or non-finite, and returns
    /// `None` when `work_area` is absent.
    pub fn logical_work_area(&self) -> Option<((f64, f64), (f32, f32))> {
        let (origin, size) = self.work_area?;
        let scale = valid_scale(self.scale).unwrap_or(1.0);
        Some((logical_point(origin, scale), logical_size(size, scale)))
    }
}

impl<S: 'static> crate::App<S> {
    /// Hear the native window's placement whenever it moves, resizes, changes scale, or enters or
    /// leaves maximized, minimized, or full-screen state.
    ///
    /// Events are coalesced once per event-loop idle turn and deduplicated against the last
    /// placement delivered. The initial settled placement is delivered once at the first idle turn
    /// after the window shows (never blocking frame 1). Return whether state the view reads
    /// changed (normally `false` when saving placement, so dragging a window causes zero redraws
    /// while still scheduling any `Tx::wake_after` debounce timer).
    ///
    /// Native windows only: Wayland (which hides window positions), headless tooling, and the web
    /// never call it. On macOS, moving a window to another Space via Mission Control without
    /// changing its frame or flags does not re-fire `on_placement`; sample
    /// [`WindowHandle::restorable_state`](crate::WindowHandle::restorable_state) in
    /// [`Self::on_close`] / [`Self::on_quit`] (or [`Self::on_close_request`]) and pass it to
    /// [`MacWindowOptions::restorable_state`](crate::MacWindowOptions::restorable_state) to
    /// preserve the Space.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Notes", (640.0, 480.0), || None, |_, _| el()))
    ///     .on_placement(|saved, placement, _| {
    ///         *saved = Some(placement);
    ///         false
    ///     })
    ///     .run();
    /// ```
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_placement(mut self, f: fn(&mut S, WindowPlacement, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        { self.placement.on_placement = Some(f); }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }

    /// Sets the window's initial outer position in logical desktop points (top-left origin;
    /// negative coordinates are valid).
    ///
    /// On macOS, AppKit places windows in global logical points, so this positions the window
    /// unambiguously on any display of a mixed-scale desktop regardless of which screen is main.
    /// On Windows and X11, winit converts logical points with the primary scale; prefer
    /// [`Self::window_placement`] or [`WindowOptions::position`](crate::WindowOptions::position)
    /// for mixed-DPI Windows desktops. Ignored on Wayland and web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Notes", (640.0, 480.0), || (), |_, _| el()))
    ///     .logical_position((-500.0, -1300.0))
    ///     .run();
    /// ```
    pub fn logical_position(mut self, position: (f64, f64)) -> Self {
        apply_logical_position_core(
            &mut self.window_options, &mut self.placement.logical_position, &mut self.placement.centered, position,
        );
        self
    }

    /// Opens the window centred on its screen without an initial jump, using Rune's centring rule
    /// (horizontally centred in the display's usable work area, a quarter of the spare height
    /// above, matching AppKit's `NSWindow.center`, [`Tx::center_window`](crate::Tx::center_window),
    /// and [`WindowHandle::center`](crate::WindowHandle::center)).
    ///
    /// - On Windows, positions the hidden window with its final outer frame (chrome/titlebar) and
    ///   DPI before its first show on both the GPU and CPU-first paths.
    /// - On macOS, centres the window (or non-activating panel) using its outer frame before
    ///   ordering it in.
    /// - On X11, sets the initial `WM_NORMAL_HINTS` position before mapping from the target
    ///   monitor's `_NET_WORKAREA` and requested content size (`inner_size`) — exact for
    ///   borderless or client-decorated windows, and approximate (by the window manager's
    ///   pre-map decoration size) for server-decorated windows so there is no post-map jump.
    /// - When combined with [`Self::fit_content_height`], the first content-fit commit also
    ///   centres the fitted height so the window does not stay anchored at the pre-fit top edge;
    ///   subsequent content-height changes follow [`Self::resize_anchor`].
    /// - On Wayland (where compositors own window positions), web, iOS, and Android, this is a
    ///   no-op.
    ///
    /// Clears any prior [`WindowOptions::position`](crate::WindowOptions::position),
    /// [`Self::logical_position`], or [`Self::window_placement`] position; a later explicit
    /// position, [`Self::window_placement`], or user-moved position retained across recreation
    /// supersedes it.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Settings", (540.0, 420.0), || (), |_, _| el()))
    ///     .centered()
    ///     .run();
    /// ```
    pub fn centered(mut self) -> Self {
        apply_centered_core(
            &mut self.window_options, &mut self.placement.logical_position, &mut self.placement.centered,
        );
        self
    }

    /// Reopens the window at a previously saved [`WindowPlacement`] (from
    /// [`Self::on_placement`] or [`WindowHandle::placement`](crate::WindowHandle::placement)).
    ///
    /// Uses each platform's unambiguous desktop coordinate space: logical points
    /// (`position / scale`, `content_size / scale`) on macOS so mixed-scale displays never halve
    /// or double coordinates; physical desktop pixels (preferring `restore` when saved while
    /// maximized or minimized) on Windows and X11; and logical size on Wayland (where position is
    /// compositor-owned). When no connected display shows a grabbable portion of the saved frame's
    /// top strip (for example after unplugging a monitor), the saved position is dropped so the
    /// window opens where a new window would while keeping the saved size (override with
    /// [`Self::offscreen_placement`]). Restores `maximized`
    /// and `full_screen` state; `minimized` is ignored so the window opens visible.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WindowPlacement, el};
    ///
    /// let saved = WindowPlacement {
    ///     position: (-500, -1300),
    ///     content_size: (1200, 800),
    ///     scale: 1.0,
    ///     ..Default::default()
    /// };
    /// App::new(AppSpec::new("Notes", (640.0, 480.0), || (), |_, _| el()))
    ///     .window_placement(saved)
    ///     .run();
    /// ```
    pub fn window_placement(mut self, placement: WindowPlacement) -> Self {
        apply_window_placement_core(
            &mut self.window_options,
            &mut self.placement.logical_position,
            &mut self.placement.initial_placement,
            &mut self.placement.centered,
            &mut self.open_as,
            placement,
        );
        self
    }
}

impl<S: 'static> crate::WindowSpec<S> {
    /// Hears this window's placement when it moves, resizes, scales, or changes maximize/minimize/
    /// full-screen state, like [`App::on_placement`](crate::App::on_placement).
    pub fn on_placement(mut self, f: fn(&mut S, WindowPlacement, &mut Tx) -> bool) -> Self {
        self.app = self.app.on_placement(f);
        self
    }

    /// Sets this window's initial outer position in logical desktop points, like
    /// [`App::logical_position`](crate::App::logical_position).
    pub fn logical_position(mut self, position: (f64, f64)) -> Self {
        self.options.position = None;
        self.app = self.app.logical_position(position);
        self
    }

    /// Opens this window centred on its screen without an initial jump, like
    /// [`App::centered`](crate::App::centered).
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("settings", AppSpec::new("Settings", (540.0, 420.0), || (), |_, _| el()))
    ///     .centered();
    /// let _ = spec;
    /// ```
    pub fn centered(mut self) -> Self {
        self.options.position = None;
        self.app = self.app.centered();
        self
    }

    /// Reopens this window at a previously saved [`WindowPlacement`], like
    /// [`App::window_placement`](crate::App::window_placement).
    pub fn window_placement(mut self, placement: WindowPlacement) -> Self {
        apply_spec_window_placement_core(&mut self.options, &placement);
        self.app = self.app.window_placement(placement);
        self
    }
}

impl<S: 'static> crate::AppHandle<S> {
    /// Sets the outer position in logical desktop points (negative coordinates are valid).
    ///
    /// On macOS this moves the window directly in AppKit global points, unaffected by the
    /// window's current display scale. Retained across recreation. Ignored on Wayland and web.
    #[inline]
    pub fn set_logical_position(&self, position: (f64, f64)) {
        self.shared.core.set_logical_position(position);
    }
}

#[inline(never)]
fn override_from_options_core(
    logical_position: &mut Option<(f64, f64)>,
    centered: &mut bool,
    options: &WindowOptions,
) {
    if options.position.is_some() {
        *logical_position = None;
        *centered = false;
    }
}

#[inline(never)]
fn apply_logical_position_core(
    window_options: &mut WindowOptions,
    logical_position: &mut Option<(f64, f64)>,
    centered: &mut bool,
    position: (f64, f64),
) {
    window_options.position = None;
    *logical_position = Some(position);
    *centered = false;
}

#[inline(never)]
fn apply_centered_core(
    window_options: &mut WindowOptions,
    logical_position: &mut Option<(f64, f64)>,
    centered: &mut bool,
) {
    window_options.position = None;
    *logical_position = None;
    *centered = true;
}

#[inline(never)]
fn apply_window_placement_core(
    window_options: &mut WindowOptions,
    logical_position: &mut Option<(f64, f64)>,
    initial_placement: &mut Option<WindowPlacement>,
    centered: &mut bool,
    open_as: &mut OpenAs,
    placement: WindowPlacement,
) {
    window_options.position = None;
    if placement_has_size(&placement) {
        window_options.physical_size = None;
    }
    *logical_position = None;
    *initial_placement = Some(placement);
    *centered = false;
    *open_as = OpenAs::Normal
        .maximized(placement.maximized)
        .full_screen(placement.full_screen);
}

#[inline(never)]
fn apply_spec_window_placement_core(options: &mut WindowOptions, placement: &WindowPlacement) {
    options.position = None;
    if placement_has_size(placement) {
        options.physical_size = None;
    }
}

/// Dirty-flagged coalescing watcher for `App::on_placement`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct PlacementWatch {
    #[doc(hidden)] pub dirty: bool,
    #[doc(hidden)] pub last: Option<WindowPlacement>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl PlacementWatch {
    /// Marks placement dirty so the next idle turn samples and notifies if it changed.
    #[inline]
    #[doc(hidden)] pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// The last placement delivered to the app, if any.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn last(&self) -> Option<WindowPlacement> {
        self.last
    }

    /// Samples the native window only when the app opted in (`watches`) and placement was marked
    /// dirty (or `force_dirty` is set). Returns `Some` only when the sampled placement differs
    /// from the last one reported.
    #[inline]
    #[doc(hidden)] pub fn poll_if_watched(
        &mut self,
        watches: bool,
        force_dirty: bool,
        sample: impl FnOnce() -> Option<WindowPlacement>,
    ) -> Option<WindowPlacement> {
        let dirty = std::mem::take(&mut self.dirty);
        if !watches || !(dirty || force_dirty) {
            return None;
        }
        let current = sample()?;
        (self.last.replace(current) != Some(current)).then_some(current)
    }
}

/// Usable work area for `monitor` in physical desktop pixels, falling back to full monitor bounds.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn monitor_work_area_for(
    monitor: &winit::monitor::MonitorHandle,
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(unused_variables))] wayland: bool,
) -> ((i32, i32), (u32, u32)) {
    let fallback = ((monitor.position().x, monitor.position().y), (monitor.size().width, monitor.size().height));
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::MonitorHandleExtMacOS;
        crate::platform::macos::display_work_area(monitor.native_id()).unwrap_or(fallback)
    }
    #[cfg(target_os = "windows")]
    {
        crate::platform::win32::work_area(monitor).unwrap_or(fallback)
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    {
        if wayland {
            fallback
        } else {
            crate::platform::x11::wm_state::work_area(fallback.0, fallback.1).unwrap_or(fallback)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
    {
        fallback
    }
}

/// Reads a live native window's [`WindowPlacement`]. Shared by `WindowHandle::placement` and
/// `Host::idle_placement`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn sample_native_placement(
    window: &Window,
    panel: bool,
    live_flags: Option<(bool, bool, bool)>,
) -> Option<WindowPlacement> {
    #[cfg(target_os = "windows")]
    let (position, content_position, content_size) = crate::platform::win32::window_placement_rects(window)?;
    #[cfg(not(target_os = "windows"))]
    let (position, content_position, content_size) = {
        let (o, i, s) = (window.outer_position().ok()?, window.inner_position().ok()?, window.inner_size());
        ((o.x, o.y), (i.x, i.y), (s.width, s.height))
    };
    let (maximized, minimized, full_screen) = if panel {
        (false, false, false)
    } else if let Some(flags) = live_flags {
        flags
    } else {
        #[cfg(target_os = "macos")]
        {
            (
                crate::window::chrome::mac::is_maximized(window),
                window.is_minimized().unwrap_or(false),
                window.fullscreen().is_some()
                    || crate::window::chrome::mac::style_mask_full_screen(window),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            (
                window.is_maximized(),
                window.is_minimized().unwrap_or(false),
                window.fullscreen().is_some(),
            )
        }
    };
    #[cfg(target_os = "windows")]
    let restore = ((maximized || minimized) && !full_screen)
        .then(|| crate::platform::win32::restore_frame(window))
        .flatten();
    #[cfg(not(target_os = "windows"))]
    let restore = None;
    let monitor = window.current_monitor();
    let display = monitor
        .as_ref()
        .map(|m| ((m.position().x, m.position().y), (m.size().width, m.size().height)));
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    let wayland = {
        use winit::platform::wayland::WindowExtWayland;
        window.is_wayland()
    };
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    let wayland = false;
    let work_area = monitor.as_ref().map(|m| monitor_work_area_for(m, wayland));
    Some(WindowPlacement {
        position,
        content_position,
        content_size,
        scale: window.scale_factor(),
        maximized,
        minimized,
        full_screen,
        restore,
        display,
        work_area,
    })
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn sample_window_placement(w: &Win) -> Option<WindowPlacement> {
    let panel = w.is_panel();
    let flags = if panel {
        (false, false, false)
    } else {
        (w.is_maximized(), w.is_minimized_native(), w.is_full_screen())
    };
    sample_native_placement(&w.window, panel, Some(flags))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Host {
    /// At idle: samples and delivers `App::on_placement` when dirty and changed. Returns true
    /// when the hook finished the window (for example via `Tx::close_window`).
    #[doc(hidden)] pub fn idle_placement(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if !self.started || self.life.finished() || !self.life.shown() || self.native_handle.is_vanished() {
            return false;
        }
        let Some(w) = &self.win else { return false };
        #[cfg(target_os = "macos")]
        let force_dirty = self
            .placement_watch
            .last()
            .is_some_and(|last| last.full_screen != w.is_full_screen());
        #[cfg(not(target_os = "macos"))]
        let force_dirty = false;
        let Some(sample) = self.placement_watch.poll_if_watched(
            self.app.watches_placement(),
            force_dirty,
            || sample_window_placement(w),
        ) else {
            return false;
        };
        {
            let rt = self.app.rt_mut();
            rt.set_maximized(sample.maximized);
            rt.set_full_screen(sample.full_screen);
        }
        self.app.queue_on_placement(sample);
        self.drain(event_loop, false);
        self.publish();
        self.life.finished()
    }
}

/// Converts a saved [`WindowPlacement`] into platform-native `ReopenState` creation bounds:
/// logical points on macOS, physical pixels (preferring `restore` on Windows/X11) elsewhere,
/// and logical size with no position on Wayland.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn placement_to_reopen_state(
    placement: WindowPlacement,
    macos: bool,
    wayland: bool,
) -> (Option<Position>, Option<RestoredSize>) {
    let saved = (placement.position, placement.content_size);
    let (raw_pos, raw_size) = placement.restore.filter(|_| !macos).unwrap_or(saved);
    let scale = valid_scale(placement.scale);
    let position = (!wayland).then(|| match scale.filter(|_| macos) {
        Some(scale) => Position::Logical(logical_point(raw_pos, scale).into()),
        None => Position::Physical(PhysicalPosition::new(raw_pos.0, raw_pos.1)),
    });
    let has_size = raw_size.0 != 0 && raw_size.1 != 0;
    let size = has_size.then(|| match scale.filter(|_| macos || wayland) {
        Some(scale) => {
            let (w, h) = logical_size(raw_size, scale);
            RestoredSize::Logical(w, h)
        }
        None => RestoredSize::Physical(raw_size.0, raw_size.1),
    });
    (position, size)
}

/// One macOS display's global top-left point bounds (`CGDisplayBounds`) and backing scale factor.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct MacScreenBounds {
    pub origin_pt: (f64, f64),
    pub size_pt: (f64, f64),
    pub scale: f64,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
impl MacScreenBounds {
    fn valid(self) -> bool {
        let ((x, y), (w, h)) = (self.origin_pt, self.size_pt);
        valid_scale(self.scale).is_some()
            && w > 0.0
            && h > 0.0
            && [x, y, w, h].iter().all(|v| v.is_finite())
    }

    /// Physical origin matching winit's macOS `MonitorHandle::position`.
    #[doc(hidden)] pub fn physical_origin(self) -> (i32, i32) {
        let px = |pt: f64| (pt * self.scale).round() as i32;
        (px(self.origin_pt.0), px(self.origin_pt.1))
    }

    /// Physical size matching winit's macOS `MonitorHandle::size`.
    #[doc(hidden)] pub fn physical_size(self) -> (u32, u32) {
        let px = |pt: f64| (pt * self.scale).round().max(0.0) as u32;
        (px(self.size_pt.0), px(self.size_pt.1))
    }

    fn physical_rect(self) -> (i64, i64, i64, i64) {
        let px = |pt: f64| (pt * self.scale).round() as i64;
        let ((x, y), (w, h)) = (self.origin_pt, self.size_pt);
        (px(x), px(y), px(x + w), px(y + h))
    }

    fn contains_physical(self, pos: (i32, i32)) -> bool {
        let (min_x, min_y, max_x, max_y) = self.physical_rect();
        let (x, y) = (i64::from(pos.0), i64::from(pos.1));
        x >= min_x && x < max_x && y >= min_y && y < max_y
    }

    fn physical_distance_sq(self, pos: (i32, i32)) -> i128 {
        let (min_x, min_y, max_x, max_y) = self.physical_rect();
        let (x, y) = (i64::from(pos.0), i64::from(pos.1));
        let dx = i128::from(x - x.clamp(min_x, max_x));
        let dy = i128::from(y - y.clamp(min_y, max_y));
        dx * dx + dy * dy
    }
}

/// Logical global-point position (and optional logical size) resolved from physical coordinates on
/// macOS so winit passes them to AppKit without dividing by `NSScreen::mainScreen` or the
/// window's current screen scale.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ResolvedMacPlacement {
    pub logical_position: (f64, f64),
    pub logical_size: Option<(f64, f64)>,
}

/// Resolves winit per-screen physical coordinates on macOS into AppKit global logical points using
/// the target display's own backing scale instead of `NSScreen::mainScreen`'s or the window's
/// current screen's scale.
///
/// Resolution order:
/// 1. When `physical_size` is present (such as `WindowOptions::overlay(&display)`), an exact match
///    on `(physical_origin, physical_size)` identifies the display directly even when mixed-scale
///    displays overlap in physical space.
/// 2. A display whose per-screen physical rect contains `position` (preferring `fallback_scale`
///    if multiple screens overlap at `position`).
/// 3. The nearest display in physical space (preferring `fallback_scale` on ties).
/// 4. `fallback_scale` (or `1.0` if invalid) when no valid screens are available.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn resolve_mac_physical_position(
    position: (i32, i32),
    physical_size: Option<(u32, u32)>,
    screens: &[MacScreenBounds],
    fallback_scale: f64,
) -> ResolvedMacPlacement {
    let fallback = valid_scale(fallback_scale).unwrap_or(1.0);
    let valid_screens = || screens.iter().copied().filter(|s| s.valid());

    if let Some(size) = physical_size
        && let Some(exact) = valid_screens().find(|s| s.physical_origin() == position && s.physical_size() == size)
    {
        return ResolvedMacPlacement {
            logical_position: exact.origin_pt,
            logical_size: Some(exact.size_pt),
        };
    }

    let preferred = |s: &MacScreenBounds| (s.scale - fallback).abs() <= f64::EPSILON;
    let contained = || valid_screens().filter(move |s| s.contains_physical(position));
    let nearest =
        || valid_screens().min_by_key(|s| (s.physical_distance_sq(position), !preferred(s)));
    let scale = contained()
        .find(preferred)
        .or_else(|| contained().next())
        .or_else(nearest)
        .map_or(fallback, |s| s.scale);

    ResolvedMacPlacement {
        logical_position: logical_point(position, scale),
        logical_size: physical_size.map(|(w, h)| (f64::from(w) / scale, f64::from(h) / scale)),
    }
}

/// Applies an explicit logical position or macOS screen-resolved physical position onto creation
/// `WindowAttributes`, before `ReopenState`'s create plan overrides it if present.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn apply_initial_position_attrs(
    mut attrs: WindowAttributes,
    logical_position: Option<(f64, f64)>,
    options: &WindowOptions,
    mac_screens: Option<(&[MacScreenBounds], f64)>,
) -> WindowAttributes {
    if let Some((x, y)) = logical_position {
        return attrs.with_position(Position::Logical(LogicalPosition::new(x, y)));
    }
    if let (Some(pos), Some((screens, fallback))) = (options.position, mac_screens) {
        let resolved = resolve_mac_physical_position(pos, options.physical_size, screens, fallback);
        attrs = attrs.with_position(Position::Logical(resolved.logical_position.into()));
        if let Some((w, h)) = resolved.logical_size {
            attrs = attrs.with_inner_size(Size::Logical(LogicalSize::new(w, h)));
        }
    }
    attrs
}

/// Whether a native window creation should centre the window on its screen before first show.
///
/// Active only when `.centered()` was requested and no explicit position (`WindowOptions::position`,
/// `App::logical_position`), overlay `PlaceRequest`, or saved/reopened position (`CreatePlan::position`)
/// overrides it.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn should_center_on_create(
    centered: bool,
    options_position: Option<(i32, i32)>,
    logical_position: Option<(f64, f64)>,
    has_place_request: bool,
    reopen_position: Option<Position>,
) -> bool {
    centered
        && options_position.is_none()
        && logical_position.is_none()
        && !has_place_request
        && reopen_position.is_none()
}

/// Computes the centred physical position `(x, y)` for a window's requested content `inner_size`
/// and min/max bounds inside `(work_origin, work_size)` at `scale`, using Rune's shared
/// [`crate::window::frame::target`] centring rule (horizontally centred, a quarter of the spare
/// height above, clamped to the work area). Used on X11 before `map_window`, where WM decoration
/// extents are not yet available (exact for borderless windows, approximate by frame borders for
/// server-decorated windows).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn centered_physical_position(
    inner_size: Option<Size>,
    min_inner_size: Option<Size>,
    max_inner_size: Option<Size>,
    work_origin: (i32, i32),
    work_size: (u32, u32),
    scale: f64,
) -> (i32, i32) {
    let scale = valid_scale(scale).unwrap_or(1.0);
    let to_physical = |s: Size| -> (u32, u32) { s.to_physical::<u32>(scale).into() };
    let mut size = inner_size.map_or((800, 600), to_physical);
    if let Some(max) = max_inner_size.map(to_physical) {
        size = (size.0.min(max.0), size.1.min(max.1));
    }
    if let Some(min) = min_inner_size.map(to_physical) {
        size = (size.0.max(min.0), size.1.max(min.1));
    }
    let visible = [
        work_origin.0 as f32,
        work_origin.1 as f32,
        work_size.0 as f32,
        work_size.1 as f32,
    ];
    let current = [visible[0], visible[1], size.0 as f32, size.1 as f32];
    let rect = crate::window::frame::target(
        current,
        None,
        (0.0, 0.0),
        true,
        visible,
        crate::ResizeAnchor::TopLeft,
        None,
    );
    (rect[0].round() as i32, rect[1].round() as i32)
}
