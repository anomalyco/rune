//! Compatibility shim re-exporting [`rune_host::compose`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::compose::*;
#[cfg(test)]
#[allow(unused_imports)]
use crate::render::{EffectBackdropHook, Instance, Kind, Renderer};
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::{Runtime, RuntimeCore};
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "compose_tests.rs"]
#[allow(unsafe_code)]
mod tests;
#[cfg(all(test, feature = "cpu-boot", not(target_arch = "wasm32")))]
#[path = "compose/cpu_tests.rs"]
mod cpu_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "compose"]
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
    #[cfg(test)]
    #[path = "effect_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "compose"]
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
