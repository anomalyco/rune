//! C ABI types and resolved function table for `libxkbcommon` dead-key compose (`V_0.5.0`+).
//!
//! Layout and discriminants match `xkbcommon/xkbcommon-compose.h` and `xkbcommon-dl` 0.4.2 (MIT),
//! plus `xkb_compose_table_new_from_buffer` and `xkb_compose_table_ref` used directly by Rune.

#![allow(non_camel_case_types)]

use core::ffi::{c_char, c_int};
use core::fmt;
use core::marker::{PhantomData, PhantomPinned};

pub use crate::ffi::{xkbcommon_compose_handle, xkbcommon_compose_option};
use crate::types::{xkb_context, xkb_keysym_t};

/// Opaque `struct xkb_compose_table` handle (`!Send + !Sync`: refcounts are non-atomic).
#[repr(C)]
pub struct xkb_compose_table {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque `struct xkb_compose_state` handle (`!Send + !Sync`: refcounts are non-atomic).
#[repr(C)]
pub struct xkb_compose_state {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Flags affecting compose table compilation.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_compose_compile_flags {
    /// Do not apply any flags.
    XKB_COMPOSE_COMPILE_NO_FLAGS = 0,
}

/// Serialized compose file format.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_compose_format {
    /// Classic `libxkbcommon` / X11 `Compose` text format.
    XKB_COMPOSE_FORMAT_TEXT_V1 = 1,
}

/// Flags affecting compose state creation.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_compose_state_flags {
    /// Do not apply any flags.
    XKB_COMPOSE_STATE_NO_FLAGS = 0,
}

/// Progress status of an `xkb_compose_state`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_compose_status {
    /// Initial state; no sequence has started yet.
    XKB_COMPOSE_NOTHING = 0,
    /// In the middle of a matching compose sequence.
    XKB_COMPOSE_COMPOSING = 1,
    /// A complete sequence matched; read the output via `xkb_compose_state_get_utf8`.
    XKB_COMPOSE_COMPOSED = 2,
    /// The last keysym cancelled the active sequence.
    XKB_COMPOSE_CANCELLED = 3,
}

/// Whether `xkb_compose_state_feed` acted on the supplied keysym.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_compose_feed_result {
    /// The keysym had no effect on the compose state (for example, a modifier).
    XKB_COMPOSE_FEED_IGNORED = 0,
    /// The keysym was consumed and updated the compose state.
    XKB_COMPOSE_FEED_ACCEPTED = 1,
}

/// Resolved compose function pointers loaded from `libxkbcommon.so.0` (or `libxkbcommon.so`).
///
/// The underlying `dlopen` handle is kept resident for the process lifetime, so every function
/// pointer remains valid for `'static`.
#[derive(Copy, Clone)]
pub struct XkbCommonCompose {
    pub xkb_compose_table_new_from_locale: unsafe extern "C" fn(
        *mut xkb_context,
        *const c_char,
        xkb_compose_compile_flags,
    ) -> *mut xkb_compose_table,
    pub xkb_compose_table_new_from_buffer: unsafe extern "C" fn(
        *mut xkb_context,
        *const c_char,
        usize,
        *const c_char,
        xkb_compose_format,
        xkb_compose_compile_flags,
    ) -> *mut xkb_compose_table,
    pub xkb_compose_table_ref:
        unsafe extern "C" fn(*mut xkb_compose_table) -> *mut xkb_compose_table,
    pub xkb_compose_table_unref: unsafe extern "C" fn(*mut xkb_compose_table),
    pub xkb_compose_state_new: unsafe extern "C" fn(
        *mut xkb_compose_table,
        xkb_compose_state_flags,
    ) -> *mut xkb_compose_state,
    pub xkb_compose_state_unref: unsafe extern "C" fn(*mut xkb_compose_state),
    pub xkb_compose_state_feed:
        unsafe extern "C" fn(*mut xkb_compose_state, xkb_keysym_t) -> xkb_compose_feed_result,
    pub xkb_compose_state_reset: unsafe extern "C" fn(*mut xkb_compose_state),
    pub xkb_compose_state_get_status:
        unsafe extern "C" fn(*mut xkb_compose_state) -> xkb_compose_status,
    pub xkb_compose_state_get_utf8:
        unsafe extern "C" fn(*mut xkb_compose_state, *mut c_char, usize) -> c_int,
}

impl fmt::Debug for XkbCommonCompose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XkbCommonCompose").finish_non_exhaustive()
    }
}
