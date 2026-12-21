//! Split facade integration test harness: desktop `platform::web_math`, `web_history`, `web_sw`,
//! and cross-module tests referencing `web_math`. On `wasm32`, these stay mounted inside `rune --lib`.

#[cfg(not(target_arch = "wasm32"))]
include!("facade_shim/root.rs");

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/runtime"]
pub mod runtime {
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_paint::runtime::text_fill;
    include!("runtime_shim/runtime_uses.rs");
    mod hidden_wake_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod input {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::api;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod autoscroll {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::PointerButton;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::runtime::scroll::snap as scroll_snap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::autoscroll::*;
            #[path = "input/autoscroll_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod touch {
            #[allow(unused_imports)]
            use self::hold::{HOST_HOLD_FALLBACK, compensated_hold_due, hold_duration};
            #[allow(unused_imports)]
            use self::hold::{LONG_PRESS, sanitize_long_press};
            #[allow(unused_imports)]
            use super::touch_machine::{Finger, PanOrigin};
            #[allow(unused_imports)]
            use super::touch_machine::{
                Mode, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::touch::*;
            #[path = "input/touch_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod paint {
        #[allow(unused_imports)]
        pub use rune_runtime_paint::runtime::paint::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod retained {
            #[allow(unused_imports)]
            use super::content::clip::trim_round_mask;
            #[allow(unused_imports)]
            use crate::present::{
                CapturedLayer, LayerTraits, OpenRetainedCapture, PresentBridge, PresentRect,
                RetainedLayerContent, RetainedTargetBinding, TargetId, instances_bytes_eq,
            };
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            use crate::runtime::rect::intersect;
            #[allow(unused_imports)]
            use rune_paint::{Kind, NO_CLIP};
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::retained::*;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[doc(hidden)]
            #[path = "."]
            pub mod wheel_pose {
                #[allow(unused_imports)]
                use crate::present::{
                    ArmedPoseLayer, PoseRejectReason, PresentBridge, PropertyUpdate, RetainedLayerId,
                };
                #[allow(unused_imports)]
                use crate::runtime::scroll_mode::ScrollMode;
                #[allow(unused_imports)]
                use crate::runtime::scroll_nudge::Nudge;
                #[allow(unused_imports)]
                use crate::runtime::scroll_touch::TouchScroll;
                #[allow(unused_imports)]
                use crate::runtime::{AnimSource, RuntimeCore, XMotion, scroll_wheel};
                #[allow(unused_imports)]
                use rune_motion::{NodeId, Vec2};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::retained::wheel_pose::*;
                #[path = "paint/retained/wheel_pose/tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod web {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod a11y {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::a11y::roles;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::a11y::*;
            #[allow(unused_imports)]
            use rune_json::Value;
            #[path = "web/a11y/test_id_tests.rs"]
            mod test_id_tests;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    #[allow(dead_code, unused_imports)]
    pub(crate) mod web_math;
    #[doc(hidden)]
    #[path = "web_math"]
    pub mod web_history {
        #[allow(unused_imports)]
        pub use rune::__web_history::*;
        #[path = "history_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "../../tests/facade_shim"]
    pub mod web_sw {
        #[allow(unused_imports)]
        pub use rune::web::service_worker::*;
        #[path = "web_sw_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shortcuts_inhibit {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::shortcuts_inhibit::*;
        #[path = "shortcuts_inhibit/tests.rs"]
        mod tests;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/app"]
pub mod app {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod dev_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::dev_state::*;
        #[path = "dev_state_tests.rs"]
        mod tests;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/input"]
pub mod input {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::input::*;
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
        #[doc(hidden)]
        #[path = "."]
        pub mod wheel {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::input::host_events::wheel::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use notch::BROWSER_ZOOMS;
            #[path = "host_events/wheel_web_tests.rs"]
            mod web_tests;
            #[path = "host_events/wheel_web_claim_tests.rs"]
            mod web_claim_tests;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/native_view"]
pub mod native_view {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::*;
    #[cfg(all(feature = "desktop-shell", any(test, target_arch = "wasm32")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod web {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_view::web::*;
        #[path = "web/plan_tests.rs"]
        mod plan_tests;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/render"]
pub mod render {
    include!("facade_shim/render_locks.rs");
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod device {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::device::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[path = "device_power_tests.rs"]
        mod power_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod loss_latch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::loss_latch::*;
        #[allow(unused_imports)]
        use std::sync::{
            Arc, Mutex, Weak,
            atomic::{AtomicBool, Ordering},
        };
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "loss_latch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod cpu_boot {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::cpu_boot::*;
        #[cfg(all(test, feature = "cpu-boot"))]
        #[path = "cpu_boot/effect_fallback_tests.rs"]
        mod effect_fallback_tests;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod color_scheme {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::color_scheme::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU8, Ordering};
        #[path = "color_scheme_tests.rs"]
        mod tests;
    }
}
