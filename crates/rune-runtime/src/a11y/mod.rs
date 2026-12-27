//! Core accessibility model types, window-scoped live-region announcement queue, covered-window
//! refresh pacer, and tree-walk PODs kept inside `rune-runtime` so the full accessibility tree
//! builder, audit rules, and semantic action handlers live in `rune-runtime-a11y`.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(feature = "a11y-tree", test)),
    allow(dead_code, unused_variables)
)]

#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub mod announcement;
#[cfg(not(any(feature = "a11y-tree", test)))]
#[doc(hidden)]
pub mod announcement {
    /// No-op window-scoped announcement queue when `a11y-tree` is disabled.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    #[doc(hidden)]
    pub struct Announcement;

    impl Announcement {
        #[inline(always)]
        #[doc(hidden)]
        pub fn say(&mut self, _text: String, _how: crate::LiveRegion, _consumer_active: bool) {}
        #[inline(always)]
        #[doc(hidden)]
        pub fn seal_frame(&mut self) {}
        #[inline(always)]
        #[doc(hidden)]
        pub fn begin_region_settle_pass(&mut self) {}
        #[inline(always)]
        #[doc(hidden)]
        pub fn touch_settled_region(&mut self, _id: rune_motion::NodeId) {}
        #[inline(always)]
        #[doc(hidden)]
        pub fn note_region_settle(
            &mut self,
            _id: rune_motion::NodeId,
            _attempt: u64,
            _text: &str,
            _how: crate::LiveRegion,
            _initial_commit: bool,
            _consumer_active: bool,
        ) {
        }
        #[inline(always)]
        #[doc(hidden)]
        pub fn prune_settled_regions(&mut self) {}
        #[inline(always)]
        #[doc(hidden)]
        pub fn drain_pending_for_cursor(
            &mut self,
            _cursor: &mut u32,
        ) -> Vec<(String, crate::LiveRegion)> {
            Vec::new()
        }
        #[inline(always)]
        #[doc(hidden)]
        pub fn take_all(&mut self) -> Vec<(String, crate::LiveRegion)> {
            Vec::new()
        }
    }
}

#[doc(hidden)]
pub use announcement::Announcement;
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub mod batch;
#[doc(hidden)]
pub mod covered;

pub use rune_el::a11y::A11yTextAction;
#[doc(hidden)] pub use rune_el::a11y::A11yTextActions;

#[cfg(any(feature = "a11y-tree", test))]
#[allow(unused_imports)]
pub use rune_a11y::{
    A11yTree, Action, ActionData, ActionHandler, ActionMask, ActionRequest, ActivationHandler,
    Affine, AriaCurrent, AutoComplete, BridgeChangeHandler, ChangeFlags, CustomAction,
    DeactivationHandler, FilterResult, HasPopup, Invalid, ListStyle, Live, Node, NodeEntry,
    NodeFlags, NodeId, NodeRef, Orientation, Point, Rect, Role, ScrollHint, ScrollUnit,
    SharedA11yTree, Size, SortDirection, TextDirection, TextPosition, TextSelection, Toggled,
    Tree, TreeId, TreeInfo, TreeUpdate, UpdateKind, Vec2, common_filter,
    common_filter_with_root_exception,
};

#[cfg(not(any(feature = "a11y-tree", test)))]
mod stub_types {
    /// An action that an assistive technology can perform on a node.
    pub use rune_el::a11y::Action;
    /// Semantic role of an accessibility node.
    pub use rune_el::a11y::Role;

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
            Self {
                root,
                toolkit_name: None,
                toolkit_version: None,
            }
        }
    }

    /// Compatibility alias for [`TreeInfo`].
    pub type Tree = TreeInfo;

    /// Classification of a [`TreeUpdate`].
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[repr(u8)]
    pub enum UpdateKind {
        Full,
        #[default]
        Incremental,
        FocusOnly,
        ScrolledOnly,
    }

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

    /// Character-index position inside an accessibility text node.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct TextPosition {
        pub node: NodeId,
        pub character_index: usize,
    }

    /// Anchor-to-focus text selection span.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct TextSelection {
        pub anchor: TextPosition,
        pub focus: TextPosition,
    }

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
}

#[cfg(not(any(feature = "a11y-tree", test)))]
#[allow(unused_imports)]
pub use stub_types::*;

#[doc(hidden)]
#[allow(unused_imports)]
pub use crate::runtime::semantic::hooks::{
    A11yAuditOptions, A11yAuditRule, A11yIssue, A11ySourceLocation, SemanticActionFence, SemanticActionRejection,
    SemanticRevision,
};

#[doc(hidden)]
pub mod tree {
    #[doc(hidden)]
    #[allow(unused_imports)]
    pub use crate::runtime::semantic::hooks::{
        ANNOUNCER, Changes, ROOT, TOOLTIP, element_id, link_id, split_id,
    };

    #[cfg(any(feature = "a11y-tree", test))]
    mod walk {
        use std::hash::{Hash, Hasher};

        use rune_a11y::{Node as AkNode, Rect as AkRect};

        /// Bit-packed inherited flags carried by [`Walk`] so [`Walk`] stays `<= 80 B` (keeping
        /// `cache::hash::InhState <= 96 B`).
        #[derive(Clone, Copy, Default, PartialEq, Eq)]
        #[repr(transparent)]
        #[doc(hidden)]
        pub struct WalkFlags(#[doc(hidden)] pub u16);

        impl WalkFlags {
            /// Left out with everything inside it for a non-modal reason (hidden, exiting, secure, ...).
            #[doc(hidden)]
            pub const GONE: u16 = 1 << 0;
            /// Left out solely because an open modal sits above it.
            #[doc(hidden)]
            pub const MODAL_GONE: u16 = 1 << 1;
            /// Inside a scroll viewport, so it can be scrolled into view.
            #[doc(hidden)]
            pub const SCROLLED: u16 = 1 << 2;
            /// This element or an ancestor is sticky (`sticky_top` / `sticky_bottom` / `sticky_left`,
            /// a `Tx::keep_on_screen` hold) or anchored (`El::anchored` / `El::above`), so its
            /// content-space box may move relative to enclosing scroll viewports on scroll.
            #[doc(hidden)]
            pub const IN_STICKY: u16 = 1 << 3;
            /// Inside a secure ancestor: descendants are omitted so a secure container never leaks its
            /// children's text into the tree.
            #[doc(hidden)]
            pub const SECURE: u16 = 1 << 4;
            /// Inside a live, enabled, allowed ancestor with `El::on_a11y_action`.
            #[doc(hidden)]
            pub const DELEGATED_A11Y: u16 = 1 << 5;
            /// Inside an emitted transform-origin container whose `Affine::translate` places its
            /// subtree in container-local coordinates.
            #[doc(hidden)]
            pub const IN_TRANSFORM: u16 = 1 << 6;
            /// Inside a leaf control (`roles::leaf_control`), where `repeats_control` may elide children.
            #[doc(hidden)]
            pub const IN_LEAF_CONTROL: u16 = 1 << 7;
            /// Nearest emitted accessibility ancestor carries a non-empty `language` tag, so a cleared
            /// (`.lang("")`) or `.secure()` descendant must emit `""` to stop native inheritance.
            #[doc(hidden)]
            pub const IN_LANG: u16 = 1 << 8;

            #[inline]
            #[doc(hidden)]
            pub const fn has(self, bit: u16) -> bool {
                (self.0 & bit) != 0
            }

            #[inline]
            #[doc(hidden)]
            pub fn set(&mut self, bit: u16) {
                self.0 |= bit;
            }

            #[inline]
            #[doc(hidden)]
            pub fn set_to(&mut self, bit: u16, on: bool) {
                if on {
                    self.0 |= bit;
                } else {
                    self.0 &= !bit;
                }
            }

            #[inline]
            #[doc(hidden)]
            pub const fn with(self, bit: u16, on: bool) -> Self {
                Self(if on { self.0 | bit } else { self.0 & !bit })
            }
        }

        /// One element's place while a tree builds.
        #[derive(Clone, Copy, Default)]
        #[doc(hidden)]
        pub struct Walk {
            /// Index into the walk's slots of the nearest ancestor in the tree (0: the root).
            #[doc(hidden)]
            pub slot: usize,
            /// How far the scroll viewports above carried it, x and y in points: added back so its
            /// bounds stay in its viewport's content space.
            #[doc(hidden)]
            pub shift: [f64; 2],
            /// Vertical window-space clip band from clipping/scrolling ancestors, for a long field's
            /// drawn-line geometry.
            #[doc(hidden)]
            pub clip_y: [f32; 2],
            /// Unrounded `El::a11y_clip` viewport intersection in window points (with `x0 > x1` or
            /// `y0 > y1` representing disjoint nested viewports).
            #[doc(hidden)]
            pub clip: Option<AkRect>,
            /// Inherited walk state flags.
            #[doc(hidden)]
            pub flags: WalkFlags,
        }

        #[doc(hidden)]
        pub fn round(v: f64) -> f64 {
            (v * 32.0).round() / 32.0
        }

        #[doc(hidden)]
        pub fn rect(r: [f32; 4], shift: [f64; 2]) -> AkRect {
            let (x, y) = (
                round(f64::from(r[0]) + shift[0]),
                round(f64::from(r[1]) + shift[1]),
            );
            AkRect {
                x0: x,
                y0: y,
                x1: x + round(f64::from(r[2].max(0.0))),
                y1: y + round(f64::from(r[3].max(0.0))),
            }
        }

        impl Walk {
            /// Active `El::a11y_clip` viewport in the node's content space.
            /// `None` when unclipped, `Some(None)` when nested viewports are disjoint.
            fn content_clip(&self, shift: [f64; 2]) -> Option<Option<AkRect>> {
                let r = self.clip?;
                if r.x0 > r.x1 || r.y0 > r.y1 {
                    return Some(None);
                }
                Some(Some(rect(
                    [r.x0 as f32, r.y0 as f32, r.width() as f32, r.height() as f32],
                    shift,
                )))
            }

            #[doc(hidden)]
            pub fn clip_bounds(&self, bounds: AkRect, shift: [f64; 2]) -> Option<AkRect> {
                let Some(clip) = self.content_clip(shift) else {
                    return Some(bounds);
                };
                let clip = clip?;
                let clipped = bounds.intersect(clip);
                // The intersection of disjoint boxes can also collapse onto the node's origin.
                (!clipped.is_empty() || (clipped == bounds && clip.contains(bounds.origin())))
                    .then_some(clipped)
            }

            #[doc(hidden)]
            pub fn hash_clip(&self, h: &mut impl Hasher) {
                self.content_clip(self.shift)
                    .map(|opt| opt.map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits)))
                    .hash(h);
            }

            #[doc(hidden)]
            pub fn set_run_bounds(
                &self,
                node: &mut AkNode,
                bounds: AkRect,
                positions: &mut [f32],
                from_right: bool,
            ) {
                let Some(clipped) = self.clip_bounds(bounds, self.shift) else {
                    return;
                };
                // Character positions are relative to the run's leading edge.
                let inset = if from_right {
                    bounds.x1 - clipped.x1
                } else {
                    clipped.x0 - bounds.x0
                };
                if inset != 0.0 {
                    for pos in positions {
                        *pos -= inset as f32;
                    }
                }
                node.set_bounds(clipped);
            }
        }
    }

    #[cfg(any(feature = "a11y-tree", test))]
    #[doc(hidden)]
    #[allow(unused_imports)]
    pub use walk::{Walk, WalkFlags, rect, round};

    #[cfg(not(any(feature = "a11y-tree", test)))]
    #[derive(Clone, Copy, Default)]
    #[doc(hidden)]
    pub struct Walk;
}
