//! Wayland per-window system shortcut inhibition using
//! `zwp_keyboard_shortcuts_inhibit_manager_v1`, reusing `SharedGlobals` from
//! `platform::layer_shell`.
//!
//! Creates a `zwp_keyboard_shortcuts_inhibitor_v1` bound to the window's `wl_surface` and a
//! `wl_seat` on a lightweight per-guard `EventQueue` so compositor `active` and `inactive`
//! events reflect directly into [`ShortcutsInhibitStatus`]. Destroys the inhibitor immediately
//! on drop (strictly before the owning `winit::window::Window` drops).

use std::sync::Arc;

use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_wayland::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::{
    self, ZwpKeyboardShortcutsInhibitorV1,
};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};

use crate::platform::layer_shell::SharedGlobals;

use super::{AcquireError, ShortcutsInhibitStatus};

#[derive(Default)]
#[doc(hidden)] pub struct InhibitState {
    active: bool,
}


impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for InhibitState {
    fn event(
        state: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                state.active = true;
            }
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                state.active = false;
            }
            _ => {}
        }
    }
}

/// RAII wrapper around one toplevel window surface's `zwp_keyboard_shortcuts_inhibitor_v1`.
#[doc(hidden)] pub struct WaylandGuard {
    globals: Arc<SharedGlobals>,
    queue: EventQueue<InhibitState>,
    state: InhibitState,
    /// Kept alive strictly until after `inhibitor` is destroyed in `Drop`.
    _surface: WlSurface,
    seat: Option<WlSeat>,
    inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
}

impl WaylandGuard {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn acquire(
        window: &winit::window::Window,
    ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
        let display = window
            .display_handle()
            .map_err(|_| AcquireError::Unsupported)?
            .as_raw();
        let handle = window
            .window_handle()
            .map_err(|_| AcquireError::Unsupported)?
            .as_raw();
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (display, handle)
        else {
            return Err(AcquireError::Unsupported);
        };
        Self::acquire_handles(display, handle)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn acquire_raw(
        display: WaylandDisplayHandle,
        handle: WaylandWindowHandle,
    ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
        Self::acquire_handles(display, handle)
    }

    #[allow(unsafe_code)]
    fn acquire_handles(
        display: WaylandDisplayHandle,
        handle: WaylandWindowHandle,
    ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
        let globals = SharedGlobals::acquire_display(display)
            .ok_or(AcquireError::Unsupported)?;
        let manager = globals
            .shortcuts_inhibit_manager()
            .ok_or(AcquireError::Unsupported)?;
        let mut queue = globals.conn().new_event_queue::<InhibitState>();
        let qh = queue.handle();
        let seat = globals
            .primary_seat()
            .ok_or(AcquireError::Unsupported)?;
        // SAFETY: `handle.surface` is a live `wl_surface` owned by `window`, and callers
        // release/drop `WaylandGuard` strictly before that `wl_surface` drops.
        let id = unsafe {
            ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast())
        }
        .map_err(|_| AcquireError::Unsupported)?;
        let surface = WlSurface::from_id(globals.conn(), id)
            .map_err(|_| AcquireError::Unsupported)?;
        let inhibitor = manager.inhibit_shortcuts(&surface, &seat, &qh, ());
        queue.flush().ok();
        globals.conn().flush().ok();
        let mut state = InhibitState::default();
        globals.dispatch_peer_pending(&mut queue, &mut state).ok();
        let status = if state.active {
            ShortcutsInhibitStatus::Active
        } else {
            ShortcutsInhibitStatus::Inactive
        };
        Ok((
            Self {
                globals,
                queue,
                state,
                _surface: surface,
                seat: Some(seat),
                inhibitor: Some(inhibitor),
            },
            status,
        ))
    }

    /// Dispatches any pending compositor `active` / `inactive` events and returns the latest status.
    /// Returns `Err(())` if the Wayland connection died or dispatch failed so the controller drops
    /// the dead guard and clears any stale `Active` status.
    #[doc(hidden)] pub fn poll(&mut self) -> Result<ShortcutsInhibitStatus, ()> {
        if self.globals.is_dead() {
            self.state.active = false;
            return Err(());
        }
        if self.globals.dispatch_peer_pending(&mut self.queue, &mut self.state).is_err()
            || self.globals.is_dead()
        {
            self.state.active = false;
            return Err(());
        }
        Ok(if self.state.active {
            ShortcutsInhibitStatus::Active
        } else {
            ShortcutsInhibitStatus::Inactive
        })
    }
}

impl Drop for WaylandGuard {
    fn drop(&mut self) {
        let inhibitor = self.inhibitor.take();
        let seat = self.seat.take();
        if self.globals.is_dead() {
            if let Some(inhibitor) = inhibitor {
                std::mem::forget(inhibitor);
            }
            if let Some(seat) = seat {
                std::mem::forget(seat);
            }
            return;
        }
        if let Some(inhibitor) = inhibitor {
            inhibitor.destroy();
        }
        // `WlSeat` is owned and released by `SharedGlobals`; drop only our proxy clone.
        drop(seat);
        self.queue.flush().ok();
        self.globals.conn().flush().ok();
    }
}