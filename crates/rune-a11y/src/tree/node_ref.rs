#![forbid(unsafe_code)]

use core::fmt;

use crate::filter::FilterResult;
use crate::geometry::{Affine, Point, Rect};
use crate::model::{Node, NodeId, TreeId};
use crate::roles::{
    Action, AriaCurrent, HasPopup, Live, Orientation, Role, SortDirection, TextSelection, Toggled,
};

use super::iter::{FilteredChildren, FilteredSiblings};
use super::{PASSWORD_MASKING_CHARACTER, TreeView};

/// Borrowed view of a single node inside an [`A11yTree`] (or pre-update overlay).
#[derive(Clone, Copy)]
pub struct NodeRef<'a> {
    pub(crate) tree: TreeView<'a>,
    pub(super) id: NodeId,
    pub(super) node: &'a Node,
    pub(super) parent: Option<(NodeId, usize)>,
}

impl fmt::Debug for NodeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeRef")
            .field("id", &self.id)
            .field("role", &self.node.role())
            .finish()
    }
}

impl<'a> NodeRef<'a> {
    #[inline]
    pub(super) fn new(tree: TreeView<'a>, id: NodeId, node: &'a Node, parent: Option<(NodeId, usize)>) -> Self {
        Self { tree, id, node, parent }
    }

    #[inline] pub fn id(&self) -> NodeId { self.id }

    #[inline] pub fn locate(&self) -> (NodeId, TreeId) { (self.id, self.tree.tree_id()) }

    #[inline] pub fn data(&self) -> &'a Node { self.node }

    #[inline] pub fn role(&self) -> Role { self.node.role() }

    #[inline] pub fn is_root(&self) -> bool { self.id == self.tree.root_id() }

    #[inline]
    pub fn root(&self) -> NodeRef<'a> {
        self.tree
            .node_by_id(self.tree.root_id())
            .expect("root node must exist")
    }

    #[inline] pub fn is_graft(&self) -> bool { self.node.tree_id().is_some() }

    #[inline]
    pub fn is_focused_in_tree(&self) -> bool {
        self.tree.resolved_focus_id_ignoring_host() == Some(self.id)
    }

    #[inline]
    pub fn is_focused(&self) -> bool {
        self.tree.resolved_focus_id() == Some(self.id)
    }

    #[inline]
    pub fn is_focusable(&self, filter: &impl Fn(&NodeRef<'_>) -> FilterResult) -> bool {
        self.supports_action(Action::Focus, filter)
    }

    #[inline] pub fn parent_id(&self) -> Option<NodeId> { self.parent.map(|(p, _)| p) }

    #[inline] pub fn parent(&self) -> Option<NodeRef<'a>> { self.parent.and_then(|(p, _)| self.tree.node_by_id(p)) }

    #[inline]
    pub fn parent_and_index(&self) -> Option<(NodeRef<'a>, usize)> {
        let (pid, idx) = self.parent?;
        Some((self.tree.node_by_id(pid)?, idx))
    }

    pub fn filtered_parent(
        &self,
        filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<NodeRef<'a>> {
        let mut cur = self.parent();
        while let Some(node) = cur {
            match filter(&node) {
                FilterResult::Include => return Some(node),
                FilterResult::ExcludeNode => cur = node.parent(),
                FilterResult::ExcludeSubtree => return None,
            }
        }
        None
    }

    #[inline]
    pub fn children(&self) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let tree = self.tree;
        let parent_id = self.id;
        self.node
            .children()
            .iter()
            .enumerate()
            .filter_map(move |(idx, &id)| {
                tree.node_by_id(id)
                    .filter(|c| c.parent == Some((parent_id, idx)))
            })
    }

    pub fn filtered_children<F: Fn(&NodeRef<'_>) -> FilterResult>(
        &self,
        filter: F,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a, F> {
        FilteredChildren::new(*self, filter)
    }

    pub fn following_filtered_siblings<F: Fn(&NodeRef<'_>) -> FilterResult>(
        &self,
        filter: F,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a, F> {
        FilteredSiblings::following(*self, filter)
    }

    pub fn preceding_filtered_siblings<F: Fn(&NodeRef<'_>) -> FilterResult>(
        &self,
        filter: F,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a, F> {
        FilteredSiblings::preceding(*self, filter)
    }

    pub fn relative_index_path(&self, ancestor_id: NodeId) -> Vec<usize> {
        let mut path = Vec::new();
        let mut cur = *self;
        while cur.id != ancestor_id {
            let Some((parent, idx)) = cur.parent_and_index() else {
                break;
            };
            path.push(idx);
            cur = parent;
        }
        path.reverse();
        path
    }

    /// Compares `self` and `other` in document order relative to `ancestor_id`, matching
    /// `self.relative_index_path(ancestor_id).cmp(&other.relative_index_path(ancestor_id))`
    /// without allocating.
    pub fn cmp_relative_order(&self, other: &NodeRef<'_>, ancestor_id: NodeId) -> core::cmp::Ordering {
        use core::cmp::Ordering;
        fn depth_to(mut cur: NodeRef<'_>, ancestor_id: NodeId) -> usize {
            let mut d = 0usize;
            while cur.id != ancestor_id {
                let Some((p, _)) = cur.parent_and_index() else { break };
                d += 1;
                cur = p;
            }
            d
        }
        if self.id == other.id { return Ordering::Equal; }
        if self.id == ancestor_id {
            return if other.parent_and_index().is_some() { Ordering::Less } else { Ordering::Equal };
        }
        if other.id == ancestor_id {
            return if self.parent_and_index().is_some() { Ordering::Greater } else { Ordering::Equal };
        }
        if let (Some((pa, ia)), Some((pb, ib))) = (self.parent, other.parent) && pa == pb {
            return ia.cmp(&ib);
        }
        let (da, db) = (depth_to(*self, ancestor_id), depth_to(*other, ancestor_id));
        let (mut a, mut b) = (*self, *other);
        for _ in db..da { let Some((p, _)) = a.parent_and_index() else { break }; a = p; }
        for _ in da..db { let Some((p, _)) = b.parent_and_index() else { break }; b = p; }
        if a.id == b.id { return da.cmp(&db); }
        let mut top_diff = Ordering::Equal;
        for _ in 0..da.min(db) {
            let (Some((pa, ia)), Some((pb, ib))) = (a.parent_and_index(), b.parent_and_index()) else { break };
            if pa.id == pb.id { return ia.cmp(&ib); }
            let ord = ia.cmp(&ib);
            if ord != Ordering::Equal { top_diff = ord; }
            (a, b) = (pa, pb);
        }
        if top_diff != Ordering::Equal { top_diff } else { da.cmp(&db) }
    }

    #[inline] pub fn direct_transform(&self) -> Affine { self.node.transform().copied().unwrap_or(Affine::IDENTITY) }

    pub fn transform(&self) -> Affine {
        let mut acc = self.direct_transform();
        let mut cur = *self;
        while let Some(parent) = cur.parent() {
            acc = parent.direct_transform() * acc;
            cur = parent;
        }
        acc
    }

    pub(crate) fn relative_transform(&self, stop_at: &NodeRef<'_>) -> Affine {
        let mut acc = self.direct_transform();
        let mut cur = *self;
        while let Some(parent) = cur.parent() {
            if parent.id == stop_at.id {
                break;
            }
            acc = parent.direct_transform() * acc;
            cur = parent;
        }
        acc
    }

    #[inline] pub fn raw_bounds(&self) -> Option<Rect> { self.node.bounds() }

    #[inline]
    pub fn bounding_box(&self) -> Option<Rect> {
        self.raw_bounds()
            .map(|rect| self.transform().transform_rect_bbox(rect))
            .filter(Rect::is_finite)
    }

    pub fn bounding_box_in_coordinate_space(&self, other: &NodeRef<'_>) -> Option<Rect> {
        self.raw_bounds()
            .map(|rect| self.relative_transform(other).transform_rect_bbox(rect))
            .filter(Rect::is_finite)
    }

    #[inline]
    pub(crate) fn hit_test(
        &self,
        point: Point,
        filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<(NodeRef<'a>, Point)> {
        self.hit_test_inner(point, filter)
    }

    #[inline(never)]
    fn hit_test_inner(
        &self,
        point: Point,
        filter: &dyn Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<(NodeRef<'a>, Point)> {
        if !point.is_finite() {
            return None;
        }
        enum Frame<'n> {
            Visit(NodeRef<'n>, Point),
            Test(NodeRef<'n>, Point),
        }
        let mut stack = Vec::with_capacity(self.node.children().len() + 1);
        stack.push(Frame::Visit(*self, point));
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Test(node, pt) => {
                    if node.raw_bounds().is_some_and(|r| r.contains(pt)) {
                        return Some((node, pt));
                    }
                }
                Frame::Visit(node, pt) => {
                    let res = filter(&node);
                    if res == FilterResult::ExcludeSubtree
                        || (node.clips_children()
                            && node.raw_bounds().is_some_and(|r| !r.contains(pt)))
                    {
                        continue;
                    }
                    if res == FilterResult::Include {
                        stack.push(Frame::Test(node, pt));
                    }
                    for (idx, &child_id) in node.node.children().iter().enumerate() {
                        let Some(child) = node.tree.node_by_id(child_id) else {
                            continue;
                        };
                        if child.parent != Some((node.id, idx)) {
                            continue;
                        }
                        let child_pt = child.direct_transform().inverse() * pt;
                        if child_pt.is_finite() {
                            stack.push(Frame::Visit(child, child_pt));
                        }
                    }
                }
            }
        }
        None
    }

    #[inline]
    pub fn node_at_point(
        &self,
        point: Point,
        filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<NodeRef<'a>> {
        self.hit_test_inner(point, filter).map(|(n, _)| n)
    }

    pub(crate) fn fetch_inherited_property<T>(&self, getter: fn(&'a Node) -> Option<T>) -> Option<T> {
        let mut cur = Some(*self);
        while let Some(node) = cur {
            if let Some(val) = getter(node.node) {
                return Some(val);
            }
            cur = node.parent();
        }
        None
    }

    pub(crate) fn fetch_inherited_flag(&self, getter: fn(&'a Node) -> bool) -> bool {
        let mut cur = Some(*self);
        while let Some(node) = cur {
            if getter(node.node) {
                return true;
            }
            cur = node.parent();
        }
        false
    }

    #[inline] pub fn is_hidden(&self) -> bool { self.fetch_inherited_flag(Node::is_hidden) }

    #[inline] pub fn is_ignored(&self) -> bool { crate::filter::common_filter(self) != FilterResult::Include }

    #[inline] pub fn is_disabled(&self) -> bool { self.node.is_disabled() }

    #[inline]
    pub fn is_read_only(&self) -> bool {
        self.node.is_read_only()
            || (!self.is_read_only_supported() && self.should_have_read_only_state_by_default())
    }

    #[inline] pub fn is_required(&self) -> bool { self.node.is_required() }

    #[inline] pub fn is_modal(&self) -> bool { self.node.is_modal() }

    #[inline] pub fn is_dialog(&self) -> bool { matches!(self.role(), Role::AlertDialog | Role::Dialog) }

    pub fn active_dialog(&self) -> Option<NodeRef<'a>> {
        let mut cur = self.tree.focus();
        while let Some(candidate) = cur {
            if candidate.is_dialog() {
                return Some(candidate);
            }
            cur = candidate.parent();
        }
        None
    }

    #[inline] pub fn is_busy(&self) -> bool { self.node.is_busy() }

    #[inline] pub fn is_multiselectable(&self) -> bool { self.node.is_multiselectable() }

    #[inline] pub fn numeric_value_step(&self) -> Option<f64> { self.node.numeric_value_step() }

    #[inline] pub fn has_role_description(&self) -> bool { self.node.role_description().is_some() }

    #[inline] pub fn clips_children(&self) -> bool { self.node.clips_children() }

    #[inline]
    pub fn is_text_input(&self) -> bool {
        matches!(
            self.role(),
            Role::TextInput
                | Role::MultilineTextInput
                | Role::SearchInput
                | Role::DateInput
                | Role::DateTimeInput
                | Role::WeekInput
                | Role::MonthInput
                | Role::TimeInput
                | Role::EmailInput
                | Role::NumberInput
                | Role::PasswordInput
                | Role::PhoneNumberInput
                | Role::UrlInput
                | Role::EditableComboBox
                | Role::SpinButton
        )
    }

    #[inline] pub fn is_multiline(&self) -> bool { self.role() == Role::MultilineTextInput || self.node.is_multiline() }

    #[inline] pub fn is_text_runs_suppressed(&self) -> bool { self.node.is_text_runs_suppressed() }

    #[inline] pub fn is_password_input(&self) -> bool { self.role() == Role::PasswordInput }

    pub fn is_read_only_supported(&self) -> bool {
        self.is_text_input()
            || matches!(
                self.role(),
                Role::CheckBox
                    | Role::ColorWell
                    | Role::ComboBox
                    | Role::Grid
                    | Role::ListBox
                    | Role::MenuItemCheckBox
                    | Role::MenuItemRadio
                    | Role::RadioButton
                    | Role::RadioGroup
                    | Role::Slider
                    | Role::Switch
                    | Role::TreeGrid
            )
    }

    pub fn should_have_read_only_state_by_default(&self) -> bool {
        matches!(
            self.role(),
            Role::Article
                | Role::Definition
                | Role::DescriptionList
                | Role::Document
                | Role::Feed
                | Role::Image
                | Role::List
                | Role::ListItem
                | Role::ProgressIndicator
                | Role::RootWebArea
                | Role::Term
                | Role::Timer
                | Role::Toolbar
                | Role::Tooltip
        )
    }

    #[inline]
    pub fn supports_action(
        &self,
        action: Action,
        _filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> bool {
        self.node.supports_action(action)
    }

    #[inline]
    pub fn is_clickable(&self, filter: &impl Fn(&NodeRef<'_>) -> FilterResult) -> bool {
        self.supports_action(Action::Click, filter)
    }

    #[inline]
    pub fn supports_toggle(&self) -> bool {
        self.toggled().is_some()
    }

    #[inline]
    pub fn supports_expand_collapse(&self) -> bool {
        self.has_popup().is_some()
            || self.node.is_expanded().is_some()
            || matches!(
                self.role(),
                Role::ComboBox | Role::EditableComboBox | Role::TreeItem
            )
    }

    #[inline]
    pub fn is_invocable(&self, filter: &impl Fn(&NodeRef<'_>) -> FilterResult) -> bool {
        self.is_clickable(filter)
            && !self.is_text_input()
            && !matches!(self.role(), Role::Document | Role::RootWebArea | Role::Terminal)
            && !self.supports_toggle()
            && (!self.supports_expand_collapse()
                || matches!(self.role(), Role::Button | Role::DefaultButton))
            && self.is_selected().is_none()
    }

    #[inline]
    pub fn supports_increment(&self, filter: &impl Fn(&NodeRef<'_>) -> FilterResult) -> bool {
        self.supports_action(Action::Increment, filter)
    }

    #[inline]
    pub fn supports_decrement(&self, filter: &impl Fn(&NodeRef<'_>) -> FilterResult) -> bool {
        self.supports_action(Action::Decrement, filter)
    }

    #[inline] pub fn is_selected(&self) -> Option<bool> { self.node.is_selected() }

    #[inline] pub fn is_selectable(&self) -> bool { self.is_selected().is_some() && !self.is_disabled() }

    #[inline]
    pub fn is_item_like(&self) -> bool {
        matches!(
            self.role(),
            Role::Article
                | Role::Comment
                | Role::ListItem
                | Role::MenuItem
                | Role::MenuItemRadio
                | Role::Tab
                | Role::MenuItemCheckBox
                | Role::TreeItem
                | Role::ListBoxOption
                | Role::MenuListOption
                | Role::RadioButton
                | Role::Term
        )
    }

    #[inline]
    pub fn is_container_with_selectable_children(&self) -> bool {
        matches!(
            self.role(),
            Role::ComboBox
                | Role::EditableComboBox
                | Role::Grid
                | Role::ListBox
                | Role::Menu
                | Role::MenuBar
                | Role::RadioGroup
                | Role::TabList
                | Role::Toolbar
                | Role::Tree
                | Role::TreeGrid
        )
    }

    pub fn selection_container(
        &self,
        filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<NodeRef<'a>> {
        self.filtered_parent(&|parent| match filter(parent) {
            FilterResult::Include if parent.is_container_with_selectable_children() => {
                FilterResult::Include
            }
            FilterResult::Include => FilterResult::ExcludeNode,
            other => other,
        })
    }

    pub fn items<F: Fn(&NodeRef<'_>) -> FilterResult>(
        &self,
        filter: F,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a, F> {
        self.filtered_children(move |child| match filter(child) {
            FilterResult::Include if child.is_item_like() => FilterResult::Include,
            FilterResult::Include => FilterResult::ExcludeNode,
            other => other,
        })
    }

    #[inline] pub fn toggled(&self) -> Option<Toggled> { self.node.toggled() }

    #[inline]
    pub fn live(&self) -> Live {
        self.fetch_inherited_property(Node::live).unwrap_or(Live::Off)
    }

    #[inline]
    pub fn orientation(&self) -> Option<Orientation> {
        self.node.orientation().or_else(|| match self.role() {
            Role::ListBox => Some(Orientation::Vertical),
            Role::TabList => Some(Orientation::Horizontal),
            _ => None,
        })
    }

    #[inline] pub fn aria_current(&self) -> Option<AriaCurrent> { self.node.aria_current() }

    #[inline] pub fn has_popup(&self) -> Option<HasPopup> { self.node.has_popup() }

    #[inline] pub fn sort_direction(&self) -> Option<SortDirection> { self.node.sort_direction() }

    #[inline] pub fn level(&self) -> Option<usize> { self.node.level() }

    #[inline] pub fn size_of_set(&self) -> Option<usize> { self.node.size_of_set() }

    pub fn size_of_set_from_container(
        &self,
        filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Option<usize> {
        let mut parent = self.filtered_parent(filter);
        while let Some(node) = parent {
            if let Some(size) = node.size_of_set() {
                return Some(size);
            }
            parent = node.filtered_parent(filter);
        }
        None
    }

    #[inline] pub fn position_in_set(&self) -> Option<usize> { self.node.position_in_set() }

    #[inline] pub fn numeric_value(&self) -> Option<f64> { self.node.numeric_value() }

    #[inline] pub fn min_numeric_value(&self) -> Option<f64> { self.node.min_numeric_value() }

    #[inline] pub fn max_numeric_value(&self) -> Option<f64> { self.node.max_numeric_value() }

    #[inline] pub fn scroll_x(&self) -> Option<f64> { self.node.scroll_x() }

    #[inline] pub fn scroll_x_min(&self) -> Option<f64> { self.node.scroll_x_min() }

    #[inline] pub fn scroll_x_max(&self) -> Option<f64> { self.node.scroll_x_max() }

    #[inline] pub fn scroll_y(&self) -> Option<f64> { self.node.scroll_y() }

    #[inline] pub fn scroll_y_min(&self) -> Option<f64> { self.node.scroll_y_min() }

    #[inline] pub fn scroll_y_max(&self) -> Option<f64> { self.node.scroll_y_max() }

    #[inline] pub fn class_name(&self) -> Option<&'a str> { self.node.class_name() }

    #[inline] pub fn role_description(&self) -> Option<&'a str> { self.node.role_description() }

    #[inline] pub fn author_id(&self) -> Option<&'a str> { self.node.author_id() }

    #[inline]
    pub fn keyboard_shortcut(&self) -> Option<&'a str> {
        self.node.keyboard_shortcut().map(str::trim).filter(|s| !s.is_empty())
    }

    #[inline] pub fn raw_value(&self) -> Option<&'a str> { self.node.value() }

    #[inline]
    pub fn has_value(&self) -> bool {
        self.node.value().is_some() || (self.supports_text_ranges() && !self.is_multiline())
    }

    #[inline] pub fn raw_text_selection(&self) -> Option<&'a TextSelection> { self.node.text_selection() }

    #[inline] pub fn has_text_selection(&self) -> bool { self.node.text_selection().is_some() }

    #[inline] pub fn url(&self) -> Option<&'a str> { self.node.url() }

    #[inline]
    pub fn supports_url(&self) -> bool {
        self.role() == Role::Link && self.url().is_some()
    }

    #[inline] pub fn description(&self) -> Option<String> { self.node.description().map(str::to_owned) }

    fn is_empty_text_input(&self) -> bool {
        let mut runs = self.text_runs();
        if let Some(first) = runs.next() {
            first.node.value().is_none_or(str::is_empty) && runs.next().is_none()
        } else {
            true
        }
    }

    #[inline]
    pub fn placeholder(&self) -> Option<&'a str> {
        self.node
            .placeholder()
            .filter(|_| self.is_text_input() && self.is_empty_text_input())
    }

    #[inline] pub fn label_comes_from_value(&self) -> bool { self.role() == Role::Label }

    pub fn label(&self) -> Option<String> {
        let mut out = String::new();
        self.write_label(&mut out).ok()?.then_some(out)
    }

    /// Alias for [`Self::label`].
    #[inline] pub fn name(&self) -> Option<String> { self.label() }

    fn write_label_direct(&self, out: &mut String) -> bool {
        if let Some(label) = self.node.label() {
            out.push_str(label);
            true
        } else {
            false
        }
    }

    pub fn write_label(&self, out: &mut String) -> Result<bool, fmt::Error> {
        if self.write_label_direct(out) {
            return Ok(true);
        }
        let mut wrote = false;
        let explicit = self.node.labelled_by();
        if !explicit.is_empty() {
            for &id in explicit {
                if let Some(target) = self.tree.node_by_id(id) {
                    wrote |= append_label_part(&target, out, wrote)?;
                }
            }
        } else if matches!(
            self.role(),
            Role::Button
                | Role::CheckBox
                | Role::DefaultButton
                | Role::Link
                | Role::MenuItem
                | Role::MenuItemCheckBox
                | Role::MenuItemRadio
                | Role::RadioButton
        ) {
            for target in self.filtered_children(descendant_label_filter) {
                wrote |= append_label_part(&target, out, wrote)?;
            }
        }
        Ok(wrote)
    }

    pub fn value(&self) -> Option<String> {
        let mut out = String::new();
        self.write_value(&mut out).ok()?.then_some(out)
    }

    #[inline]
    pub fn write_value<W: fmt::Write>(&self, mut writer: W) -> Result<bool, fmt::Error> {
        self.write_value_inner(&mut writer)
    }

    #[inline(never)]
    fn write_value_inner(&self, writer: &mut dyn fmt::Write) -> Result<bool, fmt::Error> {
        if let Some(value) = self.node.value() {
            if self.is_password_input() {
                self.write_password_value(value, writer)?;
            } else {
                writer.write_str(value)?;
            }
            Ok(true)
        } else if self.supports_text_ranges() && !self.is_multiline() {
            self.document_range().write_text(writer)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[inline(never)]
    fn write_password_value(&self, value: &str, writer: &mut dyn fmt::Write) -> fmt::Result {
        let count = if self.supports_text_ranges() {
            if !self.text_runs_need_masking() {
                return writer.write_str(value);
            }
            self.text_runs()
                .map(|n| n.node.character_lengths().len())
                .sum()
        } else {
            if !has_distinct_items(value.chars()) {
                return writer.write_str(value);
            }
            value.chars().count()
        };
        for _ in 0..count {
            writer.write_char(PASSWORD_MASKING_CHARACTER)?;
        }
        Ok(())
    }

    pub fn controls(&self) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let tree = self.tree;
        self.node
            .controls()
            .iter()
            .filter_map(move |&id| tree.node_by_id(id))
    }

    #[cfg(all(target_os = "windows", feature = "windows"))]
    pub(crate) fn labelled_by(&self) -> impl DoubleEndedIterator<Item = NodeRef<'a>> + use<'a> {
        let tree = self.tree;
        self.node
            .labelled_by()
            .iter()
            .filter_map(move |&id| tree.node_by_id(id))
    }
}

fn append_label_part(node: &NodeRef<'_>, out: &mut String, need_space: bool) -> Result<bool, fmt::Error> {
    let start_len = out.len();
    if need_space {
        out.push(' ');
    }
    let content_start = out.len();
    let wrote = if node.label_comes_from_value() {
        node.write_value(&mut *out)?
    } else {
        node.write_label_direct(out)
    };
    if !wrote || out.len() == content_start {
        out.truncate(start_len);
        return Ok(false);
    }
    Ok(true)
}

fn descendant_label_filter(node: &NodeRef<'_>) -> FilterResult {
    match node.role() {
        Role::Label | Role::Image => FilterResult::Include,
        Role::GenericContainer => FilterResult::ExcludeNode,
        _ => FilterResult::ExcludeSubtree,
    }
}

pub(crate) fn has_distinct_items<T: PartialEq>(mut items: impl Iterator<Item = T>) -> bool {
    items
        .next()
        .is_some_and(|first| items.any(|item| item != first))
}

#[cfg(test)]
#[path = "node_ref_tests.rs"]
mod tests;
