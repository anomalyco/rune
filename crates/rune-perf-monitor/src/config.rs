//! Validated configuration for [`crate::WindowMonitor`].

use std::fmt;
use std::time::Duration;

/// Maximum allowed [`MonitorConfig::minimum_samples`], matching [`rune_perf::live::LATENCY_WINDOW`].
pub const MAX_MINIMUM_SAMPLES: u16 = 1_000;

/// Default rolling export ring capacity (~16.7 s at 120 Hz / ~33.3 s at 60 Hz).
pub const DEFAULT_EXPORT_CAPACITY: usize = 2_000;

/// Default exclusive stage-time threshold (µs) below which non-drawn attempts are omitted from the
/// rolling export ring and counted in `omittedQuietAttempts`.
pub const DEFAULT_QUIET_ATTEMPT_THRESHOLD_US: u32 = 500;

/// Configuration for one [`crate::WindowMonitor`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorConfig {
    /// Target frame work budget (`work >= work_budget` counts as a breach).
    pub work_budget: Duration,
    /// Number of measured `Drawn` frames before readiness switches from `Warming` to `Ready`.
    /// Must be in `1..=1_000`.
    pub minimum_samples: u16,
    /// Unchanged-frame rate (Hz) at or above which low-draw activity reports `PhantomWake`.
    pub unchanged_hz_threshold: f64,
    /// Maximum drawn-frame rate (Hz) considered quiet when detecting `PhantomWake`.
    pub quiet_drawn_hz: f64,
    /// How long a held peak frame remains visible before expiring on read.
    pub peak_hold: Duration,
    /// Maximum frames retained in the lazily allocated rolling export ring (`0` disables export
    /// ring allocation).
    pub export_capacity: usize,
    /// Exclusive measured duration threshold (µs) below which `Unchanged`/`Skipped` attempts are
    /// omitted from the export ring and counted in `omittedQuietAttempts`.
    pub quiet_attempt_threshold_us: u32,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            work_budget: Duration::from_millis(5),
            minimum_samples: 200,
            unchanged_hz_threshold: 10.0,
            quiet_drawn_hz: 1.0,
            peak_hold: Duration::from_millis(1_500),
            export_capacity: DEFAULT_EXPORT_CAPACITY,
            quiet_attempt_threshold_us: DEFAULT_QUIET_ATTEMPT_THRESHOLD_US,
        }
    }
}

/// Invalid [`MonitorConfig`] parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `work_budget` must be strictly greater than zero.
    ZeroWorkBudget,
    /// `minimum_samples` must be in `1..=1_000`.
    InvalidMinimumSamples,
    /// `unchanged_hz_threshold` and `quiet_drawn_hz` must be finite and non-negative.
    InvalidRateThreshold,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroWorkBudget => f.write_str("work_budget must be greater than zero"),
            Self::InvalidMinimumSamples => f.write_str("minimum_samples must be within 1..=1000"),
            Self::InvalidRateThreshold => {
                f.write_str("rate thresholds must be finite and non-negative")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl MonitorConfig {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if self.work_budget.is_zero() {
            return Err(ConfigError::ZeroWorkBudget);
        }
        if self.minimum_samples == 0 || self.minimum_samples > MAX_MINIMUM_SAMPLES {
            return Err(ConfigError::InvalidMinimumSamples);
        }
        if !self.unchanged_hz_threshold.is_finite()
            || self.unchanged_hz_threshold < 0.0
            || !self.quiet_drawn_hz.is_finite()
            || self.quiet_drawn_hz < 0.0
        {
            return Err(ConfigError::InvalidRateThreshold);
        }
        Ok(())
    }
}
