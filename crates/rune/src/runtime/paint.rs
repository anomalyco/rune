//! Paint pass, reuse cache, pixel snapping, layer caches, text/shape/border/shadow/band painting
//! and retained paint state.
use super::*;

pub(super) mod bands;
pub(super) mod blend;
pub(super) mod border;
pub(super) mod build;
pub use build::scaled::ScaledPaint;
pub use build::snapshot::{CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
pub(super) mod cache_layer;
pub(super) mod content;
pub(super) mod exit_mask;
pub(super) mod grid;
pub(super) mod helpers;
pub(super) mod inh;
#[cfg(any(feature = "retained-paint", test))]
pub(super) mod keep;
#[cfg(not(any(feature = "retained-paint", test)))]
#[path = "paint/keep/stub.rs"]
pub(super) mod keep;
#[cfg(not(any(feature = "retained-paint", test)))]
#[path = "paint/reclip/rest.rs"]
mod keep_rest;
pub(crate) use keep::cycle::dot_cycle::HostDotCycleDraw;
pub(super) mod native_view;
pub(super) mod pixel_snap;
pub(super) mod quads;
pub(super) mod raster_check;
pub(super) mod retained;
pub(super) mod shadow;
pub(super) mod shape;
pub(super) mod slots;
pub(super) mod soft_edges;
pub(super) mod state;
pub(super) mod text_flights;
pub(super) mod tracks;
pub(super) mod web_image;

#[cfg(test)]
mod grid_reshape_tests;
#[cfg(test)]
mod rigid_snap_tests;
