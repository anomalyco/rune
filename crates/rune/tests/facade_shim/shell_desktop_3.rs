// Split facade chunk 3 included by `shell_desktop.rs`.

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/popup_menu"]
pub mod popup_menu {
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
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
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
    #[path = "."]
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
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/taskbar"]
pub mod taskbar {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::taskbar::*;
    #[cfg(any(test, target_os = "linux"))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "linux_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::macos::*;
        #[allow(unused_imports)]
        use std::collections::HashMap;
        #[allow(unused_imports)]
        use crate::taskbar::AppBadge;
        #[path = "macos_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod web {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::web::*;
        #[allow(unused_imports)]
        use crate::taskbar::{AppBadge, AppBadgeError};
        #[path = "web_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, target_os = "windows"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::taskbar::windows::*;
        #[path = "windows_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod open_path {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::open_path::*;
    #[allow(unused_imports)]
    use std::ffi::OsStr;
    #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
    #[allow(unused_imports)]
    use std::ffi::OsString;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    #[allow(unused_imports)]
    use freedesktop::{dispatch_native, dispatch_open_with_native};
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::{dispatch_native, dispatch_open_with_native};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows_shell::{dispatch_native, dispatch_open_with_native};
    #[cfg(all(test, target_os = "macos"))]
    #[allow(unused_imports)]
    use macos::build_macos_file_url;
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use windows_shell::build_shell_execute_info;
    #[allow(unused_imports)]
    use rune_el::open_path::check_for_platform;
    #[allow(unused_imports)]
    use rune_el::open_path::{
        OpenWithCall, QUICK_LOOK_SUPPORTED_PLATFORM, SUPPORTED_PLATFORM, check_quick_look_path,
        make_open_with_request, make_request, make_trash_paths, open_with_callback,
        validate_open_with_request,
    };
    #[path = "open_path_tests.rs"]
    mod tests;
    #[path = "quick_look_tests.rs"]
    mod quick_look_tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/desktop_pointer"]
pub mod desktop_pointer {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::desktop_pointer::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use crate::PointerButton;
    #[cfg(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    #[allow(unused_imports)]
    use hub::{DispatchMode, Hub, PointerBackend, SampleSink};
    #[allow(unused_imports)]
    use hub::{SampleRing, StampedEvent};
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/spotlight"]
pub mod spotlight {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::spotlight::*;
    #[allow(unused_imports)]
    use std::time::{SystemTime, UNIX_EPOCH};
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/login_item"]
pub mod login_item {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::login_item::*;
    #[allow(unused_imports)]
    use std::collections::BTreeMap;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/clipboard"]
pub mod clipboard {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::clipboard::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Once, mpsc};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(any(test, target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::Runtime;
    #[allow(unused_imports)]
    use crate::Waker;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use rune_core::time::Instant;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use rune_core::zeroize::Zeroizing;
    #[path = "offer_tests.rs"]
    mod offer_tests;
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod watch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::clipboard::watch::*;
        #[path = "watch_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/power"]
pub mod power {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::power::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/print"]
pub mod print {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::print::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use crate::Pixels;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[cfg(target_arch = "wasm32")]
    #[allow(unused_imports)]
    use web::live as system;
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/message_dialog"]
pub mod message_dialog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::message_dialog::*;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos::live as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows::live as system;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux::live as system;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/handoff"]
pub mod handoff {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::handoff::*;
    #[allow(unused_imports)]
    use std::path::Path;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/drag_out"]
pub mod drag_out {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::drag_out::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[path = "tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod look_up {
    #[allow(unused_imports)]
    pub use rune_el::look_up::{LookUpAnchor, LookUpRequest};
    #[allow(unused_imports)]
    pub(crate) use rune_el::look_up::MAX_LOOK_UP_BYTES;
    #[allow(unused_imports)]
    pub(crate) use rune_el::look_up::{PendingLookUp, macos_placement, sanitize_term};
    #[path = "look_up_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod session_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::session_lock::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[path = "session_lock_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod haptics {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::haptics::*;
    #[path = "haptics_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod web_image {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::web_image::*;
    #[cfg(any(test, target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use rune_json::{Value, json};
    #[path = "web_image_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/share"]
pub mod share {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::share::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[doc(hidden)]
    #[path = "."]
    pub mod incoming {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::share::incoming::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use crate::app::App;
        #[allow(unused_imports)]
        use crate::open_url::incoming::{Glue, Inbox, Listening};
        #[path = "incoming_tests.rs"]
        mod tests;
    }
}
