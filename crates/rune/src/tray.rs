//! Compatibility shim re-exporting [`rune_shell::tray`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::tray::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::path::PathBuf;
#[cfg(test)]
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[allow(unused_imports)]
use crate::Shortcut;
#[cfg(test)]
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
#[allow(unused_imports)]
use dbusmenu::{DBUSMENU_ROOT, DbusMenu, DbusMenuValue};
#[cfg(test)]
#[allow(unused_imports)]
use dbusmenu::dbusmenu_label;
#[cfg(test)]
#[cfg(all(test, feature = "png"))]
#[allow(unused_imports)]
use icon::MAX_PNG_SIDE;
#[cfg(test)]
#[allow(unused_imports)]
use icon::scaled_icon_size;
#[cfg(test)]
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
use icon::TrayBitmapRef;
#[cfg(test)]
#[cfg(any(target_os = "windows", test))]
#[allow(unused_imports)]
use icon::select_bitmap_for_size;
#[cfg(test)]
#[allow(unused_imports)]
use icon::validate_icon;
#[cfg(test)]
#[path = "tray/tests.rs"]
mod tests;
#[cfg(test)]
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)]
#[path = "tray"]
pub mod native {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::native::*;
    #[allow(unused_imports)]
    use super::{
        DBUSMENU_ROOT as ROOT, DbusMenu, DbusMenuValue, Handler, MAX_SUBMENU_DEPTH, TrayError,
        TrayEvent, TrayIcon, TrayItem, TraySpec,
        sni_state::{
            HostInput, HostState, SniModel, SniPixmaps, SniSignal, classify_watcher_owner_change,
        },
    };
    #[allow(unused_imports)]
    use crate::platform::portal;
    #[allow(unused_imports)]
    use rune_dbus::{
        CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MatchRule, MethodError,
        ObjectPath, PollSource, Signature, SubscriptionId, TryRecv, Value, VarDict, WakeSender,
        Wakeup, dbus_properties, poll_until, wake_channel,
    };
    #[allow(unused_imports)]
    use std::collections::HashSet;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, mpsc};
    #[allow(unused_imports)]
    use std::thread::JoinHandle;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(test)]
    #[path = "sni_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "tray"]
pub mod native {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::native::*;
    #[allow(unused_imports)]
    use std::cell::UnsafeCell;
    #[allow(unused_imports)]
    use std::ffi::c_void;
    #[allow(unused_imports)]
    use std::marker::{PhantomData, PhantomPinned};
    #[allow(unused_imports)]
    use std::sync::atomic::Ordering;
    #[allow(unused_imports)]
    use std::{
        cell::{Cell, RefCell},
        mem, ptr,
        rc::Rc,
        sync::{Arc, Mutex, OnceLock, atomic::AtomicU64},
    };
    #[allow(unused_imports)]
    use rune_objc::app_kit::{
        NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSMenu,
    };
    #[allow(unused_imports)]
    use rune_objc::foundation::NSThread;
    #[allow(unused_imports)]
    use rune_objc::runtime::objc_getProtocol;
    #[allow(unused_imports)]
    use rune_objc::{
        AnyObject, Class, Imp, ObjcObject, RefType, Retained, Sel, class, ivar_ptr_mut, msg_send,
        msg_send_super, register_once, sel,
    };
    #[allow(unused_imports)]
    use menu::make_image;
    #[allow(unused_imports)]
    use menu::{MenuTarget, build_menu, clear_menu_targets, populate_menu};
    #[allow(unused_imports)]
    use registry::{remove_all_on_main, remove_item};
    #[allow(unused_imports)]
    use registry::{ITEMS, LiveItem, apply_menu, live_entry, reapply_highlight, refresh_rect};
    #[allow(unused_imports)]
    use super::TrayError;
    #[allow(unused_imports)]
    use super::{Handler, MacClickAction, TrayEvent, TrayIcon, TrayItem, TraySpec, classify_mac_click};
    #[cfg(test)]
    #[path = "macos_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod menu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::tray::native::menu::*;
        #[allow(unused_imports)]
        use std::cell::UnsafeCell;
        #[allow(unused_imports)]
        use std::collections::HashSet;
        #[allow(unused_imports)]
        use std::ffi::c_void;
        #[allow(unused_imports)]
        use std::marker::{PhantomData, PhantomPinned};
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::{mem, ptr};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSDeviceRGBColorSpace, NSImage, NSMenu,
            NSMenuItem,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, Class, Imp, NSInteger, NSSize, NSString, ObjcObject, RefType, Retained, Sel,
            autoreleasepool, class, ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
        };
        #[allow(unused_imports)]
        use super::super::{
            Handler, MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayBitmapRef, TrayError, TrayEvent, TrayIcon,
            TrayItem, macos_resolved_point_size, premultiply_rgba,
        };
        #[allow(unused_imports)]
        use super::dispatch_event;
        #[allow(unused_imports)]
        use crate::Shortcut;
        #[cfg(test)]
        #[path = "macos_menu_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "tray"]
pub mod native {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::native::*;
    #[allow(unused_imports)]
    use super::{
        Handler, MAX_SUBMENU_DEPTH, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec,
        win32_state::{
            CallbackAction, FinishAction, IconState, MenuAnchor, MenuPhase, OpenAction, UpdateOp,
            Win32MenuEntry, classify_callback, icon_state_after_add, icon_state_after_update,
            is_taskbar_created, plan_win32_menu, resolve_anchor_point, retain_window_on_add_failure,
            update_op,
        },
    };
    #[allow(unused_imports)]
    use super::win32_state::picked_menu_item_id;
    #[allow(unused_imports)]
    use std::{
        cell::Cell,
        ptr,
        sync::{Arc, Mutex, mpsc},
        thread::JoinHandle,
    };
    #[allow(unused_imports)]
    use rune_win32::Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    };
    #[cfg(test)]
    #[path = "win32_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
#[doc(hidden)]
#[path = "tray"]
pub mod dbusmenu {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::dbusmenu::*;
    #[allow(unused_imports)]
    use rune_core::fx::{FxHashMap, FxHashSet};
    #[allow(unused_imports)]
    use super::{MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem};
    #[allow(unused_imports)]
    use crate::{PhysicalKeyCode, Shortcut};
    #[cfg(test)]
    #[path = "dbusmenu_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
#[doc(hidden)]
#[path = "tray"]
pub mod sni_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::sni_state::*;
    #[allow(unused_imports)]
    use super::{DbusMenu, TrayItem, primary_click_opens_menu};
    #[cfg(test)]
    #[path = "sni_state_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(target_os = "windows", test))]
#[doc(hidden)]
#[path = "tray"]
pub mod win32_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::win32_state::*;
    #[allow(unused_imports)]
    use super::{
        MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem, win32_menu_label,
        win32_menu_label_with_shortcut,
    };
    #[cfg(test)]
    #[path = "win32_state_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(target_os = "macos", test))]
#[doc(hidden)]
#[path = "tray"]
pub mod file_drop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::file_drop::*;
    #[allow(unused_imports)]
    use std::{collections::HashSet, path::PathBuf};
    #[allow(unused_imports)]
    use super::TrayEvent;
    #[cfg(test)]
    #[path = "file_drop_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(target_os = "macos", test))]
#[doc(hidden)]
#[path = "tray"]
pub mod macos_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::macos_state::*;
    #[cfg(test)]
    #[path = "macos_state_tests.rs"]
    mod tests;
}
