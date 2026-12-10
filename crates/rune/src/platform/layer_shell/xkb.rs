#![allow(unsafe_code)]
//! Dynamically loaded `libxkbcommon` wrapper for Wayland layer-shell overlays.
//!
//! Loads `libxkbcommon.so.0` (falling back to `libxkbcommon.so`) at runtime through
//! `xkbcommon-dl` — matching `winit` — plus `libloading` for the few symbols `xkbcommon-dl`
//! does not bind (`xkb_keymap_led_get_index`, `xkb_state_led_index_is_active`,
//! `xkb_compose_table_ref`, and in tests `xkb_compose_table_new_from_buffer`). Avoiding a
//! link-time `#[link(name = "xkbcommon")]` lets `x86_64-unknown-linux-musl` and headerless
//! Linux builds link without `libxkbcommon.a` / `libxkbcommon-dev`. If `dlopen` fails at
//! runtime (for example, in a `+crt-static` musl binary or on a host missing `libxkbcommon0`),
//! constructors return `None` instead of panicking.

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::NonNull;
use std::sync::OnceLock;

#[cfg(test)]
pub(crate) use xkbcommon_dl::keysyms;
use xkbcommon_dl::{
    XKB_LED_INVALID, XKB_MOD_INVALID, XkbCommon, xkb_compose_table, xkb_context,
    xkb_context_flags, xkb_keymap, xkb_keymap_compile_flags, xkb_keymap_format, xkb_keysym_t,
    xkb_state, xkb_state_component,
};

pub(crate) const MOD_INVALID: u32 = XKB_MOD_INVALID;
pub(crate) const LED_INVALID: u32 = XKB_LED_INVALID;
pub(crate) const STATE_MODS_EFFECTIVE: xkb_state_component =
    xkb_state_component::XKB_STATE_MODS_EFFECTIVE;

pub(crate) const MOD_NAME_SHIFT: &CStr = c"Shift";
pub(crate) const MOD_NAME_CAPS: &CStr = c"Lock";
pub(crate) const MOD_NAME_CTRL: &CStr = c"Control";
pub(crate) const MOD_NAME_NUM: &CStr = c"Mod2";
pub(crate) const LED_NAME_SCROLL: &CStr = c"Scroll Lock";

const SONAMES: &[&str] = &["libxkbcommon.so.0", "libxkbcommon.so"];

type KeymapLedGetIndexFn = unsafe extern "C" fn(*mut xkb_keymap, *const c_char) -> u32;
type StateLedIndexIsActiveFn = unsafe extern "C" fn(*mut xkb_state, u32) -> c_int;
type ComposeTableRefFn = unsafe extern "C" fn(*mut xkb_compose_table) -> *mut xkb_compose_table;
#[cfg(test)]
type ComposeTableNewFromBufferFn = unsafe extern "C" fn(
    *mut xkb_context,
    *const c_char,
    usize,
    *const c_char,
    xkbcommon_dl::xkb_compose_format,
    xkbcommon_dl::xkb_compose_compile_flags,
) -> *mut xkb_compose_table;

struct ExtraSymbols {
    /// Kept alive inside a `'static` `OnceLock` so the resolved function pointers stay mapped.
    _lib: libloading::Library,
    keymap_led_get_index: Option<KeymapLedGetIndexFn>,
    state_led_index_is_active: Option<StateLedIndexIsActiveFn>,
    compose_table_ref: Option<ComposeTableRefFn>,
    #[cfg(test)]
    compose_table_new_from_buffer: Option<ComposeTableNewFromBufferFn>,
}

/// # Safety
/// The caller must keep `lib` loaded for the entire lifetime the returned function pointer is
/// used, and `T` must match the exported C symbol's exact signature.
unsafe fn load_sym<T: Copy>(lib: &libloading::Library, name: &[u8]) -> Option<T> {
    // SAFETY: Guaranteed by the caller contract above.
    unsafe { lib.get::<T>(name).ok().map(|sym| *sym) }
}

fn extra() -> Option<&'static ExtraSymbols> {
    static EXTRA: OnceLock<Option<ExtraSymbols>> = OnceLock::new();
    EXTRA
        .get_or_init(|| {
            let lib = SONAMES.iter().find_map(|name| {
                // SAFETY: Loading the system `libxkbcommon` shared library matches
                // `xkbcommon-dl`'s SONAME search order.
                unsafe { libloading::Library::new(name).ok() }
            })?;
            // SAFETY: `_lib` is retained inside the `'static` `OnceLock` and never unloaded;
            // each type matches the public C declaration in `xkbcommon.h` / `xkbcommon-compose.h`.
            unsafe {
                Some(ExtraSymbols {
                    keymap_led_get_index: load_sym(&lib, b"xkb_keymap_led_get_index\0"),
                    state_led_index_is_active: load_sym(&lib, b"xkb_state_led_index_is_active\0"),
                    compose_table_ref: load_sym(&lib, b"xkb_compose_table_ref\0"),
                    #[cfg(test)]
                    compose_table_new_from_buffer: load_sym(
                        &lib,
                        b"xkb_compose_table_new_from_buffer\0",
                    ),
                    _lib: lib,
                })
            }
        })
        .as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keycode(u32);

impl Keycode {
    #[inline]
    pub(crate) const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub(crate) const fn raw(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct Keysym(u32);

impl Keysym {
    #[inline]
    pub(crate) const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub(crate) const fn raw(self) -> u32 {
        self.0
    }
}

/// Owned `xkb_context` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
pub(crate) struct Context {
    lib: &'static XkbCommon,
    ptr: NonNull<xkb_context>,
}

impl Context {
    pub(crate) fn new() -> Option<Self> {
        let lib = xkbcommon_dl::xkbcommon_option()?;
        // SAFETY: `xkb_context_new` takes only flags and returns a new reference or null.
        let ptr = NonNull::new(unsafe {
            (lib.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS)
        })?;
        Some(Self { lib, ptr })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: `self` owns one reference to `self.ptr`.
        unsafe { (self.lib.xkb_context_unref)(self.ptr.as_ptr()) };
    }
}

/// Owned `xkb_keymap` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
pub(crate) struct Keymap {
    lib: &'static XkbCommon,
    ptr: NonNull<xkb_keymap>,
}

impl Keymap {
    pub(crate) fn new_from_str(context: &Context, text: &str) -> Option<Self> {
        // SAFETY: `context.ptr` is a live `xkb_context`; `text` provides `text.len()` readable
        // bytes (`xkb_keymap_new_from_buffer` takes an explicit byte length without requiring a
        // trailing NUL).
        let ptr = unsafe {
            (context.lib.xkb_keymap_new_from_buffer)(
                context.ptr.as_ptr(),
                text.as_ptr().cast::<c_char>(),
                text.len(),
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        Some(Self { lib: context.lib, ptr: NonNull::new(ptr)? })
    }

    pub(crate) fn mod_get_index(&self, name: &str) -> u32 {
        let Ok(cname) = CString::new(name) else {
            return MOD_INVALID;
        };
        // SAFETY: `self.ptr` is a live `xkb_keymap` and `cname` is NUL-terminated.
        unsafe { (self.lib.xkb_keymap_mod_get_index)(self.ptr.as_ptr(), cname.as_ptr()) }
    }

    pub(crate) fn led_get_index(&self, name: &CStr) -> u32 {
        let Some(led_fn) = extra().and_then(|e| e.keymap_led_get_index) else {
            return LED_INVALID;
        };
        // SAFETY: `self.ptr` is a live `xkb_keymap` and `name` is NUL-terminated.
        unsafe { led_fn(self.ptr.as_ptr(), name.as_ptr()) }
    }

    pub(crate) fn key_get_syms_by_level(
        &self,
        key: Keycode,
        layout: u32,
        level: u32,
    ) -> &[Keysym] {
        let mut syms_out: *const xkb_keysym_t = std::ptr::null();
        // SAFETY: `self.ptr` is a live `xkb_keymap`; libxkbcommon writes a pointer to a
        // keymap-owned array of `len` `xkb_keysym_t` items into `syms_out`.
        let len = unsafe {
            (self.lib.xkb_keymap_key_get_syms_by_level)(
                self.ptr.as_ptr(),
                key.raw(),
                layout,
                level,
                &mut syms_out,
            )
        };
        if syms_out.is_null() || len <= 0 {
            return &[];
        }
        // SAFETY: `syms_out` points to `len` initialized `u32` keysyms valid for the borrow of
        // `&self`, and `Keysym` is `#[repr(transparent)]` over `u32`.
        unsafe { std::slice::from_raw_parts(syms_out.cast::<Keysym>(), len as usize) }
    }

    pub(crate) fn key_repeats(&self, key: Keycode) -> bool {
        // SAFETY: `self.ptr` is a live `xkb_keymap`.
        unsafe { (self.lib.xkb_keymap_key_repeats)(self.ptr.as_ptr(), key.raw()) != 0 }
    }

    #[cfg(test)]
    pub(crate) fn as_raw_ptr(&self) -> *mut xkb_keymap {
        self.ptr.as_ptr()
    }
}

impl Clone for Keymap {
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is a live `xkb_keymap`; `xkb_keymap_ref` increments its reference
        // count and returns the same non-null pointer.
        let ptr = unsafe { NonNull::new_unchecked((self.lib.xkb_keymap_ref)(self.ptr.as_ptr())) };
        Self { lib: self.lib, ptr }
    }
}

impl Drop for Keymap {
    fn drop(&mut self) {
        // SAFETY: `self` owns one reference to `self.ptr`.
        unsafe { (self.lib.xkb_keymap_unref)(self.ptr.as_ptr()) };
    }
}

/// Owned `xkb_state` paired with a retained reference to its `Keymap`.
pub(crate) struct State {
    keymap: Keymap,
    ptr: NonNull<xkb_state>,
}

impl State {
    pub(crate) fn new(keymap: &Keymap) -> Option<Self> {
        // SAFETY: `keymap.ptr` is a live `xkb_keymap`.
        let ptr = NonNull::new(unsafe { (keymap.lib.xkb_state_new)(keymap.ptr.as_ptr()) })?;
        Some(Self { keymap: keymap.clone(), ptr })
    }

    #[inline]
    pub(crate) fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub(crate) fn update_mask(
        &mut self,
        depressed_mods: u32,
        latched_mods: u32,
        locked_mods: u32,
        depressed_layout: u32,
        latched_layout: u32,
        locked_layout: u32,
    ) {
        // SAFETY: `self.ptr` is a live `xkb_state`.
        let _changed = unsafe {
            (self.keymap.lib.xkb_state_update_mask)(
                self.ptr.as_ptr(),
                depressed_mods,
                latched_mods,
                locked_mods,
                depressed_layout,
                latched_layout,
                locked_layout,
            )
        };
    }

    pub(crate) fn serialize_mods(&self, components: xkb_state_component) -> u32 {
        // SAFETY: `self.ptr` is a live `xkb_state`.
        unsafe { (self.keymap.lib.xkb_state_serialize_mods)(self.ptr.as_ptr(), components) }
    }

    pub(crate) fn mod_name_is_active(&self, name: &CStr, components: xkb_state_component) -> bool {
        // SAFETY: `self.ptr` is a live `xkb_state` and `name` is NUL-terminated.
        unsafe {
            (self.keymap.lib.xkb_state_mod_name_is_active)(
                self.ptr.as_ptr(),
                name.as_ptr(),
                components,
            ) == 1
        }
    }

    pub(crate) fn led_index_is_active(&self, idx: u32) -> bool {
        let Some(led_fn) = extra().and_then(|e| e.state_led_index_is_active) else {
            return false;
        };
        // SAFETY: `self.ptr` is a live `xkb_state`. libxkbcommon returns 1 if active, 0 if
        // inactive, and -1 if `idx` is invalid.
        unsafe { led_fn(self.ptr.as_ptr(), idx) == 1 }
    }

    pub(crate) fn key_get_layout(&self, key: Keycode) -> u32 {
        // SAFETY: `self.ptr` is a live `xkb_state`.
        unsafe { (self.keymap.lib.xkb_state_key_get_layout)(self.ptr.as_ptr(), key.raw()) }
    }

    pub(crate) fn key_get_one_sym(&self, key: Keycode) -> Keysym {
        // SAFETY: `self.ptr` is a live `xkb_state`.
        Keysym::new(unsafe {
            (self.keymap.lib.xkb_state_key_get_one_sym)(self.ptr.as_ptr(), key.raw())
        })
    }

    pub(crate) fn key_get_utf8(&self, key: Keycode) -> String {
        read_utf8_snprintf(|ptr, len| {
            // SAFETY: `self.ptr` is a live `xkb_state`; `read_utf8_snprintf` passes a writable
            // buffer of `len` bytes.
            unsafe { (self.keymap.lib.xkb_state_key_get_utf8)(self.ptr.as_ptr(), key.raw(), ptr, len) }
        })
        .unwrap_or_default()
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: `self` owns one reference to `self.ptr`.
        unsafe { (self.keymap.lib.xkb_state_unref)(self.ptr.as_ptr()) };
    }
}

pub(crate) fn keysym_to_utf8(sym: Keysym) -> String {
    let Some(lib) = xkbcommon_dl::xkbcommon_option() else {
        return String::new();
    };
    let mut buf = [0u8; 16];
    // SAFETY: `buf` is valid for writing `buf.len()` bytes; `xkb_keysym_to_utf8` writes a
    // NUL-terminated UTF-8 sequence and returns 0 when unmapped, -1 if `buf` is too small, or the
    // byte length including the trailing NUL.
    let len = unsafe { (lib.xkb_keysym_to_utf8)(sym.raw(), buf.as_mut_ptr().cast(), buf.len()) };
    if len <= 1 {
        return String::new();
    }
    let text_len = (len as usize - 1).min(buf.len());
    std::str::from_utf8(&buf[..text_len]).map(str::to_owned).unwrap_or_default()
}

pub(crate) fn keysym_to_utf32(sym: Keysym) -> u32 {
    let Some(lib) = xkbcommon_dl::xkbcommon_option() else {
        return 0;
    };
    // SAFETY: `xkb_keysym_to_utf32` is a pure function over a `u32` keysym.
    unsafe { (lib.xkb_keysym_to_utf32)(sym.raw()) }
}

/// Reads a NUL-terminated UTF-8 string from an `snprintf`-style libxkbcommon query (returns the
/// required byte length excluding the trailing NUL, or `<= 0` when empty / errored). Uses a
/// 64-byte stack buffer on the fast path and retries once on the heap for longer outputs.
fn read_utf8_snprintf(mut fill: impl FnMut(*mut c_char, usize) -> c_int) -> Option<String> {
    let mut stack = [0u8; 64];
    let n = fill(stack.as_mut_ptr().cast(), stack.len());
    if n <= 0 {
        return None;
    }
    let len = n as usize;
    if len < stack.len() {
        return std::str::from_utf8(&stack[..len]).ok().map(str::to_owned);
    }
    let cap = len.checked_add(1)?;
    let mut heap = vec![0u8; cap];
    let written = fill(heap.as_mut_ptr().cast(), heap.len());
    if written <= 0 {
        return None;
    }
    heap.truncate((written as usize).min(len));
    String::from_utf8(heap).ok()
}

pub(crate) mod compose {
    use std::borrow::Cow;
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::ptr::NonNull;

    use xkbcommon_dl::{
        XkbCommonCompose, xkb_compose_compile_flags, xkb_compose_feed_result, xkb_compose_state,
        xkb_compose_state_flags, xkb_compose_status, xkb_compose_table,
    };

    use super::{ComposeTableRefFn, Context, Keysym, read_utf8_snprintf};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum FeedResult {
        Ignored,
        Accepted,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Status {
        Nothing,
        Composing,
        Composed,
        Cancelled,
    }

    /// Owned `xkb_compose_table` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
    pub(crate) struct Table {
        lib: &'static XkbCommonCompose,
        ref_fn: ComposeTableRefFn,
        ptr: NonNull<xkb_compose_table>,
    }

    impl Table {
        pub(crate) fn new_from_locale(context: &Context, locale: &OsStr) -> Option<Self> {
            let lib = xkbcommon_dl::xkbcommon_compose_option()?;
            let ref_fn = super::extra()?.compose_table_ref?;
            let bytes = locale.as_bytes();
            let c_locale = match CStr::from_bytes_with_nul(bytes) {
                Ok(cstr) => Cow::Borrowed(cstr),
                Err(_) => Cow::Owned(CString::new(bytes).ok()?),
            };
            // SAFETY: `context.ptr` is a live `xkb_context` and `c_locale` is NUL-terminated.
            let ptr = unsafe {
                (lib.xkb_compose_table_new_from_locale)(
                    context.ptr.as_ptr(),
                    c_locale.as_ptr(),
                    xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
                )
            };
            Some(Self { lib, ref_fn, ptr: NonNull::new(ptr)? })
        }

        #[cfg(test)]
        pub(crate) fn new_from_buffer(
            context: &Context,
            buffer: &[u8],
            locale: &str,
        ) -> Option<Self> {
            let lib = xkbcommon_dl::xkbcommon_compose_option()?;
            let ext = super::extra()?;
            let ref_fn = ext.compose_table_ref?;
            let from_buf = ext.compose_table_new_from_buffer?;
            let c_locale = CString::new(locale).ok()?;
            // SAFETY: `context.ptr` is a live `xkb_context`, `buffer` provides `buffer.len()`
            // readable bytes, and `c_locale` is NUL-terminated.
            let ptr = unsafe {
                from_buf(
                    context.ptr.as_ptr(),
                    buffer.as_ptr().cast(),
                    buffer.len(),
                    c_locale.as_ptr(),
                    xkbcommon_dl::xkb_compose_format::XKB_COMPOSE_FORMAT_TEXT_V1,
                    xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
                )
            };
            Some(Self { lib, ref_fn, ptr: NonNull::new(ptr)? })
        }
    }

    impl Clone for Table {
        fn clone(&self) -> Self {
            // SAFETY: `self.ptr` is a live `xkb_compose_table`; `xkb_compose_table_ref` increments
            // its reference count and returns the same non-null pointer.
            let ptr = unsafe { NonNull::new_unchecked((self.ref_fn)(self.ptr.as_ptr())) };
            Self { lib: self.lib, ref_fn: self.ref_fn, ptr }
        }
    }

    impl Drop for Table {
        fn drop(&mut self) {
            // SAFETY: `self` owns one reference to `self.ptr`.
            unsafe { (self.lib.xkb_compose_table_unref)(self.ptr.as_ptr()) };
        }
    }

    /// Owned `xkb_compose_state` handle (`!Send + !Sync`).
    pub(crate) struct State {
        lib: &'static XkbCommonCompose,
        ptr: NonNull<xkb_compose_state>,
    }

    impl State {
        pub(crate) fn new(table: &Table) -> Option<Self> {
            // SAFETY: `table.ptr` is a live `xkb_compose_table`.
            let ptr = unsafe {
                (table.lib.xkb_compose_state_new)(
                    table.ptr.as_ptr(),
                    xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS,
                )
            };
            Some(Self { lib: table.lib, ptr: NonNull::new(ptr)? })
        }

        pub(crate) fn feed(&mut self, sym: Keysym) -> FeedResult {
            // SAFETY: `self.ptr` is a live `xkb_compose_state`.
            match unsafe { (self.lib.xkb_compose_state_feed)(self.ptr.as_ptr(), sym.raw()) } {
                xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED => FeedResult::Ignored,
                xkb_compose_feed_result::XKB_COMPOSE_FEED_ACCEPTED => FeedResult::Accepted,
            }
        }

        pub(crate) fn reset(&mut self) {
            // SAFETY: `self.ptr` is a live `xkb_compose_state`.
            unsafe { (self.lib.xkb_compose_state_reset)(self.ptr.as_ptr()) };
        }

        pub(crate) fn status(&self) -> Status {
            // SAFETY: `self.ptr` is a live `xkb_compose_state`.
            match unsafe { (self.lib.xkb_compose_state_get_status)(self.ptr.as_ptr()) } {
                xkb_compose_status::XKB_COMPOSE_NOTHING => Status::Nothing,
                xkb_compose_status::XKB_COMPOSE_COMPOSING => Status::Composing,
                xkb_compose_status::XKB_COMPOSE_COMPOSED => Status::Composed,
                xkb_compose_status::XKB_COMPOSE_CANCELLED => Status::Cancelled,
            }
        }

        pub(crate) fn utf8(&self) -> Option<String> {
            read_utf8_snprintf(|ptr, len| {
                // SAFETY: `self.ptr` is a live `xkb_compose_state`; `read_utf8_snprintf` passes a
                // writable buffer of `len` bytes.
                unsafe { (self.lib.xkb_compose_state_get_utf8)(self.ptr.as_ptr(), ptr, len) }
            })
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            // SAFETY: `self` owns one reference to `self.ptr`.
            unsafe { (self.lib.xkb_compose_state_unref)(self.ptr.as_ptr()) };
        }
    }
}

#[cfg(test)]
#[path = "xkb_tests.rs"]
mod tests;
