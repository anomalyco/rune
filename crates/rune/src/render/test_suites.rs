//! Test harness wiring [`rune_render`]'s GPU/runtime-integrated unit tests inside `crates/rune`.

#![allow(unused_imports)]

use crate::pixels::ImageAtlas;
use crate::render::device;
use crate::render::*;
use crate::text::{ATLAS_SIZE, Atlas};

#[path = "."]
mod backdrop_blur_suite {
    use bytemuck::{Pod, Zeroable};

    use crate::render::*;
    use rune_render_fx::backdrop_blur::*;
    use rune_render_core::pass;
    #[path = "backdrop_blur_filter_tests.rs"]
    mod filter_tests;
    #[path = "backdrop_blur_tests.rs"]
    mod tests;
}

#[path = "."]
mod breaker_suite {
    use std::sync::{Arc, Mutex};

    use crate::machine::{Attempt, Effects, Seq};
    use crate::render::*;
    use rune_render_core::breaker::*;
    #[path = "breaker_tests.rs"]
    mod tests;
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "."]
mod csd_corners_suite {
    use rune_render_core::csd_corners::*;
    #[path = "csd_corners_tests.rs"]
    mod tests;
}

#[path = "."]
mod damaged_suite {
    use crate::pixels::ImageAtlas;
    use crate::render::*;
    use crate::text::Atlas;
    use rune_render_core::damaged::*;

    #[path = "damaged_effect_tests.rs"]
    mod effect_tests;
    #[path = "damaged_tests.rs"]
    mod tests;

    #[path = "damaged"]
    mod cull_mod {
        use crate::render::*;
        use rune_render_core::damaged::cull::*;
        use rune_render_core::damaged::*;
        #[path = "cull_tests.rs"]
        mod tests;
    }

    #[path = "damaged"]
    mod hazards_mod {
        use crate::render::*;
        use rune_render_core::damaged::cull::{
            effect_pixel_bounds, rect_empty, rect_union, u32_rect_to_i32,
        };
        use rune_render_core::damaged::hazards::*;
        use rune_render_core::damaged::*;
        #[path = "blur_cache_tests.rs"]
        mod blur_cache_tests;
        #[path = "layer_hazards_tests.rs"]
        mod layer_hazards_tests;
        #[path = "pixels_tests.rs"]
        mod pixels_tests;
        #[path = "hazards_tests.rs"]
        mod tests;
    }

    #[path = "damaged"]
    mod restore_mod {
        use crate::render::*;
        use rune_render_core::damaged::restore::*;
        use rune_render_core::damaged::*;
        #[path = "restore_tests.rs"]
        mod tests;
    }

    #[path = "damaged"]
    mod retained_mod {
        use crate::render::*;
        use rune_render_core::damaged::hazards::RetainedHazards;
        use rune_render_core::damaged::retained::*;
        use rune_render_core::damaged::*;
        #[path = "retained_tests.rs"]
        mod tests;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[path = "damaged"]
    mod scroll_blit_mod {
        use crate::render::*;
        use rune_render_core::damaged::*;
        #[path = "scroll_blit_tests.rs"]
        mod tests;
    }
}

#[path = "draw"]
mod draw_suite {
    use crate::render::*;
    use rune_render_core::draw::*;
    mod compact_glyph_lcd_tests;
    mod compact_glyph_tests;
    #[cfg(not(target_arch = "wasm32"))]
    mod frame_tests;
    mod glyph_pack_tests;
    mod hoist_tests;
    mod outline_rgb_tests;

    #[path = "."]
    mod ground_mod {
        use rune_render_core::draw::ground::*;
        #[path = "ground_tests.rs"]
        mod ground_tests;
    }
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[path = "."]
mod dxbc_suite {
    use crate::render::*;
    use rune_render_core::dxbc::*;
    use rune_render_fx::fx_passes::*;
    #[path = "dxbc_layers_tests.rs"]
    mod layers_tests;
    #[path = "dxbc_tests.rs"]
    mod tests;
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "."]
mod effect_warm_suite {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;

    use crate::machine::Effects;
    use crate::render::*;
    use rune_render_fx::effect_warm::*;
    #[path = "effect_warm_tests.rs"]
    mod tests;
}

#[path = "element_shader"]
mod element_shader_suite {
    use std::mem::size_of;

    use crate::render::*;
    use rune_render_core::element_shader::abi::{UniformBlock, build_base, build_pipeline};
    use rune_render_core::element_shader::*;
    mod in_place_tests;
    mod prewarm_pending_tests;
    mod tests;
    mod textures_tests;
    #[cfg(not(target_arch = "wasm32"))]
    mod worker_tests;
}

#[path = "."]
mod instance_suite {
    use crate::render::*;
    use rune_render_core::instance::*;
    #[path = "instance/place_tests.rs"]
    mod place_tests;
}

#[path = "."]
mod layers_suite {
    use bytemuck::Zeroable;

    use crate::pixels::ImageAtlas;
    use crate::render::*;
    use crate::text::Atlas;
    use rune_render_fx::layers::*;

    #[path = "../runtime/layer_cache_tests.rs"]
    mod cache_tests;
    #[path = "../runtime/layer_cache_pixels_tests.rs"]
    mod layer_cache_pixels_tests;
    #[path = "continuous_corner_tests.rs"]
    mod continuous_corner_tests;
    #[path = "layer_filter_tests.rs"]
    mod filter_tests;
    #[path = "layers/blur_pool_tests.rs"]
    mod blur_pool_tests;
    #[path = "layers/drop_shadow_tests.rs"]
    mod drop_shadow_tests;
    #[path = "layers/render_effect_tests.rs"]
    mod render_effect_tests;
    #[path = "layers/mask_tests.rs"]
    mod mask_tests;
    #[path = "layers/motion_blur_tests.rs"]
    mod motion_blur_tests;
    #[path = "layers/plan_frame_tests.rs"]
    mod plan_frame_tests;
    #[path = "layer_rebind_tests.rs"]
    mod rebind_tests;
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "layers/rest_evict_tests.rs"]
    mod rest_evict_tests;
    #[path = "../runtime/rounded_clip_tests.rs"]
    mod rounded_clip_tests;
    #[path = "layers/scroll_fade_blur_tests.rs"]
    mod scroll_fade_blur_tests;
    #[path = "layer_show_tests.rs"]
    mod show_tests;
    #[path = "layers/slab_tests.rs"]
    mod slab_tests;
    #[path = "../runtime/layer_tests.rs"]
    mod tests;

    #[path = "layers"]
    mod descriptor_mod {
        use crate::render::*;
        use rune_render_fx::layers::descriptor::*;
        use rune_render_fx::layers::*;
        #[path = "descriptor_tests.rs"]
        mod tests;
    }

    #[path = "layers"]
    mod scan_mod {
        use crate::pixels::ImageAtlas;
        use crate::render::*;
        use crate::text::Atlas;
        use rune_render_fx::layers::scan::*;
        use rune_render_fx::layers::*;
        #[path = "scan_tests.rs"]
        mod tests;
        #[path = "scan_cache_tests.rs"]
        mod cache_tests;
    }

    #[path = "layers"]
    mod tiles_mod {
        use std::collections::HashMap;
        use std::ops::Range;

        use crate::render::*;
        use rune_render_fx::layers::plan::{Layer, Planned, bucket_of, rect_of};
        use rune_render_fx::layers::tiles::*;
        use rune_render_fx::layers::*;
        #[path = "tiles_tests.rs"]
        mod tests;
    }
}

#[path = "."]
pub(crate) mod metallib_suite {
    use crate::render::*;
    use rune_render_core::metallib::*;
    #[path = "metallib_tests.rs"]
    pub(crate) mod tests;
}

#[path = "."]
mod outlines_suite {
    use crate::render::*;
    use crate::text::Atlas;
    use rune_render_core::outlines::*;
    use rune_staging::Staging;
    #[path = "texture_limit_tests.rs"]
    mod texture_limit_tests;
}

#[path = "pass"]
mod pass_suite {
    use crate::render::*;
    use rune_render_core::pass::*;

    #[path = "."]
    mod blit_mod {
        use crate::render::*;
        use rune_render_core::pass::blit::*;
        use rune_render_core::pass::*;
        #[path = "blit_tests.rs"]
        mod tests;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[path = "."]
    mod split_mod {
        use crate::render::*;
        use rune_render_core::pass::blit::{BackdropCopyMode, BackdropCopyPath};
        use rune_render_core::pass::*;
        #[path = "split_tests.rs"]
        mod tests;
    }
}

#[path = "pipelines"]
mod pipelines_suite {
    use crate::render::*;
    use rune_render_core::pipelines::*;

    #[path = "."]
    mod cache_mod {
        #[cfg(not(target_arch = "wasm32"))]
        use std::sync::{
            Arc, Mutex, Weak,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        use crate::render::*;
        use rune_render_core::pipelines::cache::*;
        #[path = "cache_tests.rs"]
        mod tests;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[path = "."]
    mod vulkan_cache_mod {
        use std::path::{Path, PathBuf};
        use std::time::Duration;

        use crate::render::*;
        use rune_render_core::pipelines::vulkan_cache::*;
        #[path = "vulkan_cache_tests.rs"]
        mod tests;
    }
}

#[path = "."]
mod residency_suite {
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};

    use crate::pixels::ImageAtlas;
    use crate::render::*;
    use crate::text::Atlas;
    use rune_render_core::residency::*;
    #[path = "residency/gpu_resources_tests.rs"]
    mod gpu_resources_tests;
    #[path = "residency/layer_pools_tests.rs"]
    mod layer_pools_tests;
}

#[path = "."]
mod shader_check_suite {
    use std::sync::{Arc, Mutex};

    use crate::machine::{Attempt, Effects, Seq};
    use crate::render::*;
    use rune_render_core::shader_check::*;
    #[path = "shader_check_tests.rs"]
    mod tests;
}

#[path = "upload"]
mod upload_suite {
    use std::sync::atomic::{AtomicU64, Ordering};

    use bytemuck::Zeroable;

    use crate::pixels::ImageAtlas;
    use crate::render::*;
    use crate::text::{ATLAS_SIZE, Atlas};
    use rune_render_core::BatchBind;
    use rune_render_core::upload::*;
    use rune_staging::Staging;
    #[cfg(not(target_arch = "wasm32"))]
    mod atlas_growth_tests;
    mod atlas_tests;
    mod block_hash_tests;
    mod image_fast_tests;
    mod occlude_skip_tests;
    mod occlude_tests;
    mod pixels_tests;
    #[cfg(not(target_arch = "wasm32"))]
    mod prefix_atlas_tests;
    mod prefix_tests;
    mod span_scan_tests;
    mod tests;
    #[cfg(not(target_arch = "wasm32"))]
    mod windfoil_rebind_tests;
}
