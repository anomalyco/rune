//! `PlatformNode` and `PlatformRoot` AT-SPI2 object implementations (non-text interfaces).

use core::hash::{Hash, Hasher};
use std::sync::{Arc, RwLock, RwLockReadGuard, Weak};

use rune_core::fx::FxHashMap;

use crate::filter::{FilterResult, common_filter as filter};
use crate::geometry::Point;
use crate::model::{NodeId, TreeId};
use crate::roles::{Action, ActionData, ActionRequest};
use crate::tree::{A11yTree, NodeRef};

use super::collection::{self, MatchRule, SortOrder, TreeTraversalType};
use super::context::{AdapterContext, AppContext};
use super::hypertext;
use super::table::{self, TableHeaderAxis, cell_row_index, enclosing_table, is_table_role, table_cell_headers};
use super::wire::{
    AtspiAction, AtspiRect, AtspiRole, CacheNode, CoordType, Error, Interface, InterfaceSet, Layer,
    NodeIdOrRoot, RelationType, Result, ScrollType, State, StateSet,
    atspi_scroll_type_to_scroll_hint,
};
use super::wrapper::NodeWrapper;

struct Once<F, T>(Option<F>, Option<T>);
trait TreeContextCb {
    fn call(&mut self, tree: &A11yTree, context: &AdapterContext) -> Result<()>;
}
impl<F: FnOnce(&A11yTree, &AdapterContext) -> Result<T>, T> TreeContextCb for Once<F, T> {
    fn call(&mut self, tree: &A11yTree, context: &AdapterContext) -> Result<()> {
        self.1 = Some(self.0.take().unwrap()(tree, context)?);
        Ok(())
    }
}
trait ResolveCb {
    fn call<'a>(&mut self, node: NodeRef<'a>, tree: &'a A11yTree, context: &AdapterContext) -> Result<()>;
}
impl<F, T> ResolveCb for Once<F, T>
where
    for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
{
    fn call<'a>(&mut self, node: NodeRef<'a>, tree: &'a A11yTree, context: &AdapterContext) -> Result<()> {
        self.1 = Some(self.0.take().unwrap()(node, tree, context)?);
        Ok(())
    }
}
trait ActionCb {
    fn call(&mut self, tree: &A11yTree, context: &AdapterContext, node: NodeId, tree_id: TreeId) -> ActionRequest;
}
impl<F: FnOnce(&A11yTree, &AdapterContext, NodeId, TreeId) -> ActionRequest> ActionCb for Option<F> {
    fn call(&mut self, tree: &A11yTree, context: &AdapterContext, node: NodeId, tree_id: TreeId) -> ActionRequest {
        self.take().unwrap()(tree, context, node, tree_id)
    }
}
trait AppContextCb {
    fn call(&mut self, guard: RwLockReadGuard<'_, AppContext>) -> Result<()>;
}
impl<F, T> AppContextCb for Once<F, T>
where
    for<'a> F: FnOnce(RwLockReadGuard<'a, AppContext>) -> Result<T>,
{
    fn call(&mut self, guard: RwLockReadGuard<'_, AppContext>) -> Result<()> {
        self.1 = Some(self.0.take().unwrap()(guard)?);
        Ok(())
    }
}

fn supports_selection(node: &NodeRef<'_>) -> bool { NodeWrapper(node).supports_selection() }
fn supports_table(node: &NodeRef<'_>) -> bool { is_table_role(node.role()) }
fn supports_hypertext(node: &NodeRef<'_>) -> bool { NodeWrapper(node).supports_hypertext() }
fn supports_collection(node: &NodeRef<'_>) -> bool { NodeWrapper(node).supports_collection() }
fn supports_hyperlink(node: &NodeRef<'_>) -> bool { NodeWrapper(node).supports_hyperlink() }

#[derive(Clone)]
pub(crate) struct PlatformNode {
    context: Weak<AdapterContext>,
    adapter_id: usize,
    id: NodeId,
}

impl PlatformNode {
    pub(crate) fn new(context: &Arc<AdapterContext>, adapter_id: usize, id: NodeId) -> Self {
        Self { context: Arc::downgrade(context), adapter_id, id }
    }

    pub(crate) fn upgrade_context(&self) -> Result<Arc<AdapterContext>> {
        self.context.upgrade().ok_or(Error::Defunct)
    }

    #[inline]
    pub(crate) fn with_tree_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&A11yTree, &AdapterContext) -> Result<T>,
    {
        let mut state = Once(Some(f), None);
        self.with_tree_and_context_inner(&mut state)?;
        Ok(state.1.unwrap())
    }

    #[inline(never)]
    fn with_tree_and_context_inner(&self, cb: &mut dyn TreeContextCb) -> Result<()> {
        let context = self.upgrade_context()?;
        let tree = context.read_tree();
        cb.call(&tree, &context)
    }

    #[inline]
    fn resolve_with_predicate<F, T>(&self, predicate: Option<fn(&NodeRef<'_>) -> bool>, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    {
        let mut state = Once(Some(f), None);
        self.resolve_with_context_if(predicate, &mut state)?;
        Ok(state.1.unwrap())
    }

    #[inline(never)]
    fn resolve_with_context_if(&self, predicate: Option<fn(&NodeRef<'_>) -> bool>, cb: &mut dyn ResolveCb) -> Result<()> {
        let context = self.upgrade_context()?;
        let tree = context.read_tree();
        let tree_ref: &A11yTree = &tree;
        let node = tree_ref.node_by_id(self.id).ok_or(Error::Defunct)?;
        if predicate.is_some_and(|pred| !pred(&node)) {
            return Err(Error::UnsupportedInterface);
        }
        cb.call(node, tree_ref, &context)
    }

    #[inline]
    pub(crate) fn resolve_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    { self.resolve_with_predicate(None, f) }

    #[inline]
    pub(crate) fn resolve<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    { self.resolve_with_predicate(None, |node, _, _| f(node)) }

    #[inline]
    fn resolve_for_selection_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_selection), f) }

    #[inline]
    fn resolve_for_selection<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_selection), |node, _, _| f(node)) }

    #[inline]
    fn do_action_internal<F>(&self, target: NodeId, f: F) -> Result<()>
    where
        F: FnOnce(&A11yTree, &AdapterContext, NodeId, TreeId) -> ActionRequest,
    { self.do_action_inner(target, &mut Some(f)) }

    #[inline(never)]
    fn do_action_inner(&self, target: NodeId, cb: &mut dyn ActionCb) -> Result<()> {
        let context = self.upgrade_context()?;
        let tree = context.read_tree();
        let (target_node, target_tree) = tree.locate_node(target).ok_or(Error::Defunct)?;
        let request = cb.call(&tree, &context, target_node, target_tree);
        drop(tree);
        context.do_action(request);
        Ok(())
    }

    pub(crate) fn adapter_id(&self) -> usize { self.adapter_id }
    pub(crate) fn id(&self) -> NodeId { self.id }
    pub(crate) fn name(&self) -> Result<String> { self.resolve(|n| Ok(NodeWrapper(&n).name().unwrap_or_default())) }
    pub(crate) fn description(&self) -> Result<String> { self.resolve(|n| Ok(NodeWrapper(&n).description().unwrap_or_default())) }
    pub(crate) fn accessible_id(&self) -> Result<String> { self.resolve(|n| Ok(n.author_id().unwrap_or_default().to_string())) }
    pub(crate) fn locale(&self) -> Result<String> { self.resolve(|n| Ok(n.language().unwrap_or_default().to_string())) }
    pub(crate) fn role(&self) -> Result<AtspiRole> { self.resolve(|n| Ok(NodeWrapper(&n).role())) }
    pub(crate) fn localized_role_name(&self) -> Result<String> { self.resolve(|n| Ok(n.role_description().unwrap_or_default().to_string())) }
    pub(crate) fn attributes(&self) -> Result<FxHashMap<&'static str, String>> { self.resolve(|n| Ok(NodeWrapper(&n).attributes())) }
    pub(crate) fn document_attributes(&self) -> Result<FxHashMap<&'static str, String>> { self.resolve(|n| Ok(NodeWrapper(&n).document_attributes())) }
    pub(crate) fn document_attribute_value(&self, name: &str) -> Result<String> {
        self.resolve(|n| Ok(NodeWrapper(&n).document_attribute_value(name).unwrap_or_default()))
    }
    #[cfg(test)] pub(crate) fn supports_editable_text(&self) -> Result<bool> { self.resolve(|n| Ok(NodeWrapper(&n).supports_editable_text())) }
    #[cfg(test)] pub(crate) fn supports_text(&self) -> Result<bool> { self.resolve(|n| Ok(NodeWrapper(&n).supports_text())) }
    pub(crate) fn interfaces(&self) -> Result<InterfaceSet> { self.resolve(|n| Ok(NodeWrapper(&n).interfaces())) }
    pub(crate) fn n_actions(&self) -> Result<i32> { self.resolve(|n| Ok(NodeWrapper(&n).n_actions())) }
    pub(crate) fn action_name(&self, index: i32) -> Result<String> { self.resolve(|n| Ok(NodeWrapper(&n).get_action_name(index))) }
    pub(crate) fn action_key_binding(&self, index: i32) -> Result<String> { self.resolve(|n| Ok(NodeWrapper(&n).get_action_key_binding(index))) }

    pub(crate) fn parent(&self) -> Result<NodeIdOrRoot> {
        self.resolve(|node| {
            Ok(node.filtered_parent(&filter).map_or(NodeIdOrRoot::Root, |p| NodeIdOrRoot::Node(p.id())))
        })
    }

    pub(crate) fn child_count(&self) -> Result<i32> {
        self.resolve(|node| i32::try_from(node.filtered_children(&filter).count()).map_err(|_| Error::TooManyChildren))
    }

    pub(crate) fn table_cell_position(&self) -> Result<(i32, i32)> {
        self.resolve(|node| {
            let to_i32 = |v: Option<usize>| i32::try_from(v.unwrap_or(0)).unwrap_or(i32::MAX);
            Ok((to_i32(cell_row_index(&node)), to_i32(node.data().column_index())))
        })
    }

    pub(crate) fn table_cell_span(&self) -> Result<(i32, i32)> {
        self.resolve(|node| {
            let d = node.data();
            let to_i32 = |v: Option<usize>| i32::try_from(v.unwrap_or(1).max(1)).unwrap_or(i32::MAX);
            Ok((to_i32(d.row_span()), to_i32(d.column_span())))
        })
    }

    pub(crate) fn table_cell_table(&self) -> Result<Option<NodeId>> {
        self.resolve(|node| Ok(enclosing_table(&node).map(|t| t.id())))
    }

    pub(crate) fn table_cell_column_header_cells(&self) -> Result<Vec<NodeId>> {
        self.resolve(|node| Ok(table_cell_headers(&node, TableHeaderAxis::Column)))
    }

    pub(crate) fn table_cell_row_header_cells(&self) -> Result<Vec<NodeId>> {
        self.resolve(|node| Ok(table_cell_headers(&node, TableHeaderAxis::Row)))
    }

    #[inline]
    fn resolve_for_table_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_table), f) }

    #[inline]
    fn resolve_for_table<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_table), |node, _, _| f(node)) }

    pub(crate) fn table_n_rows(&self) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_dimensions(n).0)) }
    pub(crate) fn table_n_columns(&self) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_dimensions(n).1)) }
    pub(crate) fn table_caption(&self) -> Result<Option<NodeId>> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_caption(n, t))) }
    pub(crate) fn table_summary(&self) -> Result<Option<NodeId>> { self.resolve_for_table(|_| Ok(None)) }
    pub(crate) fn table_accessible_at(&self, row: i32, col: i32) -> Result<Option<NodeId>> { self.resolve_for_table(|n| Ok(table::table_accessible_at(n, row, col))) }
    pub(crate) fn table_index_at(&self, row: i32, col: i32) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_index_at(n, row, col))) }
    pub(crate) fn table_row_at_index(&self, index: i32) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_row_at_index(n, index))) }
    pub(crate) fn table_column_at_index(&self, index: i32) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_column_at_index(n, index))) }
    pub(crate) fn table_row_description(&self, row: i32) -> Result<String> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_row_description(n, t, row))) }
    pub(crate) fn table_column_description(&self, col: i32) -> Result<String> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_column_description(n, t, col))) }
    pub(crate) fn table_row_extent_at(&self, row: i32, col: i32) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_row_extent_at(n, row, col))) }
    pub(crate) fn table_column_extent_at(&self, row: i32, col: i32) -> Result<i32> { self.resolve_for_table(|n| Ok(table::table_column_extent_at(n, row, col))) }
    pub(crate) fn table_row_header(&self, row: i32) -> Result<Option<NodeId>> { self.resolve_for_table(|n| Ok(table::table_row_header(n, row))) }
    pub(crate) fn table_column_header(&self, col: i32) -> Result<Option<NodeId>> { self.resolve_for_table(|n| Ok(table::table_column_header(n, col))) }
    pub(crate) fn table_selected_rows(&self) -> Result<Vec<i32>> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_selected_rows(n, t))) }
    pub(crate) fn table_n_selected_rows(&self) -> Result<i32> { self.table_selected_rows().map(|r| i32::try_from(r.len()).unwrap_or(i32::MAX)) }
    pub(crate) fn table_selected_columns(&self) -> Result<Vec<i32>> { self.resolve_for_table(|_| Ok(Vec::new())) }
    pub(crate) fn table_n_selected_columns(&self) -> Result<i32> { self.resolve_for_table(|_| Ok(0)) }
    pub(crate) fn table_is_row_selected(&self, row: i32) -> Result<bool> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_is_row_selected(n, t, row))) }
    pub(crate) fn table_is_column_selected(&self, _col: i32) -> Result<bool> { self.resolve_for_table(|_| Ok(false)) }
    pub(crate) fn table_is_selected(&self, row: i32, col: i32) -> Result<bool> { self.resolve_for_table_with_context(|n, t, _| Ok(table::table_is_selected(n, t, row, col))) }
    pub(crate) fn table_add_row_selection(&self, row: i32) -> Result<bool> { self.set_table_row_selected(row, true) }
    pub(crate) fn table_remove_row_selection(&self, row: i32) -> Result<bool> { self.set_table_row_selected(row, false) }
    pub(crate) fn table_add_column_selection(&self, _col: i32) -> Result<bool> { self.resolve_for_table(|_| Ok(false)) }
    pub(crate) fn table_remove_column_selection(&self, _col: i32) -> Result<bool> { self.resolve_for_table(|_| Ok(false)) }
    pub(crate) fn table_row_column_extents_at_index(&self, index: i32) -> Result<(bool, i32, i32, i32, i32, bool)> {
        self.resolve_for_table_with_context(|n, t, _| Ok(table::table_row_column_extents_at_index(n, t, index)))
    }

    fn set_table_row_selected(&self, row: i32, want: bool) -> Result<bool> {
        self.resolve_for_table_with_context(|node, tree, context| {
            let Some(row_id) = table::table_row_node(node, row) else { return Ok(false); };
            let Some(row_node) = tree.node_by_id(row_id) else { return Ok(false); };
            if row_node.is_selected() == Some(want) {
                Ok(true)
            } else if row_node.is_selectable() && row_node.is_clickable(&filter) {
                let (target_node, target_tree) = tree.locate_node(row_id).ok_or(Error::Defunct)?;
                context.do_action(ActionRequest { action: Action::Click, target_tree, target_node, data: None });
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub(crate) fn child_at_index(&self, index: usize) -> Result<Option<NodeId>> {
        self.resolve(|node| Ok(node.filtered_children(&filter).nth(index).map(|c| c.id())))
    }

    pub(crate) fn map_children<T, I>(&self, f: impl Fn(NodeId) -> I) -> Result<T>
    where
        T: FromIterator<I>,
    {
        self.resolve(|node| Ok(node.filtered_children(&filter).map(|c| f(c.id())).collect()))
    }

    pub(crate) fn index_in_parent(&self) -> Result<i32> {
        self.resolve_with_context(|node, _, context| {
            if node.filtered_parent(&filter).is_some() {
                i32::try_from(node.preceding_filtered_siblings(&filter).count()).map_err(|_| Error::IndexOutOfRange)
            } else {
                let idx = context.read_app_context().adapter_index(self.adapter_id).map_err(|_| Error::Defunct)?;
                i32::try_from(idx).map_err(|_| Error::IndexOutOfRange)
            }
        })
    }

    pub(crate) fn cache_node(&self) -> Result<CacheNode> {
        self.resolve_with_context(|node, tree, context| {
            let index_in_parent = if node.filtered_parent(&filter).is_some() {
                i32::try_from(node.preceding_filtered_siblings(&filter).count()).map_err(|_| Error::IndexOutOfRange)?
            } else {
                let idx = context.read_app_context().adapter_index(self.adapter_id).map_err(|_| Error::Defunct)?;
                i32::try_from(idx).map_err(|_| Error::IndexOutOfRange)?
            };
            let child_count = i32::try_from(node.filtered_children(&filter).count()).map_err(|_| Error::TooManyChildren)?;
            Ok(NodeWrapper(&node).cache_node(self.adapter_id, index_in_parent, child_count, tree.focus().is_some()))
        })
    }

    pub(crate) fn relation_set<T>(&self, f: impl Fn(NodeId) -> T) -> Result<FxHashMap<RelationType, Vec<T>>> {
        self.resolve(|node| {
            let mut relations = FxHashMap::default();
            let controls: Vec<_> = node
                .controls()
                .filter(|c| filter(c) == FilterResult::Include)
                .map(|c| f(c.id()))
                .collect();
            if !controls.is_empty() {
                relations.insert(RelationType::ControllerFor, controls);
            }
            Ok(relations)
        })
    }

    pub(crate) fn state(&self) -> StateSet {
        self.resolve_with_context(|node, tree, _| Ok(NodeWrapper(&node).state(tree.focus().is_some())))
            .unwrap_or_else(|_| State::Defunct.into())
    }

    pub(crate) fn actions(&self) -> Result<Vec<AtspiAction>> {
        self.resolve(|node| {
            let wrapper = NodeWrapper(&node);
            let n = wrapper.n_actions().max(0) as usize;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(AtspiAction {
                    localized_name: wrapper.get_action_name(i as i32),
                    description: String::new(),
                    key_binding: wrapper.get_action_key_binding(i as i32),
                });
            }
            Ok(out)
        })
    }

    pub(crate) fn do_action(&self, index: i32) -> Result<bool> {
        if index < 0 { return Ok(false); }
        let context = self.upgrade_context()?;
        let tree = context.read_tree();
        let node = tree.node_by_id(self.id).ok_or(Error::Defunct)?;
        let clickable = node.is_clickable(&filter);
        let request = if clickable && index == 0 {
            let (target_node, target_tree) = tree.locate_node(self.id).ok_or(Error::Defunct)?;
            ActionRequest { action: Action::Click, target_tree, target_node, data: None }
        } else if node.supports_action(Action::CustomAction, &filter) {
            let custom_idx = (index - i32::from(clickable)) as usize;
            let Some(ca) = node.data().custom_actions().get(custom_idx) else { return Ok(false); };
            let (target_node, target_tree) = tree.locate_node(self.id).ok_or(Error::Defunct)?;
            ActionRequest { action: Action::CustomAction, target_tree, target_node, data: Some(ActionData::CustomAction(ca.id)) }
        } else {
            return Ok(false);
        };
        drop(tree);
        context.do_action(request);
        Ok(true)
    }

    pub(crate) fn contains(&self, x: i32, y: i32, coord_type: CoordType) -> Result<bool> {
        self.resolve_with_context(|node, _, context| {
            let wb = context.read_root_window_bounds();
            Ok(NodeWrapper(&node)
                .extents(&wb, coord_type)
                .is_some_and(|e| e.contains(Point::new(f64::from(x), f64::from(y)))))
        })
    }

    pub(crate) fn accessible_at_point(&self, x: i32, y: i32, coord_type: CoordType) -> Result<Option<NodeId>> {
        self.resolve_with_context(|node, _, context| {
            let wb = context.read_root_window_bounds();
            let pt = wb.atspi_point_to_tree_point(Point::new(f64::from(x), f64::from(y)), Some(node), coord_type);
            let pt = node.transform().inverse() * pt;
            Ok(node.node_at_point(pt, &filter).map(|hit| hit.id()))
        })
    }

    pub(crate) fn extents(&self, coord_type: CoordType) -> Result<AtspiRect> {
        self.resolve_with_context(|node, _, context| {
            let wb = context.read_root_window_bounds();
            Ok(NodeWrapper(&node).extents(&wb, coord_type).map_or(AtspiRect::INVALID, AtspiRect::from))
        })
    }

    pub(crate) fn layer(&self) -> Result<Layer> {
        self.resolve(|node| Ok(if NodeWrapper(&node).role() == AtspiRole::Window { Layer::Window } else { Layer::Widget }))
    }

    pub(crate) fn grab_focus(&self) -> Result<bool> {
        self.do_action_internal(self.id, |_, _, target_node, target_tree| {
            ActionRequest { action: Action::Focus, target_tree, target_node, data: None }
        })?;
        Ok(true)
    }

    pub(crate) fn scroll_to(&self, scroll_type: ScrollType) -> Result<bool> {
        self.do_action_internal(self.id, |_, _, target_node, target_tree| ActionRequest {
            action: Action::ScrollIntoView,
            target_tree,
            target_node,
            data: atspi_scroll_type_to_scroll_hint(scroll_type).map(ActionData::ScrollHint),
        })?;
        Ok(true)
    }

    pub(crate) fn scroll_to_point(&self, coord_type: CoordType, x: i32, y: i32) -> Result<bool> {
        self.resolve_with_context(|node, tree, context| {
            let wb = context.read_root_window_bounds();
            let pt = wb.atspi_point_to_tree_point(Point::new(f64::from(x), f64::from(y)), node.filtered_parent(&filter), coord_type);
            let (target_node, target_tree) = tree.locate_node(self.id).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest { action: Action::ScrollToPoint, target_tree, target_node, data: Some(ActionData::ScrollToPoint(pt)) });
            Ok(true)
        })
    }

    pub(crate) fn set_text_contents(&self, value: &str) -> Result<bool> {
        self.resolve_with_context(|node, tree, context| {
            if node.is_disabled() || node.is_read_only() { return Ok(false); }
            let (target_node, target_tree) = tree.locate_node(self.id).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest { action: Action::SetValue, target_tree, target_node, data: Some(ActionData::Value(value.into())) });
            Ok(true)
        })
    }

    #[inline]
    fn resolve_for_hypertext<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_hypertext), |node, _, _| f(node)) }

    pub(crate) fn hypertext_n_links(&self) -> Result<i32> {
        self.resolve_for_hypertext(|n| Ok(hypertext::n_links(n)))
    }
    pub(crate) fn hypertext_link(&self, index: i32) -> Result<Option<NodeId>> {
        self.resolve_for_hypertext(|n| Ok(hypertext::link_at(n, index)))
    }
    pub(crate) fn hypertext_link_index(&self, character_offset: i32) -> Result<i32> {
        self.resolve_for_hypertext(|n| Ok(hypertext::link_index_at(n, character_offset)))
    }

    #[inline]
    fn resolve_for_collection<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_collection), |node, tree, _| f(node, tree)) }

    pub(crate) fn collection_version(&self) -> Result<u32> {
        self.resolve_for_collection(|_, _| Ok(collection::COLLECTION_VERSION))
    }

    pub(crate) fn collection_matches(
        &self,
        rule: &MatchRule,
        sortby: SortOrder,
        count: i32,
        traverse: bool,
    ) -> Result<Vec<NodeId>> {
        self.resolve_for_collection(|node, tree| {
            Ok(collection::get_matches(
                node,
                tree.focus().is_some(),
                rule,
                sortby,
                count,
                traverse,
            ))
        })
    }

    pub(crate) fn collection_matches_from(
        &self,
        current: NodeId,
        rule: &MatchRule,
        sortby: SortOrder,
        tree_limit: TreeTraversalType,
        count: i32,
        traverse: bool,
    ) -> Result<Option<Vec<NodeId>>> {
        self.resolve_for_collection(|node, tree| {
            let Some(cur) = tree.node_by_id(current) else {
                return Ok(None);
            };
            Ok(Some(collection::get_matches_from(
                node,
                cur,
                tree.focus().is_some(),
                rule,
                sortby,
                tree_limit,
                count,
                traverse,
            )))
        })
    }

    pub(crate) fn collection_matches_to(
        &self,
        current: NodeId,
        rule: &MatchRule,
        sortby: SortOrder,
        tree_limit: TreeTraversalType,
        limit_scope: bool,
        count: i32,
        traverse: bool,
    ) -> Result<Option<Vec<NodeId>>> {
        self.resolve_for_collection(|node, tree| {
            let Some(cur) = tree.node_by_id(current) else {
                return Ok(None);
            };
            Ok(Some(collection::get_matches_to(
                node,
                cur,
                tree.focus().is_some(),
                rule,
                sortby,
                tree_limit,
                limit_scope,
                count,
                traverse,
            )))
        })
    }

    pub(crate) fn collection_active_descendant(&self) -> Result<Option<NodeId>> {
        self.resolve_for_collection(|node, tree| Ok(collection::active_descendant(node, tree)))
    }

    #[inline]
    fn resolve_for_hyperlink<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    { self.resolve_with_predicate(Some(supports_hyperlink), |node, _, _| f(node)) }

    pub(crate) fn n_anchors(&self) -> Result<i16> {
        self.resolve_for_hyperlink(|_| Ok(1))
    }
    pub(crate) fn hyperlink_start_index(&self) -> Result<i32> {
        self.resolve_for_hyperlink(|n| Ok(hypertext::hyperlink_span(n).map_or(-1, |(s, _)| s)))
    }
    pub(crate) fn hyperlink_end_index(&self) -> Result<i32> {
        self.resolve_for_hyperlink(|n| Ok(hypertext::hyperlink_span(n).map_or(-1, |(_, e)| e)))
    }
    pub(crate) fn hyperlink_object(&self, index: i32) -> Result<Option<NodeId>> {
        self.resolve_for_hyperlink(|_| Ok((index == 0).then_some(self.id)))
    }
    pub(crate) fn uri(&self, index: i32) -> Result<String> {
        self.resolve_for_hyperlink(|n| {
            Ok(if index == 0 {
                n.url().map(str::to_string).unwrap_or_default()
            } else {
                String::new()
            })
        })
    }
    pub(crate) fn hyperlink_is_valid(&self) -> Result<bool> {
        self.resolve_for_hyperlink(|n| Ok(n.url().is_some() || n.is_clickable(&filter)))
    }

    pub(crate) fn image_description(&self) -> Result<String> { self.description() }
    pub(crate) fn image_extents(&self, coord_type: CoordType) -> Result<AtspiRect> { self.extents(coord_type) }
    pub(crate) fn image_position(&self, coord_type: CoordType) -> Result<(i32, i32)> { let e = self.image_extents(coord_type)?; Ok((e.x, e.y)) }
    pub(crate) fn image_size(&self) -> Result<(i32, i32)> { let e = self.image_extents(CoordType::Window)?; Ok((e.width, e.height)) }

    pub(crate) fn n_selected_children(&self) -> Result<i32> {
        self.resolve_for_selection(|node| {
            i32::try_from(node.items(filter).filter(|i| i.is_selected() == Some(true)).count()).map_err(|_| Error::TooManyChildren)
        })
    }

    pub(crate) fn selected_child(&self, idx: usize) -> Result<Option<NodeId>> {
        self.resolve_for_selection(|node| Ok(node.items(filter).filter(|i| i.is_selected() == Some(true)).nth(idx).map(|i| i.id())))
    }

    pub(crate) fn select_child(&self, child_index: usize) -> Result<bool> {
        self.resolve_for_selection_with_context(|node, tree, context| {
            let Some(child) = node.filtered_children(filter).nth(child_index) else { return Ok(false); };
            if child.is_selected() == Some(true) {
                Ok(true)
            } else if child.is_selectable() && child.is_clickable(&filter) {
                let (target_node, target_tree) = tree.locate_node(child.id()).ok_or(Error::Defunct)?;
                context.do_action(ActionRequest { action: Action::Click, target_tree, target_node, data: None });
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub(crate) fn deselect_selected_child(&self, selected_child_index: usize) -> Result<bool> {
        self.resolve_for_selection_with_context(|node, tree, context| {
            let Some(child) = node.items(filter).filter(|c| c.is_selected() == Some(true)).nth(selected_child_index) else { return Ok(false); };
            if child.is_clickable(&filter) {
                let (target_node, target_tree) = tree.locate_node(child.id()).ok_or(Error::Defunct)?;
                context.do_action(ActionRequest { action: Action::Click, target_tree, target_node, data: None });
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub(crate) fn is_child_selected(&self, child_index: usize) -> Result<bool> {
        self.resolve_for_selection(|node| {
            Ok(node.filtered_children(filter).nth(child_index).is_some_and(|c| c.is_item_like() && c.is_selected() == Some(true)))
        })
    }

    pub(crate) fn select_all(&self) -> Result<bool> { Ok(false) }
    pub(crate) fn clear_selection(&self) -> Result<bool> { Ok(false) }

    pub(crate) fn deselect_child(&self, child_index: usize) -> Result<bool> {
        self.resolve_for_selection_with_context(|node, tree, context| {
            let Some(child) = node.filtered_children(filter).nth(child_index) else { return Ok(false); };
            if child.is_selected() == Some(false) {
                Ok(true)
            } else if child.is_selectable() && child.is_clickable(&filter) {
                let (target_node, target_tree) = tree.locate_node(child.id()).ok_or(Error::Defunct)?;
                context.do_action(ActionRequest { action: Action::Click, target_tree, target_node, data: None });
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub(crate) fn minimum_value(&self) -> Result<f64> { self.resolve(|n| Ok(n.min_numeric_value().filter(|v| v.is_finite()).unwrap_or(f64::MIN))) }
    pub(crate) fn maximum_value(&self) -> Result<f64> { self.resolve(|n| Ok(n.max_numeric_value().filter(|v| v.is_finite()).unwrap_or(f64::MAX))) }
    pub(crate) fn minimum_increment(&self) -> Result<f64> { self.resolve(|n| Ok(n.numeric_value_step().filter(|v| v.is_finite()).unwrap_or(0.0))) }
    pub(crate) fn current_value(&self) -> Result<f64> { self.resolve(|n| Ok(NodeWrapper(&n).current_value().unwrap_or(0.0))) }
    pub(crate) fn value_text(&self) -> Result<String> { self.resolve(|n| Ok(NodeWrapper(&n).value_text().unwrap_or_default().to_string())) }
    pub(crate) fn set_current_value(&self, value: f64) -> Result<()> {
        let context = self.upgrade_context()?;
        let tree = context.read_tree();
        let node = tree.node_by_id(self.id).ok_or(Error::Defunct)?;
        if !NodeWrapper(&node).supports_value() {
            return Err(Error::UnsupportedInterface);
        }
        if !value.is_finite() || node.is_disabled() || node.is_read_only() {
            return Ok(());
        }
        let (target_node, target_tree) = tree.locate_node(self.id).ok_or(Error::Defunct)?;
        drop(tree);
        context.do_action(ActionRequest {
            action: Action::SetValue,
            target_tree,
            target_node,
            data: Some(ActionData::NumericValue(value)),
        });
        Ok(())
    }
}

impl PartialEq for PlatformNode {
    fn eq(&self, other: &Self) -> bool { self.adapter_id == other.adapter_id && self.id == other.id }
}
impl Eq for PlatformNode {}
impl Hash for PlatformNode {
    fn hash<H: Hasher>(&self, state: &mut H) { self.adapter_id.hash(state); self.id.hash(state); }
}

#[derive(Clone)]
pub(crate) struct PlatformRoot {
    app_context: Weak<RwLock<AppContext>>,
}

impl PlatformRoot {
    pub(crate) fn new(app_context: &Arc<RwLock<AppContext>>) -> Self {
        Self { app_context: Arc::downgrade(app_context) }
    }

    #[inline]
    fn resolve_app_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(RwLockReadGuard<'a, AppContext>) -> Result<T>,
    {
        let mut state = Once(Some(f), None);
        self.resolve_app_context_inner(&mut state)?;
        Ok(state.1.unwrap())
    }

    #[inline(never)]
    fn resolve_app_context_inner(&self, cb: &mut dyn AppContextCb) -> Result<()> {
        let app_context = self.app_context.upgrade().ok_or(Error::Defunct)?;
        let guard = app_context.read().unwrap();
        cb.call(guard)
    }

    pub(crate) fn name(&self) -> Result<String> { self.resolve_app_context(|c| Ok(c.name.clone().unwrap_or_default())) }
    pub(crate) fn description(&self) -> Result<String> { Ok(String::new()) }
    pub(crate) fn child_count(&self) -> Result<i32> {
        self.resolve_app_context(|c| i32::try_from(c.adapters.len()).map_err(|_| Error::TooManyChildren))
    }
    pub(crate) fn interfaces(&self) -> InterfaceSet { InterfaceSet::new(Interface::Accessible) | InterfaceSet::new(Interface::Application) }
    pub(crate) fn role(&self) -> AtspiRole { AtspiRole::Application }
    pub(crate) fn index_in_parent(&self) -> i32 { -1 }
    pub(crate) fn state(&self) -> StateSet { StateSet::empty() }
    pub(crate) fn toolkit_name(&self) -> Result<String> { self.resolve_app_context(|c| Ok(c.toolkit_name.unwrap_or_default().to_owned())) }
    pub(crate) fn toolkit_version(&self) -> Result<String> { self.resolve_app_context(|c| Ok(c.toolkit_version.unwrap_or_default().to_owned())) }
    pub(crate) fn id(&self) -> Result<i32> { self.resolve_app_context(|c| Ok(c.id.unwrap_or(-1))) }

    pub(crate) fn set_id(&self, id: i32) -> Result<()> {
        let app_context = self.app_context.upgrade().ok_or(Error::Defunct)?;
        app_context.write().unwrap().id = Some(id);
        Ok(())
    }

    pub(crate) fn child_id_at_index(&self, index: usize) -> Result<Option<(usize, NodeId)>> {
        self.resolve_app_context(|c| Ok(c.adapters.get(index).map(|(id, ctx)| (*id, ctx.read_tree().root_id()))))
    }

    pub(crate) fn map_child_ids<T, I>(&self, f: impl Fn((usize, NodeId)) -> I) -> Result<T>
    where
        T: FromIterator<I>,
    {
        self.resolve_app_context(|c| Ok(c.adapters.iter().map(|(id, ctx)| f((*id, ctx.read_tree().root_id()))).collect()))
    }

    pub(crate) fn map_descendant_cache_nodes<T, I>(&self, f: impl Fn(CacheNode) -> I) -> Result<T>
    where
        T: FromIterator<I>,
    {
        fn collect<I>(
            node: NodeRef<'_>,
            index_in_parent: i32,
            adapter_id: usize,
            window_focused: bool,
            f: &impl Fn(CacheNode) -> I,
            out: &mut Vec<Result<I>>,
        ) {
            let children: Vec<_> = node.filtered_children(&filter).collect();
            let Ok(child_count) = i32::try_from(children.len()) else { out.push(Err(Error::TooManyChildren)); return; };
            out.push(Ok(f(NodeWrapper(&node).cache_node(adapter_id, index_in_parent, child_count, window_focused))));
            for (i, child) in children.into_iter().enumerate() {
                let Ok(idx) = i32::try_from(i) else { out.push(Err(Error::IndexOutOfRange)); return; };
                collect(child, idx, adapter_id, window_focused, f, out);
            }
        }
        self.resolve_app_context(|context| {
            let mut results = Vec::new();
            for (slot, (adapter_id, ctx)) in context.adapters.iter().enumerate() {
                let tree = ctx.read_tree();
                let idx = i32::try_from(slot).map_err(|_| Error::IndexOutOfRange)?;
                collect(tree.root(), idx, *adapter_id, tree.focus().is_some(), &f, &mut results);
            }
            results.into_iter().collect()
        })
    }
}

impl PartialEq for PlatformRoot {
    fn eq(&self, other: &Self) -> bool { self.app_context.ptr_eq(&other.app_context) }
}
impl Hash for PlatformRoot {
    fn hash<H: Hasher>(&self, state: &mut H) { self.app_context.as_ptr().hash(state); }
}
