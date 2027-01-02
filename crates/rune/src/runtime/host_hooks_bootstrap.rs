//! Default host registration for [`rune_runtime::runtime::host_hooks`] supplied by `rune`.
//!
//! Registers lazy `fn()` bootstrap pointers (rather than eagerly populating every hook table) so
//! apps without share sheets or CPU subtree captures keep dead-stripping intact under Thin LTO.
//! Installed both from `crate::init_rune_el_hooks_cold` (covering `wasm32` via `App`,
//! `platform::web::ensure_target_host_hooks`, and all shell entry points) and from a pre-main
//! native constructor so standalone `rune::Runtime::new` calls (including unit/integration tests
//! and downstream callers) observe host hooks automatically. On `wasm32` (where `wasm-ld` has no
//! `.init_array` auto-constructor), standalone callers constructing `rune::Runtime::new` directly
//! without `App` or `platform::web` must call `rune::ensure_el_hooks()` first (matching the
//! `#9032` `HOST_HOOKS` contract so `rune::Runtime<S>` stays type-identical to
//! `rune_runtime::Runtime<S>`).

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::any::Any;
use std::cell::RefCell;

use rune_core::system_prefs::SystemScrollBars;
#[cfg(all(
    feature = "media",
    any(not(target_arch = "wasm32"), feature = "headless", test),
))]
use rune_runtime::runtime::host_hooks::MediaHeadlessHooks;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use rune_runtime::runtime::host_hooks::{AuthSessionHostHooks, ShareHostHooks};
use rune_runtime::runtime::host_hooks::{
    PlatformRuntimeHooks, SubtreeCpuHooks, WindowRuntimeHooks,
};

rune_core::tls::thread_local! {
    static SCROLL_BAR_SCOPES: RefCell<Vec<crate::platform::scroll_bars::Scope>> =
        const { RefCell::new(Vec::new()) };
}

fn scroll_bars_scope_enter(bars: SystemScrollBars, runtime_id: u64) {
    let scope = crate::platform::scroll_bars::scope(bars, runtime_id);
    SCROLL_BAR_SCOPES.with_borrow_mut(|scopes| scopes.push(scope));
}

fn scroll_bars_scope_exit() {
    let scope = SCROLL_BAR_SCOPES
        .try_with(|scopes| scopes.borrow_mut().pop())
        .ok()
        .flatten();
    drop(scope);
}

fn sanitize_text_scale(scale: f32) -> f32 {
    crate::platform::text_scale::sanitize(scale).unwrap_or(crate::platform::text_scale::DEFAULT)
}

fn resolve_same_origin(base: Option<&str>, target: &str) -> Option<String> {
    crate::platform::web_history::resolve_same_origin(base, target).ok()
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn win32_access_key_cues() -> bool {
    use rune_win32::Win32::UI::WindowsAndMessaging::{SPI_GETKEYBOARDCUES, SystemParametersInfoW};
    let mut always: i32 = 0;
    // SAFETY: reads a BOOL system preference into a stack-allocated `i32`.
    unsafe {
        SystemParametersInfoW(SPI_GETKEYBOARDCUES, 0, (&raw mut always).cast(), 0) != 0
            && always != 0
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn win32_wheel_scroll_chars(horizontal: bool) -> Option<u32> {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
    };
    let (setting, default) = if horizontal {
        (SPI_GETWHEELSCROLLCHARS, 1u32)
    } else {
        (SPI_GETWHEELSCROLLLINES, 3u32)
    };
    let mut count = default;
    // SAFETY: both SPI queries write one UINT into `count`.
    (unsafe { SystemParametersInfoW(setting, 0, (&raw mut count).cast(), 0) } != 0).then_some(count)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
fn downcast_window(window: &dyn Any) -> Option<&winit::window::Window> {
    let win = window.downcast_ref::<winit::window::Window>();
    debug_assert!(win.is_some(), "host_hooks expected &winit::window::Window");
    win
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn share_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&dyn Any>,
    wake: crate::runtime::Waker,
) -> bool {
    let window = window.and_then(downcast_window);
    crate::share::show_in_window_impl(rt, window, wake)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn auth_session_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&dyn Any>,
    wake: crate::runtime::Waker,
) -> bool {
    let window = window.and_then(downcast_window);
    crate::auth_session::show_in_window_impl(rt, window, wake)
}

#[cold]
#[inline(never)]
pub(crate) fn ensure_platform() -> &'static PlatformRuntimeHooks {
    rune_runtime::runtime::host_hooks::register_platform(PlatformRuntimeHooks {
        current_hour_cycle: crate::platform::hour_cycle::current,
        cached_hour_cycle: crate::platform::hour_cycle::cached,
        hour_cycle_is_cached: crate::platform::hour_cycle::is_cached,
        #[cfg(target_os = "windows")]
        hour_cycle_setting_gen: crate::platform::hour_cycle::setting_generation,
        cached_languages: crate::platform::languages::cached,
        #[cfg(target_os = "windows")]
        languages_setting_gen: crate::platform::languages::setting_generation,
        #[cfg(target_os = "windows")]
        languages_is_cached: crate::platform::languages::is_cached,
        #[cfg(target_os = "windows")]
        system_languages: crate::platform::languages::system_languages,
        scroll_bars_scope_enter,
        scroll_bars_scope_exit,
        reduced_motion: crate::platform::preferences::reduced_motion,
        caret_blink_current: crate::platform::caret_blink::current,
        contrast: crate::platform::preferences::contrast,
        increased_contrast_with: crate::platform::preferences::increased_contrast_with,
        text_scale_current: crate::platform::text_scale::current,
        text_scale_sanitize: sanitize_text_scale,
        reduced_transparency: crate::platform::preferences::reduced_transparency,
        contrast_preset: crate::platform::preferences::contrast_preset,
        increased_contrast_preset: crate::platform::preferences::increased_contrast_preset,
        reduced_transparency_preset: crate::platform::preferences::reduced_transparency_preset,
        text_scale_preset: crate::platform::text_scale::preset,
        bold_text: crate::platform::preferences::bold_text,
        button_shapes: crate::platform::preferences::button_shapes,
        differentiate_without_color: crate::platform::preferences::differentiate_without_color,
        invert_colors: crate::platform::preferences::invert_colors,
        natural_scrolling: crate::platform::preferences::natural_scrolling,
        has_rtl_keyboard_layout: crate::platform::ime::has_rtl_keyboard_layout,

        #[cfg(target_os = "windows")]
        win32_tablet_setting_gen: crate::platform::win32::touch_input::setting_generation,
        #[cfg(target_os = "windows")]
        win32_system_tablet_mode: crate::platform::win32::touch_input::system_tablet_mode,
        #[cfg(target_os = "windows")]
        win32_access_key_cues,
        #[cfg(target_os = "windows")]
        win32_wheel_scroll_chars,
        #[cfg(target_os = "linux")]
        wayland_primary_dispatch_pending:
            crate::platform::wayland::primary_selection::wire::dispatch_pending,
        #[cfg(target_os = "linux")]
        wayland_primary_needs_wake:
            crate::platform::wayland::primary_selection::wire::needs_wake_on_read,
        #[cfg(target_os = "ios")]
        ios_register_remote_notifications: crate::platform::ios::register_remote_notifications,
        #[cfg(target_os = "ios")]
        ios_unregister_remote_notifications: crate::platform::ios::unregister_remote_notifications,
        #[cfg(target_os = "macos")]
        ios_register_remote_notifications:
            crate::platform::macos::remote_notification::register_remote_notifications,
        #[cfg(target_os = "macos")]
        ios_unregister_remote_notifications:
            crate::platform::macos::remote_notification::unregister_remote_notifications,
        take_foreground_requests: crate::platform::foreground::take_requests,
        live_page_url_gen: crate::platform::web_history::live_page_url_gen,
        live_page_url: crate::platform::web_history::live_page_url,
        #[cfg(target_arch = "wasm32")]
        web_current_url: crate::platform::web::current_url,
        resolve_same_origin,
        #[cfg(target_arch = "wasm32")]
        web_push_url_resolved: crate::platform::web::push_url_resolved,
        #[cfg(target_arch = "wasm32")]
        web_replace_url_resolved: crate::platform::web::replace_url_resolved,
        #[cfg(target_arch = "wasm32")]
        web_history_back: crate::platform::web::history_back,

        ensure_el_hooks: crate::ensure_el_hooks,
        clipboard_flush_memory: crate::clipboard::flush_memory,
        #[cfg(any(not(target_arch = "wasm32"), feature = "headless", test))]
        register_clipboard: crate::clipboard::register_clipboard,
        #[cfg(all(target_arch = "wasm32", not(any(feature = "headless", test))))]
        register_clipboard: || {},
        #[cfg(feature = "text-edit")]
        register_drag_out: crate::drag_out::register_drag_out,
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        ensure_drag_out_portal_probe: crate::drag_out::ensure_portal_probe,
        register_popup_menu: crate::popup_menu::register_popup_menu,
        popup_menu_supported: crate::popup_menu_supported,
        open_url_system: crate::open_url::open_system,
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        ))]
        open_url_system_with_token: crate::open_url::open_system_with_token,
        url_scheme_dispatch_native: crate::open_url::scheme::dispatch_native,
        #[cfg(any(not(target_arch = "wasm32"), feature = "headless", test))]
        url_scheme_dispatch_headless: crate::open_url::scheme::dispatch_headless,
        #[cfg(all(target_arch = "wasm32", not(any(feature = "headless", test))))]
        url_scheme_dispatch_headless: |_, request| {
            crate::open_url::scheme::dispatch_unsupported(request)
        },
        #[cfg(all(feature = "desktop-shell", not(all(target_arch = "wasm32", target_os = "unknown", not(test)))))]
        open_path_native: crate::open_path::dispatch_path_native,
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32", target_os = "unknown", not(test)))]
        open_path_native: |_| Err(rune_el::open_path::OpenPathError::Unsupported),
        #[cfg(all(
            feature = "desktop-shell",
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        ))]
        open_path_native_with_token: crate::open_path::dispatch_path_native_with_token,
        #[cfg(all(feature = "desktop-shell", not(all(target_arch = "wasm32", target_os = "unknown", not(test)))))]
        open_with_path_native: crate::open_path::dispatch_open_with_path_native,
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32", target_os = "unknown", not(test)))]
        open_with_path_native: |_, _| Err(rune_el::open_path::OpenPathError::Unsupported),
        #[cfg(all(feature = "desktop-shell", not(all(target_arch = "wasm32", target_os = "unknown", not(test)))))]
        trash_paths_native: crate::open_path::dispatch_trash_paths_native,
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32", target_os = "unknown", not(test)))]
        trash_paths_native: |_, reply| {
            reply.disarm();
            Err(rune_el::open_path::TrashError::Unsupported)
        },
        #[cfg(all(feature = "desktop-shell", not(all(target_arch = "wasm32", target_os = "unknown", not(test)))))]
        quick_look_path_native: crate::open_path::dispatch_quick_look_native,
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32", target_os = "unknown", not(test)))]
        quick_look_path_native: |_| Err(rune_el::open_path::OpenPathError::Unsupported),
    })
}

fn with_scoped_quitting(reason: rune_el::QuitReason, f: &mut dyn FnMut()) {
    crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), f);
}

fn reject_shared_window_requests(requests: &[rune_el::el::SharedWindowRequest], reason: &str) {
    for req in requests {
        if let Some((_, handle)) = crate::window::spec::take_shared_window_request(req) {
            handle.mark_closed(Some(reason.to_owned()));
        }
    }
}

#[cold]
#[inline(never)]
pub(crate) fn ensure_window() -> &'static WindowRuntimeHooks {
    rune_runtime::runtime::host_hooks::register_window(WindowRuntimeHooks {
        app_color_scheme: crate::window::app_color_scheme,
        read_surface_stats: crate::frame::surface_stats::read,
        frame_profile_enter: crate::frame::profile::enter_phase,
        frame_profile_exit: crate::frame::profile::exit_phase,
        install_text_profile_hook: crate::frame::profile::install_text_hook,
        #[cfg(feature = "frame-profile")]
        live_log_waker: crate::frame::live_log::waker,
        with_scoped_quitting,
        reject_shared_window_requests,
    })
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
pub(crate) fn ensure_share_host() -> &'static ShareHostHooks {
    rune_runtime::runtime::host_hooks::register_share_host(ShareHostHooks {
        show_in_window: share_show_in_window,
        #[cfg(target_os = "macos")]
        forget_native: crate::share::macos::forget,
    })
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
pub(crate) fn ensure_auth_session_host() -> &'static AuthSessionHostHooks {
    rune_runtime::runtime::host_hooks::register_auth_session_host(AuthSessionHostHooks {
        show_in_window: auth_session_show_in_window,
        #[cfg(target_os = "macos")]
        forget_native: crate::auth_session::macos::forget,
    })
}

fn paint_prepared_subtree_pixels(
    capture: &crate::render::SubtreeCapture,
    key: &str,
    atlas: &mut crate::text::Atlas,
    images: &crate::pixels::ImageAtlas,
) -> Result<crate::Pixels, String> {
    crate::render::cpu_boot::subtree::paint_prepared_subtree_pixels(
        capture, key, atlas, images, None,
    )
}

#[cold]
#[inline(never)]
pub(crate) fn ensure_subtree_cpu() -> &'static SubtreeCpuHooks {
    rune_runtime::runtime::host_hooks::register_subtree_cpu(SubtreeCpuHooks {
        paint_prepared_subtree_pixels,
    })
}

#[cfg(all(
    feature = "media",
    any(not(target_arch = "wasm32"), feature = "headless", test),
))]
fn media_headless_reset() {
    crate::recorder::headless_reset();
    crate::video::headless_reset();
}

#[cfg(all(
    feature = "media",
    any(not(target_arch = "wasm32"), feature = "headless", test),
))]
fn media_headless_frame(clock: f64) {
    crate::video::headless_frame(clock);
    // Fake recorders publish this frame's level to bound meters, drawn this frame.
    crate::recorder::headless_frame(clock);
}

#[cfg(all(
    feature = "media",
    any(not(target_arch = "wasm32"), feature = "headless", test),
))]
#[cold]
#[inline(never)]
pub(crate) fn ensure_media_headless() -> &'static MediaHeadlessHooks {
    rune_runtime::runtime::host_hooks::register_media_headless(MediaHeadlessHooks {
        headless_reset: media_headless_reset,
        headless_frame: media_headless_frame,
    })
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[cold]
#[inline(never)]
fn ensure_hot_dlopen_hooks() {
    crate::hot::ensure_dlopen_hooks();
}

#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
#[cold]
#[inline(never)]
fn ensure_runtime_tooling_hooks() {
    crate::tooling::ensure_runtime_hooks();
}

#[cfg(all(
    any(target_os = "android", target_os = "ios"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test,
    ),
))]
#[cold]
#[inline(never)]
fn ensure_mobile_inspect_hooks() {
    crate::tooling::ensure_mobile_inspect_hooks();
}

/// Registers lazy host-hook bootstrap pointers with `rune-runtime`. Idempotent; does not eagerly
/// populate any hook table or initialize OS/CPU subsystems.
pub(crate) fn register_bootstraps() {
    use rune_runtime::runtime::host_hooks;

    // Publish companion bootstrap pointers before primary app/window bootstraps.
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown", not(test))),
        any(
            not(target_arch = "wasm32"),
            feature = "headless",
            feature = "desktop-shell",
            test,
        ),
    ))]
    crate::app::menu::register_dispatch_bootstrap(crate::native_menu::ensure_dispatch_hooks);
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        feature = "desktop-shell",
    ))]
    crate::platform::wayland::popup::register_bootstrap(
        crate::popup::wayland::wire::ensure_event_hooks,
    );
    #[cfg(target_arch = "wasm32")]
    crate::platform::target_hooks::register_bootstrap(
        crate::platform::web::ensure_target_host_hooks,
    );
    #[cfg(target_os = "android")]
    crate::platform::target_hooks::register_bootstrap(
        crate::platform::android::ensure_target_host_hooks,
    );
    #[cfg(target_os = "ios")]
    crate::platform::target_hooks::register_ios_run(crate::platform::ios::run);
    #[cfg(target_os = "ios")]
    crate::platform::target_hooks::register_bootstrap(
        crate::platform::ios::ensure_target_host_hooks,
    );
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown", not(test))),
        any(
            not(target_arch = "wasm32"),
            feature = "headless",
            feature = "desktop-shell",
            test,
        ),
    ))]
    crate::app::shell_hooks::register_bootstrap(crate::session_lock::ensure_app_shell_hooks);
    #[cfg(any(
        all(target_arch = "wasm32", target_os = "unknown", not(test)),
        all(
            target_arch = "wasm32",
            not(any(feature = "headless", feature = "desktop-shell", test)),
        ),
    ))]
    crate::app::shell_hooks::register_bootstrap(
        crate::session_lock::ensure_lean_web_app_shell_hooks,
    );
    #[cfg(not(target_arch = "wasm32"))]
    crate::app::shell_hooks::register_clipboard_watch_bootstrap(
        crate::clipboard::watch::register_clipboard_watch,
    );
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown", not(test))),
        any(
            not(target_arch = "wasm32"),
            feature = "headless",
            feature = "desktop-shell",
            test,
        ),
    ))]
    crate::app::shell_hooks::register_native_menu_bootstrap(
        crate::native_menu::register_native_menu,
    );
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        crate::window::shell_hooks::register_bootstrap(
            crate::open_url::instance::ensure_window_shell_hooks,
        );
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        crate::window::shell_hooks::register_windows_material_bootstrap(
            crate::system_material::windows::ensure_windows_material_hooks,
        );
        crate::overlay::runtime_hooks::shell_presenters::register_file_dialog_bootstrap(
            crate::file_dialog::Presenter::register_host,
        );
        crate::overlay::runtime_hooks::shell_presenters::register_popup_menu_bootstrap(
            crate::popup_menu::register_popup_menu,
        );
        crate::overlay::runtime_hooks::shell_presenters::register_clipboard_bootstrap(
            crate::clipboard::register_clipboard,
        );
        crate::overlay::runtime_hooks::shell_presenters::register_drag_out_bootstrap(
            crate::drag_out::register_drag_out,
        );
        #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
        {
            crate::overlay::runtime_hooks::shell_presenters::register_file_dialog_window_focus(
                crate::file_dialog::window_focus,
            );
            crate::overlay::runtime_hooks::shell_presenters::register_file_dialog_window_hidden(
                crate::file_dialog::window_hidden,
            );
        }
    }
    #[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
    crate::app::tooling_hooks::register_bootstrap(crate::tooling::ensure_registered);
    #[cfg(all(
        not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
        any(feature = "devtools", test),
    ))]
    crate::window::tooling_hooks::register_bootstrap(crate::tooling::ensure_window_hooks);
    #[cfg(any(feature = "layer-effects", test))]
    rune_render_fx::register_fx_bootstrap();
    rune_runtime_paint::register_paint_hooks();
    rune_runtime_a11y::register_a11y_hooks();
    rune_runtime_a11y::register_web_hooks();
    host_hooks::register_platform_bootstrap(ensure_platform);
    host_hooks::register_window_bootstrap(ensure_window);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    host_hooks::register_share_host_bootstrap(ensure_share_host);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    host_hooks::register_auth_session_host_bootstrap(ensure_auth_session_host);
    host_hooks::register_subtree_cpu_bootstrap(ensure_subtree_cpu);
    #[cfg(all(
        feature = "media",
        any(not(target_arch = "wasm32"), feature = "headless", test),
    ))]
    host_hooks::register_media_headless_bootstrap(ensure_media_headless);
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    host_hooks::register_hot_dlopen_bootstrap(ensure_hot_dlopen_hooks);
    #[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
    host_hooks::register_runtime_tooling_bootstrap(ensure_runtime_tooling_hooks);
    #[cfg(all(
        any(target_os = "android", target_os = "ios"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test,
        ),
    ))]
    host_hooks::register_mobile_inspect_bootstrap(ensure_mobile_inspect_hooks);
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
))]
extern "C" fn register_bootstraps_ctor() {
    register_bootstraps();
}

// SAFETY: ELF `.init_array` holds C-ABI function pointers invoked when the binary or shared
// library loads (before `main`). `register_bootstraps` only stores static `fn` pointers into
// uncontended `OnceLock` slots with zero heap allocation, TLS, or OS syscalls.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".init_array")]
static REGISTER_HOST_HOOK_BOOTSTRAPS: extern "C" fn() = register_bootstraps_ctor;

// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld before
// `main`. Never take `&REGISTER_HOST_HOOK_BOOTSTRAPS` (macOS 13+ `ld-prime` lowers it into
// `__TEXT,__init_offsets`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static REGISTER_HOST_HOOK_BOOTSTRAPS: extern "C" fn() = register_bootstraps_ctor;

// SAFETY: PE/COFF `.CRT$XCU` holds C-ABI static initializer pointers invoked by the Windows CRT
// (MSVC, GNU/MinGW, and gnullvm) before `main`, matching `rune-shell/src/open_url/instance.rs`
// and `rune-window/src/win32/event_loop.rs`. `register_bootstraps` only stores static `fn`
// pointers into `OnceLock` slots.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static REGISTER_HOST_HOOK_BOOTSTRAPS: extern "C" fn() = register_bootstraps_ctor;

#[cfg(test)]
#[path = "host_hooks_bootstrap_tests.rs"]
mod tests;
