//! Platforms without a player yet: every clip fails with a clear message, and video leaves its
//! surface empty (transparent unless given an explicit fill).
use crate::lock::lock;
use super::*;

#[cold]
#[inline(never)]
fn unsupported(kind: Kind) -> String {
    match kind {
        Kind::Video => "video playback isn't supported on this platform yet".into(),
        Kind::Audio => "audio playback isn't supported on this platform yet".into(),
    }
}

#[derive(Default)]
pub(crate) struct Native;

pub(super) fn created(shared: &Arc<Shared>) {
    lock(&shared.ctl).fail(unsupported(shared.kind));
}

pub(super) fn enable() {}

pub(super) fn probe(_: &mut Native, _: &MediaSource, _: &[(String, String)], kind: Kind) -> Result<Meta, String> {
    Err(unsupported(kind))
}

pub(super) fn decode(_: &mut Native, _: &MediaSource, _: &[(String, String)], _: VirtualFrameRequest) -> Result<(VirtualPicture, f64), String> {
    Err(unsupported(Kind::Video))
}

pub(super) fn apply(_: &Arc<Shared>) {}

pub(super) fn drive(_: &Arc<Shared>) {}

pub(super) fn preload(_: &Arc<Shared>) {}

pub(super) fn is_seeking(_: &Shared) -> bool {
    false
}

pub(super) fn is_buffering(_: &Shared) -> bool {
    false
}

pub(super) fn presented_time(_: &Shared) -> Option<f64> {
    None
}

pub(super) fn live_time(_: &Shared, _: bool) -> Option<f64> {
    None
}

pub(super) fn pull(_: &Arc<Shared>, _: &NativeSurface, _: Instant) -> bool {
    false
}

pub(super) fn due(_: &Shared) -> Option<Instant> {
    None
}
