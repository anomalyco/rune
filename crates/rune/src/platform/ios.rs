//! Native iOS host (`RuneView` over `UIView` + `CAMetalLayer` + `CADisplayLink`).
//!
//! Apps start with `rune::run` / `App::run` (which launches UIKit's `UIApplicationMain` with a
//! full-screen `UIWindow` hosting a `RuneView`), or embed a `RuneView` directly inside an
//! existing UIKit / SwiftUI app via [`view`] / [`view_app`] and the C FFI hooks in `ffi`.
//!
//! The pure lifecycle state machine (`machine`), lifetime/reentrancy and Dynamic Type helpers
//! (`lifecycle`), `CADisplayLink` target-timestamp pacer and simulator fallback watchdog
//! (`pacing`), UIKit haptic mapping (`haptics`), hardware keyboard mapper and repeat state
//! machine (`keys`), URL validation/dispatch helpers (`links`), `UTType`/filter mapping and
//! security-scope tracking (`picker`), tint conversion (`tint`), touch tracker (`touch`), and
//! inset/scale/style conversions (`insets`) compile on every test target so foreground/background
//! Metal safety, idle `CADisplayLink` pausing, target-timestamp pacing, simulator 60 Hz fallback
//! pacing, haptic dispatch mapping, safe-area inset ordering, appearance/tint/accessibility
//! switches, memory warnings, status-bar scroll-to-top, touch cancellation, wake-slot liveness,
//! reentrant teardown, hardware keyboard mapping/repeat, URL validation/dispatch, and
//! document-picker filter mapping are verified off-device too.

#[cfg(all(target_os = "ios", feature = "accessibility"))]
mod accessibility;
#[cfg(test)]
mod background_poll_tests;
#[cfg(target_os = "ios")]
mod browser;
#[cfg(all(target_os = "ios", feature = "calendar"))]
pub(crate) mod calendar;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod chrome;
#[cfg(test)]
mod chrome_tests;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod context_menu;
#[cfg(test)]
mod context_menu_tests;
#[cfg(target_os = "ios")]
mod display_link;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod drag_drop;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod drag_drop_tests;
#[cfg(target_os = "ios")]
mod driver;
pub(crate) mod edit_actions;
#[cfg(test)]
mod edit_actions_tests;
pub(crate) mod edit_menu;
#[cfg(test)]
mod edit_menu_tests;
#[cfg(target_os = "ios")]
pub mod ffi;
pub(crate) mod field_touch;
#[cfg(test)]
mod field_touch_tests;
pub(crate) mod haptics;
#[cfg(test)]
mod haptics_tests;
#[cfg(target_os = "ios")]
mod files;
#[cfg(any(target_os = "ios", test))]
mod host;
#[cfg(test)]
mod host_tests;
pub(crate) mod hover;
#[cfg(test)]
mod hover_tests;
pub(crate) mod insets;
#[cfg(test)]
mod insets_tests;
pub(crate) mod keyboard;
#[cfg(test)]
mod keyboard_tests;
pub(crate) mod keys;
#[cfg(test)]
mod keys_tests;
pub(crate) mod large_content;
#[cfg(test)]
mod large_content_tests;
pub(crate) mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
pub(crate) mod links;
#[cfg(test)]
mod links_tests;
pub(crate) mod machine;
#[cfg(test)]
mod machine_tests;
pub mod pacing;
#[cfg(test)]
mod pacing_tests;
#[cfg(all(target_os = "ios", feature = "pay"))]
pub(crate) mod pay;
#[cfg(target_os = "ios")]
mod photos;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod picker;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod picker_tests;
#[cfg(target_os = "ios")]
mod presses;
pub(crate) mod remote_notification;
#[cfg(test)]
mod scroll_top_tests;
pub(crate) mod text;
pub(crate) mod tint;
#[cfg(test)]
mod tint_tests;
pub(crate) mod touch;
#[cfg(test)]
mod touch_tests;
pub(crate) mod trackpad;
#[cfg(test)]
mod trackpad_tests;
#[cfg(target_os = "ios")]
mod view;
#[cfg(all(test, not(target_os = "ios")))]
mod view {
    mod scale;
    mod scale_tests;
}
pub(crate) mod wake_timer;
#[cfg(test)]
mod wake_timer_tests;

#[cfg(target_os = "ios")]
pub use host::{app_delegate_class, scene_delegate_class};
#[cfg(target_os = "ios")]
pub(crate) use host::run;
#[cfg(target_os = "ios")]
pub use links::handle_open_url;
#[cfg(target_os = "ios")]
pub use remote_notification::{
    handle_remote_notification, handle_remote_notification_token, register_remote_notifications,
    unregister_remote_notifications,
};
#[cfg(target_os = "ios")]
pub use view::{set_display_features, view, view_app};

/// Publishes the iOS callbacks in `platform::target_hooks`.
#[cfg(target_os = "ios")]
#[allow(dead_code)]
pub(crate) fn ensure_target_host_hooks() {
    crate::platform::target_hooks::register(crate::platform::target_hooks::TargetHostHooks {
        ios_register_remote_notifications: remote_notification::register_remote_notifications,
        ios_unregister_remote_notifications: remote_notification::unregister_remote_notifications,
        ios_open_url: links::open_url,
        ios_open_in_app_browser: browser::open_in_app_browser,
        ios_open_app_settings: links::open_app_settings,
    });
}