// Split `native_menu` facade module mounted by `shell_desktop.rs`.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::native_menu::*;
#[allow(unused_imports)]
use std::sync::Arc;
#[allow(unused_imports)]
use crate::App;
#[cfg(all(feature = "desktop-shell", test))]
#[allow(unused_imports)]
use crate::AppHandle;
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
use crate::app::Shared;
#[cfg(any(feature = "devtools", test))]
#[allow(unused_imports)]
use crate::Shortcut;
#[allow(unused_imports)]
use crate::Tx;
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
use stubs::guard;
#[allow(unused_imports)]
use hub::{HubCore, MenusHubExt, Presence, enqueue_core, validate};
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[allow(unused_imports)]
use guard::{bar_state, ensure_default_menu};
#[path = "../../src/native_menu/erased_tests.rs"]
mod erased_tests;
#[path = "../../src/native_menu/fallback_tests.rs"]
mod fallback_tests;
#[cfg(all(feature = "desktop-shell", test))]
#[path = "../../src/native_menu/key_equivalent_tests.rs"]
mod key_equivalent_tests;
#[cfg(all(feature = "desktop-shell", test))]
#[allow(unsafe_code)]
#[path = "../../src/native_menu/tests.rs"]
mod tests;
#[cfg(all(feature = "desktop-shell", test))]
#[path = "../../src/native_menu/peer_tests.rs"]
mod peer_tests;
#[doc(hidden)]
#[path = "../../src/native_menu"]
pub mod about_panel {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::about_panel::*;
    #[allow(unsafe_code)]
    #[path = "about_panel_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/native_menu"]
pub mod edit_actions {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::edit_actions::*;
    #[allow(unused_imports)]
    use super::MenuItem;
    #[allow(unused_imports)]
    use crate::{TextSubstitutions, Tx};
    #[path = "edit_actions_tests.rs"]
    mod tests;
}
#[cfg(all(feature = "desktop-shell", any(test, target_os = "ios")))]
#[doc(hidden)]
#[path = "../../src/native_menu"]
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
    #[path = "ios_tests.rs"]
    mod tests;
}
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "linux", feature = "dbus"))))]
#[doc(hidden)]
#[path = "../../src/native_menu"]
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
    #[path = "linux_tests.rs"]
    mod tests;
}
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
#[doc(hidden)]
#[path = "../../src/native_menu"]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::win32::*;
    #[allow(unused_imports)]
    use super::plan::{chars_match_ci, group_named_menus, order_entries};
    #[allow(unused_imports)]
    use super::{Description, EntryKind};
    #[allow(unused_imports)]
    use crate::Shortcut;
    #[allow(unsafe_code)]
    #[path = "win32_tests.rs"]
    mod tests;
}
