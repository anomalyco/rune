//! Shared `libxkbcommon` keyboard translation, modifier resolution, and dead-key compose.
//!
//! Dynamically loads `libxkbcommon.so.0` (falling back to `libxkbcommon.so`) via `xkbcommon-dl`
//! plus `libc::dlopen`/`dlsym` for the few symbols `xkbcommon-dl` omits (`xkb_keymap_led_get_index`,
//! `xkb_state_led_index_is_active`, `xkb_compose_table_ref`, `xkb_compose_table_new_from_buffer`).

#![allow(unsafe_code)]

pub mod compose;
pub(crate) mod keymap;
pub(crate) mod state;
#[cfg(test)]
mod tests;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ops::Deref;
#[cfg(feature = "wayland")]
use std::os::fd::OwnedFd;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use xkbcommon_dl::keysyms;
pub use xkbcommon_dl::{
    XKB_LED_INVALID as LED_INVALID, XKB_MOD_INVALID as MOD_INVALID, xkb_state_component,
};
use xkbcommon_dl::{
    self as xkb, XkbCommon, XkbCommonCompose, xkb_compose_compile_flags, xkb_compose_format,
    xkb_compose_status, xkb_compose_table, xkb_context, xkb_context_flags, xkb_keymap, xkb_state,
    xkbcommon_compose_handle, xkbcommon_handle,
};

use crate::event::ElementState;
use crate::keyboard::{Key, KeyEvent, KeyLocation, SmolStr, scancode};

use self::compose::{ComposeStatus, XkbComposeState, XkbComposeTable};
pub use self::keymap::XkbKeymap;
pub use self::keymap::XkbKeymap as Keymap;
pub use self::state::XkbState;
pub use self::state::XkbState as State;

pub const STATE_MODS_EFFECTIVE: xkb_state_component =
    xkb_state_component::XKB_STATE_MODS_EFFECTIVE;

pub const MOD_NAME_SHIFT: &CStr = c"Shift";
pub const MOD_NAME_CAPS: &CStr = c"Lock";
pub const MOD_NAME_CTRL: &CStr = c"Control";
pub const MOD_NAME_NUM: &CStr = c"Mod2";
pub const LED_NAME_SCROLL: &CStr = c"Scroll Lock";

const SONAMES: &[&CStr] = &[c"libxkbcommon.so.0", c"libxkbcommon.so"];

pub(crate) type KeymapLedGetIndexFn = unsafe extern "C" fn(*mut xkb_keymap, *const c_char) -> u32;
pub(crate) type StateLedIndexIsActiveFn = unsafe extern "C" fn(*mut xkb_state, u32) -> c_int;
pub(crate) type ComposeTableRefFn =
    unsafe extern "C" fn(*mut xkb_compose_table) -> *mut xkb_compose_table;
pub(crate) type ComposeTableNewFromBufferFn = unsafe extern "C" fn(
    *mut xkb_context,
    *const c_char,
    usize,
    *const c_char,
    xkb_compose_format,
    xkb_compose_compile_flags,
) -> *mut xkb_compose_table;

pub(crate) struct ExtraSymbols {
    pub(crate) keymap_led_get_index: Option<KeymapLedGetIndexFn>,
    pub(crate) state_led_index_is_active: Option<StateLedIndexIsActiveFn>,
    pub(crate) compose_table_ref: Option<ComposeTableRefFn>,
    pub(crate) compose_table_new_from_buffer: Option<ComposeTableNewFromBufferFn>,
}

/// # Safety
/// `handle` must be a live handle returned by `libc::dlopen`, and `T` must match the C symbol's
/// exact ABI signature.
unsafe fn dlsym_opt<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: Caller guarantees `handle` is live and `name` is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `T` is a function pointer matching `name`.
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&sym) })
}

pub(crate) fn extra_symbols() -> Option<&'static ExtraSymbols> {
    static EXTRA: OnceLock<Option<ExtraSymbols>> = OnceLock::new();
    EXTRA
        .get_or_init(|| {
            let handle = SONAMES.iter().find_map(|soname| {
                // SAFETY: `soname` is a static NUL-terminated shared-library name; handle stays
                // mapped for the process lifetime so resolved function pointers stay valid.
                let ptr = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                (!ptr.is_null()).then_some(ptr)
            })?;
            // SAFETY: `handle` stays loaded for `'static`; signatures match `xkbcommon.h` and
            // `xkbcommon-compose.h`.
            unsafe {
                Some(ExtraSymbols {
                    keymap_led_get_index: dlsym_opt(handle, c"xkb_keymap_led_get_index"),
                    state_led_index_is_active: dlsym_opt(handle, c"xkb_state_led_index_is_active"),
                    compose_table_ref: dlsym_opt(handle, c"xkb_compose_table_ref"),
                    compose_table_new_from_buffer: dlsym_opt(
                        handle,
                        c"xkb_compose_table_new_from_buffer",
                    ),
                })
            }
        })
        .as_ref()
}

/// XKB keycode (Wayland evdev scancode + 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keycode(u32);

impl Keycode {
    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// XKB keysym (`xkb_keysym_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Keysym(u32);

impl Keysym {
    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

static RESET_DEAD_KEYS: AtomicBool = AtomicBool::new(false);
static XKBH_CELL: OnceLock<&'static XkbCommon> = OnceLock::new();
static XKBCH_CELL: OnceLock<&'static XkbCommonCompose> = OnceLock::new();
#[cfg(feature = "x11")]
static XKBXH_CELL: OnceLock<&'static xkb::x11::XkbCommonX11> = OnceLock::new();

pub(crate) fn xkbh() -> &'static XkbCommon {
    XKBH_CELL.get_or_init(xkbcommon_handle)
}

pub(crate) fn xkbch() -> &'static XkbCommonCompose {
    XKBCH_CELL.get_or_init(xkbcommon_compose_handle)
}

#[cfg(feature = "x11")]
pub(crate) fn xkbxh() -> &'static xkb::x11::XkbCommonX11 {
    XKBXH_CELL.get_or_init(xkb::x11::xkbcommon_x11_handle)
}

/// Signals XKB compose states to reset pending dead-key sequences on the next key press.
#[inline]
pub(crate) fn reset_dead_keys() {
    RESET_DEAD_KEYS.store(true, Ordering::SeqCst);
}

/// Converts an XKB [`Keysym`] to its UTF-8 representation (empty string when unmapped).
pub fn keysym_to_utf8(sym: Keysym) -> String {
    let Some(lib) = xkb::xkbcommon_option() else {
        return String::new();
    };
    let mut buf = [0u8; 16];
    // SAFETY: `buf` is valid for writing `buf.len()` bytes; `xkb_keysym_to_utf8` writes a
    // NUL-terminated UTF-8 sequence and returns 0 when unmapped, -1 if too small, or length + NUL.
    let len = unsafe { (lib.xkb_keysym_to_utf8)(sym.raw(), buf.as_mut_ptr().cast(), buf.len()) };
    if len <= 1 {
        return String::new();
    }
    let text_len = (len as usize - 1).min(buf.len());
    std::str::from_utf8(&buf[..text_len]).map(str::to_owned).unwrap_or_default()
}

/// Converts an XKB [`Keysym`] to its UCS-4/UTF-32 scalar value (`0` when unmapped).
pub fn keysym_to_utf32(sym: Keysym) -> u32 {
    let Some(lib) = xkb::xkbcommon_option() else {
        return 0;
    };
    // SAFETY: `xkb_keysym_to_utf32` is a pure function over a `u32` keysym.
    unsafe { (lib.xkb_keysym_to_utf32)(sym.raw()) }
}

/// Reads a NUL-terminated UTF-8 string from an `snprintf`-style libxkbcommon query (returns the
/// required byte length excluding the trailing NUL, or `<= 0` when empty / errored). Uses a
/// 64-byte stack buffer on the fast path and retries once on the heap for longer outputs.
pub(crate) fn read_utf8_snprintf(mut fill: impl FnMut(*mut c_char, usize) -> c_int) -> Option<String> {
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

/// Error returned when initializing `libxkbcommon` or `libxkbcommon-x11`.
#[derive(Debug)]
pub(crate) enum XkbError {
    /// `libxkbcommon.so.0` could not be loaded or context creation failed.
    XkbNotFound,
    /// `libxkbcommon-x11.so.0` could not be loaded (required on X11).
    #[cfg(feature = "x11")]
    XkbX11NotFound,
}

#[cfg(feature = "x11")]
impl XkbError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::XkbNotFound => "libxkbcommon.so.0 could not be loaded or initialized",
            #[cfg(feature = "x11")]
            Self::XkbX11NotFound => {
                "libxkbcommon-x11.so.0 could not be loaded; X11 needs it \
                 (Debian and Ubuntu: the libxkbcommon-x11-0 package)"
            }
        }
    }
}

/// Per-seat (Wayland) or per-connection (X11) XKB context, keymap, state, and dead-key compose.
#[derive(Debug)]
pub(crate) struct KeyboardContext {
    #[cfg(feature = "x11")]
    pub(crate) core_keyboard_id: i32,
    state: Option<XkbState>,
    keymap: Option<XkbKeymap>,
    compose_state1: Option<XkbComposeState>,
    compose_state2: Option<XkbComposeState>,
    _compose_table: Option<XkbComposeTable>,
    context: XkbContext,
    scratch_buffer: Vec<u8>,
}

impl KeyboardContext {
    pub(crate) fn new() -> Result<Self, XkbError> {
        let context = XkbContext::try_new()?;
        let mut compose_table = XkbComposeTable::new(&context);
        let mut compose_state1 = compose_table.as_ref().and_then(XkbComposeTable::new_state);
        let mut compose_state2 = compose_table.as_ref().and_then(XkbComposeTable::new_state);
        if compose_table.is_none() || compose_state1.is_none() || compose_state2.is_none() {
            compose_state2 = None;
            compose_state1 = None;
            compose_table = None;
        }
        Ok(Self {
            #[cfg(feature = "x11")]
            core_keyboard_id: 0,
            state: None,
            keymap: None,
            compose_state1,
            compose_state2,
            _compose_table: compose_table,
            context,
            scratch_buffer: Vec::with_capacity(16),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_in_memory(
        keymap_str: &str,
        compose_str: &str,
        locale: &str,
    ) -> Option<Self> {
        let context = XkbContext::new()?;
        let keymap = XkbKeymap::new_from_str(&context, keymap_str)?;
        let state = XkbState::new(&keymap)?;
        let compose_table =
            XkbComposeTable::new_from_buffer(&context, compose_str.as_bytes(), locale)?;
        let compose_state1 = compose_table.new_state()?;
        let compose_state2 = compose_table.new_state()?;
        Some(Self {
            #[cfg(feature = "x11")]
            core_keyboard_id: 0,
            state: Some(state),
            keymap: Some(keymap),
            compose_state1: Some(compose_state1),
            compose_state2: Some(compose_state2),
            _compose_table: Some(compose_table),
            context,
            scratch_buffer: Vec::with_capacity(16),
        })
    }

    #[cfg(feature = "x11")]
    pub(crate) fn from_x11_xkb(xcb: *mut std::ffi::c_void) -> Result<Self, XkbError> {
        if xkb::x11::xkbcommon_x11_option().is_none() {
            return Err(XkbError::XkbX11NotFound);
        }
        let xcb = xcb.cast();
        // SAFETY: `xcb` is a valid live `xcb_connection_t*` and `xkbcommon_x11_option()` is `Some`.
        let ok = unsafe {
            (xkbxh().xkb_x11_setup_xkb_extension)(
                xcb,
                1,
                2,
                xkb::x11::xkb_x11_setup_xkb_extension_flags::XKB_X11_SETUP_XKB_EXTENSION_NO_FLAGS,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if ok != 1 {
            return Err(XkbError::XkbNotFound);
        }
        let mut this = Self::new()?;
        // SAFETY: `xcb` is a valid live `xcb_connection_t*` with XKB extension initialized.
        this.core_keyboard_id = unsafe { (xkbxh().xkb_x11_get_core_keyboard_device_id)(xcb) };
        this.set_keymap_from_x11(xcb.cast());
        Ok(this)
    }

    pub(crate) fn state_mut(&mut self) -> Option<&mut XkbState> {
        self.state.as_mut()
    }

    #[cfg(feature = "wayland")]
    pub(crate) fn keymap_mut(&mut self) -> Option<&mut XkbKeymap> {
        self.keymap.as_mut()
    }

    #[cfg(feature = "wayland")]
    pub(crate) fn set_keymap_from_fd(&mut self, fd: OwnedFd, size: usize) {
        let keymap = XkbKeymap::from_fd(&self.context, fd, size);
        let state = keymap.as_ref().and_then(XkbState::new_wayland);
        if keymap.is_none() || state.is_none() {
            crate::diag_log!(warn, "failed to update Wayland XKB keymap");
        }
        self.state = state;
        self.keymap = keymap;
    }

    #[cfg(feature = "x11")]
    pub(crate) fn set_keymap_from_x11(&mut self, xcb: *mut std::ffi::c_void) {
        let keymap = XkbKeymap::from_x11_keymap(&self.context, xcb, self.core_keyboard_id);
        let state = keymap.as_ref().and_then(|km| XkbState::new_x11(xcb, km));
        if keymap.is_none() || state.is_none() {
            crate::diag_log!(warn, "failed to update X11 XKB keymap");
        }
        self.state = state;
        self.keymap = keymap;
    }

    pub(crate) fn key_context(&mut self) -> Option<KeyContext<'_>> {
        let state = self.state.as_mut()?;
        let keymap = self.keymap.as_mut()?;
        Some(KeyContext {
            state,
            keymap,
            compose_state1: self.compose_state1.as_mut(),
            compose_state2: self.compose_state2.as_mut(),
            scratch_buffer: &mut self.scratch_buffer,
        })
    }
}

pub(crate) struct KeyContext<'a> {
    pub(crate) state: &'a mut XkbState,
    pub(crate) keymap: &'a mut XkbKeymap,
    compose_state1: Option<&'a mut XkbComposeState>,
    compose_state2: Option<&'a mut XkbComposeState>,
    scratch_buffer: &'a mut Vec<u8>,
}

impl KeyContext<'_> {
    pub(crate) fn process_key_event(
        &mut self,
        keycode: u32,
        state: ElementState,
        repeat: bool,
    ) -> KeyEvent {
        let mut results =
            KeyEventResults::new(self, keycode, !repeat && state == ElementState::Pressed);
        let physical_key = scancode::from_xkb_keycode(keycode);
        let (logical_key, location) = results.key();
        let text = results.text();
        let (key_without_modifiers, _) = results.key_without_modifiers();
        let text_with_all_modifiers = results.text_with_all_modifiers();

        KeyEvent {
            physical_key,
            logical_key,
            text,
            location,
            state,
            repeat,
            text_with_all_modifiers,
            key_without_modifiers,
        }
    }

    fn keysym_to_utf8_raw(&mut self, keysym: u32) -> Option<SmolStr> {
        self.scratch_buffer.clear();
        self.scratch_buffer.reserve(16);
        loop {
            // SAFETY: `scratch_buffer` has `capacity()` writable bytes for `xkb_keysym_to_utf8`.
            let bytes_written = unsafe {
                (xkbh().xkb_keysym_to_utf8)(
                    keysym,
                    self.scratch_buffer.as_mut_ptr().cast(),
                    self.scratch_buffer.capacity(),
                )
            };
            if bytes_written == 0 {
                return None;
            } else if bytes_written == -1 {
                self.scratch_buffer.reserve(16);
            } else {
                let len = usize::try_from(bytes_written).ok()?;
                // SAFETY: `xkb_keysym_to_utf8` initialized `len` bytes including the trailing NUL.
                unsafe { self.scratch_buffer.set_len(len) };
                break;
            }
        }
        self.scratch_buffer.pop();
        byte_slice_to_smol_str(self.scratch_buffer)
    }
}

struct KeyEventResults<'a, 'b> {
    context: &'a mut KeyContext<'b>,
    keycode: u32,
    keysym: u32,
    compose: ComposeStatus,
}

impl<'a, 'b> KeyEventResults<'a, 'b> {
    fn new(context: &'a mut KeyContext<'b>, keycode: u32, compose: bool) -> Self {
        let keysym = context.state.get_one_sym_raw(keycode);
        let compose = if let Some(state) = context.compose_state1.as_mut().filter(|_| compose) {
            if RESET_DEAD_KEYS.swap(false, Ordering::SeqCst) {
                state.reset();
                if let Some(s2) = context.compose_state2.as_mut() {
                    s2.reset();
                }
            }
            state.feed_raw(keysym)
        } else {
            ComposeStatus::None
        };
        Self { context, keycode, keysym, compose }
    }

    fn key(&mut self) -> (Key, KeyLocation) {
        let (key, location) = match self.keysym_to_key(self.keysym) {
            Ok(known) => return known,
            Err(undefined) => undefined,
        };
        if let ComposeStatus::Accepted(xkb_compose_status::XKB_COMPOSE_COMPOSING) = self.compose {
            if let Some(compose_state) = self.context.compose_state2.as_mut() {
                compose_state.reset();
                compose_state.feed_raw(self.keysym);
                if matches!(compose_state.feed_raw(self.keysym), ComposeStatus::Accepted(_)) {
                    let text = compose_state.get_string(self.context.scratch_buffer);
                    return (Key::Dead(text.and_then(|s| s.chars().next())), location);
                }
            }
            return (Key::Dead(None), location);
        }
        let key = self
            .composed_text()
            .unwrap_or_else(|_| self.context.keysym_to_utf8_raw(self.keysym))
            .map(Key::Character)
            .unwrap_or(key);
        (key, location)
    }

    fn key_without_modifiers(&mut self) -> (Key, KeyLocation) {
        let layout = self.context.state.layout(self.keycode);
        let keysym = self.context.keymap.first_keysym_by_level(layout, self.keycode);
        match self.keysym_to_key(keysym) {
            Ok(pair) => pair,
            Err((key, location)) => {
                let key =
                    self.context.keysym_to_utf8_raw(keysym).map(Key::Character).unwrap_or(key);
                (key, location)
            }
        }
    }

    fn keysym_to_key(&self, keysym: u32) -> Result<(Key, KeyLocation), (Key, KeyLocation)> {
        let location = keymap::keysym_location(keysym);
        let key = keymap::keysym_to_key(keysym);
        if matches!(key, Key::Unidentified(_)) {
            Err((key, location))
        } else {
            Ok((key, location))
        }
    }

    fn text(&mut self) -> Option<SmolStr> {
        self.composed_text().unwrap_or_else(|_| self.context.keysym_to_utf8_raw(self.keysym))
    }

    fn text_with_all_modifiers(&mut self) -> Option<SmolStr> {
        match self.composed_text() {
            Ok(text) => text,
            Err(()) => self.context.state.get_utf8_raw(self.keycode, self.context.scratch_buffer),
        }
    }

    fn composed_text(&mut self) -> Result<Option<SmolStr>, ()> {
        match self.compose {
            ComposeStatus::Accepted(status) => match status {
                xkb_compose_status::XKB_COMPOSE_COMPOSED => {
                    let state = self.context.compose_state1.as_mut().ok_or(())?;
                    Ok(state.get_string(self.context.scratch_buffer))
                }
                xkb_compose_status::XKB_COMPOSE_COMPOSING => Ok(None),
                xkb_compose_status::XKB_COMPOSE_CANCELLED
                | xkb_compose_status::XKB_COMPOSE_NOTHING => Err(()),
            },
            _ => Err(()),
        }
    }
}

/// Owned `xkb_context` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
#[derive(Debug)]
pub struct XkbContext {
    context: NonNull<xkb_context>,
}

/// Type alias matching external XKB wrapper conventions.
pub type Context = XkbContext;

impl XkbContext {
    /// Creates a new `xkb_context`, returning `None` if `libxkbcommon.so` cannot be loaded.
    pub fn new() -> Option<Self> {
        let lib = xkb::xkbcommon_option()?;
        // SAFETY: `xkb_context_new` takes only flags and returns a new reference or null.
        let context = unsafe { (lib.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS) };
        Some(Self { context: NonNull::new(context)? })
    }

    pub(crate) fn try_new() -> Result<Self, XkbError> {
        Self::new().ok_or(XkbError::XkbNotFound)
    }
}

impl Drop for XkbContext {
    fn drop(&mut self) {
        // SAFETY: `self.context` is uniquely owned by `XkbContext` and unreffed once on drop.
        unsafe { (xkbh().xkb_context_unref)(self.context.as_ptr()) };
    }
}

impl Deref for XkbContext {
    type Target = NonNull<xkb_context>;
    fn deref(&self) -> &Self::Target {
        &self.context
    }
}

pub(crate) fn make_string_with<F>(scratch_buffer: &mut Vec<u8>, mut f: F) -> Option<SmolStr>
where
    F: FnMut(*mut c_char, usize) -> i32,
{
    let size = f(ptr::null_mut(), 0);
    if size <= 0 {
        return None;
    }
    let size = usize::try_from(size).ok()?;
    scratch_buffer.clear();
    scratch_buffer.reserve(size + 1);
    let written = f(scratch_buffer.as_mut_ptr().cast(), scratch_buffer.capacity());
    if usize::try_from(written).ok()? != size {
        return None;
    }
    // SAFETY: `f` wrote exactly `size` UTF-8 bytes into `scratch_buffer`.
    unsafe { scratch_buffer.set_len(size) };
    byte_slice_to_smol_str(scratch_buffer)
}

fn byte_slice_to_smol_str(bytes: &[u8]) -> Option<SmolStr> {
    std::str::from_utf8(bytes)
        .map(SmolStr::new)
        .map_err(|e| crate::diag_log!(warn, "UTF-8 received from libxkbcommon ({bytes:?}) was invalid: {e}"))
        .ok()
}