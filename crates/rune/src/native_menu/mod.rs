//! Compatibility shim re-exporting [`rune_shell::native_menu`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::native_menu::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[allow(unused_imports)]
use crate::App;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test))]
#[allow(unused_imports)]
use crate::AppHandle;
#[cfg(test)]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
use crate::app::Shared;
#[cfg(test)]
#[cfg(any(feature = "devtools", test))]
#[allow(unused_imports)]
use crate::Shortcut;
#[cfg(test)]
#[allow(unused_imports)]
use crate::Tx;
#[cfg(test)]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
use stubs::guard;
#[cfg(test)]
#[allow(unused_imports)]
use hub::{HubCore, MenusHubExt, Presence, enqueue_core, validate};
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[allow(unused_imports)]
use guard::{bar_state, ensure_default_menu};
#[cfg(test)]
#[path = "erased_tests.rs"]
mod erased_tests;
#[cfg(test)]
#[path = "fallback_tests.rs"]
mod fallback_tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test))]
#[path = "key_equivalent_tests.rs"]
mod key_equivalent_tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test))]
#[path = "tests.rs"]
#[allow(unsafe_code)]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod about_panel {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::about_panel::*;
    #[cfg(test)]
    #[path = "about_panel_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod edit_actions {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::edit_actions::*;
    #[allow(unused_imports)]
    use super::MenuItem;
    #[allow(unused_imports)]
    use crate::{TextSubstitutions, Tx};
    #[cfg(test)]
    #[path = "edit_actions_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, target_os = "ios")))]
#[doc(hidden)]
#[path = "."]
pub mod ios {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::ios::*;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use super::{Description, EntryKind, Location};
    #[cfg(target_os = "ios")]
    #[allow(unused_imports)]
    use super::MenuError;
    #[allow(unused_imports)]
    use crate::{PhysicalKeyCode, Shortcut};
    #[cfg(test)]
    #[path = "ios_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "linux", feature = "dbus"))))]
#[doc(hidden)]
#[path = "."]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::linux::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use super::plan::{AcceleratorEntry, chars_match_ci, group_named_menus, order_entries};
    #[allow(unused_imports)]
    use super::{Description, EntryKind};
    #[allow(unused_imports)]
    use crate::Shortcut;
    #[cfg(test)]
    #[path = "linux_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::win32::*;
    #[allow(unused_imports)]
    use super::plan::{chars_match_ci, group_named_menus, order_entries};
    #[allow(unused_imports)]
    use super::{Description, EntryKind};
    #[allow(unused_imports)]
    use crate::Shortcut;
    #[cfg(test)]
    #[path = "win32_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
