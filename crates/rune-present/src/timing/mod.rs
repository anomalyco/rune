//! Frame-encoding, scanout-presentation, stage-observability, surface-statistics, and present-worker
//! timing machinery owned by `rune-present`.

pub mod encoded;
pub mod presented;
pub mod stage;
pub mod surface_stats;
#[cfg(not(target_arch = "wasm32"))]
pub mod worker;
