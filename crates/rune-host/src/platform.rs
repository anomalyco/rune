#[doc(hidden)] pub mod accent;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod activation;
#[doc(hidden)] pub mod app_icon;
#[doc(hidden)] pub mod caret_blink;
#[cfg(any(target_os = "linux", target_os = "macos", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub mod cpu_frames;
#[doc(hidden)] pub mod desktop_settings;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod display_link;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod display_link_machine;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod present_drain;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod promotion;
#[doc(hidden)] pub mod foreground;
#[doc(hidden)] pub mod hour_cycle;
#[doc(hidden)] pub mod idle_inhibit;
#[doc(hidden)] pub mod image_pages;
#[doc(hidden)] pub mod ime;
#[doc(hidden)] pub mod input_source;
#[doc(hidden)] pub mod languages;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod layer_shell;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod layer_shell_machine;
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub mod linux_color_scheme;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod memory_pressure;
#[doc(hidden)] pub mod network;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos")))]
#[path = "platform/macos/attention.rs"]
#[doc(hidden)] pub mod macos_attention;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos")))]
#[path = "platform/macos/background.rs"]
#[doc(hidden)] pub mod macos_background;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos")))]
#[path = "platform/macos/display_link_recovery.rs"]
#[doc(hidden)] pub mod macos_display_link_recovery;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos")))]
#[path = "platform/macos/launch_policy.rs"]
#[doc(hidden)] pub mod macos_launch_policy;
#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub use rune_core::main_queue;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub mod portal;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub mod portal_appearance;
#[doc(hidden)] pub mod preferences;
#[doc(hidden)] pub mod process_age;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod ready_signal;
#[doc(hidden)] pub mod reopen;
#[doc(hidden)] pub mod scroll_bars;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod session_lock;
#[doc(hidden)] pub mod session_lock_machine;
#[doc(hidden)] pub mod shortcuts_inhibit;
#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod target_hooks;
#[doc(hidden)] pub mod text_offsets;
#[doc(hidden)] pub mod text_scale;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod wayland;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win32;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/aspect_ratio.rs"]
#[doc(hidden)] pub mod win32_aspect_ratio;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/backdrop.rs"]
#[doc(hidden)] pub mod win32_backdrop;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/clicks.rs"]
#[doc(hidden)] pub mod win32_clicks;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/direct_manipulation.rs"]
#[doc(hidden)] pub mod win32_direct_manipulation;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/drop_target/session.rs"]
#[doc(hidden)] pub mod win32_drop_target_session;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/input_pane.rs"]
#[doc(hidden)] pub mod win32_input_pane;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/layered.rs"]
#[doc(hidden)] pub mod win32_layered;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/tooltip.rs"]
#[doc(hidden)] pub mod win32_tooltip;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/paint_wake.rs"]
#[doc(hidden)] pub mod win32_paint_wake;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "window/win32/post_frame_machine.rs"]
#[doc(hidden)] pub mod win32_post_frame_machine;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows"), not(target_arch = "wasm32")))]
#[path = "platform/win32/vblank_clock.rs"]
#[doc(hidden)] pub mod win32_vblank_clock;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/winrt.rs"]
#[doc(hidden)] pub mod win32_winrt;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/dib.rs"]
#[doc(hidden)] pub mod win32_dib;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "platform/win32/drop_target.rs"]
#[doc(hidden)] pub mod win32_drop_target;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "window/win32/slot.rs"]
#[doc(hidden)] pub mod win32_slot;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "window/win32/handover.rs"]
#[doc(hidden)] pub mod win32_handover;
#[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub mod x11;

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
