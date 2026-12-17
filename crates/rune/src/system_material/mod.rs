//! Compatibility shim re-exporting [`rune_shell::system_material`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::system_material::*;
#[cfg(test)]
#[allow(unused_imports)]
use rune_motion::NodeId;
#[cfg(test)]
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
#[path = "cpu_tests.rs"]
#[allow(unsafe_code)]
mod cpu_tests;
#[cfg(test)]
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
#[path = "params_tests.rs"]
#[allow(unsafe_code)]
mod params_tests;
#[cfg(test)]
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "windows", feature = "windows-system-material"))))]
#[doc(hidden)]
#[path = "."]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::system_material::windows::*;
    #[allow(unused_imports)]
    use super::{MAX_NATIVE_MATERIALS_CAP, MaterialDraw, MaterialParams, Mode, SystemMaterial};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "windows/acrylic_tests.rs"]
    mod acrylic_tests;
    #[cfg(test)]
    #[path = "windows/probe_tests.rs"]
    mod probe_tests;
    #[cfg(test)]
    #[path = "windows/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod policy {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::system_material::windows::policy::*;
        #[cfg(test)]
        #[path = "windows/policy_tests.rs"]
        mod tests;
    }
}
