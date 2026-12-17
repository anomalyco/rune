//! No-op accessibility stubs compiled when the `a11y-tree` feature is disabled (outside unit tests).
//!
//! Keeps `crate::a11y`'s public and crate-internal surface intact so lean `--no-default-features`
//! builds omit `rune-a11y` and `crates/rune/src/a11y/**` without gating every caller.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables)]

use std::fmt;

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
#[inline(always)] pub const fn env_a11y_disabled() -> bool { true }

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
    use super::{NodeId as AkId, fmt};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
    #[doc(hidden)] pub struct SemanticRevision(u64);

    impl SemanticRevision {
        #[doc(hidden)] pub const NONE: Self = Self(0);
        #[inline(always)] #[doc(hidden)] pub const fn new(raw: u64) -> Self { Self(raw) }
    }

    impl fmt::Display for SemanticRevision {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "r{}", self.0) }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)] pub enum SemanticActionFence { #[default] Unfenced, Generation(SemanticRevision) }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum SemanticActionRejection {
        InactiveTree, ResetPending,
        StaleRevision { requested: SemanticRevision, current: SemanticRevision },
        NodeUnmounted { target: AkId },
        Unsupported,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub struct QueuedActionFence {
        #[doc(hidden)] pub target: AkId,
        #[doc(hidden)] pub node_id: rune_motion::NodeId,
        #[doc(hidden)] pub fence: SemanticActionFence,
    }

    impl QueuedActionFence {
        #[inline(always)] #[doc(hidden)] pub const fn is_revisioned(self) -> bool { !matches!(self.fence, SemanticActionFence::Unfenced) }
    }
}

#[doc(hidden)] pub mod covered {
    use crate::machine::Effects;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    #[doc(hidden)] pub enum State { #[default] Idle, Armed { due: f64 } }

    impl State {
        #[inline(always)] #[doc(hidden)] pub fn deadline(&self) -> Option<f64> { None }
        #[inline(always)] #[doc(hidden)] pub fn reset(&mut self) { *self = Self::Idle; }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum Event { CoveredWake { now: f64, eligible_dirty: bool }, Reset }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum Effect { BuildNow }

    #[inline(always)]
    #[doc(hidden)] pub fn step(state: &mut State, _event: Event) -> Effects<Effect> {
        *state = State::Idle;
        Effects::none()
    }
}

#[doc(hidden)] pub mod throttle {
    #[doc(hidden)] pub const MOTION_MAX_DEFER: std::time::Duration = std::time::Duration::from_millis(1000);
}

#[doc(hidden)] pub mod key_index {
    #[doc(hidden)] pub struct Relations<'a>(std::marker::PhantomData<&'a ()>);
    impl Relations<'_> {
        #[inline(always)] #[doc(hidden)] pub fn lazy() -> Self { Self(std::marker::PhantomData) }
    }
}

#[doc(hidden)] pub mod audit {
    use super::fmt;
    use crate::runtime::semantic::SemanticView;

    /// Accessibility audit rule (no-op when `a11y-tree` is disabled).
    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum A11yAuditRule {
        UnnamedControl, FocusRoleMismatch, SmallTarget, UnnamedImage,
        LabelInNameMismatch, DuplicateSiblingName, LowTextContrast,
    }

    impl A11yAuditRule {
        const fn bit(self) -> u8 {
            match self {
                Self::UnnamedControl => 1 << 0,
                Self::FocusRoleMismatch => 1 << 1,
                Self::SmallTarget => 1 << 2,
                Self::UnnamedImage => 1 << 3,
                Self::LabelInNameMismatch => 1 << 4,
                Self::DuplicateSiblingName => 1 << 5,
                Self::LowTextContrast => 1 << 6,
            }
        }

        #[inline]
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::UnnamedControl => "unnamed-control",
                Self::FocusRoleMismatch => "focus-role-mismatch",
                Self::SmallTarget => "small-target",
                Self::UnnamedImage => "unnamed-image",
                Self::LabelInNameMismatch => "label-in-name-mismatch",
                Self::DuplicateSiblingName => "duplicate-sibling-name",
                Self::LowTextContrast => "low-text-contrast",
            }
        }

        pub fn parse(s: &str) -> Option<Self> {
            match s {
                "unnamed-control" => Some(Self::UnnamedControl),
                "focus-role-mismatch" => Some(Self::FocusRoleMismatch),
                "small-target" => Some(Self::SmallTarget),
                "unnamed-image" => Some(Self::UnnamedImage),
                "label-in-name-mismatch" => Some(Self::LabelInNameMismatch),
                "duplicate-sibling-name" => Some(Self::DuplicateSiblingName),
                "low-text-contrast" => Some(Self::LowTextContrast),
                _ => None,
            }
        }
    }

    impl fmt::Display for A11yAuditRule {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
    }

    /// One accessibility audit issue (never emitted when `a11y-tree` is disabled).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct A11yIssue { pub key: Option<String>, pub role: String, pub rule: A11yAuditRule, pub detail: String }

    /// Configuration for [`crate::Runtime::a11y_audit_with`].
    #[derive(Clone, Debug, PartialEq)]
    pub struct A11yAuditOptions { rules: u8 }

    impl Default for A11yAuditOptions {
        #[inline] fn default() -> Self { Self::new() }
    }

    impl A11yAuditOptions {
        #[inline] pub fn new() -> Self { Self { rules: (1 << 6) - 1 } }
        #[inline] pub fn all() -> Self { Self { rules: (1 << 7) - 1 } }
        #[inline] pub fn enable(mut self, rule: A11yAuditRule) -> Self { self.rules |= rule.bit(); self }
        #[inline] pub fn disable(mut self, rule: A11yAuditRule) -> Self { self.rules &= !rule.bit(); self }
        #[inline] pub const fn is_enabled(&self, rule: A11yAuditRule) -> bool { (self.rules & rule.bit()) != 0 }
        #[inline] pub fn allow_key(self, _key: impl Into<String>) -> Self { self }
        #[inline] pub fn min_target_size(self, _pt: f32) -> Self { self }
        #[inline] pub fn with_contrast(self, enabled: bool) -> Self {
            if enabled { self.enable(A11yAuditRule::LowTextContrast) } else { self.disable(A11yAuditRule::LowTextContrast) }
        }
    }

    #[inline(always)] #[doc(hidden)] pub fn audit(_view: SemanticView<'_>, _options: &A11yAuditOptions) -> Vec<A11yIssue> { Vec::new() }
    #[inline(always)] #[doc(hidden)] pub fn audit_redacted(_view: SemanticView<'_>, _options: &A11yAuditOptions, _redact_secure: bool) -> Vec<A11yIssue> { Vec::new() }
}

#[allow(dead_code)]
#[path = "a11y/roles.rs"]
#[doc(hidden)] pub use rune_el::a11y::roles;

#[doc(hidden)] pub mod actions {
    use super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
    use super::{Action as Ak, ActionData, ActionRequest, fmt};
    use crate::el::Tx;
    use crate::runtime::AppDriver;
    use crate::runtime::semantic::{SemanticHost, SemanticView};

    #[doc(hidden)] pub const EXPLICIT: [Ak; 2] = [Ak::Click, Ak::Focus];

    #[doc(hidden)] pub struct DelegateAct { #[doc(hidden)] pub proxy: Option<rune_motion::NodeId> }

    #[doc(hidden)] pub enum A11yAct {
        Focus(Option<usize>),
        Step(i32),
        SetValue(rune_core::zeroize::Zeroizing<String>),
        Delegate(Box<DelegateAct>),
        CustomAction(String),
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<A11yAct>() <= 32);

    impl fmt::Debug for A11yAct {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Focus(link) => f.debug_tuple("Focus").field(link).finish(),
                Self::Step(delta) => f.debug_tuple("Step").field(delta).finish(),
                Self::SetValue(_) => f.debug_tuple("SetValue").field(&"[redacted]").finish(),
                Self::Delegate(_) => f.write_str("Delegate"),
                Self::CustomAction(id) => f.debug_tuple("CustomAction").field(id).finish(),
            }
        }
    }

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
    #[inline(always)] #[doc(hidden)] pub fn json_redacted(_update: &super::TreeUpdate, _runs: bool, _secure: &crate::runtime::HashSet<u64>) -> serde_json::Value { serde_json::Value::Null }
}

#[doc(hidden)] pub mod node {
    use std::borrow::Cow;
    use super::Role;
    use super::key_index::Relations;
    use crate::runtime::Node as RtNode;
    use crate::runtime::semantic::SemanticView;

    #[doc(hidden)] pub struct A11yModalMask {
        #[doc(hidden)] pub included: Vec<bool>,
        #[doc(hidden)] pub outer_modal: Vec<bool>,
        #[doc(hidden)] pub ancestor: Vec<bool>,
    }

    impl A11yModalMask {
        #[inline(always)] #[doc(hidden)] pub fn visible(&self, i: usize) -> bool { self.included[i] || self.ancestor[i] }
    }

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
        #[doc(hidden)] pub struct Line {
            pub range: std::ops::Range<usize>,
            pub text: Option<String>,
            #[doc(hidden)] pub raw_offsets: Option<Vec<usize>>,
            pub rect: [f32; 4],
            pub lengths: Vec<u8>,
            pub positions: Vec<f32>,
            pub widths: Vec<f32>,
            pub word_starts: Vec<u8>,
            pub rtl: bool,
            pub continues_line: bool,
            pub spelling_error: bool,
        }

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
    use super::{NodeId as AkId, Role, TreeId, TreeUpdate, UpdateKind};
    use crate::runtime::semantic::{SemanticHost, SemanticView};
    use rune_motion::NodeId;

    #[doc(hidden)] pub const ROOT: AkId = AkId(1);
    #[doc(hidden)] pub const TOOLTIP: AkId = AkId(2);
    #[doc(hidden)] pub const ANNOUNCER: AkId = AkId(3);
    const SUB: u32 = 16;

    #[inline(always)] #[doc(hidden)] pub fn element_id(id: NodeId) -> AkId { AkId(id.0 << SUB) }
    #[inline(always)] #[doc(hidden)] pub fn link_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (0x8000 + k as u64).min(0xCFFF)) }
    #[inline(always)] #[doc(hidden)] pub fn split_id(id: AkId) -> (NodeId, u64) { (NodeId(id.0 >> SUB), id.0 & ((1 << SUB) - 1)) }

    #[derive(Default)]
    #[doc(hidden)] pub struct A11yTree;

    impl A11yTree {
        #[inline(always)] #[doc(hidden)] pub fn prev_walk_nodes_gen(&self) -> u64 { 0 }
        #[inline(always)] #[doc(hidden)] pub fn rest(&mut self) {}
    }

    #[doc(hidden)]
    pub trait TreeCommitTarget {}

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)]
    pub struct Changes { pub structure: bool, pub moved: bool }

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
    #[inline(always)] #[doc(hidden)] pub fn accessibility_json(_view: SemanticView<'_>) -> serde_json::Value { serde_json::Value::Null }
    #[inline(always)] #[doc(hidden)] pub fn virtual_set_pos(_view: SemanticView<'_>, _i: usize, _parent_role: Role) -> Option<(usize, Option<usize>, bool)> { None }
    #[inline(always)] #[doc(hidden)] pub fn focused_input_hash_impl(_view: SemanticView<'_>) -> u64 { 0 }
    #[inline(always)] #[doc(hidden)] pub fn input_focus_hash_impl(_view: SemanticView<'_>, _n: &crate::runtime::Node) -> u64 { 0 }
}
