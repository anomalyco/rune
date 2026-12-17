//! Compatibility shim re-exporting [`rune_host::present`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::present::*;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::present as scroll_chrome;
#[cfg(test)]
#[path = "blocker_regression_tests.rs"]
mod blocker_regression_tests;
#[cfg(test)]
#[path = "host_wiring_tests.rs"]
mod host_wiring_tests;
#[cfg(test)]
#[path = "idle_fast_paths_tests.rs"]
mod idle_fast_paths_tests;
#[cfg(test)]
#[path = "pose_gpu_tests.rs"]
mod pose_gpu_tests;
#[cfg(test)]
#[path = "stall_check_tests.rs"]
mod stall_check_tests;
