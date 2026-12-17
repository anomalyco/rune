//! No-op accessibility stubs compiled when the `a11y-tree` feature is disabled (outside unit tests).
//!
//! Keeps `crate::a11y`'s public and crate-internal surface intact so lean `--no-default-features`
//! builds omit `rune-a11y` and `crates/rune/src/a11y/**` without gating every caller.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables)]

#[doc(hidden)] pub use semantic::SemanticRevision;
pub use audit::{A11yAuditOptions, A11yAuditRule, A11yIssue};
pub use roles::intern_role;

/// Stable identifier of a node within an accessibility tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct NodeId(pub u64);

/// Identifier of a tree within a host (`TreeId::ROOT == TreeId(0)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct TreeId(pub u32);

impl TreeId {
    pub const ROOT: Self = Self(0);
}

/// Tree-level metadata accompanying a full [`TreeUpdate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeInfo {
    pub root: NodeId,
    pub toolkit_name: Option<&'static str>,
    pub toolkit_version: Option<&'static str>,
}

impl TreeInfo {
    #[inline]
    pub const fn new(root: NodeId) -> Self {
        Self { root, toolkit_name: None, toolkit_version: None }
    }
}

/// Compatibility alias for [`TreeInfo`].
pub type Tree = TreeInfo;

/// Classification of a [`TreeUpdate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UpdateKind { Full, #[default] Incremental, FocusOnly, ScrolledOnly }

/// Stub accessibility node used when `a11y-tree` is disabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Node;

/// Full or incremental accessibility tree update (always empty when `a11y-tree` is disabled).
#[derive(Clone, Debug, PartialEq)]
pub struct TreeUpdate {
    pub nodes: Vec<(NodeId, Node)>,
    pub tree: Option<TreeInfo>,
    pub tree_id: TreeId,
    pub focus: NodeId,
    pub kind: UpdateKind,
}

/// Semantic role of an accessibility node.
pub use rune_el::a11y::Role;

/// An action that an assistive technology can perform on a node.
pub use rune_el::a11y::Action;

/// Character-index position inside an accessibility text node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextPosition { pub node: NodeId, pub character_index: usize }

/// Anchor-to-focus text selection span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextSelection { pub anchor: TextPosition, pub focus: TextPosition }

/// Payload accompanying an [`ActionRequest`].
#[derive(Clone, Debug, PartialEq)]
pub enum ActionData {
    CustomAction(i32),
    Value(Box<str>),
    NumericValue(f64),
    SetTextSelection(TextSelection),
}

/// A semantic action request dispatched from a platform accessibility bridge.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionRequest {
    pub action: Action,
    pub target_tree: TreeId,
    pub target_node: NodeId,
    pub data: Option<ActionData>,
}

/// No-op accessibility link when `a11y-tree` is disabled.
#[derive(Clone, Copy, Debug, Default)]
pub struct AccessibilityLink;

impl AccessibilityLink {
    #[inline(always)] pub fn new() -> Self { Self }
    #[inline(always)] pub fn activate(&self) {}
    #[inline(always)] pub fn service<S: 'static>(&mut self, _rt: &mut crate::runtime::Runtime<S>, _name: &str) -> Option<TreeUpdate> { None }
}

#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::env_a11y_disabled;

/// No-op window-scoped announcement queue when `a11y-tree` is disabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct Announcement;

impl Announcement {
    #[inline(always)] #[doc(hidden)] pub fn say(&mut self, _text: String, _how: crate::LiveRegion, _consumer_active: bool) {}
    #[inline(always)] #[doc(hidden)] pub fn seal_frame(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn begin_region_settle_pass(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn touch_settled_region(&mut self, _id: rune_motion::NodeId) {}
    #[inline(always)] #[doc(hidden)] pub fn note_region_settle(&mut self, _id: rune_motion::NodeId, _attempt: u64, _text: &str, _how: crate::LiveRegion, _initial_commit: bool, _consumer_active: bool) {}
    #[inline(always)] #[doc(hidden)] pub fn prune_settled_regions(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn drain_pending_for_cursor(&mut self, _cursor: &mut u32) -> Vec<(String, crate::LiveRegion)> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn take_all(&mut self) -> Vec<(String, crate::LiveRegion)> { Vec::new() }
}

#[doc(hidden)] pub mod semantic {
    #[doc(hidden)] pub use crate::runtime::semantic::hooks::{
        QueuedActionFence, SemanticActionFence, SemanticActionRejection, SemanticRevision,
    };
}

#[doc(hidden)] pub mod covered {
    #[doc(hidden)] pub use crate::runtime::semantic::hooks::covered::*;
}

#[doc(hidden)] pub mod throttle {
    #[doc(hidden)] pub use crate::runtime::semantic::host_bridge::MOTION_MAX_DEFER;
}

#[doc(hidden)] pub mod key_index {
    #[doc(hidden)] pub struct Relations<'a>(std::marker::PhantomData<&'a ()>);
    impl Relations<'_> {
        #[inline(always)] #[doc(hidden)] pub fn lazy() -> Self { Self(std::marker::PhantomData) }
    }
}

#[doc(hidden)] pub mod audit {
    pub use crate::runtime::semantic::hooks::{A11yAuditOptions, A11yAuditRule, A11yIssue};
    use crate::runtime::semantic::SemanticView;

    #[inline(always)] #[doc(hidden)] pub fn audit(_view: SemanticView<'_>, _options: &A11yAuditOptions) -> Vec<A11yIssue> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn audit_redacted(_view: SemanticView<'_>, _options: &A11yAuditOptions, _redact_secure: bool) -> Vec<A11yIssue> { Vec::new() }
}

#[allow(dead_code)]
#[path = "a11y/roles.rs"]
#[doc(hidden)] pub use rune_el::a11y::roles;

#[doc(hidden)] pub mod actions {
    use super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
    use super::{Action as Ak, ActionData, ActionRequest};
    use crate::el::Tx;
    use crate::runtime::AppDriver;
    use crate::runtime::semantic::{SemanticHost, SemanticView};

    #[doc(hidden)] pub const EXPLICIT: [Ak; 2] = [Ak::Click, Ak::Focus];
    #[doc(hidden)] pub use crate::runtime::semantic::hooks::{A11yAct, DelegateAct, SelectTextAct};

    #[inline(always)] #[doc(hidden)] pub fn resolve_custom_action_ids(actions: &[crate::el::CustomA11yAction]) -> Vec<i32> { vec![0; actions.len()] }
    #[inline(always)] #[doc(hidden)] pub fn verify_queued_fence(_view: SemanticView<'_>, _queued: QueuedActionFence) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn action(_host: &mut SemanticHost<'_>, _request: &ActionRequest) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn action_fenced(_host: &mut SemanticHost<'_>, _request: &ActionRequest, _fence: SemanticActionFence) -> Result<(), SemanticActionRejection> { Err(SemanticActionRejection::InactiveTree) }
    #[inline(always)] #[doc(hidden)] pub fn action_ancestor(_view: SemanticView<'_>, _i: usize) -> Option<usize> { None }
    #[inline(always)] #[doc(hidden)] pub fn queue_delegate(_host: &mut SemanticHost<'_>, _i: usize, _action: Ak) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn accessibility_action(_host: &mut SemanticHost<'_>, _key: &str, _ak: Ak, _data: Option<ActionData>) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn run(_host: &mut SemanticHost<'_>, _app: &mut dyn AppDriver, _path: String, _act: A11yAct, _tx: &mut Tx) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn edit_set_value(_host: &mut SemanticHost<'_>, _app: &mut dyn AppDriver, _path: String, _value: rune_core::zeroize::Zeroizing<String>, _tx: &mut Tx) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn edit_replace(_host: &mut SemanticHost<'_>, _app: &mut dyn AppDriver, _path: String, _value: rune_core::zeroize::Zeroizing<String>, _tx: &mut Tx) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn edit_select(_host: &mut SemanticHost<'_>, _app: &mut dyn AppDriver, _path: String, _a: usize, _b: usize, _tx: &mut Tx) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn field_select_bytes_impl(_input: &crate::el::InputSpec, _anchor: usize, _focus: usize) -> (usize, usize) { (0, 0) }
}

#[doc(hidden)] pub mod dump {
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline(always)] #[doc(hidden)] pub fn json_redacted(_update: &super::TreeUpdate, _runs: bool, _secure: &crate::runtime::HashSet<u64>) -> rune_json::Value { rune_json::Value::Null }
}

#[doc(hidden)] pub mod node {
    use std::borrow::Cow;
    use super::Role;
    use super::key_index::Relations;
    use crate::runtime::Node as RtNode;
    use crate::runtime::semantic::SemanticView;

    #[doc(hidden)] pub use crate::runtime::semantic::hooks::A11yModalMask;

    #[inline(always)] #[doc(hidden)] pub fn acc_author_name<'a>(_n: &'a RtNode, _lookup: impl FnOnce(&str) -> Option<String>) -> Option<Cow<'a, str>> { None }
    #[inline(always)] #[doc(hidden)] pub fn resolve_acc_name<'a, 'b>(_view: SemanticView<'a>, _i: usize, _author: Option<Cow<'b, str>>, _content: Option<Cow<'b, str>>) -> (Option<Cow<'b, str>>, bool) where 'a: 'b { (None, false) }
    #[inline(always)] #[doc(hidden)] pub fn resolve_acc_description<'a>(_n: &'a RtNode, _name: Option<&str>, _help_as_name: bool, _lookup: impl FnOnce(&str) -> Option<String>, _help_desc: impl FnOnce(Option<&str>) -> Option<Cow<'a, str>>, _trim_desc: bool) -> Option<Cow<'a, str>> { None }
    #[inline(always)] #[doc(hidden)] pub fn accessible_name(_view: SemanticView<'_>, _i: usize, _rels: &Relations<'_>) -> Option<String> { None }
    #[inline(always)] #[doc(hidden)] pub fn inline_link_accessible_name(_spec: &crate::el::TextSpec, _input: Option<&crate::el::InputSpec>, _link: &crate::text::Link) -> Option<String> { None }
    #[inline(always)] #[doc(hidden)] pub fn role(_view: SemanticView<'_>, _i: usize) -> Option<Role> { None }
    #[inline(always)] #[doc(hidden)] pub fn role_description<'a>(_view: SemanticView<'a>, _i: usize) -> Option<&'a str> { None }
    #[inline(always)] #[doc(hidden)] pub fn active_descendant(_view: SemanticView<'_>, _i: usize) -> Option<usize> { None }
    #[inline(always)] #[doc(hidden)] pub fn related_target(_view: SemanticView<'_>, _i: usize, _key: &str) -> Option<usize> { None }
    #[inline(always)] #[doc(hidden)] pub fn portal_owned(_view: SemanticView<'_>, _i: usize) -> Vec<usize> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn modal_mask(_view: SemanticView<'_>) -> Option<A11yModalMask> { None }
    #[inline(always)] #[doc(hidden)] pub fn in_tree_visible(_view: SemanticView<'_>, _j: usize) -> bool { false }
    #[cfg(debug_assertions)]
    #[inline(always)] #[doc(hidden)] pub fn warn_nameless(_view: SemanticView<'_>) {}
    #[inline(always)] #[doc(hidden)] pub fn keyed(_view: SemanticView<'_>, _i: usize, _key: &str) -> Option<usize> { None }
    #[inline(always)] #[doc(hidden)] pub fn words(_view: SemanticView<'_>, _j: usize) -> String { String::new() }
    #[inline(always)] #[doc(hidden)] pub fn help_name<'a>(_view: SemanticView<'a>, _i: usize) -> Option<Cow<'a, str>> { None }
    #[inline(always)] #[doc(hidden)] pub fn help_description<'a>(_view: SemanticView<'a>, _i: usize, _name: Option<&str>) -> Option<Cow<'a, str>> { None }
    #[inline(always)] #[doc(hidden)] pub fn hash_grid_node(_g: &crate::el::grid::Grid, _h: &mut rune_core::fx::FxHasher) {}
    #[inline(always)] #[doc(hidden)] pub fn hash_input_node_print_impl(_view: SemanticView<'_>, _i: usize, _input: &crate::el::InputSpec, _secure: bool, _long_field: bool, _has_long_key: bool, _h: &mut rune_core::fx::FxHasher, _text_content_hash: &mut u64) {}
    #[inline(always)] #[doc(hidden)] pub fn hash_input_text_impl(_input: &crate::el::InputSpec, _h: &mut rune_core::fx::FxHasher) {}
}

#[doc(hidden)] pub mod text {
    use std::borrow::Cow;
    use super::tree::Walk;
    use super::{Node as AkNode, NodeId as AkId, TextSelection};
    use crate::runtime::semantic::SemanticView;

    #[doc(hidden)] pub mod runs {
        #[doc(hidden)] pub use crate::runtime::semantic::hooks::Line;

        #[inline(always)] #[doc(hidden)] pub fn lines(_layout: crate::text::TextFlow<'_>, _content: &str, _pills: &[crate::text::PillChip], _s: f32, _origin: [f32; 2]) -> Vec<Line> { Vec::new() }
        #[inline(always)] #[doc(hidden)] pub fn geometry_lines(_g: &[crate::el::TextGeometryLine], _content: &str, _origin: [f32; 2], _z: f32) -> Vec<Line> { Vec::new() }
    }

    #[inline(always)] #[doc(hidden)] pub fn grid_rows(_view: SemanticView<'_>, _i: usize, _g: &crate::el::grid::Grid, _w: &Walk, _out: &mut Vec<(AkId, AkNode)>) {}
    #[inline(always)] #[doc(hidden)] pub fn grid_sub_print(_view: SemanticView<'_>, _i: usize, _g: &crate::el::grid::Grid, _w: &Walk) -> u64 { 0 }
    #[inline(always)] #[doc(hidden)] pub fn field_display_misspelled(_view: SemanticView<'_>, _i: usize, _content: &str) -> Vec<(usize, usize)> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn field_display_misspelled_in_bands(_view: SemanticView<'_>, _i: usize, _content: &str, _bands: &[(usize, usize)]) -> Vec<(usize, usize)> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn split_lines_for_spelling(_content: &str, lines: Vec<runs::Line>, _misspelled: &[(usize, usize)], _max_runs: usize) -> Vec<runs::Line> { lines }
    #[inline(always)] #[doc(hidden)] pub fn split_lines_for_spelling_with(_content: Option<&str>, lines: Vec<runs::Line>, _misspelled: &[(usize, usize)], _max_runs: usize, _rtl_from_right: bool) -> Vec<runs::Line> { lines }
    #[inline(always)] #[doc(hidden)] pub fn field_selection_impl(_view: SemanticView<'_>, _i: usize, _content: &str, _lines: &[runs::Line]) -> Option<TextSelection> { None }
    #[inline(always)] #[doc(hidden)] pub fn field_display_selection_impl(_input: &crate::el::InputSpec, _check_secure: bool) -> Option<(usize, usize)> { None }
    #[inline(always)] #[doc(hidden)] pub fn input_drawn_text_impl(_input: &crate::el::InputSpec) -> Cow<'_, str> { Cow::Borrowed("") }
    #[inline(always)] #[doc(hidden)] pub fn input_drawn_len_impl(_spec: Option<&crate::el::TextSpec>, _input: &crate::el::InputSpec) -> Option<usize> { None }
    #[inline(always)] #[doc(hidden)] pub fn input_props_impl(_view: SemanticView<'_>, _i: usize, _input: &crate::el::InputSpec, _node: &mut AkNode) {}
    #[inline(always)] #[doc(hidden)] pub fn uses_long_field_impl(_view: SemanticView<'_>, _i: usize) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn lines_box_print_impl(_view: SemanticView<'_>, _i: usize, _w: &Walk) -> u64 { 0 }
    #[inline(always)] #[doc(hidden)] pub fn build_lines_box_impl(_view: SemanticView<'_>, _i: usize, _w: &Walk) -> Vec<(AkId, AkNode)> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn hash_input_line_cache_impl(_view: SemanticView<'_>, _i: usize, _input: &crate::el::InputSpec, _h: &mut rune_core::fx::FxHasher) {}
    #[inline(always)] #[doc(hidden)] pub fn caret_active_descendant(_view: SemanticView<'_>, _host: usize) -> Option<usize> { None }
}

#[doc(hidden)]
pub mod tree {
    use super::{Role, TreeId, TreeUpdate, UpdateKind};
    use crate::runtime::semantic::{SemanticHost, SemanticView};
    #[doc(hidden)] pub use crate::runtime::semantic::hooks::{
        ANNOUNCER, Changes, ROOT, TOOLTIP, element_id, link_id, split_id,
    };

    #[derive(Default)]
    #[doc(hidden)] pub struct A11yTree;

    impl A11yTree {
        #[inline(always)] #[doc(hidden)] pub fn prev_walk_nodes_gen(&self) -> u64 { 0 }
        #[inline(always)] #[doc(hidden)] pub fn rest(&mut self) {}
    }

    impl crate::runtime::semantic::A11yTreeSlot for A11yTree {
        #[inline(always)] fn rest(&mut self) {}
        #[inline(always)] fn as_any(&self) -> &dyn std::any::Any { self }
        #[inline(always)] fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
    }

    #[doc(hidden)]
    pub use crate::runtime::semantic::host_bridge::TreeCommitTarget;

    #[derive(Clone, Copy, Default)]
    #[doc(hidden)] pub struct Walk;

    #[inline(always)] #[doc(hidden)] pub fn activation_build_pending(_view: SemanticView<'_>) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn clear_activation_build(_host: &mut SemanticHost<'_>) {}
    #[inline(always)] #[doc(hidden)] pub fn deactivate(_host: &mut SemanticHost<'_>) {}
    #[inline(always)] #[doc(hidden)] pub fn view_changed(_view: SemanticView<'_>) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn active(_view: SemanticView<'_>) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn urgent(_view: SemanticView<'_>) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn changes(_view: SemanticView<'_>) -> Changes { Changes::default() }
    #[inline(always)] #[doc(hidden)] pub fn accessibility_tree(_view: SemanticView<'_>) -> TreeUpdate {
        TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: ROOT, kind: UpdateKind::Full }
    }
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline(always)] #[doc(hidden)] pub fn accessibility_json(_view: SemanticView<'_>) -> rune_json::Value { rune_json::Value::Null }
    #[inline(always)] #[doc(hidden)] pub fn virtual_set_pos(_view: SemanticView<'_>, _i: usize, _parent_role: Role) -> Option<(usize, Option<usize>, bool)> { None }
    #[inline(always)] #[doc(hidden)] pub fn focused_input_hash_impl(_view: SemanticView<'_>) -> u64 { 0 }
    #[inline(always)] #[doc(hidden)] pub fn input_focus_hash_impl(_view: SemanticView<'_>, _n: &crate::runtime::Node) -> u64 { 0 }
}
