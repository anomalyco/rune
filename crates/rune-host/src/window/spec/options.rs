//! Portable and platform-specific window creation options.

use super::Display;
use super::shared::spec_setters;

/// A window's minimum content size when neither `WindowOptions` nor `AppSpec` sets one.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const DEFAULT_MIN_SIZE: (f32, f32) = (420.0, 400.0);

#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub type SharedSendWindowPointer =
    std::sync::Arc<std::sync::Mutex<dyn FnMut(&crate::WindowPointerEvent) + Send>>;

#[doc(hidden)]
#[derive(Clone)]
pub struct WindowPointerHook(pub SharedSendWindowPointer);

impl WindowPointerHook {
    #[doc(hidden)]
    pub fn new(f: impl FnMut(&crate::WindowPointerEvent) + Send + 'static) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(f)))
    }

    #[doc(hidden)]
    pub fn to_shared(&self) -> crate::frame::stage::SharedWindowPointer {
        wrap_send_window_pointer(std::sync::Arc::clone(&self.0))
    }
}

impl std::fmt::Debug for WindowPointerHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WindowPointerHook(..)")
    }
}

#[doc(hidden)]
pub fn wrap_send_window_pointer(
    cb: SharedSendWindowPointer,
) -> crate::frame::stage::SharedWindowPointer {
    std::rc::Rc::new(std::cell::RefCell::new(
        move |ev: &crate::WindowPointerEvent| {
            if let Ok(mut f) = cb.try_lock() {
                f(ev);
            }
        },
    ))
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct WindowOptionsExtra {
    #[doc(hidden)] pub native: Option<MacWindowOptions>,
    #[doc(hidden)] pub windows: Option<WindowsWindowOptions>,
    #[doc(hidden)] pub linux: Option<LinuxWindowOptions>,
    #[doc(hidden)] pub resize_edges: Option<super::ResizeEdges>,
    #[doc(hidden)] pub transient: super::TransientSpec,
    #[doc(hidden)] pub inspect_deny_input: bool,
    #[doc(hidden)] pub whole_frames: bool,
    #[doc(hidden)] pub defer_first_present: bool,
    #[doc(hidden)] pub rest_after: Option<std::time::Duration>,
    #[doc(hidden)] pub blur_policy: Option<crate::BlurPolicy>,
    #[doc(hidden)] pub backdrop_blur_batching: Option<crate::BackdropBlurBatching>,
    #[doc(hidden)] pub text_drag_and_drop: Option<bool>,
    #[doc(hidden)] pub on_window_pointer: Option<WindowPointerHook>,
}

#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct WindowOptions {
    /// Allow the window, Android `RuneView` surface, or web canvas to composite translucent pixels
    /// over what sits behind it (desktop windows on native, translucent Android windows/overlays,
    /// or page backgrounds such as CSS/WebGL canvases on web). Defaults to `false` (opaque). When
    /// `true` and the root element has no opaque fill, Rune clears to transparent black
    /// (`[0, 0, 0, 0]`); on Android, configures `RuneView`'s `SurfaceHolder` for
    /// `PixelFormat.TRANSLUCENT` and selects a translucent swapchain composite alpha mode; on web,
    /// configures WebGPU with premultiplied alpha, uses WebGL2's premultiplied alpha canvas, and
    /// enables alpha on the CPU 2D canvas.
    pub transparent: bool,
    /// A bare window without OS decorations: for HUDs, launchers, overlays and tray pop-ups.
    /// On Windows, borderless windows stay bare with no outer resize borders or edge hit-test
    /// interception so exact display bounds and edge controls are preserved; apps that draw a
    /// custom titlebar and want OS resize edges, Aero Snap, and the system window menu
    /// should use [`App::titlebar`](crate::App::titlebar) (with
    /// [`Titlebar::controls(false)`](crate::Titlebar::controls) when drawing their own caption
    /// buttons).
    pub borderless: bool,
    /// Clicks, and so hover, pass to whatever is below.
    pub click_through: bool,
    pub always_on_top: bool,
    /// Whether the window maps visibly at launch (default `true`). Setting `false` creates the
    /// window hidden on macOS, Windows, and X11; on Wayland, where there is no hidden toplevel,
    /// it defers native window creation until the first `open()` or `show()` (matching
    /// [`App::windowless`](crate::App::windowless) and Wayland's destroy-on-hide lifecycle).
    pub visible: bool,
    /// Physical desktop coordinates, not points. Use a display's position unchanged. On macOS,
    /// resolved against connected displays' backing scales; for unambiguous mixed-scale placement
    /// when physical display rects overlap, prefer [`App::logical_position`](crate::App::logical_position)
    /// or [`App::window_placement`](crate::App::window_placement).
    pub position: Option<(i32, i32)>,
    /// Physical content size; overrides AppSpec's logical size when set.
    pub physical_size: Option<(u32, u32)>,
    /// Logical minimum; None inherits AppSpec's minimum, Some((0, 0)) removes the floor.
    /// Requested sizes (`Tx::resize_window`) stay inside the minimum and maximum.
    pub min_size: Option<(f32, f32)>,
    /// Logical maximum content size. None leaves it unconstrained.
    pub max_size: Option<(f32, f32)>,
    /// Whether the user can resize the window. Programmatic sizing is unaffected. A window
    /// that isn't resizable doesn't maximize either: its maximize (zoom) button is disabled.
    /// On Windows, `borderless: true` windows stay bare and do not add edge resize borders;
    /// use [`App::titlebar`](crate::App::titlebar) (or `Titlebar::new(h).controls(false)`) for
    /// a custom-titlebar window with OS edge resizing.
    pub resizable: bool,
    #[doc(hidden)] pub extra: Option<Box<WindowOptionsExtra>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<WindowOptions>() <= 64);

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            transparent: false, borderless: false, click_through: false,
            always_on_top: false, visible: true, position: None, physical_size: None,
            min_size: None, max_size: None, resizable: true, extra: None,
        }
    }
}

impl WindowOptions {
    spec_setters! { @bool transparent, borderless, click_through, always_on_top, visible, resizable }
    spec_setters! { @opt_plain position: (i32, i32), physical_size: (u32, u32), min_size: (f32, f32), max_size: (f32, f32) }
    spec_setters! { @amend
        /// Amends AppKit settings in place, preserving preset or prior `.macos(...)` calls. Ignored elsewhere.
        macos(MacWindowOptions) => native;
        /// Amends Win32 settings in place, preserving preset or prior `.windows(...)` calls. Ignored elsewhere.
        ///
        /// ```no_run
        /// use rune::WindowOptions;
        ///
        /// let opts = WindowOptions::default()
        ///     .borderless(true)
        ///     .macos(|m| m.shadow(true))
        ///     .windows(|w| w.undecorated_shadow(true).tool_window(true));
        /// let _ = opts;
        /// ```
        windows(WindowsWindowOptions) => windows;
        /// Amends Linux/BSD settings in place, preserving preset or prior `.linux(...)` calls. Ignored elsewhere.
        ///
        /// ```no_run
        /// use rune::WindowOptions;
        ///
        /// let opts = WindowOptions::default()
        ///     .borderless(true)
        ///     .linux(|l| l.skip_taskbar(true));
        /// let _ = opts;
        /// ```
        linux(LinuxWindowOptions) => linux;
    }

    /// A hidden, retained launcher. On macOS, prepares its first frame at alpha zero;
    /// show/open takes keys without activating the app and moves the panel onto the active
    /// Space (including full-screen Spaces) rather than joining all Spaces. Override the
    /// Spaces policy with `.macos(|m| m.collection_behavior(...))`, and use `on_ready` to
    /// register a shortcut. Other platforms use an ordinary initially hidden window.
    pub fn launcher_panel() -> Self {
        Self::default()
            .visible(false).borderless(true).transparent(true).resizable(false).min_size((0.0, 0.0))
            .macos(|native| { let mut n = native.nonactivating_panel(true); n.launcher = true; n })
    }
    /// One transparent, borderless, topmost, click-through overlay covering this display.
    pub fn overlay(display: &Display) -> Self {
        Self {
            transparent: true, borderless: true, click_through: true, always_on_top: true,
            visible: true, position: Some(display.position), physical_size: Some(display.size),
            min_size: Some((0.0, 0.0)), max_size: None, resizable: true, extra: None,
        }
    }
    /// How long this window stays idle after presenting a frame before giving back unused
    /// renderer and runtime caches (default `2 s`), like [`App::rest_after`](crate::App::rest_after).
    /// Low-memory pressure still clamps to `1 s`, sustained active drawing still trims every
    /// `30 s`, and hiding or full occlusion still gives back everything immediately.
    pub fn rest_after(mut self, after: std::time::Duration) -> Self { self.extra_mut().rest_after = Some(after); self }
    #[doc(hidden)] pub fn rest_after_override(&self) -> Option<std::time::Duration> { self.extra.as_ref().and_then(|e| e.rest_after) }
    /// Overrides the app-level [`BlurPolicy`](crate::BlurPolicy)
    /// ([`App::blur_policy`](crate::App::blur_policy)) for this window.
    pub fn blur_policy(mut self, policy: crate::BlurPolicy) -> Self { self.extra_mut().blur_policy = Some(policy); self }
    #[doc(hidden)] pub fn blur_policy_override(&self) -> Option<crate::BlurPolicy> { self.extra.as_ref().and_then(|e| e.blur_policy) }
    #[doc(hidden)] pub fn set_blur_policy_override(&mut self, policy: Option<crate::BlurPolicy>) {
        if let Some(policy) = policy { self.extra_mut().blur_policy = Some(policy); } else if let Some(extra) = self.extra.as_mut() { extra.blur_policy = None; }
    }
    /// Overrides [`App::backdrop_blur_batching`](crate::App::backdrop_blur_batching) for this window.
    pub fn backdrop_blur_batching(mut self, policy: crate::BackdropBlurBatching) -> Self { self.extra_mut().backdrop_blur_batching = Some(policy); self }
    #[doc(hidden)] pub fn backdrop_blur_batching_override(&self) -> Option<crate::BackdropBlurBatching> { self.extra.as_ref().and_then(|e| e.backdrop_blur_batching) }
    #[doc(hidden)] pub fn set_backdrop_blur_batching_override(&mut self, policy: Option<crate::BackdropBlurBatching>) {
        if let Some(policy) = policy { self.extra_mut().backdrop_blur_batching = Some(policy); } else if let Some(extra) = self.extra.as_mut() { extra.backdrop_blur_batching = None; }
    }
    /// Overrides [`App::text_drag_and_drop`](crate::App::text_drag_and_drop) for this window (default
    /// `true`). When `false`, text fields do not drag selections, accept text drops, or bind `wl_data_device`.
    pub fn text_drag_and_drop(mut self, on: bool) -> Self { self.extra_mut().text_drag_and_drop = Some(on); self }
    #[doc(hidden)] pub fn text_drag_and_drop_override(&self) -> Option<bool> { self.extra.as_ref().and_then(|e| e.text_drag_and_drop) }
    #[doc(hidden)] pub fn set_text_drag_and_drop_override(&mut self, on: Option<bool>) { if let Some(on) = on { self.extra_mut().text_drag_and_drop = Some(on); } else if let Some(extra) = self.extra.as_mut() { extra.text_drag_and_drop = None; } }
    #[doc(hidden)] pub fn copy_runtime_overrides(&mut self, from: &Self) { self.set_blur_policy_override(from.blur_policy_override()); self.set_backdrop_blur_batching_override(from.backdrop_blur_batching_override()); self.set_text_drag_and_drop_override(from.text_drag_and_drop_override()); }
    /// Refuses synthetic `--inspect-socket` `input` and `action` calls for this window while
    /// keeping read-only inspection (`tree`, `tree.diff`, `find`, `snap`) available.
    pub fn inspect_deny_input(mut self, deny: bool) -> Self { self.extra_mut().inspect_deny_input = deny; self }
    /// Whether `--inspect-socket` synthetic input and semantic actions are refused for this window.
    pub fn is_inspect_input_denied(&self) -> bool { self.extra.as_ref().is_some_and(|e| e.inspect_deny_input) }
    #[doc(hidden)] pub fn set_whole_frames(&mut self, enabled: bool) {
        if enabled { self.extra_mut().whole_frames = true; } else if let Some(extra) = self.extra.as_mut() { extra.whole_frames = false; }
    }
    #[doc(hidden)] pub fn is_whole_frames(&self) -> bool { self.extra.as_ref().is_some_and(|e| e.whole_frames) }
    #[doc(hidden)] pub fn window_pointer_hook(&self) -> Option<&WindowPointerHook> { self.extra.as_ref().and_then(|e| e.on_window_pointer.as_ref()) }
    #[doc(hidden)] pub fn extra_mut(&mut self) -> &mut WindowOptionsExtra { self.extra.get_or_insert_with(Default::default) }
    #[doc(hidden)] pub fn apply_to(
        mut self, target: &mut WindowOptions, mac: &mut MacWindowOptions,
        win: &mut WindowsWindowOptions, linux: &mut LinuxWindowOptions,
        edges: &mut super::ResizeEdges, tr: &mut super::TransientSpec,
    ) -> Option<std::time::Duration> {
        *mac = MacWindowOptions::default();
        *win = WindowsWindowOptions::default();
        *linux = LinuxWindowOptions::default();
        let prev_whole = target.is_whole_frames();
        let prev_ptr = target.extra.as_mut().and_then(|e| e.on_window_pointer.take());
        let rest_after = self.apply_pending_extra(mac, win, linux, edges, tr);
        *target = self;
        if prev_whole && !target.is_whole_frames() { target.set_whole_frames(true); }
        if let Some(hook) = prev_ptr && target.window_pointer_hook().is_none() {
            target.extra_mut().on_window_pointer = Some(hook);
        }
        rest_after
    }
    #[doc(hidden)] pub fn apply_pending_extra(
        &mut self, mac: &mut MacWindowOptions, win: &mut WindowsWindowOptions,
        linux: &mut LinuxWindowOptions, edges: &mut super::ResizeEdges, tr: &mut super::TransientSpec,
    ) -> Option<std::time::Duration> {
        let extra = self.extra.as_mut()?;
        if let Some(n) = extra.native.take() { *mac = n; }
        if let Some(w) = extra.windows.take() { *win = w; }
        if let Some(l) = extra.linux.take() { *linux = l; }
        if let Some(e) = extra.resize_edges.take() { *edges = e; }
        let rest_after = extra.rest_after.take();
        tr.merge_from(std::mem::take(&mut extra.transient));
        if !extra.inspect_deny_input && !extra.whole_frames && !extra.defer_first_present && extra.on_window_pointer.is_none() && extra.blur_policy.is_none() && extra.backdrop_blur_batching.is_none() && extra.text_drag_and_drop.is_none() { self.extra = None; }
        rest_after
    }

    /// The window's minimum and maximum content sizes, with `AppSpec::min_size` as the
    /// fallback minimum.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn size_limits(&self, app_min: Option<(f32, f32)>) -> ((f32, f32), Option<(f32, f32)>) {
        let mut min = self.min_size.or(app_min).unwrap_or(DEFAULT_MIN_SIZE);
        if let Some(max) = self.max_size { min = (min.0.min(max.0), min.1.min(max.1)); }
        (min, self.max_size)
    }

    /// The minimum a window that fits its content height opens with: the content sets the
    /// height, so the default minimum height doesn't apply.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn fit_min_size(&self, app_min: Option<(f32, f32)>) -> Option<(f32, f32)> {
        if app_min.is_none() && self.min_size.is_none() { Some((DEFAULT_MIN_SIZE.0, 0.0)) } else { app_min }
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn attributes_with_theme(
        &self, title: &str, size: (f32, f32), app_min: Option<(f32, f32)>,
        visible: bool, theme: Option<winit::window::Theme>,
    ) -> winit::window::WindowAttributes {
        self.attributes(title, size, app_min, visible).with_theme(theme)
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn attributes(&self, title: &str, size: (f32, f32), app_min: Option<(f32, f32)>, visible: bool) -> winit::window::WindowAttributes {
        use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
        use winit::window::{Window, WindowButtons, WindowLevel};
        let (min, _) = self.size_limits(app_min);
        let buttons = if self.resizable { WindowButtons::all() } else { WindowButtons::all() - WindowButtons::MAXIMIZE };
        let mut attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(size.0, size.1))
            .with_min_inner_size(LogicalSize::new(min.0, min.1))
            .with_resizable(self.resizable)
            .with_enabled_buttons(buttons)
            .with_transparent(self.transparent)
            .with_decorations(!self.borderless)
            .with_visible(visible)
            .with_window_level(if self.always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
        if let Some((w, h)) = self.max_size { attrs = attrs.with_max_inner_size(LogicalSize::new(w, h)); }
        if let Some((x, y)) = self.position { attrs = attrs.with_position(PhysicalPosition::new(x, y)); }
        if let Some((w, h)) = self.physical_size { attrs = attrs.with_inner_size(PhysicalSize::new(w, h)); }
        #[cfg(target_os = "windows")]
        if self.transparent && needs_no_redirection_bitmap(true, crate::render::Gpu::dx12_swapchain_kind()) {
            use winit::platform::windows::WindowAttributesExtWindows;
            // DirectComposition draws transparent windows (`Gpu::instance`); without a redirection
            // bitmap nothing beneath the swapchain paints opaque pixels behind translucent ones.
            // Plain HWND swap chains (`DxgiFromHwnd`) are opaque-only and do not use DirectComposition.
            attrs = attrs.with_no_redirection_bitmap(true);
        }
        attrs
    }
}

/// Whether a Windows window should set `WS_EX_NOREDIRECTIONBITMAP`: only when the window is
/// transparent and DirectComposition (`DxgiFromVisual`) is active.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn needs_no_redirection_bitmap(transparent: bool, swapchain: rune_gpu::Dx12SwapchainKind) -> bool {
    transparent && matches!(swapchain, rune_gpu::Dx12SwapchainKind::DxgiFromVisual)
}

/// Colour space for a macOS window's presentation (`NSWindow.colorSpace` and its
/// `CAMetalLayer.colorspace`).
///
/// Defaults to [`Self::Srgb`] so both the native Metal backend and the wgpu backend colour-manage
/// sRGB colours on wide-gamut Mac displays, matching AppKit windows, browsers, Windows DXGI, and
/// Linux Vulkan. Ignored on other platforms.
///
/// ```no_run
/// use rune::{App, AppSpec, MacColorSpace, MacWindowOptions, el};
///
/// App::new(AppSpec::new("Raw", (640.0, 420.0), || (), |_, _| el()))
///     .macos_window(MacWindowOptions::default().color_space(MacColorSpace::Unmanaged))
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MacColorSpace {
    /// Colour-manage the window as sRGB (`NSColorSpace.sRGBColorSpace` and
    /// `kCGColorSpaceSRGB`), matching AppKit windows and Rune's native Metal backend.
    #[default]
    Srgb,
    /// Leave `NSWindow.colorSpace` unset (`nil`) and clear `CAMetalLayer.colorspace` so
    /// framebuffer values reach the display unmodified.
    Unmanaged,
}

/// Native macOS window tabbing policy (`NSWindow.tabbingMode` / `NSWindowTabbingMode`).
///
/// Controls how AppKit groups windows that share a
/// [`MacWindowOptions::tabbing_identifier`](crate::MacWindowOptions::tabbing_identifier) into an
/// `NSWindowTabGroup`. Ignored on non-macOS platforms and for non-activating panels.
///
/// ```no_run
/// use rune::{App, AppSpec, MacTabbingMode, MacWindowOptions, el};
///
/// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
///     .macos_window(
///         MacWindowOptions::default()
///             .tabbing_identifier("com.example.editor")
///             .tabbing_mode(MacTabbingMode::Preferred),
///     )
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MacTabbingMode {
    /// Follow the user's System Settings tabbing preference (`NSWindowTabbingModeAutomatic`).
    #[default]
    Automatic,
    /// Prefer opening this window as a tab in an existing matching tab group
    /// (`NSWindowTabbingModePreferred`).
    Preferred,
    /// Opt this window out of native window tabbing (`NSWindowTabbingModeDisallowed`).
    Disallowed,
}

impl MacTabbingMode {
    /// Raw `NSWindowTabbingMode` (`NSInteger`) representation verified at compile time on macOS.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn to_raw(self) -> isize {
        match self { Self::Automatic => 0, Self::Preferred => 1, Self::Disallowed => 2 }
    }
    /// Converts a raw `NSWindowTabbingMode` (`NSInteger`) value back to [`MacTabbingMode`].
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn from_raw(raw: isize) -> Option<Self> {
        match raw { 0 => Some(Self::Automatic), 1 => Some(Self::Preferred), 2 => Some(Self::Disallowed), _ => None }
    }
}

/// Pure eligibility snapshot for macOS native window tabbing actions.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TabbingEligibility {
    #[doc(hidden)] pub is_panel: bool,
    #[doc(hidden)] pub is_titled: bool,
    #[doc(hidden)] pub mode: Option<MacTabbingMode>,
}

impl TabbingEligibility {
    /// Whether this window may participate in `mergeAllWindows:`, `toggleTabBar:`, or
    /// `addTabbedWindow:ordered:`. Panels, untitled (borderless) windows, and windows with
    /// [`MacTabbingMode::Disallowed`] are rejected.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn allows_action(self) -> bool {
        !self.is_panel && self.is_titled && !matches!(self.mode, Some(MacTabbingMode::Disallowed))
    }
}

/// Whether `other` may be added as a native macOS tab next to `host`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn can_add_tabbed_window(same_window: bool, host: TabbingEligibility, other: TabbingEligibility) -> bool {
    !same_window && host.allows_action() && other.allows_action()
}

/// Normalizes a macOS window `tabbingIdentifier`: trims surrounding whitespace and turns blank
/// strings into `None` so AppKit retains its default identifier.
#[doc(hidden)] pub fn normalize_tabbing_identifier(id: Option<&str>) -> Option<String> { normalize_app_id(id) }

/// AppKit properties for an ordinary window, reapplied on native recreation.
/// Omitted properties keep winit's defaults.
#[derive(Clone, Debug, Default)]
pub struct MacWindowOptions {
    #[doc(hidden)] pub shadow: Option<bool>,
    #[doc(hidden)] pub level: Option<isize>,
    #[doc(hidden)] pub collection_behavior: Option<usize>,
    #[doc(hidden)] pub exclude_from_capture: Option<bool>,
    #[doc(hidden)] pub nonactivating_panel: bool,
    #[doc(hidden)] pub panel_keys: Option<crate::KeyPolicy>,
    #[doc(hidden)] pub launcher: bool,
    #[doc(hidden)] pub corner_radius: Option<f32>,
    #[doc(hidden)] pub corner_curve_circular: bool,
    #[doc(hidden)] pub accepts_first_mouse: Option<bool>,
    #[doc(hidden)] pub represented_file: Option<std::path::PathBuf>,
    #[doc(hidden)] pub title_from_file: bool,
    #[doc(hidden)] pub document_edited: bool,
    #[doc(hidden)] pub show_title: bool,
    #[doc(hidden)] pub color_space: MacColorSpace,
    #[doc(hidden)] pub restorable_state: Option<Vec<u8>>,
    #[doc(hidden)] pub tabbing_identifier: Option<String>,
    #[doc(hidden)] pub tabbing_mode: Option<MacTabbingMode>,
}

impl MacWindowOptions {
    /// Use a non-activating NSPanel (key-taking unless overridden via [`Self::key_policy`]).
    pub fn nonactivating_panel(mut self, enabled: bool) -> Self {
        self.nonactivating_panel = enabled;
        if !enabled { self.launcher = false; }
        self
    }

    spec_setters! { @opt
        shadow(enabled: bool) => shadow;
        /// AppKit NSWindow.Level value (normal 0, floating 3, status 25).
        level(level: isize) => level;
        /// AppKit NSWindow.CollectionBehavior bit mask. Replaces the existing mask.
        ///
        /// AppKit raises an `NSInvalidArgumentException` when the mutually exclusive
        /// `CanJoinAllSpaces` (`1 << 0`) and `MoveToActiveSpace` (`1 << 1`) bits are both set;
        /// if both are present, Rune clears `CanJoinAllSpaces` so `MoveToActiveSpace` wins.
        collection_behavior(bits: usize) => collection_behavior;
        /// Requests NSWindowSharingNone; capture clients should also filter window_number().
        /// false restores NSWindowSharingReadOnly. This is not a capture guarantee. A nonactivating
        /// panel applies it only while shown (see `OverlayOptions::exclude_from_capture`).
        exclude_from_capture(exclude: bool) => exclude_from_capture;
        /// Sets `NSView.acceptsFirstMouse(for:)` through winit's `with_accepts_first_mouse` for all
        /// macOS windows (bordered, full-size-content, borderless, and non-activating panels).
        /// Pass `false` so clicking an inactive window activates it without delivering that click to
        /// the view. Omitted keeps winit's default (`true`). Retained across native recreation and
        /// ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, MacWindowOptions, el};
        ///
        /// App::new(AppSpec::new("Review", (640.0, 420.0), || (), |_, _| el()))
        ///     .macos_window(MacWindowOptions::default().accepts_first_mouse(false))
        ///     .run();
        /// ```
        accepts_first_mouse(enabled: bool) => accepts_first_mouse;
        /// Sets AppKit's native window tabbing policy (`NSWindow.tabbingMode`).
        ///
        /// Omitted leaves AppKit's default (`NSWindowTabbingModeAutomatic`). Applied before first
        /// order-in and reapplied on native recreation; ignored for non-activating panels and on other
        /// platforms.
        tabbing_mode(mode: MacTabbingMode) => tabbing_mode;
    }

    spec_setters! { @set
        /// When `true`, derives the macOS window title from the represented file's final path
        /// component on creation and on each [`Tx::set_represented_file`](crate::Tx::set_represented_file)
        /// update (restoring the window's configured title when cleared). Default `false` leaves the
        /// window title untouched. Ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::MacWindowOptions;
        ///
        /// let opts = MacWindowOptions::default()
        ///     .represented_file("/tmp/notes.md")
        ///     .title_from_file(true);
        /// let _ = opts;
        /// ```
        title_from_file(enabled: bool) => title_from_file;
        /// Sets the window's initial unsaved-changes state (`NSWindow.documentEdited`), showing the
        /// dot inside the macOS close button. Default `false`. Update at runtime with
        /// [`Tx::set_document_edited`](crate::Tx::set_document_edited). Retained across native
        /// recreation and ignored on other platforms.
        ///
        /// Following AppKit's default, marking a document as edited disables dragging its proxy icon
        /// until `document_edited` is cleared.
        ///
        /// ```no_run
        /// use rune::MacWindowOptions;
        ///
        /// let opts = MacWindowOptions::default()
        ///     .represented_file("/tmp/notes.md")
        ///     .document_edited(true);
        /// let _ = opts;
        /// ```
        document_edited(edited: bool) => document_edited;
        /// Keeps the native macOS window title (and therefore AppKit's document proxy icon) visible
        /// when `Chrome::full_size_content` is enabled. Default `false` hides the title under a
        /// transparent full-size-content titlebar, preserving existing behavior. Ignored for
        /// borderless windows and on other platforms.
        ///
        /// ```no_run
        /// use rune::MacWindowOptions;
        ///
        /// let opts = MacWindowOptions::default()
        ///     .represented_file("/tmp/notes.md")
        ///     .show_title(true);
        /// let _ = opts;
        /// ```
        show_title(show: bool) => show_title;
        /// Sets how macOS colour-manages this window (`NSWindow.colorSpace` and its
        /// `CAMetalLayer.colorspace`).
        ///
        /// Defaults to [`MacColorSpace::Srgb`], matching AppKit windows, browsers, and Rune's
        /// native Metal backend on wide-gamut displays across both the Metal and wgpu backends.
        /// Pass [`MacColorSpace::Unmanaged`] to leave `NSWindow.colorSpace` unset (`nil`) and
        /// clear `CAMetalLayer.colorspace` so framebuffer values reach the display unmodified.
        /// Retained across native recreation and GPU surface reattach; ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::{MacColorSpace, MacWindowOptions};
        ///
        /// let opts = MacWindowOptions::default().color_space(MacColorSpace::Unmanaged);
        /// let _ = opts;
        /// ```
        color_space(color_space: MacColorSpace) => color_space;
    }

    spec_setters! { @flag
        /// Use a circular corner arc instead of the continuous curve for `corner_radius`.
        corner_curve_circular => corner_curve_circular;
    }

    spec_setters! { @map
        /// Rounds a transparent, borderless window or panel to `radius` points with a continuous
        /// (squircle) curve. The window's root layer clips everything it shows, Rune's drawing and
        /// native material views alike, so the root view needn't clip itself to the radius. A
        /// border drawn inside the edge is still the app's. The system shadow, when on, follows
        /// the rounded shape. Ignored for opaque or bordered windows, where AppKit owns the frame,
        /// and on other platforms.
        corner_radius(radius: f32) => corner_radius = Some(radius.max(0.0));
        /// Sets the document path associated with this window (`NSWindow.representedURL`), showing
        /// AppKit's titlebar proxy icon and path menu when the native title is visible. Constructed
        /// from the path string with no filesystem `stat`. An empty path clears it. Update at
        /// runtime with [`Tx::set_represented_file`](crate::Tx::set_represented_file). Retained across
        /// native recreation and ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, MacWindowOptions, el};
        ///
        /// App::new(AppSpec::new("Notes", (640.0, 420.0), || (), |_, _| el()))
        ///     .macos_window(
        ///         MacWindowOptions::default()
        ///             .represented_file("/tmp/notes.md")
        ///             .show_title(true),
        ///     )
        ///     .run();
        /// ```
        represented_file(path: impl Into<std::path::PathBuf>) => represented_file = normalize_represented_file(Some(path.into()));
        /// Restores opaque AppKit state captured by
        /// [`WindowHandle::restorable_state`](crate::WindowHandle::restorable_state) before first
        /// order-in so the window reopens on its saved macOS Space when it still exists. Explicit
        /// bounds (`WindowOptions`, `App::logical_position`, `App::window_placement`, and
        /// `on_window` adjustments) are re-applied afterward and win over archived geometry. Applied
        /// once on initial creation; empty or invalid bytes and other platforms ignore it.
        restorable_state(bytes: Vec<u8>) => restorable_state = (!bytes.is_empty()).then_some(bytes);
        /// Sets AppKit's native window tabbing group identifier (`NSWindow.tabbingIdentifier`).
        ///
        /// Windows sharing the same non-blank identifier can merge into one native `NSWindowTabGroup`
        /// automatically on open (per [`Self::tabbing_mode`] and System Settings) or via
        /// `Window -> Merge All Windows` / [`WindowHandle::merge_all_windows`](crate::WindowHandle::merge_all_windows).
        /// Unlike winit's `with_tabbing_identifier`, setting an identifier alone does **not** force
        /// [`MacTabbingMode::Preferred`]; pair with [`Self::tabbing_mode`] to choose the mode.
        /// Surrounding whitespace is trimmed, and an empty/blank string clears the override back to
        /// AppKit's default. Applied before first order-in and reapplied on native recreation; ignored
        /// for non-activating panels and on other platforms.
        tabbing_identifier(identifier: impl Into<String>) => tabbing_identifier = normalize_tabbing_identifier(Some(Into::<String>::into(identifier).as_str()));
    }

    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_restorable_state(&self) -> bool { self.restorable_state.as_ref().is_some_and(|b| !b.is_empty()) }
    /// Whether explicit macOS tabbing properties must be applied before first order-in.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_tabbing_config(&self) -> bool { self.tabbing_identifier.is_some() || self.tabbing_mode.is_some() }

    /// Returns a copy with portable `exclude_from_capture` taking precedence when set, falling
    /// back to `self.exclude_from_capture` when unset.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn with_portable_exclude(&self, portable: Option<bool>) -> Self {
        let mut next = self.clone();
        if let Some(exclude) = portable { next.exclude_from_capture = Some(exclude); }
        next
    }

    /// Returns a copy with runtime document state (`Tx::set_represented_file`,
    /// `Tx::set_document_edited`) overlaid when latched, preserving creation-time defaults when
    /// unset.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn with_runtime_document(
        &self,
        represented_file: Option<&Option<std::path::PathBuf>>,
        document_edited: Option<&bool>,
    ) -> Self {
        let mut next = self.clone();
        if let Some(path) = represented_file { next.represented_file = normalize_represented_file(path.clone()); }
        if let Some(&edited) = document_edited { next.document_edited = edited; }
        next
    }

    /// Applies macOS creation-time winit attributes (`accepts_first_mouse` for all windows, and
    /// full-size-content titlebar visibility) without changing defaults when unset.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn apply_attributes(
        &self, mut attrs: winit::window::WindowAttributes, borderless: bool, full_size_content: bool,
    ) -> winit::window::WindowAttributes {
        use winit::platform::macos::WindowAttributesExtMacOS;
        if let Some(accept) = self.accepts_first_mouse { attrs = attrs.with_accepts_first_mouse(accept); }
        if !borderless && full_size_content {
            attrs = attrs
                .with_titlebar_transparent(true)
                .with_title_hidden(!self.show_title)
                .with_fullsize_content_view(true);
        }
        attrs
    }
}

/// AppKit `NSWindowCollectionBehavior` flags (`CanJoinAllSpaces`, `MoveToActiveSpace`,
/// `Stationary`, `IgnoresCycle`, `FullScreenAuxiliary`, `CanJoinAllApplications` macOS 13+).
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_CAN_JOIN_ALL_SPACES: usize = 1 << 0;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_STATIONARY: usize = 1 << 4;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_IGNORES_CYCLE: usize = 1 << 6;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_FULL_SCREEN_AUXILIARY: usize = 1 << 8;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS: usize = 1 << 18;

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
const PANEL_COLLECTION_COMMON: usize = MAC_COLLECTION_STATIONARY
    | MAC_COLLECTION_IGNORES_CYCLE
    | MAC_COLLECTION_FULL_SCREEN_AUXILIARY
    | MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS;

/// Default `NSWindow.CollectionBehavior` for overlays and non-launcher floating panels: stays
/// visible across every Space, including other apps' full-screen Spaces.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const OVERLAY_PANEL_COLLECTION_BEHAVIOR: usize = MAC_COLLECTION_CAN_JOIN_ALL_SPACES | PANEL_COLLECTION_COMMON;

/// Default `NSWindow.CollectionBehavior` for launcher panels (`WindowOptions::launcher_panel()`):
/// moves onto whichever Space is active (including other apps' full-screen Spaces) when summoned,
/// strictly excluding `CanJoinAllSpaces`.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const LAUNCHER_PANEL_COLLECTION_BEHAVIOR: usize = MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE | PANEL_COLLECTION_COMMON;

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
const _: () = {
    assert!(OVERLAY_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_CAN_JOIN_ALL_SPACES != 0);
    assert!(OVERLAY_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE == 0);
    assert!(LAUNCHER_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE != 0);
    assert!(LAUNCHER_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_CAN_JOIN_ALL_SPACES == 0);
};

/// Clears mutually exclusive AppKit `NSWindow.CollectionBehavior` space flags before passing a
/// mask to `setCollectionBehavior:` so `MoveToActiveSpace` wins over `CanJoinAllSpaces`.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn sanitize_collection_behavior(bits: usize) -> usize {
    if (bits & MAC_COLLECTION_CAN_JOIN_ALL_SPACES != 0) && (bits & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE != 0) {
        bits & !MAC_COLLECTION_CAN_JOIN_ALL_SPACES
    } else {
        bits
    }
}

/// Pre-`OrderIn` action needed so a macOS panel lands on the active Space.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RejoinAction {
    None,
    OrderOut,
    ResetAllSpaces { order_out: bool },
}

/// Decides what Space-rejoin work `presentation::rejoin_spaces` should run before `OrderIn`.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn rejoin_spaces_action(behavior: usize, visible: bool, on_active_space: bool) -> RejoinAction {
    let behavior = sanitize_collection_behavior(behavior);
    if behavior & MAC_COLLECTION_CAN_JOIN_ALL_SPACES != 0 {
        if visible && on_active_space { RejoinAction::None } else { RejoinAction::ResetAllSpaces { order_out: visible } }
    } else if behavior & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE != 0 && visible && !on_active_space {
        RejoinAction::OrderOut
    } else {
        RejoinAction::None
    }
}

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub use macos::{RejoinStep, adopted_panel_input, rejoin_spaces_steps};

/// Normalizes a requested window content aspect ratio `(width, height)`, clearing any
/// constraint whose width or height is non-positive or non-finite.
#[doc(hidden)] pub fn sanitize_aspect_ratio(ratio: Option<(f32, f32)>) -> Option<(f32, f32)> {
    ratio.filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && (f64::from(w) / f64::from(h)).is_finite())
}

/// Normalizes a represented-file path so empty paths clear the represented file, matching AppKit's
/// `NSWindow.representedFilename = ""` semantics.
#[doc(hidden)] pub fn normalize_represented_file(path: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    rune_el::runtime_pods::window::normalize_represented_file(path)
}

/// Normalizes a per-window desktop application id: trims surrounding whitespace and turns empty
/// strings into `None` so callers can clear an override and fall back to [`crate::set_app_id`].
#[doc(hidden)] pub fn normalize_app_id(id: Option<&str>) -> Option<String> {
    id.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Resolves the desktop application id for a window: an explicit non-blank per-window override
/// (`App::app_id` / `WindowSpec::app_id`) takes precedence over the process-wide `rune::set_app_id`.
#[cfg(any(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn effective_app_id<'a>(window: Option<&'a str>, process: Option<&'a str>) -> Option<&'a str> {
    window.map(str::trim).filter(|id| !id.is_empty()).or(process)
}

/// Applies the resolved Wayland `app_id` and X11 `WM_CLASS` to winit window creation attributes.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn apply_unix_app_id(mut attrs: winit::window::WindowAttributes, window: Option<&str>, process: Option<&str>) -> winit::window::WindowAttributes {
    if let Some(id) = effective_app_id(window, process) {
        attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, id, id);
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        { attrs = winit::platform::x11::WindowAttributesExtX11::with_name(attrs, id, id); }
    }
    attrs
}

/// Derives a window title from a represented file path without touching the filesystem.
/// Returns the final path component when available, falling back to the full path string for
/// root/dot paths, or `None` when empty.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn represented_file_title(path: &std::path::Path) -> Option<String> {
    if path.as_os_str().is_empty() { return None; }
    Some(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned()))
}

/// Whether `path` explicitly indicates a directory via a trailing slash, avoiding filesystem
/// `stat` calls when constructing `NSURL::fileURLWithPath_isDirectory`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn represented_path_is_dir(path: &std::path::Path) -> bool { path.to_string_lossy().ends_with('/') }

#[doc(hidden)] pub mod linux;
#[doc(hidden)] pub mod macos;
mod present;
#[doc(hidden)] pub mod windows;
pub use linux::LinuxWindowOptions;
pub use windows::WindowsWindowOptions;

#[cfg(any(test, feature = "test-hooks"))]
impl WindowOptions {
    #[doc(hidden)] pub fn macos_options(&self) -> MacWindowOptions {
        self.extra.as_ref().and_then(|e| e.native.clone()).unwrap_or_default()
    }
    #[doc(hidden)] pub fn windows_options(&self) -> WindowsWindowOptions {
        self.extra.as_ref().and_then(|e| e.windows.clone()).unwrap_or_default()
    }
    #[doc(hidden)] pub fn linux_options(&self) -> LinuxWindowOptions {
        self.extra.as_ref().and_then(|e| e.linux).unwrap_or_default()
    }
    #[doc(hidden)] pub fn resize_edges_override(&self) -> Option<super::ResizeEdges> {
        self.extra.as_ref().and_then(|e| e.resize_edges)
    }
    #[doc(hidden)] pub fn transient_spec(&self) -> super::TransientSpec {
        self.extra.as_ref().map(|e| e.transient.clone()).unwrap_or_default()
    }
}
