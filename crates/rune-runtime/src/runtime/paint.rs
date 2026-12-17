//! Paint pass, reuse cache, pixel snapping, layer caches, text/shape/border/shadow/band painting
//! and retained paint state.
use super::*;

#[doc(hidden)] pub mod bands;
#[doc(hidden)] pub mod blend;
#[doc(hidden)] pub mod border;
#[doc(hidden)] pub mod build;
pub use build::scaled::ScaledPaint;
pub use build::snapshot::{CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
#[doc(hidden)] pub mod cache_layer;
#[doc(hidden)] pub mod content;
#[doc(hidden)] pub mod exit_mask;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod inh;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/keep/stub.rs"]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/reclip/rest.rs"]
#[doc(hidden)] pub mod keep_rest;
#[doc(hidden)] pub use keep::cycle::dot_cycle::HostDotCycleDraw;
#[doc(hidden)] pub mod native_view;
#[doc(hidden)] pub mod pixel_snap;
#[doc(hidden)] pub mod quads;
#[doc(hidden)] pub mod raster_check;
#[doc(hidden)] pub mod retained;
#[doc(hidden)] pub mod shadow;
#[doc(hidden)] pub mod shape;
#[doc(hidden)] pub mod slots;
#[doc(hidden)] pub mod soft_edges;
#[doc(hidden)] pub mod state;
#[doc(hidden)] pub mod text_flights;
#[doc(hidden)] pub mod tracks;
#[doc(hidden)] pub mod web_image;
