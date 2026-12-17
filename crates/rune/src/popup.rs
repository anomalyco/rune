//! Compatibility shim re-exporting [`rune_shell::popup`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::popup::*;
#[cfg(test)]
#[path = "popup/popup_tests.rs"]
mod tests;
#[cfg(test)]
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "popup"]
pub mod mac_keyboard {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::mac_keyboard::*;
    #[allow(unused_imports)]
    use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};
    #[allow(unused_imports)]
    use super::types::PopupId;
    #[cfg(test)]
    #[path = "mac_keyboard_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "popup"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::macos::*;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "macos/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod lifecycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::macos::lifecycle::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::popup::sanitize_scale_factor;
        #[cfg(test)]
        #[path = "macos/lifecycle_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "popup"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::macos::*;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "macos/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod lifecycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::macos::lifecycle::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::popup::sanitize_scale_factor;
        #[cfg(test)]
        #[path = "macos/lifecycle_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "popup"]
pub mod wayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::wayland::*;
    #[cfg(test)]
    #[path = "wayland/positioner_tests.rs"]
    mod positioner_tests;
    #[cfg(test)]
    #[path = "wayland_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(test)]
    #[path = "wayland/surface_tests.rs"]
    #[allow(unsafe_code)]
    mod surface_tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "wayland/wire/grab_focus_tests.rs"]
        mod grab_focus_tests;
        #[cfg(test)]
        #[path = "wayland/wire/input_wire_tests.rs"]
        mod input_wire_tests;
        #[cfg(test)]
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
            #[cfg(test)]
            #[path = "wayland/wire/input/tests.rs"]
            mod tests;
        }
        #[cfg(test)]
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
            #[cfg(test)]
            #[path = "wayland/wire/keymap_tests.rs"]
            mod tests;
        }
    }
}
#[cfg(test)]
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "popup"]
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
    #[cfg(test)]
    #[path = "win32/win32_tests.rs"]
    mod win32_tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "win32/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::win32::machine::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::popup::{PopupAnchorRect, sanitize_scale_factor};
        #[cfg(test)]
        #[path = "win32/machine_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "popup"]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::win32::*;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "win32/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::win32::machine::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::popup::{PopupAnchorRect, sanitize_scale_factor};
        #[cfg(test)]
        #[path = "win32/machine_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)]
#[path = "popup"]
pub mod x11 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::popup::x11::*;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "x11/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod keys {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::popup::x11::keys::*;
        #[allow(unused_imports)]
        use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};
        #[cfg(test)]
        #[path = "x11/keys_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "x11/machine_tests.rs"]
        mod tests;
    }
}
