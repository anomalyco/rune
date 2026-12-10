//! Bounded per-process memory history and the opt-in export ring.

use std::time::Duration;

use rune::time::Instant;
use rune_perf::live::RssTrend;

use super::{EXPORT_MEMORY_CAPACITY, MemorySample, RestReclaim};

const HISTORY_CAPACITY: usize = 24;

#[derive(Clone, Debug)]
struct ExportMemoryRing {
    samples: Vec<MemorySample>,
    head: usize,
    len: usize,
}

impl ExportMemoryRing {
    fn try_new() -> Option<Self> {
        let mut samples = Vec::new();
        samples.try_reserve_exact(EXPORT_MEMORY_CAPACITY).ok()?;
        Some(Self {
            samples,
            head: 0,
            len: 0,
        })
    }

    fn push(&mut self, sample: MemorySample) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % self.samples.len();
            let last = self.samples[back_idx];
            if sample.at < last.at {
                return;
            }
            if sample.at == last.at {
                self.samples[back_idx] = sample;
                return;
            }
        }
        if self.samples.len() < EXPORT_MEMORY_CAPACITY {
            self.samples.push(sample);
            self.len = self.samples.len();
        } else {
            self.samples[self.head] = sample;
            self.head = (self.head + 1) % EXPORT_MEMORY_CAPACITY;
            self.len = EXPORT_MEMORY_CAPACITY;
        }
    }
}

#[derive(Clone, Debug, Default)]
enum ExportMemoryState {
    #[default]
    Inactive,
    Active(Box<ExportMemoryRing>),
}

/// Bounded per-process memory history shared across windows, with OLS resident memory trend,
/// signed rest-reclaim delta tracking, and an opt-in lazily allocated 240-sample export ring.
///
/// The export ring starts [`ExportMemoryState::Inactive`] (zero heap bytes) until enabled via
/// [`Self::set_export_recording`].
#[derive(Clone, Debug)]
pub struct ProcessHistory {
    samples: [Option<MemorySample>; HISTORY_CAPACITY],
    head: usize,
    len: usize,
    origin: Option<Instant>,
    trend: RssTrend,
    last_rest: Option<RestReclaim>,
    export: ExportMemoryState,
}

impl Default for ProcessHistory {
    fn default() -> Self {
        Self {
            samples: [None; HISTORY_CAPACITY],
            head: 0,
            len: 0,
            origin: None,
            trend: RssTrend::new(Duration::from_secs(30), Duration::from_secs(2)),
            last_rest: None,
            export: ExportMemoryState::Inactive,
        }
    }
}

impl ProcessHistory {
    /// Enables (`active == true`) or disables (`active == false`) the lazily allocated 240-sample
    /// export memory ring. Disabling frees its heap storage immediately; enabling uses fallible
    /// `try_reserve_exact`. Subsequent [`Self::push`] calls never allocate while inactive.
    pub fn set_export_recording(&mut self, active: bool) {
        if active {
            if matches!(self.export, ExportMemoryState::Inactive)
                && let Some(ring) = ExportMemoryRing::try_new()
            {
                self.export = ExportMemoryState::Active(Box::new(ring));
            }
        } else {
            self.export = ExportMemoryState::Inactive;
        }
    }

    pub fn push(&mut self, sample: MemorySample) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % HISTORY_CAPACITY;
            if let Some(last) = self.samples[back_idx] {
                if sample.at < last.at {
                    return;
                }
                if sample.at == last.at {
                    self.samples[back_idx] = Some(sample);
                    if let ExportMemoryState::Active(exp) = &mut self.export {
                        exp.push(sample);
                    }
                    if let (Some(origin), Some(rss)) = (self.origin, sample.usage.resident) {
                        self.trend
                            .push(sample.at.saturating_duration_since(origin), rss);
                    }
                    return;
                }
            }
        }
        let origin = *self.origin.get_or_insert(sample.at);
        if self.len == HISTORY_CAPACITY {
            self.samples[self.head] = Some(sample);
            self.head = (self.head + 1) % HISTORY_CAPACITY;
        } else {
            let idx = (self.head + self.len) % HISTORY_CAPACITY;
            self.samples[idx] = Some(sample);
            self.len += 1;
        }
        if let ExportMemoryState::Active(exp) = &mut self.export {
            exp.push(sample);
        }
        if let Some(rss) = sample.usage.resident {
            self.trend
                .push(sample.at.saturating_duration_since(origin), rss);
        }
    }

    pub fn samples(&self) -> impl Iterator<Item = &MemorySample> + '_ {
        HistoryIter {
            history: self,
            offset: 0,
        }
    }

    /// Chronological iterator over the opt-in 240-sample export history ring (empty when inactive).
    pub fn export_samples(&self) -> impl Iterator<Item = &MemorySample> + '_ {
        let ring = match &self.export {
            ExportMemoryState::Active(r) => Some(r.as_ref()),
            ExportMemoryState::Inactive => None,
        };
        ExportHistoryIter { ring, offset: 0 }
    }

    /// Number of deduplicated samples currently retained in the export history ring.
    pub fn export_sample_count(&self) -> usize {
        match &self.export {
            ExportMemoryState::Active(r) => r.len,
            ExportMemoryState::Inactive => 0,
        }
    }

    /// Whether the opt-in export memory history ring currently holds allocated heap memory.
    pub fn is_export_history_allocated(&self) -> bool {
        matches!(self.export, ExportMemoryState::Active(_))
    }

    /// Transitions the export memory ring to inactive and frees its heap storage while leaving the
    /// 24-sample live sparkline intact. Subsequent [`Self::push`] calls will not re-allocate until
    /// [`Self::set_export_recording(true)`] is called again.
    pub fn release_export_history(&mut self) {
        self.export = ExportMemoryState::Inactive;
    }

    pub fn rss_bytes_per_second(&self) -> Option<f64> {
        self.trend.bytes_per_second()
    }

    pub fn record_rest_reclaim(&mut self, at: Instant, before_rss: u64, after_rss: u64) {
        let delta_bytes = i128::from(before_rss) - i128::from(after_rss);
        self.last_rest = Some(RestReclaim { at, delta_bytes });
    }

    pub fn last_rest_reclaim(&self) -> Option<RestReclaim> {
        self.last_rest
    }

    pub fn last_rest_rss_drop_bytes(&self) -> Option<i128> {
        self.last_rest.map(|r| r.delta_bytes)
    }

    /// Clears retained samples, trend, and rest-reclaim state across both the live sparkline and
    /// export ring, preserving whether export recording is currently active (matching
    /// [`crate::WindowMonitor::control`] with [`crate::Control::Clear`]).
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.origin = None;
        self.trend.clear();
        self.last_rest = None;
        if let ExportMemoryState::Active(exp) = &mut self.export {
            exp.samples.clear();
            exp.head = 0;
            exp.len = 0;
        }
    }
}

struct ExportHistoryIter<'a> {
    ring: Option<&'a ExportMemoryRing>,
    offset: usize,
}

impl<'a> Iterator for ExportHistoryIter<'a> {
    type Item = &'a MemorySample;

    fn next(&mut self) -> Option<Self::Item> {
        let ring = self.ring?;
        if self.offset >= ring.len {
            return None;
        }
        let idx = (ring.head + self.offset) % ring.samples.len();
        self.offset += 1;
        Some(&ring.samples[idx])
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.ring.map_or(0, |r| r.len.saturating_sub(self.offset));
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for ExportHistoryIter<'_> {}

struct HistoryIter<'a> {
    history: &'a ProcessHistory,
    offset: usize,
}

impl<'a> Iterator for HistoryIter<'a> {
    type Item = &'a MemorySample;

    fn next(&mut self) -> Option<Self::Item> {
        while self.offset < self.history.len {
            let idx = (self.history.head + self.offset) % HISTORY_CAPACITY;
            self.offset += 1;
            if let Some(item) = self.history.samples[idx].as_ref() {
                return Some(item);
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.history.len.saturating_sub(self.offset);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for HistoryIter<'_> {}
