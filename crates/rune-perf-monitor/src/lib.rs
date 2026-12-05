//! Opt-in live performance monitor primitives composing `rune` host signals, `rune-perf::live`
//! numeric reducers, and `procwatch` OS/allocator counters.
//!
//! Importing this crate starts no background thread, timer, recorder, or global allocator.
//! Collection is strictly per-window and gated by [`rune::FrameGate`], and process memory
//! sampling is demand-driven behind an explicit [`SamplingLease`].

#![forbid(unsafe_code)]

mod activity;
mod config;
mod monitor;
mod process;
mod stages;

pub use activity::Activity;
pub use config::ConfigError;
pub use config::MonitorConfig;
pub use monitor::APP_CACHE_SLOTS;
pub use monitor::Capture;
pub use monitor::Control;
pub use monitor::FrameCacheSummary;
pub use monitor::FrameSample;
pub use monitor::Readiness;
pub use monitor::WindowMonitor;
pub use monitor::WindowSnapshot;
pub use process::MemorySample;
pub use process::ProcessHistory;
pub use process::ProcessSampler;
pub use process::RestReclaim;
pub use process::SamplingLease;
pub use procwatch::Usage;
pub use procwatch::alloc::ThreadTraffic;
pub use rune_perf::live::BinRange;
pub use rune_perf::live::BudgetVerdict;
pub use rune_perf::live::CacheCounts;
pub use rune_perf::live::LatencyHistogram;
pub use rune_perf::live::Quantile;
pub use stages::StageGroup;
pub use stages::StageTimes;
pub use stages::default_stage_group;

#[cfg(test)]
mod tests;