//! Compatibility shim re-exporting [`rune_host::a11y_host`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::a11y_host::*;
#[cfg(test)]
#[path = "unix_tests.rs"]
mod unix_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "a11y-tree"))]
#[path = "worker_tests.rs"]
mod worker_tests;
#[cfg(test)]
#[cfg(any(all(feature = "accessibility", target_os = "macos"), test))]
#[doc(hidden)]
#[path = "."]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::a11y_host::macos::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::a11y_host::macos::state::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, Weak};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::a11y::{Inbox, Shared};
        #[cfg(test)]
        #[path = "macos/state_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(feature = "accessibility", target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod app {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::a11y_host::macos::app::*;
        #[allow(unused_imports)]
        use std::collections::HashSet;
        #[allow(unused_imports)]
        use std::ffi::{CStr, c_char, c_void};
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSApplication;
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSArray, NSNumber, NSThread};
        #[allow(unused_imports)]
        use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, Class, Imp, NO, NSString, RcBlock, Sel, YES, autoreleasepool, class,
            from_objc_bool, lookup_class, msg_send, msg_send_super, sel,
        };
        #[allow(unused_imports)]
        use crate::a11y::Shared;
        #[allow(unused_imports)]
        use super::state::{AppAxAttr, AppAxRegistry, WindowRegistration};
        #[cfg(test)]
        #[path = "macos/app_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(feature = "accessibility", target_os = "windows"))]
#[doc(hidden)]
#[path = "."]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::a11y_host::windows::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_a11y::windows::{HWND, LRESULT};
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_GETOBJECT,
        WM_KILLFOCUS, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
    };
    #[allow(unused_imports)]
    use winit::platform::windows::{
        Win32A11yHook, Win32HookOutcome, WindowExtWindows, set_hwnd_a11y_hook,
    };
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::a11y::{Actions, Activation, Inbox};
    #[cfg(test)]
    #[path = "windows_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "windows_pacing_tests.rs"]
    mod pacing_tests;
}
