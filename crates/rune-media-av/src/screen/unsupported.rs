//! Fallback screen-capture backend for targets or feature sets without a live implementation.

#![forbid(unsafe_code)]

use super::{
    ActiveBackend, CaptureState, ListCallback, MediaPermission, PermissionCallback,
    ScreenCaptureConfig, ScreenCaptureError, ScreenListOptions, ScreenPickerKind, ScreenTarget,
    ThumbnailCallback,
};
use crate::native_surface::NativeSurface;
use std::sync::Arc;

pub(super) const IS_SUPPORTED: bool = false;
pub(super) const PICKER_KIND: ScreenPickerKind = ScreenPickerKind::InApp;

pub(super) fn permission() -> MediaPermission {
    MediaPermission::Restricted
}

pub(super) fn request_permission(callback: PermissionCallback) {
    callback(MediaPermission::Restricted);
}

pub(super) fn list(_options: ScreenListOptions, callback: ListCallback) {
    callback(Vec::new());
}

pub(super) fn thumbnail(_source_id: &str, _max_size: u32, callback: ThumbnailCallback) {
    callback(None);
}

pub(super) fn start(
    _target: &ScreenTarget,
    _config: &ScreenCaptureConfig,
    _surface: &NativeSurface,
    _state: Arc<CaptureState>,
) -> Result<ActiveBackend, ScreenCaptureError> {
    Err(ScreenCaptureError::Unsupported(
        "screen capture isn't supported on this platform yet".into(),
    ))
}
