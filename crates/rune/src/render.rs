//! Compatibility shim re-exporting [`rune_host::render`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::render::*;
#[allow(unused_imports)]
#[cfg(test)]
pub(crate) use prewarm_tests::lock_prewarm_for_test;
#[cfg(test)]
#[path = "render/abi_tests.rs"]
mod abi_tests;
#[cfg(test)]
#[path = "render/backdrop_tests.rs"]
mod backdrop_tests;
#[cfg(test)]
#[path = "render/draw_rect_fast_tests.rs"]
mod draw_rect_fast_tests;
#[cfg(test)]
#[path = "render/draw_tests.rs"]
mod draw_tests;
#[cfg(test)]
#[path = "render/draw_triangle_pinned_tests.rs"]
mod draw_triangle_pinned_tests;
#[cfg(test)]
#[path = "render/external_gpu_tests.rs"]
mod external_gpu_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/block_image_tests.rs"]
mod block_image_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/image_p3_tests.rs"]
mod image_p3_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/image_plain_view_tests.rs"]
mod image_plain_view_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/image_scaled_tests.rs"]
mod image_scaled_tests;
#[cfg(test)]
#[path = "render/image_tests.rs"]
mod image_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "png"))]
#[path = "render/image_residency_tests.rs"]
mod image_residency_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/image_upload_offthread_tests.rs"]
pub(crate) mod image_upload_offthread_tests;
#[cfg(all(test, feature = "media"))]
#[path = "render/native_surface_tests.rs"]
mod native_surface;
#[cfg(test)]
#[path = "render/opacity_tests.rs"]
mod opacity_tests;
#[cfg(test)]
#[path = "render/prewarm_tests.rs"]
#[allow(unsafe_code)]
mod prewarm_tests;
#[cfg(test)]
#[path = "render/residency_tests.rs"]
mod residency_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "uber-shaders", feature = "layer-effects", feature = "icons"))]
#[path = "render/chunk_arena_tests.rs"]
mod chunk_arena_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "uber-shaders", feature = "icons"))]
#[path = "render/spatial_idle_compact_tests.rs"]
mod spatial_idle_compact_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot", feature = "uber-shaders", feature = "layer-effects", feature = "icons"))]
#[path = "render/spatial_node_tests.rs"]
mod spatial_node_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
#[path = "render/spatial_tree_tests.rs"]
mod spatial_tree_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
#[path = "render/spatial_live_rect_tests.rs"]
mod spatial_live_rect_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
#[path = "render/spatial_offscreen_rounded_tests.rs"]
mod spatial_offscreen_rounded_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
#[path = "render/spatial_rigid_translate_tests.rs"]
mod spatial_rigid_translate_tests;
#[cfg(test)]
#[path = "render/test_suites.rs"]
pub(crate) mod test_suites;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "media"))]
#[path = "render/upload_surfaces_tests.rs"]
mod upload_surfaces_tests;
#[cfg(test)]
#[path = "render/vs_clip_tests.rs"]
mod vs_clip_tests;
#[cfg(test)]
#[path = "render/warm_tests.rs"]
mod warm_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod device {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::device::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(test)]
    #[path = "device_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "device_limits_tests.rs"]
    mod limits_tests;
    #[cfg(test)]
    #[path = "device_adapter_tests.rs"]
    mod adapter_tests;
    #[cfg(test)]
    #[path = "device_power_tests.rs"]
    mod power_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod policy {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::device::policy::*;
        #[allow(unused_imports)]
        use super::super::prewarm;
        #[cfg(test)]
        #[path = "device/experimental_tests.rs"]
        #[allow(unsafe_code)]
        mod experimental_tests;
        #[cfg(test)]
        #[path = "device/policy/linux_gl_tests.rs"]
        mod linux_gl_policy_tests;
        #[cfg(test)]
        #[path = "device/policy/instance_flags_tests.rs"]
        mod instance_flags_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod gpu_loss {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::gpu_loss::*;
    #[allow(unused_imports)]
    use super::Gpu;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use report::{
        Printed, format_device_lost_message, install_uncaptured_terminal, log_uncaptured,
        report_device_lost, should_log_uncaptured,
    };
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unused_imports)]
    use report::{PRINTED, enable_uncaptured_logging_for_test, print_once};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "gpu_loss_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "gpu_loss_tap_tests.rs"]
    mod gpu_loss_tap_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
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
    #[cfg(test)]
    #[path = "loss_latch_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod terminal {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::loss_latch::terminal::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use super::{
            FrameTeardownEffect, FrameTeardownEvent, FrameTeardownState, GpuFailureKind, GpuLossLatch,
            GpuLossPolicy, WakeGuard,
        };
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[cfg(test)]
        #[path = "loss_latch/terminal_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod offscreen {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::offscreen::*;
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "offscreen_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[doc(hidden)]
#[path = "render"]
pub mod prewarm {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::prewarm::*;
    #[allow(unused_imports)]
    use super::{
        Gpu, Renderer,
        loss_latch::{GpuFailureKind, GpuLossLatch},
        warm_machine::{BuildOutcome, Clock, ShutdownOutcome, SlotHandle, SystemClock, WarmSlot},
        warmup::WarmRenderer,
    };
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, Weak};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(test)]
    #[path = "warm_owner_tests.rs"]
    mod owner_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod adapter_probe {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::prewarm::adapter_probe::*;
        #[allow(unused_imports)]
        use crate::render::device::DisplayDeviceError;
        #[cfg(test)]
        #[path = "warm/adapter_probe_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod surface_setup {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::surface_setup::*;
    #[allow(unused_imports)]
    use super::Gpu;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use super::{Renderer, gpu_events, prewarm};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface_setup_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[path = "render"]
pub mod vulkan_icd {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::vulkan_icd::*;
    #[allow(unused_imports)]
    use std::ffi::OsString;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[cfg(test)]
    #[allow(unused_imports)]
    use discovery::{
        MAX_MANIFEST_BYTES, MAX_MANIFEST_FILES, OVERRIDE_ENV_VARS, ParsedManifest, has_override_env,
        icd_prefixes, icd_search_dirs, parse_manifest_json, resolve_library_path,
        scan_candidate_libraries,
    };
    #[cfg(test)]
    #[path = "vulkan_icd_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod cpu_boot {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::cpu_boot::*;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/cache_tests.rs"]
    mod cache_tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/conic_tests.rs"]
    mod conic_tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/effect_backdrop_tests.rs"]
    mod effect_backdrop_tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/effect_fallback_tests.rs"]
    mod effect_fallback_tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/shade_tests.rs"]
    mod shade_tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/tests.rs"]
    mod tests;
    #[cfg(all(test, feature = "cpu-boot"))]
    #[path = "cpu_boot/turn_runtime_tests.rs"]
    mod turn_runtime_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "render"]
pub mod surface_alpha {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::surface_alpha::*;
    #[cfg(test)]
    #[path = "surface_alpha_inline_tests.rs"]
    mod tests;
}
