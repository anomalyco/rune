//! Split runtime integration test harness: remaining `runtime::*` modules.

include!("runtime_shim/root.rs");

#[doc(hidden)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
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
    pub use rune_runtime_a11y::runtime::web;
    include!("runtime_shim/runtime_uses.rs");

    mod anchor_fit_tests;
    mod anchored_grow_tests;
    mod any_handlers_tests;
    mod aspect_fit_tests;
    mod aspect_ratio_tests;
    mod clip_x_tests;
    mod data_tests;
    mod drop_feedback_tests;
    mod drop_handles_tests;
    mod drop_tests;
    mod drop_text_tests;
    mod elements_tests;
    mod grid_gaps_tests;
    mod grid_tests;
    mod grid_tracks_tests;
    mod key_capture_tests;
    mod languages_tests;
    mod layout_seed_tests;
    mod line_clamp_tests;
    mod live_check_tests;
    mod live_only_tests;
    mod on_key_tests;
    mod panic_recovery_tests;
    mod pixel_snap_tests;
    mod poll_after_handlers_tests;
    mod prefix_layout_tests;
    #[cfg(feature = "media")]
    mod recorder_tests;
    mod select_all_tests;
    mod selection_api_tests;
    mod selection_enabled_tests;
    mod size_tests;
    mod timer_wake_tests;
    mod trailing_space_tests;
    mod truncate_fade_tests;
    mod truncate_tests;
    #[cfg(feature = "media")]
    mod video_tests;
    mod virtual_store_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod anchor {
        #[allow(unused_imports)]
        use super::key_index::KeyIndex;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::{Anchor, Side};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::anchor::*;
        #[path = "anchor_boundary_tests.rs"]
        mod boundary_tests;
        #[path = "anchor_index_tests.rs"]
        mod index_tests;
        #[path = "anchor_order_tests.rs"]
        mod order_tests;
        #[path = "anchor_placement_tests.rs"]
        mod placement_tests;
        #[path = "anchor_rect_tests.rs"]
        mod rect_tests;
        #[path = "anchor_zoom_motion_tests.rs"]
        mod zoom_motion_tests;
        #[path = "anchor_zoom_tests.rs"]
        mod zoom_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod fit {
            #[allow(unused_imports)]
            use super::{
                Anchor, CompactStyle, LayoutEngine, Measurement, Node, Side, anchor_bounds,
                anchor_bounds_zoomed, anchor_index, anchor_position, boundary_index,
                clean_viewport_bounds, inherited_zoom, length, rect_all_finite, sanitize_gap,
                sanitize_zoom, sticky, zoomed_gap, zoomed_rect,
            };
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::anchor::fit::*;
            #[path = "anchor/fit_tests.rs"]
            mod fit_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod layout {
            #[allow(unused_imports)]
            use super::{
                Align, Anchor, HashMap, LayoutEngine, MRect, Measurement, Node, NodeId, ScrollState,
                Side, anchor_bounds, anchor_bounds_zoomed, anchor_index, boundary_index,
                clean_viewport_bounds, in_subtree, inherited_zoom, rect_all_finite, sanitize_zoom,
                sticky, types, zoomed_gap, zoomed_rect,
            };
            #[allow(unused_imports)]
            use crate::el::{Flow, Pin};
            #[allow(unused_imports)]
            use crate::runtime::memo_reuse::ReusedSpan;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::anchor::layout::*;
            #[path = "anchor/layout/reused_tests.rs"]
            mod reused_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod deferred {
                #[allow(unused_imports)]
                use super::{
                    MRect, Measurement, Node, NodeId, anchor_bounds, anchor_bounds_zoomed,
                    anchor_index, anchor_position, boundary_index, clean_viewport_bounds,
                    clear_resolved_anchor, in_subtree, inherited_zoom, propagate_placed_subtree_with,
                    rect_all_finite, sanitize_zoom, sticky, store_resolved_anchor, zoomed_gap,
                    zoomed_rect,
                };
                #[allow(unused_imports)]
                use crate::runtime::memo_reuse::ReusedSpan;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::anchor::layout::deferred::*;
                #[path = "anchor/layout/deferred_tests.rs"]
                mod deferred_tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod api {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::elements;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::frame;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::motion;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::selection;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::*;

        #[doc(hidden)]
        #[path = "."]
        pub mod paint {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::api::paint::PaintBuffers;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::api::paint::*;
            #[path = "api/paint_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod cx {
        #[allow(unused_imports)]
        use crate::{El, col, el, row, text};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::*;
        #[path = "cx/display_features_tests.rs"]
        mod display_features_tests;
        #[path = "cx/edr_headroom_tests.rs"]
        mod edr_headroom_tests;
        #[path = "cx/network_status_tests.rs"]
        mod network_status_tests;
        #[path = "cx/provided_tests.rs"]
        mod provided_tests;
        #[path = "cx/shader_status_tests.rs"]
        mod shader_status_tests;
        #[path = "cx/viewport_tests.rs"]
        mod viewport_tests;
        #[path = "cx/window_size_tests.rs"]
        mod window_size_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod edr_headroom {
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::cx::edr_headroom::*;
            #[path = "cx/edr_headroom_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod keyboard_inset {
            #[allow(unused_imports)]
            use crate::el::KeyboardDismissMode;
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            use crate::runtime::input::action::Action;
            #[allow(unused_imports)]
            use rune_motion::NodeId;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::cx::keyboard_inset::*;
            #[path = "cx/keyboard_inset_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod network_status {
            #[allow(unused_imports)]
            use crate::runtime::{AppDriver, RuntimeCore};
            #[allow(unused_imports)]
            use crate::{NetworkStatus, PanicPhase};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::cx::network_status::*;
            #[path = "cx/network_status_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod shader_status {
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::cx::shader_status::*;
            #[path = "cx/shader_status_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod viewport {
            #[allow(unused_imports)]
            use crate::Cx;
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::cx::viewport::*;
            #[path = "cx/viewport_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod edge_pump {
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::edge_pump::*;
        #[path = "edge_pump/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod elements {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::MatchedHandover;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::Pose;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod inspect {
            #[cfg(feature = "native-surface")]
            #[allow(unused_imports)]
            use super::super::HashMap;
            #[allow(unused_imports)]
            use super::super::{
                Color, HashSet, Node, P_FILL, P_HOVER, P_HOVER_C, P_PRESS, P_PRESS_C, RuntimeCore,
                group_paint_lit, over, paint, paint_tracks, premul, step_up, types,
            };
            #[allow(unused_imports)]
            use rune_layout::prelude::{CompactLength, CoreStyle, Display, FlexboxContainerStyle};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::inspect::*;
            #[path = "elements/inspect_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod occluders {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::occluders::Occluder;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::occluders::*;
            #[path = "elements/occluders_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod overflow {
            #[allow(unused_imports)]
            use super::super::{Node, RuntimeCore, is_elided_inline_child};
            #[allow(unused_imports)]
            use crate::text::TextFlow;
            #[allow(unused_imports)]
            use rune_layout::prelude::{CompactLength, Display, FlexDirection as TaffyFlexDirection};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::overflow::*;
            #[cfg(debug_assertions)]
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[path = "elements/overflow_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod role_query {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::a11y::{Action, ActionData, ActionRequest, Role, TreeId};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::role_query::RoleQueryError;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::role_query::*;
            #[path = "elements/role_query_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod text_hit {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::elements::text_hit::*;
            #[path = "elements/text_hit_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod font_families {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::font_families::*;
        #[path = "font_families_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::motion;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::*;
        #[path = "frame/cold_outline_guard_tests.rs"]
        mod cold_outline_guard_tests;
        #[cfg(feature = "text-edit")]
        #[path = "frame/drain_text_coalesce_tests.rs"]
        mod drain_text_coalesce_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod hidden {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::frame::hidden::*;
            #[path = "frame/app_wake_tests.rs"]
            mod app_wake_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod idle_paint {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::frame::idle_paint::*;
            #[path = "frame/idle_paint_draw_tests.rs"]
            mod draw_tests;
            #[path = "frame/idle_paint_hover_tests.rs"]
            mod hover_tests;
            #[path = "frame/idle_paint_loop_tests.rs"]
            mod loop_tests;
            #[path = "frame/pixels_fast_tests.rs"]
            mod pixels_fast_tests;
            #[path = "frame/idle_paint_stamp_tests.rs"]
            mod stamp_tests;
            #[path = "frame/idle_paint_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod mount {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::frame::mount::*;
            #[path = "frame/mount_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod wakes {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::frame::wakes::*;
            #[path = "frame/wakes_focus_tests.rs"]
            mod focus_tests;
            #[path = "frame/wakes_tests.rs"]
            mod tests;
            #[path = "frame/wall_wakes_tests.rs"]
            mod wall_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hooks {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hooks::grid;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hooks::selection;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hooks::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[cfg(all(target_os = "windows", feature = "media"))]
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[path = "hooks_tests.rs"]
        mod tests;
    }
    #[cfg(feature = "hot")]
    #[doc(hidden)]
    #[path = "."]
    pub mod hot {
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hot::patched_or_original;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hot::*;
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(not(target_arch = "wasm32"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod library {
            #[allow(unused_imports)]
            use super::Hub;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::hot::library::*;
            #[allow(unused_imports)]
            use std::fmt;
            #[allow(unused_imports)]
            use std::fs;
            #[allow(unused_imports)]
            use std::io::{BufRead, BufReader, Write};
            #[allow(unused_imports)]
            use std::net::{SocketAddr, TcpStream};
            #[allow(unused_imports)]
            use std::path::{Path, PathBuf};
            #[allow(unused_imports)]
            use std::sync::{Mutex, OnceLock};
            #[allow(unused_imports)]
            use std::time::Duration;
            #[path = "hot/library_tests.rs"]
            mod tests;
        }
        #[cfg(not(target_arch = "wasm32"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod ws {
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::hot::ws::*;
            #[allow(unused_imports)]
            use std::collections::hash_map::RandomState;
            #[allow(unused_imports)]
            use std::hash::{BuildHasher, Hasher};
            #[allow(unused_imports)]
            use std::io::{self, BufRead, BufReader, Read, Write};
            #[allow(unused_imports)]
            use std::net::{SocketAddr, TcpStream};
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicU64, Ordering};
            #[path = "hot/ws_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod layout_read {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::layout_read::*;
        #[cfg(all(feature = "text-edit", feature = "text-full"))]
        #[path = "layout_read/field_selection_bounds_tests.rs"]
        mod field_selection_bounds_tests;
        #[cfg(all(feature = "text-edit", feature = "text-full"))]
        #[path = "layout_read/field_selection_cache_tests.rs"]
        mod field_selection_cache_tests;
        #[path = "layout_read/scroll_motion_tests.rs"]
        mod scroll_motion_tests;
        #[path = "layout_read/sticky_tests.rs"]
        mod sticky_tests;
        #[path = "layout_read/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod reports {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::layout_read::reports::*;
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[path = "layout_read/coalesce_tests.rs"]
            mod coalesce_tests;
            #[path = "layout_read/fast_paths_tests.rs"]
            mod fast_paths_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod node_lists {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::node_lists::*;
        #[path = "node_lists_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod panic_recovery {
        #[allow(unused_imports)]
        use super::{Action, AppDriver, CommitWhy, Env, RuntimeCore, selectable};
        #[allow(unused_imports)]
        use crate::color::{Color, oklch, oklcha};
        #[allow(unused_imports)]
        use crate::el::{El, Tx, TxHandler, col, el, row, text};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::tok::TextStyle;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::panic_recovery::*;
        #[allow(unused_imports)]
        use std::any::Any;
        #[allow(unused_imports)]
        use std::fmt::{self, Write as _};
        #[allow(unused_imports)]
        use std::panic::{AssertUnwindSafe, catch_unwind};
        #[path = "panic_recovery/boundary_tests.rs"]
        mod boundary_tests;
        #[path = "panic_recovery/teardown_tests.rs"]
        mod teardown_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pick {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::pick::*;
        #[path = "pick_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod rect {
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::rect::*;
        #[path = "rect/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod rest {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::rest::*;
        #[path = "rest_cold_trim_tests.rs"]
        mod cold_trim_tests;
        #[cfg(not(target_arch = "wasm32"))]
        #[path = "rest_glyph_trim_tests.rs"]
        mod glyph_trim_tests;
        #[path = "rest/paragraph_trim_tests.rs"]
        mod paragraph_trim_tests;
        #[path = "rest/text_release_tests.rs"]
        mod text_release_tests;
        #[path = "rest_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod companion {
            #[allow(unused_imports)]
            use super::super::commit_generation;
            #[allow(unused_imports)]
            use rune_core::fx::{FxHashMap, FxHashSet};
            #[allow(unused_imports)]
            use rune_core::rest_hooks::register_thread_trim_hook;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::rest::companion::*;
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[path = "rest/companion_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shared_state {
        #[allow(unused_imports)]
        use super::api::TurnScope;
        #[allow(unused_imports)]
        use super::{AppDriver, AppRefMut, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::shared_state::*;
        #[allow(unused_imports)]
        use std::any::Any;
        #[allow(unused_imports)]
        use std::cell::{Cell, Ref, RefCell, RefMut};
        #[allow(unused_imports)]
        use std::num::NonZeroU64;
        #[allow(unused_imports)]
        use std::rc::{Rc, Weak};
        #[path = "shared_state/tests.rs"]
        mod tests;
        #[path = "shared_state/turn_scope_tests.rs"]
        mod turn_scope_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_fill {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_paint::runtime::text_fill::*;
        #[path = "text_fill_editor_jump_tests.rs"]
        mod editor_jump_tests;
        #[path = "text_fill_evict_tests.rs"]
        mod evict_tests;
        #[path = "text_retire_tests.rs"]
        mod retire_tests;
        #[path = "text_fill_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod turn {
        #[allow(unused_imports)]
        use self::perspective::resolve_perspective_turn;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::Visual;
        #[allow(unused_imports)]
        use crate::render::{
            LayerTransform, affine_bounds, homography_bounds_f64, homography_jacobian_2x2,
            invert_affine_2x3, invert_homography_3x3, mul_homography_3x3, perspective_bounds,
            unturn_point_2x3, unturn_point_3x3,
        };
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::turn::*;
        #[path = "paint/build/affine_tests.rs"]
        mod affine_tests;
        #[path = "paint/build/perspective_3d_tests.rs"]
        mod perspective_3d_tests;
        #[path = "paint/build/perspective_tests.rs"]
        mod perspective_tests;
        #[path = "paint/build/presence_scale_tests.rs"]
        mod presence_scale_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod types {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::AnimSource;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::FrameStats;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::Node;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::TitlebarAction;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::*;
        #[path = "types/topo_tests.rs"]
        mod topo_tests;
        #[path = "width_hold_tests.rs"]
        mod width_hold_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod flags {
            #[allow(unused_imports)]
            use super::RowLayout;
            #[allow(unused_imports)]
            use crate::OptionAsAlt;
            #[allow(unused_imports)]
            use crate::el::{Flow, Pin};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::types::flags::*;
            #[path = "types/flags_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod node_pack {
            #[allow(unused_imports)]
            use self::pool::{alloc_extra_box, recycle_extra_box};
            #[allow(unused_imports)]
            use crate::el::TextSpec;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::types::node_pack::*;
            #[allow(unused_imports)]
            use std::ops::Deref;
            #[path = "types/node_pack"]
            mod path_tests_wrap {
                #[allow(unused_imports)]
                use crate::*;
                #[allow(unused_imports)]
                use rune_el::runtime::node_pack::path::*;
                #[allow(unused_imports)]
                use std::rc::Rc;
                mod path_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod tree_state {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::types::tree_state::*;
            #[path = "types/tree_state/arena_tests.rs"]
            mod arena_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod virtual_items {
        #[allow(unused_imports)]
        use self::fill::{Fill, FillEffect, FillEvent};
        #[allow(unused_imports)]
        use crate::El;
        #[allow(unused_imports)]
        use crate::el::ElFlags;
        #[allow(unused_imports)]
        use crate::runtime::commit::path::{decode_key_segment, node_path};
        #[allow(unused_imports)]
        use crate::runtime::{HashMap, HashSet, Node};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::virtual_items::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[path = "virtual_items/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod fill {
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::virtual_items::fill::*;
            #[path = "virtual_items/fill_tests.rs"]
            mod fill_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod virtual_list {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::virtual_list::*;
        #[path = "virtual_list/fill_resume_tests.rs"]
        mod fill_resume_tests;
        #[path = "virtual_list/live_tail_tests.rs"]
        mod live_tail_tests;
        #[path = "virtual_list/visible_jump_tests.rs"]
        mod visible_jump_tests;
        #[path = "virtual_list/visible_rows_tests.rs"]
        mod visible_rows_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod fill {
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::virtual_list::fill::*;
            #[path = "virtual_list/fill_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod visible {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::visible::*;
        #[path = "visible_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod window_requests {
        #[allow(unused_imports)]
        use self::presentation::FitHold;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::window_requests::HostState;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::window_requests::*;
        #[path = "window_requests_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod zoom {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::zoom::*;
        #[path = "zoom_tests.rs"]
        mod tests;
    }
}
