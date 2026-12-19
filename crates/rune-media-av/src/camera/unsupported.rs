//! Fallback camera backend for targets or feature sets without native camera discovery.

#![forbid(unsafe_code)]

use super::{CameraDevice, MediaPermission};

pub(super) const IS_SUPPORTED: bool = false;

pub(super) fn permission() -> MediaPermission {
    MediaPermission::Restricted
}

pub(super) fn request_permission(callback: Box<dyn FnOnce(MediaPermission) + Send>) {
    callback(MediaPermission::Restricted);
}

pub(super) fn list_devices() -> Vec<CameraDevice> {
    Vec::new()
}
