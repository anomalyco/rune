//! Placeholder real-device backend on platforms without an OS audio output driver yet.

use super::{AudioOutputError, OpenedSink, ReopenSpec};

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = false;

pub(super) fn open(_spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    Err(AudioOutputError::Unsupported)
}