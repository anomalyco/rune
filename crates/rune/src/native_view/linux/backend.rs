//! Per-slot lazily backed Linux [`NativeView`](super::super::NativeView) backend supporting
//! X11 (`x11` feature) and Wayland (`wl_subsurface`).

use std::cell::RefCell;

use winit::raw_window_handle::{
    DisplayHandle, HandleError, WindowHandle,
};

#[cfg(x11)]
use super::x11::X11Slot;
use super::wayland::WaylandSlot;

pub(super) enum BackendState {
    Unbacked,
    #[cfg(x11)]
    X11(X11Slot),
    Wayland(WaylandSlot),
}

/// Per-slot lazily backed Linux container handle (`!Send`, `!Sync` via `RefCell`).
pub(crate) struct Backend {
    state: RefCell<BackendState>,
}

impl Backend {
    #[inline]
    pub(crate) fn new(_id: super::super::NativeViewId) -> Self {
        Self { state: RefCell::new(BackendState::Unbacked) }
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        match &*self.state.borrow() {
            BackendState::Unbacked => false,
            #[cfg(x11)]
            BackendState::X11(slot) => slot.is_alive(),
            BackendState::Wayland(slot) => slot.is_alive(),
        }
    }

    #[inline]
    pub(crate) fn in_window(&self) -> bool {
        self.is_backed()
    }

    #[inline]
    pub(crate) fn has_subviews(&self) -> bool {
        match &*self.state.borrow() {
            BackendState::Unbacked => false,
            #[cfg(x11)]
            BackendState::X11(slot) => slot.has_subviews(),
            // Core Wayland `wl_subsurface` does not report child subsurfaces or attached buffers;
            // apps declare occupancy via `NativeView::set_occupied`.
            BackendState::Wayland(_) => false,
        }
    }

    /// Wayland hosts opt out of programmatic Tab-entry order in v1 because core `wl_subsurface`
    /// cannot transfer `wl_keyboard` focus into a subsurface. Unbacked slots (including headless
    /// tests) and X11-backed slots remain eligible.
    #[inline]
    pub(crate) fn supports_tab_focus(&self) -> bool {
        !matches!(&*self.state.borrow(), BackendState::Wayland(slot) if slot.is_alive())
    }

    #[allow(unsafe_code)]
    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = match &*self.state.borrow() {
            BackendState::Unbacked => return Err(HandleError::Unavailable),
            #[cfg(x11)]
            BackendState::X11(slot) => slot.raw_window_handle()?,
            BackendState::Wayland(slot) => slot.raw_window_handle()?,
        };
        // SAFETY: `self` owns the live X11 container window or Wayland `wl_surface` on the UI
        // thread for at least the lifetime of `&self` (`NativeView` is `!Send`/`!Sync`).
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[allow(unsafe_code)]
    pub(crate) fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match &*self.state.borrow() {
            BackendState::Unbacked => return Err(HandleError::Unavailable),
            #[cfg(x11)]
            BackendState::X11(slot) => slot.raw_display_handle()?,
            BackendState::Wayland(slot) => slot.raw_display_handle()?,
        };
        // SAFETY: `self` is attached to a live host window whose display connection outlives
        // attachment (`NativeViews::detach_all` clears the slot strictly before the host window
        // drops), and `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    pub(super) fn with_state<R>(&self, f: impl FnOnce(&BackendState) -> R) -> R {
        f(&self.state.borrow())
    }

    pub(super) fn with_state_mut<R>(&self, f: impl FnOnce(&mut BackendState) -> R) -> R {
        f(&mut self.state.borrow_mut())
    }

    pub(super) fn replace_state(&self, next: BackendState) {
        let prev = std::mem::replace(&mut *self.state.borrow_mut(), next);
        drop(prev);
    }

    #[cfg(x11)]
    pub(super) fn detach_if_in_x11_parent(&self, parent_win: u32) -> bool {
        let mut state = self.state.borrow_mut();
        if let BackendState::X11(slot) = &mut *state
            && slot.is_in_parent(parent_win)
        {
            let had_focus = slot.holds_focus();
            slot.destroy_now();
            *state = BackendState::Unbacked;
            return had_focus;
        }
        false
    }

    pub(super) fn detach_if_in_wayland_parent(&self, parent_ptr: usize) {
        let mut state = self.state.borrow_mut();
        if let BackendState::Wayland(slot) = &mut *state
            && slot.is_in_parent(parent_ptr)
        {
            slot.destroy_now();
            *state = BackendState::Unbacked;
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        match self.state.get_mut() {
            BackendState::Unbacked => {}
            #[cfg(x11)]
            BackendState::X11(slot) => slot.destroy_now(),
            BackendState::Wayland(slot) => slot.destroy_now(),
        }
    }
}