//! Split runtime integration test harness: `runtime::{scroll, selection, web}`.

include!("runtime_shim/root.rs");

#[doc(hidden)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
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
    pub use rune_runtime_paint::runtime::text_fill;
    include!("runtime_shim/runtime_uses.rs");

    #[doc(hidden)]
    #[path = "."]
    pub mod scroll {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::anchor;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::*;
        #[path = "scroll/end_padding_tests.rs"]
        mod end_padding_tests;
        #[path = "scroll/overscroll_tests.rs"]
        mod overscroll_tests;
        #[path = "scroll/focus_reveal_tests.rs"]
        mod focus_reveal_tests;
        #[path = "scroll/glide_keys_pos_tests.rs"]
        mod glide_keys_pos_tests;
        #[path = "scroll/physics_tests.rs"]
        mod physics_tests;
        #[path = "scroll/web_phase_tests.rs"]
        mod web_phase_tests;
        #[path = "scroll/mouse_drag_tests.rs"]
        mod mouse_drag_tests;
        #[path = "scroll/touch_bounce_tests.rs"]
        mod touch_bounce_tests;
        #[path = "scroll/touch_coast_tests.rs"]
        mod touch_coast_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod bottom {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::bottom::*;
            #[path = "scroll/tail_gap_tests.rs"]
            mod tail_gap_tests;
            #[path = "scroll/bottom_tests.rs"]
            mod tests;
            #[path = "scroll/ime_follow_tests.rs"]
            mod ime_follow_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod drag_edge {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::DragAutoScroll;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::runtime::edge_pump;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::drag_edge::*;
            #[path = "scroll/drag_edge_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod drawn {
            #[allow(unused_imports)]
            use self::reflow::{
                ReflowContext, add_phase_px, apply_reflow, match_pinned_reflow, scaled_ulp_tol_px,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::drawn::*;
            #[path = "scroll/snap_phase_glyph_tests.rs"]
            mod snap_phase_glyph_tests;
            #[path = "scroll/snap_phase_matrix_tests.rs"]
            mod snap_phase_matrix_tests;
            #[path = "scroll/snap_phase_tests.rs"]
            mod snap_phase_tests;
            #[path = "scroll/virtual_window_origin_tests.rs"]
            mod virtual_window_origin_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod edge {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::edge::reveal;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::edge::*;
            #[path = "scroll/edge/beside_tests.rs"]
            mod beside_tests;
            #[path = "scroll/edge_sticky_paint_tests.rs"]
            mod sticky_paint_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod fling {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::fling::*;
            #[path = "scroll/fling_decel_tests.rs"]
            mod decel_tests;
            #[path = "scroll/fling_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod mode {
            #[allow(unused_imports)]
            use self::writes::note as note_write;
            #[allow(unused_imports)]
            use super::scroll_wheel::WheelEase;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::mode::*;
            #[path = "scroll/mode_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod nudge {
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::nudge::*;
            #[path = "scroll/nudge_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod offset {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::offset::*;
            #[path = "scroll/offset_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod requests {
            #[allow(unused_imports)]
            use super::sticky::{Hold, Keep, Reveal};
            #[allow(unused_imports)]
            use super::{
                AppDriver, Commit, HashMap, NodeId, RuntimeCore, ScrollKeyAnchor, ScrollRequest,
                ScrollState, Tx, element_path, scroll_x,
            };
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::requests::*;
            #[path = "scroll/requests_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod reveal {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::virtual_list::VirtualList;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::reveal::*;
            #[path = "scroll/reveal_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod snap {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::{Flow, ScrollSnapAlign, ScrollSnapSpec, ScrollSnapStop, ScrollSnapType};
            #[allow(unused_imports)]
            use crate::runtime::scroll_touch::{TouchHold, TouchScroll};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::snap::*;
            #[path = "scroll/snap_covering_tests.rs"]
            mod covering_tests;
            #[path = "scroll/snap_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod sticky {
            #[allow(unused_imports)]
            use self::virtual_stack::{virtual_sticky_section, virtual_sticky_stack_inset};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::StickyEdge;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::sticky::*;
            #[path = "scroll/sticky_tests.rs"]
            mod tests;
            #[path = "scroll/sticky_virtual_tests.rs"]
            mod virtual_tests;
            #[path = "scroll/hold_tests.rs"]
            mod hold_tests;
            #[path = "scroll/keep_on_screen_tests.rs"]
            mod keep_on_screen_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod index {
                #[allow(unused_imports)]
                use super::super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::scroll::sticky::index::*;
                #[path = "scroll/sticky/index_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod stop {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::stop::*;
            #[path = "scroll/stop_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod touch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::touch::*;
            #[path = "scroll/touch_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod trackpad {
            #[allow(unused_imports)]
            use super::scroll_touch::{RUBBER_COEFF, RUBBER_DIM};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::trackpad::*;
            #[path = "scroll/trackpad_host_tests.rs"]
            mod host_tests;
            #[path = "scroll/trackpad_tests.rs"]
            mod tests;
            #[path = "scroll/trackpad_velocity_tests.rs"]
            mod velocity_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod watch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::runtime::scroll_mode::{self, Event as ModeEvent};
            #[allow(unused_imports)]
            use rune_el::runtime::scroll_watch::SCROLL_WATCH_STATE;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::watch::scroll_watch_state;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::watch::*;
            #[path = "scroll/watch_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod wheel {
            #[allow(unused_imports)]
            use rune_motion::{CubicBezier, Spring};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::wheel::*;
            #[path = "scroll/wheel_first_frame_tests.rs"]
            mod first_frame_tests;
            #[path = "scroll/wheel_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod x {
            #[allow(unused_imports)]
            use self::lock::{
                GestureKind, MOMENTUM_GAP, PHASED_IDLE, WHEEL_IDLE, WheelPhase, WheelRun,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Attempt;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::x::SHIFT_TURNS_WHEEL;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::x::invalidate_windows_wheel_spi_cache;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::x::wheel_delta;
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::x::wheel_delta_routed;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::x::*;
            #[path = "scroll/x_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod selection {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::*;
        #[path = "selection/caret_style_tests.rs"]
        mod caret_style_tests;
        #[path = "selection/conceal_tests.rs"]
        mod conceal_tests;
        #[path = "selection/hover_offset_tests.rs"]
        mod hover_offset_tests;
        #[path = "selection/overlap_tests.rs"]
        mod overlap_tests;
        #[path = "selection/replace_tests.rs"]
        mod replace_tests;
        #[path = "selection/selection_extend_tests.rs"]
        mod selection_extend_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod blink {
            #[allow(unused_imports)]
            use crate::NodeId;
            #[allow(unused_imports)]
            use crate::platform::caret_blink::CaretBlinkTiming;
            #[allow(unused_imports)]
            use rune_core::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::blink::*;
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[path = "selection/blink_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod caret {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::caret::*;
            #[path = "selection/focus_caret_tests.rs"]
            mod focus_tests;
            #[path = "selection/caret/reflow_tests.rs"]
            mod reflow_tests;
            #[path = "selection/caret_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod click {
            #[allow(unused_imports)]
            use super::selectable::Unit;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::click::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[path = "selection/input_press_tests.rs"]
            mod input_press_tests;
            #[path = "input_click_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod drag {
            #[allow(unused_imports)]
            use super::click::{hit, unit_at};
            #[allow(unused_imports)]
            use super::selectable::Unit;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::drag::*;
            #[path = "selection/drag_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod field_lines {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::field_lines::*;
            #[path = "selection/deferred_line_tests.rs"]
            mod deferred_line_tests;
            #[path = "selection/input_caret_motion_tests.rs"]
            mod input_caret_motion_tests;
            #[path = "selection/input_visual_line_tests.rs"]
            mod input_visual_line_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod highlight_reads {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::highlight_reads::types;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::highlight_reads::*;
            #[path = "selection/highlight_reads_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod host {
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            use crate::runtime::selectable::{phase, virtual_selection};
            #[allow(unused_imports)]
            use crate::runtime::selection::touch_ui::HandleDrag;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::host::*;
            #[allow(unused_imports)]
            use std::cmp::Ordering;
            #[path = "selection/host/tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod image_menu {
            #[allow(unused_imports)]
            use super::link_menu::ImageMenuTarget;
            #[allow(unused_imports)]
            use super::link_menu::{ContextMenuTarget, build_context_menu};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::image_menu::*;
            #[cfg(not(target_arch = "wasm32"))]
            #[allow(unused_imports)]
            use std::path::Path;
            #[allow(unused_imports)]
            use std::path::PathBuf;
            #[path = "selection/image_menu_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod file_name {
                #[allow(unused_imports)]
                use super::SaveSource;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::image_menu::file_name::*;
                #[path = "selection/image_menu/file_name_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod link_menu {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::{TextFlags, TextSpec};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::link_menu::*;
            #[path = "selection/link_menu_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod links {
            #[allow(unused_imports)]
            use super::link_decos::{boxes, take_link_deco_visits, take_link_line_end_visits};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::text::LinkPaint;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::links::count_span_box_queries;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::links::*;
            #[path = "selection/link_focus_tests.rs"]
            mod link_focus_tests;
            #[path = "selection/link_hover_repaint_tests.rs"]
            mod link_hover_repaint_tests;
            #[path = "selection/link_hover_tests.rs"]
            mod link_hover_tests;
            #[path = "selection/link_rect_tests.rs"]
            mod link_rect_tests;
            #[path = "selection/pill_hit_tests.rs"]
            mod pill_hit_tests;
            #[path = "selection/links_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod lookup {
            #[allow(unused_imports)]
            use super::selectable::Unit;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::lookup::*;
            #[path = "selection/lookup_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod menu {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::menu::*;
            #[path = "selection/menu_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod selectable {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::*;
            #[allow(unused_imports)]
            use std::ops::Range;
            #[path = "selection/selectable_tests.rs"]
            mod tests;
            #[path = "virtual_document_copy_tests.rs"]
            mod virtual_document_copy_tests;
            #[path = "virtual_selection_tests.rs"]
            mod virtual_selection_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod caret_browse {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::edit::CaretMove;
                #[allow(unused_imports)]
                use crate::runtime::selectable::phase;
                #[allow(unused_imports)]
                use crate::runtime::selectable::virtual_selection::EndRef;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::caret_browse::*;
                #[path = "selection/caret_browse/row_stops_tests.rs"]
                mod row_stops_tests;
                #[path = "selection/caret_browse/tests.rs"]
                mod tests;
                #[path = "selection/caret_browse/virtual_tests.rs"]
                mod virtual_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod copy_html {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::copy_html::*;
                #[allow(unused_imports)]
                use std::cmp::Reverse;
                #[allow(unused_imports)]
                use std::collections::{BTreeSet, BinaryHeap};
                #[allow(unused_imports)]
                use std::fmt::Write;
                #[path = "selection/readonly_input_group_tests.rs"]
                mod readonly_input_group_tests;
                #[path = "selection/copy_html_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod edge_scroll {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::machine::{Attempt, Effects, Seq};
                #[allow(unused_imports)]
                use crate::runtime::edge_pump;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::edge_scroll::*;
                #[path = "selection/edge_scroll_tests.rs"]
                mod tests;
                #[path = "selection/edge_scroll_x_tests.rs"]
                mod x_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod freeze {
                #[allow(unused_imports)]
                use super::phase::Phase;
                #[allow(unused_imports)]
                use super::same_keyed_path;
                #[allow(unused_imports)]
                use super::virtual_selection::{EndRef, OffscreenText};
                #[allow(unused_imports)]
                use crate::cold::SharedBox;
                #[allow(unused_imports)]
                use crate::el::{El, ElFlags, TextSpec};
                #[allow(unused_imports)]
                use crate::runtime::types::LivePlaceholder;
                #[allow(unused_imports)]
                use crate::runtime::{Node, RuntimeCore};
                #[allow(unused_imports)]
                use rune_core::fx::FxHashMap;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::freeze::*;
                #[allow(unused_imports)]
                use std::cell::Cell;
                #[path = "selection/freeze_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod selection_toolbar {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::selection_toolbar::*;
                #[path = "selection/group_drag_tests.rs"]
                mod group_drag_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod virtual_selection {
                #[allow(unused_imports)]
                use super::phase::{self, Far, Selection};
                #[allow(unused_imports)]
                use super::{SelectedText, kept, same_keyed_path, trim_uncopied};
                #[allow(unused_imports)]
                use crate::runtime::RuntimeCore;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::virtual_selection::*;
                #[allow(unused_imports)]
                use std::hash::{Hash, Hasher};
                #[allow(unused_imports)]
                use std::ops::Range;
                #[path = "virtual_list/dependency_tests.rs"]
                mod dependency_tests;
                #[path = "virtual_list/incremental_copy_tests.rs"]
                mod incremental_copy_tests;
                #[path = "virtual_list/multi_selection_tests.rs"]
                mod multi_selection_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod pins {
                    #[allow(unused_imports)]
                    use crate::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::selection::selectable::virtual_selection::pins::*;
                    #[path = "virtual_list/pins_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod touch_ui {
            #[allow(unused_imports)]
            use super::selectable::virtual_selection::EndRef;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::turn::Turn;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::touch_ui::drag;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::touch_ui::*;
            #[path = "selection/touch_ui/cx_tx_tests.rs"]
            mod cx_tx_tests;
            #[path = "selection/touch_ui/drag_tests.rs"]
            mod drag_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod web {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::*;
        #[path = "web/test_fixtures.rs"]
        mod test_fixtures;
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
            #[path = "web/a11y/automation_tests.rs"]
            mod automation_tests;
            #[path = "web/a11y/dpr_scroll_tests.rs"]
            mod dpr_scroll_tests;
            #[path = "web/a11y/field_labels_tests.rs"]
            mod field_labels_tests;
            #[path = "web/a11y/focus_tests.rs"]
            mod focus_tests;
            #[path = "web/a11y/labelled_button_tests.rs"]
            mod labelled_button_tests;
            #[path = "web/a11y/lang_tests.rs"]
            mod lang_tests;
            #[path = "web/a11y/link_tests.rs"]
            mod link_tests;
            #[path = "web/a11y/mirror_tests.rs"]
            mod mirror_tests;
            #[path = "web/a11y/positioned_tests.rs"]
            mod positioned_tests;
            #[path = "web/a11y/role_none_tests.rs"]
            mod role_none_tests;
            #[path = "web/a11y_tests.rs"]
            mod tests;
            #[path = "web/a11y/ctrl_f_tests.rs"]
            mod ctrl_f_tests;
            #[path = "web/a11y/text_transform_tests.rs"]
            mod text_transform_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod patch {
                #[allow(unused_imports)]
                use super::A11yItem;
                #[allow(unused_imports)]
                use super::round1;
                #[allow(unused_imports)]
                use crate::runtime::HashMap;
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::a11y::patch::*;
                #[allow(unused_imports)]
                use rune_json::{Value, json};
                #[allow(unused_imports)]
                use std::borrow::Cow;
                #[allow(unused_imports)]
                use std::rc::Rc;
                #[path = "web/a11y/patch_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod schedule {
                #[allow(unused_imports)]
                use crate::machine::{Attempt, Effects, Seq};
                #[allow(unused_imports)]
                use crate::time::Instant;
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::a11y::schedule::*;
                #[allow(unused_imports)]
                use std::time::Duration;
                #[path = "web/a11y/schedule_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod tree {
                #[allow(unused_imports)]
                use super::text::{
                    Inline, inset_rect, join_inline, merge_flow, positioned_runs, text_runs,
                };
                #[allow(unused_imports)]
                use super::{
                    A11yFont, A11yItem, align_name, clean_slice, family_name, patch, round1,
                    text_transform_name,
                };
                #[allow(unused_imports)]
                use crate::a11y::roles;
                #[allow(unused_imports)]
                use crate::el::{Align, Flow, ScrollAxes};
                #[allow(unused_imports)]
                use crate::runtime::{RuntimeCore, text_height, text_y};
                #[allow(unused_imports)]
                use crate::text::Language;
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::a11y::tree::*;
                #[doc(hidden)]
                #[path = "."]
                pub mod cache {
                    #[allow(unused_imports)]
                    use self::buf::MirrorWalkStats;
                    #[allow(unused_imports)]
                    use self::buf::{
                        CachedWebNode, F_DYNAMIC, F_EVAL_MASK, F_FLOW_WORD, F_HAS_RELATION,
                        F_INLINE_CANDIDATE, F_MERGED_INTO_PREV, F_NON_CONTIG, F_SCROLLER,
                        F_SUBTREE_GONE, F_VIRTUAL, F_VIRTUAL_LIST, GlobalStamp, INH_IN_CONTROL,
                        INH_PAGE_SELECT, NONE, OpenRec, WebInh, covers_all_unchanged, opt_to_u32,
                        push_reused_span, sum_shifts, u32_to_opt,
                    };
                    #[allow(unused_imports)]
                    use self::eval::{EvalEnv, stamp_buf_meta};
                    #[allow(unused_imports)]
                    use self::scroll::try_sync_scroll_only;
                    #[allow(unused_imports)]
                    use self::skip::{
                        SkipCtx, SkipVerdict, find_preorder_end,
                        match_old_index, try_skip_sibling_run, try_skip_subtree,
                    };
                    #[allow(unused_imports)]
                    use self::stage::{
                        StagedSink, close_web_node, commit_skipped_sibling_run, commit_skipped_subtree,
                        parents_match,
                    };
                    #[allow(unused_imports)]
                    use super::super::sync::is_spatial_prop;
                    #[allow(unused_imports)]
                    use crate::runtime::{AnimSource, RuntimeCore};
                    #[allow(unused_imports)]
                    pub use rune_runtime_a11y::runtime::web::a11y::tree::cache::*;
                    #[path = "web/a11y/tree/cache_skip_tests.rs"]
                    mod skip_tests;
                    #[path = "web/a11y/tree/cache_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod export {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::a11y::roles;
            #[allow(unused_imports)]
            use crate::runtime::web_a11y::anchor_id;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::export::*;
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[allow(unused_imports)]
            use std::fmt::Write;
            #[path = "web/export/tests.rs"]
            mod tests;
            #[path = "web/export/window_tests.rs"]
            mod window_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod page {
                #[allow(unused_imports)]
                use super::ExportNode;
                #[allow(unused_imports)]
                use rune_core::fx::{FxHashMap, FxHashSet};
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::export::page::*;
                #[allow(unused_imports)]
                use std::borrow::Cow;
                #[allow(unused_imports)]
                use std::fmt::Write;
                #[path = "web/export/page_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod snapshot {
                #[allow(unused_imports)]
                use super::{css, page_with_limit};
                #[allow(unused_imports)]
                use crate::runtime::RuntimeCore;
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::export::snapshot::*;
                #[path = "web/export/snapshot_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod page {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::page::*;
            #[path = "web/page_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod runtime {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::runtime::*;
            #[path = "web/ime_tests.rs"]
            mod ime_tests;
            #[path = "web/mobile_input_tests.rs"]
            mod mobile_input_tests;
            #[path = "web/runtime_mirror_tests.rs"]
            mod mirror_tests;
            #[path = "web/runtime_tests.rs"]
            mod tests;
        }
    }
}
