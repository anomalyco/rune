//! Compatibility shim re-exporting [`rune_shell::native_view`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::native_view::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::cell::{Cell, RefCell};
#[cfg(test)]
#[allow(unused_imports)]
use std::fmt;
#[cfg(test)]
#[allow(unused_imports)]
use std::hash::{Hash, Hasher};
#[cfg(test)]
#[allow(unused_imports)]
use std::rc::{Rc, Weak};
#[cfg(test)]
#[allow(unused_imports)]
use self::focus::{FocusDir, FocusInbox, PlatformFocusEvent};
#[cfg(test)]
#[allow(unused_imports)]
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_os = "ios"))]
#[allow(unused_imports)]
use self::ios::Backend;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[allow(unused_imports)]
use self::linux::Backend;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[allow(unused_imports)]
use self::macos::Backend;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
#[allow(unused_imports)]
use self::web::Backend;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[allow(unused_imports)]
use self::windows::Backend;
#[cfg(test)]
#[cfg(any(not(feature = "desktop-shell"), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))))]
#[allow(unused_imports)]
use self::stub::Backend;
#[cfg(test)]
#[path = "focus_tests.rs"]
mod focus_tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
#[path = "macos_occlusion_tests.rs"]
mod macos_occlusion_tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
#[path = "macos_tests.rs"]
mod macos_tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", test))]
#[path = "occlusion_tests.rs"]
mod occlusion_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
#[doc(hidden)]
#[path = "."]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::linux::*;
    #[cfg(test)]
    #[path = "linux/plan_tests.rs"]
    mod plan_tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)]
#[path = "."]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::macos::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::ptr;
    #[allow(unused_imports)]
    use std::rc::{Rc, Weak};
    #[allow(unused_imports)]
    use rune_objc::app_kit::{NSView, NSWindowOrderingMode};
    #[allow(unused_imports)]
    use rune_objc::foundation::NSThread;
    #[allow(unused_imports)]
    use rune_objc::{AnyObject, Retained, msg_send, objc_bool};
    #[allow(unused_imports)]
    use crate::system_material::{PresentFlag, STATIC_SETTLE_FRAMES, material_sync_flag};
    #[allow(unused_imports)]
    use super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
    #[allow(unused_imports)]
    use super::{
        AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, NativeViewPlacement,
        dedup_last_indices, shown_matches_draws, upgrade_inner,
    };
    #[allow(unused_imports)]
    use self::views::{AUTORESIZE_WIDTH_HEIGHT, HostIvars, Transaction, alloc_host};
    #[allow(unused_imports)]
    use self::watch::{DispatchState, FirstResponderWatch};
    #[cfg(test)]
    #[path = "macos/hover_tests.rs"]
    mod hover_tests;
    #[cfg(test)]
    #[path = "macos/key_equiv_tests.rs"]
    mod key_equiv_tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, target_arch = "wasm32")))]
#[doc(hidden)]
#[path = "."]
pub mod web {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::web::*;
    #[cfg(test)]
    #[path = "web/plan_tests.rs"]
    mod plan_tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::windows::*;
    #[cfg(test)]
    #[path = "windows/plan_tests.rs"]
    mod plan_tests;
    #[cfg(test)]
    #[cfg(all(test, target_os = "windows"))]
    #[path = "windows/dcomp_tests.rs"]
    mod dcomp_tests;
    #[cfg(test)]
    #[cfg(all(test, target_os = "windows"))]
    #[path = "windows/tests.rs"]
    mod tests;
}
