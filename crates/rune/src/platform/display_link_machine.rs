//! Re-exports pure macOS display-link pacing state machines from `rune-present`.

pub(crate) use rune_present::pacing::display_link::*;

#[cfg(test)]
#[path = "display_link_machine_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "display_link_power_tests.rs"]
mod power_tests;
