//! Core paint state, inherited style/clip/transform records, exit masks, soft-edge fades, blend
//! helpers, scene-track setup, and snapshot POD types retained in `rune-runtime` while the full
//! paint pass, `PaintKeep` reuse engine, layer/quad caches, leaf painters, retained-pose bridge,
//! and snapshot/probe builders live in `rune-runtime-paint`.
#![forbid(unsafe_code)]

use super::*;

#[doc(hidden)] pub mod blend;
#[doc(hidden)]
pub mod build {
    #[doc(hidden)]
    pub mod snapshot {
        #[doc(hidden)]
        pub mod types;
    }
}
#[doc(hidden)] pub mod damage_emit;
#[doc(hidden)] pub mod exit_mask;
#[doc(hidden)] pub mod inh;
#[doc(hidden)] pub mod soft_edges;
#[doc(hidden)] pub mod spatial;
#[doc(hidden)] pub mod state;
#[doc(hidden)] pub mod tracks;

/// Isolated scale-override paint payload bound to Rune's concrete surface handle.
#[cfg(feature = "media")]
pub type ScaledPaint = rune_render_core::ScaledPaint<crate::NativeSurface>;
/// Isolated scale-override paint payload when the `media` feature is disabled.
#[cfg(not(feature = "media"))]
pub type ScaledPaint = rune_render_core::ScaledPaint;
pub use build::snapshot::types::{
    CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame,
    UnsupportedPaint,
};
#[doc(hidden)] pub use state::{HostCaretDraw, HostDotCycleDraw};
