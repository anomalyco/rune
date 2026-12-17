//! Forwarding shim keeping `crate::system::shared_fonts` intact while the implementation lives
//! in [`crate::fonts::shared_fonts`]. Kept until `rune-core`'s `wasm_target_tests`
//! entry (`src/system/shared_fonts.rs`) is updated to `src/fonts/shared_fonts.rs`.

pub(crate) use crate::fonts::shared_fonts::{SharedCollectionState, SharedDefaultFonts};
