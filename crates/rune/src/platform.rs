//! Compatibility shim re-exporting [`rune_host::platform`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::*;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(all(test, not(target_os = "android")))]
pub(crate) mod android;
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub mod embed;
#[cfg(any(test, all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows"))))]
pub(crate) mod embed_frame;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod gl_links;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(all(test, not(target_os = "ios")))]
pub(crate) mod ios;
#[cfg(target_arch = "wasm32")]
pub mod web;
#[path = "platform/web_math/history.rs"]
pub(crate) mod web_history;
#[path = "platform/web_math/service_worker.rs"]
pub mod web_sw;
#[path = "platform/web_math/wasm_worker.rs"]
pub(crate) mod wasm_worker;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod web_math;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "platform/win32/maximize_no_activate_tests.rs"]
#[allow(unsafe_code)]
mod win32_maximize_no_activate_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod accent {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::accent::*;
    #[cfg(any(target_os = "windows", target_os = "android", test))]
    #[allow(unused_imports)]
    use crate::Color;
    #[cfg(test)]
    #[path = "accent/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "platform"]
pub mod activation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::activation::*;
    #[allow(unused_imports)]
    use std::collections::hash_map::Entry;
    #[allow(unused_imports)]
    use rune_core::fx::FxHashMap;
    #[allow(unused_imports)]
    use rune_wayland::backend::WaylandError;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_callback::WlCallback;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_fixes::WlFixes;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_registry::WlRegistry;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_seat::WlSeat;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::WlSurface;
    #[allow(unused_imports)]
    use rune_wayland::{Connection, EventQueue, Proxy};
    #[allow(unused_imports)]
    use rune_wayland::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1;
    #[allow(unused_imports)]
    use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use crate::machine::{Attempt, Seq};
    #[allow(unused_imports)]
    use rune_el::open_url::Link;
    #[allow(unused_imports)]
    use crate::app::shell_hooks::ExternalLinkQueue;
    #[allow(unused_imports)]
    use crate::platform::wayland::activation::{State as ActivationState, StartFlush, Wire};
    #[allow(unused_imports)]
    use crate::platform::wayland::drain_queue;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "activation_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod app_icon {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::app_icon::*;
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[allow(unused_imports)]
    use std::sync::Mutex;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use mac::apply;
    #[cfg(test)]
    #[path = "app_icon_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod caret_blink {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::caret_blink::*;
    #[cfg(test)]
    #[path = "caret_blink_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(target_os = "linux", target_os = "macos", all(test, not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[path = "platform"]
pub mod cpu_frames {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::cpu_frames::*;
    #[allow(unused_imports)]
    use crate::render::cpu_boot::{ScrollBlit, UploadPlan};
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use winit::platform::wayland::WindowExtWayland;
    #[cfg(all(target_os = "linux", feature = "x11"))]
    #[allow(unused_imports)]
    use winit::platform::x11::WindowExtX11;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(unused_imports)]
    use winit::window::Window;
    #[cfg(test)]
    #[path = "cpu_frames_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(any(target_os = "macos", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::cpu_frames::macos::*;
        #[allow(unused_imports)]
        use super::{Canvas, Put, bounds};
        #[cfg(test)]
        #[path = "cpu_frames/macos_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(target_os = "linux", feature = "x11"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod x11 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::cpu_frames::x11::*;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod shm {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::cpu_frames::x11::shm::*;
            #[allow(unused_imports)]
            use std::ptr::NonNull;
            #[allow(unused_imports)]
            use rune_x11::{XcbConn, shm};
            #[cfg(test)]
            #[path = "cpu_frames/x11/shm_tests.rs"]
            mod tests;
        }
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod desktop_settings {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::desktop_settings::*;
    #[cfg(test)]
    #[path = "desktop_settings_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "platform"]
pub mod display_link {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::display_link::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use winit::platform::macos::MonitorHandleExtMacOS;
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use self::backend::{NativeBackend, create_backend, host_clock_frequency, power_state};
    #[allow(unused_imports)]
    use self::callback::{Callback, INITIAL_PERIOD_NS};
    #[allow(unused_imports)]
    use self::timing::millihertz_period_ns;
    #[allow(unused_imports)]
    use super::display_link_machine::{
        ClaimRollback, DisplayLinkCore, LinkEffect, PromotionWatchdog, PromotionWatchdogEvent,
        pacing_of, step_promotion_watchdog,
    };
    #[allow(unused_imports)]
    use super::macos::display_link_recovery::{
        AttachmentEffect, AttachmentEvent, AttachmentState, DisplayWakeObserver, WakeSignal, retry_due,
        step_attachment,
    };
    #[allow(unused_imports)]
    use super::promotion::{
        FrameRateRange, ProMotionWatchdog, compute_promotion_range, effective_refresh_hz, hz_period_ns,
        is_sub_60_cap, screen_max_refresh_hz,
    };
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "display_link/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "platform"]
pub mod display_link_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::display_link_machine::*;
    #[cfg(test)]
    #[path = "display_link_machine_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "display_link_power_tests.rs"]
    mod power_tests;
}
#[cfg(test)]
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "platform"]
pub mod promotion {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::promotion::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use super::display_link_machine::{min_tick_lead, tick_is_fresh_for_scroll};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "promotion_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(test)]
    #[path = "promotion/reassert_tests.rs"]
    mod reassert_tests;
    #[cfg(test)]
    #[path = "promotion/watchdog_tests.rs"]
    mod watchdog_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod foreground {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::foreground::*;
    #[allow(unused_imports)]
    use crate::raw_window_handle::RawWindowHandle;
    #[allow(unused_imports)]
    use rune_el::runtime_pods::foreground::{is_thread_capturing, record_request};
    #[cfg(test)]
    #[path = "foreground_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod hour_cycle {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::hour_cycle::*;
    #[cfg(any(
    target_os = "windows",
    target_arch = "wasm32",
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU8, Ordering};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicU64;
    #[allow(unused_imports)]
    use rune_core::HourCycle;
    #[cfg(test)]
    #[path = "hour_cycle_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod idle_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::idle_inhibit::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use machine::{Effect, Event, State, step};
    #[cfg(test)]
    #[path = "idle_inhibit/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(any(target_os = "ios", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod ios {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::idle_inhibit::ios::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use super::machine::{
            Effect, Event, RefCountEffect, RefCountEvent, RefCountState, State, step, step_refcount,
        };
        #[cfg(test)]
        #[path = "idle_inhibit/ios_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod image_pages {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::image_pages::*;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use linux as os;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use macos as os;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use win as os;
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[allow(unused_imports)]
    use std::io::Read;
    #[allow(unused_imports)]
    use std::path::Path;
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[allow(unused_imports)]
    use std::sync::{Condvar, Mutex};
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(test)]
    #[path = "image_pages/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod ime {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::ime::*;
    #[cfg(test)]
    #[path = "ime_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "ime/isolation_tests.rs"]
    mod isolation_tests;
    #[cfg(test)]
    #[path = "ime/windows_composition_tests.rs"]
    mod windows_composition_tests;
    #[cfg(test)]
    #[path = "ime/windows_candidate_tests.rs"]
    mod windows_candidate_tests;
    #[cfg(test)]
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::ime::windows::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::collections::hash_map::Entry;
        #[allow(unused_imports)]
        use std::ops::Range;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Input::Ime::{
            ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CPS_CANCEL, GCS_COMPATTR, GCS_COMPCLAUSE,
            GCS_COMPSTR, GCS_CURSORPOS, IACE_CHILDREN, IMECHARPOSITION, IMN_CHANGECANDIDATE,
            IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE, IMR_CONFIRMRECONVERTSTRING, IMR_DOCUMENTFEED,
            IMR_QUERYCHARPOSITION, IMR_RECONVERTSTRING, ImmAssociateContextEx, ImmGetCompositionStringW,
            ImmGetContext, ImmIsIME, ImmNotifyIME, ImmReleaseContext, NI_COMPOSITIONSTR, RECONVERTSTRING,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GetClientRect, WM_IME_COMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_STARTCOMPOSITION,
            WM_INPUTLANGCHANGE,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32HookOutcome, Win32ImeHook, WindowExtWindows};
        #[allow(unused_imports)]
        use crate::edit::{Clause, ImeText};
        #[cfg(test)]
        #[path = "ime/windows_suppress_tests.rs"]
        mod suppress_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod languages {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::languages::*;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(test)]
    #[path = "languages_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "platform"]
pub mod layer_shell {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell::*;
    #[allow(unused_imports)]
    use std::ptr::NonNull;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(test)]
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_callback::{self, WlCallback};
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_region::WlRegion;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::{self, WlSurface};
    #[allow(unused_imports)]
    use rune_wayland::protocol::{wl_seat::{self, WlSeat}, wl_pointer::{self, WlPointer}, wl_keyboard::{self, WlKeyboard}, wl_touch::{self, WlTouch}};
    #[allow(unused_imports)]
    use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
    #[allow(unused_imports)]
    use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
    #[allow(unused_imports)]
    use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
    #[allow(unused_imports)]
    use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
    #[allow(unused_imports)]
    use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
    #[allow(unused_imports)]
    use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1};
    #[allow(unused_imports)]
    use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
    #[allow(unused_imports)]
    use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
    #[allow(unused_imports)]
    use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
    #[allow(unused_imports)]
    use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    #[allow(unused_imports)]
    use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};
    #[allow(unused_imports)]
    use super::layer_shell_machine::{activation as activation_machine, connection, frame_callback, idle_inhibit as idle_inhibit_machine, key_watchdog, keyboard, output as output_machine, outside as outside_machine, pinch, placement as placement_machine, pointer, readiness::{self, CloseKind}, repeat, scale as scale_machine, text_input as text_input_machine, touch};
    #[allow(unused_imports)]
    use crate::overlay::Placement;
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use crate::{OverlayInput, OverlayOptions, OverlayPlacement};
    #[allow(unused_imports)]
    use keymap::{key_event, key_modifier_state, key_mods, read_keymap_fd, unmodified_text};
    #[cfg(test)]
    #[allow(unused_imports)]
    use keymap::feed_compose;
    #[cfg(test)]
    #[path = "layer_shell/xkb_tests.rs"]
    mod xkb_tests;
    #[cfg(test)]
    #[path = "layer_shell/bar_dock_tests.rs"]
    mod bar_dock_tests;
    #[cfg(test)]
    #[path = "layer_shell/configure_tests.rs"]
    mod configure_tests;
    #[cfg(test)]
    #[path = "layer_shell/dnd_tests.rs"]
    #[allow(unsafe_code)]
    mod dnd_tests;
    #[cfg(test)]
    #[path = "layer_shell/dnd_routing_tests.rs"]
    mod dnd_routing_tests;
    #[cfg(test)]
    #[path = "layer_shell_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "layer_shell/idle_inhibit_tests.rs"]
    mod idle_inhibit_tests;
    #[cfg(test)]
    #[path = "layer_shell/keys_tests.rs"]
    #[allow(unsafe_code)]
    mod keys_tests;
    #[cfg(test)]
    #[path = "layer_shell/output_tests.rs"]
    mod output_tests;
    #[cfg(test)]
    #[path = "layer_shell/outside_tests.rs"]
    mod outside_tests;
    #[cfg(test)]
    #[path = "layer_shell/scale_tests.rs"]
    mod scale_tests;
    #[cfg(test)]
    #[path = "layer_shell/shortcuts_inhibit_tests.rs"]
    mod shortcuts_inhibit_tests;
    #[cfg(test)]
    #[path = "layer_shell/pinch_tests.rs"]
    mod pinch_tests;
    #[cfg(test)]
    #[path = "layer_shell/pointer_tests.rs"]
    mod pointer_tests;
    #[cfg(test)]
    #[path = "layer_shell/touch_tests.rs"]
    mod touch_tests;
    #[cfg(test)]
    #[path = "layer_shell/watch_tests.rs"]
    mod watch_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell::activation::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use rune_wayland::protocol::wl_seat::WlSeat;
        #[allow(unused_imports)]
        use rune_wayland::protocol::wl_surface::WlSurface;
        #[allow(unused_imports)]
        use rune_wayland::{Connection, Dispatch, EventQueue, QueueHandle};
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_wayland::Proxy;
        #[allow(unused_imports)]
        use rune_wayland::xdg::activation::v1::client::xdg_activation_token_v1::{self, XdgActivationTokenV1};
        #[allow(unused_imports)]
        use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
        #[allow(unused_imports)]
        use super::super::layer_shell_machine::activation::{StartFlush, TokenPoll, Wire, begin_request};
        #[allow(unused_imports)]
        use super::super::layer_shell_machine::connection;
        #[allow(unused_imports)]
        use super::dead::classify_turn_error;
        #[allow(unused_imports)]
        use super::globals::SharedGlobals;
        #[cfg(test)]
        #[path = "layer_shell/activation_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod globals {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell::globals::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_wayland::backend::{Backend, WaylandError};
        #[allow(unused_imports)]
        use rune_wayland::globals::registry_queue_init;
        #[allow(unused_imports)]
        use rune_wayland::protocol::wl_compositor::WlCompositor;
        #[allow(unused_imports)]
        use rune_wayland::protocol::wl_region::WlRegion;
        #[allow(unused_imports)]
        use rune_wayland::protocol::wl_surface::WlSurface;
        #[allow(unused_imports)]
        use rune_wayland::{Connection, Dispatch, Proxy};
        #[allow(unused_imports)]
        use rune_wayland::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
        #[allow(unused_imports)]
        use rune_wayland::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
        #[allow(unused_imports)]
        use rune_wayland::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
        #[allow(unused_imports)]
        use rune_wayland::plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
        #[allow(unused_imports)]
        use rune_wayland::plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;
        #[allow(unused_imports)]
        use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
        #[allow(unused_imports)]
        use winit::raw_window_handle::WaylandDisplayHandle;
        #[allow(unused_imports)]
        use super::super::layer_shell_machine::connection;
        #[allow(unused_imports)]
        use super::super::layer_shell_machine::globals_pool::{DisplayPool, DrainTracker};
        #[allow(unused_imports)]
        use super::dead::{classify_turn_error, format_wayland_error};
        #[allow(unused_imports)]
        use crate::platform::wayland::backdrop::policy::{CompositorProtocol, choose_protocol};
        #[allow(unused_imports)]
        use crate::platform::wayland::drop::watch::destroy_globals;
        #[allow(unused_imports)]
        use state::{
            GlobalsInner, GlobalsState, destroy_shell, drain_queue, release_kde_appmenu_manager,
            release_output, release_pointer_gestures, release_shm,
        };
        #[cfg(test)]
        #[path = "layer_shell/globals_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod surface {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell::surface::*;
        #[allow(unused_imports)]
        use super::*;
        #[cfg(test)]
        #[path = "layer_shell/surface_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "platform"]
pub mod layer_shell_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::*;
    #[cfg(test)]
    #[path = "layer_shell_machine_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "layer_shell_machine/connection_tests.rs"]
    mod connection_tests;
    #[cfg(test)]
    #[path = "layer_shell_machine/keyboard_tests.rs"]
    mod keyboard_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::activation::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "layer_shell_machine/activation_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod compose_cache {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::compose_cache::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex};
        #[cfg(test)]
        #[path = "layer_shell_machine/compose_cache_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dnd {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::dnd::*;
        #[cfg(test)]
        #[path = "layer_shell_machine/dnd_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame_callback {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::frame_callback::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/frame_callback_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod globals_pool {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::globals_pool::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, Weak};
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[cfg(test)]
        #[path = "layer_shell_machine/globals_pool_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod idle_inhibit {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::idle_inhibit::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/idle_inhibit_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod key_watchdog {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::key_watchdog::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use std::sync::atomic::AtomicUsize;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex, MutexGuard, WaitTimeoutResult};
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::thread::JoinHandle;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[cfg(test)]
        #[path = "layer_shell_machine/key_watchdog_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod keymap_cache {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::keymap_cache::*;
        #[cfg(test)]
        #[path = "layer_shell_machine/keymap_cache_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod output {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::output::*;
        #[cfg(test)]
        #[path = "layer_shell_machine/output_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod outside {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::outside::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::PointerButton;
        #[cfg(test)]
        #[path = "layer_shell_machine/outside_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "layer_shell_machine/outside_frame_tests.rs"]
        mod frame_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pinch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::pinch::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/pinch_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod placement {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::placement::*;
        #[allow(unused_imports)]
        use crate::el::Align;
        #[allow(unused_imports)]
        use crate::overlay::wayland_layer::WaylandLayerConfig;
        #[allow(unused_imports)]
        use crate::overlay::{Placement, ScreenEdge};
        #[allow(unused_imports)]
        use crate::OverlayPlacement;
        #[cfg(test)]
        #[path = "layer_shell_machine/placement_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::pointer::*;
        #[allow(unused_imports)]
        use crate::input::host_events::{CompactOptF32, WheelInput};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/pointer_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod scale {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::scale::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/scale_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod shortcuts_inhibit {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::shortcuts_inhibit::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/shortcuts_inhibit_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod text_input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::text_input::*;
        #[allow(unused_imports)]
        use crate::input::host_events::ImeStep;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "layer_shell_machine/text_input_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(any(test, target_os = "linux"))]
#[doc(hidden)]
#[path = "platform"]
pub mod linux_color_scheme {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::linux_color_scheme::*;
    #[cfg(target_os = "linux")]
    #[allow(unused_imports)]
    use std::ffi::CStr;
    #[cfg(test)]
    #[path = "linux_color_scheme_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "platform"]
pub mod memory_pressure {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::memory_pressure::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "memory_pressure/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod network {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::network::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };
    #[allow(unused_imports)]
    use crate::{NetworkKind, NetworkStatus};
    #[cfg(test)]
    #[path = "network/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "platform"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod appearance {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::appearance::*;
        #[allow(unused_imports)]
        use crate::window::{MacSystemDarkCache, resolve_macos_system_dark};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSAppearance, NSApplication, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSArray, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread, NSUserDefaults,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, Class, Imp, NSString, RcBlock, Retained, Sel, autoreleasepool, class,
            from_objc_bool, lookup_class, msg_send, register_once, sel,
        };
        #[allow(unused_imports)]
        use std::{
            cell::Cell,
            ffi::c_void,
            ptr::NonNull,
            sync::{Arc, Mutex, OnceLock, Weak},
        };
        #[cfg(test)]
        #[path = "macos/appearance_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod attention {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::attention::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[cfg(test)]
        #[path = "macos/attention_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod background {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::background::*;
        #[cfg(test)]
        #[path = "macos/background_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod display_link_recovery {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::display_link_recovery::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "macos/display_link_recovery_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod document {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::document::*;
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSWindow;
        #[allow(unused_imports)]
        use rune_objc::foundation::NSURL;
        #[allow(unused_imports)]
        use rune_objc::{NSString, Retained};
        #[allow(unused_imports)]
        use crate::window::spec::{represented_file_title, represented_path_is_dir};
        #[cfg(test)]
        #[path = "macos/document_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dot_cycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::dot_cycle::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_motion::NodeId;
        #[allow(unused_imports)]
        use rune_objc::core_graphics::CGColor;
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSArray, NSDictionary, NSNumber, NSThread};
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{
            CACurrentMediaTime, kCAAnimationLinear, kCACornerCurveCircular, kCACornerCurveContinuous,
            kCAFillModeBoth, kCAMediaTimingFunctionLinear,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NO, NSString, Retained, YES,
            from_objc_bool, lookup_class, msg_send, objc_bool,
        };
        #[allow(unused_imports)]
        use super::background::{self, BackgroundColorSpace};
        #[allow(unused_imports)]
        use crate::MacColorSpace;
        #[allow(unused_imports)]
        use crate::runtime::HostDotCycleDraw;
        #[allow(unused_imports)]
        use crate::window::shell_hooks::PresentFlag;
        #[cfg(test)]
        #[path = "macos/dot_cycle_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod drop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::drop::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::collections::hash_map::Entry;
        #[cfg(test)]
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSPasteboardItem;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSPasteboard, NSView};
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSArray, NSDictionary, NSError, NSOperationQueue, NSThread, NSURL};
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_objc::{Class, Imp, Sel, class, msg_send_super, register_once, sel};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, NSPoint, NSString, RcBlock, Retained, autoreleasepool, lookup_class, msg_send,
        };
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use winit::platform::macos::{MacosDragDestination, WindowExtMacOS};
        #[allow(unused_imports)]
        use crate::window::FileStep;
        #[cfg(test)]
        #[allow(unused_imports)]
        use staging::{
            FILE_URL, PLAIN_TEXT, PROMISED_NAME, PROMISED_TYPE, StagedImage, UTF8_TEXT, extension,
            free_name, is_ephemeral_drop_path, url_stem, write_staged_image_with,
        };
        #[allow(unused_imports)]
        use staging::{
            Item, PendingDrop, StagedEntry, drop_dir, drop_step, expected_promise_files, has_text_item,
            items, materialize_entries, plain_file_paths, registered_types, spawn_image_drop_with,
            stage_file_item, stage_image, stage_promise_fallback, text_from_pasteboard,
        };
        #[cfg(test)]
        #[path = "macos/drop_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "macos/drop_inline_tests.rs"]
        mod promise_receiver_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod edr {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::edr::*;
        #[allow(unused_imports)]
        use std::ptr::NonNull;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSApplicationDidChangeScreenParametersNotification, NSScreen,
            NSWindowDidChangeScreenNotification,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool};
        #[allow(unused_imports)]
        use crate::EdrHeadroom;
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[cfg(test)]
        #[path = "macos/edr_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod geometry {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::geometry::*;
        #[allow(unused_imports)]
        use crate::{DisplayTarget, OverlayOptions};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSDisplayGamut, NSEvent, NSScreen, NSView, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSPoint, NSRect, NSSize, NSString, Retained, autoreleasepool, msg_send};
        #[cfg(test)]
        #[path = "macos/geometry_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod haptics {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::haptics::*;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
        };
        #[allow(unused_imports)]
        use crate::{Haptic, HapticOutcome, ImpactStrength};
        #[cfg(test)]
        #[path = "macos/haptics_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod hold {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::hold::*;
        #[allow(unused_imports)]
        use std::{collections::VecDeque, time::{Duration, Instant}};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "macos/hold_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::launch::*;
        #[allow(unused_imports)]
        use std::ffi::c_void;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Mutex, OnceLock, mpsc};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::launch_policy::{
            LaunchActivity, LaunchRoleEffect, LaunchRoleEvent, LaunchRoleState, perf_probe_enabled,
            step_launch_role,
        };
        #[cfg(test)]
        #[path = "macos/launch_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_policy {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::launch_policy::*;
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[cfg(test)]
        #[path = "macos/launch_policy_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod lookup {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::lookup::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSFont, NSFontAttributeName, NSView};
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSAttributedString, NSDictionary, NSThread};
        #[allow(unused_imports)]
        use rune_objc::{NSPoint, NSString, Retained, autoreleasepool, msg_send};
        #[cfg(test)]
        #[path = "macos/lookup_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::pointer::*;
        #[allow(unused_imports)]
        use std::{cell::{Cell, RefCell}, ptr::NonNull, time::{Duration, Instant}};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSEvent, NSEventMask, NSEventType, NSPanel, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, BOOL, NSPoint, RcBlock, Retained, autoreleasepool, from_objc_bool, msg_send};
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use crate::{OverlayInput, OverlaySupport};
        #[allow(unused_imports)]
        use super::{Panel, cursor::set_ns_cursor, geometry::{contains_pointer, follow_rect_in_appkit_screen, overlay_rect_on_sized_with, resolve_follow_screen_id, rune_screen_id, rune_screens}, hold::{self, Effect, Event, Hold, Point}};
        #[cfg(test)]
        #[path = "macos/pointer_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod presence {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::presence::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[cfg(test)]
        #[path = "macos/presence_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod restorable_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::restorable_state::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSWindow, NSWindowCollectionBehavior, NSWindowLevel};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSCoder, NSData, NSKeyedArchiver, NSKeyedUnarchiver, NSThread,
        };
        #[allow(unused_imports)]
        use rune_objc::runtime::{objc_getProtocol, object_getClass};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGFloat, Class, Imp, NSRect, NSSize, NSString, Retained, Sel,
            autoreleasepool, class, from_objc_bool, msg_send, register_once, sel,
        };
        #[cfg(test)]
        #[path = "macos/restorable_state_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod services {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::services::*;
        #[allow(unused_imports)]
        use std::ffi::CString;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSApplication, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
            NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::runtime::class_addMethod;
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, Imp, NSString, Sel, autoreleasepool, class, from_objc_bool, msg_send,
            register_sel,
        };
        #[allow(unused_imports)]
        use rune_core::fx::FxHashSet;
        #[allow(unused_imports)]
        use crate::app::service::{ServiceInput, ServiceRequest, is_valid_service_message};
        #[allow(unused_imports)]
        use crate::sync::lock_unpoisoned;
        #[allow(unused_imports)]
        use provider_class::ServicesProvider;
        #[cfg(test)]
        #[path = "macos/services_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod surface {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::surface::*;
        #[allow(unused_imports)]
        use std::mem;
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSColorSpace, NSWindow};
        #[allow(unused_imports)]
        use rune_objc::core_graphics::{CGColorSpace, CGColorSpaceRef};
        #[allow(unused_imports)]
        use rune_objc::foundation::NSDictionary;
        #[allow(unused_imports)]
        use rune_objc::metal::{copy_all_devices, create_system_default_device};
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{
            kCAGravityBottom, kCAGravityBottomLeft, kCAGravityBottomRight, kCAGravityCenter,
            kCAGravityLeft, kCAGravityRight, kCAGravityTop, kCAGravityTopLeft, kCAGravityTopRight,
        };
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGSize, Class, Imp, NSString, Retained, Sel, YES, from_objc_bool,
            lookup_class, msg_send, objc_bool, register_once, sel,
        };
        #[cfg(test)]
        #[path = "macos/surface_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod tabbing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::tabbing::*;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{
            NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
        };
        #[allow(unused_imports)]
        use rune_objc::foundation::NSThread;
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, NSString, Retained, autoreleasepool, class, from_objc_bool, msg_send,
        };
        #[allow(unused_imports)]
        use crate::MacTabbingMode;
        #[allow(unused_imports)]
        use crate::window::spec::{TabbingEligibility, can_add_tabbed_window};
        #[cfg(test)]
        #[path = "macos/tabbing_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod text_scale {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::text_scale::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::sync::{
            Arc, Mutex, Weak,
            atomic::{AtomicU32, Ordering},
        };
        #[allow(unused_imports)]
        use std::ptr::NonNull;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSFont, NSFontTextStyleBody, NSWorkspace};
        #[allow(unused_imports)]
        use rune_objc::foundation::{
            NSDictionary, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread,
        };
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use crate::platform::text_scale::{DEFAULT, resolve_macos_scale};
        #[cfg(test)]
        #[path = "macos/text_scale_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod traffic_lights {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::traffic_lights::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::ffi::{c_char, c_void};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
        #[allow(unused_imports)]
        use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
        #[allow(unused_imports)]
        use rune_objc::{AnyObject, BOOL, Class, Imp, NSPoint, RcBlock, Retained, Sel, from_objc_bool, msg_send_super, sel};
        #[allow(unused_imports)]
        use rune_core::fx::{FxHashMap, FxHashSet};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::geometry::rune_ns_window;
        #[cfg(test)]
        #[path = "macos/traffic_lights_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod window_shape {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos::window_shape::*;
        #[allow(unused_imports)]
        use crate::frame::present_time::metal::{wake_main, Log};
        #[allow(unused_imports)]
        use rune_objc::app_kit::NSWindow;
        #[allow(unused_imports)]
        use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
        #[allow(unused_imports)]
        use rune_objc::{BOOL, Retained, from_objc_bool, msg_send};
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[cfg(test)]
        #[path = "macos/window_shape_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "platform"]
pub mod macos_attention {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_attention::*;
    #[allow(unused_imports)]
    use std::cell::Cell;
    #[cfg(test)]
    #[path = "macos/attention_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "platform"]
pub mod macos_background {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_background::*;
    #[cfg(test)]
    #[path = "macos/background_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "platform"]
pub mod macos_display_link_recovery {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_display_link_recovery::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "macos/display_link_recovery_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "macos")))]
#[doc(hidden)]
#[path = "platform"]
pub mod macos_launch_policy {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::macos_launch_policy::*;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[cfg(test)]
    #[path = "macos/launch_policy_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)]
#[path = "platform"]
pub mod portal {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::portal::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(test)]
    #[path = "portal_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)]
#[path = "platform"]
pub mod portal_appearance {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::portal_appearance::*;
    #[allow(unused_imports)]
    use std::sync::{OnceLock, atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering}};
    #[allow(unused_imports)]
    use crate::platform::preferences::{DEFAULT_DOUBLE_CLICK_MS, clamp_double_click_ms};
    #[allow(unused_imports)]
    use crate::platform::text_scale::{DEFAULT as DEFAULT_TEXT_SCALE, from_f64 as text_scale_from_f64};
    #[cfg(test)]
    #[path = "portal_appearance_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod preferences {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::preferences::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use linux_fallback::{parse_kdeglobals_double_click_ms, parse_kdeglobals_reduced_motion, resolve_double_click_fallback};
    #[cfg(any(test, all(target_os = "linux", not(feature = "dbus"))))]
    #[allow(unused_imports)]
    use cached_pref::{CachedDoubleClick, CachedReducedMotion};
    #[cfg(test)]
    #[path = "preferences_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "platform"]
pub mod ready_signal {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::ready_signal::*;
    #[allow(unused_imports)]
    use std::ffi::OsStr;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[allow(unused_imports)]
    use std::time::Instant;
    #[allow(unused_imports)]
    use rune_core::handoff::ReadyReceipt;
    #[cfg(test)]
    #[path = "ready_signal_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod scroll_bars {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::scroll_bars::*;
    #[cfg(test)]
    #[path = "scroll_bars_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "scroll_bars/generation_tests.rs"]
    mod generation_tests;
}
#[cfg(test)]
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "platform"]
pub mod session_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::session_lock::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::io::ErrorKind;
    #[allow(unused_imports)]
    use std::os::fd::AsRawFd;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_wayland::backend::WaylandError;
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_callback::{self, WlCallback};
    #[allow(unused_imports)]
    use rune_wayland::protocol::wl_surface::WlSurface;
    #[allow(unused_imports)]
    use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
    #[allow(unused_imports)]
    use rune_wayland::ext::session_lock::v1::client::ext_session_lock_v1::{
        self, ExtSessionLockV1,
    };
    #[allow(unused_imports)]
    use rune_wayland::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
    #[allow(unused_imports)]
    use winit::raw_window_handle::WaylandDisplayHandle;
    #[allow(unused_imports)]
    use super::layer_shell::{self, SharedGlobals};
    #[allow(unused_imports)]
    use super::layer_shell_machine::connection;
    #[allow(unused_imports)]
    use super::session_lock_machine::{self, Effect, Event, State, SurfaceReject};
    #[allow(unused_imports)]
    use crate::app::shell_hooks::SessionLockEvent;
    #[cfg(test)]
    #[path = "session_lock_tests.rs"]
    pub(crate) mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod session_lock_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::session_lock_machine::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "session_lock_machine_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod shortcuts_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::shortcuts_inhibit::*;
    #[cfg(test)]
    #[path = "shortcuts_inhibit/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod text_scale {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::text_scale::*;
    #[cfg(test)]
    #[path = "text_scale_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "platform"]
pub mod wayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::wayland::*;
    #[cfg(test)]
    #[path = "wayland/axis_value120_tests.rs"]
    mod axis_value120_tests;
    #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[path = "wayland/wire_test_support.rs"]
    #[allow(unsafe_code)]
    pub(crate) mod wire_test_support;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::activation::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "wayland/activation_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod appmenu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::appmenu::*;
        #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[path = "wayland/appmenu_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod backdrop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::backdrop::*;
        #[cfg(test)]
        #[path = "wayland/backdrop/tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "wayland/backdrop/material_tests.rs"]
        mod material_tests;
        #[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[path = "wayland/backdrop/wire_tests.rs"]
        mod wire_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod drag_source {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::drag_source::*;
        #[cfg(test)]
        #[path = "wayland/drag_source/machine_tests.rs"]
        mod machine_tests;
        #[cfg(test)]
        #[path = "wayland/drag_source/icon_tests.rs"]
        mod icon_tests;
        #[cfg(test)]
        #[path = "wayland/drag_source/file_transfer_tests.rs"]
        mod file_transfer_tests;
        #[cfg(all(test, target_os = "linux"))]
        #[path = "wayland/drag_source/sway_e2e_tests.rs"]
        #[allow(unsafe_code)]
        mod sway_e2e_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod drop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::drop::*;
        #[cfg(test)]
        #[path = "wayland/drop/tests.rs"]
        mod tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod app_drag {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::app_drag::*;
            #[allow(unused_imports)]
            use std::collections::hash_map::{Entry, RandomState};
            #[allow(unused_imports)]
            use std::hash::BuildHasher;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicU64, Ordering};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use super::machine::{
                DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, OfferId, SelectedAction, SurfaceId,
                WindowToken,
            };
            #[allow(unused_imports)]
            use rune_el::app_drag::AppDragId;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[cfg(test)]
            #[path = "wayland/drop/app_drag_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod binding {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::binding::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[cfg(test)]
            #[path = "wayland/drop/binding_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::drop::wire::*;
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[allow(unused_imports)]
            use std::os::fd::AsFd;
            #[allow(unused_imports)]
            use std::sync::{Arc, mpsc};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_wayland::backend::Backend;
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_buffer::{self, WlBuffer};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_compositor::{self, WlCompositor};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_device::{self, WlDataDevice};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_offer::{self, WlDataOffer};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::{self, WlRegistry};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_seat::{self, WlSeat};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_shm::{self, WlShm};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_shm_pool::{self, WlShmPool};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::{self, WlSurface};
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
            #[allow(unused_imports)]
            use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
            #[allow(unused_imports)]
            use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[allow(unused_imports)]
            use super::machine::{
                self, Effect, Event, OfferId, OfferSet, ReadOutcome, ReadPhase,
                SelectedAction, State, SurfaceId, WindowMap, WindowToken,
            };
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
            #[allow(unused_imports)]
            use super::watch::{
                WakePool, destroy_globals, has_viewporter_global, seat_globals, wayland_ids,
                wayland_surface_id,
            };
            #[allow(unused_imports)]
            use rune_transfer::drag_out::DragOutcome;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::icon::PreparedIcon;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::machine::DragId;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::mime::OfferedMime;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::report_done;
            #[allow(unused_imports)]
            use crate::platform::wayland::serial;
            #[allow(unused_imports)]
            use crate::platform::wayland::drag_source::wire::{Done, DragSourceWire};
            #[allow(unused_imports)]
            use crate::runtime::Waker;
            #[allow(unused_imports)]
            use crate::window::FileStep;
            #[allow(unused_imports)]
            use app_drag::AppDragWire;
            #[allow(unused_imports)]
            use clipboard::{ClipboardWorker, OwnedClipboard};
            #[cfg(test)]
            #[path = "wayland/drop/wire/wake_tests.rs"]
            mod wake_tests;
            #[cfg(test)]
            #[doc(hidden)]
            #[path = "."]
            pub mod app_drag {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::platform::wayland::drop::wire::app_drag::*;
                #[allow(unused_imports)]
                use rune_core::fx::FxHashMap;
                #[allow(unused_imports)]
                use rune_wayland::backend::ObjectId;
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_data_device_manager::DndAction;
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
                #[allow(unused_imports)]
                use rune_wayland::protocol::wl_surface::WlSurface;
                #[allow(unused_imports)]
                use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
                #[allow(unused_imports)]
                use super::super::app_drag::{
                    self, AppDragStep, AppDragStepMap, Effect as AdEffect, Event as AdEvent, State as AdState,
                    next_private_mime,
                };
                #[allow(unused_imports)]
                use super::super::machine::{Event, OfferId, OfferInfo, SelectedAction, SurfaceId, WindowToken};
                #[allow(unused_imports)]
                use super::super::watch::{wayland_ids, wayland_surface_id};
                #[allow(unused_imports)]
                use super::{CONTROLLERS, Controller, QueueState};
                #[allow(unused_imports)]
                use rune_el::app_drag::AppDragId;
                #[allow(unused_imports)]
                use crate::platform::wayland::serial;
                #[cfg(test)]
                #[path = "wayland/drop/wire/app_drag_tests.rs"]
                #[allow(unsafe_code)]
                mod tests;
            }
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod flash {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::flash::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use super::activation::StartFlush;
        #[cfg(test)]
        #[path = "wayland/flash_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod foreign {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::foreign::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "wayland/foreign_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[cfg(all(any(test, feature = "native-file-dialog"), target_os = "linux"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::foreign::wire::*;
            #[allow(unused_imports)]
            use std::cell::{Cell, RefCell};
            #[allow(unused_imports)]
            use std::collections::hash_map::Entry;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use raw_window_handle::{
                RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
            };
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_wayland::backend::{Backend, ObjectId};
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::WlRegistry;
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::WlSurface;
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use super::{Effect, Event, State, step};
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::drop::watch::destroy_globals;
            #[allow(unused_imports)]
            use crate::platform::wayland::transient::wire::{
                ForeignQueue, ForeignSlot, noop_wayland_dispatch,
            };
            #[cfg(test)]
            #[path = "wayland/foreign/wire_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod output {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::output::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[cfg(test)]
        #[path = "wayland/output_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::pointer::*;
        #[allow(unused_imports)]
        use std::sync::{Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[cfg(test)]
        #[path = "wayland/pointer_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod presentation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::presentation::*;
        #[cfg(test)]
        #[path = "wayland/presentation/tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod primary_selection {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::primary_selection::*;
        #[cfg(all(test, target_os = "linux"))]
        #[path = "wayland/primary_selection/sway_e2e_tests.rs"]
        #[allow(unsafe_code)]
        mod sway_e2e_tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::primary_selection::machine::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_transfer::clipboard::mime;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use crate::platform::wayland::pipe::ReadOutcome;
            #[cfg(test)]
            #[path = "wayland/primary_selection/machine_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod serial {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::serial::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use crate::platform::wayland::drop::machine::SurfaceId;
        #[cfg(test)]
        #[path = "wayland/serial_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod teardown {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::teardown::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(test)]
        #[path = "wayland/teardown_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::transient::*;
        #[allow(unused_imports)]
        use crate::window::spec::{TransientOutcome, is_valid_wayland_handle};
        #[cfg(test)]
        #[path = "wayland/transient_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod wire {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::wayland::transient::wire::*;
            #[allow(unused_imports)]
            use std::cell::{Cell, RefCell};
            #[allow(unused_imports)]
            use std::ffi::c_void;
            #[allow(unused_imports)]
            use std::io::ErrorKind;
            #[allow(unused_imports)]
            use std::os::fd::AsRawFd;
            #[allow(unused_imports)]
            use std::ptr::NonNull;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use std::thread::LocalKey;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
            #[allow(unused_imports)]
            use rune_core::fx::{FxHashMap, FxHashSet};
            #[allow(unused_imports)]
            use rune_wayland::backend::{Backend, ObjectId, WaylandError};
            #[allow(unused_imports)]
            use rune_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_callback::{self, WlCallback};
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_registry::WlRegistry;
            #[allow(unused_imports)]
            use rune_wayland::protocol::wl_surface::WlSurface;
            #[allow(unused_imports)]
            use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
            #[allow(unused_imports)]
            use rune_wayland::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
            #[allow(unused_imports)]
            use rune_wayland::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
            #[allow(unused_imports)]
            use rune_wayland::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
            #[allow(unused_imports)]
            use rune_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel;
            #[allow(unused_imports)]
            use winit::platform::wayland::WindowExtWayland;
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use super::{SyncResult, classify_foreign_import, validate_foreign_handle};
            #[allow(unused_imports)]
            use crate::platform::wayland::drain_queue;
            #[allow(unused_imports)]
            use crate::platform::wayland::drop::watch::destroy_globals;
            #[allow(unused_imports)]
            use crate::window::spec::{TransientOutcome, TransientParent};
            #[cfg(test)]
            #[path = "wayland/transient/wire_tests.rs"]
            mod tests;
        }
    }
}
#[cfg(test)]
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "platform"]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32::*;
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{HWND, POINT};
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::*;
    #[allow(unused_imports)]
    use winit::platform::windows::WindowExtWindows;
    #[cfg(test)]
    #[path = "win32/maximize_no_activate_tests.rs"]
    #[allow(unsafe_code)]
    mod maximize_no_activate_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod aspect_ratio {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::aspect_ratio::*;
        #[cfg(test)]
        #[path = "win32/aspect_ratio_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod backdrop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::backdrop::*;
        #[allow(unused_imports)]
        use crate::WindowBackdrop;
        #[cfg(test)]
        #[path = "win32/backdrop_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod clicks {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::clicks::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[cfg(test)]
        #[path = "win32/clicks_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod cloak {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::cloak::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::time::Instant;
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Dwm::{
            DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
        };
        #[cfg(test)]
        #[path = "win32/cloak_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod compositor_clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::compositor_clock::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Threading::{
            CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForSingleObject,
        };
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[cfg(test)]
        #[path = "win32/compositor_clock_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dark_mode {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dark_mode::*;
        #[allow(unused_imports)]
        use std::sync::{Mutex, Once, OnceLock};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED};
        #[cfg(test)]
        #[path = "win32/dark_mode_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dcomp_handover {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dcomp_handover::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[allow(unused_imports)]
        use rune_gpu::win_com::{
            ComInterface, ComUnknown, DxWrapper, Guid, HResult, IDCompositionDevice, IDCompositionTarget,
            IDCompositionVisual,
        };
        #[cfg(test)]
        #[path = "win32/dcomp_handover_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dib {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dib::*;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use super::layered;
        #[cfg(all(test, not(target_os = "windows")))]
        #[allow(unused_imports)]
        use crate::platform::win32_layered as layered;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
            CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
            HRGN, RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, SRCCOPY, SelectClipRgn, SelectObject, SetRectRgn,
        };
        #[cfg(test)]
        #[path = "win32/dib_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod direct_manipulation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::direct_manipulation::*;
        #[allow(unused_imports)]
        use crate::GesturePhase;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "win32/direct_manipulation_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod dpi_drag {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dpi_drag::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            IsWindow, KillTimer, SC_MOVE, SC_SIZE, SWP_NOACTIVATE, SWP_NOZORDER,
            SetTimer, SetWindowPos, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
            WM_NCCALCSIZE, WM_PAINT, WM_SYSCOMMAND, WM_TIMER, WVR_VALIDRECTS,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32Next, Win32ResizeModalHook, WindowExtWindows};
        #[allow(unused_imports)]
        use super::nccalcsize::NcCalcSize;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "win32/dpi_drag_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod drop_target {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::drop_target::*;
        #[cfg(test)]
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        #[path = "."]
        pub mod imp {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::imp::*;
            #[allow(unused_imports)]
            use std::cell::{Cell, RefCell};
            #[allow(unused_imports)]
            use std::collections::hash_map::Entry;
            #[allow(unused_imports)]
            use std::ffi::c_void;
            #[allow(unused_imports)]
            use std::path::PathBuf;
            #[allow(unused_imports)]
            use std::ptr;
            #[allow(unused_imports)]
            use std::sync::atomic::AtomicU32;
            #[allow(unused_imports)]
            use rune_core::com::ole::IDataObject;
            #[allow(unused_imports)]
            use rune_core::com::{
                ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
                iunknown_vtbl_for_slot,
            };
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            use rune_core::machine::Attempt;
            #[allow(unused_imports)]
            use rune_win32::Win32::Foundation::{HWND, POINT, POINTL};
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Ole::{
                DROPEFFECT, DROPEFFECT_NONE, OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
            #[allow(unused_imports)]
            use winit::platform::windows::WindowExtWindows;
            #[cfg(test)]
            #[allow(unused_imports)]
            use rune_transfer::drag_out::{DragOperation, DragOperations};
            #[allow(unused_imports)]
            use crate::el::{DropDescription, DropFeedback};
            #[allow(unused_imports)]
            use crate::platform::win32::win_com::shell::{
                CLSID_DRAG_DROP_HELPER, IDropTarget, IDropTargetHelper, IDropTargetVtbl,
            };
            #[allow(unused_imports)]
            use crate::window::FileStep;
            #[cfg(test)]
            #[allow(unused_imports)]
            use super::ole::{MK_ALT, build_drop_description, drop_description_format, write_wide_fixed};
            #[allow(unused_imports)]
            use super::ole::{
                OleApartment, guard_com, hdrop_paths, mods_from_key_state, operation_from_effect,
                operations_from_effect, read_allowed, resolve_effect, write_drop_description, write_effect,
            };
            #[allow(unused_imports)]
            use super::session::{DescriptionPost, EndedSession, EnterInput, HelperEnterPost, SessionMachine};
            #[cfg(test)]
            #[path = "win32/drop_target_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        #[path = "."]
        pub mod promise {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::promise::*;
            #[allow(unused_imports)]
            use std::io::{self, Write};
            #[allow(unused_imports)]
            use std::path::{Path, PathBuf};
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use rune_core::com::ole::{IDataObject, IStream};
            #[allow(unused_imports)]
            use rune_core::com::{ComPtr, HResult};
            #[allow(unused_imports)]
            use rune_win32::Win32::Foundation::{DV_E_FORMATETC, DV_E_LINDEX};
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Com::{
                DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL, TYMED_ISTREAM,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW};
            #[allow(unused_imports)]
            use crate::platform::win32::win_com::OleMediumGuard as MediumGuard;
            #[allow(unused_imports)]
            use crate::platform::win32::win_com::shell::{data_get_data, data_query_get_data, stream_read};
            #[allow(unused_imports)]
            use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
            #[allow(unused_imports)]
            use rune_transfer::drag_out::promise::{
                sanitize_promise_name, sweep_stale_staging_dirs_in, unique_sanitized_names,
            };
            #[allow(unused_imports)]
            use rune_transfer::drag_out::windows_promise::{
                file_contents_format, file_descriptor_format, rune_promise_marker_format,
            };
            #[cfg(test)]
            #[path = "win32/drop_target/promise_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        #[path = "."]
        pub mod session {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::session::*;
            #[allow(unused_imports)]
            use rune_core::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use rune_transfer::drag_out::{DragOperation, DragOperations};
            #[allow(unused_imports)]
            use crate::el::{DropDescription, DropFeedback};
            #[cfg(test)]
            #[path = "win32/drop_target/session_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::frame::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, SHAppBarMessage};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::*;
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32ChromeHook, Win32Next, WindowExtWindows};
        #[allow(unused_imports)]
        use crate::runtime::{DragHit, DragHitKind, drag_hit_at};
        #[allow(unused_imports)]
        use crate::titlebar::{Caption, CaptionButton, CaptionState};
        #[allow(unused_imports)]
        use procedure::handle_message;
        #[cfg(test)]
        #[path = "win32/frame_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod input_pane {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::input_pane::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "win32/input_pane_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod layered {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::layered::*;
        #[allow(unused_imports)]
        use crate::{KeyPolicy, OverlayInput};
        #[cfg(test)]
        #[path = "win32/layered_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod minmaxinfo {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::minmaxinfo::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::LPARAM;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::MINMAXINFO;
        #[cfg(test)]
        #[path = "win32/minmaxinfo_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod nccalcsize {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::nccalcsize::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{LPARAM, RECT};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::NCCALCSIZE_PARAMS;
        #[cfg(test)]
        #[path = "win32/nccalcsize_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::opacity::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
            WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };
        #[cfg(test)]
        #[path = "win32/opacity_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod overlay_window {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::overlay_window::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::*;
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32Next, Win32OverlayHook, WindowExtWindows, set_hwnd_overlay_hook};
        #[allow(unused_imports)]
        use super::{
            clicks, cloak, dark_mode, hwnd, last_error, layered, pointer_position, press_point,
            set_hwnd_exclude_from_capture, touch_input,
        };
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use crate::{OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};
        #[cfg(test)]
        #[path = "win32/overlay_window_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod paint_wake {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::paint_wake::*;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            GetUpdateRect, RDW_INTERNALPAINT, RDW_NOINTERNALPAINT, RedrawWindow,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::IsWindow;
        #[cfg(test)]
        #[path = "win32/paint_wake_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod placement {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::placement::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, POINT, RECT};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
            MonitorFromWindow,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
            IsIconic, IsZoomed, SIZE_RESTORED, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
            SetWindowPos, ShowWindow, WINDOWPLACEMENT, WM_SIZE, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
            WS_MAXIMIZE,
        };
        #[cfg(test)]
        #[path = "win32/placement_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::pointer::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_win32::Win32::{Foundation::{ERROR_ACCESS_DENIED, GetLastError, LPARAM, LRESULT, POINT, RECT, WPARAM}, UI::WindowsAndMessaging::*};
        #[allow(unused_imports)]
        use crate::input::pointer_observer::{FollowMode, Observer};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "win32/pointer_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod press_point {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::press_point::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use winit::platform::windows::WindowExtWindows;
        #[cfg(test)]
        #[path = "win32/press_point_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod touch_input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::touch_input::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GetMessageExtraInfo, GetSystemMetrics, NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
            POINTER_INPUT_TYPE, SM_CONVERTIBLESLATEMODE, SM_DIGITIZER, SM_MAXIMUMTOUCHES, SM_MOUSEPRESENT,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32PenInfo, Win32PointerSample, Win32TouchInfo};
        #[allow(unused_imports)]
        use crate::runtime::PrimaryPointer;
        #[cfg(test)]
        #[path = "win32/touch_input_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod vblank_clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::vblank_clock::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex};
        #[allow(unused_imports)]
        use crate::window::Win32ClockKind;
        #[cfg(test)]
        #[path = "win32/vblank_clock_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod window_options {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::window_options::*;
        #[cfg(test)]
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use rune_core::com::{ComPtr, co_create};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
            CoUninitialize,
        };
        #[allow(unused_imports)]
        use super::win_com::shell::{CLSID_TASKBAR_LIST, ITaskbarList};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
            WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{RegisterWindowMessageW, WM_NCDESTROY};
        #[allow(unused_imports)]
        use winit::platform::windows::{WindowExtWindows, set_hwnd_skip_taskbar_reapply};
        #[cfg(test)]
        #[path = "win32/window_options_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod winrt {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::winrt::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[cfg(test)]
        #[path = "win32/winrt_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod wm_paste {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::wm_paste::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use winit::platform::windows::{
            WindowExtWindows, set_hwnd_paste_waker, take_hwnd_pending_pastes,
        };
        #[cfg(test)]
        #[path = "win32/wm_paste_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_aspect_ratio {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_aspect_ratio::*;
    #[cfg(test)]
    #[path = "win32/aspect_ratio_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_backdrop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_backdrop::*;
    #[allow(unused_imports)]
    use crate::WindowBackdrop;
    #[cfg(test)]
    #[path = "win32/backdrop_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_clicks {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_clicks::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[cfg(test)]
    #[path = "win32/clicks_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_direct_manipulation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_direct_manipulation::*;
    #[allow(unused_imports)]
    use crate::GesturePhase;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "win32/direct_manipulation_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_drop_target_session {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target_session::*;
    #[allow(unused_imports)]
    use rune_core::machine::{Attempt, Seq};
    #[allow(unused_imports)]
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    #[allow(unused_imports)]
    use crate::el::{DropDescription, DropFeedback};
    #[cfg(test)]
    #[path = "win32/drop_target/session_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_input_pane {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_input_pane::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "win32/input_pane_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_layered {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_layered::*;
    #[allow(unused_imports)]
    use crate::{KeyPolicy, OverlayInput};
    #[cfg(test)]
    #[path = "win32/layered_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_paint_wake {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_paint_wake::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HWND;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Graphics::Gdi::{
        GetUpdateRect, RDW_INTERNALPAINT, RDW_NOINTERNALPAINT, RedrawWindow,
    };
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::IsWindow;
    #[cfg(test)]
    #[path = "win32/paint_wake_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_post_frame_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_post_frame_machine::*;
    #[allow(unused_imports)]
    use core::time::Duration;
    #[cfg(test)]
    #[path = "../window/win32/post_frame_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows"), not(target_arch = "wasm32")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_vblank_clock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_vblank_clock::*;
    #[allow(unused_imports)]
    use std::sync::{Arc, Condvar, Mutex};
    #[allow(unused_imports)]
    use crate::window::Win32ClockKind;
    #[cfg(test)]
    #[path = "win32/vblank_clock_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_winrt {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_winrt::*;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[cfg(test)]
    #[path = "win32/winrt_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_dib {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_dib::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use super::layered;
    #[cfg(all(test, not(target_os = "windows")))]
    #[allow(unused_imports)]
    use crate::platform::win32_layered as layered;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HWND;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
        CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
        HRGN, RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, SRCCOPY, SelectClipRgn, SelectObject, SetRectRgn,
    };
    #[cfg(test)]
    #[path = "win32/dib_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_drop_target {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target::*;
    #[cfg(test)]
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
    pub mod imp {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_drop_target::imp::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::collections::hash_map::Entry;
        #[allow(unused_imports)]
        use std::ffi::c_void;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::ptr;
        #[allow(unused_imports)]
        use std::sync::atomic::AtomicU32;
        #[allow(unused_imports)]
        use rune_core::com::ole::IDataObject;
        #[allow(unused_imports)]
        use rune_core::com::{
            ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
            iunknown_vtbl_for_slot,
        };
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use rune_core::machine::Attempt;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, POINT, POINTL};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Ole::{
            DROPEFFECT, DROPEFFECT_NONE, OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
        #[allow(unused_imports)]
        use winit::platform::windows::WindowExtWindows;
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_transfer::drag_out::{DragOperation, DragOperations};
        #[allow(unused_imports)]
        use crate::el::{DropDescription, DropFeedback};
        #[allow(unused_imports)]
        use crate::platform::win32::win_com::shell::{
            CLSID_DRAG_DROP_HELPER, IDropTarget, IDropTargetHelper, IDropTargetVtbl,
        };
        #[allow(unused_imports)]
        use crate::window::FileStep;
        #[cfg(test)]
        #[allow(unused_imports)]
        use super::ole::{MK_ALT, build_drop_description, drop_description_format, write_wide_fixed};
        #[allow(unused_imports)]
        use super::ole::{
            OleApartment, guard_com, hdrop_paths, mods_from_key_state, operation_from_effect,
            operations_from_effect, read_allowed, resolve_effect, write_drop_description, write_effect,
        };
        #[allow(unused_imports)]
        use super::session::{DescriptionPost, EndedSession, EnterInput, HelperEnterPost, SessionMachine};
        #[cfg(test)]
        #[path = "win32/drop_target_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
    pub mod promise {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_drop_target::promise::*;
        #[allow(unused_imports)]
        use std::io::{self, Write};
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_core::com::ole::{IDataObject, IStream};
        #[allow(unused_imports)]
        use rune_core::com::{ComPtr, HResult};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{DV_E_FORMATETC, DV_E_LINDEX};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Com::{
            DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL, TYMED_ISTREAM,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW};
        #[allow(unused_imports)]
        use crate::platform::win32::win_com::OleMediumGuard as MediumGuard;
        #[allow(unused_imports)]
        use crate::platform::win32::win_com::shell::{data_get_data, data_query_get_data, stream_read};
        #[allow(unused_imports)]
        use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        #[allow(unused_imports)]
        use rune_transfer::drag_out::promise::{
            sanitize_promise_name, sweep_stale_staging_dirs_in, unique_sanitized_names,
        };
        #[allow(unused_imports)]
        use rune_transfer::drag_out::windows_promise::{
            file_contents_format, file_descriptor_format, rune_promise_marker_format,
        };
        #[cfg(test)]
        #[path = "win32/drop_target/promise_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
    pub mod session {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_drop_target::session::*;
        #[allow(unused_imports)]
        use rune_core::machine::{Attempt, Seq};
        #[allow(unused_imports)]
        use rune_transfer::drag_out::{DragOperation, DragOperations};
        #[allow(unused_imports)]
        use crate::el::{DropDescription, DropFeedback};
        #[cfg(test)]
        #[path = "win32/drop_target/session_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_slot {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_slot::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::Ordering;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HANDLE;
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Threading::PTP_WAIT;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use tp_wait::{
        BoundHandle, DirectDebit, MAX_TICKET, PollOnce, RepayResult, ReusableTpWait, WAIT_PENDING,
        WAIT_SIGNALLED, WAIT_TIMED_OUT, consume_or_mark_unpaid, poll_once, repay_surplus,
        unpack_result,
    };
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use tp_wait::{TpContext, WAIT_FAILED_OUTCOME, pack_result, relative_filetime, tp_wait_callback};
    #[cfg(test)]
    #[path = "../window/win32/slot_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(test)]
    #[path = "../window/win32/slot_tp_tests.rs"]
    mod tp_tests;
}
#[cfg(test)]
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "platform"]
pub mod win32_handover {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_handover::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use super::cpu_frame::{Cpu, Shown};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::dcomp_handover::Handover;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::dib::{Dib, free_later};
    #[allow(unused_imports)]
    use crate::gpu::fallback::Policy;
    #[allow(unused_imports)]
    use crate::render::cpu_boot::NeedsGpu;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error, with_wine_hwnd_hint};
    #[allow(unused_imports)]
    use crate::window::CpuFirst;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::WakeEvent;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::host::{CompositorFrame, Host};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::surface::{FRAME_LATENCY, Win, acquire, configure_checked, drawable_size, effective_srgb_blend_for_config, is_wide_color_config, max_surface_dim, reblend_core, rebuild_renderer_core, surface_config_with_present_mode};
    #[cfg_attr(not(any(target_os = "windows", test)), allow(unused_imports))]
    #[allow(unused_imports)]
    use waiting::{WaitingTurn, waiting_turn};
    #[cfg(test)]
    #[path = "../window/win32/handover_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "../window/win32/handover_gpu_tests.rs"]
    mod gpu_tests;
}
#[cfg(test)]
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)]
#[path = "platform"]
pub mod x11 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::activation::*;
        #[cfg(test)]
        #[path = "x11/activation_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod appmenu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::appmenu::*;
        #[cfg(test)]
        #[path = "x11/appmenu_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod aspect_ratio {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::aspect_ratio::*;
        #[cfg(test)]
        #[path = "x11/aspect_ratio_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod drag_source {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::drag_source::*;
        #[cfg(test)]
        #[path = "x11/drag_source/protocol_tests.rs"]
        mod protocol_tests;
        #[cfg(test)]
        #[path = "x11/drag_source/setup_tests.rs"]
        mod setup_tests;
        #[cfg(test)]
        #[path = "x11/drag_source/tests.rs"]
        mod tests;
        #[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        #[path = "x11/drag_source/wire_tests.rs"]
        mod wire_tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::x11::drag_source::machine::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use super::protocol::{XdndAction, XdndAtoms, point_in_rect};
            #[allow(unused_imports)]
            use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutcome};
            #[cfg(test)]
            #[path = "x11/drag_source/machine/helper_tests.rs"]
            mod helper_tests;
        }
    }
    #[cfg(test)]
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod overlay {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::overlay::*;
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use winit::platform::x11::{self as rw_x11, WindowExtX11, X11ConnectionHandle};
        #[allow(unused_imports)]
        use rune_x11::xproto::Rectangle;
        #[cfg(test)]
        #[path = "x11/overlay_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod query {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::query::*;
        #[allow(unused_imports)]
        use std::sync::Mutex;
        #[cfg(test)]
        #[path = "x11/query_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod resize_sync {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::resize_sync::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "x11/resize_sync_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod skip_taskbar {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::skip_taskbar::*;
        #[cfg(test)]
        #[path = "x11/skip_taskbar_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::transient::*;
        #[allow(unused_imports)]
        use crate::window::spec::TransientOutcome;
        #[cfg(test)]
        #[path = "x11/transient_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod window_menu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::window_menu::*;
        #[cfg(test)]
        #[path = "x11/window_menu_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod wm_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::wm_state::*;
        #[allow(unused_imports)]
        use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
        #[cfg(test)]
        #[path = "x11/wm_state_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod xwayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::xwayland::*;
        #[allow(unused_imports)]
        use crate::NativeDisplayId;
        #[cfg(test)]
        #[path = "x11/xwayland_tests.rs"]
        mod tests;
    }
}
