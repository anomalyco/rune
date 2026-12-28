// Split `native_view` facade module mounted by `shell_desktop.rs`.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::native_view::*;
#[allow(unused_imports)]
use std::cell::{Cell, RefCell};
#[allow(unused_imports)]
use std::fmt;
#[allow(unused_imports)]
use std::hash::{Hash, Hasher};
#[allow(unused_imports)]
use std::rc::{Rc, Weak};
#[allow(unused_imports)]
use self::focus::{FocusDir, FocusInbox, PlatformFocusEvent};
#[allow(unused_imports)]
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
#[cfg(all(feature = "desktop-shell", target_os = "ios"))]
#[allow(unused_imports)]
use self::ios::Backend;
#[cfg(all(feature = "desktop-shell", unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[allow(unused_imports)]
use self::linux::Backend;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[allow(unused_imports)]
use self::macos::Backend;
#[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
#[allow(unused_imports)]
use self::web::Backend;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[allow(unused_imports)]
use self::windows::Backend;
#[cfg(any(not(feature = "desktop-shell"), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))))]
#[allow(unused_imports)]
use self::stub::Backend;
#[path = "../../src/native_view/focus_tests.rs"]
mod focus_tests;
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
#[path = "../../src/native_view/macos_occlusion_tests.rs"]
mod macos_occlusion_tests;
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
#[path = "../../src/native_view/macos_tests.rs"]
mod macos_tests;
#[cfg(all(feature = "desktop-shell", test))]
#[path = "../../src/native_view/occlusion_tests.rs"]
mod occlusion_tests;
#[path = "../../src/native_view/tests.rs"]
mod tests;
#[cfg(all(feature = "desktop-shell", any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
#[doc(hidden)]
#[path = "../../src/native_view"]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::linux::*;
    #[path = "linux/plan_tests.rs"]
    mod plan_tests;
    #[path = "linux/wayland_under_tests.rs"]
    mod wayland_under_tests;
}
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)]
#[path = "../../src/native_view"]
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
    #[path = "macos/hover_tests.rs"]
    mod hover_tests;
    #[path = "macos/key_equiv_tests.rs"]
    mod key_equiv_tests;
}
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
#[doc(hidden)]
#[path = "../../src/native_view"]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::windows::*;
    #[path = "windows/plan_tests.rs"]
    mod plan_tests;
    #[cfg(all(test, target_os = "windows"))]
    #[path = "windows/dcomp_tests.rs"]
    mod dcomp_tests;
    #[cfg(all(test, target_os = "windows"))]
    #[path = "windows/tests.rs"]
    mod tests;
}
