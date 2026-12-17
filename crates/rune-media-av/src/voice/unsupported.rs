//! Fallback stub for platforms without a native echo-cancelled duplex voice backend yet
//! (Linux, Windows, Android, and Web). [`Voice::open`](super::Voice::open) returns
//! [`VoiceError::Unsupported`]; [`Voice::open_fake`](super::Voice::open_fake) remains available
//! everywhere for headless testing.

use super::VoiceError;
use super::worker::DeviceFactory;

pub(super) const IS_SUPPORTED: bool = false;

pub(super) fn preflight() -> Result<(), VoiceError> {
    Err(VoiceError::Unsupported)
}

pub(super) fn device_factory() -> DeviceFactory {
    unreachable!("device_factory is only called when IS_SUPPORTED is true")
}
