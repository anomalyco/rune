// Split `window` facade chunk 2 included by `window_host_surface.rs`.

#[doc(hidden)]
#[path = "."]
pub mod surface {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::surface::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::render::Gpu;
    #[allow(unused_imports)]
    use crate::render::Renderer;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[path = "surface/backoff_tests.rs"]
    mod backoff_tests;
    #[cfg(all(test, target_os = "macos"))]
    #[path = "surface/occluded_surface_tests.rs"]
    mod occluded_surface_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/present_mode_tests.rs"]
    mod present_mode_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/wide_color_compact_tests.rs"]
    mod wide_color_compact_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/wide_color_tests.rs"]
    mod wide_color_tests;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod corners {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::corners::*;
        #[allow(unused_imports)]
        use super::Win;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[path = "surface/corners_tests.rs"]
        mod tests;
    }
    #[cfg(any(feature = "partial-damage", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod damage {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::damage::*;
        #[allow(unused_imports)]
        use crate::pixels::DirtyAtlasRect;
        #[allow(unused_imports)]
        use crate::render::{Instance, Kind};
        #[allow(unused_imports)]
        use diff::{
            Scratch, add, area_u64, bounds_from_quad, changed_with_occlude_inline, checked_bounds,
            clip_bounds, cluster_many, intersect_rect, join,
        };
        #[allow(unused_imports)]
        use diff::{bounds, changed, changed_general, changed_with_prefix, middle_union};
        #[path = "surface/damage_fast_bail_tests.rs"]
        mod fast_bail_tests;
        #[path = "surface/damage_fast_diff_tests.rs"]
        mod fast_diff_tests;
        #[path = "surface/damage/flat_rect_tests.rs"]
        mod flat_rect_tests;
        #[path = "surface/damage_occlude_tests.rs"]
        mod occlude_tests;
        #[path = "surface/damage/primitive_clusters_tests.rs"]
        mod primitive_clusters_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_tests.rs"]
        mod scroll_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_horizontal_tests.rs"]
        mod scroll_horizontal_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_nested_tests.rs"]
        mod scroll_nested_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/bimodal_slide_tests.rs"]
        mod bimodal_slide_tests;
        #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))]
        #[path = "surface/spatial_damage_tests.rs"]
        mod spatial_damage_tests;
        #[path = "surface/damage_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod diff {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::surface::damage::diff::*;
            #[allow(unused_imports)]
            pub(super) use super::{
                Area, InlineArea, MANY, MOST_PCT, RECTS, RectList, SCRATCH_MIN_CAP,
                SCRATCH_SHRINK_FRAMES, exceeds_most_pct, max_area_px,
            };
            #[doc(hidden)]
            #[path = "."]
            pub mod layers {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::window::surface::damage::diff::layers::*;
                #[allow(unused_imports)]
                use crate::render::{
                    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM,
                    LAYER_MOTION_BLUR_PARAM, layer_blur,
                };
                #[allow(unused_imports)]
                use super::super::occlude;
                #[allow(unused_imports)]
                use super::{
                    Area, Counts, Scratch, area_u64, bounds, checked_bounds, clip_bounds, intersect_rect, join,
                    max_area_px, primitive_clusters,
                };
                #[path = "surface/damage/diff/layers_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod primitive_clusters {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::window::surface::damage::diff::primitive_clusters::*;
                #[allow(unused_imports)]
                use crate::render::{Instance, Kind};
                #[allow(unused_imports)]
                use super::super::{InlineArea, MANY, RECTS};
                #[allow(unused_imports)]
                use super::flat_rect::{MAX_SYM_HOLES, finalize_with_holes_inline, push_hole, push_rect_diff};
                #[allow(unused_imports)]
                use super::many_flat::{ManySymPair, extract_many_sym_pairs};
                #[allow(unused_imports)]
                use super::{
                    area_u64, bounds, bounds_from_quad, clip_bounds, intersect_rect, join, layer_is_in_place,
                    push_near,
                };
                #[path = "surface/damage/primitive_clusters_reorder_tests.rs"]
                mod reorder_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod plan {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::surface::damage::plan::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(all(test, not(target_arch = "wasm32")))]
            #[path = "surface/damage/plan_tests.rs"]
            mod tests;
        }
    }
    #[cfg(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame_cap {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::frame_cap::*;
        #[cfg(any(
            target_os = "windows",
            all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ),
            ))]
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "surface/frame_cap_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod hidden_drawable {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::hidden_drawable::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "surface/hidden_drawable_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_display {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::launch_display::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "surface/launch_display_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_drawables {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::launch_drawables::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "surface/launch_drawables_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod loop_frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::loop_frame::*;
        #[path = "surface/loop_frame_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod metal_alpha {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::metal_alpha::*;
        #[allow(unused_imports)]
        use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "surface/metal_alpha_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod native {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::native::*;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[cfg(all(test, target_os = "macos"))]
        #[path = "surface/native_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pacing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::pacing::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::frame::surface_stats::SurfaceMeter;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/pacing_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod poll_pace {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::poll_pace::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::surface::{
            TIMER_FRAME, motion_wake_wall_core, poll_wake_wall_core, timer_deadline_core,
        };
        #[path = "surface/poll_pace_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod presented {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::presented::*;
        #[allow(unused_imports)]
        use rune_runtime::native_view::{NativeViewDraw, NativeViewId, NativeViewPlacement};
        #[allow(unused_imports)]
        use crate::compose::Compositor;
        #[allow(unused_imports)]
        use crate::runtime::{Runtime, RuntimeCore};
        #[allow(unused_imports)]
        use visible::{no_visible_dirty_image, visible_instances_digest};
        #[path = "surface/presented_surface_tests.rs"]
        mod surface_tests;
        #[cfg(all(test, feature = "media"))]
        #[path = "surface/presented_tests.rs"]
        mod tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/presented_tooltip_fade_tests.rs"]
        mod tooltip_fade_tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod redraw {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::redraw::*;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[path = "surface/redraw_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod slot_wake {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::slot_wake::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "surface/slot_wake_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod usage {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::usage::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "surface/usage_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::win::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use crate::window::state::FirstFrame;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::covered_draw::CoveredDraw;
        #[path = "surface/win_tests.rs"]
        mod tests;
    }
}
