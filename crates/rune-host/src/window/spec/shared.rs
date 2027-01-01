//! Secondary native windows that share an existing app's state `S`.

use super::{LinuxWindowOptions, MacWindowOptions, OffscreenPlacement, OpenAs, ResizeAnchor, ResizeEdges, TransientSpec, WindowOptions, WindowPlacement, WindowsWindowOptions};
use crate::{CloseResponse, ColorScheme, Cx, El, FontSmoothing, Ime, KeyEvent, Mods, Titlebar, Tx, WindowBackdrop, WindowHandle};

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
/// [`WindowHandle::open`] to re-show the same retained tree instead. Secondary windows do not
/// keep the app running alone unless [`Self::keep_app_alive`] is set.
pub struct SharedWindowSpec<S: 'static> {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub min_size: Option<(f32, f32)>,
    #[doc(hidden)] pub view: fn(&S, &mut Cx<S>) -> El,
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key_up_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_mods: Option<fn(&mut S, Mods, &mut Tx)>,
    #[doc(hidden)] pub on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_network_change: Option<fn(&mut S, crate::NetworkStatus, &mut Tx)>,
    #[doc(hidden)] pub on_input_source_change: Option<fn(&mut S, crate::InputSource, &mut Tx)>,
    #[doc(hidden)] pub on_clock_change: Option<crate::clock::OnClockChange<S>>,
    #[doc(hidden)] pub on_popup_menu: Option<fn(&mut S, rune_el::popup_menu::PopupMenuRequest, &mut Tx)>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub shared_popup_sync: Option<crate::runtime::api::config::SharedPopupSync<S>>,
    #[doc(hidden)] pub on_field_menu: Option<fn(&mut S, rune_el::popup_menu::FieldMenuRequest, &mut Tx)>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_file_drag: Option<std::sync::Arc<dyn Fn(&mut S, bool, &mut Tx) + Send + Sync>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_landed: Option<std::sync::Arc<dyn Fn(&mut S, crate::FrameLanded, &mut Tx) + Send + Sync>>,
    #[doc(hidden)] pub on_ime: Option<fn(&mut S, &Ime, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_back_gesture: Option<fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub options: WindowOptions,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub placement: crate::window::placement::AppPlacement<S>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_edr_headroom: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub open_as: OpenAs,
    #[doc(hidden)] pub macos_window: MacWindowOptions,
    #[doc(hidden)] pub windows_window: WindowsWindowOptions,
    #[doc(hidden)] pub linux_window: LinuxWindowOptions,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub resize_edges: ResizeEdges,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub transient: TransientSpec,
    #[doc(hidden)] pub chrome: crate::app::Chrome,
    #[doc(hidden)] pub titlebar: Option<Titlebar>,
    #[doc(hidden)] pub color_scheme: Option<ColorScheme>,
    #[doc(hidden)] pub in_window_popup_menus: Option<bool>,
    #[doc(hidden)] pub modifier_keys: Option<bool>,
    #[doc(hidden)] pub tab_visits_controls: Option<bool>,
    #[doc(hidden)] pub wheel_glide: Option<bool>,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub window_backdrop: WindowBackdrop,
    #[doc(hidden)] pub srgb_blend: Option<bool>,
    #[doc(hidden)] pub font_smoothing: Option<FontSmoothing>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub vsync: Option<bool>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub retain_large_damage: Option<bool>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub ambient_period: Option<Option<std::time::Duration>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub unfocused_period: Option<Option<std::time::Duration>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub rest_after: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub prewarm_shaders: Option<Vec<crate::ShaderSpec>>,
    #[doc(hidden)] pub resize_anchor: ResizeAnchor,
    #[doc(hidden)] pub aspect_ratio: Option<(f32, f32)>,
    #[doc(hidden)] pub fit_content_height: bool,
    #[doc(hidden)] pub open_inactive: bool,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub keep_app_alive: bool,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_created: Option<Box<dyn FnOnce(WindowHandle) + Send>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_ready: Option<Box<dyn FnMut(&WindowHandle) + Send>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_window: Option<Box<dyn FnMut(&WindowHandle) + Send>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_window_released: Option<Box<dyn FnMut(&WindowHandle) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_encoded: Option<Box<dyn FnMut(&crate::FrameEncoded) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_presented: Option<Box<dyn FnMut(&crate::FramePresented) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_drawn: Option<Box<dyn FnMut(&crate::Runtime<S>) + Send>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_stage: Option<(Option<crate::FrameGate>, Box<dyn FnMut(&crate::FrameStageEvent) + Send>)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_frame_observation: Option<(crate::FrameGate, Box<dyn FnMut(crate::FrameObservation<'_>) + Send>)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub compositor: Option<Box<dyn crate::compose::Compositor<S> + Send>>,
}

macro_rules! spec_setters {
    (@set $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$f = $a; self } )*
    };
    (@bool $( $fn:ident ),* $(,)?) => {
        $( pub fn $fn(mut self, enabled: bool) -> Self { self.$fn = enabled; self } )*
    };
    (@opt $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$f = Some($a); self } )*
    };
    (@opt_hook $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident ; $hook:path; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { $hook(); self.$f = Some($a); self } )*
    };
    (@opt_plain $( $fn:ident : $T:ty ),* $(,)?) => {
        $( pub fn $fn(mut self, value: $T) -> Self { self.$fn = Some(value); self } )*
    };
    (@flag $( $(#[$m:meta])* $fn:ident => $f:ident; )*) => {
        $( $(#[$m])* pub fn $fn(mut self) -> Self { self.$f = true; self } )*
    };
    (@box $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$f = Some(Box::new($a)); self } )*
    };
    (@map $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident = $val:expr; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$f = $val; self } )*
    };
    (@amend $( $(#[$m:meta])* $fn:ident ($T:ty) => $f:ident; )*) => {
        $(
            $(#[$m])*
            pub fn $fn(mut self, amend: impl FnOnce($T) -> $T) -> Self {
                let extra = self.extra_mut();
                let prev = extra.$f.take().unwrap_or_default();
                extra.$f = Some(amend(prev));
                self
            }
        )*
    };
    (@native_opt $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $(
            $(#[$m])*
            #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
            pub fn $fn(mut self, $a: $T) -> Self {
                #[cfg(not(target_arch = "wasm32"))]
                { self.$($f).+ = Some($a); }
                #[cfg(target_arch = "wasm32")]
                let _ = $a;
                self
            }
        )*
    };
}
pub(super) use spec_setters;

impl<S: 'static> SharedWindowSpec<S> {
    /// Creates a shared secondary window keyed by `key` with `title`, initial logical `size`,
    /// and view function `view`.
    #[inline]
    pub fn new(key: impl Into<String>, title: impl Into<String>, size: (f32, f32), view: fn(&S, &mut Cx<S>) -> El) -> Self {
        Self::new_inner(key.into(), title.into(), size, view)
    }

    fn new_inner(
        key: String,
        title: String,
        size: (f32, f32),
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self {
            key, title, size, min_size: None, view,
            poll: None, on_key: None, on_key_capture: None, on_key_up_capture: None,
            on_focus: None, on_mods: None, on_visibility: None, on_network_change: None, on_input_source_change: None, on_clock_change: None,
            on_popup_menu: None,
            #[cfg(not(target_arch = "wasm32"))]
            shared_popup_sync: None,
            on_field_menu: None, on_file_drag: None, on_frame_landed: None, on_ime: None,
            on_back_gesture: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_window_event: None,
            on_close_request: None, on_open_failed: None, on_close: None, on_active_trim: None,
            options: WindowOptions::default(), placement: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            on_edr_headroom: None,
            open_as: OpenAs::Normal, macos_window: MacWindowOptions::default(),
            windows_window: WindowsWindowOptions::default(), linux_window: LinuxWindowOptions::default(),
            resize_edges: ResizeEdges::Auto,
            transient: TransientSpec::default(), chrome: crate::app::Chrome::DEFAULT, titlebar: None,
            color_scheme: None, in_window_popup_menus: None, modifier_keys: None, tab_visits_controls: None, wheel_glide: None,
            inhibit_shortcuts: false, window_backdrop: WindowBackdrop::None,
            srgb_blend: None, font_smoothing: None, vsync: None, present_mode: None, retain_large_damage: None, layer_cache_budget: None, ambient_period: None,
            unfocused_period: None, rest_after: None, prewarm_shaders: None, resize_anchor: ResizeAnchor::TopLeft, aspect_ratio: None,
            fit_content_height: false, open_inactive: false, keep_running: false, keep_app_alive: false,
            on_created: None, on_ready: None, on_window: None, on_window_released: None,
            on_frame_encoded: None, on_frame_presented: None,
            on_frame_drawn: None, on_frame_stage: None, on_frame_observation: None, compositor: None,
        }
    }

    /// This window's unique key.
    pub fn key(&self) -> &str { &self.key }

    /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD), like
    /// [`App::vsync`](crate::App::vsync) (defaults to the primary app's setting). Clears any
    /// inherited or earlier [`Self::present_mode`] override for this window. Ignored on iOS,
    /// Android, and the web.
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = Some(enabled);
        self.present_mode = None;
        self
    }

    /// Requests an explicit swap-chain presentation mode (`wgpu::PresentMode`) for this window,
    /// like [`App::present_mode`](crate::App::present_mode) (defaults to the primary app's
    /// setting). Updates [`Self::vsync`] to stay consistent.
    pub fn present_mode(mut self, mode: rune_gpu::PresentMode) -> Self {
        self.present_mode = Some(mode);
        self.vsync = Some(!matches!(
            mode,
            rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
        ));
        self
    }

    spec_setters! { @set
        /// Replaces this window's initial logical content size.
        size(size: (f32, f32)) => size;
        /// AppKit native window policy, like [`App::macos_window`](crate::App::macos_window).
        /// Retained across native recreation and ignored on other platforms.
        macos_window(options: MacWindowOptions) => macos_window;
        /// Linux/BSD native window policy, like [`App::linux_window`](crate::App::linux_window).
        /// Retained across native recreation and ignored on other platforms.
        linux_window(options: LinuxWindowOptions) => linux_window;
        /// Windows native window policy, like [`App::windows_window`](crate::App::windows_window).
        /// Retained across native recreation and ignored on other platforms.
        windows_window(options: WindowsWindowOptions) => windows_window;
        /// Configures this window's frame chrome, like [`App::chrome`](crate::App::chrome).
        chrome(chrome: crate::app::Chrome) => chrome;
        /// Deliver system keyboard shortcuts to this window while focused, like [`App::inhibit_shortcuts`](crate::App::inhibit_shortcuts).
        inhibit_shortcuts(inhibit: bool) => inhibit_shortcuts;
        /// Sets the whole-window system backdrop material for this window.
        window_backdrop(backdrop: WindowBackdrop) => window_backdrop;
        /// Sets the anchor kept fixed during programmatic resizes.
        resize_anchor(anchor: ResizeAnchor) => resize_anchor;
    }

    spec_setters! { @opt
        /// Sets this window's logical minimum content size.
        min_size(size: (f32, f32)) => min_size;
        /// Configures a custom titlebar for this window, like [`App::titlebar`](crate::App::titlebar).
        titlebar(titlebar: Titlebar) => titlebar;
        /// Overrides sRGB vs linear blending for this window (defaults to the primary app's setting).
        srgb_blend(enabled: bool) => srgb_blend;
        /// Overrides [`App::retain_large_damage`](crate::App::retain_large_damage) for this window (defaults to the primary app's setting).
        retain_large_damage(enabled: bool) => retain_large_damage;
        /// Overrides [`App::layer_cache_budget`](crate::App::layer_cache_budget) for this window (defaults to the primary app's setting).
        layer_cache_budget(bytes: u64) => layer_cache_budget;
        /// Overrides font smoothing for this window (defaults to the primary app's setting).
        font_smoothing(mode: FontSmoothing) => font_smoothing;
        /// Overrides the light/dark appearance for this window (defaults to the primary app's setting).
        color_scheme(scheme: ColorScheme) => color_scheme;
        /// Overrides in-window pop-up menu routing for this window (defaults to the primary app's setting).
        in_window_popup_menus(enabled: bool) => in_window_popup_menus;
        /// Overrides [`App::tab_visits_controls`](crate::App::tab_visits_controls) for this window.
        tab_visits_controls(on: bool) => tab_visits_controls;
        /// Overrides [`App::wheel_glide`](crate::App::wheel_glide) for this window.
        wheel_glide(on: bool) => wheel_glide;
        /// How long this shared window stays idle after presenting a frame before giving back
        /// unused renderer and runtime caches (defaults to the primary app's
        /// [`App::rest_after`](crate::App::rest_after), which defaults to `2 s`).
        rest_after(after: std::time::Duration) => rest_after;

        /// Locks the content aspect ratio during user and programmatic resizes.
        aspect_ratio(ratio: (f32, f32)) => aspect_ratio;
        /// Optional per-frame poll callback for this window. Returning `true` rebuilds every window
        /// sharing `S`.
        poll(f: fn(&mut S, f64, &mut Tx) -> bool) => poll;
    }

    spec_setters! { @opt_hook
        /// Handles keys not consumed by the focused control in this window.
        on_key(f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) => on_key; rune_core::render_used::mark_layer_isolation;
        /// Intercepts keys before the focused control in this window.
        on_key_capture(f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) => on_key_capture; rune_core::render_used::mark_layer_isolation;
        /// Observes or intercepts key releases in this window before element dispatch, regardless of
        /// active modal scope.
        on_key_up_capture(f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) => on_key_up_capture; rune_core::render_used::mark_layer_isolation;
        /// Runs on focus transitions of this window.
        on_focus(f: fn(&mut S, bool, &mut Tx)) => on_focus; rune_core::render_used::mark_layer_isolation;
        /// Runs when modifier keys change while this window has focus.
        on_mods(f: fn(&mut S, Mods, &mut Tx)) => on_mods; rune_core::render_used::mark_layer_isolation;
        /// Routes text-field context menus in this window to `f`, like [`App::on_field_menu`](crate::App::on_field_menu).
        on_field_menu(f: fn(&mut S, rune_el::popup_menu::FieldMenuRequest, &mut Tx)) => on_field_menu; crate::runtime::hooks::register_edit;
    }

    spec_setters! { @opt
        /// Runs when this window becomes visible or hidden/occluded.
        on_visibility(f: fn(&mut S, bool, &mut Tx)) => on_visibility;
        /// Runs when the host's network reachability or path properties change, like [`App::on_network_change`].
        on_network_change(f: fn(&mut S, crate::NetworkStatus, &mut Tx)) => on_network_change;
        /// Runs when the active OS keyboard input source or IME conversion mode changes, like [`App::on_input_source_change`].
        on_input_source_change(f: fn(&mut S, crate::InputSource, &mut Tx)) => on_input_source_change;
        /// Runs when the system wall clock, time zone, or sleep/wake boundary changes, like
        /// [`App::on_clock_change`](crate::App::on_clock_change).
        on_clock_change(f: fn(&mut S, crate::ClockChangeKind, &mut Tx)) => on_clock_change;
        /// Routes pop-up and context menus in this window to `f`, like [`App::on_popup_menu`](crate::App::on_popup_menu).
        on_popup_menu(f: fn(&mut S, rune_el::popup_menu::PopupMenuRequest, &mut Tx)) => on_popup_menu;
    }

    /// Connects a `PopupHost` stored inside the shared app state `S` to this window, like
    /// [`App::popup_host`](crate::App::popup_host).
    ///
    /// Popups opened with `PopupHost::open_shared` on that host run their views and handlers
    /// against `S`, share logical focus with this window (receiving keys, text, IME, and modifier
    /// updates while focused), inherit its scroll settings, redraw automatically when either side
    /// changes, and dismiss with `PopupDismissReason::ParentClosed` before [`Self::on_close`] when
    /// this window closes.
    ///
    /// Use [`Self::popup_host_with_key`] when several shared windows share the same setup and look
    /// up their host by window key. Replaces any earlier `popup_host` or `popup_host_with_key` on
    /// this spec. No-op on `wasm32`, where native `PopupHost` surfaces are unavailable.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn popup_host<H: crate::app::SharedPopupHost>(mut self, host: fn(&mut S) -> &mut H) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared_popup_sync = Some(std::sync::Arc::new(move |state, op, tx| {
                H::shared_popup_op_for(state, host, op, tx)
            }));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = host;
        self
    }

    /// Like [`Self::popup_host`], but passes this window's key (from [`Self::new`]) so windows
    /// opened dynamically via [`Tx::open_shared_window`](crate::Tx::open_shared_window) or
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) can look up their
    /// own `PopupHost` in `S`.
    ///
    /// Open popups on the host are dismissed before [`Self::on_close`] runs, so `on_close` may
    /// safely remove a per-window `PopupHost` entry from `S`. Replaces any earlier `popup_host` or
    /// `popup_host_with_key` on this spec. No-op on `wasm32`.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn popup_host_with_key<H: crate::app::SharedPopupHost>(
        mut self,
        host: for<'a> fn(&'a mut S, &str) -> &'a mut H,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let key: Box<str> = self.key.as_str().into();
            self.shared_popup_sync = Some(std::sync::Arc::new(move |state, op, tx| {
                let k = &*key;
                H::shared_popup_op_with(state, &|s| host(s, k), op, tx)
            }));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = host;
        self
    }

    /// Handles IME events for a custom editor in this window.
    #[inline]
    pub fn on_ime(mut self, f: fn(&mut S, &Ime, &mut Tx) -> bool) -> Self {
        crate::runtime::hooks::register_edit();
        self.on_ime = Some(f);
        self
    }

    /// Sends modifier keys pressed and released on their own to key handlers in this window,
    /// like [`App::modifier_keys`](crate::App::modifier_keys).
    #[inline]
    pub fn modifier_keys(mut self) -> Self {
        self.modifier_keys = Some(true);
        self
    }

    spec_setters! { @opt_hook
        /// Handles predictive back gesture events in this window, like [`App::on_back_gesture`](crate::App::on_back_gesture).
        on_back_gesture(f: fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool) => on_back_gesture; rune_core::render_used::mark_layer_isolation;
        /// Intercepts user-initiated close requests on this window.
        on_close_request(f: fn(&mut S, &mut Tx) -> CloseResponse) => on_close_request; rune_core::render_used::mark_layer_isolation;
    }

    spec_setters! { @opt
        /// Runs once with the failure reason when initial native creation fails and the host finishes,
        /// immediately before [`Self::on_close`]. [`Self::on_ready`] never runs.
        on_open_failed(f: fn(&mut S, &str, &mut Tx)) => on_open_failed;
        /// Runs when this window closes, and once after [`Self::on_open_failed`] when initial native
        /// creation fails and the host finishes.
        on_close(f: fn(&mut S, &mut Tx)) => on_close;
        /// Runs periodically while this shared window draws continuously without resting, like
        /// [`App::on_active_trim`](crate::App::on_active_trim).
        ///
        /// Defaults to unset (`None`) so secondary windows sharing `S` do not redundantly sweep
        /// application-wide caches unless explicitly opted in; when multiple shared windows register
        /// this hook, deduplicate shared-cache work inside the callback. `SharedWindowSpec` has no
        /// `on_rest` callback of its own (register full rest cleanup on the primary
        /// [`App::on_rest`](crate::App::on_rest) if needed). Calling again replaces any earlier hook;
        /// call [`Self::clear_on_active_trim`] to remove it.
        on_active_trim(f: fn(&mut S, &mut Tx) -> bool) => on_active_trim;
    }

    spec_setters! { @flag
        /// Sizes the window's height to fit its root content, like
        /// [`App::fit_content_height`](crate::App::fit_content_height).
        fit_content_height => fit_content_height;
        /// Leaves foreground focus where it is when this window first opens.
        open_inactive => open_inactive;
        /// Closing this window hides it instead of dropping it so [`WindowHandle::open`] can
        /// re-show the same retained tree. It still never keeps the app running alone unless
        /// [`Self::keep_app_alive`] is set.
        keep_running => keep_running;
        /// Treats this shared window as a peer main window that keeps the app running after the
        /// primary window closes, until the last peer window closes. While a peer remains open,
        /// closing the primary window releases its native window and GPU resources while keeping
        /// [`AppHandle`](crate::AppHandle), app-level hooks, and the shared native menu bar alive.
        keep_app_alive => keep_app_alive;
    }

    spec_setters! { @box
        /// Runs on the UI thread after native window creation. Not called in headless runs.
        on_created(f: impl FnOnce(WindowHandle) + Send + 'static) => on_created;
        /// Runs on the UI thread at the first `AboutToWait` after this window's first frame is
        /// submitted (not when the first pixels reach the display; use
        /// [`Tx::after_presented`](crate::Tx::after_presented) or
        /// [`Self::on_frame_presented`] for display confirmation).
        on_ready(f: impl FnMut(&WindowHandle) + Send + 'static) => on_ready;
        /// Runs on the UI thread whenever this window's native window is created (including
        /// recreation after a hide or GPU release), like [`App::on_window`](crate::App::on_window).
        on_window(f: impl FnMut(&WindowHandle) + Send + 'static) => on_window;
        /// Runs on the UI thread just before this window's native window is released or dropped,
        /// like [`App::on_window_released`](crate::App::on_window_released).
        on_window_released(f: impl FnMut(&WindowHandle) + Send + 'static) => on_window_released;
        /// Runs on the UI thread after each frame of this window, like
        /// [`App::on_frame_encoded`](crate::App::on_frame_encoded).
        on_frame_encoded(f: impl FnMut(&crate::FrameEncoded) + Send + 'static) => on_frame_encoded;
        /// Runs on the UI thread once each drawn frame of this window reaches the screen, like
        /// [`App::on_frame_presented`](crate::App::on_frame_presented).
        on_frame_presented(f: impl FnMut(&crate::FramePresented) + Send + 'static) => on_frame_presented;
        /// Runs on the UI thread after each drawn frame of this window with its runtime
        /// (`Runtime::window_key` identifies this window), like
        /// [`App::on_frame_drawn`](crate::App::on_frame_drawn).
        on_frame_drawn(f: impl FnMut(&crate::Runtime<S>) + Send + 'static) => on_frame_drawn;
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
        crate::gpu::register_wgsl_compiler();
        self.compositor = Some(Box::new(compositor));
        self
    }

    spec_setters! { @map
        /// Replaces this window's initial title.
        title(title: impl Into<String>) => title = title.into();
        /// Caps frame pacing (Hz) for motion no recent user input is steering in this window
        /// (defaults to the primary app's [`App::ambient_fps`](crate::App::ambient_fps); positive
        /// finite values clamp to `>= 1.0` Hz, and zero, negative, or non-finite values override an
        /// inherited cap back to the uncapped display rate).
        ///
        /// Enforced on macOS (`DisplayLink`), Windows, and Linux/BSD windows; ignored on web,
        /// overlays, mobile, and headless runs.
        ambient_fps(fps: f32) => ambient_period = Some(crate::app::ambient_period_from_fps(fps));
        /// Caps frame pacing (Hz) for unsteered motion while this window is visible but unfocused
        /// (defaults to the primary app's [`App::unfocused_fps`](crate::App::unfocused_fps);
        /// positive finite values clamp to `>= 1.0` Hz, and zero, negative, or non-finite values
        /// override an inherited cap to clear the extra unfocused cap).
        ///
        /// Keeps streaming updates live on secondary displays without pausing them; live input over
        /// the unfocused window lifts the cap immediately. Composes monotonically with `ambient_fps`,
        /// macOS Low Power Mode, and thermal pressure (lowest rate wins). Enforced on macOS
        /// (`DisplayLink`), Windows, and Linux/BSD windows.
        unfocused_fps(fps: f32) => unfocused_period = Some(crate::app::ambient_period_from_fps(fps));
        /// Heard when OS file drags start and end over this window, like
        /// [`App::on_file_drag`](crate::App::on_file_drag).
        on_file_drag(f: impl Fn(&mut S, bool, &mut Tx) + Send + Sync + 'static) => on_file_drag = Some(std::sync::Arc::new(f));
        /// Called once when a programmatic window frame request settles (or is superseded mid-flight)
        /// on this shared secondary window, like [`App::on_frame_landed`](crate::App::on_frame_landed).
        on_frame_landed(f: impl Fn(&mut S, crate::FrameLanded, &mut Tx) + Send + Sync + 'static) => on_frame_landed = Some(std::sync::Arc::new(f));
        /// Runs on the UI thread at each CPU wall-time frame, runtime, glyph/atlas, and text stage
        /// boundary of this window, like [`App::on_frame_stage`](crate::App::on_frame_stage).
        on_frame_stage(f: impl FnMut(&crate::FrameStageEvent) + Send + 'static) => on_frame_stage = Some((None, Box::new(f)));
    }

    spec_setters! { @native_opt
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
        on_placement(f: fn(&mut S, WindowPlacement, &mut Tx) -> bool) => placement.on_placement;
        /// Hears when this shared window's display Extended Dynamic Range (EDR) headroom changes,
        /// at most once per drawn frame while ramping, like
        /// [`App::on_edr_headroom`](crate::App::on_edr_headroom).
        on_edr_headroom(f: fn(&mut S, crate::EdrHeadroom, &mut Tx) -> bool) => on_edr_headroom;
        /// Intercepts native window events on this shared window before Rune's widget input pipeline,
        /// using host-neutral [`WindowEvent`](crate::WindowEvent) values, like
        /// [`App::on_window_event`](crate::App::on_window_event).
        on_window_event(f: fn(&mut S, &crate::WindowEvent, &mut Tx) -> bool) => on_window_event;
    }

    /// Replaces this window's portable and platform options (including presets such as
    /// `WindowOptions::launcher_panel()`), preserving prior `resize_edges` and `transient_for` /
    /// `modal` settings unless `options` sets them explicitly.
    pub fn options(mut self, options: WindowOptions) -> Self {
        if let Some(after) = options.apply_to(&mut self.options, &mut self.macos_window, &mut self.windows_window, &mut self.linux_window, &mut self.resize_edges, &mut self.transient) {
            self.rest_after = Some(after);
        }
        self.placement.override_from_options(&self.options);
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
        if crate::window::placement::placement_has_size(&placement) { self.options.physical_size = None; }
        self.placement.logical_position = None;
        self.placement.initial_placement = Some(placement);
        self.placement.centered = false;
        self.open_as = OpenAs::Normal.maximized(placement.maximized).full_screen(placement.full_screen);
        self
    }

    /// Sets how a restored window frame is handled when it lies outside the connected displays,
    /// like [`App::offscreen_placement`](crate::App::offscreen_placement).
    pub fn offscreen_placement(mut self, policy: OffscreenPlacement) -> Self {
        self.placement.offscreen_placement = policy;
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

    /// Registers custom [`ShaderSpec`](crate::ShaderSpec)s this shared window compiles ahead of
    /// their first use, overriding the list inherited from [`App::prewarm_shaders`](crate::App::prewarm_shaders). Ignored on
    /// `wasm32`.
    pub fn prewarm_shaders(mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>) -> Self {
        crate::runtime::hooks::register_shader();
        self.prewarm_shaders = Some(rune_render_core::element_shader::dedup_prewarm_specs(specs));
        self
    }

    /// Removes any [`Self::on_active_trim`] callback previously registered on this shared window.
    pub fn clear_on_active_trim(mut self) -> Self { self.on_active_trim = None; self }

    /// Runs on the UI thread at each stage boundary of this window when `gate` is enabled at
    /// scope entry, like [`App::on_frame_stage_when`](crate::App::on_frame_stage_when).
    pub fn on_frame_stage_when(mut self, gate: crate::FrameGate, f: impl FnMut(&crate::FrameStageEvent) + Send + 'static) -> Self {
        self.on_frame_stage = Some((Some(gate), Box::new(f)));
        self
    }

    /// Runs on the UI thread for both stage boundaries and finished frame reports of this window
    /// when `gate` is enabled at redraw entry, like
    /// [`App::on_frame_observation_when`](crate::App::on_frame_observation_when).
    pub fn on_frame_observation_when(mut self, gate: crate::FrameGate, f: impl FnMut(crate::FrameObservation<'_>) + Send + 'static) -> Self {
        self.on_frame_observation = Some((gate, Box::new(f)));
        self
    }

    /// Runs on the UI thread after Rune dispatches a pointer or scroll interaction on this shared
    /// window, like [`App::on_window_pointer`](crate::App::on_window_pointer).
    pub fn on_window_pointer(mut self, f: impl FnMut(&crate::WindowPointerEvent) + Send + 'static) -> Self {
        self.options.extra_mut().on_window_pointer = Some(super::options::WindowPointerHook::new(f));
        self
    }

    #[doc(hidden)] pub fn has_window_pointer_hook(&self) -> bool { self.options.window_pointer_hook().is_some() }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_compositor(&mut self) -> Option<Box<dyn crate::compose::Compositor<S>>> {
        let comp: Box<dyn crate::compose::Compositor<S>> = self.compositor.take()?;
        Some(comp)
    }
}

type SharedWindowPayload = (Box<dyn std::any::Any>, WindowHandle);

#[doc(hidden)] pub fn new_shared_window_request<S: 'static>(
    spec: SharedWindowSpec<S>,
    handle: WindowHandle,
) -> crate::el::SharedWindowRequest {
    let payload: SharedWindowPayload = (Box::new(spec), handle);
    crate::el::SharedWindowRequest::from_any(Box::new(payload))
}

#[doc(hidden)] pub fn take_shared_window_request(
    req: &crate::el::SharedWindowRequest,
) -> Option<(Box<dyn std::any::Any>, WindowHandle)> {
    req.take_any()?.downcast::<SharedWindowPayload>().ok().map(|payload| *payload)
}

impl<S: 'static> crate::el::SharedWindowOpen for SharedWindowSpec<S> {
    type Handle = WindowHandle;

    fn into_shared_window_open(self) -> (WindowHandle, Option<crate::el::SharedWindowRequest>) {
        let handle = WindowHandle::new(&self.key);
        let request = Some(new_shared_window_request(self, handle.clone()));
        (handle, request)
    }
}

/// Register a secondary window sharing the app's state `S` so it is hosted before frame 0 and
/// selectable with `--scene <name> --window <key>`.
///
/// Callable from scene fns (`AppSpec::scenes`, `rune-register`), `AppSpec::init` and
/// `AppSpec::setup`. Requested windows open in call order using the same key validation and
/// duplicate-key handling as [`Tx::open_shared_window`](crate::Tx::open_shared_window) and
/// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) (empty keys and keys
/// already open are skipped). If `S` does not match the hosting app's state type, the spec is
/// dropped cleanly (logging in debug builds). Outside a scene setup scope, in Playground previews,
/// and on `wasm32`, the spec is dropped without opening a window.
pub fn scene_window<S: 'static>(spec: SharedWindowSpec<S>) {
    #[cfg(not(target_arch = "wasm32"))]
    crate::runtime::push_scene_window_any(Box::new(spec));
    #[cfg(target_arch = "wasm32")]
    drop(spec);
}

/// Downcasts type-erased [`scene_window`] specs recorded in a scope to `SharedWindowSpec<S>`,
/// dropping mismatched specs cleanly (logging in debug builds).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn downcast_scene_windows<S: 'static>(
    raw: Vec<Box<dyn std::any::Any>>,
) -> Vec<SharedWindowSpec<S>> {
    let mut out = Vec::with_capacity(raw.len());
    for boxed in raw {
        match boxed.downcast::<SharedWindowSpec<S>>() {
            Ok(spec) => out.push(*spec),
            Err(other) => {
                #[cfg(debug_assertions)]
                eprintln!(
                    "rune: scene_window state type mismatch (expected {})",
                    std::any::type_name::<S>()
                );
                drop(other);
            }
        }
    }
    out
}
