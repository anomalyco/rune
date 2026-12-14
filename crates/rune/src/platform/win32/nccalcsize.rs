//! `WM_NCCALCSIZE` carries a pointer to an OS-owned buffer (`NCCALCSIZE_PARAMS` when `wParam != 0`,
//! or `RECT` when `wParam == 0`) that the next window procedure reads and writes while
//! `DefSubclassProc` forwards the message (and that a procedure it re-enters may touch again). A
//! Rust `&mut NCCALCSIZE_PARAMS` or `&mut RECT` held across that call would claim exclusive access
//! to memory the callee mutates, which Rust's aliasing model makes undefined behaviour even when
//! no pixel shows it. `NcCalcSize` and `NcCalcRect` hold only the raw pointer: each rect is copied
//! out or in by one short raw place read or write (never a reference), and every handler fits
//! rects as local values.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::NCCALCSIZE_PARAMS;

/// The `NCCALCSIZE_PARAMS` of one `WM_NCCALCSIZE` message, held only as a raw pointer so no Rust
/// reference to the OS buffer exists while the message is forwarded. `rgrc[0]` is the proposed
/// window rect before forwarding and the new client rect after; `rgrc[1]` and `rgrc[2]` are the
/// previous window and client rects before, and the `WVR_VALIDRECTS` destination and source after.
pub(super) struct NcCalcSize(*mut NCCALCSIZE_PARAMS);

impl NcCalcSize {
    /// # Safety
    ///
    /// `lparam` must be the `lParam` of a `WM_NCCALCSIZE` message with `wParam != 0` that this
    /// thread is dispatching, so it addresses a live, aligned, readable and writable
    /// `NCCALCSIZE_PARAMS`; the handle must not be used after that dispatch returns.
    pub(super) unsafe fn from_lparam(lparam: LPARAM) -> Self {
        Self(std::ptr::with_exposed_provenance_mut(lparam as usize))
    }

    /// A copy of `rgrc[index]`. The access ends before this returns.
    pub(super) fn rect(&self, index: usize) -> RECT {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for reads during this
        // message's dispatch. `&raw const` projects to the bounds-checked array element without
        // creating a reference, and the copy ends the access, so nothing outlives this call into
        // a later `DefSubclassProc`.
        unsafe { (&raw const (*self.0).rgrc[index]).read() }
    }

    /// Stores `rect` in `rgrc[index]`, leaving the other entries untouched.
    pub(super) fn set_rect(&self, index: usize, rect: RECT) {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for writes during this
        // message's dispatch. `&raw mut` projects to the bounds-checked array element without
        // creating a reference, and the write ends the access before this returns.
        unsafe { (&raw mut (*self.0).rgrc[index]).write(rect) }
    }

    /// Stores the `WVR_VALIDRECTS` destination (`rgrc[1]`) and source (`rgrc[2]`) for the final
    /// client rect `client` and the previous client rect `old_client`; `rgrc[0]` stays as is.
    pub(super) fn set_valid_rects(&self, client: RECT, old_client: RECT) {
        let (dest, src) = valid_rects(client, old_client);
        self.set_rect(1, dest);
        self.set_rect(2, src);
    }
}

/// The `RECT` of one `WM_NCCALCSIZE` message with `wParam == 0`, held only as a raw pointer so no
/// Rust reference to the OS buffer exists while the message is forwarded. On entry it holds the
/// proposed outer window rect; after forwarding and adjustment it holds the new client rect.
pub(super) struct NcCalcRect(*mut RECT);

impl NcCalcRect {
    /// # Safety
    ///
    /// `lparam` must be the `lParam` of a `WM_NCCALCSIZE` message with `wParam == 0` that this
    /// thread is dispatching, so it addresses a live, aligned, readable and writable `RECT`; the
    /// handle must not be used after that dispatch returns.
    pub(super) unsafe fn from_lparam(lparam: LPARAM) -> Self {
        Self(std::ptr::with_exposed_provenance_mut(lparam as usize))
    }

    /// A copy of the current `RECT`. The access ends before this returns.
    pub(super) fn get(&self) -> RECT {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for reads during this
        // message's dispatch; the copy ends the access before returning.
        unsafe { self.0.read() }
    }

    /// Stores `rect`, overwriting the buffer.
    pub(super) fn set(&self, rect: RECT) {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for writes during this
        // message's dispatch; the write ends the access before returning.
        unsafe { self.0.write(rect) }
    }
}

/// `WVR_VALIDRECTS` destination and source rects for the new client rect `client` and the previous
/// client rect `old_client` (`crate::window::win32_valid_rects` on local values).
pub(super) fn valid_rects(client: RECT, old_client: RECT) -> (RECT, RECT) {
    let (dest, src) = crate::window::win32_valid_rects(
        [client.left, client.top, client.right, client.bottom],
        [
            old_client.left,
            old_client.top,
            old_client.right,
            old_client.bottom,
        ],
    );
    let rect = |[left, top, right, bottom]: [i32; 4]| RECT {
        left,
        top,
        right,
        bottom,
    };
    (rect(dest), rect(src))
}

#[cfg(test)]
#[path = "nccalcsize_tests.rs"]
mod tests;
