//! Frame-encoding, scanout-presentation, stage-observability, surface-statistics, and present-worker
//! timing machinery owned by `rune-present`.

pub mod build;
#[cfg(test)]
mod build_tests;
pub mod encoded;
pub mod fast_paths;

pub use build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObservationSpan, ObserverSession,
    PipelineBuildEvent, PresentWorkerTiming,
};
pub mod gpu;
#[cfg(test)]
mod gpu_tests;
pub mod presented;
mod scope;
pub mod stage;
pub mod stall;
#[cfg(test)]
mod stall_tests;
pub mod surface_stats;
pub mod touch;
#[cfg(test)]
mod touch_tests;
#[cfg(not(target_arch = "wasm32"))]
pub mod worker;
