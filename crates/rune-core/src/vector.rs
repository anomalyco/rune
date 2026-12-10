//! Retained, renderer-agnostic animated vector graphics beyond icons.
//!
//! Provides a Rust-native scene graph ([`VectorScene`], [`VectorGroup`], [`VectorShape`]) with
//! hierarchical 2D transforms ([`Transform2D`], [`Affine2`]) and opacity, multicolour solid and
//! gradient fills ([`VectorFill`], [`VectorPaint`]), stroked outlines with independent wrapping
//! trim paths ([`VectorStroke`], [`trim_path`]), arc-length-aligned path morphing ([`MorphPath`],
//! [`morph_paths`]), and timed keyframe tracks ([`Track`], [`TrackKey`], [`TrackEasing`],
//! [`VectorLerp`]) supporting linear, CSS [`Easing`](rune_motion::Easing), closed-form
//! [`Spring`](rune_motion::Spring), and stepped holds.
//!
//! [`VectorSink`] decouples scene evaluation from any rendering backend; [`ShapeSink`] lowers
//! directly onto Rune's resolution-independent GPU uber-quad [`Shape`](crate::shape::Shape)
//! pipeline. [`VectorPlayer`] reuses [`AnimPlayback`](rune_motion::AnimPlayback),
//! [`AnimRate`](rune_motion::AnimRate), and [`PlaybackClock`](rune_motion::PlaybackClock) for
//! shared interactive playback, live progress scrubbing, sampling frequency caps, reduced-motion
//! semantics, visibility gating, and flat-hold idle sleep.

mod clip;
mod item;
pub mod lottie;
mod morph;
mod player;
mod scene;
mod sink;
mod style;
mod track;
mod transform;

pub use item::{VectorGeometry, VectorShape};
pub use lottie::{
    DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest,
    DotLottieVersion, LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits,
    LottieMarker, LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, is_dotlottie_bytes,
};
pub use morph::{
    MorphPath, circle_path, ellipse_path, morph_paths, regular_polygon_path, rounded_rect_path,
    star_path, transform_path, trim_path,
};
pub use player::{VectorPlayer, VectorStep};
pub use scene::{
    MAX_GROUP_DEPTH, VectorClip, VectorFit, VectorGroup, VectorMatte, VectorNode, VectorScene,
};
pub use sink::{ResolvedPaint, ShapeSink, VectorMatteMode, VectorSink};
pub use style::{VectorFill, VectorPaint, VectorStroke};
pub use track::{Track, TrackActivity, TrackEasing, TrackKey, VectorLerp};
pub use transform::{Affine2, Transform2D};

#[cfg(test)]
#[path = "vector/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "vector/player_tests.rs"]
mod player_tests;