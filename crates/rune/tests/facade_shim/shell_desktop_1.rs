// Split facade chunk 1 included by `shell_desktop.rs`.

#[path = "../src/labels_tests.rs"]
mod labels_tests;
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/popup"]
pub mod popup {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::*;
    #[path = "popup_tests.rs"]
    mod tests;
    #[cfg(any(test, target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod mac_keyboard {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::mac_keyboard::*;
        #[allow(unused_imports)]
        use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};
        #[allow(unused_imports)]
        use super::types::PopupId;
        #[path = "mac_keyboard_tests.rs"]
        mod tests;
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::macos::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod geometry {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::macos::geometry::*;
            #[allow(unused_imports)]
            use crate::input::host_events::{CompactOptF32, WheelInput};
            #[allow(unused_imports)]
            use crate::popup::{
                PopupAnchorRect, PopupPlacement, sanitize_scale_factor, sanitize_shadow_insets,
            };
            #[allow(unused_imports)]
            use crate::{GesturePhase, Mods};
            #[path = "macos/geometry_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod lifecycle {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::macos::lifecycle::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup::sanitize_scale_factor;
            #[path = "macos/lifecycle_tests.rs"]
            mod tests;
        }
    }
    #[cfg(all(test, not(target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::macos::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod geometry {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::macos::geometry::*;
            #[allow(unused_imports)]
            use crate::input::host_events::{CompactOptF32, WheelInput};
            #[allow(unused_imports)]
            use crate::popup::{
                PopupAnchorRect, PopupPlacement, sanitize_scale_factor, sanitize_shadow_insets,
            };
            #[allow(unused_imports)]
            use crate::{GesturePhase, Mods};
            #[path = "macos/geometry_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod lifecycle {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::macos::lifecycle::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup::sanitize_scale_factor;
            #[path = "macos/lifecycle_tests.rs"]
            mod tests;
        }
    }
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::wayland::*;
        #[path = "wayland/positioner_tests.rs"]
        mod positioner_tests;
        #[allow(unsafe_code)]
        #[path = "wayland_tests.rs"]
        mod tests;
        #[allow(unsafe_code)]
        #[path = "wayland/surface_tests.rs"]
        mod surface_tests;
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
            ))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::wayland::wire::*;
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[allow(unused_imports)]
            use std::ffi::c_void;
            #[allow(unused_imports)]
            use std::ptr::NonNull;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use std::sync::{Mutex, OnceLock};
            #[allow(unused_imports)]
            use std::thread::ThreadId;
            #[allow(unused_imports)]
            use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use winit::platform::wayland::WindowExtWayland;
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use controller::DisplayPopups;
            #[allow(unused_imports)]
            use types::SurfaceMode;
            #[allow(unused_imports)]
            use super::positioner::{ParentGeometry, requires_viewport_scale};
            #[allow(unused_imports)]
            use super::surface;
            #[allow(unused_imports)]
            use super::surface::PopupSurfaceFactory;
            #[allow(unused_imports)]
            use crate::platform::wayland::drop::watch::wayland_ids;
            #[allow(unused_imports)]
            use crate::platform::wayland::serial::{InputKind, wire as serial_wire};
            #[allow(unused_imports)]
            use crate::popup::{PopupFallbackReason, PopupId, PopupInputKind, PopupPlacement, PresentOutcome};
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[path = "wayland/wire/grab_focus_tests.rs"]
            mod grab_focus_tests;
            #[path = "wayland/wire/input_wire_tests.rs"]
            mod input_wire_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod input {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_shell::popup::wayland::wire::input::*;
                #[allow(unused_imports)]
                use rune_core::fx::FxHashMap;
                #[allow(unused_imports)]
                use super::keymap::SeatKeymap;
                #[allow(unused_imports)]
                use super::types::WirePopupKey;
                #[allow(unused_imports)]
                use crate::machine::Effects;
                #[allow(unused_imports)]
                use crate::platform::layer_shell_machine::pointer::State as PointerAxisState;
                #[allow(unused_imports)]
                use crate::{KeyModifierState, Mods};
                #[path = "wayland/wire/input/tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod keymap {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_shell::popup::wayland::wire::keymap::*;
                #[allow(unused_imports)]
                use std::cell::RefCell;
                #[allow(unused_imports)]
                use std::ffi::OsStr;
                #[allow(unused_imports)]
                use std::os::fd::OwnedFd;
                #[allow(unused_imports)]
                use std::os::unix::fs::FileExt;
                #[allow(unused_imports)]
                use winit::platform::scancode::PhysicalKeyExtScancode;
                #[allow(unused_imports)]
                use crate::input::key_table::mods_from_keys;
                #[allow(unused_imports)]
                use crate::input::xkb_mods::{ResolvedModMasks, resolve_keymap_masks};
                #[allow(unused_imports)]
                use crate::platform::layer_shell::{modifier_keysym, named_keysym, xkb};
                #[allow(unused_imports)]
                use crate::platform::layer_shell_machine::compose_cache::{
                    Compiled, ComposePool, Lookup, MAX_LOCALES, compile_for_locale,
                };
                #[allow(unused_imports)]
                use crate::platform::layer_shell_machine::keyboard::{
                    ComposeAction, ComposeOutcome, ModState, compose_action, compose_locale, decode_keymap,
                    key_event_from, key_event_with_compose, physical_text, xkb_keycode,
                };
                #[allow(unused_imports)]
                use crate::platform::layer_shell_machine::keymap_cache::KeymapCache;
                #[allow(unused_imports)]
                use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};
                #[path = "wayland/wire/keymap_tests.rs"]
                mod tests;
            }
        }
    }
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::win32::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use crate::WindowHandle;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::platform::win32::{dark_mode, hwnd as window_hwnd};
        #[allow(unused_imports)]
        use crate::popup::{
            BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupAnchorRect, PopupBackend,
            PopupFallbackReason, PopupId,
            PopupInputKind, PopupPlacement, PresentOutcome, sanitize_scale_factor,
        };
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::popup::desktop_geometry::{shadow_bleed_px, surface_physical_size};
        #[allow(unused_imports)]
        use self::geometry::{
            MonitorWorkArea, ResolvedWin32Popup, anchor_probe_screen_point, dpi_to_scale,
            rescale_popup_rect_with_shadow, resolve_popup_geometry_with_shadow,
        };
        #[allow(unused_imports)]
        use self::input::{PopupWindowData, Win32Event, Win32EventInbox};
        #[allow(unused_imports)]
        use self::machine::{
            Win32PopupEffect, Win32PopupEvent, Win32PopupState, resolve_popup_window_chrome, step_lifecycle,
        };
        #[allow(unused_imports)]
        use self::surface::Win32PopupSurface;
        #[allow(unused_imports)]
        use self::window::{
            ParentSubclassGuard, create_popup_hwnd, destroy_popup_hwnd, hide_popup_hwnd,
            is_hwnd_available_parent, is_hwnd_on_current_thread, is_hwnd_topmost, move_resize_popup_hwnd,
            query_client_origin, query_monitor_work_area, query_window_dpi, reveal_popup_hwnd,
        };
        #[path = "win32/win32_tests.rs"]
        mod win32_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod geometry {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::win32::geometry::*;
            #[allow(unused_imports)]
            use crate::popup::desktop_geometry::{
                expand_physical_rect_for_shadow, rescale_desktop_popup_rect, resolve_desktop_popup_geometry,
                shadow_bleed_px,
            };
            #[allow(unused_imports)]
            use crate::popup::{PopupAnchorRect, PopupPlacement, sanitize_scale_factor};
            #[path = "win32/geometry_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::win32::machine::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup::{PopupAnchorRect, sanitize_scale_factor};
            #[path = "win32/machine_tests.rs"]
            mod tests;
        }
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::win32::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod geometry {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::win32::geometry::*;
            #[allow(unused_imports)]
            use crate::popup::desktop_geometry::{
                expand_physical_rect_for_shadow, rescale_desktop_popup_rect, resolve_desktop_popup_geometry,
                shadow_bleed_px,
            };
            #[allow(unused_imports)]
            use crate::popup::{PopupAnchorRect, PopupPlacement, sanitize_scale_factor};
            #[path = "win32/geometry_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::win32::machine::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup::{PopupAnchorRect, sanitize_scale_factor};
            #[path = "win32/machine_tests.rs"]
            mod tests;
        }
    }
    #[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod x11 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::x11::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod geometry {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::x11::geometry::*;
            #[allow(unused_imports)]
            use crate::popup::PopupPlacement;
            #[allow(unused_imports)]
            use crate::popup::desktop_geometry::{
                effective_shadow_insets, expand_physical_rect_for_shadow, rescale_desktop_popup_rect,
                resolve_desktop_popup_geometry, shadow_bleed_px,
            };
            #[path = "x11/geometry_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod keys {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::x11::keys::*;
            #[allow(unused_imports)]
            use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};
            #[path = "x11/keys_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::popup::x11::machine::*;
            #[allow(unused_imports)]
            use crate::input::host_events::{CompactOptF32, WheelInput};
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup::{PopupAnchorRect, PopupId};
            #[allow(unused_imports)]
            use crate::{GesturePhase, KeyModifierState, Mods, PointerButton};
            #[allow(unused_imports)]
            use super::geometry::{X11Rect, physical_to_logical};
            #[path = "x11/machine_tests.rs"]
            mod tests;
        }
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tray"]
pub mod tray {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::tray::*;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::Shortcut;
    #[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
    #[allow(unused_imports)]
    use dbusmenu::{DBUSMENU_ROOT, DbusMenu, DbusMenuValue};
    #[allow(unused_imports)]
    use dbusmenu::dbusmenu_label;
    #[cfg(all(test, feature = "png"))]
    #[allow(unused_imports)]
    use icon::MAX_PNG_SIDE;
    #[allow(unused_imports)]
    use icon::scaled_icon_size;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use icon::TrayBitmapRef;
    #[cfg(any(target_os = "windows", test))]
    #[allow(unused_imports)]
    use icon::select_bitmap_for_size;
    #[allow(unused_imports)]
    use icon::validate_icon;
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "sni_tests.rs"]
        mod tests;
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "macos_tests.rs"]
        mod tests;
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
            #[allow(unsafe_code)]
            #[path = "macos_menu_tests.rs"]
            mod tests;
        }
    }
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "win32_tests.rs"]
        mod tests;
    }
    #[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod dbusmenu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::tray::dbusmenu::*;
        #[allow(unused_imports)]
        use rune_core::fx::{FxHashMap, FxHashSet};
        #[allow(unused_imports)]
        use super::{MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem};
        #[allow(unused_imports)]
        use crate::{PhysicalKeyCode, Shortcut};
        #[path = "dbusmenu_tests.rs"]
        mod tests;
    }
    #[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod sni_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::tray::sni_state::*;
        #[allow(unused_imports)]
        use super::{DbusMenu, TrayItem, primary_click_opens_menu};
        #[path = "sni_state_tests.rs"]
        mod tests;
    }
    #[cfg(any(target_os = "windows", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::tray::win32_state::*;
        #[allow(unused_imports)]
        use super::{
            MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem, win32_menu_label,
            win32_menu_label_with_shortcut,
        };
        #[path = "win32_state_tests.rs"]
        mod tests;
    }
    #[cfg(any(target_os = "macos", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod file_drop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::tray::file_drop::*;
        #[allow(unused_imports)]
        use std::{collections::HashSet, path::PathBuf};
        #[allow(unused_imports)]
        use super::TrayEvent;
        #[path = "file_drop_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/native_view"]
pub mod native_view {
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
    #[path = "focus_tests.rs"]
    mod focus_tests;
    #[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
    #[path = "macos_occlusion_tests.rs"]
    mod macos_occlusion_tests;
    #[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
    #[path = "macos_tests.rs"]
    mod macos_tests;
    #[cfg(all(feature = "desktop-shell", test))]
    #[path = "occlusion_tests.rs"]
    mod occlusion_tests;
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(feature = "desktop-shell", any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_view::linux::*;
        #[path = "linux/plan_tests.rs"]
        mod plan_tests;
    }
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
        #[path = "macos/hover_tests.rs"]
        mod hover_tests;
        #[path = "macos/key_equiv_tests.rs"]
        mod key_equiv_tests;
    }
    #[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
}
