//! Secondary native windows that share an existing app's state `S`.

use super::{MacWindowOptions, OpenAs, ResizeAnchor, ResizeEdges, TransientSpec, WindowOptions, WindowPlacement, WindowsWindowOptions};
use crate::{Chrome, CloseResponse, ColorScheme, Cx, El, FontSmoothing, Ime, KeyEvent, Mods, Titlebar, Tx, WindowBackdrop, WindowHandle};

/// Description of a secondary native window that renders and mutates an existing app's shared
/// state `S` with its own view function, retained tree, focus, clocks, and accessibility tree.
///
/// Register at startup with [`App::shared_window`](crate::App::shared_window) or open while
/// running with [`Tx::open_shared_window`](crate::Tx::open_shared_window) or
/// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window).
///
/// Every window sharing `S` stays live-synced: mutating `S` from a handler, `poll`, or
/// [`AppHandle::update`](crate::AppHandle::update) in any window automatically marks every other
/// window sharing `S` dirty and wakes it for the next frame.
///
/// Closing a shared secondary window drops only that window (and its retained tree, focus, and
/// surface) without dropping `S` or closing the primary window, so the same key can be opened
/// again later. Opt into hide-on-close with [`Self::keep_running`] when you want
/// [`WindowHandle::open`] to re-show the same retained tree instead.
pub struct SharedWindowSpec<S: 'static> {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) size: (f32, f32),
    pub(crate) min_size: Option<(f32, f32)>,
    pub(crate) view: fn(&S, &mut Cx<S>) -> El,
    pub(crate) poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    pub(crate) on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_key_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_key_up_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_mods: Option<fn(&mut S, Mods, &mut Tx)>,
    pub(crate) on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_landed: Option<std::sync::Arc<dyn Fn(&mut S, crate::FrameLanded, &mut Tx) + Send + Sync>>,
    pub(crate) on_ime: Option<fn(&mut S, &Ime, &mut Tx) -> bool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    pub(crate) on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    pub(crate) on_close: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(crate) options: WindowOptions,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) placement: crate::window::placement::AppPlacement<S>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) on_edr_headroom: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) open_as: OpenAs,
    pub(crate) macos_window: MacWindowOptions,
    pub(crate) windows_window: WindowsWindowOptions,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) resize_edges: ResizeEdges,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) transient: TransientSpec,
    pub(crate) chrome: Chrome,
    pub(crate) titlebar: Option<Titlebar>,
    pub(crate) color_scheme: ColorScheme,
    pub(crate) window_backdrop: WindowBackdrop,
    pub(crate) srgb_blend: Option<bool>,
    pub(crate) font_smoothing: Option<FontSmoothing>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) vsync: Option<bool>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ambient_period: Option<Option<std::time::Duration>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) unfocused_period: Option<Option<std::time::Duration>>,
    pub(crate) resize_anchor: ResizeAnchor,
    pub(crate) aspect_ratio: Option<(f32, f32)>,
    pub(crate) fit_content_height: bool,
    pub(crate) open_inactive: bool,
    pub(crate) keep_running: bool,
    #[allow(clippy::type_complexity)]
    pub(crate) on_created: Option<Box<dyn FnOnce(WindowHandle) + Send>>,
    #[allow(clippy::type_complexity)]
    pub(crate) on_ready: Option<Box<dyn FnMut(&WindowHandle) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_encoded: Option<Box<dyn FnMut(&crate::FrameEncoded) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_presented: Option<Box<dyn FnMut(&crate::FramePresented) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_drawn: Option<Box<dyn FnMut(&crate::Runtime<S>) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_stage: Option<(Option<crate::FrameGate>, Box<dyn FnMut(&crate::FrameStageEvent) + Send>)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) on_frame_observation: Option<(crate::FrameGate, Box<dyn FnMut(crate::FrameObservation<'_>) + Send>)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) compositor: Option<Box<dyn crate::compose::Compositor<S> + Send>>,
}

impl<S: 'static> SharedWindowSpec<S> {
    /// Creates a shared secondary window keyed by `key` with `title`, initial logical `size`,
    /// and view function `view`.
    pub fn new(
        key: impl Into<String>,
        title: impl Into<String>,
        size: (f32, f32),
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            size,
            min_size: None,
            view,
            poll: None,
            on_key: None,
            on_key_capture: None,
            on_key_up_capture: None,
            on_focus: None,
            on_mods: None,
            on_visibility: None,
            on_frame_landed: None,
            on_ime: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_window_event: None,
            on_close_request: None,
            on_open_failed: None,
            on_close: None,
            on_active_trim: None,
            options: WindowOptions::default(),
            placement: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            on_edr_headroom: None,
            open_as: OpenAs::Normal,
            macos_window: MacWindowOptions::default(),
            windows_window: WindowsWindowOptions::default(),
            resize_edges: ResizeEdges::Auto,
            transient: TransientSpec::default(),
            chrome: Chrome::DEFAULT,
            titlebar: None,
            color_scheme: ColorScheme::System,
            window_backdrop: WindowBackdrop::None,
            srgb_blend: None,
            font_smoothing: None,
            vsync: None,
            ambient_period: None,
            unfocused_period: None,
            resize_anchor: ResizeAnchor::TopLeft,
            aspect_ratio: None,
            fit_content_height: false,
            open_inactive: false,
            keep_running: false,
            on_created: None,
            on_ready: None,
            on_frame_encoded: None,
            on_frame_presented: None,
            on_frame_drawn: None,
            on_frame_stage: None,
            on_frame_observation: None,
            compositor: None,
        }
    }

    /// This window's unique key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Replaces this window's initial title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Replaces this window's initial logical content size.
    pub fn size(mut self, size: (f32, f32)) -> Self {
        self.size = size;
        self
    }

    /// Sets this window's logical minimum content size.
    pub fn min_size(mut self, size: (f32, f32)) -> Self {
        self.min_size = Some(size);
        self
    }

    /// Replaces this window's portable and platform options (including presets such as
    /// `WindowOptions::launcher_panel()`), preserving prior `resize_edges` and `transient_for` /
    /// `modal` settings unless `options` sets them explicitly.
    pub fn options(mut self, options: WindowOptions) -> Self {
        options.apply_to(
            &mut self.options,
            &mut self.macos_window,
            &mut self.windows_window,
            &mut self.resize_edges,
            &mut self.transient,
        );
        self.placement.override_from_options(&self.options);
        self
    }

    /// AppKit native window policy, like [`App::macos_window`](crate::App::macos_window).
    /// Retained across native recreation and ignored on other platforms.
    pub fn macos_window(mut self, options: MacWindowOptions) -> Self {
        self.macos_window = options;
        self
    }

    /// Reopens this window at a previously saved [`WindowPlacement`] (from
    /// [`Self::on_placement`] or [`WindowHandle::placement`](crate::WindowHandle::placement)),
    /// like [`WindowSpec::window_placement`](crate::WindowSpec::window_placement).
    ///
    /// Uses each platform's unambiguous desktop coordinate space: logical points
    /// (`position / scale`, `content_size / scale`) on macOS, physical desktop pixels
    /// (preferring `restore` when saved while maximized or minimized) on Windows and X11, and
    /// logical size on Wayland (where position is compositor-owned). Restores `maximized` and
    /// `full_screen` state; `minimized` is ignored so the window opens visible.
    pub fn window_placement(mut self, placement: WindowPlacement) -> Self {
        self.options.position = None;
        if crate::window::placement::placement_has_size(&placement) {
            self.options.physical_size = None;
        }
        self.placement.logical_position = None;
        self.placement.initial_placement = Some(placement);
        self.placement.centered = false;
        self.open_as = OpenAs::Normal
            .maximized(placement.maximized)
            .full_screen(placement.full_screen);
        self
    }

    /// Hears this window's placement whenever it moves, resizes, changes scale, or enters or
    /// leaves maximized, minimized, or full-screen state, like
    /// [`WindowSpec::on_placement`](crate::WindowSpec::on_placement).
    ///
    /// Events are coalesced once per event-loop idle turn and deduplicated against the last
    /// placement delivered. The handler can identify which shared window moved from
    /// [`Tx::window_key`](crate::Tx::window_key). Return whether state the view reads changed
    /// (normally `false` when saving placement, so dragging causes zero redraws while still
    /// scheduling any `Tx::wake_after` debounce timer).
    ///
    /// Native windows only: Wayland, headless tooling, and the web never call it.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_placement(mut self, f: fn(&mut S, WindowPlacement, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.placement.on_placement = Some(f);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }

    /// Hears when this shared window's display Extended Dynamic Range (EDR) headroom changes,
    /// at most once per drawn frame while ramping, like
    /// [`App::on_edr_headroom`](crate::App::on_edr_headroom).
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_edr_headroom(mut self, f: fn(&mut S, crate::EdrHeadroom, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.on_edr_headroom = Some(f);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }

    /// Sets this window's initial outer position in logical desktop points, like
    /// [`WindowSpec::logical_position`](crate::WindowSpec::logical_position).
    pub fn logical_position(mut self, position: (f64, f64)) -> Self {
        self.options.position = None;
        self.placement.logical_position = Some(position);
        self.placement.centered = false;
        self
    }

    /// Opens this window centred on its screen without an initial jump, like
    /// [`WindowSpec::centered`](crate::WindowSpec::centered).
    pub fn centered(mut self) -> Self {
        self.options.position = None;
        self.placement.logical_position = None;
        self.placement.centered = true;
        self
    }

    /// Configures this window's frame chrome, like [`App::chrome`](crate::App::chrome).
    pub fn chrome(mut self, chrome: Chrome) -> Self {
        self.chrome = chrome;
        self
    }

    /// Configures a custom titlebar for this window, like [`App::titlebar`](crate::App::titlebar).
    pub fn titlebar(mut self, titlebar: Titlebar) -> Self {
        self.titlebar = Some(titlebar);
        self
    }

    /// Overrides the light/dark appearance for this window.
    pub fn color_scheme(mut self, scheme: ColorScheme) -> Self {
        self.color_scheme = scheme;
        self
    }

    /// Sets the whole-window system backdrop material for this window.
    pub fn window_backdrop(mut self, backdrop: WindowBackdrop) -> Self {
        self.window_backdrop = backdrop;
        self
    }

    /// Overrides sRGB vs linear blending for this window (defaults to the primary app's setting).
    pub fn srgb_blend(mut self, enabled: bool) -> Self {
        self.srgb_blend = Some(enabled);
        self
    }

    /// Overrides font smoothing for this window (defaults to the primary app's setting).
    pub fn font_smoothing(mut self, mode: FontSmoothing) -> Self {
        self.font_smoothing = Some(mode);
        self
    }

    /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD), like
    /// [`App::vsync`](crate::App::vsync) (defaults to the primary app's setting). Ignored on
    /// iOS, Android, and the web.
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = Some(enabled);
        self
    }

    /// Caps frame pacing (Hz) for motion no recent user input is steering in this window
    /// (defaults to the primary app's [`App::ambient_fps`](crate::App::ambient_fps); positive
    /// finite values clamp to `>= 1.0` Hz, and zero, negative, or non-finite values override an
    /// inherited cap back to the uncapped display rate).
    ///
    /// Enforced on macOS (`DisplayLink`), Windows, and Linux/BSD windows; ignored on web,
    /// overlays, mobile, and headless runs.
    pub fn ambient_fps(mut self, fps: f32) -> Self {
        self.ambient_period = Some(crate::app::ambient_period_from_fps(fps));
        self
    }

    /// Caps frame pacing (Hz) for unsteered motion while this window is visible but unfocused
    /// (defaults to the primary app's [`App::unfocused_fps`](crate::App::unfocused_fps);
    /// positive finite values clamp to `>= 1.0` Hz, and zero, negative, or non-finite values
    /// override an inherited cap to clear the extra unfocused cap).
    ///
    /// Keeps streaming updates live on secondary displays without pausing them; live input over
    /// the unfocused window lifts the cap immediately. Composes monotonically with `ambient_fps`,
    /// macOS Low Power Mode, and thermal pressure (lowest rate wins). Enforced on macOS
    /// (`DisplayLink`), Windows, and Linux/BSD windows.
    pub fn unfocused_fps(mut self, fps: f32) -> Self {
        self.unfocused_period = Some(crate::app::ambient_period_from_fps(fps));
        self
    }

    /// Sets the anchor kept fixed during programmatic resizes.
    pub fn resize_anchor(mut self, anchor: ResizeAnchor) -> Self {
        self.resize_anchor = anchor;
        self
    }

    /// Locks the content aspect ratio during user and programmatic resizes.
    pub fn aspect_ratio(mut self, ratio: (f32, f32)) -> Self {
        self.aspect_ratio = Some(ratio);
        self
    }

    /// Sizes the window's height to fit its root content, like
    /// [`App::fit_content_height`](crate::App::fit_content_height).
    pub fn fit_content_height(mut self) -> Self {
        self.fit_content_height = true;
        self
    }

    /// Leaves foreground focus where it is when this window first opens.
    pub fn open_inactive(mut self) -> Self {
        self.open_inactive = true;
        self
    }

    /// Closing this window hides it instead of dropping it so [`WindowHandle::open`] can
    /// re-show the same retained tree. It still never keeps the app running alone.
    pub fn keep_running(mut self) -> Self {
        self.keep_running = true;
        self
    }

    /// Optional per-frame poll callback for this window. Returning `true` rebuilds every window
    /// sharing `S`.
    pub fn poll(mut self, f: fn(&mut S, f64, &mut Tx) -> bool) -> Self {
        self.poll = Some(f);
        self
    }

    /// Handles keys not consumed by the focused control in this window.
    pub fn on_key(mut self, f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.on_key = Some(f);
        self
    }

    /// Intercepts keys before the focused control in this window.
    pub fn on_key_capture(mut self, f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.on_key_capture = Some(f);
        self
    }

    /// Observes or intercepts key releases in this window before element dispatch, regardless of
    /// active modal scope.
    pub fn on_key_up_capture(mut self, f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.on_key_up_capture = Some(f);
        self
    }

    /// Runs on focus transitions of this window.
    pub fn on_focus(mut self, f: fn(&mut S, bool, &mut Tx)) -> Self {
        self.on_focus = Some(f);
        self
    }

    /// Runs when modifier keys change while this window has focus.
    pub fn on_mods(mut self, f: fn(&mut S, Mods, &mut Tx)) -> Self {
        self.on_mods = Some(f);
        self
    }

    /// Runs when this window becomes visible or hidden/occluded.
    pub fn on_visibility(mut self, f: fn(&mut S, bool, &mut Tx)) -> Self {
        self.on_visibility = Some(f);
        self
    }

    /// Called once when a programmatic window frame request settles (or is superseded mid-flight)
    /// on this shared secondary window, like [`App::on_frame_landed`](crate::App::on_frame_landed).
    pub fn on_frame_landed(
        mut self,
        f: impl Fn(&mut S, crate::FrameLanded, &mut Tx) + Send + Sync + 'static,
    ) -> Self {
        self.on_frame_landed = Some(std::sync::Arc::new(f));
        self
    }

    /// Handles IME events for a custom editor in this window.
    pub fn on_ime(mut self, f: fn(&mut S, &Ime, &mut Tx) -> bool) -> Self {
        self.on_ime = Some(f);
        self
    }

    /// Intercepts native window events on this shared window before Rune's widget input pipeline,
    /// using host-neutral [`WindowEvent`](crate::WindowEvent) values, like
    /// [`App::on_window_event`](crate::App::on_window_event).
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_window_event(mut self, f: fn(&mut S, &crate::WindowEvent, &mut Tx) -> bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.on_window_event = Some(f);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = f;
        self
    }

    /// Intercepts user-initiated close requests on this window.
    pub fn on_close_request(mut self, f: fn(&mut S, &mut Tx) -> CloseResponse) -> Self {
        self.on_close_request = Some(f);
        self
    }

    /// Runs once with the failure reason when initial native creation fails and the host finishes,
    /// immediately before [`Self::on_close`]. [`Self::on_ready`] never runs.
    pub fn on_open_failed(mut self, f: fn(&mut S, &str, &mut Tx)) -> Self {
        self.on_open_failed = Some(f);
        self
    }

    /// Runs when this window closes, and once after [`Self::on_open_failed`] when initial native
    /// creation fails and the host finishes.
    pub fn on_close(mut self, f: fn(&mut S, &mut Tx)) -> Self {
        self.on_close = Some(f);
        self
    }

    /// Runs periodically while this shared window draws continuously without resting, like
    /// [`App::on_active_trim`](crate::App::on_active_trim).
    ///
    /// Defaults to unset (`None`) so secondary windows sharing `S` do not redundantly sweep
    /// application-wide caches unless explicitly opted in; when multiple shared windows register
    /// this hook, deduplicate shared-cache work inside the callback. `SharedWindowSpec` has no
    /// `on_rest` callback of its own (register full rest cleanup on the primary
    /// [`App::on_rest`](crate::App::on_rest) if needed). Calling again replaces any earlier hook;
    /// call [`Self::clear_on_active_trim`] to remove it.
    pub fn on_active_trim(mut self, f: fn(&mut S, &mut Tx) -> bool) -> Self {
        self.on_active_trim = Some(f);
        self
    }

    /// Removes any [`Self::on_active_trim`] callback previously registered on this shared window.
    pub fn clear_on_active_trim(mut self) -> Self {
        self.on_active_trim = None;
        self
    }

    /// Runs on the UI thread after native window creation. Not called in headless runs.
    pub fn on_created(mut self, f: impl FnOnce(WindowHandle) + Send + 'static) -> Self {
        self.on_created = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread at the first `AboutToWait` after this window's first frame is
    /// submitted (not when the first pixels reach the display; use
    /// [`Tx::after_presented`](crate::Tx::after_presented) or
    /// [`Self::on_frame_presented`] for display confirmation).
    pub fn on_ready(mut self, f: impl FnMut(&WindowHandle) + Send + 'static) -> Self {
        self.on_ready = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each frame of this window, like
    /// [`App::on_frame_encoded`](crate::App::on_frame_encoded).
    pub fn on_frame_encoded(mut self, f: impl FnMut(&crate::FrameEncoded) + Send + 'static) -> Self {
        self.on_frame_encoded = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread once each drawn frame of this window reaches the screen, like
    /// [`App::on_frame_presented`](crate::App::on_frame_presented).
    pub fn on_frame_presented(
        mut self,
        f: impl FnMut(&crate::FramePresented) + Send + 'static,
    ) -> Self {
        self.on_frame_presented = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each drawn frame of this window with its runtime
    /// (`Runtime::window_key` identifies this window), like
    /// [`App::on_frame_drawn`](crate::App::on_frame_drawn).
    pub fn on_frame_drawn(mut self, f: impl FnMut(&crate::Runtime<S>) + Send + 'static) -> Self {
        self.on_frame_drawn = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread at each CPU wall-time frame, runtime, glyph/atlas, and text stage
    /// boundary of this window, like [`App::on_frame_stage`](crate::App::on_frame_stage).
    pub fn on_frame_stage(
        mut self,
        f: impl FnMut(&crate::FrameStageEvent) + Send + 'static,
    ) -> Self {
        self.on_frame_stage = Some((None, Box::new(f)));
        self
    }

    /// Runs on the UI thread at each stage boundary of this window when `gate` is enabled at
    /// scope entry, like [`App::on_frame_stage_when`](crate::App::on_frame_stage_when).
    pub fn on_frame_stage_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(&crate::FrameStageEvent) + Send + 'static,
    ) -> Self {
        self.on_frame_stage = Some((Some(gate), Box::new(f)));
        self
    }

    /// Runs on the UI thread for both stage boundaries and finished frame reports of this window
    /// when `gate` is enabled at redraw entry, like
    /// [`App::on_frame_observation_when`](crate::App::on_frame_observation_when).
    pub fn on_frame_observation_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(crate::FrameObservation<'_>) + Send + 'static,
    ) -> Self {
        self.on_frame_observation = Some((gate, Box::new(f)));
        self
    }

    /// Draws every frame of this shared window (and headless / virtual-desktop renders) through
    /// `compositor` instead of Rune's default pass, sharing the app's `wgpu` device when its
    /// requested [`Compositor::features`](crate::Compositor::features) and surface alpha mode are
    /// satisfied (see [`compose`](crate::compose)).
    ///
    /// Closing an ephemeral shared window (without [`Self::keep_running`]) calls
    /// [`Compositor::release_gpu`](crate::Compositor::release_gpu) on this window's compositor and
    /// drops it without affecting the primary window's compositor or shared GPU device.
    ///
    /// Requires `Send` so [`SharedWindowSpec`] stays `Send` for
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window). On `wasm32`,
    /// shared native windows are unsupported.
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<S> + Send) -> Self {
        self.compositor = Some(Box::new(compositor));
        self
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_compositor(&mut self) -> Option<Box<dyn crate::compose::Compositor<S>>> {
        let comp: Box<dyn crate::compose::Compositor<S>> = self.compositor.take()?;
        Some(comp)
    }
}
