//! Per-slot lazily backed Linux [`NativeView`](super::super::NativeView) backend supporting
//! X11 (`x11` feature) and Wayland (`wl_subsurface`).

use std::cell::RefCell;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use super::x11::X11Slot;
use super::wayland::{RetiredWaylandSurface, WaylandSlot};

#[doc(hidden)] pub enum BackendState {
    Unbacked,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    X11(X11Slot),
    Wayland(WaylandSlot),
}

/// Per-slot lazily backed Linux container handle (`!Send`, `!Sync` via `RefCell`).
///
/// Detached or replaced Wayland `wl_surface` proxies are moved into `retired_wayland` (with their
/// `wl_subsurface` destroyed immediately) instead of calling `wl_surface.destroy()` through
/// interior mutability, guaranteeing that any `WindowHandle<'_>` or `DisplayHandle<'_>` borrowed
/// from `&self` cannot dangle while `&self` is alive. All active and retired proxies are
/// destroyed in `Drop::drop(&mut self)` when no borrow of `&self` can exist.
#[doc(hidden)] pub struct Backend {
    state: RefCell<BackendState>,
    retired_wayland: RefCell<Vec<RetiredWaylandSurface>>,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    retired_displays: RefCell<Vec<OwnedDisplayHandle>>,
}

impl Backend {
    #[inline]
    #[doc(hidden)] pub fn new(_id: super::super::NativeViewId) -> Self {
        Self {
            state: RefCell::new(BackendState::Unbacked),
            retired_wayland: RefCell::new(Vec::new()),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            retired_displays: RefCell::new(Vec::new()),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_backed(&self) -> bool {
        match &*self.state.borrow() {
            BackendState::Unbacked => false,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            BackendState::X11(slot) => slot.is_alive(),
            BackendState::Wayland(slot) => slot.is_alive(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn in_window(&self) -> bool {
        self.is_backed()
    }

    #[inline]
    #[doc(hidden)] pub fn has_subviews(&self) -> bool {
        match &*self.state.borrow() {
            BackendState::Unbacked => false,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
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
    #[doc(hidden)] pub fn supports_tab_focus(&self) -> bool {
        !matches!(&*self.state.borrow(), BackendState::Wayland(slot) if slot.is_alive())
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = match &*self.state.borrow() {
            BackendState::Unbacked => return Err(HandleError::Unavailable),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            BackendState::X11(slot) => slot.raw_window_handle()?,
            BackendState::Wayland(slot) => slot.raw_window_handle()?,
        };
        // SAFETY: `NativeView` is `!Send`/`!Sync` on the UI thread, and `WindowHandle<'_>` borrows
        // `&self` (preventing `Backend::drop` for the entire borrow). On X11, the handle holds an
        // integer XID rather than a raw pointer. On Wayland, interior mutation (`replace_state` /
        // `detach_if_in_wayland_parent`) never destroys the `wl_surface` proxy while `Backend` is
        // alive — it only destroys `wl_subsurface` and moves the live `WlSurface` (and its
        // `Arc<SharedGlobals>`) into `self.retired_wayland` until `Backend::drop(&mut self)` runs.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match &*self.state.borrow() {
            BackendState::Unbacked => return Err(HandleError::Unavailable),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            BackendState::X11(slot) => slot.raw_display_handle()?,
            BackendState::Wayland(slot) => slot.raw_display_handle()?,
        };
        // SAFETY: `DisplayHandle<'_>` borrows `&self` on the UI thread (preventing `Backend::drop`
        // for the entire borrow). Both Wayland and X11 slots retain a cloned winit
        // `OwnedDisplayHandle` (which owns winit's `wayland_client::Connection` / `Arc<XConnection>`,
        // keeping `wl_display*` / `Display*` open even if the event loop exits). Interior mutation
        // (`replace_state` / detach) moves that `OwnedDisplayHandle` into `retired_wayland` or
        // `retired_displays` so it is never dropped until `Backend::drop(&mut self)` runs.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    #[doc(hidden)] pub fn with_state<R>(&self, f: impl FnOnce(&BackendState) -> R) -> R {
        f(&self.state.borrow())
    }

    #[doc(hidden)] pub fn with_state_mut<R>(&self, f: impl FnOnce(&mut BackendState) -> R) -> R {
        f(&mut self.state.borrow_mut())
    }

    fn retire_state(&self, prev: BackendState) {
        match prev {
            BackendState::Unbacked => {}
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            BackendState::X11(mut slot) => {
                let disp = slot.take_owned_display();
                slot.destroy_now();
                if let Some(disp) = disp {
                    self.retired_displays.borrow_mut().push(disp);
                }
            }
            BackendState::Wayland(slot) => {
                if let Some(retired) = slot.retire() {
                    self.retired_wayland.borrow_mut().push(retired);
                }
            }
        }
    }

    #[doc(hidden)] pub fn replace_state(&self, next: BackendState) {
        let prev = std::mem::replace(&mut *self.state.borrow_mut(), next);
        self.retire_state(prev);
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn detach_if_in_x11_parent(&self, parent_win: u32) -> bool {
        self.detach_x11_parent(parent_win, false)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn detach_destroyed_x11_parent(&self, parent_win: u32) {
        let _ = self.detach_x11_parent(parent_win, true);
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    fn detach_x11_parent(&self, parent_win: u32, host_destroyed: bool) -> bool {
        let mut state = self.state.borrow_mut();
        if let BackendState::X11(slot) = &mut *state
            && slot.is_in_parent(parent_win)
        {
            let had_focus = !host_destroyed && slot.holds_focus();
            let disp = slot.take_owned_display();
            if host_destroyed {
                slot.mark_destroyed_externally();
            } else {
                slot.destroy_now();
            }
            *state = BackendState::Unbacked;
            drop(state);
            if let Some(disp) = disp {
                self.retired_displays.borrow_mut().push(disp);
            }
            return had_focus;
        }
        false
    }

    #[doc(hidden)] pub fn detach_if_in_wayland_parent(&self, parent_ptr: usize) {
        let matches_parent = matches!(
            &*self.state.borrow(),
            BackendState::Wayland(slot) if slot.is_in_parent(parent_ptr)
        );
        if matches_parent {
            self.replace_state(BackendState::Unbacked);
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        match self.state.get_mut() {
            BackendState::Unbacked => {}
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            BackendState::X11(slot) => slot.destroy_now(),
            BackendState::Wayland(slot) => slot.destroy_now(),
        }
        for mut retired in self.retired_wayland.get_mut().drain(..) {
            retired.destroy_now();
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        self.retired_displays.get_mut().clear();
    }
}
