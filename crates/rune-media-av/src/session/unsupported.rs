//! Fallback backend for targets or feature configurations without a native media session.

use super::{CommandSink, MediaSessionConfig, MediaSessionError, SessionBackend};

pub(super) fn is_supported() -> bool {
    false
}

pub(super) fn open(
    _config: &MediaSessionConfig,
    _sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    Err(MediaSessionError::Unsupported)
}
