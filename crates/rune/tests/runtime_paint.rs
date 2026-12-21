//! Split runtime integration test harness: `runtime::paint`.

include!("runtime_shim/root.rs");

#[doc(hidden)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/runtime"]
pub mod runtime {
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_paint::runtime::text_fill;
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_a11y::runtime::web;
    include!("runtime_shim/runtime_uses.rs");

    #[doc(hidden)]
    #[path = "."]
    pub mod paint {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_paint::runtime::paint::*;
        #[path = "paint/grid_reshape_tests.rs"]
        mod grid_reshape_tests;
        #[path = "paint/rigid_snap_tests.rs"]
        mod rigid_snap_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod bands {
            #[allow(unused_imports)]
            use crate::render::{Instance, KIND_SHADOW, corner_extent};
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::bands::*;
            #[path = "bands_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod blend {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::text::FontSmoothing;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::apron_key;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::glyph;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::icon_inst;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::icon_inst_filtered;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::premul;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::blend::*;
            #[path = "paint/blend_mode_tests.rs"]
            mod blend_mode_tests;
            #[path = "paint/color_matrix_tests.rs"]
            mod color_matrix_tests;
            #[path = "paint/layer_filter_tests.rs"]
            mod layer_filter_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod build {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::build::cold;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::build::*;
            #[path = "paint/build/frame_perf_tests.rs"]
            mod frame_perf_tests;
            #[path = "paint/build/outline_parity_tests.rs"]
            mod outline_parity_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod drag_preview {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::app_drag::{
                    ActiveAppDragInfo, AppDragId, DEFAULT_DRAG_PREVIEW_OPACITY, PreviewBuildFn,
                };
                #[allow(unused_imports)]
                use crate::el::{El, el, text as el_text};
                #[allow(unused_imports)]
                use crate::runtime::commit::{flatten, inline, memo_reuse, relayout, text_layout};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::drag_preview::PreparedDragPreview;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::drag_preview::*;
                #[path = "paint/build/drag_preview_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod layers {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::runtime::paint::content::clip::{rounded_contains, trim_round_mask};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::layers::cold;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::layers::*;
                #[path = "paint/build/layers_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod primitives {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::primitives::cold;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::primitives::*;
                #[path = "paint/build/group_paint_tests.rs"]
                mod group_paint_tests;
                #[path = "paint/build/hover_radius_tests.rs"]
                mod hover_radius_tests;
                #[path = "paint/build/shadow_outside_tests.rs"]
                mod shadow_outside_tests;
                #[path = "paint/build/slant_tests.rs"]
                mod slant_tests;
                #[path = "paint/build/primitives_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod scaled {
                #[allow(unused_imports)]
                use super::subtree::{
                    MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, SavedNodeScratch, WalkOrder,
                    restore_node_scratch, save_node_scratch,
                };
                #[allow(unused_imports)]
                use super::*;
                #[cfg(not(feature = "native-surface"))]
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::scaled::ScaledPaint;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::scaled::*;
                #[allow(unused_imports)]
                use std::fmt;
                #[path = "paint/build/scaled_rect_tests.rs"]
                mod rect_tests;
                #[path = "paint/build/scaled_screen_scale_tests.rs"]
                mod screen_scale_tests;
                #[path = "paint/build/scaled_tests.rs"]
                mod tests;
                #[path = "paint/build/scaled_w43_a_tests.rs"]
                mod w43_a_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod scroll_pose {
                #[allow(unused_imports)]
                use self::rigid::{
                    SCROLL_PIXEL_SNAP_ENV, TEST_SCROLL_PIXEL_SNAP, parse_scroll_pixel_snap_override,
                    scroll_pixel_snap_for,
                };
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::runtime::paint::inh::quantize_px_f64;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::scroll_pose::*;
                #[path = "paint/build/scroll_pose_tests.rs"]
                mod tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod rigid {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::build::scroll_pose::rigid::*;
                    #[path = "paint/build/scroll_pose/rigid_atlas_tests.rs"]
                    mod atlas_tests;
                    #[path = "paint/build/scroll_pose/rigid_tests.rs"]
                    mod tests;
                }
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod snapshot {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::snapshot::layers;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::build::snapshot::types;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::snapshot::*;
                #[path = "paint/build/snapshot/crop_and_run_tests.rs"]
                mod crop_and_run_tests;
                #[path = "paint/build/snapshot/custom_text_tests.rs"]
                mod custom_text_tests;
                #[path = "paint/build/snapshot/dot_cycle_tests.rs"]
                mod dot_cycle_tests;
                #[path = "paint/build/snapshot/fill_text_bytes_tests.rs"]
                mod fill_text_bytes_tests;
                #[path = "paint/build/snapshot/headless_step_tests.rs"]
                mod headless_step_tests;
                #[path = "paint/build/snapshot/metadata_tests.rs"]
                mod metadata_tests;
                #[path = "paint/build/snapshot/provenance_tests.rs"]
                mod provenance_tests;
                #[path = "paint/build/snapshot/rtl_ime_trailing_tests.rs"]
                mod rtl_ime_trailing_tests;
                #[path = "paint/build/snapshot/secure_auto_size_tests.rs"]
                mod secure_auto_size_tests;
                #[path = "paint/build/snapshot/secure_redaction_tests.rs"]
                mod secure_redaction_tests;
                #[path = "paint/build/snapshot/tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod subtree {
                #[allow(unused_imports)]
                use super::scaled::{IsolatedScaleMode, WalkScope};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::render::SubtreeCapture;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::build::subtree::*;
                #[path = "paint/build/subtree_color_filter_tests.rs"]
                mod color_filter_tests;
                #[path = "paint/build/subtree_options_tests.rs"]
                mod options_tests;
                #[path = "paint/build/subtree_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod cache_layer {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::cache_layer::*;
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[path = "paint/cache_layer_scope_tests.rs"]
            mod scope_tests;
            #[path = "paint/cache_layer_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod content {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::content::shape;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::content::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod shape_patch {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::content::shape_patch::*;
                #[path = "paint/content/shape_patch/dot_cycle_tests.rs"]
                mod dot_cycle_tests;
                #[cfg(not(target_arch = "wasm32"))]
                #[path = "paint/content/shape_patch/gpu_tests.rs"]
                mod gpu_tests;
                #[path = "paint/content/shape_patch/tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod text {
                #[allow(unused_imports)]
                use self::opening::Opening;
                #[allow(unused_imports)]
                use super::{icon::IconPaint, *};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::content::text::*;
                #[path = "paint/content/text/outline_glide_tests.rs"]
                mod outline_glide_tests;
                #[path = "paint/content/text/reveal_tests.rs"]
                mod reveal_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod field {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::content::text::field::*;
                    #[path = "paint/content/text/field_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod inh {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::inh::*;
            #[path = "paint/screen_box_tests.rs"]
            mod screen_box_tests;
            #[path = "paint/screen_scale_tests.rs"]
            mod screen_scale_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod keep {
            #[cfg(debug_assertions)]
            #[allow(unused_imports)]
            use self::copy::should_panic_on_mismatch;
            #[allow(unused_imports)]
            use self::layout_shift::swap_twin;
            #[allow(unused_imports)]
            use self::reclip::headroom_for;
            #[allow(unused_imports)]
            use self::reclip::{LARGE_ALLOC_BYTES, headroom_1_125};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::keep::*;
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicU32, Ordering};
            #[path = "paint/keep_atlas_tests.rs"]
            mod atlas_tests;
            #[path = "paint/keep_bank_tests.rs"]
            mod bank_tests;
            #[path = "paint/keep/layout_shift_tests.rs"]
            mod layout_shift_tests;
            #[path = "paint/keep/layout_shift_virtual_tests.rs"]
            mod layout_shift_virtual_tests;
            #[path = "paint/keep_modal_tests.rs"]
            mod modal_tests;
            #[path = "paint/keep_pixels_tests.rs"]
            mod pixels_tests;
            #[path = "paint/keep_raise_tests.rs"]
            mod raise_tests;
            #[path = "paint/keep_rebuilt_tests.rs"]
            mod rebuilt_tests;
            #[path = "paint/keep_scaled_tests.rs"]
            mod scaled_tests;
            #[path = "paint/keep/slack_text_tests.rs"]
            mod slack_text_tests;
            #[path = "paint/keep/subtree_pruners_tests.rs"]
            mod subtree_pruners_tests;
            #[path = "paint/keep_tests.rs"]
            mod tests;
            #[path = "paint/keep_trim_tests.rs"]
            mod trim_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod copy {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::frame::stage::PaintKeepMissReason;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::copy::*;
                #[path = "paint/keep/copy_inh_tests.rs"]
                mod copy_inh_tests;
                #[path = "paint/keep/copy_tests.rs"]
                mod copy_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod cycle {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::cycle::scroll;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::cycle::*;
                #[allow(unused_imports)]
                use std::convert::Infallible;
                #[path = "paint/cycle/caret_gate_tests.rs"]
                mod caret_gate_tests;
                #[path = "paint/cycle/caret_shape_tests.rs"]
                mod caret_shape_tests;
                #[path = "paint/cycle/dot_cycle_tests.rs"]
                mod dot_cycle_tests;
                #[path = "paint/cycle_fast_tests.rs"]
                mod fast_tests;
                #[path = "paint/cycle/sequence_tests.rs"]
                mod sequence_tests;
                #[path = "paint/cycle_tests.rs"]
                mod tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod quiet {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::keep::cycle::quiet::*;
                    #[path = "paint/cycle_quiet_tests.rs"]
                    mod quiet_tests;
                    #[path = "paint/cycle/quiet_track_offset_tests.rs"]
                    mod quiet_track_offset_tests;
                    #[path = "paint/cycle/unchanged_leak_tests.rs"]
                    mod unchanged_leak_tests;
                }
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod layout_shift {
                #[allow(unused_imports)]
                use self::offscreen::{offscreen_node_rect_px, offscreen_still_hidden_xy};
                #[allow(unused_imports)]
                use self::outline::validate_outline_text_x;
                #[allow(unused_imports)]
                use self::slack_text::{SlackTextPatch, check_slack_text_leaf};
                #[allow(unused_imports)]
                use self::verify::shift_group_rect;
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::frame::stage::PaintKeepMissReason;
                #[allow(unused_imports)]
                use crate::runtime::paint::build::pose;
                #[allow(unused_imports)]
                use crate::runtime::paint::retained::keep::prev_paint_slices;
                #[allow(unused_imports)]
                use crate::runtime::rect::intersect;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::layout_shift::*;
                #[path = "paint/keep/layout_shift/sticky_tests.rs"]
                mod sticky_tests;
                #[path = "paint/keep/layout_shift/xy_tests.rs"]
                mod xy_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod slack_text {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::keep::layout_shift::slack_text::*;
                    #[path = "paint/keep/layout_shift/slack_text_bounds_tests.rs"]
                    mod slack_text_bounds_tests;
                }
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod scan {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::scan::*;
                #[path = "paint/keep_scan_tests.rs"]
                mod tests;
                #[path = "paint/keep_scan_clean_spans_tests.rs"]
                mod clean_spans_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod upload_prefix {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::keep::scan::upload_prefix::retained;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::keep::scan::upload_prefix::*;
                    #[path = "paint/build/upload_prefix_layers_tests.rs"]
                    mod upload_prefix_layers_tests;
                    #[path = "paint/build/upload_prefix_tests.rs"]
                    mod upload_prefix_tests;
                    #[doc(hidden)]
                    #[path = "."]
                    pub mod certify {
                        #[allow(unused_imports)]
                        use super::*;
                        #[allow(unused_imports)]
                        pub use rune_runtime_paint::runtime::paint::keep::scan::upload_prefix::certify::*;
                        #[path = "paint/build/upload_prefix/certify_tests.rs"]
                        mod tests;
                        #[path = "paint/build/upload_prefix/certify_retained_tests.rs"]
                        mod retained_tests;
                    }
                }
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod shift {
                #[allow(unused_imports)]
                use super::reclip::{near_coord, near_rect};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::runtime::rect::{inset_edge, union};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::shift::*;
                #[allow(unused_imports)]
                use std::hash::Hasher;
                #[path = "paint/shift/contain_tests.rs"]
                mod contain_tests;
                #[path = "paint/shift/fade_tests.rs"]
                mod fade_tests;
                #[path = "paint/shift/fling_virtual_tests.rs"]
                mod fling_virtual_tests;
                #[path = "paint/shift_reach_tests.rs"]
                mod reach_tests;
                #[path = "paint/shift_relax_tests.rs"]
                mod relax_tests;
                #[path = "paint/shift/replay_tests.rs"]
                mod replay_tests;
                #[path = "paint/shift/rigid_tests.rs"]
                mod rigid_tests;
                #[path = "paint/shift/rounded_tests.rs"]
                mod rounded_tests;
                #[path = "paint/shift_shadow_tests.rs"]
                mod shadow_tests;
                #[path = "paint/shift/shape_tests.rs"]
                mod shape_tests;
                #[path = "paint/shift_snap_tests.rs"]
                mod snap_tests;
                #[path = "paint/shift_tests.rs"]
                mod tests;
                #[path = "paint/shift_unsnapped_tests.rs"]
                mod unsnapped_tests;
                #[path = "paint/shift_virtual_tests.rs"]
                mod virtual_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod slide {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::keep::slide::*;
                #[allow(unused_imports)]
                use std::ops::Range;
                #[path = "paint/slide_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod pixel_snap {
            #[allow(unused_imports)]
            use self::edges::snap_with;
            #[allow(unused_imports)]
            use self::edges::{snap_with_shift_cap, start};
            #[allow(unused_imports)]
            use self::layer::{
                IDENTITY, Layer, LayerPhase, LayerPose, LayerSnap, NO_LAYER, affine, far, reach,
                scale_map,
            };
            #[allow(unused_imports)]
            use crate::runtime::HashMap;
            #[allow(unused_imports)]
            use rune_motion::{NodeId, Presented, Rect};
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::pixel_snap::*;
            #[path = "paint/pixel_snap_layer_tests.rs"]
            mod layer_tests;
            #[path = "paint/rigid_glide_tests.rs"]
            mod rigid_glide_tests;
            #[path = "paint/pixel_snap/rigid_target_tests.rs"]
            mod rigid_target_tests;
            #[path = "paint/pixel_snap/rigid_wheel_tests.rs"]
            mod rigid_wheel_tests;
            #[path = "paint/pixel_snap/thin_sticky_tests.rs"]
            mod thin_sticky_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod quads {
            #[allow(unused_imports)]
            use self::packed::{GLIDE_PHASE_SLOTS, StyleMap, fill_bufs, translation_delta};
            #[allow(unused_imports)]
            use self::packed::{
                MAX_EXTRA_STYLES, band_pen_metrics, valid_axis_delta_for_test, x_half_dist_for_test,
                y_half_dist_for_test,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::text::LayoutId;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::quads::GlyphQuad;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::quads::*;
            #[path = "paint/quads/admission_tests.rs"]
            mod admission_tests;
            #[path = "paint/quads_fractional_tests.rs"]
            mod fractional_tests;
            #[path = "paint/quads/glide_tests.rs"]
            mod glide_tests;
            #[path = "paint/quads/pool_tests.rs"]
            mod pool_tests;
            #[path = "paint/quads/probe_tests.rs"]
            mod probe_tests;
            #[path = "paint/quads_tests.rs"]
            mod tests;
            #[path = "paint/quads/window_tests.rs"]
            mod window_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod packed {
                #[allow(unused_imports)]
                use super::{CachedQuads, QuadMeta};
                #[allow(unused_imports)]
                use crate::render::{Instance, KIND_GLYPH};
                #[allow(unused_imports)]
                use crate::runtime::HashMap;
                #[allow(unused_imports)]
                use crate::runtime::paint::keep::cycle::CyclePaint;
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::quads::packed::*;
                #[path = "paint/quads/packed_tests.rs"]
                mod emit_fast_path_tests;
            }
        }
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
            #[path = "paint/retained/auto_pose_tests.rs"]
            mod auto_pose_tests;
            #[path = "paint/retained/chrome_splice_tests.rs"]
            mod chrome_splice_tests;
            #[path = "paint/retained/chrome_tests.rs"]
            mod chrome_tests;
            #[path = "paint/retained/coverage_tests.rs"]
            mod coverage_tests;
            #[path = "paint/retained/keep_tests.rs"]
            mod keep_tests;
            #[path = "paint/retained/motion_passthrough_tests.rs"]
            mod motion_passthrough_tests;
            #[path = "paint/retained/pose_focus_hold_tests.rs"]
            mod pose_focus_hold_tests;
            #[path = "paint/retained/side_table_tests.rs"]
            mod side_table_tests;
            #[path = "paint/retained/scroll_fade_pose_tests.rs"]
            mod scroll_fade_pose_tests;
            #[path = "paint/retained/sticky_pose_tests.rs"]
            mod sticky_pose_tests;
            #[path = "paint/retained/timeline_pose_tests.rs"]
            mod timeline_pose_tests;
            #[cfg(not(target_arch = "wasm32"))]
            #[path = "paint/retained/virtual_pose_gpu_tests.rs"]
            mod virtual_pose_gpu_tests;
            #[path = "paint/retained/virtual_pose_tests.rs"]
            mod virtual_pose_tests;
            #[path = "paint/retained/wheel_pose_tests.rs"]
            mod wheel_pose_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod fallback {
                #[allow(unused_imports)]
                use crate::present::{
                    CapturedLayer, FallbackReason, LayerTraits, MAX_OVERLAY_OCCLUDERS,
                    OpenRetainedCapture, PresentRect, intersect_instance_clip,
                };
                #[allow(unused_imports)]
                use crate::runtime::RuntimeCore;
                #[allow(unused_imports)]
                use crate::runtime::paint::pixel_snap;
                #[allow(unused_imports)]
                use rune_paint::{Blend, ClipCurve, Instance, Kind, LayerSpec};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::retained::fallback::*;
                #[doc(hidden)]
                #[path = "."]
                pub mod traits {
                    #[allow(unused_imports)]
                    use crate::present::LayerTraits;
                    #[allow(unused_imports)]
                    use crate::runtime::RuntimeCore;
                    #[allow(unused_imports)]
                    use crate::runtime::paint::retained::RetainedOpenArgs;
                    #[allow(unused_imports)]
                    use crate::runtime::paint::retained::virtual_window::{
                        has_blocking_viewport_root_observer, has_non_visible_rows_observer,
                    };
                    #[allow(unused_imports)]
                    use rune_motion::NodeId;
                    #[allow(unused_imports)]
                    pub use rune_runtime_paint::runtime::paint::retained::fallback::traits::*;
                    #[path = "paint/retained/fallback/traits_tests.rs"]
                    mod tests;
                }
            }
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
                #[path = "paint/retained/wheel_pose/survival_tests.rs"]
                mod survival_tests;
                #[path = "paint/retained/wheel_pose/visible_slide_tests.rs"]
                mod visible_slide_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod shadow {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::tracks as motion_tracks;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::shadow::*;
            #[path = "paint/shadow_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod shape {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_paint::runtime::paint::shape::*;
            #[path = "paint/shape_active_splice_isolation_tests.rs"]
            mod active_splice_isolation_tests;
            #[path = "paint/shape_active_splice_tests.rs"]
            mod active_splice_tests;
            #[path = "paint/shape/diagram_tests.rs"]
            mod diagram_tests;
            #[path = "paint/shape/fill_parity_tests.rs"]
            mod fill_parity_tests;
            #[path = "paint/shape_live_tests.rs"]
            mod live_tests;
            #[path = "paint/shape_rev_tests.rs"]
            mod rev_tests;
            #[path = "paint/shape/rotate_box_tests.rs"]
            mod rotate_box_tests;
            #[path = "paint/shape/stroke_tests.rs"]
            mod stroke_tests;
            #[path = "paint/shape_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod dashed {
                #[allow(unused_imports)]
                use super::stroke::with_paint_stroke_scratch;
                #[allow(unused_imports)]
                use crate::render::{Instance, KIND_SEGMENT};
                #[allow(unused_imports)]
                use crate::runtime::paint::pixel_snap;
                #[allow(unused_imports)]
                use crate::shape::{LineCap, StrokeStyle};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::shape::dashed::*;
                #[path = "paint/shape/dashed_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod gradient {
                #[allow(unused_imports)]
                use self::mesh::{emit_solid_mesh, push_linear, push_radial};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::shape::{Gradient, GradientKind};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::shape::gradient::*;
                #[allow(unused_imports)]
                use std::cell::{RefCell, RefMut};
                #[path = "paint/shape/gradient_parity_tests.rs"]
                mod parity_tests;
                #[path = "paint/shape/gradient_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod stroke {
                #[allow(unused_imports)]
                use crate::render::Instance;
                #[allow(unused_imports)]
                use crate::runtime::paint::pixel_snap;
                #[allow(unused_imports)]
                use crate::shape::{LineCap, LineJoin, StrokeStyle};
                #[allow(unused_imports)]
                pub use rune_runtime_paint::runtime::paint::shape::stroke::*;
                #[allow(unused_imports)]
                use std::cell::{RefCell, RefMut};
                #[allow(unused_imports)]
                use std::hash::{Hash, Hasher};
                #[path = "paint/shape/stroke_fast_tests.rs"]
                mod fast_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod soft_edges {
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::soft_edges::*;
            #[path = "paint/soft_edges_layer_tests.rs"]
            mod layer_tests;
            #[path = "paint/soft_edges_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod state {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::state::*;
            #[path = "paint/state_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod layer_order {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::state::layer_order::*;
                #[path = "paint/state/layer_order_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod tracks {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::tracks::*;
            #[path = "live_colors_tests.rs"]
            mod live_colors_tests;
            #[path = "paint_tracks_tests.rs"]
            mod tests;
        }
    }
}
