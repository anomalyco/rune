//! Bounded parse limits, error and warning diagnostics, markers, and retained
//! [`LottieAnimation`] container.

use std::fmt;
use std::sync::Arc;

use crate::shape::Shape;

use super::dotlottie::LottieImageAsset;
use super::lower::parse_lottie_slice;
use super::super::scene::{VectorFit, VectorScene};

/// Strict resource limits enforced while parsing and lowering a Lottie (Bodymovin JSON) document.
///
/// Every limit protects against hostile, malformed, or pathologically nested JSON inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LottieLimits {
    /// Maximum raw input byte length (default `4 MiB`).
    pub max_bytes: usize,
    /// Maximum JSON container nesting depth (default `64`).
    pub max_json_depth: usize,
    /// Maximum total JSON values visited during deserialization (default `250_000`).
    pub max_json_values: usize,
    /// Maximum logical canvas width or height in scene units (default `16_384.0`).
    pub max_dimension: f32,
    /// Maximum total layers lowered across the root composition and precomps (default `2_048`).
    pub max_layers: usize,
    /// Maximum total shape items lowered across a document (default `4_096`).
    pub max_shapes: usize,
    /// Maximum keyframes accepted in any single animated property track (default `4_096`).
    pub max_keyframes: usize,
    /// Maximum total keyframes lowered across the entire document, including precomp reuse and
    /// repeater copies (default `65_536`).
    pub max_total_keyframes: usize,
    /// Maximum Bézier vertices accepted in any single path keyframe (default `8_192`).
    pub max_vertices: usize,
    /// Maximum total path vertices lowered across the entire document, including precomp reuse
    /// and repeater copies (default `131_072`).
    pub max_total_vertices: usize,
    /// Maximum nested precomp expansion depth (default `16`).
    pub max_precomp_depth: usize,
    /// Maximum copies expanded by a single repeater modifier (default `64`).
    pub max_repeater_copies: usize,
    /// Maximum named markers parsed from the composition (default `512`).
    pub max_markers: usize,
}

impl Default for LottieLimits {
    fn default() -> Self {
        Self {
            max_bytes: 4 * 1024 * 1024,
            max_json_depth: 64,
            max_json_values: 250_000,
            max_dimension: 16_384.0,
            max_layers: 2_048,
            max_shapes: 4_096,
            max_keyframes: 4_096,
            max_total_keyframes: 65_536,
            max_vertices: 8_192,
            max_total_vertices: 131_072,
            max_precomp_depth: 16,
            max_repeater_copies: 64,
            max_markers: 512,
        }
    }
}

/// Failure while parsing or lowering a Bodymovin / Lottie JSON document.
#[derive(Clone, Debug, PartialEq)]
pub enum LottieError {
    /// Input exceeded [`LottieLimits::max_bytes`].
    InputTooLarge { bytes: usize, max: usize },
    /// JSON nesting depth exceeded [`LottieLimits::max_json_depth`].
    JsonDepthExceeded { max: usize },
    /// Total JSON value count exceeded [`LottieLimits::max_json_values`].
    JsonNodeLimitExceeded { max: usize },
    /// Syntactically invalid JSON.
    InvalidJson(String),
    /// Structurally invalid Lottie root or required field.
    InvalidDocument(&'static str),
    /// Canvas width or height was non-finite, `<= 0`, or exceeded [`LottieLimits::max_dimension`].
    DimensionOutOfBounds { width: f32, height: f32, max: f32 },
    /// Frame rate (`fr`) was missing, non-finite, `<= 0`, or unreasonably high (`> 1000`).
    InvalidFrameRate(f64),
    /// Composition frame range (`ip`..`op`) was missing, non-finite, or `op < ip`.
    InvalidFrameRange { in_frame: f64, out_frame: f64 },
    /// Total lowered layer count exceeded [`LottieLimits::max_layers`].
    LayerLimitExceeded { max: usize },
    /// Total lowered shape count exceeded [`LottieLimits::max_shapes`].
    ShapeLimitExceeded { max: usize },
    /// Animated property or document-wide keyframe count exceeded [`LottieLimits::max_keyframes`]
    /// or [`LottieLimits::max_total_keyframes`].
    KeyframeLimitExceeded { max: usize },
    /// Path or document-wide vertex count exceeded [`LottieLimits::max_vertices`] or
    /// [`LottieLimits::max_total_vertices`].
    VertexLimitExceeded { max: usize },
    /// Precomp expansion exceeded [`LottieLimits::max_precomp_depth`] or formed a cycle.
    PrecompDepthExceeded { max: usize },
    /// Malformed or unsupported `.lottie` ZIP archive structure, CRC, or compression.
    InvalidArchive(String),
    /// Archive entry or asset path attempted traversal (`..`, absolute path, symlink, etc.).
    ArchivePathTraversal(String),
    /// Archive entry count exceeded [`DotLottieLimits::max_entries`](super::DotLottieLimits::max_entries).
    ArchiveEntryLimitExceeded { count: usize, max: usize },
    /// Archive compressed or decompressed byte count exceeded configured limits.
    ArchiveSizeLimitExceeded { bytes: usize, max: usize },
    /// Archive entry inflation ratio exceeded [`DotLottieLimits::max_compression_ratio`](super::DotLottieLimits::max_compression_ratio).
    ArchiveCompressionRatioExceeded { compressed: usize, decompressed: usize, max_ratio: usize },
    /// Missing or invalid `manifest.json` inside a `.lottie` archive.
    InvalidManifest(String),
    /// Requested animation id was not found in the `.lottie` archive.
    AnimationNotFound(String),
    /// Embedded or inline image asset count or byte size exceeded configured limits.
    ImageAssetLimitExceeded { max: usize },
    /// Filesystem or byte-source I/O failure while loading a Lottie file.
    Io(String),
    /// URL rejected by scheme, SSRF, host allowlist, or platform fetch policy.
    UrlRejected(String),
    /// Async or background load was cancelled because all handles were dropped.
    Cancelled,
}

impl fmt::Display for LottieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { bytes, max } => {
                write!(f, "lottie input too large ({bytes} bytes > max {max})")
            }
            Self::JsonDepthExceeded { max } => {
                write!(f, "lottie JSON nesting depth exceeded limit ({max})")
            }
            Self::JsonNodeLimitExceeded { max } => {
                write!(f, "lottie JSON value count exceeded limit ({max})")
            }
            Self::InvalidJson(msg) => write!(f, "invalid lottie JSON: {msg}"),
            Self::InvalidDocument(msg) => write!(f, "invalid lottie document: {msg}"),
            Self::DimensionOutOfBounds { width, height, max } => {
                write!(f, "lottie dimensions {width}x{height} out of bounds (0 < dim <= {max})")
            }
            Self::InvalidFrameRate(fr) => write!(f, "invalid lottie frame rate: {fr}"),
            Self::InvalidFrameRange { in_frame, out_frame } => {
                write!(f, "invalid lottie frame range: {in_frame}..{out_frame}")
            }
            Self::LayerLimitExceeded { max } => {
                write!(f, "lottie layer count exceeded limit ({max})")
            }
            Self::ShapeLimitExceeded { max } => {
                write!(f, "lottie shape count exceeded limit ({max})")
            }
            Self::KeyframeLimitExceeded { max } => {
                write!(f, "lottie keyframe count exceeded limit ({max})")
            }
            Self::VertexLimitExceeded { max } => {
                write!(f, "lottie path vertex count exceeded limit ({max})")
            }
            Self::PrecompDepthExceeded { max } => {
                write!(f, "lottie precomp nesting exceeded limit ({max}) or cycled")
            }
            Self::InvalidArchive(msg) => write!(f, "invalid .lottie archive: {msg}"),
            Self::ArchivePathTraversal(msg) => write!(f, "unsafe .lottie path: {msg}"),
            Self::ArchiveEntryLimitExceeded { count, max } => {
                write!(f, ".lottie archive entry count ({count}) exceeded limit ({max})")
            }
            Self::ArchiveSizeLimitExceeded { bytes, max } => {
                write!(f, ".lottie archive size ({bytes} bytes) exceeded limit ({max})")
            }
            Self::ArchiveCompressionRatioExceeded { compressed, decompressed, max_ratio } => {
                write!(
                    f,
                    ".lottie entry inflation ratio ({decompressed}/{compressed}) exceeded max {max_ratio}x"
                )
            }
            Self::InvalidManifest(msg) => write!(f, "invalid .lottie manifest: {msg}"),
            Self::AnimationNotFound(id) => write!(f, "animation `{id}` not found in .lottie archive"),
            Self::ImageAssetLimitExceeded { max } => {
                write!(f, "lottie image asset exceeded limit ({max})")
            }
            Self::Io(msg) => write!(f, "lottie I/O error: {msg}"),
            Self::UrlRejected(msg) => write!(f, "lottie URL rejected: {msg}"),
            Self::Cancelled => f.write_str("lottie load cancelled"),
        }
    }
}

impl std::error::Error for LottieError {}

/// Classification of an unsupported or degraded Lottie feature skipped during lowering.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LottieWarningKind {
    /// Text layer (`ty = 5`) skipped.
    TextLayerSkipped,
    /// Embedded or external raster image layer (`ty = 2`) skipped.
    ImageLayerSkipped,
    /// Unknown or unsupported layer type skipped.
    UnsupportedLayerType,
    /// Layer or shape blend mode other than normal degraded to source-over.
    UnsupportedBlendMode,
    /// Mask mode other than additive non-inverted degraded.
    UnsupportedMaskMode,
    /// Track matte mode other than alpha matte degraded on the shape backend.
    UnsupportedMatteMode,
    /// Layer effects (`ef`) ignored.
    UnsupportedEffect,
    /// Expressions (`x`) ignored (static/keyframed value used instead).
    ExpressionIgnored,
    /// 3D layer transform (`ddd = 1`) flattened to 2D.
    ThreeDLayerFlattened,
    /// Merge-paths (`mm`) boolean op degraded to standard compound winding.
    MergePathsDegraded,
    /// Cyclic parent layer reference broken safely.
    ParentCycleBroken,
    /// Missing precomp asset `refId` skipped.
    MissingPrecompAsset,
}

/// Deduplicated diagnostic recorded once per unsupported feature kind during Lottie lowering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LottieWarning {
    pub kind: LottieWarningKind,
    pub count: usize,
    pub detail: String,
}

/// Named timeline marker authored in a Lottie composition (`markers`).
#[derive(Clone, Debug, PartialEq)]
pub struct LottieMarker {
    /// Marker label (`cm`).
    pub name: String,
    /// Start frame (`tm`) in composition frame coordinates.
    pub frame: f64,
    /// Marker duration in frames (`dr`, `>= 0.0`).
    pub duration_frames: f64,
}

impl LottieMarker {
    /// End frame (`frame + duration_frames`).
    #[inline]
    pub fn end_frame(&self) -> f64 {
        self.frame + self.duration_frames.max(0.0)
    }
}

/// A parsed, validated, retained Lottie animation lowered onto [`VectorScene`].
///
/// Immutable and cheaply cloneable via internal [`Arc`] sharing. Pair with
/// [`LottiePlayer`](super::LottiePlayer), [`LottieControl`](super::LottieControl), or
/// [`VectorPlayer`](super::super::VectorPlayer) for interactive, looping, reduced-motion, and
/// headless playback.
#[derive(Clone, Debug)]
pub struct LottieAnimation {
    pub(super) name: Option<String>,
    pub(super) frame_rate: f64,
    pub(super) in_frame: f64,
    pub(super) out_frame: f64,
    pub(super) scene: Arc<VectorScene>,
    pub(super) markers: Vec<LottieMarker>,
    pub(super) warnings: Vec<LottieWarning>,
    pub(super) image_assets: Vec<LottieImageAsset>,
    pub(super) estimated_bytes: usize,
}

impl LottieAnimation {
    /// Parses a Bodymovin / Lottie JSON string with default [`LottieLimits`].
    pub fn from_json_str(json: &str) -> Result<Self, LottieError> {
        Self::from_json_slice_with_limits(json.as_bytes(), &LottieLimits::default())
    }

    /// Parses a Bodymovin / Lottie JSON string with explicit [`LottieLimits`].
    pub fn from_json_str_with_limits(
        json: &str,
        limits: &LottieLimits,
    ) -> Result<Self, LottieError> {
        Self::from_json_slice_with_limits(json.as_bytes(), limits)
    }

    /// Parses Bodymovin / Lottie JSON UTF-8 bytes with default [`LottieLimits`].
    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, LottieError> {
        Self::from_json_slice_with_limits(bytes, &LottieLimits::default())
    }

    /// Parses Bodymovin / Lottie JSON UTF-8 bytes with explicit [`LottieLimits`].
    pub fn from_json_slice_with_limits(
        bytes: &[u8],
        limits: &LottieLimits,
    ) -> Result<Self, LottieError> {
        parse_lottie_slice(bytes, limits)
    }

    /// Lowered retained [`VectorScene`].
    #[inline]
    pub fn scene(&self) -> &Arc<VectorScene> {
        &self.scene
    }

    /// Consumes `self` and returns the lowered [`VectorScene`].
    #[inline]
    pub fn into_scene(self) -> Arc<VectorScene> {
        self.scene
    }

    /// Optional composition name (`nm`) from the Lottie file.
    #[inline]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Logical `[width, height]` canvas size of the composition.
    #[inline]
    pub fn size(&self) -> [f32; 2] {
        self.scene.view_box()
    }

    /// Authored frame rate (`fr`, frames per second, `> 0.0`).
    #[inline]
    pub const fn frame_rate(&self) -> f64 {
        self.frame_rate
    }

    /// First composition frame (`ip`).
    #[inline]
    pub const fn in_frame(&self) -> f64 {
        self.in_frame
    }

    /// End composition frame (`op`, `>= in_frame`).
    #[inline]
    pub const fn out_frame(&self) -> f64 {
        self.out_frame
    }

    /// Total frame span (`out_frame - in_frame`, `>= 0.0`).
    #[inline]
    pub fn frame_count(&self) -> f64 {
        (self.out_frame - self.in_frame).max(0.0)
    }

    /// Total duration in seconds (`frame_count() / frame_rate()`).
    #[inline]
    pub fn duration_secs(&self) -> f64 {
        self.frame_count() / self.frame_rate
    }

    /// Converts an authored composition frame into clamped scene seconds (`0.0..=duration_secs()`).
    #[inline]
    pub fn frame_to_secs(&self, frame: f64) -> f64 {
        if !frame.is_finite() {
            return 0.0;
        }
        let clamped = frame.clamp(self.in_frame, self.out_frame);
        ((clamped - self.in_frame) / self.frame_rate).max(0.0)
    }

    /// Converts scene seconds (`0.0..=duration_secs()`) into authored composition frame units.
    #[inline]
    pub fn secs_to_frame(&self, secs: f64) -> f64 {
        if !secs.is_finite() {
            return self.in_frame;
        }
        let dur = self.duration_secs();
        let clamped = secs.clamp(0.0, dur);
        self.in_frame + clamped * self.frame_rate
    }

    /// Named timeline markers defined in the composition.
    #[inline]
    pub fn markers(&self) -> &[LottieMarker] {
        &self.markers
    }

    /// Looks up a named marker by exact name.
    pub fn marker(&self, name: &str) -> Option<&LottieMarker> {
        self.markers.iter().find(|m| m.name == name)
    }

    /// Deduplicated diagnostics emitted while lowering unsupported features in this file.
    #[inline]
    pub fn warnings(&self) -> &[LottieWarning] {
        &self.warnings
    }

    /// Raster image assets declared in the composition's `assets[]` array, including inline
    /// `data:` base64 images, `.lottie` archive images, and externally resolved assets.
    #[inline]
    pub fn image_assets(&self) -> &[LottieImageAsset] {
        &self.image_assets
    }

    /// Looks up a declared raster image asset by exact Bodymovin asset `id`.
    pub fn image_asset(&self, id: &str) -> Option<&LottieImageAsset> {
        self.image_assets.iter().find(|a| a.id == id)
    }

    /// Asset identifiers referenced by drawable image layers in the lowered scene.
    ///
    /// Lowering currently skips Bodymovin image layers (`ty = 2`), so no image asset is
    /// drawable until image-layer lowering is added.
    #[inline]
    pub fn drawable_image_asset_ids(&self) -> &[String] {
        &[]
    }

    /// Deterministic estimate of retained CPU memory bytes for bounded cache accounting.
    #[inline]
    pub const fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    /// Samples the animation at `time_secs` into a freshly allocated [`Shape`] carrying `view_box`.
    pub fn sample_shape(&self, time_secs: f64) -> Shape {
        self.scene.sample_shape(time_secs)
    }

    /// Samples the animation at authored composition `frame` into a freshly allocated [`Shape`].
    pub fn sample_frame(&self, frame: f64) -> Shape {
        let secs = self.frame_to_secs(frame);
        let hold_end = frame >= self.out_frame && self.duration_secs() > 0.0;
        let mut out = Shape::with_capacity(self.scene.nodes().len());
        self.scene.sample_into_at(secs, hold_end, &mut out);
        out
    }

    /// Samples the animation at `time_secs` fitted into `viewport` according to `fit`.
    pub fn sample_shape_in(&self, viewport: [f32; 2], time_secs: f64, fit: VectorFit) -> Shape {
        self.scene.sample_shape_in(viewport, time_secs, fit)
    }
}
