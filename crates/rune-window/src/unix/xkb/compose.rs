//! XKB dead-key compose table and state.

#![allow(unsafe_code)]

use std::borrow::Cow;
use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::ptr::NonNull;

use xkbcommon_dl::{
    self as xkb, xkb_compose_compile_flags, xkb_compose_feed_result, xkb_compose_format,
    xkb_compose_state, xkb_compose_state_flags, xkb_compose_status, xkb_compose_table,
    xkb_keysym_t,
};

use crate::keyboard::SmolStr;

use super::{
    ComposeTableRefFn, Keysym, XkbContext, extra_symbols, make_string_with, read_utf8_snprintf,
    xkbch,
};

/// Result of feeding a keysym into a compose state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedResult {
    Ignored,
    Accepted,
}

/// Current status of an XKB compose state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Nothing,
    Composing,
    Composed,
    Cancelled,
}

/// Owned `xkb_compose_table` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
#[derive(Debug)]
pub struct Table {
    table: NonNull<xkb_compose_table>,
    ref_fn: ComposeTableRefFn,
}

/// Alias kept for internal `KeyboardContext`.
pub(crate) type XkbComposeTable = Table;

impl Table {
    pub(crate) fn new(context: &XkbContext) -> Option<Self> {
        let locale = rune_core::env::var("LC_ALL")
            .filter(|v| !v.is_empty())
            .or_else(|| rune_core::env::var("LC_CTYPE").filter(|v| !v.is_empty()))
            .or_else(|| rune_core::env::var("LANG").filter(|v| !v.is_empty()))
            .unwrap_or_else(|| String::from("C"));
        Self::new_from_locale(context, OsStr::new(&locale))
    }

    pub fn new_from_locale(context: &XkbContext, locale: &OsStr) -> Option<Self> {
        let lib = xkb::xkbcommon_compose_option()?;
        let ref_fn = extra_symbols()?.compose_table_ref?;
        let bytes = locale.as_bytes();
        let c_locale = match CStr::from_bytes_with_nul(bytes) {
            Ok(cstr) => Cow::Borrowed(cstr),
            Err(_) => Cow::Owned(CString::new(bytes).ok()?),
        };
        // SAFETY: `context` is valid and `c_locale` is NUL-terminated.
        let table = unsafe {
            (lib.xkb_compose_table_new_from_locale)(
                context.as_ptr(),
                c_locale.as_ptr(),
                xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
            )
        };
        Some(Self { table: NonNull::new(table)?, ref_fn })
    }

    pub fn new_from_buffer(context: &XkbContext, buffer: &[u8], locale: &str) -> Option<Self> {
        let _lib = xkb::xkbcommon_compose_option()?;
        let ext = extra_symbols()?;
        let ref_fn = ext.compose_table_ref?;
        let from_buf = ext.compose_table_new_from_buffer?;
        let c_locale = CString::new(locale).ok()?;
        // SAFETY: `context` is valid, `buffer` provides `buffer.len()` bytes, `c_locale` is NUL-terminated.
        let ptr = unsafe {
            from_buf(
                context.as_ptr(),
                buffer.as_ptr().cast(),
                buffer.len(),
                c_locale.as_ptr(),
                xkb_compose_format::XKB_COMPOSE_FORMAT_TEXT_V1,
                xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
            )
        };
        Some(Self { table: NonNull::new(ptr)?, ref_fn })
    }

    pub(crate) fn new_state(&self) -> Option<XkbComposeState> {
        State::new(self)
    }
}

impl Clone for Table {
    fn clone(&self) -> Self {
        // SAFETY: `self.table` is a live `xkb_compose_table`; `self.ref_fn` was resolved at
        // construction and increments its reference count, returning the same non-null pointer.
        let table = unsafe { NonNull::new_unchecked((self.ref_fn)(self.table.as_ptr())) };
        Self { table, ref_fn: self.ref_fn }
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // SAFETY: `self.table` is owned by `Table` and unreffed once on drop.
        unsafe { (xkbch().xkb_compose_table_unref)(self.table.as_ptr()) };
    }
}

/// Uniquely owned compiled XKB compose table that can be sent once from a worker thread to the UI
/// thread before any clones or [`State`] handles are created.
pub struct OwnedSendTable(Table);

// SAFETY: `OwnedSendTable::new_from_locale` creates a private `XkbContext`, compiles the table,
// and drops the context before returning; no clone or `State` can exist while wrapped in
// `OwnedSendTable`, so moving it across threads once is data-race-free even though libxkbcommon's
// refcounts are non-atomic.
unsafe impl Send for OwnedSendTable {}

impl OwnedSendTable {
    /// Compiles a compose table for `locale` using a private temporary [`XkbContext`].
    pub fn new_from_locale(locale: &OsStr) -> Option<Self> {
        let ctx = XkbContext::new()?;
        let table = Table::new_from_locale(&ctx, locale)?;
        drop(ctx);
        Some(Self(table))
    }

    /// Unwraps the uniquely owned [`Table`] on the destination thread.
    #[inline]
    pub fn into_table(self) -> Table {
        self.0
    }
}

/// Owned `xkb_compose_state` handle (`!Send + !Sync`).
#[derive(Debug)]
pub struct State {
    state: NonNull<xkb_compose_state>,
}

/// Alias kept for internal `KeyboardContext`.
pub(crate) type XkbComposeState = State;

impl State {
    pub fn new(table: &Table) -> Option<Self> {
        let lib = xkb::xkbcommon_compose_option()?;
        // SAFETY: `table.table` is a valid live `xkb_compose_table`.
        let state = unsafe {
            (lib.xkb_compose_state_new)(
                table.table.as_ptr(),
                xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS,
            )
        };
        Some(Self { state: NonNull::new(state)? })
    }

    pub fn feed(&mut self, sym: Keysym) -> FeedResult {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        match unsafe { (xkbch().xkb_compose_state_feed)(self.state.as_ptr(), sym.raw()) } {
            xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED => FeedResult::Ignored,
            xkb_compose_feed_result::XKB_COMPOSE_FEED_ACCEPTED => FeedResult::Accepted,
        }
    }

    pub fn reset(&mut self) {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        unsafe { (xkbch().xkb_compose_state_reset)(self.state.as_ptr()) };
    }

    pub fn status(&self) -> Status {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        match unsafe { (xkbch().xkb_compose_state_get_status)(self.state.as_ptr()) } {
            xkb_compose_status::XKB_COMPOSE_NOTHING => Status::Nothing,
            xkb_compose_status::XKB_COMPOSE_COMPOSING => Status::Composing,
            xkb_compose_status::XKB_COMPOSE_COMPOSED => Status::Composed,
            xkb_compose_status::XKB_COMPOSE_CANCELLED => Status::Cancelled,
        }
    }

    pub fn utf8(&self) -> Option<String> {
        read_utf8_snprintf(|ptr, len| {
            // SAFETY: `self.state` is live; `read_utf8_snprintf` passes a writable buffer.
            unsafe { (xkbch().xkb_compose_state_get_utf8)(self.state.as_ptr(), ptr, len) }
        })
    }

    pub(crate) fn get_string(&mut self, scratch_buffer: &mut Vec<u8>) -> Option<SmolStr> {
        make_string_with(scratch_buffer, |ptr, len| {
            // SAFETY: `self.state` is live; `make_string_with` ensures `ptr` has `len` writable bytes.
            unsafe { (xkbch().xkb_compose_state_get_utf8)(self.state.as_ptr(), ptr, len) }
        })
    }

    #[inline]
    pub(crate) fn feed_raw(&mut self, keysym: xkb_keysym_t) -> ComposeStatus {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        let res = unsafe { (xkbch().xkb_compose_state_feed)(self.state.as_ptr(), keysym) };
        match res {
            xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED => ComposeStatus::Ignored,
            xkb_compose_feed_result::XKB_COMPOSE_FEED_ACCEPTED => {
                ComposeStatus::Accepted(self.status_raw())
            }
        }
    }

    #[inline]
    pub(crate) fn status_raw(&self) -> xkb_compose_status {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        unsafe { (xkbch().xkb_compose_state_get_status)(self.state.as_ptr()) }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: `self.state` is owned by `State` and unreffed once on drop.
        unsafe { (xkbch().xkb_compose_state_unref)(self.state.as_ptr()) };
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum ComposeStatus {
    Accepted(xkb_compose_status),
    Ignored,
    None,
}