//! Compact accessibility node and tree-update data model.

#![forbid(unsafe_code)]

use core::fmt;

use crate::geometry::{Affine, Rect};
use crate::roles::{
    Action, AriaCurrent, AutoComplete, CustomAction, HasPopup, Invalid, ListStyle, Live,
    Orientation, Role, SortDirection, TextDirection, TextSelection, Toggled,
};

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

/// Classification of a [`TreeUpdate`] allowing consumers to take specialized fast paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UpdateKind {
    /// Full tree replacement (`tree.is_some()`).
    Full,
    /// General incremental node delta.
    #[default]
    Incremental,
    /// Focus-only update (`nodes` is empty).
    FocusOnly,
    /// Scroll/sticky/drawn-line update where regular row subtrees are unchanged.
    ScrolledOnly,
}

/// Full or incremental accessibility tree update produced by Rune.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeUpdate {
    pub nodes: Vec<(NodeId, Node)>,
    pub tree: Option<TreeInfo>,
    pub tree_id: TreeId,
    pub focus: NodeId,
    pub kind: UpdateKind,
}

/// Packed bitmask of boolean flags and tri-state booleans on [`Node`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct NodeFlags(pub u32);

impl NodeFlags {
    pub const HIDDEN: u32 = 1 << 0;
    pub const MULTISELECTABLE: u32 = 1 << 1;
    pub const REQUIRED: u32 = 1 << 2;
    pub const BUSY: u32 = 1 << 3;
    pub const MODAL: u32 = 1 << 4;
    pub const READ_ONLY: u32 = 1 << 5;
    pub const DISABLED: u32 = 1 << 6;
    pub const CLIPS_CHILDREN: u32 = 1 << 7;
    pub const SPELLING_ERROR: u32 = 1 << 8;
    pub const HAS_BOUNDS: u32 = 1 << 9;
    const EXPANDED_SET: u32 = 1 << 10;
    const EXPANDED_VAL: u32 = 1 << 11;
    const SELECTED_SET: u32 = 1 << 12;
    const SELECTED_VAL: u32 = 1 << 13;
    pub const MULTILINE: u32 = 1 << 14;
    pub const TEXT_RUNS_SUPPRESSED: u32 = 1 << 15;
    pub const HIGHLIGHTED: u32 = 1 << 16;

    #[inline]
    pub const fn has(self, bit: u32) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    pub fn set(&mut self, bit: u32) {
        self.0 |= bit;
    }

    #[inline]
    pub fn clear(&mut self, bit: u32) {
        self.0 &= !bit;
    }
}

/// Packed 32-bit mask of supported [`Action`] values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ActionMask(pub u32);

impl ActionMask {
    #[inline]
    pub const fn contains(self, action: Action) -> bool {
        (self.0 & action.mask()) != 0
    }

    #[inline]
    pub fn insert(&mut self, action: Action) {
        self.0 |= action.mask();
    }

    #[inline]
    pub fn remove(&mut self, action: Action) {
        self.0 &= !action.mask();
    }
}

/// Out-of-line text-run payload allocated only on `Role::TextRun` and long-field drawn lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TextRunData {
    pub(crate) character_lengths: Box<[u8]>,
    pub(crate) word_starts: Box<[u8]>,
    pub(crate) character_positions: Option<Box<[f32]>>,
    pub(crate) character_widths: Option<Box<[f32]>>,
    pub(crate) previous_on_line: Option<NodeId>,
    pub(crate) next_on_line: Option<NodeId>,
}

/// Rarely-set string properties boxed out of [`NodeMore`] so `NodeMore` stays `<= 656 B`.
///
/// Always pruned back to `None` on [`NodeMore`] once all fields are `None` so `PartialEq` and
/// `Node::eq_ignoring_geometry` stay canonical. For `language`, `None` inherits from ancestors
/// while `Some("")` explicitly stops inheritance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NodeRareStrings {
    pub(crate) keyboard_shortcut: Option<Box<str>>,
    pub(crate) language: Option<Box<str>>,
    pub(crate) role_description: Option<Box<str>>,
}

impl NodeRareStrings {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.keyboard_shortcut.is_none()
            && self.language.is_none()
            && self.role_description.is_none()
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + self.keyboard_shortcut.as_deref().map_or(0, str::len)
            + self.language.as_deref().map_or(0, str::len)
            + self.role_description.as_deref().map_or(0, str::len)
    }
}

/// Out-of-line rare properties allocated lazily on [`Node`].
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NodeMore {
    // NodeId list relations
    pub(crate) controls: Vec<NodeId>,
    pub(crate) labelled_by: Vec<NodeId>,
    pub(crate) owns: Vec<NodeId>,
    // Single NodeId relations
    pub(crate) active_descendant: Option<NodeId>,
    // String properties
    pub(crate) description: Option<Box<str>>,
    pub(crate) author_id: Option<Box<str>>,
    pub(crate) class_name: Option<Box<str>>,
    pub(crate) placeholder: Option<Box<str>>,
    pub(crate) url: Option<Box<str>>,
    pub(crate) rare_strings: Option<Box<NodeRareStrings>>,
    // f64 properties
    pub(crate) scroll_x: Option<f64>,
    pub(crate) scroll_x_min: Option<f64>,
    pub(crate) scroll_x_max: Option<f64>,
    pub(crate) scroll_y: Option<f64>,
    pub(crate) scroll_y_min: Option<f64>,
    pub(crate) scroll_y_max: Option<f64>,
    pub(crate) numeric_value: Option<f64>,
    pub(crate) min_numeric_value: Option<f64>,
    pub(crate) max_numeric_value: Option<f64>,
    pub(crate) numeric_value_step: Option<f64>,
    // usize properties
    pub(crate) row_count: Option<usize>,
    pub(crate) column_count: Option<usize>,
    pub(crate) row_index: Option<usize>,
    pub(crate) column_index: Option<usize>,
    pub(crate) row_span: Option<usize>,
    pub(crate) column_span: Option<usize>,
    pub(crate) level: Option<usize>,
    pub(crate) size_of_set: Option<usize>,
    pub(crate) position_in_set: Option<usize>,
    // Enum properties
    pub(crate) invalid: Option<Invalid>,
    pub(crate) toggled: Option<Toggled>,
    pub(crate) live: Option<Live>,
    pub(crate) orientation: Option<Orientation>,
    pub(crate) sort_direction: Option<SortDirection>,
    pub(crate) aria_current: Option<AriaCurrent>,
    pub(crate) auto_complete: Option<AutoComplete>,
    pub(crate) has_popup: Option<HasPopup>,
    pub(crate) list_style: Option<ListStyle>,
    // Transform, selection, subtree, custom actions
    pub(crate) transform: Option<Affine>,
    pub(crate) text_selection: Option<TextSelection>,
    pub(crate) tree_id: Option<TreeId>,
    pub(crate) custom_actions: Vec<CustomAction>,
}

/// Compact accessibility node (`<= 128 B` inline on 64-bit targets) with lazily boxed rare
/// properties and text-run metrics.
#[derive(Clone, Default)]
pub struct Node {
    pub(super) children: Vec<NodeId>,
    pub(super) label: Option<Box<str>>,
    pub(super) value: Option<Box<str>>,
    pub(super) bounds: Rect,
    pub(super) more: Option<Box<NodeMore>>,
    pub(super) text_run: Option<Box<TextRunData>>,
    pub(super) flags: NodeFlags,
    pub(super) actions: ActionMask,
    pub(super) role: Role,
    pub(super) text_direction: Option<TextDirection>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<Node>() <= 128);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NodeMore>() <= 656);

#[inline]
fn opt_eq_or_empty<T: PartialEq>(a: Option<&T>, b: Option<&T>, is_empty: fn(&T) -> bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        (Some(v), None) | (None, Some(v)) => is_empty(v),
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.role == other.role
            && self.text_direction == other.text_direction
            && self.flags == other.flags
            && self.actions == other.actions
            && (!self.flags.has(NodeFlags::HAS_BOUNDS) || self.bounds == other.bounds)
            && self.children == other.children
            && self.label == other.label
            && self.value == other.value
            && opt_eq_or_empty(self.more.as_deref(), other.more.as_deref(), NodeMore::is_empty)
            && opt_eq_or_empty(
                self.text_run.as_deref(),
                other.text_run.as_deref(),
                TextRunData::is_empty,
            )
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("Node");
        s.field("role", &self.role);
        if self.actions.0 != 0 {
            s.field("actions", &self.actions);
        }
        if self.flags.0 != 0 {
            s.field("flags", &self.flags);
        }
        if !self.children.is_empty() {
            s.field("children", &self.children);
        }
        if let Some(label) = self.label() {
            s.field("label", &label);
        }
        if let Some(value) = self.value() {
            s.field("value", &value);
        }
        if let Some(bounds) = self.bounds() {
            s.field("bounds", &bounds);
        }
        if let Some(dir) = self.text_direction {
            s.field("text_direction", &dir);
        }
        if let Some(more) = self.more.as_deref() {
            s.field("more", more);
        }
        if let Some(text_run) = self.text_run.as_deref() {
            s.field("text_run", text_run);
        }
        s.finish()
    }
}

impl TextRunData {
    #[inline]
    fn is_empty(&self) -> bool {
        let Self {
            character_lengths,
            word_starts,
            character_positions,
            character_widths,
            previous_on_line,
            next_on_line,
        } = self;
        character_lengths.is_empty()
            && word_starts.is_empty()
            && character_positions.is_none()
            && character_widths.is_none()
            && previous_on_line.is_none()
            && next_on_line.is_none()
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        let Self {
            character_lengths,
            word_starts,
            character_positions,
            character_widths,
            previous_on_line: _,
            next_on_line: _,
        } = self;
        core::mem::size_of::<Self>()
            + character_lengths.len()
            + word_starts.len()
            + character_positions
                .as_deref()
                .map_or(0, core::mem::size_of_val)
            + character_widths
                .as_deref()
                .map_or(0, core::mem::size_of_val)
    }
}

impl NodeMore {
    pub(crate) fn heap_bytes(&self) -> usize {
        let Self {
            controls,
            labelled_by,
            owns,
            active_descendant: _,
            description,
            author_id,
            class_name,
            placeholder,
            url,
            rare_strings,
            scroll_x: _,
            scroll_x_min: _,
            scroll_x_max: _,
            scroll_y: _,
            scroll_y_min: _,
            scroll_y_max: _,
            numeric_value: _,
            min_numeric_value: _,
            max_numeric_value: _,
            numeric_value_step: _,
            row_count: _,
            column_count: _,
            row_index: _,
            column_index: _,
            row_span: _,
            column_span: _,
            level: _,
            size_of_set: _,
            position_in_set: _,
            invalid: _,
            toggled: _,
            live: _,
            orientation: _,
            sort_direction: _,
            aria_current: _,
            auto_complete: _,
            has_popup: _,
            list_style: _,
            transform: _,
            text_selection: _,
            tree_id: _,
            custom_actions,
        } = self;
        let id_vecs = (controls.capacity() + labelled_by.capacity() + owns.capacity())
            * core::mem::size_of::<NodeId>();
        let strs = [description, author_id, class_name, placeholder, url]
            .into_iter()
            .map(|s| s.as_deref().map_or(0, str::len))
            .sum::<usize>()
            + rare_strings.as_deref().map_or(0, NodeRareStrings::heap_bytes);
        let actions = custom_actions.capacity() * core::mem::size_of::<CustomAction>()
            + custom_actions
                .iter()
                .map(|a| a.description.capacity())
                .sum::<usize>();
        core::mem::size_of::<Self>() + id_vecs + strs + actions
    }

    fn eq_fields_ignoring_transform(&self, other: &Self) -> bool {
        let Self {
            controls,
            labelled_by,
            owns,
            active_descendant,
            description,
            author_id,
            class_name,
            placeholder,
            url,
            rare_strings,
            scroll_x,
            scroll_x_min,
            scroll_x_max,
            scroll_y,
            scroll_y_min,
            scroll_y_max,
            numeric_value,
            min_numeric_value,
            max_numeric_value,
            numeric_value_step,
            row_count,
            column_count,
            row_index,
            column_index,
            row_span,
            column_span,
            level,
            size_of_set,
            position_in_set,
            invalid,
            toggled,
            live,
            orientation,
            sort_direction,
            aria_current,
            auto_complete,
            has_popup,
            list_style,
            transform: _,
            text_selection,
            tree_id,
            custom_actions,
        } = self;
        *controls == other.controls
            && *labelled_by == other.labelled_by
            && *owns == other.owns
            && *active_descendant == other.active_descendant
            && *description == other.description
            && *author_id == other.author_id
            && *class_name == other.class_name
            && *placeholder == other.placeholder
            && *url == other.url
            && *rare_strings == other.rare_strings
            && *scroll_x == other.scroll_x
            && *scroll_x_min == other.scroll_x_min
            && *scroll_x_max == other.scroll_x_max
            && *scroll_y == other.scroll_y
            && *scroll_y_min == other.scroll_y_min
            && *scroll_y_max == other.scroll_y_max
            && *numeric_value == other.numeric_value
            && *min_numeric_value == other.min_numeric_value
            && *max_numeric_value == other.max_numeric_value
            && *numeric_value_step == other.numeric_value_step
            && *row_count == other.row_count
            && *column_count == other.column_count
            && *row_index == other.row_index
            && *column_index == other.column_index
            && *row_span == other.row_span
            && *column_span == other.column_span
            && *level == other.level
            && *size_of_set == other.size_of_set
            && *position_in_set == other.position_in_set
            && *invalid == other.invalid
            && *toggled == other.toggled
            && *live == other.live
            && *orientation == other.orientation
            && *sort_direction == other.sort_direction
            && *aria_current == other.aria_current
            && *auto_complete == other.auto_complete
            && *has_popup == other.has_popup
            && *list_style == other.list_style
            && *text_selection == other.text_selection
            && *tree_id == other.tree_id
            && *custom_actions == other.custom_actions
    }

    fn is_empty(&self) -> bool {
        self.transform.is_none() && self.is_empty_ignoring_transform()
    }

    fn is_empty_ignoring_transform(&self) -> bool {
        self.eq_fields_ignoring_transform(&NodeMore::default())
    }
}

impl Node {
    /// Returns whether an out-of-line `NodeMore` allocation is present with all fields empty.
    #[inline]
    pub(crate) fn has_empty_more(&self) -> bool {
        self.more.as_deref().is_some_and(NodeMore::is_empty)
    }

    /// Drops an out-of-line `NodeMore` allocation once all of its fields are empty.
    #[inline]
    pub(crate) fn prune_empty_more(&mut self) {
        if self.has_empty_more() {
            self.more = None;
        }
    }

    /// Approximate Rust heap bytes owned by this node (excluding inline `size_of::<Node>()`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.children.capacity() * core::mem::size_of::<NodeId>()
            + self.label.as_deref().map_or(0, str::len)
            + self.value.as_deref().map_or(0, str::len)
            + self.text_run.as_deref().map_or(0, TextRunData::heap_bytes)
            + self.more.as_deref().map_or(0, NodeMore::heap_bytes)
    }

    /// Structural equality comparing every semantic property, relation, child list, and text-run
    /// field while ignoring `bounds` (`NodeFlags::HAS_BOUNDS`) and `transform`.
    pub fn eq_ignoring_geometry(&self, other: &Self) -> bool {
        let mask = !NodeFlags::HAS_BOUNDS;
        let more_eq = match (self.more.as_deref(), other.more.as_deref()) {
            (None, None) => true,
            (Some(a), Some(b)) => a.eq_fields_ignoring_transform(b),
            (Some(m), None) | (None, Some(m)) => m.is_empty_ignoring_transform(),
        };
        self.role == other.role
            && self.text_direction == other.text_direction
            && (self.flags.0 & mask) == (other.flags.0 & mask)
            && self.actions == other.actions
            && self.children == other.children
            && self.label == other.label
            && self.value == other.value
            && opt_eq_or_empty(
                self.text_run.as_deref(),
                other.text_run.as_deref(),
                TextRunData::is_empty,
            )
            && more_eq
    }
}

mod props;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_treats_cleared_empty_more_and_text_run_as_none() {
        let plain = Node::new(Role::TextRun);

        let mut cleared_more = Node::new(Role::TextRun);
        cleared_more.set_description("temp");
        cleared_more.clear_description();
        cleared_more.set_transform(Affine::scale(2.0));
        cleared_more.clear_transform();
        assert!(cleared_more.more_ref().is_some_and(NodeMore::is_empty));
        assert_eq!(plain, cleared_more);
        assert_eq!(cleared_more, plain);
        assert!(plain.eq_ignoring_geometry(&cleared_more));
        assert!(cleared_more.eq_ignoring_geometry(&plain));

        let mut with_transform = Node::new(Role::TextRun);
        with_transform.set_transform(Affine::scale(2.0));
        assert!(!with_transform.more_ref().is_some_and(NodeMore::is_empty));
        assert_ne!(plain, with_transform);
        assert_ne!(with_transform, plain);
        assert!(plain.eq_ignoring_geometry(&with_transform));

        let mut cleared_run = Node::new(Role::TextRun);
        cleared_run.set_character_lengths([1]);
        cleared_run.clear_character_lengths();
        cleared_run.set_word_starts([0]);
        cleared_run.clear_word_starts();
        cleared_run.set_character_positions([0.0]);
        cleared_run.clear_character_positions();
        assert!(cleared_run.text_run_ref().is_some_and(TextRunData::is_empty));
        assert_eq!(plain, cleared_run);
        assert_eq!(cleared_run, plain);
        assert!(plain.eq_ignoring_geometry(&cleared_run));
        assert!(cleared_run.eq_ignoring_geometry(&plain));

        let mut nonempty_run = Node::new(Role::TextRun);
        nonempty_run.set_next_on_line(NodeId(9));
        assert_ne!(plain, nonempty_run);
        assert!(!plain.eq_ignoring_geometry(&nonempty_run));
    }
}