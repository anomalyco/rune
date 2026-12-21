// Split `platform` facade chunk 1 included by `platform_desktop.rs`.

#[cfg(all(test, not(target_os = "windows")))]
#[allow(unsafe_code)]
#[path = "win32/maximize_no_activate_tests.rs"]
mod win32_maximize_no_activate_tests;
#[doc(hidden)]
#[path = "."]
pub mod accent {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::accent::*;
    #[cfg(any(target_os = "windows", target_os = "android", test))]
    #[allow(unused_imports)]
    use crate::Color;
    #[path = "accent/tests.rs"]
    mod tests;
}
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "."]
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
    #[allow(unsafe_code)]
    #[path = "activation_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod app_icon {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::app_icon::*;
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[allow(unused_imports)]
    use std::sync::Mutex;
    #[cfg(target_os = "macos")]
    #[allow(unused_imports)]
    use mac::apply;
    #[path = "app_icon_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod caret_blink {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::caret_blink::*;
    #[path = "caret_blink_tests.rs"]
    mod tests;
}
#[cfg(any(target_os = "linux", target_os = "macos", all(test, not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[path = "."]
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
    #[path = "cpu_frames_tests.rs"]
    mod tests;
    #[cfg(any(target_os = "macos", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::cpu_frames::macos::*;
        #[allow(unused_imports)]
        use super::{Canvas, Put, bounds};
        #[allow(unsafe_code)]
        #[path = "cpu_frames/macos_tests.rs"]
        mod tests;
    }
    #[cfg(all(target_os = "linux", feature = "x11"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod x11 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::cpu_frames::x11::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod shm {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::cpu_frames::x11::shm::*;
            #[allow(unused_imports)]
            use std::ptr::NonNull;
            #[allow(unused_imports)]
            use rune_x11::{XcbConn, shm};
            #[path = "cpu_frames/x11/shm_tests.rs"]
            mod tests;
        }
    }
}
#[doc(hidden)]
#[path = "."]
pub mod desktop_settings {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::desktop_settings::*;
    #[path = "desktop_settings_tests.rs"]
    mod tests;
}
#[cfg(target_os = "macos")]
#[doc(hidden)]
#[path = "."]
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
    #[path = "display_link/tests.rs"]
    mod tests;
}
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "."]
pub mod display_link_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::display_link_machine::*;
    #[path = "display_link_machine_tests.rs"]
    mod tests;
    #[path = "display_link_power_tests.rs"]
    mod power_tests;
}
#[cfg(any(test, target_os = "macos"))]
#[doc(hidden)]
#[path = "."]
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
    #[allow(unsafe_code)]
    #[path = "promotion_tests.rs"]
    mod tests;
    #[path = "promotion/reassert_tests.rs"]
    mod reassert_tests;
    #[path = "promotion/watchdog_tests.rs"]
    mod watchdog_tests;
}
#[doc(hidden)]
#[path = "."]
pub mod foreground {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::foreground::*;
    #[allow(unused_imports)]
    use crate::raw_window_handle::RawWindowHandle;
    #[allow(unused_imports)]
    use rune_el::runtime_pods::foreground::{is_thread_capturing, record_request};
    #[path = "foreground_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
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
    #[path = "hour_cycle_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod idle_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::idle_inhibit::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use machine::{Effect, Event, State, step};
    #[path = "idle_inhibit/tests.rs"]
    mod tests;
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
        #[path = "idle_inhibit/ios_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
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
    #[path = "image_pages/tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod ime {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::ime::*;
    #[path = "ime_tests.rs"]
    mod tests;
    #[path = "ime/isolation_tests.rs"]
    mod isolation_tests;
    #[path = "ime/windows_composition_tests.rs"]
    mod windows_composition_tests;
    #[path = "ime/windows_candidate_tests.rs"]
    mod windows_candidate_tests;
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
        #[path = "ime/windows_suppress_tests.rs"]
        mod suppress_tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod languages {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::languages::*;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[path = "languages_tests.rs"]
    mod tests;
}
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod layer_shell {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell::*;
    #[allow(unused_imports)]
    use std::ptr::NonNull;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::Arc;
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
    #[allow(unused_imports)]
    use keymap::feed_compose;
    #[path = "layer_shell/xkb_tests.rs"]
    mod xkb_tests;
    #[path = "layer_shell/bar_dock_tests.rs"]
    mod bar_dock_tests;
    #[path = "layer_shell/configure_tests.rs"]
    mod configure_tests;
    #[allow(unsafe_code)]
    #[path = "layer_shell/dnd_tests.rs"]
    mod dnd_tests;
    #[path = "layer_shell/dnd_routing_tests.rs"]
    mod dnd_routing_tests;
    #[path = "layer_shell_tests.rs"]
    mod tests;
    #[path = "layer_shell/idle_inhibit_tests.rs"]
    mod idle_inhibit_tests;
    #[allow(unsafe_code)]
    #[path = "layer_shell/keys_tests.rs"]
    mod keys_tests;
    #[path = "layer_shell/output_tests.rs"]
    mod output_tests;
    #[path = "layer_shell/outside_tests.rs"]
    mod outside_tests;
    #[path = "layer_shell/scale_tests.rs"]
    mod scale_tests;
    #[path = "layer_shell/shortcuts_inhibit_tests.rs"]
    mod shortcuts_inhibit_tests;
    #[path = "layer_shell/pinch_tests.rs"]
    mod pinch_tests;
    #[path = "layer_shell/pointer_tests.rs"]
    mod pointer_tests;
    #[path = "layer_shell/touch_tests.rs"]
    mod touch_tests;
    #[path = "layer_shell/watch_tests.rs"]
    mod watch_tests;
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
        #[path = "layer_shell/activation_tests.rs"]
        mod tests;
    }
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
        #[path = "layer_shell/globals_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod surface {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell::surface::*;
        #[allow(unused_imports)]
        use super::*;
        #[path = "layer_shell/surface_tests.rs"]
        mod tests;
    }
}
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
#[path = "."]
pub mod layer_shell_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::layer_shell_machine::*;
    #[path = "layer_shell_machine_tests.rs"]
    mod tests;
    #[path = "layer_shell_machine/connection_tests.rs"]
    mod connection_tests;
    #[path = "layer_shell_machine/keyboard_tests.rs"]
    mod keyboard_tests;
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
        #[path = "layer_shell_machine/activation_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod compose_cache {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::compose_cache::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex};
        #[path = "layer_shell_machine/compose_cache_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dnd {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::dnd::*;
        #[path = "layer_shell_machine/dnd_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod frame_callback {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::frame_callback::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/frame_callback_tests.rs"]
        mod tests;
    }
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
        #[path = "layer_shell_machine/globals_pool_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod idle_inhibit {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::idle_inhibit::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/idle_inhibit_tests.rs"]
        mod tests;
    }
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
        #[path = "layer_shell_machine/key_watchdog_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keymap_cache {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::keymap_cache::*;
        #[path = "layer_shell_machine/keymap_cache_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod output {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::output::*;
        #[path = "layer_shell_machine/output_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod outside {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::outside::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::PointerButton;
        #[path = "layer_shell_machine/outside_tests.rs"]
        mod tests;
        #[path = "layer_shell_machine/outside_frame_tests.rs"]
        mod frame_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pinch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::pinch::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/pinch_tests.rs"]
        mod tests;
    }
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
        #[path = "layer_shell_machine/placement_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::pointer::*;
        #[allow(unused_imports)]
        use crate::input::host_events::{CompactOptF32, WheelInput};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/pointer_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod scale {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::scale::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/scale_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shortcuts_inhibit {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::shortcuts_inhibit::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/shortcuts_inhibit_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::layer_shell_machine::text_input::*;
        #[allow(unused_imports)]
        use crate::input::host_events::ImeStep;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "layer_shell_machine/text_input_tests.rs"]
        mod tests;
    }
}
