#![forbid(unsafe_code)]

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)] pub mod bundle;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)] pub mod clip;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)] pub mod tape;

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub use bundle::Bundle;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub use clip::{Change, Clip, Shot};
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)] pub use tape::{Q, StableKey, quantize};

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct Rewind(pub std::convert::Infallible);
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
mod recorder;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub use recorder::Rewind;
