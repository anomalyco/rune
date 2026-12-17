//! Windows desktop pointer observation backed by Rune's shared `WH_MOUSE_LL` hook thread.

use crate::platform::win32::pointer::{DesktopMouseWatch, HookStartError, RawPointerSample};

use super::{DesktopPointerError, DesktopPointerEvent, SampleSink};

#[doc(hidden)] pub struct Win32Handle {
    _watch: DesktopMouseWatch,
}

#[doc(hidden)] pub fn start(on_sample: SampleSink) -> Result<Win32Handle, DesktopPointerError> {
    let watch = DesktopMouseWatch::new(move |sample: RawPointerSample| {
        let metrics = crate::window::displays::primary_display_metrics();
        let (x, y) = super::physical_to_logical(sample.x, sample.y, metrics.origin_px, metrics.scale);
        on_sample(DesktopPointerEvent::from_parts(x, y, sample.kind));
    })
    .map_err(|err| match err {
        HookStartError::PermissionDenied => DesktopPointerError::PermissionDenied,
        HookStartError::Backend(msg) => DesktopPointerError::Backend(msg),
    })?;
    Ok(Win32Handle { _watch: watch })
}

#[doc(hidden)] pub fn stop(handle: Win32Handle) {
    drop(handle);
}
