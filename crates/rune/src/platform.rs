pub(crate) mod accent;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod activation;
pub(crate) mod app_icon;
pub(crate) mod caret_blink;
#[cfg(any(target_os = "linux", target_os = "macos", all(test, not(target_arch = "wasm32"))))]
pub(crate) mod cpu_frames;
pub(crate) mod desktop_settings;
#[cfg(target_os = "macos")]
pub(crate) mod display_link;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod display_link_machine;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod present_drain;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod promotion;
#[cfg(target_os = "android")]
pub mod android;
#[cfg(all(test, not(target_os = "android")))]
pub(crate) mod android;
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub mod embed;
#[cfg(any(test, all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows"))))]
pub(crate) mod embed_frame;
pub(crate) mod foreground;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod gl_links;
pub(crate) mod hour_cycle;
pub(crate) mod idle_inhibit;
pub(crate) mod image_pages;
pub(crate) mod ime;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(all(test, not(target_os = "ios")))]
pub(crate) mod ios;
pub(crate) mod languages;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod layer_shell;
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
pub(crate) mod layer_shell_machine;
#[cfg(any(test, target_os = "linux"))]
pub(crate) mod linux_color_scheme;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod memory_pressure;
pub(crate) mod network;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "platform/macos/attention.rs"]
pub(crate) mod macos_attention;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "platform/macos/background.rs"]
pub(crate) mod macos_background;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "platform/macos/display_link_recovery.rs"]
pub(crate) mod macos_display_link_recovery;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "platform/macos/launch_policy.rs"]
pub(crate) mod macos_launch_policy;
#[cfg(all(feature = "desktop-shell", test, not(target_os = "macos")))]
#[path = "platform/macos/popup/geometry.rs"]
pub(crate) mod macos_popup_geometry;
#[cfg(all(feature = "desktop-shell", test, not(target_os = "macos")))]
#[path = "platform/macos/popup/lifecycle.rs"]
pub(crate) mod macos_popup_lifecycle;
#[cfg(target_vendor = "apple")]
pub(crate) use rune_core::main_queue;
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
pub(crate) mod portal;
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
pub(crate) mod portal_appearance;
pub(crate) mod preferences;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod ready_signal;
pub(crate) mod reopen;
pub(crate) mod scroll_bars;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod session_lock;
pub(crate) mod session_lock_machine;
pub(crate) mod shortcuts_inhibit;
pub(crate) mod text_offsets;
pub(crate) mod text_scale;
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
pub(crate) mod wayland;
#[cfg(target_arch = "wasm32")]
pub mod web;
#[path = "platform/web_math/history.rs"]
pub(crate) mod web_history;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod web_math;
#[cfg(target_os = "windows")]
pub(crate) mod win32;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/aspect_ratio.rs"]
pub(crate) mod win32_aspect_ratio;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/backdrop.rs"]
pub(crate) mod win32_backdrop;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/clicks.rs"]
pub(crate) mod win32_clicks;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/direct_manipulation.rs"]
pub(crate) mod win32_direct_manipulation;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/drop_target/session.rs"]
pub(crate) mod win32_drop_target_session;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/input_pane.rs"]
pub(crate) mod win32_input_pane;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/layered.rs"]
pub(crate) mod win32_layered;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/maximize_no_activate_tests.rs"]
mod win32_maximize_no_activate_tests;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/paint_wake.rs"]
pub(crate) mod win32_paint_wake;
#[cfg(all(feature = "desktop-shell", test, not(target_os = "windows")))]
#[path = "platform/win32/popup"]
pub(crate) mod win32_popup {
    pub(crate) mod geometry;
    pub(crate) mod machine;
}
#[cfg(all(test, not(target_os = "windows"), not(target_arch = "wasm32")))]
#[path = "platform/win32/vblank_clock.rs"]
pub(crate) mod win32_vblank_clock;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/winrt.rs"]
pub(crate) mod win32_winrt;
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
pub(crate) mod x11;

/// Promotes the launching process and main thread onto high-performance scheduling
/// (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE` on macOS) as early as line 1
/// of `main()`, before storage, logging, or `EventLoop::build()` runs.
///
/// Safe to call multiple times (idempotent) and a no-op on non-macOS targets, bare executables,
/// non-graphic sessions, or off the main thread. When the event loop starts, inactive launches
/// (`open -g`, `open -j`, `App::open_inactive()`, or `App::accessory()`) automatically restore
/// the prior task role and main-thread QoS after launch settles.
pub fn promote_launch_qos() {
    #[cfg(target_os = "macos")]
    macos::launch::promote_launch_qos();
}
