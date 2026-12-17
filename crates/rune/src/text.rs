//! Compatibility shim re-exporting [`rune_host::text`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::text::*;
#[cfg(test)]
#[path = "text/measurer_tests.rs"]
mod measurer_tests;
#[cfg(test)]
#[path = "text/runtime_tests.rs"]
mod runtime_tests;
#[cfg(test)]
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "text-compare")))]
#[doc(hidden)]
#[path = "text"]
pub mod pixel_compare {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::text::pixel_compare::*;
    #[allow(unused_imports)]
    use std::fmt::Write as _;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use crate::text::PositionedItem;
    #[allow(unused_imports)]
    use crate::color::{hex, srgb_encode};
    #[allow(unused_imports)]
    use crate::render::{Gpu, NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
    #[allow(unused_imports)]
    use crate::text::{FontSmoothing, GlyphQuad, TextSystem};
    #[allow(unused_imports)]
    use crate::tok::{Family, TextStyle};
    #[cfg(all(test, target_os = "macos"))]
    #[path = "pixel_compare_tests.rs"]
    mod tests;
}
