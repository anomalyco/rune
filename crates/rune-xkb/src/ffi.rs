//! `OnceLock`-cached `libc::dlopen` loader for `libxkbcommon.so.0` and `libxkbcommon-x11.so.0`.
//!
//! Each successfully loaded shared library handle stays mapped for the lifetime of the process so
//! resolved function pointers can never dangle. If a candidate SONAME is missing a required symbol
//! its handle is closed with `libc::dlclose` before the fallback SONAME is tried.

#![allow(unsafe_code, non_camel_case_types)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt;
use std::sync::OnceLock;

use crate::compose::XkbCommonCompose;
use crate::types::{
    xkb_context, xkb_context_flags, xkb_keycode_t, xkb_keymap, xkb_keymap_compile_flags,
    xkb_keymap_format, xkb_keysym_t, xkb_layout_index_t, xkb_led_index_t, xkb_level_index_t,
    xkb_mod_index_t, xkb_mod_mask_t, xkb_rule_names, xkb_state, xkb_state_component,
};

const XKBCOMMON_SONAMES: &[&CStr] = &[c"libxkbcommon.so.0", c"libxkbcommon.so"];
const XKBCOMMON_X11_SONAMES: &[&CStr] = &[c"libxkbcommon-x11.so.0", c"libxkbcommon-x11.so"];

/// Resolved core function pointers loaded from `libxkbcommon.so.0` (or `libxkbcommon.so`).
///
/// Includes `xkb_keymap_led_get_index` and `xkb_state_led_index_is_active` alongside the symbols
/// previously exposed by `xkbcommon-dl`, covering 100% of Rune's runtime calls.
#[derive(Copy, Clone)]
pub struct XkbCommon {
    pub xkb_keysym_to_utf8: unsafe extern "C" fn(xkb_keysym_t, *mut c_char, usize) -> c_int,
    pub xkb_keysym_to_utf32: unsafe extern "C" fn(xkb_keysym_t) -> u32,
    pub xkb_context_new: unsafe extern "C" fn(xkb_context_flags) -> *mut xkb_context,
    pub xkb_context_unref: unsafe extern "C" fn(*mut xkb_context),
    pub xkb_keymap_new_from_buffer: unsafe extern "C" fn(
        *mut xkb_context,
        *const c_char,
        usize,
        xkb_keymap_format,
        xkb_keymap_compile_flags,
    ) -> *mut xkb_keymap,
    pub xkb_keymap_new_from_names: unsafe extern "C" fn(
        *mut xkb_context,
        *const xkb_rule_names,
        xkb_keymap_compile_flags,
    ) -> *mut xkb_keymap,
    pub xkb_keymap_ref: unsafe extern "C" fn(*mut xkb_keymap) -> *mut xkb_keymap,
    pub xkb_keymap_unref: unsafe extern "C" fn(*mut xkb_keymap),
    pub xkb_keymap_key_get_syms_by_level: unsafe extern "C" fn(
        *mut xkb_keymap,
        xkb_keycode_t,
        xkb_layout_index_t,
        xkb_level_index_t,
        *mut *const xkb_keysym_t,
    ) -> c_int,
    pub xkb_keymap_key_repeats: unsafe extern "C" fn(*mut xkb_keymap, xkb_keycode_t) -> c_int,
    pub xkb_keymap_mod_get_index:
        unsafe extern "C" fn(*mut xkb_keymap, *const c_char) -> xkb_mod_index_t,
    pub xkb_keymap_led_get_index:
        unsafe extern "C" fn(*mut xkb_keymap, *const c_char) -> xkb_led_index_t,
    pub xkb_keymap_num_layouts: unsafe extern "C" fn(*mut xkb_keymap) -> xkb_layout_index_t,
    pub xkb_keymap_layout_get_name:
        unsafe extern "C" fn(*mut xkb_keymap, xkb_layout_index_t) -> *const c_char,
    pub xkb_state_new: unsafe extern "C" fn(*mut xkb_keymap) -> *mut xkb_state,
    pub xkb_state_unref: unsafe extern "C" fn(*mut xkb_state),
    pub xkb_state_update_mask: unsafe extern "C" fn(
        *mut xkb_state,
        xkb_mod_mask_t,
        xkb_mod_mask_t,
        xkb_mod_mask_t,
        xkb_layout_index_t,
        xkb_layout_index_t,
        xkb_layout_index_t,
    ) -> xkb_state_component,
    pub xkb_state_key_get_utf8:
        unsafe extern "C" fn(*mut xkb_state, xkb_keycode_t, *mut c_char, usize) -> c_int,
    pub xkb_state_key_get_one_sym:
        unsafe extern "C" fn(*mut xkb_state, xkb_keycode_t) -> xkb_keysym_t,
    pub xkb_state_key_get_layout:
        unsafe extern "C" fn(*mut xkb_state, xkb_keycode_t) -> xkb_layout_index_t,
    pub xkb_state_mod_name_is_active:
        unsafe extern "C" fn(*mut xkb_state, *const c_char, xkb_state_component) -> c_int,
    pub xkb_state_led_index_is_active:
        unsafe extern "C" fn(*mut xkb_state, xkb_led_index_t) -> c_int,
    pub xkb_state_serialize_mods:
        unsafe extern "C" fn(*mut xkb_state, xkb_state_component) -> xkb_mod_mask_t,
    pub xkb_state_serialize_layout:
        unsafe extern "C" fn(*mut xkb_state, xkb_state_component) -> xkb_layout_index_t,
}

impl fmt::Debug for XkbCommon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XkbCommon").finish_non_exhaustive()
    }
}

/// Resolves `name` from a live `dlopen` handle and reinterprets it as function pointer `T`.
///
/// # Safety
///
/// `handle` must be a non-null handle returned by `libc::dlopen` that remains resident for the
/// lifetime of the returned function pointer, and `T` must be a `Copy` function pointer type
/// matching the exact C ABI signature of `name`.
unsafe fn dlsym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    const {
        assert!(core::mem::size_of::<T>() == core::mem::size_of::<*mut c_void>());
        assert!(core::mem::align_of::<T>() <= core::mem::align_of::<*mut c_void>());
    }
    // SAFETY: Caller guarantees `handle` is a live `dlopen` handle and `name` is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `sym` is non-null, `size_of`/`align_of` are verified above, POSIX guarantees `dlsym`
    // object-to-function pointer compatibility, and caller guarantees `T` matches the C ABI.
    Some(unsafe { core::mem::transmute_copy::<*mut c_void, T>(&sym) })
}

/// Opens the first loadable SONAME in `sonames` whose symbols all resolve via `resolve`.
///
/// On `Some`, the `dlopen` handle is intentionally leaked for the process lifetime so resolved
/// function pointers stay valid for `'static`. On `None`, the handle is closed before continuing.
///
/// # Safety
///
/// `resolve` may only assume its argument is a non-null `libc::dlopen` handle that stays mapped
/// for the process lifetime if and only if `resolve` returns `Some`.
unsafe fn open_first<T>(
    sonames: &[&CStr],
    resolve: unsafe fn(*mut c_void) -> Option<T>,
) -> Option<T> {
    for &soname in sonames {
        // SAFETY: `soname` is a NUL-terminated static string; `RTLD_LAZY | RTLD_LOCAL` isolates
        // symbols and returns null cleanly when the library is absent.
        let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is non-null from `dlopen` above and stays mapped for the process
        // lifetime when `resolve` returns `Some`; caller guarantees `resolve` relies on no more.
        let table = unsafe { resolve(handle) };
        if let Some(table) = table {
            return Some(table);
        }
        // SAFETY: `handle` came from `dlopen` above and no function pointers escaped on `None`.
        unsafe {
            libc::dlclose(handle);
        }
    }
    None
}

/// # Safety
///
/// `handle` must be a non-null `libxkbcommon` `dlopen` handle that remains loaded for `'static`
/// if this function returns `Some`.
unsafe fn resolve_xkbcommon(handle: *mut c_void) -> Option<XkbCommon> {
    // SAFETY: Caller guarantees `handle` is a live `libxkbcommon` handle retained on `Some`;
    // every field signature matches `xkbcommon/xkbcommon.h`.
    unsafe {
        Some(XkbCommon {
            xkb_keysym_to_utf8: dlsym(handle, c"xkb_keysym_to_utf8")?,
            xkb_keysym_to_utf32: dlsym(handle, c"xkb_keysym_to_utf32")?,
            xkb_context_new: dlsym(handle, c"xkb_context_new")?,
            xkb_context_unref: dlsym(handle, c"xkb_context_unref")?,
            xkb_keymap_new_from_buffer: dlsym(handle, c"xkb_keymap_new_from_buffer")?,
            xkb_keymap_new_from_names: dlsym(handle, c"xkb_keymap_new_from_names")?,
            xkb_keymap_ref: dlsym(handle, c"xkb_keymap_ref")?,
            xkb_keymap_unref: dlsym(handle, c"xkb_keymap_unref")?,
            xkb_keymap_key_get_syms_by_level: dlsym(handle, c"xkb_keymap_key_get_syms_by_level")?,
            xkb_keymap_key_repeats: dlsym(handle, c"xkb_keymap_key_repeats")?,
            xkb_keymap_mod_get_index: dlsym(handle, c"xkb_keymap_mod_get_index")?,
            xkb_keymap_led_get_index: dlsym(handle, c"xkb_keymap_led_get_index")?,
            xkb_keymap_num_layouts: dlsym(handle, c"xkb_keymap_num_layouts")?,
            xkb_keymap_layout_get_name: dlsym(handle, c"xkb_keymap_layout_get_name")?,
            xkb_state_new: dlsym(handle, c"xkb_state_new")?,
            xkb_state_unref: dlsym(handle, c"xkb_state_unref")?,
            xkb_state_update_mask: dlsym(handle, c"xkb_state_update_mask")?,
            xkb_state_key_get_utf8: dlsym(handle, c"xkb_state_key_get_utf8")?,
            xkb_state_key_get_one_sym: dlsym(handle, c"xkb_state_key_get_one_sym")?,
            xkb_state_key_get_layout: dlsym(handle, c"xkb_state_key_get_layout")?,
            xkb_state_mod_name_is_active: dlsym(handle, c"xkb_state_mod_name_is_active")?,
            xkb_state_led_index_is_active: dlsym(handle, c"xkb_state_led_index_is_active")?,
            xkb_state_serialize_mods: dlsym(handle, c"xkb_state_serialize_mods")?,
            xkb_state_serialize_layout: dlsym(handle, c"xkb_state_serialize_layout")?,
        })
    }
}

/// # Safety
///
/// `handle` must be a non-null `libxkbcommon` `dlopen` handle that remains loaded for `'static`
/// if this function returns `Some`.
unsafe fn resolve_compose(handle: *mut c_void) -> Option<XkbCommonCompose> {
    // SAFETY: Caller guarantees `handle` is a live `libxkbcommon` handle retained on `Some`;
    // every field signature matches `xkbcommon/xkbcommon-compose.h`.
    unsafe {
        Some(XkbCommonCompose {
            xkb_compose_table_new_from_locale: dlsym(handle, c"xkb_compose_table_new_from_locale")?,
            xkb_compose_table_new_from_buffer: dlsym(handle, c"xkb_compose_table_new_from_buffer")?,
            xkb_compose_table_ref: dlsym(handle, c"xkb_compose_table_ref")?,
            xkb_compose_table_unref: dlsym(handle, c"xkb_compose_table_unref")?,
            xkb_compose_state_new: dlsym(handle, c"xkb_compose_state_new")?,
            xkb_compose_state_unref: dlsym(handle, c"xkb_compose_state_unref")?,
            xkb_compose_state_feed: dlsym(handle, c"xkb_compose_state_feed")?,
            xkb_compose_state_reset: dlsym(handle, c"xkb_compose_state_reset")?,
            xkb_compose_state_get_status: dlsym(handle, c"xkb_compose_state_get_status")?,
            xkb_compose_state_get_utf8: dlsym(handle, c"xkb_compose_state_get_utf8")?,
        })
    }
}

/// Returns the lazily loaded core `libxkbcommon` symbol table, or `None` if unavailable.
pub fn xkbcommon_option() -> Option<&'static XkbCommon> {
    static XKBCOMMON: OnceLock<Option<XkbCommon>> = OnceLock::new();
    XKBCOMMON
        .get_or_init(|| {
            // SAFETY: `resolve_xkbcommon` only relies on a live `dlopen` handle retained on `Some`.
            unsafe { open_first(XKBCOMMON_SONAMES, resolve_xkbcommon) }
        })
        .as_ref()
}

/// Returns the lazily loaded core `libxkbcommon` symbol table, panicking if unavailable.
pub fn xkbcommon_handle() -> &'static XkbCommon {
    xkbcommon_option().expect("Library libxkbcommon.so could not be loaded.")
}

/// Returns the lazily loaded `libxkbcommon` compose symbol table, or `None` if unavailable.
pub fn xkbcommon_compose_option() -> Option<&'static XkbCommonCompose> {
    static XKBCOMMON_COMPOSE: OnceLock<Option<XkbCommonCompose>> = OnceLock::new();
    XKBCOMMON_COMPOSE
        .get_or_init(|| {
            // SAFETY: `resolve_compose` only relies on a live `dlopen` handle retained on `Some`.
            unsafe { open_first(XKBCOMMON_SONAMES, resolve_compose) }
        })
        .as_ref()
}

/// Returns the lazily loaded `libxkbcommon` compose symbol table, panicking if unavailable.
pub fn xkbcommon_compose_handle() -> &'static XkbCommonCompose {
    xkbcommon_compose_option().expect("Could not load compose module from libxkbcommon.so.")
}

/// Optional X11 helper bindings loaded lazily from `libxkbcommon-x11.so.0`.
pub mod x11 {
    use core::ffi::{c_int, c_void};
    use core::fmt;
    use std::sync::OnceLock;

    use super::{XKBCOMMON_X11_SONAMES, dlsym, open_first};
    use crate::types::{xkb_context, xkb_keymap, xkb_keymap_compile_flags, xkb_state};

    /// Opaque XCB connection alias matching `xkbcommon_dl::x11::xcb_connection_t`.
    pub type xcb_connection_t = c_void;

    /// Minimum XKB extension major version required by `libxkbcommon-x11`.
    pub const XKB_X11_MIN_MAJOR_XKB_VERSION: u16 = 1;
    /// Minimum XKB extension minor version required by `libxkbcommon-x11`.
    pub const XKB_X11_MIN_MINOR_XKB_VERSION: u16 = 0;

    /// Flags affecting `xkb_x11_setup_xkb_extension`.
    #[repr(C)]
    #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
    pub enum xkb_x11_setup_xkb_extension_flags {
        /// Do not apply any flags.
        XKB_X11_SETUP_XKB_EXTENSION_NO_FLAGS = 0,
    }

    /// Resolved function pointers loaded from `libxkbcommon-x11.so.0` (or `libxkbcommon-x11.so`).
    #[derive(Copy, Clone)]
    pub struct XkbCommonX11 {
        pub xkb_x11_setup_xkb_extension: unsafe extern "C" fn(
            *mut xcb_connection_t,
            u16,
            u16,
            xkb_x11_setup_xkb_extension_flags,
            *mut u16,
            *mut u16,
            *mut u8,
            *mut u8,
        ) -> c_int,
        pub xkb_x11_get_core_keyboard_device_id:
            unsafe extern "C" fn(*mut xcb_connection_t) -> i32,
        pub xkb_x11_keymap_new_from_device: unsafe extern "C" fn(
            *mut xkb_context,
            *mut xcb_connection_t,
            i32,
            xkb_keymap_compile_flags,
        ) -> *mut xkb_keymap,
        pub xkb_x11_state_new_from_device:
            unsafe extern "C" fn(*mut xkb_keymap, *mut xcb_connection_t, i32) -> *mut xkb_state,
    }

    impl fmt::Debug for XkbCommonX11 {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("XkbCommonX11").finish_non_exhaustive()
        }
    }

    /// # Safety
    ///
    /// `handle` must be a non-null `libxkbcommon-x11` `dlopen` handle that remains loaded for
    /// `'static` if this function returns `Some`.
    unsafe fn resolve_x11(handle: *mut c_void) -> Option<XkbCommonX11> {
        // SAFETY: Caller guarantees `handle` is a live `libxkbcommon-x11` handle retained on
        // `Some`; every field signature matches `xkbcommon/xkbcommon-x11.h`.
        unsafe {
            Some(XkbCommonX11 {
                xkb_x11_setup_xkb_extension: dlsym(handle, c"xkb_x11_setup_xkb_extension")?,
                xkb_x11_get_core_keyboard_device_id: dlsym(
                    handle,
                    c"xkb_x11_get_core_keyboard_device_id",
                )?,
                xkb_x11_keymap_new_from_device: dlsym(handle, c"xkb_x11_keymap_new_from_device")?,
                xkb_x11_state_new_from_device: dlsym(handle, c"xkb_x11_state_new_from_device")?,
            })
        }
    }

    /// Returns the lazily loaded `libxkbcommon-x11` symbol table, or `None` if unavailable.
    pub fn xkbcommon_x11_option() -> Option<&'static XkbCommonX11> {
        static XKBCOMMON_X11: OnceLock<Option<XkbCommonX11>> = OnceLock::new();
        XKBCOMMON_X11
            .get_or_init(|| {
                // SAFETY: `resolve_x11` only relies on a live `dlopen` handle retained on `Some`.
                unsafe { open_first(XKBCOMMON_X11_SONAMES, resolve_x11) }
            })
            .as_ref()
    }

    /// Returns the lazily loaded `libxkbcommon-x11` symbol table, panicking if unavailable.
    pub fn xkbcommon_x11_handle() -> &'static XkbCommonX11 {
        xkbcommon_x11_option().expect("Library libxkbcommon-x11.so could not be loaded.")
    }
}
