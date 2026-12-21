// Split `popup_menu` facade module mounted by `shell_desktop.rs`.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::popup_menu::*;
#[allow(unused_imports)]
use std::cell::RefCell;
#[allow(unused_imports)]
use std::rc::Rc;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::sync::Arc;
#[allow(unused_imports)]
use rune_json::json;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::Window;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::Waker;
#[allow(unused_imports)]
use crate::{PointerPress, Runtime, Shortcut, Tx};
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[allow(unused_imports)]
use macos as host;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[allow(unused_imports)]
use win32 as host;
#[path = "../../src/popup_menu/tests.rs"]
mod tests;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)]
#[path = "../../src/popup_menu"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup_menu::macos::*;
    #[allow(unused_imports)]
    use std::{
        cell::{Cell, RefCell, UnsafeCell},
        ffi::c_void,
        marker::{PhantomData, PhantomPinned},
        mem,
        ptr::{self, NonNull},
        rc::Rc,
        sync::{Arc, OnceLock},
    };
    #[allow(unused_imports)]
    use rune_objc::app_kit::{
        NSApplication, NSEvent, NSEventMask, NSEventType, NSMenu, NSMenuItem, NSView,
    };
    #[allow(unused_imports)]
    use rune_objc::cf::kCFRunLoopDefaultMode;
    #[allow(unused_imports)]
    use rune_objc::foundation::{NSProcessInfo, NSThread};
    #[allow(unused_imports)]
    use rune_objc::{
        AnyObject, BOOL, Class, Imp, NSInteger, NSPoint, NSSize, NSString, ObjcObject, RcBlock,
        RefType, Retained, Sel, class, from_objc_bool, ivar_ptr_mut, lookup_class, msg_send,
        msg_send_super, register_once, sel,
    };
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use super::{PopupEntry, PopupMenu, Session, Show};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[path = "macos_tests.rs"]
    mod tests;
}
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[doc(hidden)]
#[path = "../../src/popup_menu"]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup_menu::win32::*;
    #[allow(unused_imports)]
    use std::{rc::Rc, sync::Arc};
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{HWND, POINT, RECT};
    #[allow(unused_imports)]
    use rune_win32::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, EndMenu, GetClientRect, GetCursorPos, GetForegroundWindow,
        IsWindow, IsWindowVisible, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW,
        SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS, TrackPopupMenuEx,
        WM_NULL, WindowFromPoint,
    };
    #[allow(unused_imports)]
    use winit::platform::windows::WindowExtWindows;
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use super::{PopupEntry, PopupMenu, Session, Show};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use crate::platform::win32::frame::menu::turn;
    #[allow(unused_imports)]
    use crate::platform::win32::frame::menu::{enter_menu_loop, set_turn_waker};
    #[path = "win32_tests.rs"]
    mod tests;
}
