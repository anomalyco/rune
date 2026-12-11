//! Per-role Android TalkBack `screenReaderFocusable` and `heading` policy.
//!
//! Android TalkBack treats a `ScrollView`'s single content child as a list item and merges all
//! non-focusable text descendants into one announcement unless text stops opt into
//! `AccessibilityNodeInfo.setScreenReaderFocusable(true)` (API 28+). Marking every `Label`
//! leaf splits composite rows and cards into separate swipes; instead we follow Chromium's
//! `BrowserAccessibilityAndroid` grouping rule:
//!
//! - `ListItem`, `Article`, `Heading`, and `Paragraph` keep their plain text grouped as one
//!   swipe stop (`screenReaderFocusable = true` on the grouping node when not already actionable,
//!   `false` on plain-text descendants inside them).
//! - `Heading` nodes additionally carry `isHeading = true` (API 28+).
//! - Standalone `Label` leaves (and standalone labelled `Image` leaves) outside any grouping
//!   ancestor or leaf control are marked `screenReaderFocusable = true`, so TalkBack walks them
//!   individually instead of collapsing a scroll viewport's content.
//! - The root `Window` node is never screen-reader focusable (it is made passive on the host).
#![cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]

mod index;

use accesskit::{Node, NodeId, Role, TreeUpdate};

use crate::runtime::HashMap;

/// Bitflag returned to `RuneView` for `AccessibilityNodeInfo.setScreenReaderFocusable(true)`.
pub(crate) const FLAG_SCREEN_READER_FOCUSABLE: i32 = 1 << 0;
/// Bitflag returned to `RuneView` for `AccessibilityNodeInfo.setHeading(true)`.
pub(crate) const FLAG_HEADING: i32 = 1 << 1;

/// Per-node Android accessibility presentation overrides computed from an AccessKit tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AndroidNodeProps {
    /// API 28+ `AccessibilityNodeInfo.setScreenReaderFocusable(true)`.
    pub(crate) screen_reader_focusable: bool,
    /// API 28+ `AccessibilityNodeInfo.setHeading(true)`.
    pub(crate) heading: bool,
}

impl AndroidNodeProps {
    #[inline]
    pub(crate) const fn to_flags(self) -> i32 {
        let mut flags = 0;
        if self.screen_reader_focusable {
            flags |= FLAG_SCREEN_READER_FOCUSABLE;
        }
        if self.heading {
            flags |= FLAG_HEADING;
        }
        flags
    }
}

/// Roles that group plain-text descendants into a single TalkBack swipe stop.
#[inline]
pub(crate) const fn is_grouping_role(role: Role) -> bool {
    matches!(role, Role::ListItem | Role::Article | Role::Heading | Role::Paragraph)
}

#[inline]
const fn is_text_input(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
    )
}

#[inline]
const fn resets_grouping_scope(role: Role) -> bool {
    matches!(role, Role::Window | Role::Dialog | Role::AlertDialog | Role::ScrollView)
}

/// Whether `accesskit_android` maps `class_name` from a role that can ever carry Android focus
/// or heading overrides (`Label`, `Image`, or a grouping role mapped to `android.view.View`).
#[inline]
pub(crate) fn needs_flag_lookup(class_name: &str) -> bool {
    matches!(
        class_name,
        "android.widget.TextView" | "android.view.View" | "android.widget.ImageView"
    )
}

/// Android class name matching `accesskit_android::node::NodeWrapper::class_name`.
pub(crate) fn android_class_name(node: &Node) -> &'static str {
    match node.role() {
        Role::TextInput
        | Role::MultilineTextInput
        | Role::SearchInput
        | Role::EmailInput
        | Role::NumberInput
        | Role::PasswordInput
        | Role::PhoneNumberInput
        | Role::UrlInput => "android.widget.EditText",
        Role::Slider => "android.widget.SeekBar",
        Role::ColorWell
        | Role::ComboBox
        | Role::EditableComboBox
        | Role::DateInput
        | Role::DateTimeInput
        | Role::WeekInput
        | Role::MonthInput
        | Role::TimeInput => "android.widget.Spinner",
        Role::Button => {
            if node.toggled().is_some() {
                "android.widget.ToggleButton"
            } else {
                "android.widget.Button"
            }
        }
        Role::PdfActionableHighlight => "android.widget.Button",
        Role::CheckBox => "android.widget.CheckBox",
        Role::RadioButton => "android.widget.RadioButton",
        Role::RadioGroup => "android.widget.RadioGroup",
        Role::Switch => "android.widget.ToggleButton",
        Role::Canvas | Role::Image | Role::SvgRoot => "android.widget.ImageView",
        Role::Meter | Role::ProgressIndicator => "android.widget.ProgressBar",
        Role::TabList => "android.widget.TabWidget",
        Role::Grid | Role::Table | Role::TreeGrid => "android.widget.GridView",
        Role::DescriptionList | Role::List | Role::ListBox | Role::ScrollView => {
            "android.widget.ListView"
        }
        Role::Dialog => "android.app.Dialog",
        Role::RootWebArea => "android.webkit.WebView",
        Role::MenuItem | Role::MenuItemCheckBox | Role::MenuItemRadio => "android.view.MenuItem",
        Role::Label => "android.widget.TextView",
        _ => "android.view.View",
    }
}

/// Lookup key extracted from an `AccessibilityNodeInfo` produced by `accesskit_android`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeQuery<'a> {
    pub(crate) class_name: &'a str,
    pub(crate) bounds_px: Option<[i32; 4]>,
    pub(crate) content_description: Option<&'a str>,
    pub(crate) text: Option<&'a str>,
    pub(crate) child_count: usize,
    pub(crate) focusable: bool,
    pub(crate) clickable: bool,
}

#[derive(Clone, Debug)]
struct IndexedNode {
    #[cfg_attr(not(test), allow(dead_code))]
    id: NodeId,
    class_name: &'static str,
    bounds_px: Option<[i32; 4]>,
    content_description: Option<String>,
    text: Option<String>,
    child_count: usize,
    focusable: bool,
    clickable: bool,
    props: AndroidNodeProps,
}

/// Live mirror of the active AccessKit tree used to compute per-role `screenReaderFocusable` and
/// `isHeading` flags without patching `accesskit_android`.
#[derive(Default)]
pub(crate) struct AndroidTreeIndex {
    root: Option<NodeId>,
    focus: Option<NodeId>,
    nodes: HashMap<u64, Node>,
    dirty: bool,
    props_by_id: HashMap<u64, AndroidNodeProps>,
    entries: Vec<IndexedNode>,
}

impl AndroidTreeIndex {
    /// Applies an incremental or full [`TreeUpdate`] to the mirrored tree.
    pub(crate) fn apply_update(&mut self, update: &TreeUpdate) {
        if let Some(tree) = &update.tree {
            self.nodes.clear();
            self.root = Some(tree.root);
        }
        self.focus = Some(update.focus);
        for (id, node) in &update.nodes {
            self.nodes.insert(id.0, node.clone());
        }
        self.dirty = true;
    }

    /// True before the first tree update or while keyboard focus sits on the root `Window` node.
    #[inline]
    pub(crate) fn focus_is_root(&self) -> bool {
        match (self.root, self.focus) {
            (Some(root), Some(focus)) => root == focus,
            _ => true,
        }
    }

    /// Direct per-node classification lookup (primarily for host-side unit tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn props_for_node(&mut self, id: NodeId) -> AndroidNodeProps {
        self.ensure_indexed();
        self.props_by_id.get(&id.0).copied().unwrap_or_default()
    }

    /// Resolves `FLAG_SCREEN_READER_FOCUSABLE | FLAG_HEADING` for an `AccessibilityNodeInfo`
    /// described by `query`.
    pub(crate) fn flags_for_query(&mut self, query: &NodeQuery<'_>) -> i32 {
        if !needs_flag_lookup(query.class_name) {
            return 0;
        }
        self.ensure_indexed();
        self.lookup_props(query).to_flags()
    }

    fn lookup_props(&self, query: &NodeQuery<'_>) -> AndroidNodeProps {
        // First pass: exact match including child count and actionable flags.
        let mut exact: Option<AndroidNodeProps> = None;
        for entry in &self.entries {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.child_count != query.child_count
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if let Some(prev) = exact {
                if prev == entry.props {
                    continue;
                }
                // Ambiguous exact collision: prefer the first (shallowest) entry's flags.
                return prev;
            }
            exact = Some(entry.props);
        }
        if let Some(props) = exact {
            return props;
        }

        // Fallback when common_filter clipped offscreen children inside a scroll container,
        // reducing child_count below the unfiltered count.
        let mut relaxed: Option<AndroidNodeProps> = None;
        for entry in &self.entries {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if let Some(prev) = relaxed {
                if prev != entry.props {
                    return AndroidNodeProps::default();
                }
            } else {
                relaxed = Some(entry.props);
            }
        }
        relaxed.unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn indexed_bounds(&mut self, id: NodeId) -> Option<[i32; 4]> {
        self.ensure_indexed();
        self.entries.iter().find(|e| e.id == id).and_then(|e| e.bounds_px)
    }
}

/// Classifies every node in a full [`TreeUpdate`] for host tests and diagnostics.
#[cfg(test)]
pub(crate) fn classify_tree(update: &TreeUpdate) -> HashMap<u64, AndroidNodeProps> {
    let mut index = AndroidTreeIndex::default();
    index.apply_update(update);
    index.ensure_indexed();
    index.props_by_id
}

#[inline]
fn bounds_match(entry: Option<[i32; 4]>, query: Option<[i32; 4]>) -> bool {
    match (entry, query) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        // AccessibilityNodeInfo reports an empty (0,0,0,0) rect when bounds were never set.
        (Some([0, 0, 0, 0]), None) => true,
        _ => false,
    }
}
