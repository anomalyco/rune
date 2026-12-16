//! Default host registration for [`super::host_hooks`] while `runtime` still lives inside `crates/rune`.
//!
//! Isolated in this single file so extracting `crates/rune-runtime` only needs to move this
//! module into `crates/rune/src/lib.rs` (calling `register_platform`, `register_window`,
//! `register_edit_host`, and `register_share_host`).

#[cfg(not(any(
    target_os = "ios",
    target_os = "android",
    all(target_arch = "wasm32", not(feature = "text-edit")),
)))]
use std::any::Any;
use std::cell::RefCell;

use rune_core::system_prefs::SystemScrollBars;

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
use super::host_hooks::EditHostHooks;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::host_hooks::ShareHostHooks;
use super::host_hooks::{PlatformRuntimeHooks, WindowRuntimeHooks};

thread_local! {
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

#[cfg(not(any(
    target_os = "ios",
    target_os = "android",
    all(target_arch = "wasm32", not(feature = "text-edit")),
)))]
#[inline]
fn downcast_window(window: &dyn Any) -> Option<&winit::window::Window> {
    let win = window.downcast_ref::<winit::window::Window>();
    debug_assert!(win.is_some(), "host_hooks expected &winit::window::Window");
    win
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
fn host_ime(
    rt: &mut crate::runtime::RuntimeCore,
    has_on_ime: bool,
    window: &dyn Any,
    ime_state: &mut crate::input::host_events::ImeSync,
    ime: winit::event::Ime,
) -> crate::input::host_events::ImeOutcome {
    let Some(window) = downcast_window(window) else {
        return crate::input::host_events::ImeOutcome {
            redraw: false,
            sync_area: false,
        };
    };
    crate::input::host_events::ime_impl(rt, has_on_ime, window, ime_state, ime)
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
fn sync_ime(
    window: &dyn Any,
    rt: &mut crate::runtime::RuntimeCore,
    ime_state: &mut crate::input::host_events::ImeSync,
    focused: bool,
) {
    if let Some(window) = downcast_window(window) {
        crate::input::host_events::sync_ime_impl(window, rt, ime_state, focused);
    }
}

#[cfg(all(feature = "text-edit", target_os = "windows"))]
fn prewarm_win32_ime(
    window: &dyn Any,
    rt: &crate::runtime::RuntimeCore,
    ime_state: &mut crate::input::host_events::ImeSync,
) {
    if let Some(window) = downcast_window(window) {
        crate::input::host_events::prewarm_win32_ime_impl(window, rt, ime_state);
    }
}

#[cfg(all(feature = "text-edit", target_os = "windows"))]
fn ime_install(window: &dyn Any) -> bool {
    downcast_window(window).is_some_and(crate::platform::ime::install)
}

#[cfg(all(feature = "text-edit", target_os = "windows"))]
fn ime_take_layout_changed(window: &dyn Any) -> bool {
    downcast_window(window).is_some_and(crate::platform::ime::take_layout_changed)
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
fn ime_blur_cleanup(window: &dyn Any) {
    if let Some(window) = downcast_window(window) {
        crate::platform::ime::cancel(window);
        crate::platform::ime::sync_cursor_area(window, None);
    }
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
fn ime_take_key_commands(window: &dyn Any) -> Vec<String> {
    downcast_window(window).map_or_else(Vec::new, crate::platform::ime::take_key_commands)
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
fn ime_take_direct_commit(window: &dyn Any) -> Option<String> {
    downcast_window(window).and_then(crate::platform::ime::take_direct_commit)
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

#[cold]
#[inline(never)]
pub(super) fn ensure_platform() -> &'static PlatformRuntimeHooks {
    super::host_hooks::register_platform(PlatformRuntimeHooks {
        #[cfg(any(feature = "a11y-tree", test, target_os = "windows"))]
        current_hour_cycle: crate::platform::hour_cycle::current,
        cached_hour_cycle: crate::platform::hour_cycle::cached,
        hour_cycle_is_cached: crate::platform::hour_cycle::is_cached,
        #[cfg(target_os = "windows")]
        hour_cycle_setting_gen: crate::platform::hour_cycle::setting_generation,
        #[cfg(any(test, target_os = "windows", target_os = "android"))]
        cached_languages: crate::platform::languages::cached,
        #[cfg(target_os = "windows")]
        languages_setting_gen: crate::platform::languages::setting_generation,
        #[cfg(target_os = "windows")]
        languages_is_cached: crate::platform::languages::is_cached,
        #[cfg(target_os = "windows")]
        system_languages: crate::platform::languages::system_languages,
        scroll_bars_scope_enter,
        scroll_bars_scope_exit,
        #[cfg(any(feature = "a11y-tree", test))]
        reduced_motion: crate::platform::preferences::reduced_motion,
        #[cfg(any(feature = "a11y-tree", test))]
        caret_blink_current: crate::platform::caret_blink::current,
        #[cfg(any(feature = "a11y-tree", test))]
        contrast: crate::platform::preferences::contrast,
        #[cfg(any(feature = "a11y-tree", test))]
        increased_contrast_with: crate::platform::preferences::increased_contrast_with,
        #[cfg(any(feature = "a11y-tree", test))]
        text_scale_current: crate::platform::text_scale::current,
        text_scale_sanitize: sanitize_text_scale,
        #[cfg(any(feature = "a11y-tree", test))]
        reduced_transparency: crate::platform::preferences::reduced_transparency,
        contrast_preset: crate::platform::preferences::contrast_preset,
        increased_contrast_preset: crate::platform::preferences::increased_contrast_preset,
        reduced_transparency_preset: crate::platform::preferences::reduced_transparency_preset,
        text_scale_preset: crate::platform::text_scale::preset,
        #[cfg(any(feature = "a11y-tree", test))]
        bold_text: crate::platform::preferences::bold_text,
        #[cfg(any(feature = "a11y-tree", test))]
        button_shapes: crate::platform::preferences::button_shapes,
        #[cfg(any(feature = "a11y-tree", test))]
        differentiate_without_color: crate::platform::preferences::differentiate_without_color,
        #[cfg(any(feature = "a11y-tree", test))]
        invert_colors: crate::platform::preferences::invert_colors,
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

        ensure_el_hooks: crate::ensure_el_hooks,
        clipboard_flush_memory: crate::clipboard::flush_memory,
        register_clipboard: crate::clipboard::register_clipboard,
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
        url_scheme_dispatch_headless: crate::open_url::scheme::dispatch_headless,
    })
}

#[cold]
#[inline(never)]
pub(super) fn ensure_window() -> &'static WindowRuntimeHooks {
    super::host_hooks::register_window(WindowRuntimeHooks {
        app_color_scheme: crate::window::app_color_scheme,
        read_surface_stats: crate::frame::surface_stats::read,
        frame_profile_enter: crate::frame::profile::enter_phase,
        frame_profile_exit: crate::frame::profile::exit_phase,
        install_text_profile_hook: crate::frame::profile::install_text_hook,
        #[cfg(feature = "frame-profile")]
        live_log_waker: crate::frame::live_log::waker,
    })
}

#[cfg(all(
    feature = "text-edit",
    not(any(target_os = "ios", target_os = "android"))
))]
#[cold]
#[inline(never)]
pub(super) fn ensure_edit_host() -> &'static EditHostHooks {
    super::host_hooks::register_edit_host(EditHostHooks {
        host_ime,
        sync_ime,
        #[cfg(target_os = "windows")]
        prewarm_win32_ime,
        #[cfg(target_os = "windows")]
        ime_install,
        #[cfg(target_os = "windows")]
        ime_take_layout_changed,
        ime_blur_cleanup,
        ime_take_key_commands,
        ime_take_direct_commit,
    })
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
pub(super) fn ensure_share_host() -> &'static ShareHostHooks {
    super::host_hooks::register_share_host(ShareHostHooks {
        show_in_window: share_show_in_window,
        #[cfg(target_os = "macos")]
        forget_native: crate::share::macos::forget,
    })
}
