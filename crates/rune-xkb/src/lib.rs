//! Minimal `dlopen` bindings to `libxkbcommon.so.0` and `libxkbcommon-x11.so.0`, plus audited
//! X11 keysym constants and Unicode mapping helpers, for desktop Unix targets.
//!
//! On non-desktop-Unix targets (Windows, Apple platforms, Android, Redox, and WebAssembly) this crate
//! compiles to an empty `#![no_std]` crate with zero dependencies.
//!
//! # Attribution
//!
//! - ABI declarations and loader entrypoints match `libxkbcommon` and `xkbcommon-dl` 0.4.2 (MIT).
//! - Keysym constants and `Keysym` helpers match `xkeysym` 0.2.1 (MIT OR Apache-2.0 OR Zlib)
//!   and X11 `keysymdef.h` / `xkbcommon-keysyms.h` (MIT/X11).
//! - The legacy keysym-to-Unicode lookup table is derived from `libxkbcommon`'s `src/keysym-utf.c`
//!   (public domain).

#![cfg_attr(
    not(all(
        unix,
        not(any(
            target_vendor = "apple",
            target_os = "android",
            target_os = "redox",
            target_family = "wasm"
        ))
    )),
    no_std
)]

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod compose;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod ffi;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
mod keysym_utf;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod keysyms;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub mod types;

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use compose::{
    XkbCommonCompose, xkb_compose_compile_flags, xkb_compose_feed_result, xkb_compose_format,
    xkb_compose_state, xkb_compose_state_flags, xkb_compose_status, xkb_compose_table,
};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use ffi::{
    XkbCommon, x11, xkbcommon_compose_handle, xkbcommon_compose_option, xkbcommon_handle,
    xkbcommon_option,
};
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use keysyms::Keysym;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android", target_os = "redox", target_family = "wasm"))))]
pub use types::{
    XKB_KEYCODE_INVALID, XKB_KEYCODE_MAX, XKB_LAYOUT_INVALID, XKB_LED_INVALID, XKB_LED_NAME_CAPS,
    XKB_LED_NAME_NUM, XKB_LED_NAME_SCROLL, XKB_LEVEL_INVALID, XKB_MOD_INVALID, XKB_MOD_NAME_ALT,
    XKB_MOD_NAME_CAPS, XKB_MOD_NAME_CTRL, XKB_MOD_NAME_LOGO, XKB_MOD_NAME_NUM, XKB_MOD_NAME_SHIFT,
    xkb_context, xkb_context_flags, xkb_key_direction, xkb_keycode_t, xkb_keymap,
    xkb_keymap_compile_flags, xkb_keymap_format, xkb_keymap_key_iter_t, xkb_keysym_flags,
    xkb_keysym_t, xkb_layout_index_t, xkb_layout_mask_t, xkb_led_index_t, xkb_led_mask_t,
    xkb_level_index_t, xkb_log_level, xkb_mod_index_t, xkb_mod_mask_t, xkb_rule_names, xkb_state,
    xkb_state_component,
};
