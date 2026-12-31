//! Bounded parse limits, error and warning diagnostics, markers, and retained
//! [`LottieAnimation`] container.

use std::fmt;
use std::sync::Arc;

use rune_shape::Shape;

use super::super::scene::{VectorFit, VectorScene};
use super::dotlottie::LottieImageAsset;
use super::lower::parse_lottie_slice;

// Declares each limit field with its docs and its `Default` value in one table.
macro_rules! limits {
    ($($(#[$m:meta])* $f:ident: $T:ty = $default:expr,)*) => {
        /// Strict resource limits enforced while parsing and lowering a Lottie (Bodymovin JSON)
        /// document.
        ///
        /// Every limit protects against hostile, malformed, or pathologically nested JSON inputs.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct LottieLimits {
            $($(#[$m])* pub $f: $T,)*
        }

        impl Default for LottieLimits {
            fn default() -> Self {
                Self { $($f: $default,)* }
            }
        }
    };
}

limits! {
    /// Maximum raw input byte length (default `4 MiB`).
    max_bytes: usize = 4 * 1024 * 1024,
    /// Maximum JSON container nesting depth (default `64`).
    max_json_depth: usize = 64,
    /// Maximum total JSON values visited during deserialization (default `250_000`).
    max_json_values: usize = 250_000,
    /// Maximum logical canvas width or height in scene units (default `16_384.0`).
    max_dimension: f32 = 16_384.0,
    /// Maximum total layers lowered across the root composition and precomps (default `2_048`).
    max_layers: usize = 2_048,
    /// Maximum total shape items lowered across a document (default `4_096`).
    max_shapes: usize = 4_096,
    /// Maximum keyframes accepted in any single animated property track (default `4_096`).
    max_keyframes: usize = 4_096,
    /// Maximum total keyframes lowered across the entire document, including precomp reuse and
    /// repeater copies (default `65_536`).
    max_total_keyframes: usize = 65_536,
    /// Maximum Bézier vertices accepted in any single path keyframe (default `8_192`).
    max_vertices: usize = 8_192,
    /// Maximum total path vertices lowered across the entire document, including precomp reuse
    /// and repeater copies (default `131_072`).
    max_total_vertices: usize = 131_072,
    /// Maximum nested precomp expansion depth (default `16`).
    max_precomp_depth: usize = 16,
    /// Maximum copies expanded by a single repeater modifier (default `64`).
    max_repeater_copies: usize = 64,
    /// Maximum named markers parsed from the composition (default `512`).
    max_markers: usize = 512,
}

// Declares each `LottieError` variant with its docs next to its `Display` message.
macro_rules! lottie_error {
    ($(
        $(#[$m:meta])*
        $v:ident $(($b:ident: $t:ty))? $({ $($fld:ident: $ft:ty),* })? => $msg:literal;
    )*) => {
        /// Failure while parsing or lowering a Bodymovin / Lottie JSON document.
        #[derive(Clone, Debug, PartialEq)]
        pub enum LottieError {
            $($(#[$m])* $v $(($t))? $({ $($fld: $ft),* })?,)*
        }

        impl fmt::Display for LottieError {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$v $(($b))? $({ $($fld),* })? => write!(f, $msg),)*
                }
            }
        }
    };
}

lottie_error! {
    /// Input exceeded [`LottieLimits::max_bytes`].
    InputTooLarge { bytes: usize, max: usize } =>
        "lottie input too large ({bytes} bytes > max {max})";
    /// JSON nesting depth exceeded [`LottieLimits::max_json_depth`].
    JsonDepthExceeded { max: usize } => "lottie JSON nesting depth exceeded limit ({max})";
    /// Total JSON value count exceeded [`LottieLimits::max_json_values`].
    JsonNodeLimitExceeded { max: usize } => "lottie JSON value count exceeded limit ({max})";
    /// Syntactically invalid JSON.
    InvalidJson(msg: String) => "invalid lottie JSON: {msg}";
    /// Structurally invalid Lottie root or required field.
    InvalidDocument(msg: &'static str) => "invalid lottie document: {msg}";
    /// Canvas width or height was non-finite, `<= 0`, or exceeded [`LottieLimits::max_dimension`].
    DimensionOutOfBounds { width: f32, height: f32, max: f32 } =>
        "lottie dimensions {width}x{height} out of bounds (0 < dim <= {max})";
    /// Frame rate (`fr`) was missing, non-finite, `<= 0`, or unreasonably high (`> 1000`).
    InvalidFrameRate(fr: f64) => "invalid lottie frame rate: {fr}";
    /// Composition frame range (`ip`..`op`) was missing, non-finite, or `op < ip`.
    InvalidFrameRange { in_frame: f64, out_frame: f64 } =>
        "invalid lottie frame range: {in_frame}..{out_frame}";
    /// Total lowered layer count exceeded [`LottieLimits::max_layers`].
    LayerLimitExceeded { max: usize } => "lottie layer count exceeded limit ({max})";
    /// Total lowered shape count exceeded [`LottieLimits::max_shapes`].
    ShapeLimitExceeded { max: usize } => "lottie shape count exceeded limit ({max})";
    /// Animated property or document-wide keyframe count exceeded [`LottieLimits::max_keyframes`]
    /// or [`LottieLimits::max_total_keyframes`].
    KeyframeLimitExceeded { max: usize } => "lottie keyframe count exceeded limit ({max})";
    /// Path or document-wide vertex count exceeded [`LottieLimits::max_vertices`] or
    /// [`LottieLimits::max_total_vertices`].
    VertexLimitExceeded { max: usize } => "lottie path vertex count exceeded limit ({max})";
    /// Precomp expansion exceeded [`LottieLimits::max_precomp_depth`] or formed a cycle.
    PrecompDepthExceeded { max: usize } =>
        "lottie precomp nesting exceeded limit ({max}) or cycled";
    /// Malformed or unsupported `.lottie` ZIP archive structure, CRC, or compression.
    InvalidArchive(msg: String) => "invalid .lottie archive: {msg}";
    /// Archive entry or asset path attempted traversal (`..`, absolute path, symlink, etc.).
    ArchivePathTraversal(msg: String) => "unsafe .lottie path: {msg}";
    /// Archive entry count exceeded [`DotLottieLimits::max_entries`](super::DotLottieLimits::max_entries).
    ArchiveEntryLimitExceeded { count: usize, max: usize } =>
        ".lottie archive entry count ({count}) exceeded limit ({max})";
    /// Archive compressed or decompressed byte count exceeded configured limits.
    ArchiveSizeLimitExceeded { bytes: usize, max: usize } =>
        ".lottie archive size ({bytes} bytes) exceeded limit ({max})";
    /// Archive entry inflation ratio exceeded [`DotLottieLimits::max_compression_ratio`](super::DotLottieLimits::max_compression_ratio).
    ArchiveCompressionRatioExceeded { compressed: usize, decompressed: usize, max_ratio: usize } =>
        ".lottie entry inflation ratio ({decompressed}/{compressed}) exceeded max {max_ratio}x";
    /// Missing or invalid `manifest.json` inside a `.lottie` archive.
    InvalidManifest(msg: String) => "invalid .lottie manifest: {msg}";
    /// Requested animation id was not found in the `.lottie` archive.
    AnimationNotFound(id: String) => "animation `{id}` not found in .lottie archive";
    /// Embedded or inline image asset count or byte size exceeded configured limits.
    ImageAssetLimitExceeded { max: usize } => "lottie image asset exceeded limit ({max})";
    /// Filesystem or byte-source I/O failure while loading a Lottie file.
    Io(msg: String) => "lottie I/O error: {msg}";
    /// URL rejected by scheme, SSRF, host allowlist, or platform fetch policy.
    UrlRejected(msg: String) => "lottie URL rejected: {msg}";
    /// Async or background load was cancelled because all handles were dropped.
    Cancelled => "lottie load cancelled";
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
    /// Luma track matte mode (`tt = 3` / `4`) degraded on the shape backend.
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
    /// Merged multi-channel easing subdivision was capped by [`LottieLimits::max_keyframes`].
    EasingSubdivisionCapped,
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

// Generates `#[inline]` getters, each with its own docs: `const` by value, by reference, or derived.
macro_rules! getters {
    ($($(#[$m:meta])* $f:ident: $T:ty;)*) => {
        $($(#[$m])* #[inline] pub const fn $f(&self) -> $T { self.$f })*
    };
    (ref $($(#[$m:meta])* $f:ident: $T:ty;)*) => {
        $($(#[$m])* #[inline] pub fn $f(&self) -> &$T { &self.$f })*
    };
    (self as $s:ident; $($(#[$m:meta])* $f:ident: $T:ty = $e:expr;)*) => {
        $($(#[$m])* #[inline] pub fn $f(&self) -> $T { let $s = self; $e })*
    };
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

    getters! { ref
        /// Lowered retained [`VectorScene`].
        scene: Arc<VectorScene>;
        /// Named timeline markers defined in the composition.
        markers: [LottieMarker];
        /// Deduplicated diagnostics emitted while lowering unsupported features in this file.
        warnings: [LottieWarning];
        /// Raster image assets declared in the composition's `assets[]` array, including inline
        /// `data:` base64 images, `.lottie` archive images, and externally resolved assets.
        image_assets: [LottieImageAsset];
    }

    getters! {
        /// Authored frame rate (`fr`, frames per second, `> 0.0`).
        frame_rate: f64;
        /// First composition frame (`ip`).
        in_frame: f64;
        /// End composition frame (`op`, `>= in_frame`).
        out_frame: f64;
        /// Deterministic estimate of retained CPU memory bytes for bounded cache accounting.
        estimated_bytes: usize;
    }

    /// Consumes `self` and returns the lowered [`VectorScene`].
    #[inline]
    pub fn into_scene(self) -> Arc<VectorScene> {
        self.scene
    }

    getters! { self as s;
        /// Optional composition name (`nm`) from the Lottie file.
        name: Option<&str> = s.name.as_deref();
        /// Logical `[width, height]` canvas size of the composition.
        size: [f32; 2] = s.scene.view_box();
        /// Total frame span (`out_frame - in_frame`, `>= 0.0`).
        frame_count: f64 = (s.out_frame - s.in_frame).max(0.0);
        /// Total duration in seconds (`frame_count() / frame_rate()`).
        duration_secs: f64 = s.frame_count() / s.frame_rate;
    }

    /// Converts an authored composition frame into clamped scene seconds (`0.0..=duration_secs()`).
    #[inline]
    pub fn frame_to_secs(&self, frame: f64) -> f64 {
        if !frame.is_finite() {
            return 0.0;
        }
        ((frame.clamp(self.in_frame, self.out_frame) - self.in_frame) / self.frame_rate).max(0.0)
    }

    /// Converts scene seconds (`0.0..=duration_secs()`) into authored composition frame units.
    #[inline]
    pub fn secs_to_frame(&self, secs: f64) -> f64 {
        if !secs.is_finite() {
            return self.in_frame;
        }
        self.in_frame + secs.clamp(0.0, self.duration_secs()) * self.frame_rate
    }

    /// Looks up a named marker by exact name.
    pub fn marker(&self, name: &str) -> Option<&LottieMarker> {
        self.markers.iter().find(|m| m.name == name)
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
