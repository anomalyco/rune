//! Lazy `OnceLock` host hook tables decoupling `crate::runtime` from `crate::platform`,
//! `crate::window`, `crate::frame::{profile, live_log, surface_stats}`, `rune_win32`, and
//! desktop-shell registration/dispatch entrypoints.
//!
//! While `runtime` still lives inside the `rune` crate, first access lazily registers the
//! default callbacks through `runtime::host_hooks_bootstrap` via `OnceLock::get_or_init`. When
//! `rune-runtime` extracts into its own crate, only `host_hooks_bootstrap.rs` moves into
//! `crates/rune/src/lib.rs` (or into the host crate) to call [`register_platform`],
//! [`register_window`], [`register_share_host`], and [`register_subtree_cpu`] directly.
//!
//! [`ShareHostHooks`] and [`SubtreeCpuHooks`] stay in their own `OnceLock` slots initialized only
//! on first use so apps without share sheets or CPU subtree captures keep dead-stripping intact
//! under Thin LTO.

#![forbid(unsafe_code)]

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use rune_core::system_prefs::SystemScrollBars;
use rune_el::QuitReason;
use rune_el::el::SharedWindowRequest;
#[cfg(feature = "desktop-shell")]
use rune_el::open_path::{OpenPathError, OpenWithRequest, PathRequest};

use crate::frame::profile::Phase;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;
use crate::runtime::{HostState, RuntimeCore};

/// Platform preferences, OS probes, and service triggers supplied by the host crate.
pub(crate) struct PlatformRuntimeHooks {
    // System preferences & locale.
    #[cfg(any(feature = "a11y-tree", test, target_os = "windows"))]
    pub(crate) current_hour_cycle: fn() -> crate::HourCycle,
    pub(crate) cached_hour_cycle: fn() -> crate::HourCycle,
    pub(crate) hour_cycle_is_cached: fn() -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) hour_cycle_setting_gen: fn() -> u64,
    #[cfg(any(test, target_os = "windows", target_os = "android"))]
    pub(crate) cached_languages: fn() -> &'static [String],
    #[cfg(target_os = "windows")]
    pub(crate) languages_setting_gen: fn() -> u64,
    #[cfg(target_os = "windows")]
    pub(crate) languages_is_cached: fn() -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) system_languages: fn() -> Vec<String>,
    pub(crate) scroll_bars_scope_enter: fn(SystemScrollBars, u64),
    pub(crate) scroll_bars_scope_exit: fn(),
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) reduced_motion: fn() -> bool,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) caret_blink_current: fn() -> Option<crate::platform::caret_blink::CaretBlinkTiming>,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) contrast: fn() -> Option<crate::SystemContrast>,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) increased_contrast_with: fn(bool) -> bool,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) text_scale_current: fn() -> f32,
    pub(crate) text_scale_sanitize: fn(f32) -> f32,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) reduced_transparency: fn() -> bool,
    pub(crate) contrast_preset: fn() -> Option<crate::SystemContrast>,
    pub(crate) increased_contrast_preset: fn() -> bool,
    pub(crate) reduced_transparency_preset: fn() -> bool,
    pub(crate) text_scale_preset: fn() -> Option<f32>,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) bold_text: fn() -> bool,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) button_shapes: fn() -> bool,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) differentiate_without_color: fn() -> bool,
    #[cfg(any(feature = "a11y-tree", test))]
    pub(crate) invert_colors: fn() -> bool,
    pub(crate) has_rtl_keyboard_layout: fn() -> bool,

    // OS probes & browser history/URL.
    #[cfg(target_os = "windows")]
    pub(crate) win32_tablet_setting_gen: fn() -> u64,
    #[cfg(target_os = "windows")]
    pub(crate) win32_system_tablet_mode: fn() -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) win32_access_key_cues: fn() -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) win32_wheel_scroll_chars: fn(bool) -> Option<u32>,
    #[cfg(target_os = "linux")]
    pub(crate) wayland_primary_dispatch_pending: fn() -> bool,
    #[cfg(target_os = "linux")]
    pub(crate) wayland_primary_needs_wake: fn() -> bool,
    #[cfg(target_os = "ios")]
    pub(crate) ios_register_remote_notifications: fn(),
    pub(crate) take_foreground_requests: fn() -> Vec<crate::ForegroundRequest>,
    pub(crate) live_page_url_gen: fn() -> u64,
    pub(crate) live_page_url: fn() -> Option<Rc<str>>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) web_current_url: fn() -> Option<String>,
    pub(crate) resolve_same_origin: fn(Option<&str>, &str) -> Option<String>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) web_push_url_resolved: fn(&str) -> Result<String, String>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) web_replace_url_resolved: fn(&str) -> Result<String, String>,

    // Lazy service triggers & URL dispatch.
    pub(crate) ensure_el_hooks: fn(),
    pub(crate) clipboard_flush_memory: fn(&mut RuntimeCore),
    pub(crate) register_clipboard: fn(),
    #[cfg(feature = "text-edit")]
    pub(crate) register_drag_out: fn(),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    pub(crate) ensure_drag_out_portal_probe: fn(),
    pub(crate) register_popup_menu: fn(),
    pub(crate) popup_menu_supported: fn() -> bool,
    pub(crate) open_url_system: fn(&rune_el::open_url::Link) -> Result<(), crate::OpenUrlError>,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    ))]
    pub(crate) open_url_system_with_token:
        fn(&rune_el::open_url::Link, Option<&str>) -> Result<(), crate::OpenUrlError>,
    pub(crate) url_scheme_dispatch_native: fn(crate::open_url::scheme::Request),
    pub(crate) url_scheme_dispatch_headless: fn(&mut HostState, crate::open_url::scheme::Request),
    #[cfg(feature = "desktop-shell")]
    pub(crate) open_path_native: fn(PathRequest) -> Result<(), OpenPathError>,
    #[cfg(feature = "desktop-shell")]
    pub(crate) open_with_path_native: fn(OpenWithRequest) -> Result<(), OpenPathError>,
}

/// Window- and frame-level host hooks supplied by the host crate.
pub(crate) struct WindowRuntimeHooks {
    pub(crate) app_color_scheme: fn() -> crate::ColorScheme,
    pub(crate) read_surface_stats: fn(&Mutex<crate::SurfaceStats>) -> crate::SurfaceStats,
    pub(crate) frame_profile_enter: fn(Phase) -> u8,
    pub(crate) frame_profile_exit: fn(u8),
    pub(crate) install_text_profile_hook: fn(),
    #[cfg(feature = "frame-profile")]
    pub(crate) live_log_waker: fn(&'static std::panic::Location<'static>, std::time::Duration),
    pub(crate) with_scoped_quitting: fn(QuitReason, &mut dyn FnMut()),
    pub(crate) reject_shared_window_requests: fn(&[SharedWindowRequest], &str),
}

/// Lazy CPU subtree-capture callback supplied by the host crate on first use.
pub(crate) struct SubtreeCpuHooks {
    pub(crate) paint_prepared_subtree_pixels: fn(
        &crate::render::SubtreeCapture,
        &str,
        &mut crate::text::Atlas,
        &crate::pixels::ImageAtlas,
    ) -> Result<crate::Pixels, String>,
}

/// Lazy host share-sheet callbacks with `&winit::window::Window` erased to `&dyn Any`.
///
/// Populated only when `runtime::hooks::shell` initializes `SHARE_HOOK`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) struct ShareHostHooks {
    pub(crate) show_in_window: fn(&mut RuntimeCore, Option<&dyn Any>, Waker) -> bool,
    #[cfg(target_os = "macos")]
    pub(crate) forget_native: fn(&rune_el::runtime_pods::share::Sharing),
}

static PLATFORM: OnceLock<PlatformRuntimeHooks> = OnceLock::new();
static WINDOW: OnceLock<WindowRuntimeHooks> = OnceLock::new();
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOST: OnceLock<ShareHostHooks> = OnceLock::new();
static SUBTREE_CPU: OnceLock<SubtreeCpuHooks> = OnceLock::new();

/// Registers the platform runtime hook table; the first registration wins.
pub(crate) fn register_platform(hooks: PlatformRuntimeHooks) -> &'static PlatformRuntimeHooks {
    PLATFORM.get_or_init(|| hooks)
}

/// Registers the window runtime hook table; the first registration wins.
pub(crate) fn register_window(hooks: WindowRuntimeHooks) -> &'static WindowRuntimeHooks {
    WINDOW.get_or_init(|| hooks)
}

/// Registers the lazy share-sheet host hook table; the first registration wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn register_share_host(hooks: ShareHostHooks) -> &'static ShareHostHooks {
    SHARE_HOST.get_or_init(|| hooks)
}

/// Registers the lazy CPU subtree-capture hook table; the first registration wins.
pub(crate) fn register_subtree_cpu(hooks: SubtreeCpuHooks) -> &'static SubtreeCpuHooks {
    SUBTREE_CPU.get_or_init(|| hooks)
}

#[inline(always)]
fn platform() -> &'static PlatformRuntimeHooks {
    if let Some(hooks) = PLATFORM.get() {
        return hooks;
    }
    super::host_hooks_bootstrap::ensure_platform()
}

#[inline(always)]
fn window() -> &'static WindowRuntimeHooks {
    if let Some(hooks) = WINDOW.get() {
        return hooks;
    }
    super::host_hooks_bootstrap::ensure_window()
}

/// Returns the lazy share-sheet host callbacks, populating them on first share registration.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn share_host() -> &'static ShareHostHooks {
    if let Some(hooks) = SHARE_HOST.get() {
        return hooks;
    }
    super::host_hooks_bootstrap::ensure_share_host()
}

#[inline]
fn subtree_cpu() -> &'static SubtreeCpuHooks {
    if let Some(hooks) = SUBTREE_CPU.get() {
        return hooks;
    }
    super::host_hooks_bootstrap::ensure_subtree_cpu()
}

/// Thread-local guard restoring the active view scroll-bar preference scope on drop.
#[must_use]
pub(crate) struct ScrollBarsScope {
    _not_send: PhantomData<*const ()>,
}

impl Drop for ScrollBarsScope {
    #[inline]
    fn drop(&mut self) {
        if let Some(hooks) = PLATFORM.get() {
            (hooks.scroll_bars_scope_exit)();
        }
    }
}

/// Thread-local guard closing a `frame::profile` phase entered via [`frame_profile_scope`].
#[must_use]
pub(crate) struct ProfileScope {
    token: u8,
    _not_send: PhantomData<*const ()>,
}

impl Drop for ProfileScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.token != 0
            && let Some(hooks) = WINDOW.get()
        {
            (hooks.frame_profile_exit)(self.token);
        }
    }
}

#[cfg(any(feature = "a11y-tree", test, target_os = "windows"))]
#[inline]
pub(crate) fn current_hour_cycle() -> crate::HourCycle {
    (platform().current_hour_cycle)()
}

#[inline]
pub(crate) fn cached_hour_cycle() -> crate::HourCycle {
    (platform().cached_hour_cycle)()
}

#[inline]
pub(crate) fn hour_cycle_is_cached() -> bool {
    (platform().hour_cycle_is_cached)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn hour_cycle_setting_gen() -> u64 {
    (platform().hour_cycle_setting_gen)()
}

#[cfg(any(test, target_os = "windows", target_os = "android"))]
#[inline]
pub(crate) fn cached_languages() -> &'static [String] {
    (platform().cached_languages)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn languages_setting_gen() -> u64 {
    (platform().languages_setting_gen)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn languages_is_cached() -> bool {
    (platform().languages_is_cached)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn system_languages() -> Vec<String> {
    (platform().system_languages)()
}

#[inline]
pub(crate) fn scroll_bars_scope(bars: SystemScrollBars, runtime_id: u64) -> ScrollBarsScope {
    (platform().scroll_bars_scope_enter)(bars, runtime_id);
    ScrollBarsScope {
        _not_send: PhantomData,
    }
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn reduced_motion() -> bool {
    (platform().reduced_motion)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn caret_blink_current() -> Option<crate::platform::caret_blink::CaretBlinkTiming> {
    (platform().caret_blink_current)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn contrast() -> Option<crate::SystemContrast> {
    (platform().contrast)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn increased_contrast_with(has_contrast: bool) -> bool {
    (platform().increased_contrast_with)(has_contrast)
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn text_scale_current() -> f32 {
    (platform().text_scale_current)()
}

#[inline]
pub(crate) fn sanitize_text_scale(scale: f32) -> f32 {
    (platform().text_scale_sanitize)(scale)
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn reduced_transparency() -> bool {
    (platform().reduced_transparency)()
}

#[inline]
pub(crate) fn contrast_preset() -> Option<crate::SystemContrast> {
    (platform().contrast_preset)()
}

#[inline]
pub(crate) fn increased_contrast_preset() -> bool {
    (platform().increased_contrast_preset)()
}

#[inline]
pub(crate) fn reduced_transparency_preset() -> bool {
    (platform().reduced_transparency_preset)()
}

#[inline]
pub(crate) fn text_scale_preset() -> Option<f32> {
    (platform().text_scale_preset)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn bold_text() -> bool {
    (platform().bold_text)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn button_shapes() -> bool {
    (platform().button_shapes)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn differentiate_without_color() -> bool {
    (platform().differentiate_without_color)()
}

#[cfg(any(feature = "a11y-tree", test))]
#[inline]
pub(crate) fn invert_colors() -> bool {
    (platform().invert_colors)()
}

#[inline]
pub(crate) fn has_rtl_keyboard_layout() -> bool {
    (platform().has_rtl_keyboard_layout)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn win32_tablet_setting_gen() -> u64 {
    (platform().win32_tablet_setting_gen)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn win32_system_tablet_mode() -> bool {
    (platform().win32_system_tablet_mode)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn win32_access_key_cues() -> bool {
    (platform().win32_access_key_cues)()
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn win32_wheel_scroll_chars(horizontal: bool) -> Option<u32> {
    (platform().win32_wheel_scroll_chars)(horizontal)
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn wayland_primary_dispatch_pending() -> bool {
    (platform().wayland_primary_dispatch_pending)()
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn wayland_primary_needs_wake() -> bool {
    (platform().wayland_primary_needs_wake)()
}

#[cfg(target_os = "ios")]
#[inline]
pub(crate) fn ios_register_remote_notifications() {
    (platform().ios_register_remote_notifications)();
}

#[inline]
pub(crate) fn take_foreground_requests() -> Vec<crate::ForegroundRequest> {
    (platform().take_foreground_requests)()
}

#[inline]
pub(crate) fn live_page_url_gen() -> u64 {
    (platform().live_page_url_gen)()
}

#[inline]
pub(crate) fn live_page_url() -> Option<Rc<str>> {
    (platform().live_page_url)()
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn web_current_url() -> Option<String> {
    (platform().web_current_url)()
}

#[inline]
pub(crate) fn resolve_same_origin(base: Option<&str>, target: &str) -> Option<String> {
    (platform().resolve_same_origin)(base, target)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn web_push_url_resolved(url: &str) -> Result<String, String> {
    (platform().web_push_url_resolved)(url)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn web_replace_url_resolved(url: &str) -> Result<String, String> {
    (platform().web_replace_url_resolved)(url)
}

#[inline]
pub(crate) fn ensure_el_hooks() {
    (platform().ensure_el_hooks)();
}

#[inline]
pub(crate) fn clipboard_flush_memory(rt: &mut RuntimeCore) {
    (platform().clipboard_flush_memory)(rt);
}

#[inline]
pub(crate) fn register_clipboard() {
    (platform().register_clipboard)();
}

#[cfg(feature = "text-edit")]
#[inline]
pub(crate) fn register_drag_out() {
    (platform().register_drag_out)();
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
pub(crate) fn ensure_drag_out_portal_probe() {
    (platform().ensure_drag_out_portal_probe)();
}

#[inline]
pub(crate) fn register_popup_menu() {
    (platform().register_popup_menu)();
}

#[inline]
pub(crate) fn popup_menu_supported() -> bool {
    (platform().popup_menu_supported)()
}

#[inline]
pub(crate) fn open_url_system(link: &rune_el::open_url::Link) -> Result<(), crate::OpenUrlError> {
    (platform().open_url_system)(link)
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
))]
#[inline]
pub(crate) fn open_url_system_with_token(
    link: &rune_el::open_url::Link,
    token: Option<&str>,
) -> Result<(), crate::OpenUrlError> {
    (platform().open_url_system_with_token)(link, token)
}

#[inline]
pub(crate) fn url_scheme_dispatch_native(request: crate::open_url::scheme::Request) {
    (platform().url_scheme_dispatch_native)(request);
}

#[inline]
pub(crate) fn url_scheme_dispatch_headless(
    host: &mut HostState,
    request: crate::open_url::scheme::Request,
) {
    (platform().url_scheme_dispatch_headless)(host, request);
}

#[cfg(feature = "desktop-shell")]
#[inline]
pub(crate) fn open_path_native(request: PathRequest) -> Result<(), OpenPathError> {
    (platform().open_path_native)(request)
}

#[cfg(feature = "desktop-shell")]
#[inline]
pub(crate) fn open_with_path_native(request: OpenWithRequest) -> Result<(), OpenPathError> {
    (platform().open_with_path_native)(request)
}

#[inline]
pub(crate) fn app_color_scheme() -> crate::ColorScheme {
    (window().app_color_scheme)()
}

#[inline]
pub(crate) fn read_surface_stats(shared: &Mutex<crate::SurfaceStats>) -> crate::SurfaceStats {
    (window().read_surface_stats)(shared)
}

#[inline(always)]
pub(crate) fn frame_profile_scope(phase: Phase) -> ProfileScope {
    let token = (window().frame_profile_enter)(phase);
    ProfileScope {
        token,
        _not_send: PhantomData,
    }
}

#[inline]
pub(crate) fn install_text_profile_hook() {
    (window().install_text_profile_hook)();
}

#[cfg(feature = "frame-profile")]
#[inline]
pub(crate) fn live_log_waker(
    at: &'static std::panic::Location<'static>,
    wait: std::time::Duration,
) {
    (window().live_log_waker)(at, wait);
}

/// Runs `f` with the host thread-local quit scope set to `Quitting(reason)`, restoring the
/// previous scope on return or unwind.
#[inline]
pub(crate) fn with_scoped_quitting(reason: QuitReason, f: impl FnOnce()) {
    let mut f = Some(f);
    (window().with_scoped_quitting)(reason, &mut || {
        if let Some(f) = f.take() {
            f();
        }
    });
}

/// Consumes and closes the handle of every pending [`SharedWindowRequest`] with `reason`.
#[inline]
pub(crate) fn reject_shared_window_requests(requests: &[SharedWindowRequest], reason: &str) {
    (window().reject_shared_window_requests)(requests, reason);
}

#[inline]
pub(crate) fn paint_prepared_subtree_pixels(
    capture: &crate::render::SubtreeCapture,
    key: &str,
    atlas: &mut crate::text::Atlas,
    images: &crate::pixels::ImageAtlas,
) -> Result<crate::Pixels, String> {
    (subtree_cpu().paint_prepared_subtree_pixels)(capture, key, atlas, images)
}
