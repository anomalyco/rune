//! Default fallback host hook tables, lazy bootstrap registration entrypoints, and
//! `#[cold] #[inline(never)]` slow-path initializers for `host_hooks`.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

#[cfg(feature = "desktop-shell")]
use rune_el::open_path::{OpenPathError, TrashError};

#[cfg(feature = "media")]
use super::{MEDIA_HEADLESS, MediaHeadlessHooks};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::{AUTH_SESSION_HOST, AuthSessionHostHooks, SHARE_HOST, ShareHostHooks};
use super::{
    PLATFORM, PlatformRuntimeHooks, SUBTREE_CPU, SubtreeCpuHooks, WINDOW, WindowRuntimeHooks,
};

fn default_ensure_el_hooks() {
    rune_el::hooks::register_text(rune_el::hooks::TextHooks {
        primary_extents: crate::text::primary_extents,
        add_font_checked: crate::text::full_faces::add_font_checked,
        add_font_with_checked: crate::text::full_faces::add_font_with_checked,
        add_static_font_checked: crate::text::full_faces::add_static_font_checked,
        add_static_font_with_checked: crate::text::full_faces::add_static_font_with_checked,
    });
    #[cfg(feature = "text-full")]
    rune_el::text::segmenter::register_words_hook(crate::text::segmenter::words);
}

fn default_sanitize_text_scale(scale: f32) -> f32 {
    rune_core::runtime_pods::text_scale::sanitize(scale)
        .unwrap_or(rune_core::runtime_pods::text_scale::DEFAULT)
}

#[cold]
#[inline(never)]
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
#[cold]
#[inline(never)]
fn default_open_url_with_token_unsupported(
    link: &rune_el::open_url::Link,
    _token: Option<&str>,
    _on_done: Option<rune_el::open_url::OpenUrlReply>,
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
    natural_scrolling: || None,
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
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    ios_unregister_remote_notifications: || {},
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
    #[cfg(all(
        feature = "desktop-shell",
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    ))]
    open_path_native_with_token: |_, _| Err(OpenPathError::Unsupported),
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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static DEFAULT_AUTH_SESSION_HOST: AuthSessionHostHooks = AuthSessionHostHooks {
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

static PLATFORM_BOOTSTRAP: OnceLock<fn() -> &'static PlatformRuntimeHooks> = OnceLock::new();
static WINDOW_BOOTSTRAP: OnceLock<fn() -> &'static WindowRuntimeHooks> = OnceLock::new();
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOST_BOOTSTRAP: OnceLock<fn() -> &'static ShareHostHooks> = OnceLock::new();
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static AUTH_SESSION_HOST_BOOTSTRAP: OnceLock<fn() -> &'static AuthSessionHostHooks> = OnceLock::new();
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

/// Registers the lazy auth-session host-hook bootstrap callback; the first registration wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub fn register_auth_session_host_bootstrap(boot: fn() -> &'static AuthSessionHostHooks) {
    AUTH_SESSION_HOST_BOOTSTRAP.get_or_init(|| boot);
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

/// Registers the lazy auth-session host hook table; the first registration wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub fn register_auth_session_host(hooks: AuthSessionHostHooks) -> &'static AuthSessionHostHooks {
    AUTH_SESSION_HOST.get_or_init(|| hooks)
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

#[cold]
#[inline(never)]
pub(super) fn platform_cold() -> &'static PlatformRuntimeHooks {
    if let Some(boot) = PLATFORM_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_PLATFORM
}

#[cold]
#[inline(never)]
pub(super) fn window_cold() -> &'static WindowRuntimeHooks {
    if let Some(boot) = WINDOW_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_WINDOW
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
pub(super) fn share_host_cold() -> &'static ShareHostHooks {
    if let Some(boot) = SHARE_HOST_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_SHARE_HOST
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
pub(super) fn auth_session_host_cold() -> &'static AuthSessionHostHooks {
    if let Some(boot) = AUTH_SESSION_HOST_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_AUTH_SESSION_HOST
}

#[cold]
#[inline(never)]
pub(super) fn subtree_cpu_cold() -> &'static SubtreeCpuHooks {
    if let Some(boot) = SUBTREE_CPU_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_SUBTREE_CPU
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
pub(super) fn media_headless_cold() -> &'static MediaHeadlessHooks {
    if MEDIA_HEADLESS_BOOTSTRAP.get().is_none() {
        super::ensure_el_hooks();
    }
    if let Some(hooks) = MEDIA_HEADLESS.get() {
        return hooks;
    }
    if let Some(boot) = MEDIA_HEADLESS_BOOTSTRAP.get() {
        return boot();
    }
    &DEFAULT_MEDIA_HEADLESS
}
