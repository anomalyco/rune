//! Web (`wasm32`) and unsupported platform fallback for live audio input.

use super::{AudioInputDevice, AudioInputError, SharedInput};
use std::sync::Arc;

pub(super) struct PlatformHandle;

impl PlatformHandle {
    pub(super) fn stop(self) {}
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    Vec::new()
}

pub(super) fn open_stream(
    _shared: &Arc<SharedInput>,
    _device_id: Option<&str>,
    _sample_rate: u32,
    _channels: u16,
    _loopback: bool,
) -> Result<PlatformHandle, AudioInputError> {
    Err(AudioInputError::Unsupported)
}
