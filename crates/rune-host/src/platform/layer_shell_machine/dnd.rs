//! Pure cross-platform drag-and-drop policy and serial tracking for Wayland layer-shell overlays.
//!
//! Keeps implicit-grab serial filtering (`wl_pointer.button` press / `wl_touch.down` on the
//! overlay surface only), `wl_data_device` v1 vs v2+ teardown selection, `wl_data_device`
//! creation/teardown policy, and `wl_data_device.enter` surface routing pure so they run unit
//! tests headless on every host without a Wayland compositor.

/// An input event on a layer-shell seat that may supply the implicit-grab serial required by
/// `wl_data_device.start_drag`.
///
/// Per the Wayland core protocol, `start_drag` requires the serial of an implicit pointer button
/// press or touch down on the origin surface — never a button release, keyboard key, or keyboard
/// focus serial.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DragSerialEvent {
    /// `wl_pointer.button` (`inside_overlay`: pointer is over the overlay's own surface, not the
    /// outside-press catcher; `pressed`: press rather than release).
    PointerButton { serial: u32, inside_overlay: bool, pressed: bool },
    /// `wl_touch.down` (`inside_overlay`: touch landed on the overlay's own surface).
    TouchDown { serial: u32, inside_overlay: bool },
    /// The surface closed, lost pointer/touch capabilities, or tore down.
    Reset,
}

/// Latest implicit-grab serial valid for `wl_data_device.start_drag` on a layer-shell surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DragSerial {
    #[default]
    None,
    Recorded(u32),
}

impl DragSerial {
    #[doc(hidden)] pub fn step(&mut self, event: DragSerialEvent) {
        match event {
            DragSerialEvent::PointerButton { serial, inside_overlay: true, pressed: true }
            | DragSerialEvent::TouchDown { serial, inside_overlay: true } => {
                *self = Self::Recorded(serial);
            }
            DragSerialEvent::Reset => *self = Self::None,
            DragSerialEvent::PointerButton { .. } | DragSerialEvent::TouchDown { .. } => {}
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn get(self) -> Option<u32> {
        match self {
            Self::None => None,
            Self::Recorded(serial) => Some(serial),
        }
    }
}

/// Whether `wl_data_device` supports the `release` request (`version >= 2`). Version 1 has no
/// `release` request and must be destroyed client-side instead.
#[inline]
#[doc(hidden)] pub const fn uses_data_device_release(version: u32) -> bool {
    version >= 2
}

/// How a layer-shell `wl_data_device` routes an incoming `wl_data_device.enter` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EnterRouting {
    /// Drag entered a different surface (another window, another overlay, or the outside catcher).
    /// Tear down any active hover on our surface and track the offer solely to destroy it on
    /// pre-drop `leave` or replacement (keeping it past `drop` and its post-drop `leave` until
    /// the next `enter` or teardown so wlroots does not cancel the sibling's transfer) — do NOT
    /// send `accept(None)` / `set_actions(None)`, which overwrites the sibling's acceptance.
    ForeignSurface,
    /// Drag entered our overlay surface while overlay input is disabled or while our own outgoing
    /// `!within_app` drag is active: reject the offer explicitly on our surface.
    RejectOwnSurface,
    /// Drag entered our overlay surface and may be accepted if it offers `text/uri-list`.
    AcceptOwnSurface,
}

/// Classifies how a layer-shell surface should handle `wl_data_device.enter`.
#[inline]
#[doc(hidden)] pub const fn classify_enter(
    is_own_surface: bool,
    want_overlay_pointer: bool,
    muted_self_drag: bool,
) -> EnterRouting {
    if !is_own_surface {
        EnterRouting::ForeignSurface
    } else if !want_overlay_pointer || muted_self_drag {
        EnterRouting::RejectOwnSurface
    } else {
        EnterRouting::AcceptOwnSurface
    }
}

/// Transition to apply to a layer surface's `wl_data_device` when input policy or seat
/// availability changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DataDeviceSync {
    /// Keep current state unchanged.
    Keep,
    /// Bind a new `wl_data_device` for the seat via `wl_data_device_manager.get_data_device`.
    Create,
    /// Tear down the existing `wl_data_device` (and any active drop hover / outgoing drag).
    Destroy,
}

/// Decides whether to create, keep, or destroy a layer surface's `wl_data_device`.
#[inline]
#[doc(hidden)] pub const fn sync_data_device(
    has_device: bool,
    want_overlay_pointer: bool,
    has_seat: bool,
    has_manager: bool,
    surface_live: bool,
) -> DataDeviceSync {
    let want = surface_live && want_overlay_pointer && has_seat && has_manager;
    match (has_device, want) {
        (false, true) => DataDeviceSync::Create,
        (true, false) => DataDeviceSync::Destroy,
        _ => DataDeviceSync::Keep,
    }
}
