//! Opt-in live performance monitor primitives composing `rune` host signals, `rune-perf::live`
//! numeric reducers, and `procwatch` OS/allocator counters.
//!
//! Importing this crate starts no background thread, timer, recorder, or global allocator.
//! Collection is strictly per-window and gated by [`rune::FrameGate`], and process memory
//! sampling is demand-driven behind an explicit [`SamplingLease`].

#![forbid(unsafe_code)]

mod activity;
mod chrome_trace;
mod config;
mod export;
mod export_ring;
mod fast_paths;
mod json_fmt;
mod monitor;
mod process;
mod spans;
mod stages;
mod stats_window;
#[cfg(feature = "ui")]
pub mod ui;

pub use activity::Activity;
pub use chrome_trace::ChromeTraceExport;
pub use chrome_trace::ChromeTraceRecorder;
pub use chrome_trace::DEFAULT_TRACE_CAPACITY;
pub use config::ConfigError;
pub use config::DEFAULT_EXPORT_CAPACITY;
pub use config::DEFAULT_QUIET_ATTEMPT_THRESHOLD_US;
pub use config::MonitorConfig;
pub use export::CaptureExport;
pub use export::EXPORT_SCHEMA_VERSION;
pub use export::ExportMeta;
pub use export::gauge_breakdown;
pub use export_ring::EXPORT_FLAG_BREACH;
pub use export_ring::EXPORT_FLAG_HAS_ALLOC;
pub use export_ring::EXPORT_FLAG_HAS_GPU_STATS;
pub use export_ring::EXPORT_FLAG_HOST_VALID;
pub use export_ring::EXPORT_FLAG_SATURATED;
pub use export_ring::EXPORT_FLAG_STAGE_VALID;
pub use export_ring::EXPORT_FLAG_TRIGGER_HIT;
pub use export_ring::ExportFrame;
pub use export_ring::GateSkipCounts;
pub use fast_paths::DamageFastPathsReport;
pub use fast_paths::FastPathsReport;
pub use fast_paths::PacingFastPathsReport;
pub use fast_paths::PaintKeepFastPathsReport;
pub use fast_paths::PoseFastPathsReport;
pub use fast_paths::RemountFastPathsReport;
pub use fast_paths::SpatialFastPathsReport;
pub use fast_paths::UploadFastPathsReport;
pub use monitor::APP_CACHE_SLOTS;
pub use monitor::Capture;
pub use monitor::Control;
pub use monitor::FrameCacheSummary;
pub use monitor::FrameSample;
pub use monitor::Readiness;
pub use monitor::RetiredInputSkipCounts;
pub use monitor::WindowMonitor;
pub use monitor::WindowSnapshot;
pub use process::EXPORT_MEMORY_CAPACITY;
pub use process::MemorySample;
pub use process::ProcessHistory;
pub use process::ProcessSampler;
pub use process::RestReclaim;
pub use process::SamplingLease;
pub use procwatch::Usage;
pub use procwatch::alloc::ThreadTraffic;
pub use rune::CompletedGpuTime;
pub use rune::CrossBoundaryCounts;
pub use rune::DamageFastPathSnapshot;
pub use rune::DamageWholeReasons;
pub use rune::FrameFastPaths;
pub use rune::FrameGpuStats;
pub use rune::GpuMeta;
pub use rune::RemountBlockerCounts;
pub use rune::RemountFastPathSnapshot;
pub use rune::UploadFastPathSnapshot;
pub use rune::UploadRejectCounts;
pub use rune_perf::live::BinRange;
pub use rune_perf::live::BudgetVerdict;
pub use rune_perf::live::CacheCounts;
pub use rune_perf::live::LatencyHistogram;
pub use rune_perf::live::Quantile;
pub use rune_present::CompletedPresentTime;
pub use rune_present::FrameExecPath;
pub use rune_present::FramePacingCode;
pub use rune_present::PacingFastPathSnapshot;
pub use rune_present::PaintKeepFastPathSnapshot;
pub use rune_present::PaintKeepMissReason;
pub use rune_present::PoseDirtySubreason;
pub use rune_present::PoseFastPathSnapshot;
pub use rune_present::PoseNoArmedReason;
pub use rune_present::PoseRejectReason;
pub use rune_present::PoseTelemetry;
pub use rune_present::SpatialFastPathSnapshot;
pub use spans::EXPORT_TOP_SPANS;
pub use spans::HostAttribution;
pub use spans::HostSpanEntry;
pub use spans::HostSpanError;
pub use spans::HostSpanHandle;
pub use spans::HostSpanId;
pub use spans::HostSpanInvalidReason;
pub use spans::HostSpanSummary;
pub use spans::HostSpanTable;
pub use spans::HostSpanToken;
pub use spans::MAX_HOST_SPANS;
pub use spans::MAX_SPAN_DEPTH;
pub use stages::EXPORT_STAGE_COUNT;
pub use stages::STAGE_NAMES;
pub use stages::StageGroup;
pub use stages::StageTimes;
pub use stages::default_stage_group;

#[cfg(test)]
mod chrome_trace_tests;
#[cfg(test)]
mod diagnostics_tests;
#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod fast_paths_tests;
#[cfg(test)]
mod gpu_export_tests;
#[cfg(test)]
mod layer_pools_tests;
#[cfg(test)]
mod present_wait_trace_tests;
#[cfg(test)]
mod span_tests;
#[cfg(test)]
mod tests;
