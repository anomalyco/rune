pub use rune_el::look_up::{LookUpAnchor, LookUpRequest};
pub(crate) use rune_el::look_up::{MAX_LOOK_UP_BYTES, PendingLookUp, macos_placement, sanitize_term};

#[cfg(test)]
#[path = "look_up_tests.rs"]
mod tests;