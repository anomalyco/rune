//! Hierarchical drag-and-drop drop-target helpers and a type-erased virtualized [`Tree`] builder
//! over [`TreeState`], [`aria_tree`], [`aria_tree_item`], and [`rune::El::virtual_rows_erased`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, GrowthSpec, KeyHandler, ScrollSpec, StateAccess, StateRef, Tx, TxHandler, col, el};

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
    let position = drop_position(is_branch, pointer_y, row_top, row_height, edge_fraction);
    TreeDropTarget {
        target_id: target_id.into(),
        position,
        target_depth,
    }
}

fn drop_position(branch: bool, y: f32, top: f32, height: f32, edge: f32) -> TreeDropPosition {
    // A leaf splits at the midpoint and never resolves to `Into`.
    let edge = match (branch, edge.is_finite()) {
        (false, _) => 0.5,
        (true, true) => edge.clamp(0.0, 0.5),
        (true, false) => DEFAULT_TREE_DROP_EDGE_FRACTION,
    };
    let valid = height > 0.0 && height.is_finite() && y.is_finite() && top.is_finite();
    let ratio = ((y - top) / height).clamp(0.0, 1.0);
    if !valid || ratio < edge {
        TreeDropPosition::Before
    } else if !branch || ratio > 1.0 - edge {
        TreeDropPosition::After
    } else {
        TreeDropPosition::Into
    }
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
            let id = &target.target_id;
            state
                .is_branch(id)
                .then(|| (Some(id.clone()), state.children(Some(id)).count()))
        }
        TreeDropPosition::Before | TreeDropPosition::After => {
            let parent = state.parent(&target.target_id).map(str::to_owned);
            let idx = state
                .children(parent.as_deref())
                .position(|c| c == target.target_id)?;
            Some((
                parent,
                idx + usize::from(target.position == TreeDropPosition::After),
            ))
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
    [tree_key, "-item-", id].concat()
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
        self.estimated_row_height = if height.is_finite() {
            height.max(1.0)
        } else {
            24.0
        };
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
        let w: Lens<TreeState> = Rc::new(pin_lens(move |s: StateAccess<'_>| {
            get_mut(s.downcast::<S>())
        }));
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
        self.on_toggle_handler(Rc::new(move |s, id, open, tx| {
            f(s.downcast::<S>(), id, open, tx)
        }))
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
        // Skip allocating a snapshot when unset; rows and type-ahead read each node's ID directly.
        let labels: Option<Rc<[String]>> = self.node_label.as_deref().map(|f| {
            (0..snapshot.len())
                .map(|i| f(i, snapshot.id_of(i)))
                .collect()
        });

        let mut root = self.container.unwrap_or_else(col);
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        let label = self.label.as_deref();
        root = aria_tree(root, label, snapshot.is_multi(), active_key.as_deref());

        if let Some(state_mut) = self.state_mut.clone() {
            let labels_k = labels.clone();
            let on_select = self.on_select.clone();
            let on_activate = self.on_activate.clone();
            let on_toggle = self.on_toggle.clone();
            root = root.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                let st = state_mut(s.reborrow());
                let prev_cursor = st.cursor().map(str::to_owned);
                let prev_expanded = prev_cursor.as_deref().map(|id| st.is_expanded(id));
                let key_res = match labels_k.as_deref() {
                    Some(labels) => {
                        st.handle_key(ev, &|i| labels.get(i).map_or("", String::as_str), tx)
                    }
                    None => st.handle_key_with_default_labels(ev, tx),
                };
                let next_cursor = st.cursor().map(str::to_owned);
                let next_expanded = prev_cursor.as_deref().map(|id| st.is_expanded(id));
                match key_res {
                    TreeKey::Ignored => return false,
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
                    }
                    TreeKey::Open(id) => {
                        if let Some(cb) = &on_activate {
                            cb(s, &id, tx);
                        }
                    }
                }
                true
            }));
        }

        let rows = TreeRows {
            tree_key: self.key,
            labels,
            toggle_on_click: self.toggle_on_click,
            state_mut: self.state_mut,
            render_row: self.render_row,
            on_select: self.on_select,
            on_toggle: self.on_toggle,
        };
        if self.virtualized
            && let Some(state_ref) = self.state_ref
        {
            let get_k = state_ref.clone();
            let tk_k = rows.tree_key.clone();
            let list = col()
                .key([tk_k.as_str(), "-rows"].concat())
                .w_full()
                .growth(self.growth)
                .virtual_rows_erased(
                    count,
                    self.estimated_row_height,
                    move |s, vis_idx| match get_k(s).visible_id(vis_idx) {
                        Some(id) => Cow::Owned(tree_item_key(&tk_k, id)),
                        None => Cow::Owned(format!("{tk_k}-row-{vis_idx}")),
                    },
                    move |s, vis_idx| rows.item(state_ref(s), Some(s), vis_idx).unwrap_or_else(el),
                )
                .virtual_rows_version(self.version);
            root.scroll(ScrollSpec::default()).child(list)
        } else {
            let mut items = Vec::with_capacity(count);
            items.extend((0..count).filter_map(|vis_idx| rows.item(snapshot, None, vis_idx)));
            root.children(items)
        }
    }
}

/// Per-row wiring shared by the virtualized and eager [`Tree`] row paths.
struct TreeRows {
    tree_key: String,
    labels: Option<Rc<[String]>>,
    toggle_on_click: bool,
    state_mut: Option<Lens<TreeState>>,
    render_row: Option<TreeRowRender>,
    on_select: Option<StrHandler>,
    on_toggle: Option<TreeToggleHandler>,
}

impl TreeRows {
    /// Builds visible row `vis_idx`; only the virtualized path passes `s` and runs `render_row`.
    fn item(&self, st: &TreeState, s: Option<StateRef<'_>>, vis_idx: usize) -> Option<El> {
        let (node_idx, row) = st.row(vis_idx)?;
        let (pos, set_size) = st.sibling_position(vis_idx).unwrap_or((1, 1));
        let item_key = tree_item_key(&self.tree_key, row.id);
        let lbl = self
            .labels
            .as_deref()
            .and_then(|labels| labels.get(node_idx))
            .map_or(row.id, String::as_str);
        let toggle = self.toggle_on_click && row.expanded.is_some();
        let aria = TreeItemAria::from_row(&row)
            .label(lbl)
            .position(pos, set_size);
        let mut item = match (s, &self.render_row) {
            (Some(s), Some(render)) => render(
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
            _ => el(),
        };
        if item.key_ref().is_none() {
            item = item.key(item_key);
        }
        if row.is_disabled() {
            item = item.disabled(true);
        } else if let Some(lens) = &self.state_mut {
            let (lens, on_select, on_toggle) =
                (lens.clone(), self.on_select.clone(), self.on_toggle.clone());
            let focus_tree = self.tree_key.clone();
            let id = row.id.to_owned();
            item = item.on_press(TxHandler::from_erased(move |mut sa, tx| {
                let toggled = lens(sa.reborrow()).click_row(&id, toggle, tx.mods());
                tx.focus(focus_tree.clone(), false);
                if let Some(open) = toggled
                    && let Some(cb) = &on_toggle
                {
                    cb(sa.reborrow(), &id, open, tx);
                }
                if let Some(cb) = &on_select {
                    cb(sa, &id, tx);
                }
            }));
        }
        Some(aria.apply(item))
    }
}
