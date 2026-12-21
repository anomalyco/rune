//! Split facade integration test harness: `window::{host, surface}`, `present`, `compose`, and `clock`.

include!("facade_shim/root.rs");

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
pub mod render {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::*;
    include!("facade_shim/render_locks.rs");
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    include!("facade_shim/window_uses.rs");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/window_host.rs"]
    pub mod host;
    #[doc(hidden)]
    #[path = "../../tests/facade_shim/window_surface.rs"]
    pub mod surface;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/present"]
pub mod present {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::present::*;
    #[allow(unused_imports)]
    use rune_el::present as scroll_chrome;
    #[path = "blocker_regression_tests.rs"]
    mod blocker_regression_tests;
    #[path = "host_wiring_tests.rs"]
    mod host_wiring_tests;
    #[path = "idle_fast_paths_tests.rs"]
    mod idle_fast_paths_tests;
    #[path = "pose_gpu_tests.rs"]
    mod pose_gpu_tests;
    #[path = "stall_check_tests.rs"]
    mod stall_check_tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/compose"]
pub mod compose {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::compose::*;
    #[allow(unused_imports)]
    use crate::render::{EffectBackdropHook, Instance, Kind, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::{Runtime, RuntimeCore};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unsafe_code)]
    #[path = "../compose_tests.rs"]
    mod tests;
    #[cfg(all(test, feature = "cpu-boot", not(target_arch = "wasm32")))]
    #[path = "cpu_tests.rs"]
    mod cpu_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod effect {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::compose::effect::*;
        #[allow(unused_imports)]
        use std::collections::HashMap;
        #[allow(unused_imports)]
        use super::paint::{AtlasPrepareBefore, draw_default_ui};
        #[allow(unused_imports)]
        use super::{
            CacheTrim, Compositor, CpuEffectSite, CpuFrame, CpuPaintFrame, DeviceKey, EffectSlot, Frame, GpuHandle,
            PaintBuffers, ScaledPaint, effect_slots_in,
        };
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, StageGuard};
        #[allow(unused_imports)]
        use crate::render::{EffectBackdropHook, EffectSite, Instance, Renderer};
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[path = "effect_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod paint {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::compose::paint::*;
        #[allow(unused_imports)]
        use rune_paint::Kind;
        #[allow(unused_imports)]
        use super::Frame;
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, StageGuard};
        #[allow(unused_imports)]
        use crate::present::PoseRejectReason;
        #[allow(unused_imports)]
        use crate::render::pose::{PoseArmInput, StagedPoseOp};
        #[allow(unused_imports)]
        use crate::render::{Instance, LAYER_SCROLL_FADE_BLUR_PARAM, Renderer};
        #[allow(unused_imports)]
        use crate::runtime::{PreparedUiConsume, RuntimeCore};
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "paint_tests.rs"]
        mod tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/clock"]
pub mod clock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::clock::*;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
