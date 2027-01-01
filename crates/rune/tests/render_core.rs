//! Split facade integration test harness: `render` (direct), `overlay`, and `window::retire`.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::*;
        #[allow(dead_code, unsafe_code)]
        #[path = "wayland/wire_test_support.rs"]
        pub(crate) mod wire_test_support;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/render"]
pub mod render {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::*;
    #[allow(unused_imports)]
    pub(crate) use prewarm_tests::lock_prewarm_for_test;
    #[path = "abi_tests.rs"]
    mod abi_tests;
    #[path = "backdrop_tests.rs"]
    mod backdrop_tests;
    #[path = "draw_rect_fast_tests.rs"]
    mod draw_rect_fast_tests;
    #[path = "draw_tests.rs"]
    mod draw_tests;
    #[path = "draw_triangle_pinned_tests.rs"]
    mod draw_triangle_pinned_tests;
    #[path = "external_gpu_tests.rs"]
    mod external_gpu_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "block_image_tests.rs"]
    mod block_image_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "image_p3_tests.rs"]
    mod image_p3_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "image_plain_view_tests.rs"]
    mod image_plain_view_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "image_scaled_tests.rs"]
    mod image_scaled_tests;
    #[path = "image_tests.rs"]
    mod image_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "png"))]
    #[path = "image_residency_tests.rs"]
    mod image_residency_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "image_upload_offthread_tests.rs"]
    pub(crate) mod image_upload_offthread_tests;
    #[cfg(all(test, feature = "media"))]
    #[path = "native_surface_tests.rs"]
    mod native_surface;
    #[path = "opacity_tests.rs"]
    mod opacity_tests;
    #[allow(unsafe_code)]
    #[path = "prewarm_tests.rs"]
    mod prewarm_tests;
    #[path = "residency_tests.rs"]
    mod residency_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "uber-shaders", feature = "layer-effects", feature = "icons"))]
    #[path = "chunk_arena_tests.rs"]
    mod chunk_arena_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "uber-shaders", feature = "icons"))]
    #[path = "spatial_idle_compact_tests.rs"]
    mod spatial_idle_compact_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot", feature = "uber-shaders", feature = "layer-effects", feature = "icons"))]
    #[path = "spatial_node_tests.rs"]
    mod spatial_node_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot", feature = "icons"))]
    #[path = "spatial_image_residency_tests.rs"]
    mod spatial_image_residency_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_tree_tests.rs"]
    mod spatial_tree_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot", feature = "virtual-list"))]
    #[path = "spatial_nested_scroll_tests.rs"]
    mod spatial_nested_scroll_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_live_rect_tests.rs"]
    mod spatial_live_rect_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_keep_reuse_tests.rs"]
    mod spatial_keep_reuse_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_offscreen_rounded_tests.rs"]
    mod spatial_offscreen_rounded_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_rigid_translate_tests.rs"]
    mod spatial_rigid_translate_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_rigid_spill_tests.rs"]
    mod spatial_rigid_spill_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_stall_hit_tests.rs"]
    mod spatial_stall_hit_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
    #[path = "spatial_fade_chain_tests.rs"]
    mod spatial_fade_chain_tests;
    #[cfg(all(test, target_os = "windows", feature = "dx12-backend", feature = "uber-shaders", feature = "layer-effects", feature = "icons", feature = "embedded-fonts"))]
    #[path = "warp_spatial_lcd_tests.rs"]
    mod warp_spatial_lcd_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "media"))]
    #[path = "upload_surfaces_tests.rs"]
    mod upload_surfaces_tests;
    #[path = "core_rim_tests.rs"]
    mod core_rim_tests;
    #[path = "vs_clip_tests.rs"]
    mod vs_clip_tests;
    #[path = "warm_tests.rs"]
    mod warm_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod device {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::device::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[path = "device_tests.rs"]
        mod tests;
        #[path = "device_limits_tests.rs"]
        mod limits_tests;
        #[path = "device_adapter_tests.rs"]
        mod adapter_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod policy {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::render::device::policy::*;
            #[allow(unused_imports)]
            use super::super::prewarm;
            #[allow(unsafe_code)]
            #[path = "device/experimental_tests.rs"]
            mod experimental_tests;
            #[path = "device/policy/linux_gl_tests.rs"]
            mod linux_gl_policy_tests;
            #[path = "device/policy/instance_flags_tests.rs"]
            mod instance_flags_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "gpu_loss_tests.rs"]
        mod tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "gpu_loss_tap_tests.rs"]
        mod gpu_loss_tap_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "gpu_loss_peer_tests.rs"]
        mod peer_tests;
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
            #[path = "loss_latch/terminal_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod offscreen {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::offscreen::*;
        #[cfg(not(target_arch = "wasm32"))]
        #[path = "offscreen_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "warm_owner_tests.rs"]
        mod owner_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod adapter_probe {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::render::prewarm::adapter_probe::*;
            #[allow(unused_imports)]
            use crate::render::device::DisplayDeviceError;
            #[path = "warm/adapter_probe_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod vulkan_icd {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::vulkan_icd::*;
        #[allow(unused_imports)]
        use std::ffi::OsString;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use discovery::{
            MAX_MANIFEST_BYTES, MAX_MANIFEST_FILES, OVERRIDE_ENV_VARS, ParsedManifest, has_override_env,
            icd_prefixes, icd_search_dirs, parse_manifest_json, resolve_library_path,
            scan_candidate_libraries,
        };
        #[path = "vulkan_icd_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "cpu_boot/shade_tests.rs"]
        mod shade_tests;
        #[cfg(all(test, feature = "cpu-boot"))]
        #[path = "cpu_boot/tests.rs"]
        mod tests;
        #[cfg(all(test, feature = "cpu-boot"))]
        #[path = "cpu_boot/turn_runtime_tests.rs"]
        mod turn_runtime_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod surface_alpha {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::render::surface_alpha::*;
        #[path = "surface_alpha_inline_tests.rs"]
        mod tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/overlay.rs"]
pub mod overlay;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod retire {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::retire::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::render::residency::{LayerSurfacePools, ResidencyDetail};
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer};
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "retire_tests.rs"]
        pub(crate) mod tests;
        #[path = "retire_staging_tests.rs"]
        mod staging_tests;
    }
}
