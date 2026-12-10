//! Pure-Rust Bodymovin / Lottie JSON importer and playback controller built on
//! [`VectorScene`](super::VectorScene) and [`VectorPlayer`](super::VectorPlayer).
//!
//! Lowering Lottie compositions directly into retained [`VectorScene`] graphs preserves
//! resolution-independent GPU rendering on native and `wasm32`, flat-hold idle sleep,
//! deterministic headless stepping, and strict bounded parse limits against hostile JSON.

mod anim;
mod compose;
mod control;
#[doc(hidden)]
pub mod deflate;
mod dotlottie;
mod limits;
mod lower;
mod parse;
mod player;
mod shapes;
mod zip;

pub use control::LottieControl;
pub use dotlottie::{
    DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest,
    DotLottieVersion, LottieImageAsset, is_dotlottie_bytes,
};
pub use limits::{
    LottieAnimation, LottieError, LottieLimits, LottieMarker, LottieWarning, LottieWarningKind,
};
pub use player::{LottiePlayer, LottieStep};

#[cfg(test)]
#[path = "lottie/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lottie/dotlottie_tests.rs"]
mod dotlottie_tests;

#[cfg(test)]
#[path = "lottie/deflate_tests.rs"]
mod deflate_tests;

#[cfg(test)]
#[path = "lottie/budget_tests.rs"]
mod budget_tests;
