// Split `window::chrome` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::chrome::*;
#[allow(unused_imports)]
use winit::dpi::{LogicalSize, PhysicalSize};
#[allow(unused_imports)]
use winit::window::Window;
#[allow(unused_imports)]
use crate::runtime::RuntimeCore;
#[allow(unused_imports)]
use crate::app::Chrome;
#[allow(unused_imports)]
use crate::window::surface::Win;
#[path = "../../src/window/chrome/tests.rs"]
mod tests;
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "../../src/window"]
pub mod float_on_open {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::float_on_open::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use winit::dpi::{LogicalSize, PhysicalSize, Size};
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[allow(unused_imports)]
    use winit::window::Window;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use winit::window::WindowAttributes;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::windows::WindowOptions;
    #[path = "chrome/float_on_open_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod full_screen {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::full_screen::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "chrome/full_screen_tests.rs"]
    mod tests;
}
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "../../src/window"]
pub mod linux_wm_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::linux_wm_state::*;
    #[allow(unused_imports)]
    use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
    #[path = "chrome/linux_wm_state_tests.rs"]
    mod tests;
}
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "../../src/window"]
pub mod mac {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::mac::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::ffi::{CStr, c_void};
    #[allow(unused_imports)]
    use std::ptr::NonNull;
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[allow(unused_imports)]
    use rune_objc::app_kit::{NSApplication, NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
    #[allow(unused_imports)]
    use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread, NSUserDefaults};
    #[allow(unused_imports)]
    use rune_objc::{
        AnyObject, BOOL, CGFloat, Class, ClassBuilder, Imp, NSRect, NSString, ObjcObject, RcBlock,
        Retained, Sel, Weak, autoreleasepool, class, from_objc_bool, lookup_class, msg_send, sel,
    };
    #[allow(unused_imports)]
    use winit::platform::macos::WindowExtMacOS;
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use crate::platform::macos::{content_view, is_panel, is_panel_object, ns_window};
    #[allow(unsafe_code)]
    #[path = "chrome/mac_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "../../src/window"]
pub mod platform_sync {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::platform_sync::*;
    #[allow(unused_imports)]
    use crate::input::host_events;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::window::surface::Win;
    #[path = "chrome/platform_sync_tests.rs"]
    mod tests;
}
