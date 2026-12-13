//! Cached, off-UI-thread loading for Lottie (`.json`) and dotLottie (`.lottie` ZIP v1/v2)
//! animations from bytes, embedded assets, files, and URLs.
//!
//! Mirrors [`ImageCache`](crate::ImageCache)'s non-blocking handle and `Weak` + `Waker`
//! architecture while adding bounded LRU retention, embedded/external raster image decoding
//! through [`ImageCache`](crate::ImageCache), and strict ZIP-bomb and SSRF URL security guards.

mod cache;
mod config;
mod handle;
mod key;
mod url;
mod worker;

pub use cache::LottieCache;
pub use config::{LottieCacheConfig, LottieCacheStats};
pub use handle::{Lottie, LottieId, LottieStatus};
pub use url::LottieUrlPolicy;

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[path = "lottie/tests.rs"]
mod tests;
