//! Shared per-display Wayland wake pool and display/surface handle helpers
//! shared by `platform::wayland::drop` and `platform::wayland::drag_source`.

use std::sync::{Arc, Mutex};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::ObjectId;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy};

use super::machine::{SurfaceId, WindowToken};
use crate::runtime::Waker;

/// Extracts `(wl_display_ptr, surface_protocol_id, surface_object_id)` for a Wayland window.
#[allow(unsafe_code)]
pub(in crate::platform::wayland) fn wayland_surface_id(
    window: &winit::window::Window,
) -> Option<(usize, SurfaceId, ObjectId)> {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (
        window.display_handle().ok()?.as_raw(),
        window.window_handle().ok()?.as_raw(),
    ) else {
        return None;
    };
    // SAFETY: `handle.surface` is the live `wl_surface` proxy winit owns for `window`.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
    Some((display.display.as_ptr() as usize, id.protocol_id(), id))
}

/// Extracts `(wl_display_ptr, surface_protocol_id)` for a Wayland window.
pub(in crate::platform::wayland) fn wayland_ids(
    window: &winit::window::Window,
) -> Option<(usize, SurfaceId)> {
    let (display, surface, _) = wayland_surface_id(window)?;
    Some((display, surface))
}

/// Destroys a `GlobalList`'s `wl_registry` proxy on `conn` cleanly.
pub(crate) fn destroy_globals(conn: &Connection, globals: GlobalList) {
    let registry_id = globals.registry().id();
    globals.destroy();
    conn.backend().destroy_object(&registry_id).ok();
}

/// Returns `(global_name, version)` for every `wl_seat` global currently advertised in `globals`.
pub(in crate::platform::wayland) fn seat_globals(globals: &GlobalList) -> Vec<(u32, u32)> {
    globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| g.interface == WlSeat::interface().name)
            .map(|g| (g.name, g.version))
            .collect()
    })
}

/// Shared wake handle pointing to all currently registered windows on one display; calling `wake`
/// wakes the shared winit event loop once.
#[derive(Clone, Default)]
pub(in crate::platform::wayland) struct WakePool {
    wakers: Arc<Mutex<Vec<(WindowToken, Waker)>>>,
}

impl WakePool {
    pub(in crate::platform::wayland) fn add(&self, token: WindowToken, wake: Waker) {
        self.wakers.lock().unwrap_or_else(|e| e.into_inner()).push((token, wake));
    }

    pub(in crate::platform::wayland) fn remove(&self, token: WindowToken) {
        // Pull matches out in one compacting pass, and drop the wakers after the lock is released.
        let removed: Vec<_> = {
            let mut wakers = self.wakers.lock().unwrap_or_else(|e| e.into_inner());
            wakers.extract_if(.., |(t, _)| *t == token).collect()
        };
        drop(removed);
    }

    pub(in crate::platform::wayland) fn wake(&self) {
        let waker = self.wakers.lock().unwrap_or_else(|e| e.into_inner()).first().map(|(_, w)| w.clone());
        if let Some(waker) = waker {
            waker();
        }
    }
}
