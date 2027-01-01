//! Split runtime integration test harness: `runtime::input`.

include!("runtime_shim/root.rs");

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
    pub mod input {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::api;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::*;
        #[path = "input/aria_disabled_pressable_tests.rs"]
        mod aria_disabled_pressable_tests;
        #[path = "input/input_cause_tests.rs"]
        mod input_cause_tests;
        #[path = "input/substitutions_tests.rs"]
        mod substitutions_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod action {
            #[cfg(debug_assertions)]
            #[allow(unused_imports)]
            use self::queue::{handler_name_for, stall_path};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::Action;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::PasteTarget;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::SecondaryRepost;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::WheelAction;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::WheelRepost;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::WheelRepostTarget;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::dispatch;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::host_callbacks;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::queue;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::action::*;
            #[path = "input/action_merge_tests.rs"]
            mod merge_tests;
            #[path = "input/action_drag_wheel_tests.rs"]
            mod drag_wheel_tests;
            #[path = "input/action_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod app_drag {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use rune_el::app_drag::{
                AppDragId, AppDragWindowId, DragPayload, PayloadDragEndFn, PayloadDragOutcome,
                PayloadHoverFn,
            };
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_drag::dispatch;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_drag::pointer;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_drag::*;
            #[path = "input/app_drag/handoff_tests.rs"]
            mod handoff_tests;
            #[path = "input/app_drag/multi_type_tests.rs"]
            mod multi_type_tests;
            #[path = "input/app_drag_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod app_ime {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_ime::KeyboardEdit;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_ime::KeyboardTarget;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::app_ime::*;
            #[path = "input/app_ime_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod arena {
            #[allow(unused_imports)]
            use crate::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::arena::*;
            #[path = "input/arena/dispatch_tests.rs"]
            mod dispatch_tests;
            #[path = "input/arena/tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod capture {
            #[allow(unused_imports)]
            use crate::PointerButton;
            #[allow(unused_imports)]
            use crate::el::Drag;
            #[allow(unused_imports)]
            use crate::runtime::types::TreeState;
            #[allow(unused_imports)]
            use rune_motion::NodeId;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::capture::*;
            #[path = "input/capture_hit_tests.rs"]
            mod hit_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod directional_focus {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::edit::Key;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::directional_focus::*;
            #[path = "input/directional_focus_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod drop {
            #[allow(unused_imports)]
            use self::handles::DragPayload;
            #[allow(unused_imports)]
            use self::hold::{FileHold, HoldEffect, HoldEvent, step_hold};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::drag_out::{DragOperation, DragOperations};
            #[allow(unused_imports)]
            use crate::el::drop::{DropFileHandlesFn, DropFilesFn};
            #[allow(unused_imports)]
            use crate::el::{DropDescription, DropFeedback, DropHoverFn, FileDragId, PointerEvent};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::drop::hover;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::drop::*;
            #[allow(unused_imports)]
            use std::path::PathBuf;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "input/drop/drop_tests.rs"]
            mod drop_tests;
            #[path = "input/drop_hold_tests.rs"]
            mod hold_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod edge_drag {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::SwipeEdge;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::edge_drag::*;
            #[path = "input/edge_drag_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod field_menu {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::labels::label;
            #[allow(unused_imports)]
            use crate::popup_menu::{PopupAnchor, Request};
            #[allow(unused_imports)]
            use crate::{Key, Label, Mods, PopupItem, PopupMenu};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::field_menu::*;
            #[path = "input/field_menu_disable_tests.rs"]
            mod disable_tests;
            #[path = "input/field_menu_selection_tests.rs"]
            mod selection_tests;
            #[path = "input/field_menu_spell_tests.rs"]
            mod spell_tests;
            #[path = "input/field_menu_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod focus {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::edit::Key;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::focus::keys;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::focus::*;
            #[path = "input/focus/back_gesture_tests.rs"]
            mod back_gesture_tests;
            #[path = "input/focus/boundary_exit_tests.rs"]
            mod boundary_exit_tests;
            #[path = "input/focus_change_tests.rs"]
            mod change_tests;
            #[path = "input/focus/disabled_request_tests.rs"]
            mod disabled_request_tests;
            #[path = "input/focus/follows_tests.rs"]
            mod follows_tests;
            #[path = "input/focus/group_config_tests.rs"]
            mod group_config_tests;
            #[path = "input/focus/group_ring_tests.rs"]
            mod group_ring_tests;
            #[path = "input/focus_key_tests.rs"]
            mod key_tests;
            #[path = "input/focus/keyboard_only_tests.rs"]
            mod keyboard_only_tests;
            #[path = "input/focus/landmark_entry_tests.rs"]
            mod landmark_entry_tests;
            #[path = "input/focus/magic_tap_tests.rs"]
            mod magic_tap_tests;
            #[path = "input/focus/modal_index_tests.rs"]
            mod modal_index_tests;
            #[path = "input/focus/ring_tests.rs"]
            mod ring_tests;
            #[path = "input/focus/stale_press_focus_tests.rs"]
            mod stale_press_focus_tests;
            #[path = "input/focus/step_in_tests.rs"]
            mod step_in_tests;
            #[path = "input/focus/tab_always_tests.rs"]
            mod tab_always_tests;
            #[path = "input/focus_tab_view_tests.rs"]
            mod tab_view_tests;
            #[path = "input/focus_tests.rs"]
            mod tests;
            #[path = "input/focus_tracked_tests.rs"]
            mod tracked_tests;
            #[path = "input/focus/type_select_tests.rs"]
            mod type_select_tests;
            #[path = "input/focus/mounted_redirect_tests.rs"]
            mod mounted_redirect_tests;
            #[path = "input/focus/virtual_group_tests.rs"]
            mod virtual_group_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod sync {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::focus::sync::*;
                #[path = "input/focus/gain_on_edit_focus_tests.rs"]
                mod gain_on_edit_focus_tests;
                #[path = "input/focus/reused_region_focus_tests.rs"]
                mod reused_region_focus_tests;
                #[path = "input/focus/settle_focus_tests.rs"]
                mod settle_focus_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod gesture {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::input::canvas_input::CanvasInput;
            #[allow(unused_imports)]
            use crate::machine::Attempt;
            #[allow(unused_imports)]
            use crate::runtime::scroll_x::WheelOwner;
            #[allow(unused_imports)]
            use crate::{GesturePhase, MagnifyEvent, PointerButton, RotateEvent, WheelEvent};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::gesture::*;
            #[path = "input/disabled_gesture_tests.rs"]
            mod disabled_gesture_tests;
            #[path = "input/gesture_tests.rs"]
            mod gesture_tests;
            #[path = "input/modal_wheel_tests.rs"]
            mod modal_wheel_tests;
            #[path = "input/gesture_routing_tests.rs"]
            mod tests;
            #[path = "input/wheel_passes_below_tests.rs"]
            mod wheel_passes_below_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod wheel {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::input::canvas_input::WheelRoute;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::gesture::wheel::*;
                #[path = "input/gesture/wheel_tests.rs"]
                mod tests;
                #[path = "input/gesture/wheel_forward_tests.rs"]
                mod forward_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod help {
            #[allow(unused_imports)]
            use self::machine::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::help::*;
            #[path = "input/help_anchor_tests.rs"]
            mod anchor_tests;
            #[path = "input/help_keys_tests.rs"]
            mod key_tests;
            #[path = "input/help_tests.rs"]
            mod tests;
            #[path = "input/text_help_tests.rs"]
            mod text_help_tests;
            #[path = "input/help_wait_tests.rs"]
            mod wait_tests;
            #[path = "input/help/press_tests.rs"]
            mod press_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod draw {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::help::draw::*;
                #[path = "input/help/draw_snapshot_tests.rs"]
                mod snapshot_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod hit {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::hit::*;
            #[path = "input/hit/index_tests.rs"]
            mod index_tests;
            #[path = "input/hit/large_content_tests.rs"]
            mod large_content_tests;
            #[path = "input/hit/packed_tests.rs"]
            mod packed_tests;
            #[path = "input/hit/register_tests.rs"]
            mod register_tests;
            #[path = "input/spatial_hit_tests.rs"]
            mod spatial_hit_tests;
            #[path = "input/hit_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod hover {
            #[allow(unused_imports)]
            use self::hold::{Within, set_opt_path};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::hover::*;
            #[path = "hover_capture_tests.rs"]
            mod capture_tests;
            #[path = "hover_shared_capture_tests.rs"]
            mod shared_capture_tests;
            #[path = "hover_tests.rs"]
            mod tests;
            #[path = "input/hover/focus_highlight_tests.rs"]
            mod focus_highlight_tests;
            #[path = "input/hover/touch_hover_tests.rs"]
            mod touch_hover_tests;
            #[path = "hover_within_tests.rs"]
            mod within_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod interaction {
                #[allow(unused_imports)]
                use super::hold::{FlipKind, retain_active_track, track_active_id};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::hover::interaction::*;
                #[path = "input/hover/interaction_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod hover_delay {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::hover_delay::*;
            #[path = "input/hover_delay_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod key_releases {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::PhysicalKeyCode;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::key_releases::*;
            #[path = "input/space_release_tests.rs"]
            mod space_release_tests;
            #[path = "input/key_releases_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod keymap {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::{KeymapSnapshot, KeymapTxOp};
            #[allow(unused_imports)]
            use crate::input::keymap::machine::{
                BufferedKey, ChordEffect, ChordEvent, ChordMachine, PendingScope,
            };
            #[allow(unused_imports)]
            use crate::input::keymap::{ActionScope, KeyContext, KeySequence, Keymap};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::keymap::*;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "input/keymap/focus_chain_tests.rs"]
            mod focus_chain_tests;
            #[path = "input/keymap_tests.rs"]
            mod tests;
            #[path = "input/keymap/window_fallback_tests.rs"]
            mod window_fallback_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod keys {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::keys::scroll;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::keys::*;
            #[path = "input/key_layer_tests.rs"]
            mod key_layer_tests;
            #[path = "input/key_platform_tests.rs"]
            mod key_platform_tests;
            #[path = "input/key_preview_tests.rs"]
            mod key_preview_tests;
            #[path = "input/key_scroll_tests.rs"]
            mod key_scroll_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod long_press {
            #[allow(unused_imports)]
            use super::pointer::velocity::DragVelocity;
            #[allow(unused_imports)]
            use super::touch::{HoldEvent, TouchHoldPolicy};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::types::TreeState;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::long_press::*;
            #[path = "input/long_press_key_tests.rs"]
            mod key_tests;
            #[path = "input/long_press_pointer_kinds_tests.rs"]
            mod pointer_kinds_tests;
            #[path = "input/long_press_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod modal_focus {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::modal_focus::*;
            #[path = "input/modal_scope_tests.rs"]
            mod scope_tests;
            #[path = "input/modal_focus_tests.rs"]
            mod tests;
            #[path = "input/web_modal_focus_tests.rs"]
            mod web_tests;
            #[path = "input/modal_boundary_tests.rs"]
            mod boundary_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod modifier_keys {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::motion::live_check::fold_retained;
            #[allow(unused_imports)]
            use crate::{Key, Modifier, Mods, PhysicalInput, PhysicalKeyCode as Code};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::modifier_keys::*;
            #[path = "input/modifier_keys_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod paste {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::paste::MAX_PENDING_PASTES;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::paste::{PasteCompletion, PasteRequest};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::paste::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[path = "input/paste_tests.rs"]
            mod paste_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod physical {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::motion::live_check::fold_retained;
            #[allow(unused_imports)]
            use crate::{PhysicalInput, PhysicalKeyCode};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::physical::Unhandled;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::physical::*;
            #[path = "input/modifier_batch_tests.rs"]
            mod modifier_batch_tests;
            #[path = "input/physical_activation_tests.rs"]
            mod physical_activation_tests;
            #[path = "input/physical_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod pointer {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer::*;
            #[path = "input/pointer/click_slop_tests.rs"]
            mod click_slop_tests;
            #[path = "input/pointer/control_click_presses_tests.rs"]
            mod control_click_presses_tests;
            #[path = "input/pointer/event_time_tests.rs"]
            mod event_time_tests;
            #[path = "input/pointer/map_tests.rs"]
            mod map_tests;
            #[path = "input/pointer/modified_press_tests.rs"]
            mod modified_press_tests;
            #[path = "input/pointer/pressing_change_tests.rs"]
            mod pressing_change_tests;
            #[path = "input/pointer/telemetry_tests.rs"]
            mod telemetry_tests;
            #[path = "input/pointer/warmup_tests.rs"]
            mod warmup_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod claim {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::machine::Effects;
                #[allow(unused_imports)]
                use rune_motion::NodeId;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::pointer::claim::*;
                #[path = "input/pointer/claims_drag_axis_handoff_tests.rs"]
                mod handoff_tests;
                #[path = "input/pointer/claims_drag_axis_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod drag {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::pointer::drag::*;
                #[path = "input/pointer/cancel_touch_modal_tests.rs"]
                mod cancel_touch_modal_tests;
                #[path = "input/pointer/drag_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod press {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::pointer::press::*;
                #[path = "input/pointer/press_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod velocity {
                #[allow(unused_imports)]
                use crate::runtime::RuntimeCore;
                #[allow(unused_imports)]
                use crate::runtime::scroll_trackpad::VelocityTrack;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::pointer::velocity::*;
                #[path = "input/pointer/velocity_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod pointer_lock {
            #[allow(unused_imports)]
            use crate::{PointerButton, PointerButtonEvent, PointerGrab, PointerMode};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer_lock::*;
            #[allow(unused_imports)]
            use std::cell::RefCell;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "input/pointer_mode_tests.rs"]
            mod mode_tests;
            #[path = "input/pointer_lock_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod popup_fallback {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::popup_menu::{PopupAnchor, PopupMenuRequest};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::popup_fallback::*;
            #[path = "input/popup_fallback_open_tests.rs"]
            mod open_tests;
            #[path = "input/popup_fallback_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod press_repeat {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::press_repeat::*;
            #[path = "input/press_repeat_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod press_run {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::press_run::*;
            #[path = "input/press_run_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod primary_selection {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::clipboard::tx::PrimaryProvider;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::primary_selection::*;
            #[allow(unused_imports)]
            use std::hash::BuildHasher;
            #[path = "input/primary_selection_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod secondary {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::secondary::*;
            #[path = "input/modal_secondary_repost_tests.rs"]
            mod modal_secondary_repost_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod titlebar {
            #[allow(unused_imports)]
            use super::*;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::DragHit;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::DragHitKind;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::WindowMenu;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::WindowMenuTrigger;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::drag_hit_at;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::titlebar::*;
            #[path = "input/titlebar_caption_motion_tests.rs"]
            mod caption_motion_tests;
            #[path = "input/titlebar_press_tests.rs"]
            mod press_tests;
            #[path = "input/titlebar_tests.rs"]
            mod tests;
            #[path = "input/titlebar_window_menu_tests.rs"]
            mod window_menu_tests;
            #[path = "input/titlebar_zoom_tests.rs"]
            mod zoom_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod touch {
            #[allow(unused_imports)]
            use self::hold::{HOST_HOLD_FALLBACK, compensated_hold_due, hold_duration};
            #[allow(unused_imports)]
            use self::hold::{LONG_PRESS, sanitize_long_press};
            #[allow(unused_imports)]
            use super::touch_machine::{Finger, PanOrigin};
            #[allow(unused_imports)]
            use super::touch_machine::{
                Mode, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::touch::*;
            #[path = "input/touch_catch_tests.rs"]
            mod catch_tests;
            #[path = "input/touch_controls_tests.rs"]
            mod controls_tests;
            #[path = "input/touch_drag_axis_tests.rs"]
            mod drag_axis_tests;
            #[path = "input/touch_fling_boost_tests.rs"]
            mod fling_boost_tests;
            #[path = "input/touch_hold_tests.rs"]
            mod hold_tests;
            #[path = "input/touch_modality_tests.rs"]
            mod modality_tests;
            #[path = "input/touch_multi_tests.rs"]
            mod multi_tests;
            #[path = "input/touch_payload_drag_tests.rs"]
            mod payload_drag_tests;
            #[path = "input/touch_pinch_tests.rs"]
            mod pinch_tests;
            #[path = "input/touch/two_finger_tests.rs"]
            mod two_finger_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod press_delay {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::touch::press_delay::*;
                #[path = "input/touch/press_delay_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod raw {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::TouchEvent;
                #[allow(unused_imports)]
                use crate::el::PointerTelemetry;
                #[allow(unused_imports)]
                use crate::input::canvas_input::TouchFn;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::input::touch::raw::*;
                #[path = "input/touch/raw_tests.rs"]
                mod tests;
            }
        }
    }
}
