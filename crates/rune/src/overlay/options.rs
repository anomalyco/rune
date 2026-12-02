//! Placement and input policy for native overlays. Coordinates inside a display are points.

use crate::{Align, Cx, El, OverlaySpec, ScreenEdge};

/// An opaque display identity, valid for this event-loop session. Obtain it from `Display::id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayId(pub(crate) winit::monitor::MonitorHandle, Option<NativeDisplayId>);

/// Native display identity. Windows handles retain their full pointer width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeDisplayId {
    MacOS(u32), Windows(isize),
    /// winit identifies X11 monitors by RandR CRTC. Output IDs can also be targeted below.
    X11Crtc(u32), X11Output(u32),
    /// Registry-global wl_output name, not a client-local protocol object ID.
    Wayland(u32),
}

impl DisplayId {
    pub fn native_id(&self) -> Option<NativeDisplayId> { self.1 }

    pub(crate) fn from_monitor(monitor: winit::monitor::MonitorHandle, _wayland: bool) -> Self {
        #[cfg(target_os = "macos")]
        let native = { use winit::platform::macos::MonitorHandleExtMacOS; Some(NativeDisplayId::MacOS(monitor.native_id())) };
        #[cfg(target_os = "windows")]
        let native = { use winit::platform::windows::MonitorHandleExtWindows; Some(NativeDisplayId::Windows(monitor.hmonitor())) };
        #[cfg(x11)]
        let native = Some(if _wayland {
            use winit::platform::wayland::MonitorHandleExtWayland;
            NativeDisplayId::Wayland(monitor.native_id())
        } else {
            use winit::platform::x11::MonitorHandleExtX11;
            NativeDisplayId::X11Crtc(monitor.native_id())
        });
        // Without the `x11` feature every Linux/BSD monitor is a Wayland output.
        #[cfg(wayland_only)]
        let native = { use winit::platform::wayland::MonitorHandleExtWayland; Some(NativeDisplayId::Wayland(monitor.native_id())) };
        #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
        let native = None;
        Self(monitor, native)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DisplayTarget {
    #[default]
    Primary,
    /// The display currently under the pointer. On Wayland, uses the last output where a Rune
    /// window or layer-shell surface observed pointer or touch input, falling back to the focused
    /// Rune window's output and then the primary/compositor display.
    UnderPointer,
    Id(DisplayId),
    /// Resolve a native capture/display ID; disconnected IDs fall back to primary.
    Native(NativeDisplayId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayPlacement {
    /// Anchored to `edge` (`margin` points inward) and aligned along it (`inset` points from
    /// start or end). On Windows, all four sides measure from [`crate::Display::work_area`]
    /// (excluding the taskbar and docked app bars), matching `OverlaySpec`'s default edge
    /// placement; other platforms measure from the full display bounds.
    Edge { edge: ScreenEdge, margin: f32, align: Align, inset: f32 },
    /// Points from the selected display's top-left, not desktop pixels. The rect isn't kept
    /// on that display, so on [`DisplayTarget::Primary`] it's a global rect that may sit on
    /// any display: the space [`El::on_screen_layout`] reports in, so an overlay can open
    /// exactly over an element of a window. On macOS one point space spans displays of any
    /// scale, and the overlay draws at the backing scale of the display it lands on.
    /// Elsewhere a rect off the primary display is exact only where displays share a scale.
    ///
    /// On Windows, `Rect` stays in full display coordinates for both placement and
    /// [`ContentSizing`](crate::ContentSizing) (unlike `Edge`, it does not clamp to
    /// [`crate::Display::work_area`]); pass [`ConfiguredOverlay::max_size`] if a
    /// content-sized `Rect` overlay should stay within the work area.
    Rect { x: f32, y: f32, width: f32, height: f32 },
    /// Covers the entire selected display (including taskbar/menu-bar areas).
    FullScreen,
    /// Anchored to the pointer's logical position on the selected display, shifted by `offset`
    /// (`(dx, dy)` in logical points) and clamped inside the display's logical bounds (or work
    /// area on Windows). Uses the overlay's resolved logical size. On Wayland, uses the last
    /// pointer position observed on any Rune window or layer-shell surface on that output; when
    /// no pointer position is known on the selected display, centers on the display.
    AtPointer { offset: (f32, f32) },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayLevel {
    #[default]
    Status,
    AboveStatus,
    /// Above Rune's status and picker overlays (macOS level 27).
    AboveOverlays,
}

/// Whether an overlay may take keyboard focus. `OverlayCapabilities::nonactivating_keys` says
/// whether the backend it got can.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyPolicy {
    /// Never takes keys; a click neither focuses nor activates it.
    #[default]
    None,
    /// Permit `OverlayHandle::request_keys`, and a click on the overlay takes the keys too;
    /// showing alone never requests focus. macOS: the panel becomes key without activating the
    /// app. Wayland: layer-shell v4's on-demand keyboard interactivity; XWayland can't. X11: the
    /// override-redirect window sets the input focus itself; when it hides, focus reverts to the
    /// root window for the window manager to hand on. Windows: the window is made without
    /// `WS_EX_NOACTIVATE`, and `request_keys` takes the foreground only when Windows lets this
    /// process (it just had the user's input, or was given the right); a click always does.
    OnDemand,
    /// As `OnDemand`, except on Wayland layer-shell: `request_keys` sets exclusive keyboard
    /// interactivity, so the overlay keeps the keys wherever the pointer goes until
    /// `OverlayHandle::release_keys` or a hide. Works on every layer-shell version. While it
    /// holds them no other surface gets keys, so release them as soon as input ends. As a
    /// safety net, if the overlay's event loop stops turning for about 2 s while holding
    /// exclusive keys, Rune releases keyboard interactivity back to the compositor and delivers
    /// a blur once the loop resumes. Other hosts treat it as `OnDemand`.
    Exclusive,
}

impl KeyPolicy {
    /// Whether an overlay with this policy may take keyboard focus (`OnDemand` or `Exclusive`).
    #[inline]
    pub fn takes_keys(self) -> bool { !matches!(self, KeyPolicy::None) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayInput {
    /// Preserve `OverlaySpec::interactive` (whole surface or complete pass-through).
    #[default]
    Legacy,
    /// Pass every click through, and hear no hover. Following remains available when enabled;
    /// use Regions without `.hit()` elements for a hover-only canvas.
    None,
    /// Only elements marked `El::hit()` intercept the pointer.
    Regions,
    All,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(not(target_arch = "wasm32"))]
impl OverlayInput {
    pub(crate) fn resolved(self, interactive: bool) -> Self {
        match self { Self::Legacy => if interactive { Self::All } else { Self::None }, other => other }
    }
}

/// An overlay shows its elements' [`Cursor`](crate::Cursor)s while the pointer is over a hit
/// area (with [`OverlayInput::Regions`], a hit region). On macOS that works for a non-key
/// overlay only while its app is frontmost, unless `rune` is built with the
/// `macos-background-cursor` feature, which uses private API (an App Store review risk).
#[derive(Clone, Debug, Default)]
pub struct OverlayOptions {
    /// None preserves the spec's edge, margin, alignment and inset.
    pub placement: Option<OverlayPlacement>,
    pub display: DisplayTarget,
    /// Re-resolve UnderPointer while visible. Unsupported on Wayland.
    pub follow_pointer: bool,
    pub level: OverlayLevel,
    /// Native best effort, not a security boundary. Use the window number in capture filters.
    /// Applies only while shown, including the exit fade. On macOS, hidden panels order out
    /// before restoring sharing, even when prewarmed: alpha zero and a sharing reset alone
    /// must not leave an excluded window on every Space. Exclusion resumes before ordering in.
    /// `OverlayHandle::set_exclude_from_capture` changes it later.
    pub exclude_from_capture: bool,
    pub keys: KeyPolicy,
    pub input: OverlayInput,
    /// Create and warm a hidden native host on the event thread at startup. Desktop hosts
    /// retain their window and GPU surface across hide/show (unless
    /// `ConfiguredOverlay::release_gpu_when_hidden`); Wayland must recreate on hide.
    /// macOS orders the panel in at alpha zero only for a scoped prewarm, then orders it out.
    /// Initial preparation settles the view, and a prewarmed overlay keeps its CPU glyph and icon
    /// masks across hides even with `release_gpu_when_hidden` or `release_gpu_after`. Later
    /// reveals refresh content, geometry and live values while preserving motion elapsed since
    /// each hidden commit. Hidden motion catches up on poll/reveal without driving a frame loop.
    pub prewarm: bool,
    /// Wayland without layer-shell (GNOME): lets an overlay that takes pointer input show on
    /// XWayland, as an override-redirect window that takes clicks in its input shape and never
    /// keyboard focus. Off by default: connecting starts XWayland on GNOME, so a host opts in
    /// explicitly, having checked that it already runs. `KeyPolicy::OnDemand` overlays still
    /// can't use it. Read when the surface is made, at each show on Wayland;
    /// `OverlayHandle::set_xwayland_input` changes it.
    pub xwayland_input: bool,
    /// Wayland layer-shell: ask the compositor not to idle while shown (`zwp_idle_inhibit_manager_v1`).
    /// Off by default; `OverlayHandle::set_inhibit_idle` changes it later.
    pub inhibit_idle: bool,
}

/// Wayland surface role requested by an overlay (`ConfiguredOverlay::wayland`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaylandSurface {
    /// Default `zwlr_layer_shell_v1` overlay surface (falling back to XWayland or a toplevel when
    /// layer-shell is unavailable).
    #[default]
    Layer,
    /// `ext_session_lock_surface_v1` bound to the app's active
    /// [`AppHandle::lock_session`](crate::AppHandle::lock_session) lock on the targeted output.
    /// Never falls back to XWayland, a toplevel, or an ordinary window.
    SessionLock,
}

/// Keeps existing exhaustive `OverlaySpec` literals source compatible.
pub struct ConfiguredOverlay<T: 'static> {
    pub spec: OverlaySpec<T>,
    pub options: OverlayOptions,
    pub on_key: Option<fn(&mut T, &crate::KeyEvent, &mut crate::Tx) -> bool>,
    pub on_created: Option<Box<dyn FnMut(OverlayCreated)>>,
    pub(crate) on_availability: Option<fn(&mut T, crate::Availability, &mut crate::Tx)>,
    pub(crate) poll: Option<fn(&mut T, f64, &mut crate::Tx) -> bool>,
    pub(crate) compositor: Option<Box<dyn crate::compose::Compositor<T>>>,
    pub(crate) setup: Option<fn(&mut T, crate::Waker)>,
    pub(crate) runtime: crate::app::RuntimeConfig<T>,
    pub(crate) font_smoothing: Option<crate::FontSmoothing>,
    pub(crate) wheel_glide: Option<bool>,
    pub(crate) wheel_curve: Option<crate::WheelCurve>,
    pub(crate) wheel_line: Option<Option<f32>>,
    pub(crate) macos_level: Option<isize>,
    pub(crate) macos_color_space: crate::MacColorSpace,
    pub(crate) window_backdrop: crate::WindowBackdrop,
    pub(crate) frame_latency: Option<u32>,
    pub(crate) wide_color: bool,
    pub(crate) vsync: bool,
    pub(crate) keyboard_dispatch: crate::KeyboardDispatch,
    pub(crate) pointer_dispatch: crate::PointerDispatch,
    pub(crate) on_materials: Option<crate::system_material::OnMaterials>,
    pub(crate) animate_reveal: bool,
    pub(crate) release_after: Option<std::time::Duration>,
    pub(crate) renderer: crate::RendererKind,
    pub(crate) sizing: crate::ContentSizing,
    pub(crate) min_size: Option<(f32, f32)>,
    pub(crate) max_size: Option<(f32, f32)>,
    pub(crate) outside_namespace: Option<String>,
    pub(crate) on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut crate::Tx)>,
    pub(crate) wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig,
    pub(crate) wayland_surface: WaylandSurface,
}

/// Holes left out of a layer-shell overlay's outside-press catcher, in the display's logical
/// points (`[x, y, width, height]`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutsideArea {
    /// Rectangles (`[x, y, width, height]` in display-local logical points) left click-through on
    /// the catcher surface (for example the overlay card and its trigger bar). Each positive-area
    /// rectangle is grown outward to whole points; non-finite or non-positive ones are ignored.
    pub holes: Vec<[f32; 4]>,
}

#[derive(Clone, Copy, Debug)]
pub struct OverlayCreated {
    /// The actual macOS panel CGWindowID, available before its first show.
    pub window_number: Option<u32>,
    pub capabilities: OverlayCapabilities,
}

impl<T: 'static> ConfiguredOverlay<T> {
    pub fn on_focus(mut self, f: fn(&mut T, bool, &mut crate::Tx)) -> Self { self.runtime.on_focus = Some(f); self }
    /// Selects the Wayland surface role for this overlay (defaults to [`WaylandSurface::Layer`]).
    ///
    /// [`WaylandSurface::SessionLock`] binds an `ext_session_lock_surface_v1` to the app's active
    /// [`AppHandle::lock_session`](crate::AppHandle::lock_session) lock on the targeted output and
    /// fails cleanly without falling back to XWayland, a toplevel, or a regular window off Wayland.
    pub fn wayland(mut self, surface: WaylandSurface) -> Self {
        self.wayland_surface = surface;
        self
    }
    /// Fallback handler for text-field menus when native pop-ups are unavailable, like
    /// [`App::on_field_menu`](crate::App::on_field_menu).
    ///
    /// ```no_run
    /// use rune::{FieldMenuRequest, OverlayOptions, OverlaySpec, Tx, el};
    ///
    /// let _overlay = OverlaySpec::new("quick", (320.0, 200.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .on_field_menu(|_: &mut (), _req: FieldMenuRequest, _tx: &mut Tx| {});
    /// ```
    pub fn on_field_menu(mut self, f: fn(&mut T, crate::FieldMenuRequest, &mut crate::Tx)) -> Self {
        self.runtime.on_field_menu = Some(f);
        self
    }
    /// Fallback handler for pop-up and context menus when native pop-ups are unavailable (such as
    /// Linux), like [`App::on_popup_menu`](crate::App::on_popup_menu).
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, PopupMenuRequest, Tx, el};
    ///
    /// let _overlay = OverlaySpec::new("quick", (320.0, 200.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .on_popup_menu(|_: &mut (), _req: PopupMenuRequest, _tx: &mut Tx| {});
    /// ```
    pub fn on_popup_menu(mut self, f: fn(&mut T, crate::PopupMenuRequest, &mut crate::Tx)) -> Self {
        self.runtime.on_popup_menu = Some(f);
        self
    }
    /// Composite this overlay's translucent fills, blurs, shadows, images, video and text in
    /// sRGB (gamma) space instead of linear light, matching CSS and Core Animation (on by
    /// default). With a `Compositor`, `Frame::srgb_blend` says which encoding its passes must
    /// match.
    pub fn srgb_blend(mut self, enabled: bool) -> Self { self.runtime.srgb_blend = enabled; self }
    /// Maximum number of native `El::system_material` views this overlay may host at once
    /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64), like
    /// [`App::max_native_materials`](crate::App::max_native_materials).
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let overlay = OverlaySpec::new("notifications", (360.0, 520.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .max_native_materials(8);
    /// ```
    pub fn max_native_materials(mut self, max: usize) -> Self {
        self.runtime.max_native_materials = crate::system_material::clamp_max_native_materials(max);
        self
    }
    /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation in
    /// this overlay (`0.0`, default = full display rate; positive finite values clamp to at least
    /// `1.0` Hz, non-positive or non-finite values normalize to `0.0`), like
    /// [`App::reveal_fps`](crate::App::reveal_fps).
    ///
    /// `30.0` Hz is recommended because it divides both 60 Hz and 120 Hz displays cleanly without
    /// beat judder (Apple WWDC21 Session 10147), though any positive rate is accepted.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("stream", (360.0, 220.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .reveal_fps(30.0);
    /// ```
    pub fn reveal_fps(mut self, fps: f32) -> Self {
        self.runtime.reveal_fps = crate::app::RuntimeConfig::<T>::normalize_reveal_fps(fps);
        self
    }
    /// How this overlay rasterises and places glyphs (see [`crate::FontSmoothing`]).
    /// Defaults to the app's `App::font_smoothing`; `Tx::set_font_smoothing` switches it
    /// while running.
    pub fn font_smoothing(mut self, mode: crate::FontSmoothing) -> Self { self.font_smoothing = Some(mode); self }
    /// Whether whole mouse-wheel notches ease smoothly rather than jumping immediately for this
    /// overlay. Defaults to the app's [`App::wheel_glide`](crate::App::wheel_glide).
    pub fn wheel_glide(mut self, on: bool) -> Self { self.wheel_glide = Some(on); self }
    /// Easing curve used for whole mouse-wheel notches in this overlay when wheel glide is
    /// enabled. Defaults to the app's [`App::wheel_curve`](crate::App::wheel_curve).
    pub fn wheel_curve(mut self, curve: crate::WheelCurve) -> Self { self.wheel_curve = Some(curve); self }
    /// Window points scrolled per mouse-wheel line/notch for this overlay, overriding the app's
    /// [`App::wheel_line`](crate::App::wheel_line) (and the platform default). Positive finite
    /// values set an explicit distance; zero, negative, or non-finite values restore the
    /// platform default for this overlay even if the app sets a custom distance.
    pub fn wheel_line(mut self, points: f32) -> Self {
        self.wheel_line = Some(crate::app::normalize_wheel_line(points));
        self
    }
    /// Called at the start of every frame (unless a resting timer's poll already stood for it)
    /// so background data and timers can update the tree before input routes. Queued input and
    /// event handlers then run; whenever a non-`live_only` handler runs, `poll` runs again at the
    /// same frame clock before the view commits, alternating with any input `poll` itself queues
    /// (`Tx::send_key`) up to 4 follow-up rounds so work queued in a turn never waits for the next
    /// mouse move or wake. Idle frames, animation-only frames, `Tx::live_only` handlers, layout
    /// observers, and overlays without `poll` run no extra poll; call `Tx::request_poll` from a
    /// `live_only` handler or outside a frame when one is still needed. True means state changed,
    /// not that another frame is due. Defaults to the app's poll when its state type matches this
    /// overlay's. Use `Tx::wake_after` for the next timed update; deadlines also run while hidden,
    /// like the window host, without drawing.
    pub fn poll(mut self, f: fn(&mut T, f64, &mut crate::Tx) -> bool) -> Self { self.poll = Some(f); self }
    /// Draw every rendered overlay frame, including hidden prewarm frames, through this
    /// compositor. `Frame::draw_ui` keeps the overlay's transparent clear. Runtime-only
    /// hidden timer updates do not render or call the compositor.
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<T>) -> Self {
        self.compositor = Some(Box::new(compositor));
        self
    }
    pub fn on_key(mut self, f: fn(&mut T, &crate::KeyEvent, &mut crate::Tx) -> bool) -> Self { self.on_key = Some(f); self }
    /// Like `App::modifier_keys`: send modifier keys pressed and released on their own
    /// (`Key::Modifier`) to `on_key` and the focused input. Off by default.
    pub fn modifier_keys(mut self) -> Self { self.runtime.modifier_keys = true; self }
    /// Like [`App::media_keys`](crate::App::media_keys): opt into hardware media transport
    /// keys ([`Key::Media`](crate::Key::Media)) for this overlay. Off by default.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let overlay = OverlaySpec::new("mini-player", (240.0, 64.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .media_keys();
    /// let _ = overlay;
    /// ```
    pub fn media_keys(mut self) -> Self { self.runtime.media_keys = true; self }
    /// Like `AppSpec::setup`: called once at startup (and re-run on live edits under `rune/hot`) with a waker other threads use when new data arrives
    /// (an `ImageCache` decode, a channel). It runs on the event thread when the event loop
    /// starts, before the overlay's first frame and before updates queued through its handle.
    /// Waking a shown overlay draws a frame, which polls; a hidden one runs a frame without
    /// drawing. Headless runs don't create overlays, so they don't call it.
    pub fn setup(mut self, f: fn(&mut T, crate::Waker)) -> Self { self.setup = Some(f); self }
    /// Called on the event thread after native creation, before the first show, and again for
    /// each window made later (Windows and macOS make a new one for each show with
    /// `release_gpu_when_hidden`), so a window number in a capture filter stays current.
    /// Use `prewarm: true` to create at startup rather than waiting for `show()`.
    pub fn on_created(mut self, f: impl FnMut(OverlayCreated) + 'static) -> Self { self.on_created = Some(Box::new(f)); self }
    /// Called on the event thread whenever this overlay's [`Availability`](crate::Availability)
    /// changes (for example `Unknown` to `Available` once created, `Available` to `Unavailable`
    /// when a surface fails or a Wayland compositor closes it, or `Unavailable` to `Available`
    /// when a later show succeeds).
    ///
    /// Repeated transitions to the same [`Availability`](crate::Availability) are ignored, and
    /// dropping the overlay does not invoke `f`. Inside `f`, [`OverlayHandle::availability`](crate::OverlayHandle::availability)
    /// and [`OverlayHandle::failure`](crate::OverlayHandle::failure) already report the new state.
    ///
    /// ```no_run
    /// use rune::{Availability, OverlayOptions, OverlaySpec, el};
    ///
    /// let overlay = OverlaySpec::new("status", (240.0, 44.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .on_availability(|_, availability, _tx| {
    ///         if availability == Availability::Unavailable {
    ///             // React to surface loss without a polling timer.
    ///         }
    ///     });
    /// ```
    pub fn on_availability(mut self, f: fn(&mut T, crate::Availability, &mut crate::Tx)) -> Self {
        self.on_availability = Some(f);
        self
    }
    /// Called on the event thread with each frame's
    /// [`El::system_material`](crate::El::system_material) rects
    /// ([`MaterialFrame`](crate::MaterialFrame)), after the frame is built and just before it
    /// presents, hidden prewarm frames included; an idle overlay draws no frames and so calls
    /// nothing. Where Rune hosts no native material (everywhere but macOS) the element draws only
    /// its fallback fill, so an app can keep its own backdrop (a companion window or composition
    /// visual) under these rects in step with the frame. Give the element a translucent
    /// [`El::fill`](crate::El::fill) of its own to replace the neutral fallback tint. A frame
    /// lists no rects once the last material element is gone. It only runs for frames that
    /// present, so hiding the overlay ([`OverlayHandle::hide`](crate::OverlayHandle::hide)),
    /// releasing its surface (`release_gpu_when_hidden`, `release_gpu_after`) or losing it sends
    /// no final empty frame: hide the backdrop alongside the app's own `hide` calls and when
    /// [`on_availability`](Self::on_availability) reports the overlay unavailable.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, SystemMaterial, el};
    ///
    /// let _overlay = OverlaySpec::new("island", (720.0, 200.0), |_: &(), _| {
    ///     el().w(240.0).h(44.0).radius(22.0).system_material(SystemMaterial::Glass)
    /// })
    /// .options(OverlayOptions::default())
    /// .on_materials(|frame| {
    ///     for draw in frame.draws() {
    ///         let (_rect, _radius) = draw.points(frame.scale());
    ///         // Move this app's own backdrop visual to `_rect` with `_radius` corners.
    ///     }
    /// });
    /// ```
    pub fn on_materials(mut self, f: impl FnMut(crate::MaterialFrame<'_>) + 'static) -> Self {
        self.on_materials = Some(Box::new(f));
        self
    }
    /// Showing doesn't settle motion: what the state started while hidden plays from the
    /// first visible frame, such as a notification stack's first card entering. By default
    /// an unretained overlay shows settled, at its target.
    pub fn animate_reveal(mut self) -> Self { self.animate_reveal = true; self }
    /// Size the overlay's height to its content: shorthand for
    /// `.sizing(ContentSizing::FitHeight)`.
    ///
    /// Each show and prewarm measures what changed while hidden (at the target monitor's scale
    /// and active [`RendererKind`](crate::RendererKind), clamped to [`Self::min_size`],
    /// [`Self::max_size`], and the target display's sizing bounds — on Windows,
    /// [`Display::work_area`](crate::Display::work_area) for edge placements and full display
    /// bounds for [`OverlayPlacement::Rect`], matching placement coordinates; full display
    /// bounds elsewhere) without committing, so the first frame
    /// presents at the content's height with no flash. While shown, a height change resizes
    /// and re-places the overlay before painting in the same frame (no spring; on Wayland
    /// layer-shell, holds the previous frame until the compositor confirms the new size).
    /// `OverlaySpec::size` and `OverlayHandle::resize` set only the width; `Tx::resize_window`
    /// stays ignored. Give the root no fixed or `fill` height.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, col, text};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (320.0, 0.0), |items: &Vec<String>, _| {
    ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
    /// })
    /// .options(OverlayOptions::default())
    /// .fit_content_height();
    /// ```
    pub fn fit_content_height(self) -> Self { self.sizing(crate::ContentSizing::FitHeight) }
    /// Selects how this overlay derives its surface dimensions from its layout content
    /// (defaults to [`ContentSizing::Fixed`](crate::ContentSizing::Fixed)).
    ///
    /// With [`ContentSizing::Fit`](crate::ContentSizing::Fit),
    /// [`ContentSizing::FitHeight`](crate::ContentSizing::FitHeight), or
    /// [`ContentSizing::FitWidth`](crate::ContentSizing::FitWidth), Rune measures the view
    /// before creating or showing the surface so the very first presented frame opens at the
    /// exact measured size (no flash at a guessed size), and resizes in the same frame when
    /// content grows or shrinks. Pair with [`Self::min_size`] and [`Self::max_size`] to clamp
    /// fitted axes and wrap overflowing text at `max_size.0`.
    ///
    /// ```no_run
    /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
    ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
    /// })
    /// .options(OverlayOptions::default())
    /// .sizing(ContentSizing::Fit)
    /// .max_size((420.0, 320.0));
    /// ```
    pub fn sizing(mut self, sizing: crate::ContentSizing) -> Self { self.sizing = sizing; self }
    /// Minimum logical size `(width, height)` in points for axes fitted by [`Self::sizing`].
    /// Clamped to at least `(1.0, 1.0)` and never exceeding [`Self::max_size`] or the target
    /// display's sizing bounds (on Windows, [`Display::work_area`](crate::Display::work_area)
    /// for edge placements and full display bounds for [`OverlayPlacement::Rect`]; full display
    /// bounds on other platforms).
    ///
    /// ```no_run
    /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, el};
    ///
    /// let _hud = OverlaySpec::new("hud", (0.0, 0.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .sizing(ContentSizing::Fit)
    ///     .min_size((120.0, 36.0));
    /// ```
    pub fn min_size(mut self, size: (f32, f32)) -> Self { self.min_size = Some(size); self }
    /// Maximum logical size `(width, height)` in points for axes fitted by [`Self::sizing`].
    /// Also applied as the root Taffy `max_size` constraint so wrapping text wraps at `size.0`
    /// instead of laying out on one unbounded line; further capped by the target display's
    /// sizing bounds (on Windows, [`Display::work_area`](crate::Display::work_area) for edge
    /// placements and full display bounds for [`OverlayPlacement::Rect`]; full display bounds
    /// on other platforms) and the surface's physical pixel limit. Pass bounds derived from
    /// [`Display::work_area`](crate::Display::work_area) here when a content-sized
    /// [`OverlayPlacement::Rect`] overlay should not exceed the work area.
    ///
    /// ```no_run
    /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
    ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
    /// })
    /// .options(OverlayOptions::default())
    /// .sizing(ContentSizing::Fit)
    /// .max_size((420.0, 320.0));
    /// ```
    pub fn max_size(mut self, size: (f32, f32)) -> Self { self.max_size = Some(size); self }
    /// While hidden, the overlay holds no GPU surface, swapchain or renderer. Each show makes the
    /// surface, and each hide drops it. Away from macOS, the GPU device and renderer then wait
    /// five minutes for the next surface (a window's or overlay's) before they go, so an overlay
    /// shown often (a HUD on each dictation) keeps one device rather than making one per show
    /// (hex#1268). On Windows and macOS the window comes and goes with the surface, and a
    /// prewarmed one makes nothing at startup, so a hidden overlay there has no window at all
    /// (NVIDIA's Instant Replay took a hidden display-sized window for a game on Windows, and
    /// macOS 27's Mission Control lost its Space thumbnails to hidden screen-sized panels). On X11
    /// a prewarmed one makes only its window at startup and keeps it. A show then waits for the
    /// surface (a few milliseconds), and with no device to take, for a new device and its
    /// pipelines too (over half a second on some Windows PCs). For overlays that show rarely and
    /// cover a display, such as a drawing layer or a picker: hidden, their swapchains hold tens
    /// of megabytes. A non-prewarmed overlay also releases its CPU glyph and icon masks, outline
    /// records, cached glyph runs and text quads with the GPU surface, placing what it draws
    /// again on the next show; a prewarmed overlay (`OverlayOptions::prewarm`) keeps its masks.
    /// By default a prewarmed overlay makes its surface at startup and keeps it, so it shows at
    /// once.
    pub fn release_gpu_when_hidden(mut self) -> Self { self.release_after = Some(std::time::Duration::ZERO); self }
    /// `release_gpu_when_hidden`, once the overlay has stayed hidden for `after`: shows in
    /// a burst (a HUD across a few dictations) keep their surface and show at once, and an app
    /// at rest gives the device back. A non-prewarmed overlay keeps its CPU glyph and icon masks
    /// until `after` elapses, then releases them with the GPU surface and places what it draws
    /// again on the next show; a prewarmed overlay (`OverlayOptions::prewarm`) keeps its masks
    /// and still makes its surface only to show. macOS ignores it: a prewarmed panel retains its
    /// pixels at alpha zero.
    pub fn release_gpu_after(mut self, after: std::time::Duration) -> Self { self.release_after = Some(after); self }
    /// The macOS window level (`NSWindow.Level`, e.g. 3 for `.floating`), in place of
    /// `OverlayOptions::level`; `OverlayHandle::set_macos_level` changes it later. At any
    /// level a macOS overlay goes exactly where it's placed, over the menu bar too.
    pub fn macos_level(mut self, level: isize) -> Self { self.macos_level = Some(level); self }
    /// Sets how macOS colour-manages this overlay panel (`NSWindow.colorSpace` and its
    /// `CAMetalLayer.colorspace`), like [`MacWindowOptions::color_space`](crate::MacWindowOptions::color_space).
    ///
    /// Defaults to [`MacColorSpace::Srgb`](crate::MacColorSpace::Srgb) so both the native Metal
    /// backend and the wgpu backend show sRGB colours as sRGB on wide-gamut displays. Pass
    /// [`MacColorSpace::Unmanaged`](crate::MacColorSpace::Unmanaged) to leave
    /// `NSWindow.colorSpace` unset (`nil`) and clear `CAMetalLayer.colorspace` so framebuffer
    /// values reach the display unmodified. Retained across hide/recreate and ignored on other
    /// platforms.
    ///
    /// ```no_run
    /// use rune::{MacColorSpace, OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("raw", (240.0, 80.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .macos_color_space(MacColorSpace::Unmanaged);
    /// ```
    pub fn macos_color_space(mut self, color_space: crate::MacColorSpace) -> Self {
        self.macos_color_space = color_space;
        self
    }
    /// Opt-in whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop))
    /// for this overlay, applied on Windows 11 Build 22621+ (`DWMWA_SYSTEMBACKDROP_TYPE`) and
    /// retained across hide/show and recreation. Defaults to
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None).
    ///
    /// Update at runtime with
    /// [`OverlayHandle::set_window_backdrop`](crate::OverlayHandle::set_window_backdrop) or
    /// [`Tx::set_window_backdrop`](crate::Tx::set_window_backdrop), and read whether the OS
    /// accepted the backdrop attribute with [`Cx::window_backdrop`](crate::Cx::window_backdrop).
    ///
    /// By Microsoft design, Windows 11 draws Mica, Mica Alt, and Desktop Acrylic only while the
    /// window is the foreground window and shows its own flat solid fallback otherwise. A
    /// non-activating overlay ([`KeyPolicy::None`]) never takes focus and therefore never shows
    /// the live material—even while `cx.window_backdrop().is_active()` is `true`. Pair with
    /// [`Self::on_focus`] (on a key-taking overlay) to tell "active and focused" from "active".
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, WindowBackdrop, el};
    ///
    /// let _overlay = OverlaySpec::new("hud", (280.0, 96.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .window_backdrop(WindowBackdrop::Acrylic);
    /// ```
    pub fn window_backdrop(mut self, backdrop: crate::WindowBackdrop) -> Self {
        self.window_backdrop = backdrop;
        self
    }
    /// Cap the swap chain's frame latency on macOS (`1` = 2 drawables, `2` = 3 drawables;
    /// clamped to `1..=2`, default `2`). Ignored on Windows, Linux, and the web.
    ///
    /// With two drawables a frame that runs late waits instead of overlapping the next; at
    /// 120 Hz that can show as a dropped frame during fast animation, whereas for a rarely
    /// animating overlay it is the right trade. Applied when the surface is created rather than
    /// changed live (changing `CAMetalLayer.maximumDrawableCount` while visible forces a
    /// synchronous reconfigure and can reallocate drawables or drop a frame).
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("panel", (488.0, 873.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .frame_latency(1);
    /// ```
    pub fn frame_latency(mut self, latency: u32) -> Self {
        self.frame_latency = Some(latency.clamp(1, 2));
        self
    }
    /// Opt into wide-color extended-range linear sRGB output on macOS (`Rgba16Float` with
    /// `kCGColorSpaceExtendedLinearSRGB`), like [`App::wide_color`](crate::App::wide_color).
    /// Off by default (standard 8-bit sRGB).
    pub fn wide_color(mut self, enabled: bool) -> Self {
        self.wide_color = enabled;
        self
    }
    /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD; default
    /// `true`), like [`App::vsync`](crate::App::vsync). Ignored on iOS, Android, and the web.
    ///
    /// When `false` on desktop, selects `PresentMode::AutoNoVsync` (resolving `Immediate`, then
    /// `Mailbox`, then `Fifo` per surface capabilities; on macOS, disables
    /// `CAMetalLayer.displaySyncEnabled` while `CVDisplayLink` continues to pace submissions).
    /// Tearing is allowed with vsync disabled, so vsync stays `true` by default.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("hud", (480.0, 120.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .vsync(false);
    /// ```
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = enabled;
        self
    }
    /// Controls when this key-taking native overlay drains queued keyboard input
    /// ([`KeyboardDispatch`](crate::KeyboardDispatch)), like
    /// [`App::keyboard_dispatch`](crate::App::keyboard_dispatch).
    ///
    /// Defaults to [`KeyboardDispatch::Batched`](crate::KeyboardDispatch::Batched). Ignored for
    /// overlays with [`KeyPolicy::None`](crate::KeyPolicy::None) and on web, iOS, and headless
    /// hosts.
    ///
    /// ```no_run
    /// use rune::{KeyPolicy, KeyboardDispatch, OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("palette", (420.0, 280.0), |_: &(), _| el())
    ///     .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() })
    ///     .keyboard_dispatch(KeyboardDispatch::Immediate);
    /// ```
    pub fn keyboard_dispatch(mut self, mode: crate::KeyboardDispatch) -> Self {
        self.keyboard_dispatch = mode;
        self
    }
    /// Controls when this input-taking native overlay drains queued pointer button presses
    /// and releases ([`PointerDispatch`](crate::PointerDispatch)), like
    /// [`App::pointer_dispatch`](crate::App::pointer_dispatch).
    ///
    /// Defaults to [`PointerDispatch::Batched`](crate::PointerDispatch::Batched). Ignored for
    /// native input on overlays with [`OverlayInput::None`](crate::OverlayInput::None) and on
    /// web, iOS, and headless hosts.
    ///
    /// ```no_run
    /// use rune::{OverlayInput, OverlayOptions, OverlaySpec, PointerDispatch, el};
    ///
    /// let _overlay = OverlaySpec::new("palette", (420.0, 280.0), |_: &(), _| el())
    ///     .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
    ///     .pointer_dispatch(PointerDispatch::Immediate);
    /// ```
    pub fn pointer_dispatch(mut self, mode: crate::PointerDispatch) -> Self {
        self.pointer_dispatch = mode;
        self
    }
    /// Selects which rendering backend presents this overlay (defaults to
    /// [`RendererKind::Gpu`](crate::RendererKind::Gpu)).
    ///
    /// On Windows, [`RendererKind::Cpu`](crate::RendererKind::Cpu) keeps a transparent overlay on
    /// Rune's CPU painter (`CpuPainter`) for its whole lifetime and presents premultiplied BGRA
    /// frames through a documented Win32 layered window (`UpdateLayeredWindowIndirect` with
    /// `ULW_ALPHA`), creating no GPU device, swap chain, or `wgpu::Surface`. On macOS, Linux, iOS,
    /// and web in this step, `RendererKind::Cpu` is ignored cleanly (the overlay stays on GPU and
    /// [`Cx::renderer_kind`](crate::Cx::renderer_kind) reports `RendererKind::Gpu`); macOS has no
    /// CPU painter, and Linux transparent CPU overlays (`wl_shm` ARGB8888 / 32-bit ARGB X11) are a
    /// planned follow-up on this same builder.
    ///
    /// Trade-offs and limits on Windows CPU overlays:
    /// - **Frame pacing**: layered windows have no DXGI swap chain or hardware vsync queue; frames
    ///   are paced with `DwmGetCompositionTimingInfo` and the monitor refresh rate, which can show
    ///   minor cadence drift (~4–5% measured at 165 Hz). Keep continuously animating 120–165 Hz
    ///   overlays on [`RendererKind::Gpu`](crate::RendererKind::Gpu).
    /// - **GPU-only features**: [`WindowBackdrop`](crate::WindowBackdrop) reports
    ///   `WindowBackdrop::None` (`Cx::window_backdrop_supported` returns `false`),
    ///   [`El::system_material`](crate::El::system_material) draws its fallback fill (even with the
    ///   `windows-system-material` feature enabled, because CPU overlays have no DirectComposition
    ///   swap chain; query [`Cx::renderer_kind`](crate::Cx::renderer_kind) to detect CPU mode),
    ///   [`Self::compositor`] overrides `RendererKind::Cpu` back to GPU, and `NativeSurface`,
    ///   `El::blur`, non-90° `El::rotate`, nested `El::backdrop_blur`, and `FontSmoothing::Slug`
    ///   require the GPU (degradable modifiers paint without the GPU-only effect; non-degradable
    ///   features hold the previous frame or fail frame 1 cleanly). Query
    ///   [`Cx::renderer_kind`](crate::Cx::renderer_kind) inside the view to adapt.
    /// - **Hit-testing**: under `ULW_ALPHA`, Win32 treats pixels with `alpha == 0` as click-through
    ///   before `WM_NCHITTEST`; an invisible hit target needs `alpha >= 1/255`.
    /// - **Verification status**: live Windows desktop presentation has not yet been watched by the
    ///   team.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, RendererKind, el};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (320.0, 220.0), |_: &(), cx| {
    ///     let card = if cx.renderer_kind().is_cpu() { el().w_full().h_full() } else { el().w_full().h_full().blur(8.0) };
    ///     card
    /// }).options(OverlayOptions::default()).renderer(RendererKind::Cpu);
    /// ```
    pub fn renderer(mut self, kind: crate::RendererKind) -> Self {
        self.renderer = kind;
        self
    }
    /// Registers a Wayland layer-shell outside-press catcher with its own compositor `namespace`
    /// and `on_press` callback, activated via [`OverlayHandle::set_outside`](crate::OverlayHandle::set_outside).
    ///
    /// `on_press` runs on the event thread when a press begins on the catcher outside its holes
    /// and releases there cleanly (a single-finger tap reports `PointerButton::Primary`).
    /// Compiles on every platform; where [`OverlayCapabilities::outside`] is not `Supported`,
    /// `set_outside` does nothing.
    pub fn outside(
        mut self,
        namespace: impl Into<String>,
        on_press: fn(&mut T, crate::PointerButton, &mut crate::Tx),
    ) -> Self {
        self.outside_namespace = Some(namespace.into());
        self.on_outside_press = Some(on_press);
        self
    }
}

impl<T: 'static> OverlaySpec<T> {
    pub fn new(name: &'static str, size: (f32, f32), view: fn(&T, &mut Cx<T>) -> El) -> Self {
        Self { name, size, edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 0.0, interactive: false, view }
    }

    pub fn options(self, options: OverlayOptions) -> ConfiguredOverlay<T> {
        ConfiguredOverlay {
            spec: self, options, on_key: None, on_created: None, on_availability: None, poll: None, compositor: None,
            setup: None, runtime: crate::app::RuntimeConfig::default(), font_smoothing: None, wheel_glide: None,
            wheel_curve: None, wheel_line: None, macos_level: None,
            macos_color_space: crate::MacColorSpace::Srgb, window_backdrop: crate::WindowBackdrop::None,
            frame_latency: None, wide_color: false, vsync: true, keyboard_dispatch: crate::KeyboardDispatch::Batched, pointer_dispatch: crate::PointerDispatch::Batched, on_materials: None, animate_reveal: false, release_after: None,
            renderer: crate::RendererKind::Gpu, sizing: crate::ContentSizing::Fixed, min_size: None, max_size: None,
            outside_namespace: None, on_outside_press: None,
            wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig::default(),
            wayland_surface: WaylandSurface::Layer,
        }
    }
}

impl<T: 'static> From<OverlaySpec<T>> for ConfiguredOverlay<T> {
    fn from(spec: OverlaySpec<T>) -> Self { spec.options(OverlayOptions::default()) }
}

/// Native capability, distinct from whether an overlay could be created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlaySupport {
    #[default]
    Unknown,
    Supported,
    /// The OS accepted a capture-exclusion request; capture clients may still need a filter.
    Requested,
    Unsupported,
    Failed,
}

/// What the overlay's backend can do. `Unsupported` in `placement`, `always_on_top` or
/// `click_through` marks a degraded backing, such as the plain Wayland toplevel an overlay
/// falls back to without layer-shell or XWayland (GNOME), so an app can adapt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayCapabilities {
    pub capture_exclusion: OverlaySupport,
    pub nonactivating_keys: OverlaySupport,
    pub global_pointer: OverlaySupport,
    /// The overlay goes where its edge, rect or display target says. A Wayland toplevel can't
    /// position itself: the compositor places it.
    pub placement: OverlaySupport,
    /// The overlay stays above other windows. A Wayland toplevel stacks like any window.
    pub always_on_top: OverlaySupport,
    /// Clicks outside `OverlayInput::Regions` hit regions reach what's under the overlay. A
    /// Wayland toplevel takes no input at all under `OverlayInput::None`, but under `Regions`
    /// its whole surface takes clicks.
    pub click_through: OverlaySupport,
    /// Whether the overlay can inhibit idle while shown (`zwp_idle_inhibit_manager_v1` on Wayland
    /// layer-shell). `Unknown` until a surface exists; reading it binds nothing.
    pub idle_inhibit: OverlaySupport,
    /// Whether this overlay can host a Wayland layer-shell outside-press catcher
    /// (`ConfiguredOverlay::outside` + `OverlayHandle::set_outside`). `Supported` only for a
    /// Wayland layer-shell overlay built with `outside` when the compositor advertises
    /// `wp_viewporter` and either `wp_single_pixel_buffer_manager_v1` or `wl_shm` (probed on
    /// connect without binding); `Unsupported` elsewhere.
    pub outside: OverlaySupport,
}

impl OverlayCapabilities {
    /// A backend that places, stacks and passes clicks through as asked (every one but the
    /// Wayland toplevel fallback), with what else it reports.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) const fn placed(capture_exclusion: OverlaySupport, nonactivating_keys: OverlaySupport, global_pointer: OverlaySupport) -> Self {
        let s = OverlaySupport::Supported;
        OverlayCapabilities { capture_exclusion, nonactivating_keys, global_pointer, placement: s, always_on_top: s, click_through: s, idle_inhibit: OverlaySupport::Unsupported, outside: OverlaySupport::Unsupported }
    }
}

/// Clamps an overlay of logical `size` anchored at `pointer` + `offset` inside logical `area`.
/// Falls back to centering inside `area` when `pointer` is absent or non-finite.
pub(crate) fn clamp_at_pointer(size: (f32, f32), offset: (f32, f32), pointer: Option<(f32, f32)>, area: (f32, f32)) -> (f32, f32) {
    let w = if size.0.is_finite() { size.0.max(1.0) } else { 1.0 };
    let h = if size.1.is_finite() { size.1.max(1.0) } else { 1.0 };
    let aw = if area.0.is_finite() && area.0 > 0.0 { area.0 } else { 0.0 };
    let ah = if area.1.is_finite() && area.1 > 0.0 { area.1 } else { 0.0 };
    let max_x = (aw - w).max(0.0);
    let max_y = (ah - h).max(0.0);
    match pointer {
        Some((px, py)) if px.is_finite() && py.is_finite() => {
            let dx = if offset.0.is_finite() { offset.0 } else { 0.0 };
            let dy = if offset.1.is_finite() { offset.1 } else { 0.0 };
            ((px + dx).clamp(0.0, max_x), (py + dy).clamp(0.0, max_y))
        }
        _ => (max_x / 2.0, max_y / 2.0),
    }
}

/// Bounds in logical points, local to a display, using `pointer` (in the same local logical space)
/// for `OverlayPlacement::AtPointer`.
pub(crate) fn local_rect_with_pointer(at: crate::overlay::Placement, placement: Option<OverlayPlacement>, area: (f32, f32), pointer: Option<(f32, f32)>) -> [f32; 4] {
    let (edge, margin, align, inset) = match placement {
        Some(OverlayPlacement::FullScreen) => return [0.0, 0.0, area.0, area.1],
        Some(OverlayPlacement::Rect { x, y, width, height }) => return [x, y, width.max(1.0), height.max(1.0)],
        Some(OverlayPlacement::AtPointer { offset }) => {
            let (w, h) = (at.size.0.max(1.0), at.size.1.max(1.0));
            let (x, y) = clamp_at_pointer((w, h), offset, pointer, area);
            return [x, y, w, h];
        }
        Some(OverlayPlacement::Edge { edge, margin, align, inset }) => (edge, margin, align, inset),
        None => (at.edge, at.margin, at.align, at.inset),
    };
    let (w, h) = (at.size.0.max(1.0), at.size.1.max(1.0));
    let (x, y) = match edge {
        ScreenEdge::Top => (
            match align { Align::Start => inset, Align::Center => (area.0 - w) / 2.0, Align::End => area.0 - w - inset },
            margin,
        ),
        ScreenEdge::Bottom => (
            match align { Align::Start => inset, Align::Center => (area.0 - w) / 2.0, Align::End => area.0 - w - inset },
            area.1 - h - margin,
        ),
        ScreenEdge::Left => (
            margin,
            match align { Align::Start => inset, Align::Center => (area.1 - h) / 2.0, Align::End => area.1 - h - inset },
        ),
        ScreenEdge::Right => (
            area.0 - w - margin,
            match align { Align::Start => inset, Align::Center => (area.1 - h) / 2.0, Align::End => area.1 - h - inset },
        ),
    };
    [x, y, w, h]
}

/// Bounds in logical points, local to a display. Also shared by native placement tests.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn local_rect(at: crate::overlay::Placement, placement: Option<OverlayPlacement>, area: (f32, f32)) -> [f32; 4] {
    local_rect_with_pointer(at, placement, area, None)
}

pub(crate) fn contains(rect: [f32; 4], x: f32, y: f32) -> bool {
    x >= rect[0] && y >= rect[1] && x < rect[2] && y < rect[3]
}

/// Bounds and pointer share one native coordinate space. Never rescale desktop origins.
pub(crate) fn choose_display(bounds: &[[f64; 4]], primary: Option<usize>, requested: Option<usize>, pointer: Option<(f64, f64)>) -> Option<usize> {
    requested.filter(|i| *i < bounds.len()).or_else(|| pointer.and_then(|(x, y)| {
        bounds.iter().position(|r| x >= r[0] && y >= r[1] && x < r[2] && y < r[3])
    })).or(primary.filter(|i| *i < bounds.len())).or_else(|| (!bounds.is_empty()).then_some(0))
}

/// The scale of the display holding most of `frame` (`[x, y, w, h]`), as AppKit picks a
/// window's backing scale; `None` when it's on none. `displays` are `(frame, scale)` in the
/// same space.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn scale_under(frame: [f64; 4], displays: &[([f64; 4], f64)]) -> Option<f64> {
    let overlap = |d: [f64; 4]| {
        let w = (frame[0] + frame[2]).min(d[0] + d[2]) - frame[0].max(d[0]);
        let h = (frame[1] + frame[3]).min(d[1] + d[3]) - frame[1].max(d[1]);
        w.max(0.0) * h.max(0.0)
    };
    displays.iter().map(|&(d, scale)| (overlap(d), scale)).filter(|(area, _)| *area > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, scale)| scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_takes_the_scale_of_the_display_holding_most_of_it() {
        // A 2x laptop with a 1x monitor to its right, in one global space.
        let displays = [([0.0, 0.0, 1512.0, 982.0], 2.0), ([1512.0, 0.0, 1920.0, 1080.0], 1.0)];
        assert_eq!(scale_under([100.0, 100.0, 400.0, 300.0], &displays), Some(2.0));
        assert_eq!(scale_under([1400.0, 100.0, 400.0, 300.0], &displays), Some(1.0), "mostly on the monitor");
        assert_eq!(scale_under([1400.0, 100.0, 200.0, 300.0], &displays), Some(2.0), "mostly on the laptop");
        assert_eq!(scale_under([-900.0, 0.0, 400.0, 300.0], &displays), None, "on no display");
    }

    #[test]
    fn display_selection_handles_negative_origins_shared_edges_and_disconnects() {
        // Native pixels, so a 2x display can have a larger rectangle than the primary.
        let bounds = [[-3840.0, -200.0, 0.0, 1960.0], [0.0, 0.0, 1920.0, 1080.0]];
        assert_eq!(choose_display(&bounds, Some(1), None, Some((-100.0, 0.0))), Some(0));
        assert_eq!(choose_display(&bounds, Some(1), None, Some((0.0, 0.0))), Some(1));
        assert_eq!(choose_display(&bounds, Some(1), Some(0), None), Some(0));
        assert_eq!(choose_display(&bounds, Some(1), Some(4), None), Some(1));
        assert_eq!(choose_display(&bounds, None, None, None), Some(0));
        assert_eq!(choose_display(&[], None, None, None), None);
    }

    #[test]
    fn edge_and_rect_use_display_local_points() {
        let at = crate::overlay::Placement { size: (300.0, 80.0), edge: ScreenEdge::Bottom, margin: 24.0, align: Align::End, inset: 12.0 };
        assert_eq!(local_rect(at, None, (960.0, 540.0)), [648.0, 436.0, 300.0, 80.0]);
        assert_eq!(local_rect(at, Some(OverlayPlacement::FullScreen), (960.0, 540.0)), [0.0, 0.0, 960.0, 540.0]);
        assert_eq!(local_rect(at, Some(OverlayPlacement::Rect { x: -10.0, y: 20.0, width: 100.0, height: 50.0 }), (960.0, 540.0)), [-10.0, 20.0, 100.0, 50.0]);
        // A 2x display left of primary: scale local offsets, never the desktop origin.
        let r = local_rect(at, None, (960.0, 540.0));
        assert_eq!((-1920 + (r[0] * 2.0) as i32, -100 + (r[1] * 2.0) as i32), (-624, 772));
    }
}
