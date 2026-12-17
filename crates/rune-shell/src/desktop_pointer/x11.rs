//! Linux X11 desktop pointer observation via a private XInput2 (`XI2`) raw pointer connection.

use crate::platform::x11::pointer::DesktopMouseWatch;

use super::{DesktopPointerError, DesktopPointerEvent, LinuxSessionEnv, SampleSink};

#[doc(hidden)] pub struct X11Handle {
    _watch: DesktopMouseWatch,
}

#[doc(hidden)] pub fn is_supported(wayland_loop: bool) -> bool {
    let session_type = crate::env::var("XDG_SESSION_TYPE");
    let wayland_display = crate::env::var("WAYLAND_DISPLAY");
    let display = crate::env::var("DISPLAY");
    LinuxSessionEnv {
        wayland_loop,
        session_type: session_type.as_deref(),
        wayland_display: wayland_display.as_deref(),
        display: display.as_deref(),
    }
    .x11_supported()
}

#[doc(hidden)] pub fn start(
    wayland_loop: bool,
    on_sample: SampleSink,
) -> Result<X11Handle, DesktopPointerError> {
    if !is_supported(wayland_loop) {
        return Err(DesktopPointerError::Unsupported);
    }
    let watch = DesktopMouseWatch::new(move |px, py, kind| {
        let metrics = crate::window::displays::primary_display_metrics();
        let (x, y) = super::physical_to_logical(px, py, metrics.origin_px, metrics.scale);
        on_sample(DesktopPointerEvent::from_parts(x, y, kind));
    })
    .map_err(DesktopPointerError::Backend)?;
    Ok(X11Handle { _watch: watch })
}

#[doc(hidden)] pub fn stop(handle: X11Handle) {
    drop(handle);
}
