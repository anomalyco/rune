//! Split runtime integration test harness: `runtime::commit`.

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
    pub use rune_runtime_paint::runtime::paint;
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_paint::runtime::text_fill;
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_a11y::runtime::web;
    include!("runtime_shim/runtime_uses.rs");

    #[doc(hidden)]
    #[path = "."]
    pub mod commit {
        #[allow(unused_imports)]
        use self::fired::Fired;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::*;
        #[path = "commit/eager_scroll_cull_edge_tests.rs"]
        mod eager_scroll_cull_edge_tests;
        #[path = "commit/eager_scroll_cull_tests.rs"]
        mod eager_scroll_cull_tests;
        #[path = "commit/focus_retry_memo_tests.rs"]
        mod focus_retry_memo_tests;
        #[path = "commit/live_unbind_tests.rs"]
        mod live_unbind_tests;
        #[path = "commit/prune_scroll_tests.rs"]
        mod prune_scroll_tests;
        #[path = "commit/prune_tests.rs"]
        mod prune_tests;
        #[path = "commit/slot_shuffle_parity_tests.rs"]
        mod slot_shuffle_parity_tests;
        #[path = "commit/virtual_rows_culled_cache_tests.rs"]
        mod virtual_rows_culled_cache_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod apply {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply::*;
            #[path = "commit/apply_fast_tests.rs"]
            mod fast_tests;
            #[path = "commit/apply_lazy_tests.rs"]
            mod lazy_tests;
            #[path = "commit/settle_overscan_tests.rs"]
            mod settle_overscan_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod exits {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::apply::exits::*;
                #[path = "commit/apply/exits_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod flying {
                #[allow(unused_imports)]
                use super::super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::apply::flying::*;
                #[path = "commit/apply/flying_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod growth {
                #[allow(unused_imports)]
                use self::helpers::{apply_causal_pinned_deltas, merge_growth_order, rides_from_end};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::apply::growth::*;
                #[path = "commit/apply/growth_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod unkeyed {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::apply::unkeyed::*;
                #[cfg(debug_assertions)]
                #[allow(unused_imports)]
                use std::collections::BTreeSet;
                #[cfg(debug_assertions)]
                #[allow(unused_imports)]
                use std::sync::Mutex;
                #[path = "commit/apply/unkeyed_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod apply_scratch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply_scratch::*;
            #[path = "commit/apply_scratch_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod eager_scroll_cull {
            #[allow(unused_imports)]
            use self::cache::{
                CachedRows, RowSpan, collect_external_targets, ensure_row_text_shapes,
                resolve_list_rows,
            };
            #[allow(unused_imports)]
            use self::eligibility::{
                PinContext, inset_all_auto, list_style_eligible, margin_non_neg_no_auto,
                node_has_transform_or_motion,
            };
            #[allow(unused_imports)]
            use self::materialize::solve_single_row_subtree;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::Flow;
            #[allow(unused_imports)]
            use rune_layout::{MIN_SCROLL_CULL_ROWS, ScrollCullTarget};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::eager_scroll_cull::*;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "commit/eager_scroll_cull/materialize_tests.rs"]
            mod materialize_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod flatten {
            #[allow(unused_imports)]
            use self::cold::{pack_cold_owned, pack_cold_ref};
            #[allow(unused_imports)]
            use self::node_prep::{
                inherit_hover_within, inherit_lang, resolve_path_and_id, take_foreground,
            };
            #[allow(unused_imports)]
            use self::source::{
                ChildEnv, ColdMeta, FlattenEl, Picture, ScrollXChild, StyleBuf, apply_scroll_x_child,
                merge_path_handlers, picture_key, picture_side,
            };
            #[allow(unused_imports)]
            use self::text_prep::{prepare_text, text_measure_key};
            #[allow(unused_imports)]
            use super::path::push_segment;
            #[allow(unused_imports)]
            use super::path::push_usize;
            #[allow(unused_imports)]
            use super::path::segment_matches_key;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::ElFlags;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::cold;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::demote_input;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::flatten_node;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::flatten_with_buf;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::iter;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::node_prep;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::source;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::text_prep;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::*;
            #[path = "commit/flatten_tests.rs"]
            mod flatten_tests;
            #[path = "commit/inline_motion_tests.rs"]
            mod inline_motion_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod plain_reuse {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::flatten::plain_reuse::*;
                #[path = "commit/flatten/plain_reuse_tests.rs"]
                mod plain_reuse_tests;
                #[path = "commit/flatten/plain_reuse_unkeyed_tests.rs"]
                mod plain_reuse_unkeyed_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod container {
                    #[allow(unused_imports)]
                    use super::super::iter::FlattenInput;
                    #[allow(unused_imports)]
                    use super::super::*;
                    #[allow(unused_imports)]
                    use super::{MAX_PLAIN_REUSE_CHILDREN, try_reuse_plain_same_slot};
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::flatten::plain_reuse::container::*;
                    #[path = "commit/flatten/plain_reuse/container_tests.rs"]
                    mod container_tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod live_size {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::live_size::*;
            #[path = "commit/animated_size_tests.rs"]
            mod animated_size_tests;
            #[path = "commit/live_size/reflow_edge_tests.rs"]
            mod live_text_reflow_edge_tests;
            #[path = "commit/live_text_reflow_tests.rs"]
            mod live_text_reflow_tests;
            #[path = "commit/live_size_review_tests.rs"]
            mod review_tests;
            #[path = "commit/live_size_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod indices {
                #[allow(unused_imports)]
                use super::super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::live_size::indices::*;
                #[path = "commit/live_size/indices_tests.rs"]
                mod tests;
                #[path = "commit/live_size/text_reuse_tests.rs"]
                mod text_reuse_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod reflow {
                #[allow(unused_imports)]
                use super::super::*;
                #[allow(unused_imports)]
                use crate::el::{Anchor, Flow, Pin};
                #[allow(unused_imports)]
                use crate::runtime::anchor::{anchor_index_in, boundary_index_live};
                #[allow(unused_imports)]
                use crate::runtime::key_index::KeyIndex;
                #[allow(unused_imports)]
                use crate::runtime::types::InputIndices;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::live_size::reflow::*;
                #[path = "commit/live_size/reflow_rebuild_tests.rs"]
                mod reflow_rebuild_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod measure {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::ElFlags;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::measure::*;
            #[path = "commit/region_virtual_rows_tests.rs"]
            mod region_virtual_rows_tests;
            #[path = "commit/measure/tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod virtuals {
                #[allow(unused_imports)]
                use self::scroll_ctx::{
                    AxisScrollCtx, HintedIter, OwnedAxisScrollCtx, WindowedList, windowed_lists,
                };
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::measure::virtuals::*;
                #[path = "commit/measure/virtuals/axis_scrollport_tests.rs"]
                mod axis_scrollport_tests;
                #[path = "commit/measure/virtuals/grid_measure_tests.rs"]
                mod grid_measure_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod keeps {
                    #[allow(unused_imports)]
                    use crate::runtime::virtual_list::enclosing_growth as eg;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::measure::virtuals::keeps::*;
                    #[path = "commit/measure/virtuals/keeps_tests.rs"]
                    mod tests;
                }
                #[doc(hidden)]
                #[path = "."]
                pub mod resize_proportion {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    use crate::el::virtual_list::{SelectBudget, VirtualList, VirtualListUndo};
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::measure::virtuals::resize_proportion::*;
                    #[path = "commit/measure/virtuals/resize_proportion_tests.rs"]
                    mod tests;
                }
                #[doc(hidden)]
                #[path = "."]
                pub mod window {
                    #[allow(unused_imports)]
                    use super::scroll_ctx::{exact_need_for_virtual, warn_virtual_once};
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::measure::virtuals::window::*;
                    #[path = "commit/measure/virtuals/prefix_hydration_tests.rs"]
                    mod prefix_hydration_tests;
                    #[path = "commit/measure/virtuals/window_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod memo_reuse {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::memo_reuse::*;
            #[path = "memo_reuse_live_text_tests.rs"]
            mod live_text_tests;
            #[path = "memo_reuse_scaling_tests.rs"]
            mod scaling_tests;
            #[path = "memo_reuse_tests.rs"]
            mod tests;
            #[path = "commit/wrap_glide_reuse_tests.rs"]
            mod wrap_glide_reuse_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod cache_commit {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::memo_reuse::cache_commit::*;
                #[path = "commit/memo_reuse/cache_commit_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod parked {
                #[allow(unused_imports)]
                use self::data::{NestedFlat, ParkedAt, ParkedHeader};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::memo_reuse::parked::*;
                #[allow(unused_imports)]
                use std::collections::VecDeque;
                #[path = "commit/memo_reuse/parked_deferred_tests.rs"]
                mod deferred_tests;
                #[path = "commit/memo_reuse/parked_nested_tests.rs"]
                mod nested_tests;
                #[path = "commit/memo_reuse/parked_nested_extra_tests.rs"]
                mod nested_extra_tests;
                #[path = "commit/memo_reuse/parked_row_tests.rs"]
                mod row_tests;
                #[path = "commit/memo_reuse/parked_slots_tests.rs"]
                mod slots_tests;
                #[path = "commit/memo_reuse/parked_tests.rs"]
                mod tests;
                #[path = "commit/memo_reuse/parked_warm_tests.rs"]
                mod warm_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod siblings {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::memo_reuse::siblings::*;
                #[path = "commit/memo_reuse/siblings_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod parked_virtuals {
            #[allow(unused_imports)]
            use crate::el::virtual_list::{VirtualList, VirtualParkEnv};
            #[allow(unused_imports)]
            use crate::runtime::HashMap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::parked_virtuals::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[path = "commit/parked_virtuals_tests.rs"]
            mod tests;
            #[cfg(not(target_arch = "wasm32"))]
            #[path = "commit/parked_virtuals_trim_tests.rs"]
            mod trim_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod portal {
            #[allow(unused_imports)]
            use super::path::{portal_prefix, push_portal_root, push_segment};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::portal::PortalFlags;
            #[allow(unused_imports)]
            use crate::el::portal::{overlay_target_gen, portal_gen, scan_portal_flags};
            #[allow(unused_imports)]
            use crate::el::{ElFlags, EscapeBand, Flow, OverlayTarget, PortalMeta, PortalSlot};
            #[allow(unused_imports)]
            use rune_motion::Spring;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::portal::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "commit/portal_lifecycle_tests.rs"]
            mod lifecycle_tests;
            #[path = "commit/portal_regression_tests.rs"]
            mod regression_tests;
            #[path = "commit/portal_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod prune {
            #[allow(unused_imports)]
            use self::flags::{
                F_ABOVE, F_BACKDROP_BOUNDARY, F_CACHE, F_DISABLED, F_DISSOLVE, F_DRAWN_LAYOUT,
                F_EXPLICIT_CURSOR, F_GROUP_MOTION, F_GROUP_SCALE, F_HOVER_ALONE, F_HOVER_CHANGE,
                F_HOVER_GROUP, F_HOVER_OR_PRESS, F_HOVER_SCALE, F_HOVER_SHARE, F_ICON_HELP, F_KEY_UP,
                F_LINK_HELP, F_LINK_HOVER, F_LIVE_PIXELS, F_LOOP, F_MOUNT, F_NON_PREORDER,
                F_PAINT_ORDER, F_PIXEL_ASPECT, F_POINTER_LOCK, F_POINTER_MOVE, F_RAISE,
                F_SECURE, F_STICKY, F_TEXT_HELP, F_TEXT_HOVER_OFFSET, F_UNMOUNT,
                classify_node_flags, propagate_secure_flags,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::prune::*;
            #[path = "commit/incremental_lists_tests.rs"]
            mod incremental_lists_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod relayout {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::relayout::measure;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::relayout::*;
            #[path = "commit/relayout/paragraph_reuse_tests.rs"]
            mod paragraph_reuse_tests;
            #[path = "commit/relayout/tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod remount {
            #[allow(unused_imports)]
            use self::emit::{ListPlan, Plan};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::remount::*;
            #[path = "commit/remount/boundary_fallback_tests.rs"]
            mod boundary_fallback_tests;
            #[path = "commit/remount/boundary_multi_tests.rs"]
            mod boundary_multi_tests;
            #[path = "commit/remount/boundary_overlay_tests.rs"]
            mod boundary_overlay_tests;
            #[path = "commit/remount/boundary_parity_tests.rs"]
            mod boundary_parity_tests;
            #[path = "commit/remount/boundary_scoping_tests.rs"]
            mod boundary_scoping_tests;
            #[path = "commit/remount/scratch_tests.rs"]
            mod scratch_tests;
            #[path = "commit/settle_unpinned_tests.rs"]
            mod settle_unpinned_tests;
            #[path = "commit/remount/tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod boundary {
                #[allow(unused_imports)]
                use self::validation::{fixed_box_edges_ok, is_auto_or_fixed_lpa, is_fixed_lpa};
                #[allow(unused_imports)]
                use super::emit::{ListPlan, Plan};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::remount::boundary::*;
                #[doc(hidden)]
                #[path = "."]
                pub mod reads {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::remount::boundary::reads::*;
                    #[path = "commit/remount/boundary/reads_tests.rs"]
                    mod tests;
                }
                #[doc(hidden)]
                #[path = "."]
                pub mod solve {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    use super::{
                        EmitBoundary, RemountBoundaryBlocker, RemountBoundaryEnv,
                        validate_interior_subtree,
                    };
                    #[allow(unused_imports)]
                    use crate::el::{Flow, Pin};
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::remount::boundary::solve::*;
                    #[path = "commit/remount/boundary/solve_tests.rs"]
                    mod solve_tests;
                }
                #[doc(hidden)]
                #[path = "."]
                pub mod validation {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    use crate::el::Pin;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::remount::boundary::validation::*;
                    #[path = "commit/remount/boundary/validation_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod retained {
            #[allow(unused_imports)]
            use self::eligibility::{
                arr_close, el_splice_blocker, has_interior_scrollport,
                node_has_external_layout_dep, node_subtree_spliceable, path_eq_or_under, rect_close,
                repair_child_keys,
            };
            #[allow(unused_imports)]
            use self::solve::{
                UntouchedScan, has_definite_size, is_independent_subtree_container,
                mark_plans_dirty_to_root,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::memo::retained::{RetainedBuilderFn, RetainedFallbackReason};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::retained::*;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "commit/retained/coalesce_tests.rs"]
            mod coalesce_tests;
            #[path = "commit/retained/exiting_splice_tests.rs"]
            mod exiting_splice_tests;
            #[path = "commit/retained/in_place_tests.rs"]
            mod in_place_tests;
            #[path = "commit/retained/latch_tests.rs"]
            mod latch_tests;
            #[path = "commit/retained/optimistic_subtree_tests.rs"]
            mod optimistic_subtree_tests;
            #[path = "commit/retained/scroll_splice_tests.rs"]
            mod scroll_splice_tests;
            #[path = "commit/retained/subtree_layout_tests.rs"]
            mod subtree_layout_tests;
            #[path = "commit/retained/virtual_splice_tests.rs"]
            mod virtual_splice_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod eligibility {
                #[allow(unused_imports)]
                use super::solve::UntouchedScan;
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::el::ElFlags;
                #[allow(unused_imports)]
                use crate::memo::retained::{EnvStamp, RetainedFallbackReason};
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::retained::eligibility::*;
                #[allow(unused_imports)]
                use std::ops::Range;
                #[path = "commit/retained/ime_splice_tests.rs"]
                mod ime_splice_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod text_layout {
            #[allow(unused_imports)]
            use self::elision::{cut_bounds, has_pill_overlap};
            #[allow(unused_imports)]
            use self::leaf_measure::placeholder_height;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::CeilTo;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::ChangedParagraphs;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::FIT_SLACK;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::ReleasedText;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::ReleasedTextMap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::can_keep_carried_single_line_layout;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::can_keep_live_text_layout;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::can_keep_reused_text_layout;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::caret_index;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::clamped_height;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::content_width;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::custom_elision;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::edited;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::elide_custom_layout;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::line_alignment;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::needs_inline_placement;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::placeholder_indent;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::placeholder_measure_key;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::placeholder_options;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::placeholder_vgap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::placeholder_wraps;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::plain_wrap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::release_kept_layouts;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::release_non_paragraph_layout;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::seq_columns_height_changed;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::single_line_fits_without_elision;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::single_line_offset;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::single_line_scroll;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_extent;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_height;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_width_sensitive;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_x;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_x_flow;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::text_y;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::*;
            #[path = "commit/text_layout_reuse_tests.rs"]
            mod reuse_tests;
            #[path = "commit/text_layout_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod elision {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::text_layout::elision::Elision;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::text_layout::elision::*;
                #[doc(hidden)]
                #[path = "."]
                pub mod bounded {
                    #[allow(unused_imports)]
                    use super::super::{FIT_SLACK, Rc, TextSpec, TextSystem};
                    #[allow(unused_imports)]
                    use super::{
                        Elision, cut_bounds, last_line_width, spec_elide_keys, spec_middle_options,
                    };
                    #[allow(unused_imports)]
                    use crate::text::BrokenParagraph;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::commit::text_layout::elision::bounded::*;
                    #[path = "commit/text_layout/elision/bounded_tests.rs"]
                    mod tests;
                }
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod leaf_measure {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::text_layout::leaf_measure::*;
                #[path = "commit/text_layout/leaf_measure_tests.rs"]
                mod tests;
            }
        }
    }
}
