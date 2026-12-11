//! Retained node tree, id/key lookup tables, and per-commit node capability flags.

use super::*;

/// Retained node tree, id/key lookup tables and per-commit node capability flags.
/// Ordered hot-first under `#[repr(C)]` so `nodes`, per-commit capability flags and `node_index`
/// sit at offset 0 (landing inside `RuntimeCore`'s 128-byte `disp8` window).
#[repr(C)]
pub(crate) struct TreeState {
    pub(crate) nodes: Vec<Node>,
    /// Some element is `El::sticky_top` or `El::sticky_bottom` (see `runtime/scroll/sticky.rs`).
    pub(in crate::runtime) has_sticky: bool,
    pub(in crate::runtime) has_dissolve: bool,
    /// Some element is `El::raise`d: paint order isn't tree order.
    pub(in crate::runtime) has_raise: bool,
    /// Some element sets `El::paint_order`: its siblings paint out of tree order.
    pub(in crate::runtime) has_paint_order: bool,
    /// Some element is `El::anchored` / `El::above`.
    pub(in crate::runtime) has_above: bool,
    /// Some element is a relocated `El::portal` root.
    pub(in crate::runtime) has_portal: bool,
    pub(in crate::runtime) has_cache: bool,
    /// Some element carries `El::retained_layer` (independent presentation).
    pub(in crate::runtime) has_retained_layer: bool,
    /// Some picture sizes a side from its image's ratio (`pixel_aspect`).
    pub(in crate::runtime) has_pixel_aspect: bool,
    pub(in crate::runtime) has_drawn_layout: bool,
    pub(in crate::runtime) has_mount: bool,
    pub(in crate::runtime) has_key_up: bool,
    pub(in crate::runtime) has_any_press: bool,
    pub(in crate::runtime) has_link_hover: bool,
    pub(in crate::runtime) has_link_help: bool,
    pub(in crate::runtime) has_icon_help: bool,
    pub(in crate::runtime) has_text_help: bool,
    pub(in crate::runtime) has_pointer_lock: bool,
    pub(in crate::runtime) has_hover_alone: bool,
    pub(in crate::runtime) has_hover_share: bool,
    pub(in crate::runtime) has_hover_change: bool,
    /// Some element is marked `El::hover_group` (including `hover_group_pointer` / `hover_group_focus`).
    pub(in crate::runtime) has_hover_group: bool,
    pub(in crate::runtime) has_group_motion: bool,
    /// Some element sets `El::hover_scale`.
    pub(in crate::runtime) has_hover_scale: bool,
    /// Some element sets `El::group_scale`.
    pub(in crate::runtime) has_group_scale: bool,
    pub(in crate::runtime) has_hover_or_press_visuals: bool,
    pub(in crate::runtime) has_live_pixels: bool,
    /// Some element is marked `El::disabled` or `El::aria_disabled`.
    pub(in crate::runtime) has_disabled: bool,
    /// Some handler-less element (or link-only text) carries an explicit `El::cursor`.
    pub(in crate::runtime) has_explicit_cursor: bool,
    /// Some mounted or exiting node is secure itself or inside a `.secure()` subtree.
    pub(in crate::runtime) has_secure_nodes: bool,
    pub(in crate::runtime) node_index: NodeIndex,
    /// The node ids the last build indexed its scratch by.
    pub(in crate::runtime) built_ids: Vec<NodeId>,
    /// Bumped whenever `nodes` may be replaced or renumbered, and its value at the last build:
    /// equal, `built_ids` still names `nodes` without comparing them.
    nodes_gen: u64,
    built_nodes_gen: u64,
    /// The last commit's node buffer, emptied, for the next flatten to fill: an app of a few
    /// thousand elements otherwise maps and faults in megabytes every commit.
    pub(in crate::runtime) spare_nodes: Vec<Node>,
    pub(in crate::runtime) next_id: u64,
    /// The node index the app's view returned when the playground is attached.
    app_root: usize,
    pub(in crate::runtime) path_ids: HashMap<NodePath, NodeId>,
    /// Pictures whose image changed shape since the last commit, which lays them out at once.
    pub(in crate::runtime) aspect_snap: Vec<NodeId>,
    /// `inh_scratch` and `row_dy` index `nodes`: no commit since the last build.
    pub(in crate::runtime) built: bool,
    /// Whether this runtime has an attached playground (`hooks.playground.is_some()`).
    pub(crate) has_playground: bool,
    /// Whether any mounted or exiting node in `nodes` specifies explicit `ScrollFade::stops`.
    pub(in crate::runtime) has_fade_stops: bool,
    pub(in crate::runtime) exit_mask: exit_mask::Mask,
    pub(in crate::runtime) key_index: key_index::KeyIndex,
    /// Packed explicit piecewise-linear scroll-fade stops (`ScrollFade::stops`) for `Globals::flags[2..4]`.
    pub(in crate::runtime) fade_stops: [f32; 2],
    /// Incremented on each `build()`.
    pub(crate) build_gen: u64,
    /// Incremented in `finish_paint_frame` only when hit targets, hover-relevant node geometry,
    /// clips, visibility across the `0.001` opacity threshold, turns, scale, or order state changed.
    pub(in crate::runtime) hit_geom_gen: u64,
    /// Incremented in `finish_paint_frame` only when titlebar `.window_drag()` hit/help geometry
    /// (or overlapping hits/tooltips, scale, tree identity, or window-modal state) changed.
    #[cfg(any(target_os = "windows", test))]
    pub(crate) drag_hit_gen: u64,
    /// Previous paint's hit/order/text-row metadata snapshot used by `update_hit_geom_gens`.
    pub(in crate::runtime) hit_geom_meta: HitGeomMeta,
    /// Bumped whenever `text_fill` updates a node's lazy `TextLayout` in place without a commit.
    pub(in crate::runtime) text_fill_gen: u64,
    /// Cached observer-input gates for `report_layout`, `report_drawn`, and `report_visible`.
    pub(in crate::runtime) report_gates: super::super::layout_read::reports::ReportGates,
    /// The nodes each frame's scans visit (`node_lists.rs`).
    pub(in crate::runtime) lists: super::super::node_lists::KeptLists,
    /// Indices of mounted nodes carrying a passive revisioned shape builder (`El::shape_with_rev`).
    pub(in crate::runtime) versioned_shape_nodes: Vec<usize>,
    /// Compact per-commit input-routing node indices built during `refresh_node_flags`, so
    /// key/overlay/textbox/modal queries stay O(K) instead of scanning `0..nodes.len()`.
    pub(in crate::runtime) input_indices: InputIndices,
    /// Sibling paint-order anchors (`exiting_id -> before_id`) for exiting roots that stood
    /// before a surviving sibling of the same parent. Empty when no exiting node is anchored.
    pub(in crate::runtime) exit_slots: HashMap<NodeId, NodeId>,
    /// Per-tree interned lookup tables for `Node`'s `motion`, `hover_within`, and `inset`
    /// indices (cold tail keeps hot fields inside `disp8`).
    pub(crate) tables: NodeTables,
    /// `rune.runtime.nodes` heap-breakdown lease (cold tail keeps hot fields inside `disp8`).
    nodes_gauge: procwatch::Lease,
}

/// Previous paint's hit/order/text-row metadata snapshot used by `update_hit_geom_gens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) struct HitGeomMeta {
    pub(in crate::runtime) scale_bits: u32,
    pub(in crate::runtime) flags: u8,
    pub(in crate::runtime) text_rows_stamp: u64,
    pub(in crate::runtime) text_fill_gen: u64,
}

/// Compact ascending indices into `TreeState::nodes` collected once per commit/prune in
/// `refresh_node_flags`. Guarded by `stamp = (nodes_gen, len, ptr)` so mid-commit node swaps
/// (`sync_requested_focus`) or direct test edits cleanly fall back to a scan.
#[derive(Default)]
pub(crate) struct InputIndices {
    stamp: Option<(u64, usize, *const Node)>,
    /// Nodes with `El::key_layer` or `El::key_layer_up`.
    pub(in crate::runtime) key_layers: Vec<usize>,
    /// Non-backdrop anchored overlays (`above.is_some_and(|a| !a.backdrop)`).
    pub(in crate::runtime) above_overlays: Vec<usize>,
    /// Nodes carrying `El::span_y_of`.
    pub(in crate::runtime) span_y_nodes: Vec<usize>,
    /// Nodes carrying an `InputSpec` (`n.input.is_some()`).
    pub(in crate::runtime) inputs: Vec<usize>,
    /// Nodes with `focus.default && handlers.on_press.is_some()`.
    pub(in crate::runtime) default_buttons: Vec<usize>,
    /// Nodes with `El::on_escape`.
    pub(in crate::runtime) escape_nodes: Vec<usize>,
    /// Nodes with `El::on_key_up` (`focus.key_up.is_some()`).
    pub(in crate::runtime) key_up_nodes: Vec<usize>,
    /// Nodes with `El::on_any_press`.
    pub(in crate::runtime) any_press_nodes: Vec<usize>,
    /// Nodes with `handlers.modal.is_some()`.
    pub(in crate::runtime) modal_nodes: Vec<usize>,
    /// Relocated `El::portal` root nodes (`n.portal_meta().is_some()`).
    pub(crate) portal_roots: Vec<usize>,
    /// Whether any node registers `El::on_pointer_move`.
    pub(in crate::runtime) has_pointer_move: bool,
    /// Whether any `anchored_backdrop` node carries an `El::anchored_in` boundary or `fit` flag.
    pub(in crate::runtime) has_backdrop_boundary: bool,
    /// True when every node satisfies `parent.is_none_or(|p| p < idx)` (descendants have `j > i`).
    pub(in crate::runtime) preorder: bool,
}

impl InputIndices {
    pub(in crate::runtime) fn clear(&mut self) {
        self.stamp = None;
        self.key_layers.clear();
        self.above_overlays.clear();
        self.span_y_nodes.clear();
        self.inputs.clear();
        self.default_buttons.clear();
        self.escape_nodes.clear();
        self.key_up_nodes.clear();
        self.any_press_nodes.clear();
        self.modal_nodes.clear();
        self.portal_roots.clear();
        self.has_pointer_move = false;
        self.has_backdrop_boundary = false;
        self.preorder = true;
    }

    #[inline]
    pub(in crate::runtime) fn mark_fresh(&mut self, nodes_gen: u64, nodes: &[Node]) {
        self.stamp = Some((nodes_gen, nodes.len(), nodes.as_ptr()));
    }

    #[inline]
    pub(in crate::runtime) fn is_fresh(&self, nodes_gen: u64, nodes: &[Node]) -> bool {
        self.stamp == Some((nodes_gen, nodes.len(), nodes.as_ptr()))
    }

    #[inline]
    pub(in crate::runtime) fn forget(&mut self) {
        self.stamp = None;
    }

    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.key_layers, 16);
        shrink_vec(&mut self.above_overlays, 16);
        shrink_vec(&mut self.span_y_nodes, 16);
        shrink_vec(&mut self.inputs, 16);
        shrink_vec(&mut self.default_buttons, 16);
        shrink_vec(&mut self.escape_nodes, 16);
        shrink_vec(&mut self.key_up_nodes, 16);
        shrink_vec(&mut self.any_press_nodes, 16);
        shrink_vec(&mut self.modal_nodes, 16);
        shrink_vec(&mut self.portal_roots, 16);
    }

    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        [
            self.key_layers.capacity(),
            self.above_overlays.capacity(),
            self.span_y_nodes.capacity(),
            self.inputs.capacity(),
            self.default_buttons.capacity(),
            self.escape_nodes.capacity(),
            self.key_up_nodes.capacity(),
            self.any_press_nodes.capacity(),
            self.modal_nodes.capacity(),
            self.portal_roots.capacity(),
        ]
        .into_iter()
        .sum::<usize>()
        .saturating_mul(size_of::<usize>())
    }
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { size_of::<T>() } else { 0 }
}

#[inline]
fn map_cap_bytes<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
    m.capacity()
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
}

fn handlers_retained_bytes(
    h: &crate::el::Handlers,
    seen: &mut HashSet<usize>,
    memo_active: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr.saturating_add(size_of_val(h));
    if let Some(r) = h.rare.get()
        && (h.rare.strong_count() == 1
            || (!memo_active && seen.insert(std::ptr::from_ref(r).addr())))
    {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(size_of_val(r))
            .saturating_add(opt_box_bytes(&r.keymap))
            .saturating_add(opt_box_bytes(&r.drop))
            .saturating_add(opt_box_bytes(&r.app_drag))
            .saturating_add(opt_box_bytes(&r.app_drop))
            .saturating_add(r.app_drop.as_deref().map_or(0, |d| d.extra_heap_bytes()))
            .saturating_add(opt_box_bytes(&r.edge_drags))
            .saturating_add(opt_box_bytes(&r.long_press))
            .saturating_add(opt_box_bytes(&r.system_context_menu))
            .saturating_add(opt_box_bytes(&r.on_intersection));
        if let Some(m) = &r.modal
            && let Some(scope) = &m.scope
        {
            bytes = bytes.saturating_add(scope.capacity());
        }
        if let Some(g) = r.gestures.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(g))
                .saturating_add(opt_box_bytes(&g.gesture_arena));
        }
        if let Some(acts) = r.custom_a11y_actions.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(acts))
                .saturating_add(vec_cap_bytes(acts));
            for a in acts {
                bytes = bytes
                    .saturating_add(a.id.capacity())
                    .saturating_add(a.label.capacity());
            }
        }
    }
    bytes
}

fn visual_cold_retained_bytes(
    vc: &crate::el::VisualCold,
    seen: &mut HashSet<usize>,
    memo_active: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr.saturating_add(size_of_val(vc));
    if let Some(vr) = vc.rare.get()
        && (vc.rare.strong_count() == 1
            || (!memo_active && seen.insert(std::ptr::from_ref(vr).addr())))
    {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(vr.retained_bytes());
    }
    bytes
}

impl TreeState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        static NODES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.nodes");
        Self {
            nodes: Vec::new(),
            has_sticky: false,
            has_dissolve: false,
            has_raise: false,
            has_paint_order: false,
            has_above: false,
            has_portal: false,
            has_cache: false,
            has_retained_layer: false,
            has_pixel_aspect: false,
            has_drawn_layout: false,
            has_mount: false,
            has_key_up: false,
            has_any_press: false,
            has_link_hover: false,
            has_link_help: false,
            has_icon_help: false,
            has_text_help: false,
            has_pointer_lock: false,
            has_hover_alone: false,
            has_hover_share: false,
            has_hover_change: false,
            has_hover_group: false,
            has_group_motion: false,
            has_hover_scale: false,
            has_group_scale: false,
            has_hover_or_press_visuals: false,
            has_live_pixels: false,
            has_disabled: false,
            has_explicit_cursor: false,
            has_secure_nodes: false,
            built: false,
            has_playground: false,
            has_fade_stops: false,
            node_index: NodeIndex::default(),
            path_ids: HashMap::default(),
            spare_nodes: Vec::new(),
            built_ids: Vec::new(),
            nodes_gen: 0,
            built_nodes_gen: u64::MAX,
            aspect_snap: Vec::new(),
            next_id: 1,
            app_root: 0,
            exit_mask: Default::default(),
            key_index: Default::default(),
            fade_stops: [0.0; 2],
            build_gen: 0,
            hit_geom_gen: 0,
            #[cfg(any(target_os = "windows", test))]
            drag_hit_gen: 0,
            hit_geom_meta: HitGeomMeta::default(),
            text_fill_gen: 0,
            report_gates: Default::default(),
            lists: Default::default(),
            versioned_shape_nodes: Vec::new(),
            input_indices: InputIndices::default(),
            exit_slots: HashMap::default(),
            tables: NodeTables::default(),
            nodes_gauge: procwatch::Lease::empty(&NODES_GAUGE),
        }
    }

    /// Retained heap bytes of node arenas, shared `Rc<str>` paths, text/visual/cold boxes,
    /// `NodeTables`, and lookup tables. `Rc` boxes with `strong_count() == 1` count directly;
    /// shared `Rc`s skip when `memo_active` and deduplicate via `seen` otherwise.
    pub(in crate::runtime) fn retained_bytes(&self, memo_active: bool) -> usize {
        #[inline]
        fn count_memo_shared<T: ?Sized>(
            strong: usize,
            shared: &T,
            memo_active: bool,
            seen: &mut HashSet<usize>,
        ) -> bool {
            if strong == 1 {
                true
            } else if memo_active {
                false
            } else {
                seen.insert(std::ptr::from_ref(shared).cast::<u8>().addr())
            }
        }
        let rc_hdr = 2 * size_of::<usize>();
        let mut path_bytes: usize = self
            .path_ids
            .keys()
            .filter(|p| !p.is_empty())
            .map(|p| rc_hdr.saturating_add(p.len()))
            .sum();
        let mut seen: HashSet<usize> = HashSet::default();
        let mut key_bytes = 0usize;
        let mut text_box_bytes = 0usize;
        let mut extra_box_bytes = 0usize;
        let mut cold_box_bytes = 0usize;
        for n in &self.nodes {
            if !n.path.is_empty() && n.path.strong_count() == 1 {
                path_bytes = path_bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(n.path.len());
            }
            if let Some(k) = n.key.as_ref()
                && count_memo_shared(Rc::strong_count(k), k.as_ref(), memo_active, &mut seen)
            {
                key_bytes = key_bytes.saturating_add(rc_hdr).saturating_add(k.len());
            }
            if let Some(h) = n.handlers.get()
                && count_memo_shared(n.handlers.strong_count(), h, memo_active, &mut seen)
            {
                extra_box_bytes = extra_box_bytes.saturating_add(handlers_retained_bytes(
                    h,
                    &mut seen,
                    memo_active,
                ));
            }
            if let Some(ex) = n.vis.cold.extra_get()
                && count_memo_shared(n.vis.cold.extra_strong_count(), ex, memo_active, &mut seen)
            {
                extra_box_bytes = extra_box_bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(size_of_val(ex));
                if let Some(vc) = ex.cold.get()
                    && count_memo_shared(ex.cold.strong_count(), vc, memo_active, &mut seen)
                {
                    extra_box_bytes = extra_box_bytes.saturating_add(visual_cold_retained_bytes(
                        vc,
                        &mut seen,
                        memo_active,
                    ));
                }
            }
            if let Some(ex) = n.cold.extra() {
                if let Some(tn) = ex.text.as_ref() {
                    text_box_bytes = text_box_bytes.saturating_add(size_of_val(ex));
                    let spec: &TextSpec = &tn.spec;
                    if count_memo_shared(tn.spec.strong_count(), spec, memo_active, &mut seen) {
                        text_box_bytes = text_box_bytes
                            .saturating_add(rc_hdr)
                            .saturating_add(spec.retained_bytes(&mut seen));
                    }
                } else {
                    cold_box_bytes = cold_box_bytes.saturating_add(size_of_val(ex));
                }
                if let Some(c) = ex.cold.get()
                    && (ex.cold.strong_count() == 1 || seen.insert(std::ptr::from_ref(c) as usize))
                {
                    cold_box_bytes =
                        cold_box_bytes.saturating_add(c.retained_bytes(&mut seen, memo_active));
                }
            }
        }
        (self
            .nodes
            .capacity()
            .saturating_add(self.spare_nodes.capacity()))
        .saturating_mul(size_of::<Node>())
        .saturating_add(path_bytes)
        .saturating_add(key_bytes)
        .saturating_add(text_box_bytes)
        .saturating_add(extra_box_bytes)
        .saturating_add(cold_box_bytes)
        .saturating_add(vec_cap_bytes(&self.built_ids))
        .saturating_add(vec_cap_bytes(&self.aspect_snap))
        .saturating_add(vec_cap_bytes(&self.versioned_shape_nodes))
        .saturating_add(self.input_indices.retained_bytes())
        .saturating_add(self.node_index.retained_bytes())
        .saturating_add(map_cap_bytes(&self.path_ids))
        .saturating_add(map_cap_bytes(&self.exit_slots))
        .saturating_add(self.tables.retained_bytes())
        .saturating_add(self.key_index.retained_bytes())
    }

    /// Compacts per-tree `NodeTables` against live `self.nodes` when `spare_nodes` is empty
    /// and any table crossed its compaction threshold, preventing permanent saturation after
    /// responsive resize drags or dynamic inset/motion churn.
    #[inline]
    pub(in crate::runtime) fn maybe_compact_tables(&mut self) {
        if self.spare_nodes.is_empty() && self.tables.needs_compact() {
            self.tables.compact(&mut self.nodes);
        }
    }

    /// Syncs `rune.runtime.nodes` without compacting `NodeTables` (used on post-commit ticks).
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge_only(&mut self, memo_active: bool) {
        if procwatch::gauges_enabled() {
            self.nodes_gauge.set(self.retained_bytes(memo_active));
        }
    }

    /// Compacts saturated `NodeTables` (when `spare_nodes` is empty) and syncs
    /// `rune.runtime.nodes` on `TreeState::rest` / `release_hidden`.
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge(&mut self, memo_active: bool) {
        self.maybe_compact_tables();
        self.sync_nodes_gauge_only(memo_active);
    }

    /// Whether any node in the tree is `El::sticky_top` or `El::sticky_bottom`.
    #[inline]
    pub(crate) fn has_sticky(&self) -> bool {
        self.has_sticky
    }
    #[inline]
    pub(in crate::runtime) fn has_drawn_layout(&self) -> bool {
        self.has_drawn_layout
    }
    #[inline]
    pub(in crate::runtime) fn has_versioned_shapes(&self) -> bool {
        !self.versioned_shape_nodes.is_empty()
    }
    #[inline]
    pub(in crate::runtime) fn is_built(&self) -> bool {
        self.built
    }
    /// Marks this tree as hosting a live playground so [`Self::app_root`] tracks the story root.
    #[inline]
    pub(in crate::runtime) fn attach_playground(&mut self) {
        self.has_playground = true
    }

    /// The node the app's view returned: the first, or with the playground attached, the one
    /// above its bar or on its stage. Root handlers (window focus, paste, file drops) are there.
    #[inline]
    pub(crate) fn app_root(&self) -> usize {
        if self.has_playground {
            self.app_root
        } else {
            self.view_root()
        }
    }

    /// The node the view returned: the first, or the first inside the frame that holds the
    /// Windows caption buttons over it (`titlebar::frame`).
    #[inline]
    fn view_root(&self) -> usize {
        usize::from(
            self.nodes
                .first()
                .is_some_and(|n| n.key.as_deref() == Some(crate::titlebar::FRAME_KEY)),
        )
    }

    pub(in crate::runtime) fn find_app_root(&mut self) {
        let view_root = self.view_root();
        if !self.has_playground {
            self.app_root = view_root;
            return;
        }
        // A scrolling stage holds the root in a margin.
        let margin = |k: Option<&str>| k == Some("playground-margin");
        let wraps =
            |k: &str| k == "playground-closed" || margin(Some(k)) || crate::playground::is_stage(k);
        let nodes = &self.nodes;
        self.app_root = nodes
            .iter()
            .position(|n| {
                !margin(n.key.as_deref())
                    && n.parent()
                        .is_some_and(|p| nodes[p].key.as_deref().is_some_and(wraps))
            })
            .unwrap_or(view_root);
    }

    /// The kept key index, when `nodes` are the current nodes as of `commit`.
    #[inline]
    pub(in crate::runtime) fn key_index_for(
        &self,
        nodes: &[Node],
        commit: u64,
    ) -> Option<&key_index::KeyIndex> {
        self.key_index.get(nodes, commit)
    }

    /// Prepares the key index for `self.nodes` as of `commit` when `lookups` warrants it.
    #[inline]
    pub(in crate::runtime) fn prepare_key_index(&mut self, commit: u64, lookups: usize) {
        self.key_index.prepare(&self.nodes, commit, lookups);
    }

    /// `self.nodes` changed without a commit: kept per-node answers no longer hold.
    #[inline]
    pub(in crate::runtime) fn nodes_replaced(&mut self) {
        self.nodes_changed();
        self.key_index.forget();
        self.exit_mask.forget();
        self.lists.forget();
        self.input_indices.forget();
    }

    /// Per-commit input routing index tables, when they match the current `nodes` buffer and
    /// `nodes_gen`. Returns `None` during mid-commit swaps so callers fall back to a linear scan.
    #[inline]
    pub(crate) fn fresh_input_indices(&self) -> Option<&InputIndices> {
        self.input_indices
            .is_fresh(self.nodes_gen, &self.nodes)
            .then_some(&self.input_indices)
    }

    /// `nodes` may be replaced or their ids renumbered.
    #[inline]
    pub(in crate::runtime) fn nodes_changed(&mut self) {
        self.nodes_gen = self.nodes_gen.wrapping_add(1);
    }
    /// Bumped by [`Self::nodes_changed`]: unchanged, `nodes` are the nodes they were.
    #[inline]
    pub(crate) fn nodes_gen(&self) -> u64 {
        self.nodes_gen
    }

    /// Whether `nodes` are the nodes the last build indexed its scratch by.
    #[inline]
    pub(in crate::runtime) fn built_matches(&self) -> bool {
        let same = || {
            self.nodes
                .iter()
                .map(|n| n.id)
                .eq(self.built_ids.iter().copied())
        };
        if self.nodes_gen == self.built_nodes_gen {
            debug_assert!(
                same(),
                "nodes changed since the build without `nodes_changed`"
            );
            return true;
        }
        same()
    }

    /// A build indexed its scratch by `nodes`.
    #[inline]
    pub(in crate::runtime) fn note_built(&mut self) {
        if self.nodes_gen == self.built_nodes_gen {
            return;
        }
        self.built_ids.clear();
        self.built_ids.extend(self.nodes.iter().map(|n| n.id));
        self.built_nodes_gen = self.nodes_gen;
    }

    #[inline]
    pub(crate) fn index_of_id(&self, id: NodeId) -> Option<usize> {
        self.node_index.get(&id).copied()
    }
    #[inline]
    pub(in crate::runtime) fn node_by_id(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(*self.node_index.get(&id)?)
    }
    #[inline]
    pub(in crate::runtime) fn id_of_path(&self, path: &str) -> Option<NodeId> {
        self.path_ids.get(path).copied()
    }

    /// Current node index for `path`, verified against `self.nodes` so stale ids return `None`.
    #[inline]
    pub(in crate::runtime) fn index_of_path(&self, path: &str) -> Option<usize> {
        self.path_ids
            .get(path)
            .and_then(|id| self.node_index.get(id))
            .copied()
            .filter(|&i| self.nodes.get(i).is_some_and(|n| n.path == path))
    }

    /// Pre-collected relocated [`El::portal`](crate::El::portal) root indices when fresh.
    #[inline]
    pub(crate) fn portal_roots(&self) -> Option<&[usize]> {
        self.fresh_input_indices()
            .map(|idx| idx.portal_roots.as_slice())
    }

    /// Whether node `i` is `ancestor` or a descendant of `ancestor`.
    #[inline]
    pub(crate) fn is_descendant(&self, i: usize, ancestor: usize) -> bool {
        std::iter::successors(Some(i), |&p| self.nodes[p].parent()).any(|p| p == ancestor)
    }

    /// Whether node `i` or an ancestor has a key `is` takes.
    #[inline]
    pub(in crate::runtime) fn under(&self, i: usize, is: impl Fn(&str) -> bool) -> bool {
        std::iter::successors(Some(i), |&j| self.nodes[j].parent())
            .any(|j| self.nodes[j].key.as_deref().is_some_and(&is))
    }

    /// The path of the element keyed `key`.
    #[inline]
    pub(in crate::runtime) fn key_path(&self, key: &str) -> Option<String> {
        self.nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.path.to_string())
    }

    #[inline]
    pub(in crate::runtime) fn selects_index(&self, selector: &str) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| crate::flight::selects(selector, &n.path, n.key.as_deref()))
    }

    /// Drops entries for pruned exiting nodes and forwards any entry whose anchor was pruned
    /// to that anchor's own recorded slot, preserving sibling order across staggered exits.
    pub(in crate::runtime) fn prune_exit_slots(&mut self) {
        if self.exit_slots.is_empty() {
            return;
        }
        let old = std::mem::take(&mut self.exit_slots);
        let limit = old.len();
        for (&id, &first) in &old {
            let Some(&ei) = self.node_index.get(&id) else {
                continue;
            };
            let mut target = first;
            let mut steps = 0usize;
            while !self.node_index.contains_key(&target) {
                let Some(&next) = old.get(&target) else { break };
                steps += 1;
                if next == id || steps > limit {
                    target = id;
                    break;
                }
                target = next;
            }
            if target != id
                && let Some(&ti) = self.node_index.get(&target)
                && self.nodes[ti].parent() == self.nodes[ei].parent()
            {
                self.exit_slots.insert(id, target);
            }
        }
    }

    /// Index of the last node inside `root`'s contiguous pre-order subtree (`root` if leaf).
    #[inline]
    pub(crate) fn subtree_end(&self, root: usize) -> usize {
        (root + 1..self.nodes.len())
            .take_while(|&j| self.is_descendant(j, root))
            .last()
            .unwrap_or(root)
    }

    /// Direct child of `parent` before `end` whose path equals `path`.
    #[inline]
    pub(in crate::runtime) fn direct_child_by_path(
        &self,
        parent: usize,
        end: usize,
        path: &str,
    ) -> Option<usize> {
        (parent + 1..end)
            .find(|&j| self.nodes[j].parent() == Some(parent) && self.nodes[j].path == path)
    }
}

impl RuntimeCore {
    /// Syncs commit-sampled `procwatch::Gauge::heap` arena leases (`layout`, `nodes`, `paint`,
    /// `interaction`).
    #[inline]
    pub(in crate::runtime) fn sync_arena_gauges(&mut self) {
        self.commit.sync_layout_gauge();
        self.tree
            .sync_nodes_gauge_only(!self.commit.memo.is_empty());
        self.paint
            .sync_paint_gauge(self.instances.capacity(), self.marks.capacity());
        self.sync_interaction_gauge();
    }

    /// Syncs `rune.runtime.interaction` (`HitState`, `MotionState`, and `ScrollTables` retained
    /// capacities, excluding shared `Rewind`). Called only on commit-sampled / `trim_unused` /
    /// `rest` / `release_hidden` paths so scroll-only and focus-only turns stay O(1).
    pub(in crate::runtime) fn sync_interaction_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let hit_bytes = self.hit.retained_bytes();
        let motion_bytes = self.motion.retained_bytes();
        let scroll_bytes = vec_cap_bytes(&self.scroll.stuck)
            .saturating_add(self.scroll.sticky_frame.retained_bytes())
            .saturating_add(vec_cap_bytes(&self.scroll.sticky_bands))
            .saturating_add(map_cap_bytes(&self.scroll.fold_sections))
            .saturating_add(map_cap_bytes(&self.scroll.scrolls))
            .saturating_add(vec_cap_bytes(&self.scroll.stop_reanchor));
        self.paint.interaction_gauge.set(
            hit_bytes
                .saturating_add(scroll_bytes)
                .saturating_add(motion_bytes),
        );
    }
}
