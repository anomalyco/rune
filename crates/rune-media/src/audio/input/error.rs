use std::fmt;

/// Error returned when opening an [`AudioInputStream`](super::AudioInputStream) fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioInputError {
    /// Sample rate, channel count, or buffer capacity is outside the supported range.
    InvalidConfig(String),
    /// The requested input device ID was not found or is not an active capture device.
    DeviceNotFound(String),
    /// Microphone access was denied or restricted by the operating system.
    PermissionDenied(String),
    /// No native live audio capture backend is available on this platform yet.
    Unsupported,
    /// Opening or starting the platform audio input device failed.
    OpenFailed(String),
}

impl fmt::Display for AudioInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid audio input config: {msg}"),
            Self::DeviceNotFound(msg) => write!(f, "audio input device not found: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "microphone permission denied: {msg}"),
            Self::Unsupported => write!(f, "live audio input isn't supported on this platform yet"),
            Self::OpenFailed(msg) => write!(f, "couldn't open audio input: {msg}"),
        }
    }
}

impl std::error::Error for AudioInputError {}

/// Lifecycle state of an [`AudioInputStream`](super::AudioInputStream).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioInputState {
    /// Actively capturing live PCM samples.
    Running,
    /// Cleanly stopped via [`AudioInputStream::stop`](super::AudioInputStream::stop).
    Stopped,
    /// The input device disconnected or failed unrecoverably.
    DeviceLost(String),
}
