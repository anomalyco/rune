#[cfg(test)]
#[allow(unused_imports)]
use crate::*;
pub use rune_el::input::key_diagnostics::*;
#[cfg(test)]
#[path = "key_diagnostics_tests.rs"]
mod runtime_tests;
#[cfg(test)]
#[path = "key_diagnostics_unit_tests.rs"]
mod tests;
