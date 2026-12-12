//! Linux X11 desktop pointer observation via a private XInput2 (`XI2`) raw pointer connection.

use crate::platform::x11::pointer::DesktopMouseWatch;

use super::{DesktopPointerError, DesktopPointerEvent, LinuxSessionEnv, SampleSink};

pub(crate) struct X11Handle {
    _watch: DesktopMouseWatch,
}

pub(crate) fn is_supported(wayland_loop: bool) -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let display = std::env::var("DISPLAY").ok();
    LinuxSessionEnv {
        wayland_loop,
        session_type: session_type.as_deref(),
        wayland_display: wayland_display.as_deref(),
        display: display.as_deref(),
    }
    .x11_supported()
}

pub(crate) fn start(
    wayland_loop: bool,
    on_sample: SampleSink,
) -> Result<X11Handle, DesktopPointerError> {
    if !is_supported(wayland_loop) {
        return Err(DesktopPointerError::Unsupported);
    }
    let watch = DesktopMouseWatch::new(move |px, py, kind| {
        let metrics = crate::window::displays::primary_display_metrics();
        let (x, y) = super::physical_to_logical(px, py, metrics.origin_px, metrics.scale);
        on_sample(DesktopPointerEvent { x, y, kind });
    })
    .map_err(DesktopPointerError::Backend)?;
    Ok(X11Handle { _watch: watch })
}

pub(crate) fn stop(handle: X11Handle) {
    drop(handle);
}