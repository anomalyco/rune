//! `WM_GETMINMAXINFO` carries a pointer to a `MINMAXINFO` that the next window procedure reads and
//! writes while `DefSubclassProc` forwards the message (winit sets the track sizes it computed for
//! a standard title bar there). A Rust `&mut MINMAXINFO` held across that call would claim
//! exclusive access to memory the callee mutates, which Rust's aliasing model makes undefined
//! behaviour even when no pixel shows it. `MinMaxInfo` holds only the raw pointer: the track
//! heights are copied out or in by short raw place reads and writes (`&raw const` / `&raw mut`
//! projection, never a reference), so the handler adjusts them as local values.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::UI::WindowsAndMessaging::MINMAXINFO;

/// The `MINMAXINFO` of one `WM_GETMINMAXINFO` message, held only as a raw pointer so no Rust
/// reference to the buffer exists while the message is forwarded.
pub(super) struct MinMaxInfo(*mut MINMAXINFO);

impl MinMaxInfo {
    /// # Safety
    ///
    /// `lparam` must be the `lParam` of a `WM_GETMINMAXINFO` message that this thread is
    /// dispatching, so it addresses a live, aligned, readable and writable `MINMAXINFO`; the
    /// handle must not be used after that dispatch returns.
    pub(super) unsafe fn from_lparam(lparam: LPARAM) -> Self {
        Self(std::ptr::with_exposed_provenance_mut(lparam as usize))
    }

    /// Copies of the minimum and maximum track heights (`ptMinTrackSize.y`, `ptMaxTrackSize.y`).
    /// The accesses end before this returns.
    pub(super) fn track_heights(&self) -> (i32, i32) {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for reads during this
        // message's dispatch. `&raw const` projects to each field without creating a reference,
        // and each copy ends its access, so nothing outlives this call into a later
        // `DefSubclassProc`.
        unsafe {
            (
                (&raw const (*self.0).ptMinTrackSize.y).read(),
                (&raw const (*self.0).ptMaxTrackSize.y).read(),
            )
        }
    }

    /// Stores `min` in `ptMinTrackSize.y` and `max` in `ptMaxTrackSize.y`, leaving every other
    /// field untouched.
    pub(super) fn set_track_heights(&self, min: i32, max: i32) {
        // SAFETY: `from_lparam`'s contract keeps `self.0` valid and aligned for writes during this
        // message's dispatch. `&raw mut` projects to each field without creating a reference, and
        // each write ends its access before this returns.
        unsafe {
            (&raw mut (*self.0).ptMinTrackSize.y).write(min);
            (&raw mut (*self.0).ptMaxTrackSize.y).write(max);
        }
    }
}

#[cfg(test)]
#[path = "minmaxinfo_tests.rs"]
mod tests;
