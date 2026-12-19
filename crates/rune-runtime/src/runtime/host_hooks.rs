//! Lazy `OnceLock` host hook tables decoupling `rune-runtime` from `crate::platform`,
//! `crate::window`, `crate::frame::{profile, live_log, surface_stats}`, `rune_win32`, and
//! desktop-shell registration/dispatch entrypoints.
//!
//! `rune` registers lazy `fn()` bootstrap pointers (via `register_*_bootstrap`) or populates the
//! tables directly (via `register_*`). [`ShareHostHooks`] and [`SubtreeCpuHooks`] stay in their
//! own `OnceLock` slots initialized only on first use so apps without share sheets or CPU subtree
//! captures keep dead-stripping intact under Thin LTO. When a caller invokes `rune-runtime` without
//! `rune` (for example standalone `rune-runtime` unit tests), getters return safe non-poisoning
//! fallback tables without locking out later host registration.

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
use rune_el::open_path::{OpenPathError, OpenWithReply, OpenWithRequest, PathRequest, TrashError, TrashReply};

use crate::frame::profile::Phase;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;
use crate::runtime::{HostState, RuntimeCore};

/// Platform preferences, OS probes, and service triggers supplied by the host crate.
#[doc(hidden)]
pub struct PlatformRuntimeHooks {
    // System preferences & locale.
    #[doc(hidden)]
    pub current_hour_cycle: fn() -> crate::HourCycle,
    #[doc(hidden)]
    pub cached_hour_cycle: fn() -> crate::HourCycle,
    #[doc(hidden)]
    pub hour_cycle_is_cached: fn() -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub hour_cycle_setting_gen: fn() -> u64,
    #[doc(hidden)]
    pub cached_languages: fn() -> &'static [String],
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub languages_setting_gen: fn() -> u64,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub languages_is_cached: fn() -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub system_languages: fn() -> Vec<String>,
    #[doc(hidden)]
    pub scroll_bars_scope_enter: fn(SystemScrollBars, u64),
    #[doc(hidden)]
    pub scroll_bars_scope_exit: fn(),
    #[doc(hidden)]
    pub reduced_motion: fn() -> bool,
    #[doc(hidden)]
    pub caret_blink_current: fn() -> Option<crate::platform::caret_blink::CaretBlinkTiming>,
    #[doc(hidden)]
    pub contrast: fn() -> Option<crate::SystemContrast>,
    #[doc(hidden)]
    pub increased_contrast_with: fn(bool) -> bool,
    #[doc(hidden)]
    pub text_scale_current: fn() -> f32,
    #[doc(hidden)]
    pub text_scale_sanitize: fn(f32) -> f32,
    #[doc(hidden)]
    pub reduced_transparency: fn() -> bool,
    #[doc(hidden)]
    pub contrast_preset: fn() -> Option<crate::SystemContrast>,
    #[doc(hidden)]
    pub increased_contrast_preset: fn() -> bool,
    #[doc(hidden)]
    pub reduced_transparency_preset: fn() -> bool,
    #[doc(hidden)]
    pub text_scale_preset: fn() -> Option<f32>,
    #[doc(hidden)]
    pub bold_text: fn() -> bool,
    #[doc(hidden)]
    pub button_shapes: fn() -> bool,
    #[doc(hidden)]
    pub differentiate_without_color: fn() -> bool,
    #[doc(hidden)]
    pub invert_colors: fn() -> bool,
    #[doc(hidden)]
    pub has_rtl_keyboard_layout: fn() -> bool,

    // OS probes & browser history/URL.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub win32_tablet_setting_gen: fn() -> u64,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub win32_system_tablet_mode: fn() -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub win32_access_key_cues: fn() -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub win32_wheel_scroll_chars: fn(bool) -> Option<u32>,
    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub wayland_primary_dispatch_pending: fn() -> bool,
    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub wayland_primary_needs_wake: fn() -> bool,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    #[doc(hidden)]
    pub ios_register_remote_notifications: fn(),
    #[doc(hidden)]
    pub take_foreground_requests: fn() -> Vec<crate::ForegroundRequest>,
    #[doc(hidden)]
    pub live_page_url_gen: fn() -> u64,
    #[doc(hidden)]
    pub live_page_url: fn() -> Option<Rc<str>>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_current_url: fn() -> Option<String>,
    #[doc(hidden)]
    pub resolve_same_origin: fn(Option<&str>, &str) -> Option<String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_push_url_resolved: fn(&str) -> Result<String, String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_replace_url_resolved: fn(&str) -> Result<String, String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_history_back: fn(),

    // Lazy service triggers & URL dispatch.
    #[doc(hidden)]
    pub ensure_el_hooks: fn(),
    #[doc(hidden)]
    pub clipboard_flush_memory: fn(&mut RuntimeCore),
    #[doc(hidden)]
    pub register_clipboard: fn(),
    #[cfg(feature = "text-edit")]
    #[doc(hidden)]
    pub register_drag_out: fn(),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[doc(hidden)]
    pub ensure_drag_out_portal_probe: fn(),
    #[doc(hidden)]
    pub register_popup_menu: fn(),
    #[doc(hidden)]
    pub popup_menu_supported: fn() -> bool,
    #[doc(hidden)]
    pub open_url_system: fn(&rune_el::open_url::Link) -> Result<(), crate::OpenUrlError>,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    ))]
    #[doc(hidden)]
    pub open_url_system_with_token:
        fn(&rune_el::open_url::Link, Option<&str>) -> Result<(), crate::OpenUrlError>,
    #[doc(hidden)]
    pub url_scheme_dispatch_native: fn(crate::open_url::scheme::Request),
    #[doc(hidden)]
    pub url_scheme_dispatch_headless: fn(&mut HostState, crate::open_url::scheme::Request),
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)]
    pub open_path_native: fn(PathRequest) -> Result<(), OpenPathError>,
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)]
    pub open_with_path_native: fn(OpenWithRequest, Option<OpenWithReply>) -> Result<(), OpenPathError>,
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)]
    pub trash_paths_native: fn(Vec<std::path::PathBuf>, TrashReply) -> Result<(), TrashError>,
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)]
    pub quick_look_path_native: fn(std::path::PathBuf) -> Result<(), OpenPathError>,
}

/// Window- and frame-level host hooks supplied by the host crate.
#[doc(hidden)]
pub struct WindowRuntimeHooks {
    #[doc(hidden)]
    pub app_color_scheme: fn() -> crate::ColorScheme,
    #[doc(hidden)]
    pub read_surface_stats: fn(&Mutex<crate::SurfaceStats>) -> crate::SurfaceStats,
    #[doc(hidden)]
    pub frame_profile_enter: fn(Phase) -> u8,
    #[doc(hidden)]
    pub frame_profile_exit: fn(u8),
    #[doc(hidden)]
    pub install_text_profile_hook: fn(),
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)]
    pub live_log_waker: fn(&'static std::panic::Location<'static>, std::time::Duration),
    #[doc(hidden)]
    pub with_scoped_quitting: fn(QuitReason, &mut dyn FnMut()),
    #[doc(hidden)]
    pub reject_shared_window_requests: fn(&[SharedWindowRequest], &str),
}

/// Lazy CPU subtree-capture callback supplied by the host crate on first use.
#[doc(hidden)]
pub struct SubtreeCpuHooks {
    #[doc(hidden)]
    pub paint_prepared_subtree_pixels: fn(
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
#[doc(hidden)]
pub struct ShareHostHooks {
    #[doc(hidden)]
    pub show_in_window: fn(&mut RuntimeCore, Option<&dyn Any>, Waker) -> bool,
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    pub forget_native: fn(&rune_el::runtime_pods::share::Sharing),
}

/// Headless media clock callbacks (`recorder` and `video`) supplied by the host crate when
/// `feature = "media"` is enabled.
#[cfg(feature = "media")]
#[doc(hidden)]
pub struct MediaHeadlessHooks {
    #[doc(hidden)]
    pub headless_reset: fn(),
    #[doc(hidden)]
    pub headless_frame: fn(f64),
}

fn default_ensure_el_hooks() {
    rune_el::hooks::register_text(rune_el::hooks::TextHooks {
        primary_extents: crate::text::primary_extents,
        add_font_checked: crate::text::full_faces::add_font_checked,
        add_static_font_checked: crate::text::full_faces::add_static_font_checked,
    });
    #[cfg(feature = "text-full")]
    rune_el::text::segmenter::register_words_hook(crate::text::segmenter::words);
}

fn default_sanitize_text_scale(scale: f32) -> f32 {
    rune_core::runtime_pods::text_scale::sanitize(scale)
        .unwrap_or(rune_core::runtime_pods::text_scale::DEFAULT)
}

fn default_open_url_unsupported(
    _link: &rune_el::open_url::Link,
) -> Result<(), crate::OpenUrlError> {
    Err(crate::OpenUrlError::Failed(
        "host URL opener is not registered".to_owned(),
    ))
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
))]
fn default_open_url_with_token_unsupported(
    link: &rune_el::open_url::Link,
    _token: Option<&str>,
) -> Result<(), crate::OpenUrlError> {
    default_open_url_unsupported(link)
}

static DEFAULT_PLATFORM: PlatformRuntimeHooks = PlatformRuntimeHooks {
    current_hour_cycle: || crate::HourCycle::H24,
    cached_hour_cycle: || crate::HourCycle::H24,
    hour_cycle_is_cached: || false,
    #[cfg(target_os = "windows")]
    hour_cycle_setting_gen: || 0,
    cached_languages: || &[],
    #[cfg(target_os = "windows")]
    languages_setting_gen: || 0,
    #[cfg(target_os = "windows")]
    languages_is_cached: || false,
    #[cfg(target_os = "windows")]
    system_languages: Vec::new,
    scroll_bars_scope_enter: |_, _| {},
    scroll_bars_scope_exit: || {},
    reduced_motion: || false,
    caret_blink_current: || None,
    contrast: || None,
    increased_contrast_with: |_| false,
    text_scale_current: || rune_core::runtime_pods::text_scale::DEFAULT,
    text_scale_sanitize: default_sanitize_text_scale,
    reduced_transparency: || false,
    contrast_preset: || None,
    increased_contrast_preset: || false,
    reduced_transparency_preset: || false,
    text_scale_preset: || None,
    bold_text: || false,
    button_shapes: || false,
    differentiate_without_color: || false,
    invert_colors: || false,
    has_rtl_keyboard_layout: || false,
    #[cfg(target_os = "windows")]
    win32_tablet_setting_gen: || 0,
    #[cfg(target_os = "windows")]
    win32_system_tablet_mode: || false,
    #[cfg(target_os = "windows")]
    win32_access_key_cues: || false,
    #[cfg(target_os = "windows")]
    win32_wheel_scroll_chars: |_| None,
    #[cfg(target_os = "linux")]
    wayland_primary_dispatch_pending: || false,
    #[cfg(target_os = "linux")]
    wayland_primary_needs_wake: || false,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    ios_register_remote_notifications: || {},
    take_foreground_requests: rune_el::runtime_pods::foreground::take_requests,
    live_page_url_gen: || 0,
    live_page_url: || None,
    #[cfg(target_arch = "wasm32")]
    web_current_url: || None,
    resolve_same_origin: |_, _| None,
    #[cfg(target_arch = "wasm32")]
    web_push_url_resolved: |_| Err("host web history is not registered".to_owned()),
    #[cfg(target_arch = "wasm32")]
    web_replace_url_resolved: |_| Err("host web history is not registered".to_owned()),
    #[cfg(target_arch = "wasm32")]
    web_history_back: || {},
    ensure_el_hooks: default_ensure_el_hooks,
    clipboard_flush_memory: |_| {},
    register_clipboard: || {},
    #[cfg(feature = "text-edit")]
    register_drag_out: || {},
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    ensure_drag_out_portal_probe: || {},
    register_popup_menu: || {},
    popup_menu_supported: || false,
    open_url_system: default_open_url_unsupported,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    ))]
    open_url_system_with_token: default_open_url_with_token_unsupported,
    url_scheme_dispatch_native: |_| {},
    url_scheme_dispatch_headless: |_, _| {},
    #[cfg(feature = "desktop-shell")]
    open_path_native: |_| Err(OpenPathError::Unsupported),
    #[cfg(feature = "desktop-shell")]
    open_with_path_native: |_, _| Err(OpenPathError::Unsupported),
    #[cfg(feature = "desktop-shell")]
    trash_paths_native: |_, reply| {
        reply.disarm();
        Err(TrashError::Unsupported)
    },
    #[cfg(feature = "desktop-shell")]
    quick_look_path_native: |_| Err(OpenPathError::Unsupported),
};

static DEFAULT_WINDOW: WindowRuntimeHooks = WindowRuntimeHooks {
    app_color_scheme: || crate::ColorScheme::System,
    read_surface_stats: rune_present::timing::surface_stats::read,
    frame_profile_enter: |_| 0,
    frame_profile_exit: |_| {},
    install_text_profile_hook: || {},
    #[cfg(feature = "frame-profile")]
    live_log_waker: |_, _| {},
    with_scoped_quitting: |_, f| f(),
    reject_shared_window_requests: |_, _| {},
};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static DEFAULT_SHARE_HOST: ShareHostHooks = ShareHostHooks {
    show_in_window: |_, _, _| false,
    #[cfg(target_os = "macos")]
    forget_native: |_| {},
};

static DEFAULT_SUBTREE_CPU: SubtreeCpuHooks = SubtreeCpuHooks {
    paint_prepared_subtree_pixels: |_, _, _, _| {
        Err("CPU subtree capture host hook is not registered".to_owned())
    },
};
#[cfg(feature = "media")]
static DEFAULT_MEDIA_HEADLESS: MediaHeadlessHooks = MediaHeadlessHooks {
    headless_reset: || {},
    headless_frame: |_| {},
};

static PLATFORM: OnceLock<PlatformRuntimeHooks> = OnceLock::new();
static WINDOW: OnceLock<WindowRuntimeHooks> = OnceLock::new();
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOST: OnceLock<ShareHostHooks> = OnceLock::new();
static SUBTREE_CPU: OnceLock<SubtreeCpuHooks> = OnceLock::new();
#[cfg(feature = "media")]
static MEDIA_HEADLESS: OnceLock<MediaHeadlessHooks> = OnceLock::new();

static PLATFORM_BOOTSTRAP: OnceLock<fn() -> &'static PlatformRuntimeHooks> = OnceLock::new();
static WINDOW_BOOTSTRAP: OnceLock<fn() -> &'static WindowRuntimeHooks> = OnceLock::new();
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOST_BOOTSTRAP: OnceLock<fn() -> &'static ShareHostHooks> = OnceLock::new();
static SUBTREE_CPU_BOOTSTRAP: OnceLock<fn() -> &'static SubtreeCpuHooks> = OnceLock::new();
#[cfg(feature = "media")]
static MEDIA_HEADLESS_BOOTSTRAP: OnceLock<fn() -> &'static MediaHeadlessHooks> = OnceLock::new();
#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
static HOT_DLOPEN_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
static RUNTIME_TOOLING_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
#[cfg(any(target_os = "android", target_os = "ios"))]
static MOBILE_INSPECT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy platform-hook bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_platform_bootstrap(boot: fn() -> &'static PlatformRuntimeHooks) {
    PLATFORM_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy window-hook bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_window_bootstrap(boot: fn() -> &'static WindowRuntimeHooks) {
    WINDOW_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy share-sheet host-hook bootstrap callback; the first registration wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub fn register_share_host_bootstrap(boot: fn() -> &'static ShareHostHooks) {
    SHARE_HOST_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy CPU subtree-capture bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_subtree_cpu_bootstrap(boot: fn() -> &'static SubtreeCpuHooks) {
    SUBTREE_CPU_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy headless-media bootstrap callback; the first registration wins.
#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_media_headless_bootstrap(boot: fn() -> &'static MediaHeadlessHooks) {
    MEDIA_HEADLESS_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy hot-reload dynamic-loader bootstrap callback; the first registration wins.
#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[doc(hidden)]
pub fn register_hot_dlopen_bootstrap(boot: fn()) {
    HOT_DLOPEN_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy runtime-tooling bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_runtime_tooling_bootstrap(boot: fn()) {
    RUNTIME_TOOLING_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the lazy mobile-inspect bootstrap callback; the first registration wins.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[doc(hidden)]
pub fn register_mobile_inspect_bootstrap(boot: fn()) {
    MOBILE_INSPECT_BOOTSTRAP.get_or_init(|| boot);
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn ensure_hot_dlopen_hooks() {
    if let Some(boot) = HOT_DLOPEN_BOOTSTRAP.get() {
        boot();
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn ensure_runtime_tooling_hooks() {
    if let Some(boot) = RUNTIME_TOOLING_BOOTSTRAP.get() {
        boot();
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn ensure_mobile_inspect_hooks() {
    if let Some(boot) = MOBILE_INSPECT_BOOTSTRAP.get() {
        boot();
    }
}

/// Registers the platform runtime hook table; the first registration wins.
#[doc(hidden)]
pub fn register_platform(hooks: PlatformRuntimeHooks) -> &'static PlatformRuntimeHooks {
    PLATFORM.get_or_init(|| hooks)
}

/// Registers the window runtime hook table; the first registration wins.
#[doc(hidden)]
pub fn register_window(hooks: WindowRuntimeHooks) -> &'static WindowRuntimeHooks {
    WINDOW.get_or_init(|| hooks)
}

/// Registers the lazy share-sheet host hook table; the first registration wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub fn register_share_host(hooks: ShareHostHooks) -> &'static ShareHostHooks {
    SHARE_HOST.get_or_init(|| hooks)
}

/// Registers the lazy CPU subtree-capture hook table; the first registration wins.
#[doc(hidden)]
pub fn register_subtree_cpu(hooks: SubtreeCpuHooks) -> &'static SubtreeCpuHooks {
    SUBTREE_CPU.get_or_init(|| hooks)
}

/// Registers the lazy headless-media hook table; the first registration wins.
#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_media_headless(hooks: MediaHeadlessHooks) -> &'static MediaHeadlessHooks {
    MEDIA_HEADLESS.get_or_init(|| hooks)
}

#[inline(always)]
fn platform() -> &'static PlatformRuntimeHooks {
    if let Some(hooks) = PLATFORM.get() {
        return hooks;
    }
    if let Some(boot) = PLATFORM_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_PLATFORM
}

#[inline(always)]
fn window() -> &'static WindowRuntimeHooks {
    if let Some(hooks) = WINDOW.get() {
        return hooks;
    }
    if let Some(boot) = WINDOW_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_WINDOW
}

/// Returns the lazy share-sheet host callbacks, populating them on first share registration.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)]
pub fn share_host() -> &'static ShareHostHooks {
    if let Some(hooks) = SHARE_HOST.get() {
        return hooks;
    }
    if let Some(boot) = SHARE_HOST_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_SHARE_HOST
}

#[inline]
fn subtree_cpu() -> &'static SubtreeCpuHooks {
    if let Some(hooks) = SUBTREE_CPU.get() {
        return hooks;
    }
    if let Some(boot) = SUBTREE_CPU_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_SUBTREE_CPU
}

#[cfg(feature = "media")]
#[inline(always)]
fn media_headless() -> &'static MediaHeadlessHooks {
    if let Some(hooks) = MEDIA_HEADLESS.get() {
        return hooks;
    }
    media_headless_cold()
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
fn media_headless_cold() -> &'static MediaHeadlessHooks {
    if MEDIA_HEADLESS_BOOTSTRAP.get().is_none() {
        ensure_el_hooks();
    }
    if let Some(hooks) = MEDIA_HEADLESS.get() {
        return hooks;
    }
    if let Some(boot) = MEDIA_HEADLESS_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_MEDIA_HEADLESS
}

/// Thread-local guard restoring the active view scroll-bar preference scope on drop.
#[must_use]
#[doc(hidden)]
pub struct ScrollBarsScope {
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
#[doc(hidden)]
pub struct ProfileScope {
    token: u8,
    _watchdog: crate::runtime::watchdog::PhaseGuard,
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

#[cfg(any(
    feature = "a11y-tree",
    test,
    feature = "test-helpers",
    target_os = "windows"
))]
#[inline]
#[doc(hidden)]
pub fn current_hour_cycle() -> crate::HourCycle {
    (platform().current_hour_cycle)()
}

#[inline]
#[doc(hidden)]
pub fn cached_hour_cycle() -> crate::HourCycle {
    (platform().cached_hour_cycle)()
}

#[inline]
#[doc(hidden)]
pub fn hour_cycle_is_cached() -> bool {
    (platform().hour_cycle_is_cached)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn hour_cycle_setting_gen() -> u64 {
    (platform().hour_cycle_setting_gen)()
}

#[cfg(any(
    test,
    feature = "test-helpers",
    target_os = "windows",
    target_os = "android"
))]
#[inline]
#[doc(hidden)]
pub fn cached_languages() -> &'static [String] {
    (platform().cached_languages)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn languages_setting_gen() -> u64 {
    (platform().languages_setting_gen)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn languages_is_cached() -> bool {
    (platform().languages_is_cached)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn system_languages() -> Vec<String> {
    (platform().system_languages)()
}

#[inline]
#[doc(hidden)]
pub fn scroll_bars_scope(bars: SystemScrollBars, runtime_id: u64) -> ScrollBarsScope {
    (platform().scroll_bars_scope_enter)(bars, runtime_id);
    ScrollBarsScope {
        _not_send: PhantomData,
    }
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn reduced_motion() -> bool {
    (platform().reduced_motion)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn caret_blink_current() -> Option<crate::platform::caret_blink::CaretBlinkTiming> {
    (platform().caret_blink_current)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn contrast() -> Option<crate::SystemContrast> {
    (platform().contrast)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn increased_contrast_with(has_contrast: bool) -> bool {
    (platform().increased_contrast_with)(has_contrast)
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn text_scale_current() -> f32 {
    (platform().text_scale_current)()
}

#[inline]
#[doc(hidden)]
pub fn sanitize_text_scale(scale: f32) -> f32 {
    (platform().text_scale_sanitize)(scale)
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn reduced_transparency() -> bool {
    (platform().reduced_transparency)()
}

#[inline]
#[doc(hidden)]
pub fn contrast_preset() -> Option<crate::SystemContrast> {
    (platform().contrast_preset)()
}

#[inline]
#[doc(hidden)]
pub fn increased_contrast_preset() -> bool {
    (platform().increased_contrast_preset)()
}

#[inline]
#[doc(hidden)]
pub fn reduced_transparency_preset() -> bool {
    (platform().reduced_transparency_preset)()
}

#[inline]
#[doc(hidden)]
pub fn text_scale_preset() -> Option<f32> {
    (platform().text_scale_preset)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn bold_text() -> bool {
    (platform().bold_text)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn button_shapes() -> bool {
    (platform().button_shapes)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn differentiate_without_color() -> bool {
    (platform().differentiate_without_color)()
}

#[cfg(any(feature = "a11y-tree", test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn invert_colors() -> bool {
    (platform().invert_colors)()
}

#[inline]
#[doc(hidden)]
pub fn has_rtl_keyboard_layout() -> bool {
    (platform().has_rtl_keyboard_layout)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn win32_tablet_setting_gen() -> u64 {
    (platform().win32_tablet_setting_gen)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn win32_system_tablet_mode() -> bool {
    (platform().win32_system_tablet_mode)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn win32_access_key_cues() -> bool {
    (platform().win32_access_key_cues)()
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn win32_wheel_scroll_chars(horizontal: bool) -> Option<u32> {
    (platform().win32_wheel_scroll_chars)(horizontal)
}

#[cfg(target_os = "linux")]
#[inline]
#[doc(hidden)]
pub fn wayland_primary_dispatch_pending() -> bool {
    (platform().wayland_primary_dispatch_pending)()
}

#[cfg(target_os = "linux")]
#[inline]
#[doc(hidden)]
pub fn wayland_primary_needs_wake() -> bool {
    (platform().wayland_primary_needs_wake)()
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
#[inline]
#[doc(hidden)]
pub fn ios_register_remote_notifications() {
    (platform().ios_register_remote_notifications)();
}

#[inline]
#[doc(hidden)]
pub fn take_foreground_requests() -> Vec<crate::ForegroundRequest> {
    (platform().take_foreground_requests)()
}

#[inline]
#[doc(hidden)]
pub fn live_page_url_gen() -> u64 {
    (platform().live_page_url_gen)()
}

#[inline]
#[doc(hidden)]
pub fn live_page_url() -> Option<Rc<str>> {
    (platform().live_page_url)()
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)]
pub fn web_current_url() -> Option<String> {
    (platform().web_current_url)()
}

#[inline]
#[doc(hidden)]
pub fn resolve_same_origin(base: Option<&str>, target: &str) -> Option<String> {
    (platform().resolve_same_origin)(base, target)
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)]
pub fn web_push_url_resolved(url: &str) -> Result<String, String> {
    (platform().web_push_url_resolved)(url)
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)]
pub fn web_replace_url_resolved(url: &str) -> Result<String, String> {
    (platform().web_replace_url_resolved)(url)
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)]
pub fn web_history_back() {
    (platform().web_history_back)();
}

#[inline]
#[doc(hidden)]
pub fn ensure_el_hooks() {
    (platform().ensure_el_hooks)();
}

#[inline]
#[doc(hidden)]
pub fn clipboard_flush_memory(rt: &mut RuntimeCore) {
    (platform().clipboard_flush_memory)(rt);
}

#[inline]
#[doc(hidden)]
pub fn register_clipboard() {
    (platform().register_clipboard)();
}

#[cfg(feature = "text-edit")]
#[inline]
#[doc(hidden)]
pub fn register_drag_out() {
    (platform().register_drag_out)();
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
#[doc(hidden)]
pub fn ensure_drag_out_portal_probe() {
    (platform().ensure_drag_out_portal_probe)();
}

#[inline]
#[doc(hidden)]
pub fn register_popup_menu() {
    (platform().register_popup_menu)();
}

#[inline]
#[doc(hidden)]
pub fn popup_menu_supported() -> bool {
    (platform().popup_menu_supported)()
}

#[inline]
#[doc(hidden)]
pub fn open_url_system(link: &rune_el::open_url::Link) -> Result<(), crate::OpenUrlError> {
    (platform().open_url_system)(link)
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
))]
#[inline]
#[doc(hidden)]
pub fn open_url_system_with_token(
    link: &rune_el::open_url::Link,
    token: Option<&str>,
) -> Result<(), crate::OpenUrlError> {
    (platform().open_url_system_with_token)(link, token)
}

#[inline]
#[doc(hidden)]
pub fn url_scheme_dispatch_native(request: crate::open_url::scheme::Request) {
    (platform().url_scheme_dispatch_native)(request);
}

#[inline]
#[doc(hidden)]
pub fn url_scheme_dispatch_headless(
    host: &mut HostState,
    request: crate::open_url::scheme::Request,
) {
    (platform().url_scheme_dispatch_headless)(host, request);
}

#[cfg(feature = "desktop-shell")]
#[inline]
#[doc(hidden)]
pub fn open_path_native(request: PathRequest) -> Result<(), OpenPathError> {
    (platform().open_path_native)(request)
}

#[cfg(feature = "desktop-shell")]
#[inline]
#[doc(hidden)]
pub fn open_with_path_native(
    request: OpenWithRequest,
    on_done: Option<OpenWithReply>,
) -> Result<(), OpenPathError> {
    (platform().open_with_path_native)(request, on_done)
}

#[cfg(feature = "desktop-shell")]
#[inline]
#[doc(hidden)]
pub fn trash_paths_native(
    paths: Vec<std::path::PathBuf>,
    reply: TrashReply,
) -> Result<(), TrashError> {
    (platform().trash_paths_native)(paths, reply)
}

#[cfg(feature = "desktop-shell")]
#[inline]
#[doc(hidden)]
pub fn quick_look_path_native(path: std::path::PathBuf) -> Result<(), OpenPathError> {
    (platform().quick_look_path_native)(path)
}

#[inline]
#[doc(hidden)]
pub fn app_color_scheme() -> crate::ColorScheme {
    (window().app_color_scheme)()
}

#[inline]
#[doc(hidden)]
pub fn read_surface_stats(shared: &Mutex<crate::SurfaceStats>) -> crate::SurfaceStats {
    (window().read_surface_stats)(shared)
}

#[inline(always)]
#[doc(hidden)]
pub fn frame_profile_scope(phase: Phase) -> ProfileScope {
    let _watchdog = crate::runtime::watchdog::enter_profile_phase(phase);
    let token = (window().frame_profile_enter)(phase);
    ProfileScope {
        token,
        _watchdog,
        _not_send: PhantomData,
    }
}

#[inline]
#[doc(hidden)]
pub fn install_text_profile_hook() {
    (window().install_text_profile_hook)();
}

#[cfg(feature = "frame-profile")]
#[inline]
#[doc(hidden)]
pub fn live_log_waker(at: &'static std::panic::Location<'static>, wait: std::time::Duration) {
    (window().live_log_waker)(at, wait);
}

/// Runs `f` with the host thread-local quit scope set to `Quitting(reason)`, restoring the
/// previous scope on return or unwind.
#[inline]
#[doc(hidden)]
pub fn with_scoped_quitting(reason: QuitReason, f: impl FnOnce()) {
    let mut f = Some(f);
    (window().with_scoped_quitting)(reason, &mut || {
        if let Some(f) = f.take() {
            f();
        }
    });
}

/// Consumes and closes the handle of every pending [`SharedWindowRequest`] with `reason`.
#[inline]
#[doc(hidden)]
pub fn reject_shared_window_requests(requests: &[SharedWindowRequest], reason: &str) {
    (window().reject_shared_window_requests)(requests, reason);
}

#[inline]
#[doc(hidden)]
pub fn paint_prepared_subtree_pixels(
    capture: &crate::render::SubtreeCapture,
    key: &str,
    atlas: &mut crate::text::Atlas,
    images: &crate::pixels::ImageAtlas,
) -> Result<crate::Pixels, String> {
    (subtree_cpu().paint_prepared_subtree_pixels)(capture, key, atlas, images)
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)]
pub fn media_headless_reset() {
    (media_headless().headless_reset)();
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)]
pub fn media_headless_frame(clock: f64) {
    (media_headless().headless_frame)(clock);
}
