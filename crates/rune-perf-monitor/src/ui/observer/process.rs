//! Shared process memory sampling for all monitored windows.

use std::time::Duration;

use rune::time::Instant;

use super::launch_origin;
use crate::ui::snapshot::ProcessMetrics;
use crate::{MemorySample, ProcessHistory, ProcessSampler, SamplingLease};

/// Minimum spacing between shared OS process memory worker requests (`1 Hz`).
pub const MEMORY_SAMPLE_INTERVAL: Duration = Duration::from_millis(1_000);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SamplingMode {
    #[default]
    Auto,
    #[cfg(test)]
    Manual,
}

/// Shared multi-window multiplexer over one [`ProcessSampler`] and one [`ProcessHistory`].
///
/// Construct one `PerfProcessFeed` per application process and pass `&mut feed` to each open
/// window's [`crate::ui::PerfPanelState::poll`]. The underlying OS memory worker stays active only while at
/// least one visible, un-frozen panel holds a [`SamplingLease`].
#[derive(Debug)]
pub struct PerfProcessFeed {
    sampler: ProcessSampler,
    history: ProcessHistory,
    origin: Instant,
    revision: u64,
    last_sample_at: Option<Instant>,
    last_request_at: Option<Instant>,
    mode: SamplingMode,
}

impl Default for PerfProcessFeed {
    fn default() -> Self {
        Self {
            sampler: ProcessSampler::default(),
            history: ProcessHistory::default(),
            origin: launch_origin(),
            revision: 0,
            last_sample_at: None,
            last_request_at: None,
            mode: SamplingMode::default(),
        }
    }
}

impl PerfProcessFeed {
    /// Creates a new idle feed with zero active leases.
    pub fn new() -> Self {
        Self::default()
    }

    /// Deterministic test feed that keeps real `ProcessSampler` lease refcounting without
    /// spawning the background OS memory worker thread inside `request_if_due`.
    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        Self {
            mode: SamplingMode::Manual,
            ..Self::default()
        }
    }

    /// Wraps an existing [`ProcessSampler`] with a fresh [`ProcessHistory`].
    pub fn from_sampler(sampler: ProcessSampler) -> Self {
        Self {
            sampler,
            ..Self::default()
        }
    }

    /// Overrides the monotonic launch origin used when projecting memory timestamps.
    #[inline]
    pub fn with_origin(mut self, origin: Instant) -> Self {
        self.origin = origin;
        self
    }

    /// Shared monotonic launch origin used when projecting memory timestamps.
    #[inline]
    pub fn origin(&self) -> Instant {
        self.origin
    }

    /// Shared [`ProcessSampler`] handle.
    #[inline]
    pub fn sampler(&self) -> &ProcessSampler {
        &self.sampler
    }

    /// Read-only view of the bounded shared [`ProcessHistory`].
    #[inline]
    pub fn history(&self) -> &ProcessHistory {
        &self.history
    }

    /// Mutable access to [`ProcessHistory`] (e.g. `set_export_recording`).
    #[inline]
    pub fn history_mut(&mut self) -> &mut ProcessHistory {
        &mut self.history
    }

    /// Number of currently active [`SamplingLease`] handles across all windows.
    #[inline]
    pub fn active_leases(&self) -> usize {
        self.sampler.active_leases()
    }

    /// Monotonic revision bumped whenever a new memory sample, rest reclaim, or clear is recorded.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Pushes a synthetic or externally read [`MemorySample`], deduplicating by timestamp.
    pub fn push_sample(&mut self, sample: MemorySample) -> bool {
        if self.last_sample_at.is_some_and(|prev| sample.at <= prev) {
            return false;
        }
        self.last_sample_at = Some(sample.at);
        self.history.push(sample);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Non-blocking copy of the sampler's latest completed read into [`ProcessHistory`].
    pub fn ingest_latest(&mut self) -> bool {
        let Some(sample) = self.sampler.latest() else {
            return false;
        };
        self.push_sample(sample)
    }

    /// Requests one off-thread memory sample at most once per [`MEMORY_SAMPLE_INTERVAL`].
    pub fn request_if_due(&mut self, lease: &SamplingLease, now: Instant) -> bool {
        if cfg!(target_arch = "wasm32") || self.mode != SamplingMode::Auto {
            return false;
        }
        let due = self
            .last_request_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MEMORY_SAMPLE_INTERVAL);
        if due {
            self.last_request_at = Some(now);
            lease.request();
            true
        } else {
            false
        }
    }

    /// Records a signed resident memory delta around a bracketed lifecycle rest reclaim.
    pub fn record_rest_reclaim(&mut self, at: Instant, before_rss: u64, after_rss: u64) {
        self.history.record_rest_reclaim(at, before_rss, after_rss);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Clears retained process history and resets sampling request cadence.
    pub fn clear(&mut self) {
        self.history.clear();
        self.last_sample_at = None;
        self.last_request_at = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Projects the current process history into an immutable [`ProcessMetrics`] using
    /// [`Self::origin`] (shared with [`launch_origin`] by default).
    pub fn metrics(&self) -> ProcessMetrics {
        ProcessMetrics::from_history_with_origin(&self.history, self.origin, self.revision)
    }
}
