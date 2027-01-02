//! Native Android host (`RuneView` / `RuneActivity` over JNI and `ANativeWindow`).
//!
//! The pure lifecycle state machine (`machine`), in-activity page stack (`stack`), document
//! picker state (`picker`), text input (`input`), touch translation (`touch`), and haptic
//! constant mapper (`haptics`) compile on every test target so surface loss, repeated
//! background trips, rotation, insets, keyboard overlap, dark mode, `open_window` stacking,
//! `WindowHandle` routing, `on_close_request`, `on_close`, Escape-first Back navigation,
//! document picking, touch input, text input, and API-level haptic dispatch are verified
//! off-device too.

#[cfg(target_os = "android")]
mod a11y;
pub(crate) mod auth;
#[cfg(test)]
mod accessibility_prefs_tests;
#[cfg(test)]
mod back_gesture_tests;
#[cfg(test)]
mod background_poll_tests;
#[cfg(target_os = "android")]
pub(crate) mod bridge;
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/bridge/thread_name.rs"]
mod bridge_thread_name;
#[cfg(test)]
mod bridge_tests;
#[cfg(target_os = "android")]
pub(crate) mod calendar_jni;
#[cfg(target_os = "android")]
pub(crate) mod credentials_jni;
#[cfg(test)]
mod capture_exclusion_tests;
#[cfg(test)]
mod color_scheme_tests;
pub(crate) mod commit_content;
#[cfg(test)]
mod commit_content_tests;
#[cfg(test)]
mod device_signals_tests;
#[cfg(any(target_os = "android", test))]
pub(crate) mod dirs;
#[cfg(test)]
mod dirs_tests;
#[cfg(target_os = "android")]
mod document;
#[cfg(any(target_os = "android", all(test, unix)))]
mod document_file;
#[cfg(all(test, unix))]
mod document_tests;
pub(crate) mod editor;
#[cfg(test)]
mod editor_tests;
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/host/first_frame.rs"]
mod host_first_frame;
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/host/ime.rs"]
mod host_ime;
#[cfg(test)]
mod first_frame_tests;
#[cfg(test)]
mod frame_hooks_tests;
pub(crate) mod haptics;
#[cfg(target_os = "android")]
mod host;
pub(crate) mod ime_window;
#[cfg(test)]
mod ime_sync_tests;
#[cfg(test)]
mod ime_composing_caret_tests;
#[cfg(test)]
mod ime_window_tests;
pub(crate) mod input;
#[cfg(test)]
mod input_tests;
pub(crate) mod incoming_share;
#[cfg(test)]
mod incoming_share_tests;
pub(crate) mod links;
#[cfg(test)]
mod links_tests;
#[cfg(any(target_os = "android", all(test, unix)))]
mod logcat;
#[cfg(all(test, unix))]
mod logcat_tests;
pub(crate) mod machine;
#[cfg(test)]
mod machine_tests;
#[cfg(all(target_os = "android", feature = "media"))]
mod media_jni;
pub(crate) mod memory;
#[cfg(test)]
mod memory_tests;
pub(crate) mod notify;
#[cfg(test)]
mod notify_tests;
mod page;
pub(crate) mod perf_hint;
#[cfg(test)]
mod perf_hint_tests;
pub(crate) mod picker;
#[cfg(test)]
mod picker_tests;
#[cfg(test)]
mod pointer_lock_tests;
pub(crate) mod presence;
pub(crate) mod prewarm;
#[cfg(test)]
mod prewarm_tests;
#[cfg(test)]
mod saved_state_tests;
#[cfg(target_os = "android")]
pub(crate) mod pay_jni;
#[cfg(target_os = "android")]
mod presence_jni;
pub(crate) mod selection;
#[cfg(target_os = "android")]
mod selection_jni;
#[cfg(test)]
mod selection_tests;
pub(crate) mod share;
#[cfg(test)]
mod share_tests;
#[cfg(target_os = "android")]
mod spell_jni;
pub(crate) mod stack;
#[cfg(test)]
mod stack_tests;
#[cfg(any(target_os = "android", test))]
pub(crate) mod surface;
pub(crate) mod touch;
#[cfg(test)]
mod touch_latency_tests;
#[cfg(test)]
mod touch_tests;
#[cfg(any(target_os = "android", test))]
pub(crate) mod widget;
#[cfg(test)]
mod widget_tests;

#[cfg(target_os = "android")]
pub(crate) use bridge::{open_app_settings, open_in_app_browser, open_url};
#[cfg(target_os = "android")]
pub use bridge::{application_context, java_vm};
#[cfg(target_os = "android")]
pub use dirs::{cache_dir, files_dir, set_app_dirs, set_cache_dir, set_files_dir};
#[cfg(target_os = "android")]
pub use widget::{notify_widget_view_data_changed, request_widget_update};
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use host::{jni_on_load, jni_on_load_with_options};
#[cfg(target_os = "android")]
#[allow(unused_imports)]
pub(crate) use host::{notify_opened, run, run_windows};

/// Publishes companion Android clipboard/credential hooks and the Android callbacks in
/// `platform::target_hooks`.
///
/// Companion tables are published strictly before `TargetHostHooks` so no reader observes
/// `TargetHostHooks` while Android clipboard or credential hooks remain empty.
#[cfg(target_os = "android")]
#[allow(dead_code)]
pub(crate) fn ensure_target_host_hooks() {
    rune_transfer::clipboard::android::register_hooks(
        rune_transfer::clipboard::android::AndroidClipboardHooks {
            available: bridge::clipboard_available,
            write_text: bridge::clipboard_write_text,
            write_image: bridge::clipboard_write_image,
            write_html: bridge::clipboard_write_html,
            read_text: bridge::clipboard_read_text,
            read_content: bridge::clipboard_read_content,
            revision: bridge::clipboard_revision,
            clear: bridge::clipboard_clear,
        },
    );
    crate::credentials::android::register_hooks(crate::credentials::android::AndroidCredHooks {
        get: credentials_jni::get,
        set: credentials_jni::set,
        delete: credentials_jni::delete,
        delete_prefix: credentials_jni::delete_prefix,
        list: credentials_jni::list,
    });
    crate::platform::target_hooks::register(crate::platform::target_hooks::TargetHostHooks {
        android_run_windows: host::run_windows,
        android_notify_opened: host::notify_opened,
        android_open_url: open_url,
        android_open_in_app_browser: open_in_app_browser,
        android_open_app_settings: open_app_settings,
    });
}
