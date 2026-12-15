//! Shared `libxkbcommon` keyboard translation, modifier resolution, and dead-key compose.

#![allow(unsafe_code)]

pub(crate) mod compose;
pub(crate) mod keymap;
pub(crate) mod state;

use std::ffi::c_char;
use std::ops::Deref;
#[cfg(feature = "wayland")]
use std::os::fd::OwnedFd;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use xkbcommon_dl::{
    self as xkb, XkbCommon, XkbCommonCompose, xkb_compose_status, xkb_context, xkb_context_flags,
    xkbcommon_compose_handle, xkbcommon_handle,
};

use crate::event::ElementState;
use crate::keyboard::{Key, KeyEvent, KeyLocation, SmolStr, scancode};

use self::compose::{ComposeStatus, XkbComposeState, XkbComposeTable};
pub(crate) use self::keymap::XkbKeymap;
pub(crate) use self::state::XkbState;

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
pub(crate) struct Context {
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

impl Context {
    pub(crate) fn new() -> Result<Self, XkbError> {
        if xkb::xkbcommon_option().is_none() {
            return Err(XkbError::XkbNotFound);
        }
        let context = XkbContext::new()?;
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
            log::warn!("failed to update Wayland XKB keymap");
        }
        self.state = state;
        self.keymap = keymap;
    }

    #[cfg(feature = "x11")]
    pub(crate) fn set_keymap_from_x11(&mut self, xcb: *mut std::ffi::c_void) {
        let keymap = XkbKeymap::from_x11_keymap(&self.context, xcb, self.core_keyboard_id);
        let state = keymap.as_ref().and_then(|km| XkbState::new_x11(xcb, km));
        if keymap.is_none() || state.is_none() {
            log::warn!("failed to update X11 XKB keymap");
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
            state.feed(keysym)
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
                compose_state.feed(self.keysym);
                if matches!(compose_state.feed(self.keysym), ComposeStatus::Accepted(_)) {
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
                xkb_compose_status::XKB_COMPOSE_COMPOSING
                | xkb_compose_status::XKB_COMPOSE_CANCELLED => Ok(None),
                xkb_compose_status::XKB_COMPOSE_NOTHING => Err(()),
            },
            _ => Err(()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct XkbContext {
    context: NonNull<xkb_context>,
}

impl XkbContext {
    pub(crate) fn new() -> Result<Self, XkbError> {
        // SAFETY: `xkb_context_new` is called with valid flags after checking `xkbcommon_option`.
        let context = unsafe { (xkbh().xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS) };
        let context = NonNull::new(context).ok_or(XkbError::XkbNotFound)?;
        Ok(Self { context })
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
        .map_err(|e| log::warn!("UTF-8 received from libxkbcommon ({bytes:?}) was invalid: {e}"))
        .ok()
}