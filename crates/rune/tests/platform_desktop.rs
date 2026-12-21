//! Split facade integration test harness: desktop `platform` modules and `window::session_lock`.

include!("facade_shim/root.rs");

#[cfg(target_os = "macos")]
#[allow(dead_code, unused_macros, unused_imports)]
#[path = "../src/testing.rs"]
pub(crate) mod testing;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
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
    #[path = "../../tests/facade_shim/platform_layer_shell.rs"]
    pub mod layer_shell;
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_layer_shell_machine.rs"]
    pub mod layer_shell_machine;
    #[cfg(any(test, target_os = "linux"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux_color_scheme {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::linux_color_scheme::*;
        #[cfg(target_os = "linux")]
        #[allow(unused_imports)]
        use std::ffi::CStr;
        #[path = "linux_color_scheme_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod memory_pressure {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::memory_pressure::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "memory_pressure/tests.rs"]
        mod tests;
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_macos.rs"]
    pub mod macos;
    #[cfg(all(test, not(target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos_attention {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos_attention::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[path = "macos/attention_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos_background {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos_background::*;
        #[allow(unsafe_code)]
        #[path = "macos/background_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "macos/display_link_recovery_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos_launch_policy {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::macos_launch_policy::*;
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[path = "macos/launch_policy_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod portal {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::portal::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[path = "portal_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod portal_appearance {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::portal_appearance::*;
        #[allow(unused_imports)]
        use std::sync::{OnceLock, atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering}};
        #[allow(unused_imports)]
        use crate::platform::preferences::{DEFAULT_DOUBLE_CLICK_MS, clamp_double_click_ms};
        #[allow(unused_imports)]
        use crate::platform::text_scale::{DEFAULT as DEFAULT_TEXT_SCALE, from_f64 as text_scale_from_f64};
        #[path = "portal_appearance_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod preferences {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::preferences::*;
        #[allow(unused_imports)]
        use linux_fallback::{parse_kdeglobals_double_click_ms, parse_kdeglobals_reduced_motion, resolve_double_click_fallback};
        #[cfg(any(test, all(target_os = "linux", not(feature = "dbus"))))]
        #[allow(unused_imports)]
        use cached_pref::{CachedDoubleClick, CachedReducedMotion};
        #[path = "preferences_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "ready_signal_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod scroll_bars {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::scroll_bars::*;
        #[path = "scroll_bars_tests.rs"]
        mod tests;
        #[path = "scroll_bars/generation_tests.rs"]
        mod generation_tests;
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "session_lock_tests.rs"]
        pub(crate) mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod session_lock_machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::session_lock_machine::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "session_lock_machine_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_scale {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::text_scale::*;
        #[path = "text_scale_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_wayland.rs"]
    pub mod wayland;
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_win32.rs"]
    pub mod win32;
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_aspect_ratio {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_aspect_ratio::*;
        #[path = "win32/aspect_ratio_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_backdrop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_backdrop::*;
        #[allow(unused_imports)]
        use crate::WindowBackdrop;
        #[path = "win32/backdrop_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_clicks {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_clicks::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "win32/clicks_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_direct_manipulation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_direct_manipulation::*;
        #[allow(unused_imports)]
        use crate::GesturePhase;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "win32/direct_manipulation_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_drop_target_session {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_drop_target_session::*;
        #[allow(unused_imports)]
        use rune_core::machine::{Attempt, Seq};
        #[allow(unused_imports)]
        use rune_transfer::drag_out::{DragOperation, DragOperations};
        #[allow(unused_imports)]
        use crate::el::{DropDescription, DropFeedback};
        #[path = "win32/drop_target/session_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_input_pane {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_input_pane::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "win32/input_pane_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_layered {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_layered::*;
        #[allow(unused_imports)]
        use crate::{KeyPolicy, OverlayInput};
        #[path = "win32/layered_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "win32/paint_wake_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_post_frame_machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_post_frame_machine::*;
        #[allow(unused_imports)]
        use core::time::Duration;
        #[path = "../window/win32/post_frame_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows"), not(target_arch = "wasm32")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_vblank_clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_vblank_clock::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex};
        #[allow(unused_imports)]
        use crate::window::Win32ClockKind;
        #[path = "win32/vblank_clock_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32_winrt {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32_winrt::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unsafe_code)]
        #[path = "win32/winrt_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "win32/dib_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_win32_drop_target.rs"]
    pub mod win32_drop_target;
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "../window/win32/slot_tests.rs"]
        mod tests;
        #[path = "../window/win32/slot_tp_tests.rs"]
        mod tp_tests;
    }
    #[cfg(all(test, not(target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "../window/win32/handover_tests.rs"]
        mod tests;
        #[path = "../window/win32/handover_gpu_tests.rs"]
        mod gpu_tests;
    }
    #[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/platform_x11.rs"]
    pub mod x11;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod session_lock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::session_lock::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
        #[allow(unused_imports)]
        use super::WakeEvent;
        #[allow(unused_imports)]
        use super::shell_hooks::{self, HandleState, HubCommand, OnSessionLockEvent, SessionLockEvent};
        #[allow(unused_imports)]
        use crate::platform::session_lock_machine::{self, Effect, Event, State};
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[allow(unused_imports)]
        use crate::platform::session_lock::{SessionLockWire, UNLOCK_SYNC_EXIT_TIMEOUT, WireOutcome};
        #[path = "session_lock_tests.rs"]
        mod tests;
    }
}
