//! Single-point scoped pixel attribution (`blame_pixel`) over supported flat primitives.
//!
//! Avoids allocating a full-frame `Vec<Option<usize>>` owner surface (126.56 MiB at 3840x2160 on
//! 64-bit targets) or full-frame RGBA / offscreen layer buffers. Evaluates one pixel `(x, y)` in
//! `O(primitives)` time using a fixed-depth inline scissor stack (`MAX_LAYER_DEPTH`), reusing
//! `Scene::atlas`, and bounding both contributor and unsupported-primitive lists explicitly.
//!
//! Translucent top draws (such as antialiased glyph edges) are never disguised as the sole owner
//! of their background: both `translucent_top` and the bounded back-to-front `contributors` list
//! are reported, along with explicit truncation markers when more draws touch `(x, y)` than the
//! configured cap.

use serde::Serialize;

use crate::Scene;

mod scan;
mod support;

/// Default maximum contributors retained per [`blame_pixel`] query (keeps the topmost draws).
pub const DEFAULT_MAX_CONTRIBUTORS: usize = 32;
/// Hard ceiling on `max_contributors` to keep auxiliary storage strictly bounded.
pub const MAX_CONTRIBUTORS_LIMIT: usize = 256;
/// Hard ceiling on unsupported-primitive diagnostics recorded for a single pixel query.
pub const MAX_UNSUPPORTED_HITS: usize = 64;

/// Reason a primitive covering the queried pixel cannot be attributed by the flat single-point
/// scalar scan without extra buffers or unimplemented shader paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedReason {
    /// Image draw (`kind == 7`), not implemented in `rune-ref`.
    Image,
    /// Backdrop blur (`kind == 13`), requires a neighborhood readback of prior pixels.
    BackdropBlur,
    /// Blurred layer (`kind == 8` with `params[2] != 0`), requires a filter neighborhood buffer.
    LayerBlur,
    /// Compositor effect slot / custom shader (`kind == 12`).
    CustomShader,
    /// Non-inline isolated/cached/faded/masked layer (`kind == 8`) requiring an offscreen buffer.
    IsolatedLayer,
    /// Rotated or affine-transformed layer (`kind == 8`) requiring bilinear 2x2 compositing.
    TransformedLayer,
    /// Conic gradient (`kind == 11` with `uv[2] < 0`), unimplemented in `rune-ref`.
    ConicGradient,
    /// Glyph draw (`kind == 2`) with a missing/malformed atlas buffer or invalid gamma parameter.
    InvalidAtlas,
    /// Layer nesting exceeded `MAX_LAYER_DEPTH`.
    LayerDepthExceeded,
    /// Layer open (`kind == 8`) and close (`kind == 9`) tags were unbalanced.
    UnbalancedLayer,
    /// Primitive carried a non-finite (`NaN`/`Inf`) coordinate or parameter.
    NonFinitePrimitive,
    /// Unrecognized primitive kind.
    UnknownKind,
}

/// One unsupported primitive whose scope or bounds intersected the queried pixel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnsupportedHit {
    pub index: usize,
    pub node: u32,
    pub source: String,
    pub kind: u32,
    pub reason: UnsupportedReason,
}

/// One nonzero-alpha flat primitive contribution at `(x, y)`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelContribution {
    /// Index into [`Scene::primitives`].
    pub index: usize,
    pub node: u32,
    pub source: String,
    pub kind: u32,
    /// Premultiplied linear RGBA output of `shader::fragment` at `(x + 0.5, y + 0.5)`.
    pub premul_rgba: [f32; 4],
    /// Straight alpha (`premul_rgba[3]`, strictly `> 0.0`).
    pub alpha: f32,
    /// True when `alpha >= 1.0 - 1e-6` (effectively hides prior draws under source-over).
    pub opaque: bool,
}

/// Result of a single-point scoped pixel attribution query ([`Scene::blame_pixel`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelAttribution {
    pub x: u32,
    pub y: u32,
    /// False when `(x, y)` lies outside `0..scene.width` x `0..scene.height`.
    pub in_bounds: bool,
    /// True only when `(x, y)` is in bounds AND zero unsupported primitives intersected `(x, y)`.
    pub complete: bool,
    /// Single-pixel sRGB RGBA8 result across evaluated supported flat draws (matches `Frame::rgba`
    /// when `complete` is true on a validated flat scene).
    pub resolved_rgba: [u8; 4],
    /// Last nonzero-alpha supported contributor (matches `Frame::owners` when `complete` is true
    /// on a validated flat scene). Always exact even when `max_contributors == 0`.
    pub last_contributor: Option<PixelContribution>,
    /// True when `last_contributor` has `0.0 < alpha < 1.0` (e.g. a translucent glyph edge over a
    /// background, so `last_contributor` is not the sole visual cause of the pixel).
    pub translucent_top: bool,
    /// Total nonzero-alpha supported contributors encountered at `(x, y)` before capping.
    pub total_contributors: usize,
    /// Up to `max_contributors` topmost contributors in back-to-front draw order.
    pub contributors: Vec<PixelContribution>,
    /// True when `total_contributors > contributors.len()`.
    pub contributors_truncated: bool,
    /// Number of earliest contributors evicted to honor `max_contributors`.
    pub dropped_contributors: usize,
    /// Bounded list of unsupported primitives intersecting `(x, y)`.
    pub unsupported: Vec<UnsupportedHit>,
    /// Total unsupported hits encountered (may exceed `unsupported.len()`).
    pub total_unsupported: usize,
    /// True when `total_unsupported > unsupported.len()`.
    pub unsupported_truncated: bool,
}

/// Evaluates single-point scoped pixel attribution at `(x, y)` using [`DEFAULT_MAX_CONTRIBUTORS`].
pub fn blame_pixel(scene: &Scene, x: u32, y: u32) -> PixelAttribution {
    scene.blame_pixel_with_limit(x, y, DEFAULT_MAX_CONTRIBUTORS)
}
