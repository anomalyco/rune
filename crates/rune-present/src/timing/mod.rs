//! Frame-encoding, scanout-presentation, stage-observability, surface-statistics, and present-worker
//! timing machinery owned by `rune-present`.

pub mod encoded;
pub mod fast_paths;
pub mod gpu;
#[cfg(test)]
mod gpu_tests;
pub mod presented;
mod scope;
pub mod stage;
pub mod surface_stats;
#[cfg(not(target_arch = "wasm32"))]
pub mod worker;
