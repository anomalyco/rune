pub(crate) mod canvas_input;
pub(crate) mod chord;
pub(crate) mod cursor;
pub(crate) mod dead_key;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod drop_pointer;
#[cfg(target_os = "macos")]
pub(crate) mod fn_key;
pub(crate) mod host_events;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) mod mobile_key_code;
pub(crate) mod key_diagnostics;
pub(crate) mod key_table;
pub(crate) mod keycaps;
pub(crate) mod keymap;
pub(crate) mod media_keys;
pub(crate) mod physical_input;
pub(crate) mod pointer_input;
#[cfg(any(test, target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
pub(crate) mod pointer_observer;
pub(crate) mod press_activation;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod secure_input;
pub(crate) mod time;
pub(crate) mod window_event;
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
pub(crate) mod xkb_mods;
