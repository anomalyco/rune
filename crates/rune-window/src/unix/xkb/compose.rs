//! XKB dead-key compose table and state.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::ptr::NonNull;

use xkbcommon_dl::{
    xkb_compose_compile_flags, xkb_compose_feed_result, xkb_compose_state,
    xkb_compose_state_flags, xkb_compose_status, xkb_compose_table, xkb_keysym_t,
};

use crate::keyboard::SmolStr;

use super::{XkbContext, make_string_with, xkbch};

#[derive(Debug)]
pub(crate) struct XkbComposeTable {
    table: NonNull<xkb_compose_table>,
}

impl XkbComposeTable {
    pub(crate) fn new(context: &XkbContext) -> Option<Self> {
        let locale = rune_core::env::var("LC_ALL")
            .filter(|v| !v.is_empty())
            .or_else(|| rune_core::env::var("LC_CTYPE").filter(|v| !v.is_empty()))
            .or_else(|| rune_core::env::var("LANG").filter(|v| !v.is_empty()))
            .unwrap_or_else(|| String::from("C"));
        let locale = CString::new(locale).ok()?;
        // SAFETY: `context` is valid and `locale` is a NUL-terminated C string.
        let table = unsafe {
            (xkbch().xkb_compose_table_new_from_locale)(
                context.as_ptr(),
                locale.as_ptr(),
                xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
            )
        };
        Some(Self { table: NonNull::new(table)? })
    }

    pub(crate) fn new_state(&self) -> Option<XkbComposeState> {
        // SAFETY: `self.table` is a valid live `xkb_compose_table`.
        let state = unsafe {
            (xkbch().xkb_compose_state_new)(
                self.table.as_ptr(),
                xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS,
            )
        };
        Some(XkbComposeState { state: NonNull::new(state)? })
    }
}

impl Drop for XkbComposeTable {
    fn drop(&mut self) {
        // SAFETY: `self.table` is owned by `XkbComposeTable` and unreffed once on drop.
        unsafe { (xkbch().xkb_compose_table_unref)(self.table.as_ptr()) };
    }
}

#[derive(Debug)]
pub(crate) struct XkbComposeState {
    state: NonNull<xkb_compose_state>,
}

impl XkbComposeState {
    pub(crate) fn get_string(&mut self, scratch_buffer: &mut Vec<u8>) -> Option<SmolStr> {
        make_string_with(scratch_buffer, |ptr, len| {
            // SAFETY: `self.state` is live; `make_string_with` ensures `ptr` has `len` writable bytes.
            unsafe { (xkbch().xkb_compose_state_get_utf8)(self.state.as_ptr(), ptr, len) }
        })
    }

    #[inline]
    pub(crate) fn feed(&mut self, keysym: xkb_keysym_t) -> ComposeStatus {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        let res = unsafe { (xkbch().xkb_compose_state_feed)(self.state.as_ptr(), keysym) };
        match res {
            xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED => ComposeStatus::Ignored,
            xkb_compose_feed_result::XKB_COMPOSE_FEED_ACCEPTED => {
                ComposeStatus::Accepted(self.status())
            }
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self) {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        unsafe { (xkbch().xkb_compose_state_reset)(self.state.as_ptr()) };
    }

    #[inline]
    pub(crate) fn status(&mut self) -> xkb_compose_status {
        // SAFETY: `self.state` is a valid live `xkb_compose_state`.
        unsafe { (xkbch().xkb_compose_state_get_status)(self.state.as_ptr()) }
    }
}

impl Drop for XkbComposeState {
    fn drop(&mut self) {
        // SAFETY: `self.state` is owned by `XkbComposeState` and unreffed once on drop.
        unsafe { (xkbch().xkb_compose_state_unref)(self.state.as_ptr()) };
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum ComposeStatus {
    Accepted(xkb_compose_status),
    Ignored,
    None,
}