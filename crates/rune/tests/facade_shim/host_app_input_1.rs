// Split facade chunk 1 included by `host_app_input.rs`.

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/app"]
pub mod app {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use app_args::{app_id_in, set_app_id_in};
    #[cfg(target_arch = "wasm32")]
    #[allow(unused_imports)]
    use crate::platform::target_hooks::{PendingWebOverlay, WebOverlayDefaults};
    #[path = "active_trim_tests.rs"]
    mod active_trim_tests;
    #[path = "app_hide_tests.rs"]
    mod app_hide_tests;
    #[path = "app_id_tests.rs"]
    mod app_id_tests;
    #[path = "service_tests.rs"]
    mod service_tests;
    #[path = "memory_tests.rs"]
    mod memory_tests;
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(test, not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    #[path = "try_run_tests.rs"]
    mod try_run_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod config {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::config::*;
        #[allow(unused_imports)]
        use crate::el::Tx;
        #[allow(unused_imports)]
        use rune_el::popup_menu::PopupMenuRequest;
        #[path = "config_inline_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod requests {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::requests::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use std::num::NonZeroU64;
        #[allow(unused_imports)]
        use std::sync::{Mutex, Weak};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[path = "drain_tests.rs"]
        mod drain_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod saved_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::saved_state::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[path = "saved_state_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod web_island {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::web_island::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use crate::edit::KeyEvent;
        #[allow(unused_imports)]
        use crate::el::{El, Tx};
        #[allow(unused_imports)]
        use crate::runtime::Cx;
        #[path = "web_island_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod headless_run {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::headless_run::*;
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[allow(unused_imports)]
        use std::sync::RwLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use crate::edit::KeyEvent;
        #[path = "headless_run_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shared_runtime {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::shared_runtime::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod headless {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::app::shared_runtime::headless::*;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use super::SharedWindowDefaults;
            #[allow(unused_imports)]
            use super::window_parts::shared_window_parts;
            #[allow(unused_imports)]
            use crate::runtime::driver::HeadlessSharedDriver;
            #[allow(unused_imports)]
            use crate::runtime::{Env, Runtime, RuntimeCore, RuntimeHooks};
            #[allow(unused_imports)]
            use crate::{CloseResponse, KeyEvent, SharedWindowSpec, Tx, WindowHandle};
            #[allow(unused_imports)]
            use secondary::HeadlessSecondaryExt;
            #[path = "shared_runtime/headless_focus_tests.rs"]
            mod focus_tests;
            #[path = "shared_runtime/headless_handle_tests.rs"]
            mod handle_tests;
            #[path = "shared_runtime/headless_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod headless_lifecycle {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::app::shared_runtime::headless_lifecycle::*;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use super::headless::{HeadlessSecondaryOps, HeadlessSharedExt};
            #[allow(unused_imports)]
            use crate::app::{QuitCleanupHook, QuitRequestHook};
            #[allow(unused_imports)]
            use crate::el::Shell;
            #[allow(unused_imports)]
            use crate::quit::cleanup::CleanupBarrier;
            #[allow(unused_imports)]
            use crate::quit::{ScopedQuit, with_scoped_quit};
            #[allow(unused_imports)]
            use crate::runtime::Runtime;
            #[allow(unused_imports)]
            use crate::runtime::driver::HeadlessLifecycleDriver;
            #[allow(unused_imports)]
            use crate::{CloseResponse, QuitCleanupStatus, QuitReason, QuitResponse, Tx};
            #[path = "shared_runtime/headless_on_ready_tests.rs"]
            mod on_ready_tests;
            #[path = "shared_runtime/headless_quit_cleanup_tests.rs"]
            mod quit_cleanup_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod headless_stepper {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::headless_stepper::*;
        #[cfg(any(feature = "tooling", feature = "devtools", test))]
        #[doc(hidden)]
        #[path = "."]
        pub mod stepper {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::app::headless_stepper::stepper::*;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use crate::app::App;
            #[allow(unused_imports)]
            use crate::render::Gpu;
            #[allow(unused_imports)]
            use super::rgba::HeadlessStepperConfig;
            #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
            #[allow(unused_imports)]
            use std::{cell::RefCell, rc::Rc, time::Duration};
            #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
            #[allow(unused_imports)]
            use crate::{
                compose::Compositor,
                el::Tx,
                frame::{encoded::FrameReports, stage::HostObservability},
                render::{
                    OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, surface_alpha::AlphaSurface,
                },
                runtime::{Env, Runtime},
                app::{CaptureEncode, FrameSink},
            };
            #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
            #[allow(unused_imports)]
            use super::{
                HeadlessWake,
                gpu_sink::{CapturePlan, GpuSinkDriver, resolve_capture_plan},
                rgba::{HeadlessPixelFormat, LinearRgbaFrame, RgbaFrame},
                timings::{PassTimings, StageAccumulator},
            };
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)))]
            #[allow(unused_imports)]
            use super::timings::GpuTimer;
            #[path = "headless_stepper/stepper/sinks_tests.rs"]
            mod sinks_tests;
        }
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/frame"]
pub mod frame {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::frame::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod after_presented {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::after_presented::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "after_presented_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod capture {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::capture::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, mpsc};
        #[allow(unused_imports)]
        use crate::Tx;
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[allow(unused_imports)]
        use decode::{decode_region_to_straight_linear, decode_region_to_straight_rgba};
        #[path = "capture_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod decode {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::frame::capture::decode::*;
            #[allow(unused_imports)]
            use super::CaptureError;
            #[path = "capture/decode_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::clock::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use rune_motion::TrackId;
        #[path = "clock_walk_tests.rs"]
        mod walk_tests;
        #[path = "clock_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod encoded {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::encoded::*;
        #[path = "encoded_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod host_step {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::host_step::*;
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer};
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::Missed;
        #[path = "host_step_tests.rs"]
        mod tests;
    }
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)]
    #[path = "."]
    pub mod live_log {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::live_log::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::io::Write;
        #[allow(unused_imports)]
        use super::host_clock::now_ns;
        #[allow(unused_imports)]
        use super::profile::{PHASES, ThreadCpuMark, thread_cpu_mark};
        #[path = "live_log_tests.rs"]
        mod tests;
    }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    static METAL_HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[doc(hidden)]
    #[path = "."]
    pub mod present_time {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::present_time::*;
        #[cfg(any(feature = "json", target_arch = "wasm32", test))]
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[cfg(any(feature = "json", target_arch = "wasm32", test))]
        #[allow(unused_imports)]
        use std::fmt::Write as _;
        #[cfg(any(feature = "json", target_arch = "wasm32", test))]
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(any(feature = "json", target_arch = "wasm32", test))]
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unsafe_code)]
        #[path = "present_time_tests.rs"]
        mod tests;
        #[path = "present_time_walk_tests.rs"]
        mod walk_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod presented {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::presented::*;
        #[allow(unsafe_code)]
        #[path = "presented_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod profile {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::profile::*;
        #[cfg(all(test, feature = "frame-profile"))]
        #[path = "profile_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod stage {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::stage::*;
        #[path = "fast_paths_tests.rs"]
        mod fast_paths_tests;
        #[path = "observability_tests.rs"]
        mod observability_tests;
        #[path = "stage_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod surface_stats {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::frame::surface_stats::*;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface_stats_inline_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/input"]
pub mod input {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod chord {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::chord::*;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "chord_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod cursor {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::cursor::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod image {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::input::cursor::image::*;
            #[cfg(any(target_arch = "wasm32", test))]
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(unused_imports)]
            use std::num::NonZeroU64;
            #[allow(unused_imports)]
            use crate::cursor::{CursorImage, CursorSource};
            #[cfg(any(target_arch = "wasm32", feature = "png", test))]
            #[allow(unused_imports)]
            use crate::cursor::MAX_SIDE;
            #[allow(unsafe_code)]
            #[path = "cursor/image_tests.rs"]
            mod tests;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod os {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::input::cursor::os::*;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(unused_imports)]
            use std::time::Duration;
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[allow(unused_imports)]
            use winit::window::{CursorIcon, Window};
            #[allow(unused_imports)]
            use crate::el::Cursor;
            #[cfg(target_arch = "wasm32")]
            #[allow(unused_imports)]
            use crate::cursor::web as images;
            #[path = "cursor/os_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dead_key {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::dead_key::*;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use winit::keyboard::{Key as WKey, NamedKey};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "dead_key_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod host_events {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::host_events::*;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use winit::event::{ElementState, MouseScrollDelta, TouchPhase};
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use winit::keyboard::{ModifiersState, PhysicalKey};
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, Unhandled};
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use crate::window::{
            consumed_mods_for_key, key_base_from, key_without_modifiers_ref, map_key_event_with_mods,
            map_mods, platform_text,
        };
        #[path = "host_events_tests.rs"]
        mod tests;
        #[path = "host_events_wheel_tests.rs"]
        mod wheel_tests;
        #[path = "host_events_ime_tests.rs"]
        mod ime_tests;
        #[path = "gesture_cancel_tests.rs"]
        mod gesture_cancel_tests;
        #[path = "key_commands_tests.rs"]
        mod key_commands_tests;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod ime {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::input::host_events::ime::*;
            #[allow(unused_imports)]
            use winit::dpi::{LogicalPosition, LogicalSize};
            #[allow(unused_imports)]
            use winit::window::Window;
            #[allow(unused_imports)]
            use crate::edit::Ime;
            #[allow(unused_imports)]
            use crate::input::dead_key;
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[path = "host_events/ime_win32_tests.rs"]
            mod win32_tests;
            #[path = "host_events/ime_linux_tests.rs"]
            mod linux_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod wheel {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::input::host_events::wheel::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use notch::BROWSER_ZOOMS;
            #[cfg(all(test, not(any(target_os = "ios", target_os = "android"))))]
            #[path = "host_events/wheel_source_tests.rs"]
            mod source_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod key_diagnostics {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::key_diagnostics::*;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "key_diagnostics_tests.rs"]
        mod runtime_tests;
        #[path = "key_diagnostics_unit_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod key_table {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::key_table::*;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "key_table_tests.rs"]
        mod tests;
    }
    #[cfg(feature = "keys-overlay")]
    #[doc(hidden)]
    #[path = "."]
    pub mod keycaps {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::keycaps::*;
        #[path = "keycaps_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keymap {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::keymap::*;
        #[allow(unused_imports)]
        use crate::{Chord, Key, KeyEvent, KeyModifierState, KeyPlatform, Keybind, Mods, PhysicalKeyCode};
        #[path = "keymap_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod media_keys {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::media_keys::*;
        #[allow(unused_imports)]
        use crate::edit::{MediaKey, Mods};
        #[path = "media_keys_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod press_activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::press_activation::*;
        #[allow(unused_imports)]
        use crate::PressActivation;
        #[path = "press_activation_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod secure_input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::secure_input::*;
        #[path = "secure_input_inline_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod time {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::time::*;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "time_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod window_event {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::window_event::*;
        #[allow(unused_imports)]
        use rune_core::wipe::wipe;
        #[allow(unused_imports)]
        use crate::{GesturePhase, Ime, Mods, PointerButton, TouchPhase, Tx, WheelDelta};
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "window_event_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod xkb_mods {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::input::xkb_mods::*;
        #[path = "xkb_mods_tests.rs"]
        mod tests;
    }
}
