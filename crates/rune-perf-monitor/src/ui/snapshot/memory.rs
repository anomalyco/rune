//! Project process memory history and pair resident memory with its matching peak.

use rune::time::Instant;

use super::dur_ms;
use crate::ProcessHistory;

/// Availability status of shared OS process memory sampling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProcessStatus {
    /// Target does not expose native OS memory counters (e.g. `wasm32`).
    Unsupported,
    /// Native sampler is subscribed and awaiting its first completed read.
    #[default]
    Waiting,
    /// At least one OS process memory sample is available.
    Available,
}

impl ProcessStatus {
    /// Stable lowercase wire identifier (`"unsupported"`, `"waiting"`, `"available"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Waiting => "waiting",
            Self::Available => "available",
        }
    }
}

/// One projected point-in-time process memory sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemoryPoint {
    pub at_ms: f64,
    pub footprint_bytes: Option<u64>,
    pub footprint_peak_bytes: Option<u64>,
    pub resident_bytes: Option<u64>,
    pub resident_peak_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub anonymous_resident_bytes: Option<u64>,
    pub heap_live_bytes: Option<i64>,
    pub fds: Option<u32>,
    pub cpu_secs: Option<f64>,
}

/// Immutable projected shared process memory history.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessMetrics {
    pub revision: u64,
    pub status: ProcessStatus,
    pub samples: Vec<MemoryPoint>,
    pub rss_slope_bytes_per_sec: Option<f64>,
    pub last_rest_reclaim_at_ms: Option<f64>,
    pub last_rest_drop_bytes: Option<i128>,
}

impl Default for ProcessMetrics {
    fn default() -> Self {
        Self::empty()
    }
}

impl ProcessMetrics {
    /// Returns an empty process snapshot (`Unsupported` on `wasm32`, `Waiting` natively).
    pub fn empty() -> Self {
        let status = if cfg!(target_arch = "wasm32") {
            ProcessStatus::Unsupported
        } else {
            ProcessStatus::Waiting
        };
        Self {
            revision: 0,
            status,
            samples: Vec::new(),
            rss_slope_bytes_per_sec: None,
            last_rest_reclaim_at_ms: None,
            last_rest_drop_bytes: None,
        }
    }

    /// Projects [`ProcessHistory`] into an immutable [`ProcessMetrics`] value at `revision`,
    /// measuring timestamps from the first retained sample.
    pub fn from_history(history: &ProcessHistory, revision: u64) -> Self {
        let Some(first) = history.samples().next() else {
            return Self {
                revision,
                ..Self::empty()
            };
        };
        Self::from_history_with_origin(history, first.at, revision)
    }

    /// Projects [`ProcessHistory`] into an immutable [`ProcessMetrics`] value at `revision`,
    /// measuring `at_ms` and `last_rest_reclaim_at_ms` relative to a shared monotonic `origin`.
    pub fn from_history_with_origin(
        history: &ProcessHistory,
        origin: Instant,
        revision: u64,
    ) -> Self {
        if cfg!(target_arch = "wasm32") {
            return Self {
                revision,
                ..Self::empty()
            };
        }
        let samples: Vec<MemoryPoint> = history
            .samples()
            .map(|s| MemoryPoint {
                at_ms: dur_ms(s.at.saturating_duration_since(origin)),
                footprint_bytes: s.usage.footprint,
                footprint_peak_bytes: s.usage.footprint_peak,
                resident_bytes: s.usage.resident,
                resident_peak_bytes: s.usage.resident_peak,
                private_commit_bytes: s.usage.private_commit,
                anonymous_resident_bytes: s.usage.anonymous_resident,
                heap_live_bytes: s.heap_live_bytes,
                fds: s.usage.fds,
                cpu_secs: s.usage.cpu_time.map(|d| d.as_secs_f64()),
            })
            .collect();
        if samples.is_empty() {
            return Self {
                revision,
                status: ProcessStatus::Waiting,
                ..Self::empty()
            };
        }
        let (last_rest_reclaim_at_ms, last_rest_drop_bytes) = match history.last_rest_reclaim() {
            Some(r) => {
                let at_ms = if r.at >= origin {
                    Some(dur_ms(r.at.saturating_duration_since(origin)))
                } else {
                    Some(-dur_ms(origin.saturating_duration_since(r.at)))
                };
                (at_ms, Some(r.delta_bytes))
            }
            None => (None, None),
        };
        Self {
            revision,
            status: ProcessStatus::Available,
            samples,
            rss_slope_bytes_per_sec: history.rss_bytes_per_second(),
            last_rest_reclaim_at_ms,
            last_rest_drop_bytes,
        }
    }

    /// Returns the most recent memory sample, if any.
    #[inline]
    pub fn latest(&self) -> Option<&MemoryPoint> {
        self.samples.last()
    }

    /// Returns resident memory OLS slope in MiB/s when finite.
    #[inline]
    pub fn slope_mb_per_sec(&self) -> Option<f64> {
        self.rss_slope_bytes_per_sec
            .filter(|v| v.is_finite())
            .map(|b| b / (1024.0 * 1024.0))
    }

    /// Returns the last rest-reclaim delta rounded to signed MiB (`> 0` means RSS dropped).
    #[inline]
    pub fn rest_drop_mb(&self) -> Option<i64> {
        let bytes = self.last_rest_drop_bytes?;
        let mb = (bytes as f64) / (1024.0 * 1024.0);
        mb.is_finite().then_some(mb.round() as i64)
    }
}

/// Primary OS memory metric chosen apples-to-apples for the current platform/sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrimaryMemoryKind {
    /// macOS `ri_phys_footprint`, paired strictly with `footprint_peak`.
    Footprint,
    /// Windows `PrivateWorkingSetSize` (`PROCESS_MEMORY_COUNTERS_EX2`), with explicit RSS peak.
    PrivateWs,
    /// Resident working set (`VmRSS` / `WorkingSetSize`), paired strictly with `resident_peak`.
    Rss,
}

/// Apples-to-apples primary and secondary memory pairing derived from one [`MemoryPoint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrimaryMemory {
    pub kind: PrimaryMemoryKind,
    pub label: &'static str,
    pub bytes: Option<u64>,
    pub peak_label: &'static str,
    pub peak_bytes: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
    pub commit_bytes: Option<u64>,
    pub anon_bytes: Option<u64>,
    pub heap_bytes: Option<i64>,
    pub secondary_label: &'static str,
    pub secondary_bytes: Option<u64>,
}

/// Resolves the primary resident memory metric and matching peak for `sample`.
pub fn primary_memory(sample: &MemoryPoint, is_windows: bool) -> PrimaryMemory {
    if let Some(fp) = sample.footprint_bytes {
        return PrimaryMemory {
            kind: PrimaryMemoryKind::Footprint,
            label: "Footprint",
            bytes: Some(fp),
            peak_label: "Peak",
            peak_bytes: sample.footprint_peak_bytes,
            rss_bytes: sample.resident_bytes,
            shared_bytes: None,
            commit_bytes: None,
            anon_bytes: None,
            heap_bytes: sample.heap_live_bytes,
            secondary_label: "RSS",
            secondary_bytes: sample.resident_bytes,
        };
    }
    if is_windows && let Some(anon) = sample.anonymous_resident_bytes {
        let shared = sample
            .resident_bytes
            .filter(|&r| r >= anon)
            .map(|r| r - anon);
        return PrimaryMemory {
            kind: PrimaryMemoryKind::PrivateWs,
            label: "Private WS",
            bytes: Some(anon),
            peak_label: "RSS peak",
            peak_bytes: sample.resident_peak_bytes,
            rss_bytes: sample.resident_bytes,
            shared_bytes: shared,
            commit_bytes: sample.private_commit_bytes,
            anon_bytes: Some(anon),
            heap_bytes: sample.heap_live_bytes,
            secondary_label: "RSS",
            secondary_bytes: sample.resident_bytes,
        };
    }
    let (secondary_label, secondary_bytes) = if sample.private_commit_bytes.is_some() {
        ("Commit", sample.private_commit_bytes)
    } else if sample.anonymous_resident_bytes.is_some() {
        ("Anon RSS", sample.anonymous_resident_bytes)
    } else {
        ("Commit", None)
    };
    let shared_bytes = sample.anonymous_resident_bytes.and_then(|anon| {
        sample
            .resident_bytes
            .filter(|&r| r >= anon)
            .map(|r| r - anon)
    });
    PrimaryMemory {
        kind: PrimaryMemoryKind::Rss,
        label: "RSS",
        bytes: sample.resident_bytes,
        peak_label: "Peak",
        peak_bytes: sample.resident_peak_bytes,
        rss_bytes: sample.resident_bytes,
        shared_bytes,
        commit_bytes: sample.private_commit_bytes,
        anon_bytes: sample.anonymous_resident_bytes,
        heap_bytes: sample.heap_live_bytes,
        secondary_label,
        secondary_bytes,
    }
}

/// Proportional breakdown between counted live heap bytes and remaining primary memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryBreakdown {
    pub primary_bytes: u64,
    pub heap_bytes: u64,
    pub non_heap_bytes: u64,
    pub heap_pct: u32,
    pub overhead_pct: u32,
    pub heap_frac: f32,
}

/// Returns a proportional live-heap breakdown when `0 <= heap <= primary` and `primary > 0`.
pub fn memory_breakdown(pm: &PrimaryMemory) -> Option<MemoryBreakdown> {
    let primary_bytes = pm.bytes.filter(|&b| b > 0)?;
    let raw_heap = pm.heap_bytes?;
    let heap_bytes = u64::try_from(raw_heap).ok()?;
    if heap_bytes > primary_bytes {
        return None;
    }
    let non_heap_bytes = primary_bytes - heap_bytes;
    let frac = (heap_bytes as f64) / (primary_bytes as f64);
    let heap_pct = (frac * 100.0).round().clamp(0.0, 100.0) as u32;
    Some(MemoryBreakdown {
        primary_bytes,
        heap_bytes,
        non_heap_bytes,
        heap_pct,
        overhead_pct: 100 - heap_pct,
        heap_frac: frac as f32,
    })
}

/// Returns `true` when counted live heap exceeds resident primary memory (trimmed/paged out).
#[inline]
pub fn is_heap_exceeding_primary(pm: &PrimaryMemory) -> bool {
    match (pm.bytes, pm.heap_bytes) {
        (Some(primary), Some(heap)) if heap >= 0 => (heap as u64) > primary,
        _ => false,
    }
}
