//! Renderer-agnostic Skia canvas command-set recording, playback into Rune's 128-byte
//! [`Instance`](rune_paint::Instance) stream, and CPU/GPU pixel conformance harness.
//!
//! Callers record immediate-mode canvas operations into a [`Picture`] with [`Recorder`], lower
//! the picture into a [`LoweredFrame`] (an `Instance` list plus side tables, image atlas, and
//! glyph atlas) with [`lower`], and render on either:
//!
//! - **CPU** via [`LoweredFrame::render_cpu`] (backed by `rune-cpu-boot` with
//!   `Scene::software_effects(true)`), or
//! - **GPU** (with the `gpu` feature) via `GpuPlayer::render` (backed by
//!   `Renderer::render_instances_to_offscreen_timed`).
//!
//! The [`conformance`] and [`gm`] modules provide RGBA/PNG diff metrics with configurable
//! per-channel and outlier-fraction tolerances, per-op coverage reporting, and a built-in suite
//! of GM scenes exercising every [`CanvasOp`] variant.

#![forbid(unsafe_code)]

pub mod conformance;
pub mod gm;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub mod gpu;
mod lower;
mod matrix;
mod paint;
mod record;
#[cfg(test)]
mod tests;

pub use conformance::ConformanceReport;
pub use conformance::DiffError;
pub use conformance::DiffMetrics;
pub use conformance::GmResult;
pub use conformance::GmScene;
pub use conformance::OpCoverageRow;
pub use conformance::RgbaBuffer;
pub use conformance::Tolerance;
pub use conformance::compare_png;
pub use conformance::compare_png_straight;
pub use conformance::compare_rgba;
pub use conformance::diff_heatmap;
pub use gm::builtin_gms;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub use gpu::GpuFrame;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub use gpu::GpuPlayer;
pub use lower::LoweredFrame;
pub use lower::PlaybackOptions;
pub use lower::lower;
pub use matrix::Matrix;
pub use matrix::RRect;
pub use paint::ColorSpace;
pub use paint::GlyphRun;
pub use paint::ImageData;
pub use paint::ImageId;
pub use paint::ImageLattice;
pub use paint::ImageSampling;
pub use paint::LatticeRectType;
pub use paint::MaskFilter;
pub use paint::Paint;
pub use paint::PaintStyle;
pub use paint::PathEffect;
pub use paint::PointMode;
pub use paint::SaveLayerRec;
pub use paint::ShadowRec;
pub use paint::TextBlob;
pub use paint::VertexMode;
pub use paint::Vertices;
pub use record::ALL_OP_KINDS;
pub use record::CanvasOp;
pub use record::Picture;
pub use record::Recorder;
pub use rune_core::BlendMode;
pub use rune_core::Color;
pub use rune_core::ColorMatrix;
pub use rune_cpu_boot::LayerColorFilterDraw;
pub use rune_cpu_boot::LayerRenderEffectDraw;
pub use rune_cpu_boot::NeedsGpu;
pub use rune_paint::BlurStyle;
pub use rune_paint::ColorFilter;
pub use rune_paint::GradientInterpolation;
pub use rune_paint::GradientKind;
pub use rune_paint::GradientStop;
pub use rune_paint::LocalMatrix;
pub use rune_paint::PaintShader;
pub use rune_paint::RenderEffect;
pub use rune_paint::RenderEffectChain;
pub use rune_paint::ShaderSampling;
pub use rune_paint::TileMode;
pub use rune_shape::ClipOp;
pub use rune_shape::FillRule;
pub use rune_shape::LineCap;
pub use rune_shape::LineJoin;
pub use rune_shape::Path;
pub use rune_text::ExternalGlyph;
pub use rune_text::ExternalGlyphRun;
pub use rune_text::FontBlob;
