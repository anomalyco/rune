//! An overlay on XWayland, for a Wayland compositor without layer-shell (GNOME's Mutter): an
//! override-redirect ARGB window of the notification type on its own libxcb connection. It starts
//! unmapped with an empty input shape (so a prewarmed surface never takes clicks before its first
//! show), is mapped by `show`, and is destroyed when hidden. An overlay that takes no input keeps
//! an empty input shape, so it never takes a click. One whose host set
//! `OverlayOptions::xwayland_input` takes the pointer in its input shape (all of it, or its hit
//! regions) once shown and reads its own events; being override-redirect, it never takes keyboard
//! focus. The rest of the app stays on Wayland.

use crate::NativeDisplayId;

/// One RandR monitor as reported by `RRGetMonitors`, plus resolved names and active CRTCs.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct RandrMonitor {
    /// Desktop pixel bounds `[x0, y0, x1, y1]`.
    #[doc(hidden)] pub bounds: [f64; 4],
    #[doc(hidden)] pub primary: bool,
    /// Monitor name atom and any RandR output names (e.g. `"DP-1"`, `"XWAYLAND0"`).
    #[doc(hidden)] pub names: Vec<String>,
    /// RandR `Output` XIDs belonging to this monitor.
    #[doc(hidden)] pub outputs: Vec<u32>,
    /// Active RandR `Crtc` XIDs driving those outputs (`0` excluded).
    #[doc(hidden)] pub crtcs: Vec<u32>,
}

/// Explicit display identity extracted from `DisplayTarget::Id` or `DisplayTarget::Native`.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct DisplayHint {
    #[doc(hidden)] pub native: Option<NativeDisplayId>,
    #[doc(hidden)] pub name: Option<String>,
    #[doc(hidden)] pub physical_bounds: Option<[f64; 4]>,
    #[doc(hidden)] pub logical_bounds: Option<[f64; 4]>,
}

impl DisplayHint {
    /// Builds a hint from Rune's display geometry: Wayland `position` is already in compositor
    /// logical coordinates while `size` is physical pixels (matching `native_bounds_for`); X11
    /// reports both in desktop pixels.
    #[doc(hidden)] pub fn from_geometry(
        native: Option<NativeDisplayId>,
        name: Option<String>,
        position: (i32, i32),
        size: (u32, u32),
        scale: f64,
    ) -> Self {
        let (x, y) = (f64::from(position.0), f64::from(position.1));
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let valid_scale = scale.is_finite() && scale > 0.0;
        let (physical_bounds, logical_bounds) = if matches!(native, Some(NativeDisplayId::Wayland(_))) {
            let s = if valid_scale { scale } else { 1.0 };
            (Some([x, y, x + w, y + h]), Some([x, y, x + w / s, y + h / s]))
        } else {
            (
                Some([x, y, x + w, y + h]),
                valid_scale.then(|| [x / scale, y / scale, (x + w) / scale, (y + h) / scale]),
            )
        };
        Self { native, name, physical_bounds, logical_bounds }
    }
}

fn approx_rect(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= tol)
}

fn unique_rect_match(monitors: &[RandrMonitor], target: [f64; 4], tol: f64) -> Option<usize> {
    let mut found: Option<usize> = None;
    for (i, m) in monitors.iter().enumerate() {
        if approx_rect(m.bounds, target, tol) {
            if let Some(prev) = found {
                if !approx_rect(monitors[prev].bounds, m.bounds, 0.5) {
                    return None;
                }
            } else {
                found = Some(i);
            }
        }
    }
    found
}

/// Resolves an explicit `DisplayHint` (`DisplayTarget::Id` or `DisplayTarget::Native`) to an
/// index in `monitors`. Returns `None` when the target is disconnected or belongs to another
/// platform, letting `choose_display` fall back to primary.
#[doc(hidden)] pub fn resolve_requested_monitor(
    monitors: &[RandrMonitor],
    hint: &DisplayHint,
    xft_scale: f32,
) -> Option<usize> {
    match hint.native {
        Some(NativeDisplayId::X11Output(output)) => {
            return monitors.iter().position(|m| m.outputs.contains(&output));
        }
        Some(NativeDisplayId::X11Crtc(crtc)) => {
            if let Some(idx) = monitors.iter().position(|m| m.crtcs.contains(&crtc)) {
                return Some(idx);
            }
            if monitors.iter().any(|m| !m.crtcs.is_empty())
                || (hint.name.is_none() && hint.physical_bounds.is_none() && hint.logical_bounds.is_none())
            {
                return None;
            }
        }
        Some(NativeDisplayId::MacOS(_) | NativeDisplayId::Windows(_)) => return None,
        Some(NativeDisplayId::Wayland(_)) | None => {}
    }

    if let Some(want) = hint.name.as_deref().filter(|s| !s.is_empty())
        && let Some(idx) = monitors.iter().position(|m| m.names.iter().any(|n| n == want))
    {
        return Some(idx);
    }

    // Older XWayland names outputs `XWAYLAND0`, `XWAYLAND1`, … instead of connector names.
    // Fall back to desktop geometry across physical, logical, and `Xft.dpi`-scaled coordinates.
    if let Some(phys) = hint.physical_bounds
        && let Some(idx) = unique_rect_match(monitors, phys, 2.0)
    {
        return Some(idx);
    }
    if let Some(logical) = hint.logical_bounds {
        if let Some(idx) = unique_rect_match(monitors, logical, 2.0) {
            return Some(idx);
        }
        let s = f64::from(xft_scale);
        if s.is_finite() && s > 0.0 {
            let scaled = logical.map(|v| v * s);
            if let Some(idx) = unique_rect_match(monitors, scaled, 2.0) {
                return Some(idx);
            }
        }
    }
    None
}

/// Picks the index of the RandR monitor to place on, honoring explicit `DisplayTarget::Id` /
/// `DisplayTarget::Native` hints, `DisplayTarget::UnderPointer`, primary, and first-monitor
/// fallback through `crate::overlay::options::choose_display`.
#[doc(hidden)] pub fn select_monitor(
    monitors: &[RandrMonitor],
    hint: Option<&DisplayHint>,
    pointer: Option<(f64, f64)>,
    xft_scale: f32,
) -> Option<usize> {
    let bounds: Vec<[f64; 4]> = monitors.iter().map(|m| m.bounds).collect();
    let primary = monitors.iter().position(|m| m.primary);
    let requested = hint.and_then(|h| resolve_requested_monitor(monitors, h, xft_scale));
    crate::overlay::options::choose_display(&bounds, primary, requested, pointer)
}

/// The desktop scale a resource database's `Xft.dpi` asks for (dpi / 96, clamped to 1..=4), or
/// `1.0` when it is unset, unparsable, or not a positive finite number: a compositor that reports
/// `NaN` or a negative dpi would otherwise scale every overlay position by `NaN`.
#[doc(hidden)] pub fn parse_xft_scale(resources: &str) -> f32 {
    let dpi = resources
        .lines()
        .find_map(|line| line.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok());
    match dpi {
        Some(dpi) if dpi.is_finite() && dpi > 0.0 => (dpi / 96.0).clamp(1.0, 4.0),
        _ => 1.0,
    }
}

/// Logical size in points for an XWayland window of `size` pixels at `scale`, matching the
/// coordinate space of `dispatch` pointer events and `regions` hit rects.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn logical_size(size: (u16, u16), scale: f32) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (f32::from(size.0) / scale, f32::from(size.1) / scale)
}

/// Computes an XWayland overlay window's `(x, y, width, height)` in X11 pixels inside a RandR
/// monitor with pixel bounds `[x0, y0, x1, y1]` at desktop `scale`, using optional display-local
/// logical `pointer` coordinates and `policy` for pointer-anchored placements.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn monitor_window_rect_with_pointer_policy(
    bounds: [f64; 4],
    at: crate::overlay::Placement,
    options: &crate::OverlayOptions,
    sizing: crate::ContentSizing,
    scale: f32,
    pointer: Option<(f32, f32)>,
    policy: crate::PointerEdgePolicy,
) -> (i16, i16, u16, u16) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mon_w = (bounds[2] - bounds[0]).max(1.0) as f32;
    let mon_h = (bounds[3] - bounds[1]).max(1.0) as f32;
    let area = (mon_w / scale, mon_h / scale);
    let r = crate::overlay::sizing::local_rect_for_pointer_with_policy_and_insets(
        at,
        options.placement,
        area,
        sizing,
        pointer,
        policy,
        options.pointer_insets,
    );
    let px = |v: f32| (v * scale).round();
    let x = (bounds[0] as f32 + px(r[0])).clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    let y = (bounds[1] as f32 + px(r[1])).clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    let size = |v: f32| px(v).clamp(1.0, f32::from(u16::MAX)) as u16;
    (x, y, size(r[2]), size(r[3]))
}

/// Computes an XWayland overlay window's `(x, y, width, height)` in X11 pixels inside a RandR
/// monitor with pixel bounds `[x0, y0, x1, y1]` at desktop `scale`, using optional display-local
/// logical `pointer` coordinates for `OverlayPlacement::AtPointer` with `PointerEdgePolicy::Clamp`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn monitor_window_rect_with_pointer(
    bounds: [f64; 4],
    at: crate::overlay::Placement,
    options: &crate::OverlayOptions,
    sizing: crate::ContentSizing,
    scale: f32,
    pointer: Option<(f32, f32)>,
) -> (i16, i16, u16, u16) {
    monitor_window_rect_with_pointer_policy(
        bounds,
        at,
        options,
        sizing,
        scale,
        pointer,
        crate::PointerEdgePolicy::Clamp,
    )
}

/// Computes an XWayland overlay window's `(x, y, width, height)` in X11 pixels inside a RandR
/// monitor with pixel bounds `[x0, y0, x1, y1]` at desktop `scale`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn monitor_window_rect(
    bounds: [f64; 4],
    at: crate::overlay::Placement,
    options: &crate::OverlayOptions,
    sizing: crate::ContentSizing,
    scale: f32,
) -> (i16, i16, u16, u16) {
    monitor_window_rect_with_pointer(bounds, at, options, sizing, scale, None)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod native {
    use std::num::NonZeroU32;
    use std::os::fd::AsRawFd;
    use std::ptr::NonNull;

    use winit::event_loop::ActiveEventLoop;
    use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};
    use rune_x11::{
        self as x11, Event, XcbConn,
        shape::{SK, SO},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux,
            CreateWindowAux, EventMask, KeyButMask, PropMode, Rectangle, StackMode, VisualClass,
            WindowClass,
        },
    };

    use super::{DisplayHint, RandrMonitor, parse_xft_scale, select_monitor};
    use crate::overlay::Placement;
    use crate::overlay::xwayland::{SurfaceEffect, SurfaceEvent, SurfaceState, step};
    use crate::platform::layer_shell::{Input, Watch};
    use crate::runtime::Waker;
    use crate::{DisplayTarget, NativeDisplayId, OverlayInput, OverlayOptions};

    /// The events a window that takes input asks for; one that takes none asks for nothing.
    fn events(input: OverlayInput) -> EventMask {
        if input == OverlayInput::None { return EventMask::NO_EVENT; }
        EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION | EventMask::ENTER_WINDOW | EventMask::LEAVE_WINDOW
    }

    fn monitor_hint(monitor: &winit::monitor::MonitorHandle, native: Option<NativeDisplayId>) -> DisplayHint {
        // Prefer Rune's resolved Wayland display metadata when available so fractional scales
        // (from xdg_output) are preserved rather than winit's integer wl_output scale.
        if let Some(wl @ NativeDisplayId::Wayland(_)) = native
            && let Some(d) = crate::displays().into_iter().find(|d| d.native_id() == Some(wl))
        {
            return DisplayHint::from_geometry(Some(wl), d.name.or_else(|| monitor.name()), d.position, d.size, d.scale);
        }
        let pos = monitor.position();
        let size = monitor.size();
        DisplayHint::from_geometry(native, monitor.name(), (pos.x, pos.y), (size.width, size.height), monitor.scale_factor())
    }

    fn display_hint(target: &DisplayTarget, event_loop: Option<&ActiveEventLoop>) -> Option<DisplayHint> {
        match target {
            DisplayTarget::Primary => None,
            DisplayTarget::UnderPointer => {
                let el = event_loop?;
                if !crate::window::is_wayland(el) {
                    return None;
                }
                use winit::platform::wayland::MonitorHandleExtWayland;
                use winit::raw_window_handle::HasDisplayHandle;
                let monitors: Vec<_> = el.available_monitors().collect();
                let output_ids: Vec<u32> = monitors.iter().map(|m| m.native_id()).collect();
                let display_key = el
                    .display_handle()
                    .ok()
                    .and_then(|d| crate::platform::wayland::pointer::display_key(d.as_raw()));
                let id = crate::platform::wayland::pointer::resolve_under_pointer_output(display_key, &output_ids, None)?;
                monitors
                    .iter()
                    .find(|m| m.native_id() == id)
                    .map(|m| monitor_hint(m, Some(NativeDisplayId::Wayland(id))))
            }
            DisplayTarget::Id(id) => {
                let stored = id.monitor()?;
                let live = if let Some(el) = event_loop {
                    Some(el.available_monitors().find(|m| id.matches_monitor(m))?)
                } else {
                    None
                };
                Some(monitor_hint(live.as_ref().unwrap_or(stored), id.native_id()))
            }
            DisplayTarget::Native(native) => match *native {
                NativeDisplayId::X11Crtc(_) | NativeDisplayId::X11Output(_) => Some(DisplayHint {
                    native: Some(*native),
                    ..DisplayHint::default()
                }),
                NativeDisplayId::Wayland(wl_id) => {
                    if let Some(el) = event_loop {
                        let wayland = crate::window::is_wayland(el);
                        el.available_monitors()
                            .find(|m| {
                                crate::DisplayId::from_monitor(m.clone(), wayland).native_id()
                                    == Some(NativeDisplayId::Wayland(wl_id))
                            })
                            .map(|m| monitor_hint(&m, Some(NativeDisplayId::Wayland(wl_id))))
                    } else {
                        crate::displays()
                            .into_iter()
                            .find(|d| d.native_id() == Some(NativeDisplayId::Wayland(wl_id)))
                            .map(|d| {
                                DisplayHint::from_geometry(
                                    Some(NativeDisplayId::Wayland(wl_id)),
                                    d.name,
                                    d.position,
                                    d.size,
                                    d.scale,
                                )
                            })
                    }
                }
                NativeDisplayId::MacOS(_) | NativeDisplayId::Windows(_) => None,
            },
        }
    }

    #[doc(hidden)] pub struct XwaylandSurface {
        /// Dropped first (and cleared at the start of `Drop::drop`): its thread stops and joins
        /// before `connection` closes its socket.
        watch: Option<Watch>,
        wake: Option<Waker>,
        connection: XcbConn,
        screen: usize,
        root: u32,
        #[doc(hidden)] pub window: u32,
        colormap: u32,
        #[doc(hidden)] pub scale: f32,
        #[doc(hidden)] pub state: SurfaceState,
        /// The input shape's rectangles (pixels) last set for `OverlayInput::Regions`.
        regions: Option<Vec<(i16, i16, u16, u16)>>,
        #[doc(hidden)] pub size: (u16, u16),
    }

    impl XwaylandSurface {
        /// `None` without an X server (`DISPLAY`), a 32-bit visual, or the SHAPE extension the
        /// input region needs. `input` is the overlay's resolved input; anything but `None` asks
        /// for pointer events once `show` maps the window, and `wake` turns the event loop when
        /// they arrive.
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            name: &str,
            at: Placement,
            options: &OverlayOptions,
            pointer_edge: crate::PointerEdgePolicy,
            sizing: crate::ContentSizing,
            input: OverlayInput,
            wake: Option<Waker>,
            event_loop: Option<&ActiveEventLoop>,
        ) -> Option<Self> {
            std::env::var_os("DISPLAY").filter(|display| !display.is_empty())?;
            let (connection, screen) = XcbConn::connect(None).ok()?;
            let version = connection.shape_query_version().ok()?.reply().ok()?;
            if (version.major_version, version.minor_version) < (1, 1) { return None; }
            let root_screen = connection.setup().roots.get(screen)?;
            let root = root_screen.root;
            let visual = root_screen.allowed_depths.iter().filter(|d| d.depth == 32)
                .flat_map(|d| d.visuals.iter()).find(|v| v.class == VisualClass::TRUE_COLOR)?.visual_id;
            let scale = xft_scale(&connection, root);
            let colormap = connection.generate_id().ok()?;
            connection.create_colormap(ColormapAlloc::NONE, colormap, root, visual).ok()?.check().ok()?;
            let window = connection.generate_id().ok()?;
            let wake = (input != OverlayInput::None).then_some(wake).flatten();
            let state = SurfaceState::new(input, wake.is_some());
            let mut this = Self { watch: None, wake, connection, screen, root, window: 0, colormap, scale, state, regions: None, size: (1, 1) };
            let (x, y, w, h) = this.rect(at, options, pointer_edge, sizing, event_loop)?;
            this.size = (w, h);
            let aux = CreateWindowAux::new().override_redirect(1).background_pixel(0).border_pixel(0).colormap(colormap)
                .event_mask(EventMask::NO_EVENT);
            this.connection.create_window(32, window, root, x, y, w, h, 0, WindowClass::INPUT_OUTPUT, visual, &aux).ok()?.check().ok()?;
            this.window = window;
            let atom = |name: &[u8]| Some(this.connection.intern_atom(false, name).ok()?.reply().ok()?.atom);
            let (kind, notification) = (atom(b"_NET_WM_WINDOW_TYPE")?, atom(b"_NET_WM_WINDOW_TYPE_NOTIFICATION")?);
            let c = &this.connection;
            c.change_property32(PropMode::REPLACE, window, kind, AtomEnum::ATOM, &[notification]).ok()?;
            c.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, name.as_bytes()).ok()?;
            let id = crate::app::app_id().unwrap_or(name);
            let class = [id.as_bytes(), b"\0", id.as_bytes(), b"\0"].concat();
            c.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, &class).ok()?;
            // Start unmapped with an empty input shape: a prewarmed overlay takes no clicks before
            // `show` maps it.
            this.shape(OverlayInput::None)?;
            this.connection.flush().ok()?;
            Some(this)
        }

        /// Maps the window above siblings and applies its pending input policy and socket watch.
        pub fn show(&mut self) {
            let effects = step(&mut self.state, SurfaceEvent::Show);
            self.carry_out(effects);
        }

        fn carry_out(&mut self, effects: crate::machine::Effects<SurfaceEffect>) {
            let mut flush = false;
            for effect in effects {
                match effect {
                    SurfaceEffect::Drain => self.drain(),
                    SurfaceEffect::ApplyInput(input) => {
                        self.connection.change_window_attributes(self.window, &ChangeWindowAttributesAux::new().event_mask(events(input))).ok();
                        let _ = self.shape(input);
                        flush = true;
                    }
                    SurfaceEffect::MapAbove => {
                        self.connection.map_window(self.window).ok();
                        let _ = self.connection.configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
                            .ok().and_then(|request| request.check().ok());
                        flush = true;
                    }
                    SurfaceEffect::StartWatch => {
                        if self.watch.is_none() && let Some(wake) = self.wake.clone() {
                            self.watch = Some(Watch::spawn(self.connection.as_raw_fd(), wake));
                        }
                    }
                }
            }
            if flush { self.connection.flush().ok(); }
        }

        /// The input shape for `input`: the whole window, nothing, or (for regions) nothing until
        /// `regions` sets them.
        #[doc(hidden)] pub fn shape(&mut self, input: OverlayInput) -> Option<()> {
            self.regions = None;
            let c = &self.connection;
            match input {
                OverlayInput::All => c.shape_mask(SO::SET, SK::INPUT, self.window, 0, 0, x11::NONE).ok()?.check().ok(),
                _ => c.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, self.window, 0, 0, &[]).ok()?.check().ok(),
            }
        }

        /// Changes what the window takes. Turning input on needs a watch made with the surface, so
        /// an overlay made without input stays click-through until it is made again. While hidden,
        /// the choice waits for `show`.
        pub fn set_input(&mut self, input: OverlayInput) {
            let effects = step(&mut self.state, SurfaceEvent::SetInput(input));
            self.carry_out(effects);
        }

        /// Sets the input shape to the overlay's hit regions (points) while it is shown and takes
        /// input in regions; checked, so the shape applies before the frame's pixels present.
        pub fn regions(&mut self, rects: &[[f32; 4]]) {
            if !self.state.accepts_regions() { return; }
            let scale = self.scale;
            let rects: Vec<_> = rects.iter().filter_map(|r| {
                let x = (r[0] * scale).floor().clamp(0.0, f32::from(i16::MAX)) as i16;
                let y = (r[1] * scale).floor().clamp(0.0, f32::from(i16::MAX)) as i16;
                let width = ((r[2] * scale).ceil() - f32::from(x)).clamp(0.0, f32::from(u16::MAX)) as u16;
                let height = ((r[3] * scale).ceil() - f32::from(y)).clamp(0.0, f32::from(u16::MAX)) as u16;
                (width > 0 && height > 0).then_some(Rectangle { x, y, width, height })
            }).collect();
            let key: Vec<_> = rects.iter().map(|r| (r.x, r.y, r.width, r.height)).collect();
            if self.regions.as_ref() == Some(&key) { return; }
            if self.connection.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, self.window, 0, 0, &rects)
                .ok().and_then(|request| request.check().ok()).is_some() {
                self.regions = Some(key);
            }
        }

        /// The desktop's scale (`Xft.dpi` / 96), which XWayland's native scaling sets.
        pub fn scale(&self) -> f32 { self.scale }

        /// The window's actual logical size in points (`size / scale`), matching the coordinate
        /// space of `dispatch` pointer events and `regions` hit rects.
        pub fn logical_size(&self) -> (f32, f32) {
            super::logical_size(self.size, self.scale)
        }

        pub fn place(
            &mut self,
            at: Placement,
            options: &OverlayOptions,
            pointer_edge: crate::PointerEdgePolicy,
            sizing: crate::ContentSizing,
            event_loop: Option<&ActiveEventLoop>,
        ) {
            let Some((x, y, w, h)) = self.rect(at, options, pointer_edge, sizing, event_loop) else { return };
            self.size = (w, h);
            let mut aux = ConfigureWindowAux::new().x(i32::from(x)).y(i32::from(y)).width(u32::from(w)).height(u32::from(h));
            if self.state.shown() { aux = aux.stack_mode(StackMode::ABOVE); }
            self.connection.configure_window(self.window, &aux).ok();
            self.connection.flush().ok();
        }

        /// Drops any events queued while the surface is hidden so nothing arrives at its first show.
        pub fn drain(&mut self) {
            while let Ok(Some(_)) = self.connection.poll_for_event() {}
            if let Some(watch) = &self.watch { watch.turned(); }
        }

        /// What the server sent since the last call, as overlay input in points. A hidden surface or
        /// one that takes no input asks for no events, so only errors arrive and are dropped.
        pub fn dispatch(&mut self) -> Vec<Input> {
            let mut input = Vec::new();
            let active = self.state.active_input();
            while let Ok(Some(event)) = self.connection.poll_for_event() {
                if active != OverlayInput::None { pointer_input(event, self.scale, self.size, &mut input); }
            }
            if let Some(watch) = &self.watch { watch.turned(); }
            input
        }

        pub fn raw_handles(&self) -> Option<(RawDisplayHandle, RawWindowHandle)> {
            let display = XcbDisplayHandle::new(NonNull::new(self.connection.get_raw_xcb_connection()), i32::try_from(self.screen).ok()?);
            let window = XcbWindowHandle::new(NonZeroU32::new(self.window)?);
            Some((RawDisplayHandle::Xcb(display), RawWindowHandle::Xcb(window)))
        }

        /// The window's pixels on the target monitor: honors `DisplayTarget::Id`,
        /// `DisplayTarget::Native`, and `DisplayTarget::UnderPointer`, falling back to primary.
        #[doc(hidden)] pub fn rect(
            &self,
            at: Placement,
            options: &OverlayOptions,
            pointer_edge: crate::PointerEdgePolicy,
            sizing: crate::ContentSizing,
            event_loop: Option<&ActiveEventLoop>,
        ) -> Option<(i16, i16, u16, u16)> {
            let monitors = self.connection.randr_get_monitors(self.root, true).ok()?.reply().ok()?.monitors;
            let hint = display_hint(&options.display, event_loop);
            let need_names = hint.as_ref().is_some_and(|h| h.name.is_some());
            let need_outputs = hint.as_ref().is_some_and(|h| {
                matches!(h.native, Some(NativeDisplayId::X11Crtc(_))) || h.name.is_some()
            });
            // Pipeline optional name and output-info queries into a single X11 roundtrip.
            let name_cookies: Vec<_> = if need_names {
                monitors.iter().map(|m| self.connection.get_atom_name(m.name).ok()).collect()
            } else {
                Vec::new()
            };
            let output_cookies: Vec<Vec<_>> = if need_outputs {
                monitors
                    .iter()
                    .map(|m| {
                        m.outputs
                            .iter()
                            .map(|&out| self.connection.randr_get_output_info(out, x11::CURRENT_TIME).ok())
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let mut randr_monitors: Vec<RandrMonitor> = monitors
                .iter()
                .map(|m| {
                    let (x, y) = (f64::from(m.x), f64::from(m.y));
                    RandrMonitor {
                        bounds: [x, y, x + f64::from(m.width), y + f64::from(m.height)],
                        primary: m.primary,
                        names: Vec::new(),
                        outputs: m.outputs.clone(),
                        crtcs: Vec::new(),
                    }
                })
                .collect();
            for (idx, cookie) in name_cookies.into_iter().enumerate() {
                if let Some(reply) = cookie.and_then(|c| c.reply().ok())
                    && let Ok(name) = String::from_utf8(reply.name)
                    && !name.is_empty()
                {
                    randr_monitors[idx].names.push(name);
                }
            }
            for (idx, cookies) in output_cookies.into_iter().enumerate() {
                for cookie in cookies {
                    if let Some(reply) = cookie.and_then(|c| c.reply().ok()) {
                        if reply.crtc != 0 && !randr_monitors[idx].crtcs.contains(&reply.crtc) {
                            randr_monitors[idx].crtcs.push(reply.crtc);
                        }
                        if let Ok(name) = String::from_utf8(reply.name)
                            && !name.is_empty()
                            && !randr_monitors[idx].names.contains(&name)
                        {
                            randr_monitors[idx].names.push(name);
                        }
                    }
                }
            }
            let is_pointer_placement = options
                .placement
                .is_some_and(|p| p.pointer_offset().is_some());
            let project_outside = options
                .placement
                .is_some_and(crate::OverlayPlacement::is_follow_pointer);
            let need_x_pointer =
                options.display == DisplayTarget::UnderPointer || is_pointer_placement;
            let pointer = need_x_pointer.then(|| {
                let p = self.connection.query_pointer(self.root).ok()?.reply().ok()?;
                p.same_screen.then_some((f64::from(p.root_x), f64::from(p.root_y)))
            }).flatten();
            let idx = select_monitor(&randr_monitors, hint.as_ref(), pointer, self.scale)?;
            let bounds = randr_monitors[idx].bounds;
            let local_pointer = if is_pointer_placement {
                let tracked_wayland = event_loop.and_then(|el| {
                    if !crate::window::is_wayland(el) {
                        return None;
                    }
                    use winit::raw_window_handle::HasDisplayHandle;
                    let display_key = el
                        .display_handle()
                        .ok()
                        .and_then(|d| crate::platform::wayland::pointer::display_key(d.as_raw()));
                    let want = match hint.as_ref().and_then(|h| h.native) {
                        Some(NativeDisplayId::Wayland(id)) => Some(id),
                        _ => None,
                    };
                    crate::platform::wayland::pointer::pointer_position_for_output(display_key, want)
                });
                tracked_wayland.or_else(|| {
                    let (px, py) = pointer?;
                    let inside = px >= bounds[0] && py >= bounds[1] && px < bounds[2] && py < bounds[3];
                    let scale = if self.scale.is_finite() && self.scale > 0.0 { f64::from(self.scale) } else { 1.0 };
                    (project_outside || inside)
                        .then_some((((px - bounds[0]) / scale) as f32, ((py - bounds[1]) / scale) as f32))
                })
            } else {
                None
            };
            Some(super::monitor_window_rect_with_pointer_policy(bounds, at, options, sizing, self.scale, local_pointer, pointer_edge))
        }
    }

    impl Drop for XwaylandSurface {
        fn drop(&mut self) {
            // Stop and join the socket watch thread before tearing down or closing `connection`
            // so `poll(2)` cannot race `xcb_disconnect` closing the raw fd.
            self.watch = None;
            if self.window != 0 { self.connection.destroy_window(self.window).ok(); }
            self.connection.free_colormap(self.colormap).ok();
            self.connection.flush().ok();
        }
    }

    /// One X event as overlay input: positions in points, the primary button as `Button` and the
    /// secondary as `Secondary`. While a button is held the window keeps the pointer (X11's
    /// implicit grab), so leaving then is ignored and a release outside the window leaves.
    #[doc(hidden)] pub fn pointer_input(event: Event, scale: f32, size: (u16, u16), input: &mut Vec<Input>) {
        let at = |x: i16, y: i16| Input::Move(f32::from(x) / scale, f32::from(y) / scale);
        let (e, down) = match event {
            Event::MotionNotify(e) => return input.push(at(e.event_x, e.event_y)),
            Event::EnterNotify(e) => return input.push(at(e.event_x, e.event_y)),
            Event::LeaveNotify(e) => {
                let held = KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3;
                if !e.state.intersects(held) { input.push(Input::Leave); }
                return;
            }
            Event::ButtonPress(e) => (e, true),
            Event::ButtonRelease(e) => (e, false),
            _ => return,
        };
        let button = match e.detail {
            1 => Input::Button(down),
            3 => Input::Secondary(down),
            _ => return,
        };
        input.push(at(e.event_x, e.event_y));
        input.push(button);
        let inside = (0..i32::from(size.0)).contains(&i32::from(e.event_x)) && (0..i32::from(size.1)).contains(&i32::from(e.event_y));
        if !down && !inside { input.push(Input::Leave); }
    }

    /// `Xft.dpi` from the root window's resource database, as a scale; 1 when unset.
    fn xft_scale(connection: &XcbConn, root: u32) -> f32 {
        let Some(reply) = connection.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)
            .ok().and_then(|cookie| cookie.reply().ok()) else { return 1.0 };
        parse_xft_scale(&String::from_utf8_lossy(&reply.value))
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use native::XwaylandSurface;
