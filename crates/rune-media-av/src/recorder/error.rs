//! Structured error type for [`Recorder`](super::Recorder) failures and interruptions.

use crate::audio::AudioInputError;
use std::fmt;

/// Typed cause of a [`Recorder`](super::Recorder) failure or interruption.
///
/// Mirrors [`AudioInputError`] for capture failures and adds recorder-specific categories
/// (device loss, file or container I/O, unsupported formats or targets, and backend/codec
/// errors). [`RecorderState::Failed`](super::RecorderState::Failed) and
/// [`Recorder::stop`](super::Recorder::stop) keep returning `String` for compatibility; read the
/// structured cause with [`Recorder::error`](super::Recorder::error).
///
/// Formatted messages follow the same lowercase, no-trailing-period convention as
/// [`RecorderState`](super::RecorderState), so `err.to_string()` matches the state message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecorderError {
    /// Sample rate, channel count, device ID, or duration cap is invalid.
    InvalidConfig(String),
    /// Microphone access was denied or restricted, or the app bundle lacks its usage description.
    PermissionDenied(String),
    /// No input device is connected, or the requested device ID was not found.
    DeviceNotFound(String),
    /// The input device disconnected or changed while recording.
    DeviceLost(String),
    /// Reading, creating, writing, or finalizing a recording file or container failed.
    Io(String),
    /// Recording, the requested format, or the requested target (such as
    /// [`Recorder::to_memory`](super::Recorder::to_memory) with an unsupported codec) isn't
    /// supported on this platform.
    Unsupported(String),
    /// Opening, starting, encoding, or stopping the platform recorder failed.
    Backend(String),
}

impl RecorderError {
    /// Lowercase diagnostic message without a trailing period.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidConfig(msg)
            | Self::PermissionDenied(msg)
            | Self::DeviceNotFound(msg)
            | Self::DeviceLost(msg)
            | Self::Io(msg)
            | Self::Unsupported(msg)
            | Self::Backend(msg) => msg,
        }
    }

    /// Maps an [`AudioInputError`] into a typed [`RecorderError`] while preserving the lowercase
    /// message wording used by [`RecorderState`](super::RecorderState).
    pub(crate) fn from_input(err: AudioInputError, device_id: Option<&str>) -> Self {
        match err {
            AudioInputError::DeviceNotFound(msg) => Self::DeviceNotFound(match device_id {
                Some(id) => format!("input device '{id}' was not found"),
                None if msg.contains("no default") => "no microphone is connected".into(),
                None => format!("no microphone is connected: {msg}"),
            }),
            AudioInputError::PermissionDenied(msg) => {
                let detail = msg.trim();
                let text = if detail.is_empty() {
                    "microphone access is denied".into()
                } else {
                    format!("microphone access is denied: {detail}")
                };
                Self::PermissionDenied(text)
            }
            AudioInputError::InvalidConfig(msg) => {
                Self::InvalidConfig(format!("invalid recording settings: {msg}"))
            }
            AudioInputError::Unsupported => {
                Self::Unsupported("recording isn't supported on this platform".into())
            }
            AudioInputError::OpenFailed(msg) => Self::Backend(format!(
                "couldn't start recording from the microphone: {msg}"
            )),
        }
    }
}

impl From<AudioInputError> for RecorderError {
    fn from(err: AudioInputError) -> Self {
        Self::from_input(err, None)
    }
}

impl fmt::Display for RecorderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for RecorderError {}
