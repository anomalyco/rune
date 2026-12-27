#[doc(hidden)] pub use rune_core::{HashMap, HashSet};
#[doc(hidden)] pub use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};
#[doc(hidden)] pub mod anim_completion;
#[doc(hidden)] pub mod arena;
#[doc(hidden)] pub mod cx;
#[doc(hidden)] pub mod element_path;
#[doc(hidden)] pub mod elements;
#[doc(hidden)] pub mod field_lines;
#[doc(hidden)] pub mod help_look;
#[doc(hidden)] pub mod highlight_reads;
#[doc(hidden)] pub mod image_menu;
#[doc(hidden)] pub mod keymap_cell;
#[doc(hidden)] pub mod layout_read;
#[doc(hidden)] pub mod node_pack;
#[doc(hidden)] pub mod pick;
#[doc(hidden)] pub mod pins;
#[doc(hidden)] pub mod pointer_lock;
#[doc(hidden)] pub mod rect;
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub use scroll::{offset as scroll_offset, reveal as scroll_reveal, watch as scroll_watch};
#[doc(hidden)] pub mod selection_rects;
#[doc(hidden)] pub mod text_marks;
#[doc(hidden)] pub mod text_selection;
#[doc(hidden)] pub mod toolbar;
#[doc(hidden)] pub mod touch;
#[doc(hidden)] pub mod touch_ui;
#[doc(hidden)] pub mod virtual_selection_host;
#[doc(hidden)] pub mod web_export;
#[doc(hidden)] pub mod wheel;

#[doc(hidden)] pub use anim_completion::AnimCompleteRequest;
#[doc(hidden)] pub use arena as gesture_arena;
pub use cx::{
    Cx, DISPLAY_FEATURES_ENV, DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation,
    DisplayFeatureState, EdrHeadroom, Env, KeyboardCurve, KeyboardShift, Provided, Waker, commit_generation,
    provided,
};
#[doc(hidden)] pub use cx::{
    APP_DRAG_READ_POINTER, APP_DRAG_READ_STATE, COMMITS, CxCore, PrimaryPointer, ScopeNode,
    ShaderStatusCell, ViewDefaults, ViewportMetrics, WindowSizeRead, capture_provided, caret_of,
    note_shader_read, safe_area_insets, with_provided,
};
pub use element_path::{child_path, path_segment};
pub use elements::{ElementInfo, LayoutNode, ResolvedTextStyle, ShownLink};
pub use elements::text_hit::TextHit;
pub use field_lines::{TextCaretGeometry, TextLine};
pub use help_look::HelpLook;
pub use highlight_reads::{HighlightAnchor, HighlightLayout, HighlightLayoutBatch, HighlightLayoutQuery};
#[doc(hidden)] pub use highlight_reads::{HighlightReadFn, HighlightReadRequest};
pub use image_menu::ImageMenu;
#[doc(hidden)] pub use node_pack::{NODES_GAUGE, NodeKey, NodePath, ParentIdx, RetiredPathBatch};
pub use pick::{Pick, Picked};
pub use pointer_lock::RawPointerInput;
#[doc(hidden)] pub use rect::intersect;
#[doc(hidden)] pub use scroll_offset::{ScrollKeyAnchor, ScrollRequest};
#[doc(hidden)] pub use scroll_reveal::ScrollReveal;
#[doc(hidden)] pub use scroll_watch::scroll_watch_state;
pub use text_marks::TextMark;
pub use text_selection::{
    SelectedText, SelectionChange, TextSelection, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
};
#[doc(hidden)] pub use text_selection::LazyVirtualSelection;
pub use touch::TouchPhase;
pub use touch_ui::{
    TouchHandleAnchor, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot,
};
pub use virtual_selection_host::{
    VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry, VirtualSelectionAffinity,
    VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery, VirtualSelectionRange,
    VirtualSelectionRect,
};
pub use web_export::{DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot};
pub use wheel::WheelCurve;

#[doc(hidden)]
#[doc(hidden)] pub mod field_menu;
#[doc(hidden)]
pub mod input {
    pub use super::keymap_cell as keymap;
    pub use super::arena;
}
#[doc(hidden)]
pub mod selection {
    pub use super::highlight_reads;
    pub use super::image_menu;
    pub use super::selection_rects as rects;
    pub use super::text_marks;
    pub use super::text_selection;
    pub use super::toolbar;
    pub use super::touch_ui;
    pub use super::virtual_selection_host;
}
#[doc(hidden)]
pub mod selectable {
    pub use super::pins as virtual_selection;
    pub use super::text_selection::*;
    pub use super::toolbar::OnPress;
    pub use super::virtual_selection_host::*;
}
#[doc(hidden)]
pub mod rest {
    pub use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};
}
use crate::color::Color;
use std::rc::Rc;
