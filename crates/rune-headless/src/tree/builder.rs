//! Hierarchical drag-and-drop drop-target helpers and a type-erased virtualized [`Tree`] builder
//! over [`TreeState`], [`aria_tree`], [`aria_tree_item`], and [`rune::El::virtual_rows_erased`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    El, GrowthSpec, KeyHandler, ScrollSpec, StateAccess, StateRef, Tx, TxHandler, col, el,
};

use crate::{Lens, StrHandler, pin_lens};

use super::{TreeItemAria, TreeKey, TreeRow, TreeState, aria_tree};

/// Default fraction of a branch row's height at the top and bottom edges that maps to
/// [`TreeDropPosition::Before`] / [`TreeDropPosition::After`] instead of [`TreeDropPosition::Into`].
pub const DEFAULT_TREE_DROP_EDGE_FRACTION: f32 = 0.25;

/// Where a dragged tree node will land relative to a target row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TreeDropPosition {
    /// Insert immediately before the target node under the same parent.
    Before,
    /// Reparent inside the target branch node.
    Into,
    /// Insert immediately after the target node under the same parent.
    After,
}

/// Resolved hierarchical drag-and-drop target for a tree row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TreeDropTarget {
    /// Identifier of the hovered target node.
    pub target_id: String,
    /// Placement relative to `target_id`.
    pub position: TreeDropPosition,
    /// 0-based depth of the target row (callers placing a guide inside a branch use `target_depth + 1`).
    pub target_depth: u32,
}

/// Resolves whether `pointer_y` over row `[row_top, row_top + row_height]` targets `Before`,
/// `Into` (for branches only), or `After`.
///
/// `edge_fraction` is clamped to `0.0..=0.5`. Leaf nodes always split evenly at the midpoint.
#[inline]
pub fn resolve_tree_drop(
    target_id: impl Into<String>,
    target_depth: u32,
    is_branch: bool,
    pointer_y: f32,
    row_top: f32,
    row_height: f32,
    edge_fraction: f32,
) -> TreeDropTarget {
    resolve_tree_drop_inner(
        target_id.into(),
        target_depth,
        is_branch,
        pointer_y,
        row_top,
        row_height,
        edge_fraction,
    )
}

fn resolve_tree_drop_inner(
    id: String,
    target_depth: u32,
    is_branch: bool,
    pointer_y: f32,
    row_top: f32,
    row_height: f32,
    edge_fraction: f32,
) -> TreeDropTarget {
    let h = if row_height.is_finite() { row_height.max(0.0) } else { 0.0 };
    if h <= 0.0 || !pointer_y.is_finite() || !row_top.is_finite() {
        return TreeDropTarget {
            target_id: id,
            position: TreeDropPosition::Before,
            target_depth,
        };
    }
    let ratio = ((pointer_y - row_top) / h).clamp(0.0, 1.0);
    let position = if is_branch {
        let edge = if edge_fraction.is_finite() {
            edge_fraction.clamp(0.0, 0.5)
        } else {
            DEFAULT_TREE_DROP_EDGE_FRACTION
        };
        if ratio < edge {
            TreeDropPosition::Before
        } else if ratio > 1.0 - edge {
            TreeDropPosition::After
        } else {
            TreeDropPosition::Into
        }
    } else if ratio < 0.5 {
        TreeDropPosition::Before
    } else {
        TreeDropPosition::After
    };
    TreeDropTarget { target_id: id, position, target_depth }
}

/// Returns `true` when dropping `dragged_id` onto/beside `target_id` is valid (both exist, are
/// distinct, and `target_id` is not inside `dragged_id`'s subtree, preventing cycles).
pub fn can_drop_tree_node(state: &TreeState, dragged_id: &str, target_id: &str) -> bool {
    if dragged_id == target_id || !state.contains(dragged_id) || !state.contains(target_id) {
        return false;
    }
    !state.is_descendant(dragged_id, target_id)
}

/// Translates a [`TreeDropTarget`] into `(new_parent_id, insertion_index)` within that parent's
/// current child list (pre-removal of the dragged node).
///
/// Returns `None` if `target.target_id` does not exist in `state`, or if `position == Into` on a
/// non-branch leaf node.
pub fn resolve_tree_reparent(
    state: &TreeState,
    target: &TreeDropTarget,
) -> Option<(Option<String>, usize)> {
    if !state.contains(&target.target_id) {
        return None;
    }
    match target.position {
        TreeDropPosition::Into => {
            if !state.is_branch(&target.target_id) {
                return None;
            }
            let count = state.children(Some(&target.target_id)).count();
            Some((Some(target.target_id.clone()), count))
        }
        TreeDropPosition::Before | TreeDropPosition::After => {
            let parent = state.parent(&target.target_id).map(str::to_owned);
            let idx = state
                .children(parent.as_deref())
                .position(|c| c == target.target_id)?;
            let at = if target.position == TreeDropPosition::After { idx + 1 } else { idx };
            Some((parent, at))
        }
    }
}

/// Type-erased read-only projection from [`StateRef`] to `&TreeState`.
pub type TreeStateRef = Rc<dyn for<'a> Fn(StateRef<'a>) -> &'a TreeState>;
/// Type-erased branch expand/collapse callback `(state, id, expanded, tx)`.
pub type TreeToggleHandler = Rc<dyn Fn(StateAccess<'_>, &str, bool, &mut Tx)>;
/// Type-erased row visual renderer invoked for each materialized visible tree row.
pub type TreeRowRender = Rc<dyn Fn(StateRef<'_>, TreeRowRenderState<'_>) -> El>;

/// Snapshot handed to [`Tree::render_row`] / [`Tree::render_row_erased`] for one visible row.
#[derive(Clone, Debug)]
pub struct TreeRowRenderState<'a> {
    /// 0-based visible row index.
    pub visible_index: usize,
    /// Stable insertion index inside [`TreeState`].
    pub node_index: usize,
    /// Row metadata (`id`, `depth`, `expanded`, `selected`, `cursor`, `matched`, `multi`).
    pub row: TreeRow<'a>,
    /// 1-based `aria-posinset` among visible siblings.
    pub pos_in_set: usize,
    /// Visible sibling count (`aria-setsize`).
    pub set_size: usize,
    /// Element key assigned to this `treeitem`.
    pub item_key: String,
}

/// Computes the element key used by [`Tree`] for node `id` inside tree `tree_key`.
pub fn tree_item_key(tree_key: &str, id: &str) -> String {
    format!("{tree_key}-item-{id}")
}

/// Zero-chrome, type-erased virtualized WAI-ARIA `tree` builder backed by [`TreeState`] and
/// [`rune::El::virtual_rows_erased`].
pub struct Tree {
    key: String,
    label: Option<String>,
    estimated_row_height: f32,
    growth: GrowthSpec,
    toggle_on_click: bool,
    virtualized: bool,
    container: Option<El>,
    state_ref: Option<TreeStateRef>,
    state_mut: Option<Lens<TreeState>>,
    node_label: Option<Rc<dyn Fn(usize, &str) -> String>>,
    render_row: Option<TreeRowRender>,
    on_select: Option<StrHandler>,
    on_activate: Option<StrHandler>,
    on_toggle: Option<TreeToggleHandler>,
    version: u64,
}

impl Tree {
    /// Creates a headless virtualized tree builder keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            estimated_row_height: 24.0,
            growth: GrowthSpec::default(),
            toggle_on_click: true,
            virtualized: true,
            container: None,
            state_ref: None,
            state_mut: None,
            node_label: None,
            render_row: None,
            on_select: None,
            on_activate: None,
            on_toggle: None,
            version: 0,
        }
    }

    /// Sets the accessible label (`aria-label`) on the `tree` container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the estimated row height in points passed to [`El::virtual_rows_erased`].
    pub fn estimated_row_height(mut self, height: f32) -> Self {
        self.estimated_row_height = if height.is_finite() { height.max(1.0) } else { 24.0 };
        self
    }

    /// Sets the [`GrowthSpec`] attached to the virtualized `{key}-rows` column
    /// (`GrowthSpec::default()` by default). Ignored when [`Self::virtualized`] is `false`.
    pub fn growth(mut self, spec: GrowthSpec) -> Self {
        self.growth = spec;
        self
    }

    #[cfg(test)]
    pub(super) fn growth_spec(&self) -> GrowthSpec {
        self.growth
    }

    /// Controls whether a plain click on a branch toggles its expanded state (`true` by default).
    pub fn toggle_on_click(mut self, toggle: bool) -> Self {
        self.toggle_on_click = toggle;
        self
    }

    /// Disables virtualization when `false` to emit every visible row eagerly (useful for small
    /// trees inside an already-scrolling container). Defaults to `true`.
    pub fn virtualized(mut self, virtualized: bool) -> Self {
        self.virtualized = virtualized;
        self
    }

    /// Sets an explicit row-content version forwarded to [`El::virtual_rows_version`].
    pub fn version(mut self, version: u64) -> Self {
        self.version = version;
        self
    }

    /// Supplies a custom root container element (sized/styled by the caller).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Binds typed read/write projections to the app-owned [`TreeState`].
    pub fn state<S: 'static>(
        self,
        get: impl Fn(&S) -> &TreeState + 'static,
        get_mut: impl Fn(&mut S) -> &mut TreeState + 'static,
    ) -> Self {
        let r: TreeStateRef = Rc::new(move |s: StateRef<'_>| get(s.downcast::<S>()));
        let w: Lens<TreeState> =
            Rc::new(pin_lens(move |s: StateAccess<'_>| get_mut(s.downcast::<S>())));
        self.state_lens(r, w)
    }

    /// Type-erased counterpart to [`Self::state`].
    pub fn state_lens(mut self, get: TreeStateRef, get_mut: Lens<TreeState>) -> Self {
        self.state_ref = Some(get);
        self.state_mut = Some(get_mut);
        self
    }

    /// Supplies accessible/type-ahead labels for `(node_index, node_id)`. Defaults to `node_id`.
    pub fn node_label(mut self, f: impl Fn(usize, &str) -> String + 'static) -> Self {
        self.node_label = Some(Rc::new(f));
        self
    }

    /// Supplies a typed per-row visual renderer receiving `(&S, TreeRowRenderState<'_>)`.
    pub fn render_row<S: 'static>(
        self,
        f: impl Fn(&S, TreeRowRenderState<'_>) -> El + 'static,
    ) -> Self {
        self.render_row_erased(Rc::new(move |s, row| f(s.downcast::<S>(), row)))
    }

    /// Type-erased counterpart to [`Self::render_row`].
    pub fn render_row_erased(mut self, render: TreeRowRender) -> Self {
        self.render_row = Some(render);
        self
    }

    /// Registers a typed callback invoked when a row is selected via pointer or keyboard.
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_select_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)))
    }

    /// Type-erased counterpart to [`Self::on_select`].
    pub fn on_select_handler(mut self, handler: StrHandler) -> Self {
        self.on_select = Some(handler);
        self
    }

    /// Registers a typed callback invoked when `Enter`/`Space` activates a leaf row.
    pub fn on_activate<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_activate_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)))
    }

    /// Type-erased counterpart to [`Self::on_activate`].
    pub fn on_activate_handler(mut self, handler: StrHandler) -> Self {
        self.on_activate = Some(handler);
        self
    }

    /// Registers a typed callback invoked when a branch expands or collapses.
    pub fn on_toggle<S: 'static>(self, f: impl Fn(&mut S, &str, bool, &mut Tx) + 'static) -> Self {
        self.on_toggle_handler(Rc::new(move |s, id, open, tx| f(s.downcast::<S>(), id, open, tx)))
    }

    /// Type-erased counterpart to [`Self::on_toggle`].
    pub fn on_toggle_handler(mut self, handler: TreeToggleHandler) -> Self {
        self.on_toggle = Some(handler);
        self
    }

    /// Builds the zero-chrome accessible `tree` element from the current `snapshot`.
    pub fn build(self, snapshot: &TreeState) -> El {
        let count = snapshot.visible_len();
        let active_key = snapshot.cursor().map(|id| tree_item_key(&self.key, id));
        let labels: Rc<[String]> = (0..snapshot.len())
            .map(|i| {
                let id = snapshot.id_of(i);
                match &self.node_label {
                    Some(f) => f(i, id),
                    None => id.to_owned(),
                }
            })
            .collect();

        let mut root = self.container.unwrap_or_else(col);
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        root = aria_tree(
            root,
            self.label.as_deref(),
            snapshot.is_multi(),
            active_key.as_deref(),
        );

        if let Some(state_mut) = self.state_mut.clone() {
            let labels_k = labels.clone();
            let on_select = self.on_select.clone();
            let on_activate = self.on_activate.clone();
            let on_toggle = self.on_toggle.clone();
            root = root.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                let (prev_cursor, prev_expanded, key_res, next_cursor, next_expanded) = {
                    let st = state_mut(s.reborrow());
                    let prev_c = st.cursor().map(str::to_owned);
                    let prev_e = prev_c.as_deref().map(|id| st.is_expanded(id));
                    let res = st.handle_key(
                        ev,
                        &|i| labels_k.get(i).map(String::as_str).unwrap_or(""),
                        tx,
                    );
                    let next_c = st.cursor().map(str::to_owned);
                    let next_e = prev_c.as_deref().map(|id| st.is_expanded(id));
                    (prev_c, prev_e, res, next_c, next_e)
                };
                match key_res {
                    TreeKey::Ignored => false,
                    TreeKey::Handled => {
                        if let (Some(id), Some(before), Some(after)) =
                            (prev_cursor.as_deref(), prev_expanded, next_expanded)
                            && before != after
                            && let Some(cb) = &on_toggle
                        {
                            cb(s.reborrow(), id, after, tx);
                        }
                        if next_cursor != prev_cursor
                            && let Some(id) = next_cursor.as_deref()
                            && let Some(cb) = &on_select
                        {
                            cb(s.reborrow(), id, tx);
                        }
                        true
                    }
                    TreeKey::Open(id) => {
                        if let Some(cb) = &on_activate {
                            cb(s, &id, tx);
                        }
                        true
                    }
                }
            }));
        }

        let tree_key = self.key;
        let toggle_on_click = self.toggle_on_click;
        let state_mut = self.state_mut;
        let render_row = self.render_row;
        let on_select = self.on_select;
        let on_toggle = self.on_toggle;

        if self.virtualized
            && let Some(state_ref) = self.state_ref
        {
            let get_k = state_ref.clone();
            let tk_k = tree_key.clone();
            let tk_b = tree_key.clone();
            let labels_b = labels;
            let list = col()
                .key(format!("{tree_key}-rows"))
                .w_full()
                .growth(self.growth)
                .virtual_rows_erased(
                    count,
                    self.estimated_row_height,
                    move |s, vis_idx| {
                        let st = get_k(s);
                        match st.visible_id(vis_idx) {
                            Some(id) => Cow::Owned(tree_item_key(&tk_k, id)),
                            None => Cow::Owned(format!("{tk_k}-row-{vis_idx}")),
                        }
                    },
                    move |s, vis_idx| {
                        let st = state_ref(s);
                        let Some((node_idx, row)) = st.row(vis_idx) else {
                            return el();
                        };
                        let (pos, set_size) = st.sibling_position(vis_idx).unwrap_or((1, 1));
                        let item_key = tree_item_key(&tk_b, row.id);
                        let lbl = labels_b
                            .get(node_idx)
                            .map(String::as_str)
                            .unwrap_or(row.id);
                        let is_branch = row.expanded.is_some();
                        let aria = TreeItemAria::from_row(&row).label(lbl).position(pos, set_size);
                        let id_owned = row.id.to_owned();
                        let mut item_el = match &render_row {
                            Some(r) => r(
                                s,
                                TreeRowRenderState {
                                    visible_index: vis_idx,
                                    node_index: node_idx,
                                    row,
                                    pos_in_set: pos,
                                    set_size,
                                    item_key: item_key.clone(),
                                },
                            ),
                            None => el(),
                        };
                        if item_el.key_ref().is_none() {
                            item_el = item_el.key(item_key);
                        }
                        if let Some(lens) = &state_mut {
                            let lens = lens.clone();
                            let on_select = on_select.clone();
                            let on_toggle = on_toggle.clone();
                            let focus_tree = tk_b.clone();
                            item_el = item_el.on_press(TxHandler::from_erased(
                                move |mut sa, tx| {
                                    let toggled = lens(sa.reborrow()).click_row(
                                        &id_owned,
                                        toggle_on_click && is_branch,
                                        tx.mods(),
                                    );
                                    tx.focus(focus_tree.clone(), false);
                                    if let Some(open) = toggled
                                        && let Some(cb) = &on_toggle
                                    {
                                        cb(sa.reborrow(), &id_owned, open, tx);
                                    }
                                    if let Some(cb) = &on_select {
                                        cb(sa, &id_owned, tx);
                                    }
                                },
                            ));
                        }
                        aria.apply(item_el)
                    },
                )
                .virtual_rows_version(self.version);
            root.scroll(ScrollSpec { stick_bottom: false }).child(list)
        } else {
            let mut rows = Vec::with_capacity(count);
            for vis_idx in 0..count {
                let Some((node_idx, row)) = snapshot.row(vis_idx) else {
                    continue;
                };
                let (pos, set_size) = snapshot.sibling_position(vis_idx).unwrap_or((1, 1));
                let item_key = tree_item_key(&tree_key, row.id);
                let lbl = labels.get(node_idx).map(String::as_str).unwrap_or(row.id);
                let is_branch = row.expanded.is_some();
                let aria = TreeItemAria::from_row(&row).label(lbl).position(pos, set_size);
                let id_owned = row.id.to_owned();
                let mut item_el = el().key(item_key);
                if let Some(lens) = &state_mut {
                    let lens = lens.clone();
                    let on_select = on_select.clone();
                    let on_toggle = on_toggle.clone();
                    let focus_tree = tree_key.clone();
                    item_el = item_el.on_press(TxHandler::from_erased(move |mut sa, tx| {
                        let toggled = lens(sa.reborrow()).click_row(
                            &id_owned,
                            toggle_on_click && is_branch,
                            tx.mods(),
                        );
                        tx.focus(focus_tree.clone(), false);
                        if let Some(open) = toggled
                            && let Some(cb) = &on_toggle
                        {
                            cb(sa.reborrow(), &id_owned, open, tx);
                        }
                        if let Some(cb) = &on_select {
                            cb(sa, &id_owned, tx);
                        }
                    }));
                }
                rows.push(aria.apply(item_el));
            }
            root.children(rows)
        }
    }
}