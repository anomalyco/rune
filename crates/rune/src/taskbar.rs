//! Compatibility shim re-exporting [`rune_shell::taskbar`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::taskbar::*;
#[cfg(test)]
#[cfg(any(test, target_os = "linux"))]
#[doc(hidden)]
#[path = "taskbar"]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::linux::*;
    #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
    #[allow(unused_imports)]
    use std::collections::{BTreeSet, HashMap};
    #[allow(unused_imports)]
    use crate::taskbar::Taskbar;
    #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
    #[allow(unused_imports)]
    use crate::taskbar::TaskbarProgress;
    #[cfg(test)]
    #[path = "linux_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "taskbar"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::macos::*;
    #[allow(unused_imports)]
    use std::collections::HashMap;
    #[allow(unused_imports)]
    use crate::taskbar::AppBadge;
    #[cfg(test)]
    #[path = "macos_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "taskbar"]
pub mod web {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::web::*;
    #[allow(unused_imports)]
    use crate::taskbar::{AppBadge, AppBadgeError};
    #[cfg(test)]
    #[path = "web_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, target_os = "windows"))]
#[doc(hidden)]
#[path = "taskbar"]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::windows::*;
    #[cfg(test)]
    #[path = "windows_tests.rs"]
    mod tests;
}
