//! Pure-Rust Bodymovin / Lottie JSON importer and playback controller built on
//! [`VectorScene`](super::VectorScene) and [`VectorPlayer`](super::VectorPlayer).
//!
//! Lowering Lottie compositions directly into retained [`VectorScene`] graphs preserves
//! resolution-independent GPU rendering on native and `wasm32`, flat-hold idle sleep,
//! deterministic headless stepping, and strict bounded parse limits against hostile JSON.
//!
//! Supported layer effects (`ef`): Fill (`21`), Drop Shadow (`25`), Set Matte (`28`), Gaussian
//! Blur (`29`), and Transform (`35`). Pixel-shader-only effects (Tint `20`, Stroke `22`, Tritone
//! `23`, Levels `24`), luma track mattes (`tt: 3`/`4`), text layers (`ty: 5`), and JavaScript
//! expressions (`x`) are unsupported and record a deduplicated [`LottieWarning`].

#[cfg(feature = "json")]
mod anim;
#[cfg(feature = "json")]
mod compose;
mod control;
#[doc(hidden)]
pub mod deflate;
mod dotlottie;
mod limits;
#[cfg(feature = "json")]
mod lower;
#[cfg(not(feature = "json"))]
mod lower {
    use std::sync::Arc;

    use super::dotlottie::LottieImageAsset;
    use super::limits::{LottieAnimation, LottieError, LottieLimits};

    pub(super) fn parse_lottie_slice(
        _bytes: &[u8],
        _limits: &LottieLimits,
    ) -> Result<LottieAnimation, LottieError> {
        Err(LottieError::InvalidJson(
            "Lottie JSON parsing requires the `json` feature".into(),
        ))
    }

    pub(super) fn parse_lottie_slice_with_resolver<F>(
        _bytes: &[u8],
        _limits: &LottieLimits,
        _max_assets: usize,
        _max_image_bytes: usize,
        _max_total_image_bytes: usize,
        _resolver: F,
    ) -> Result<LottieAnimation, LottieError>
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
    {
        Err(LottieError::InvalidJson(
            "Lottie JSON parsing requires the `json` feature".into(),
        ))
    }
}
#[cfg(feature = "json")]
mod parse;
mod player;
#[cfg(feature = "json")]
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

#[cfg(all(test, feature = "json"))]
#[path = "lottie/tests.rs"]
mod tests;

#[cfg(all(test, feature = "json"))]
#[path = "lottie/dotlottie_tests.rs"]
mod dotlottie_tests;

#[cfg(all(test, feature = "json"))]
#[path = "lottie/deflate_tests.rs"]
mod deflate_tests;

#[cfg(all(test, feature = "json"))]
#[path = "lottie/budget_tests.rs"]
mod budget_tests;

#[cfg(all(test, feature = "json"))]
#[path = "lottie/parity_tests.rs"]
mod parity_tests;

#[cfg(all(test, feature = "json"))]
#[path = "lottie/parity2_tests.rs"]
mod parity2_tests;
