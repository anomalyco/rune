//! General-purpose grouped/flat/virtualized sortable list component built on [`SortableState`].

use std::rc::Rc;

use rune::{El, LayoutHandler, Live, ScrollSpec, Spring, Tx, col, el};

use super::handlers::{
    CanDropOntoFn, DragHandlers, DragStartHandler, DropOntoHandler, ItemBindCtx, MoveHandler, MultiMoveHandler,
    StateAccess, build_item_handle, wire_handle_slot_guard, wire_item_handlers, wire_scroll_resync_handler,
};
pub use super::items::{
    DEFAULT_GHOST_OPACITY, DEFAULT_GHOST_SOURCE_OPACITY, SortableDragPresentation, SortableGroup, SortableHandle,
    SortableItem, drag_count_badge_key, drag_ghost_key, group_header_key, group_key, item_handle_key, item_key,
    scroll_viewport_key,
};
use super::ghost::{
    GhostOptions, GhostPayload, ScrollWrapOptions, build_detached_ghost, finalize_eager_ghost, wrap_with_scroll,
};
use super::items::{
    ItemStyleCtx, apply_item_slot_a11y, attach_drop_indicator, attach_item_press_handlers, build_empty_group_el,
    build_group_header_el, collect_selected_ids_from, flat_static_layout, grouped_static_layout, style_item_inner,
};
use super::labels::{LabelsFn, SortableLabel};
use super::layout::SortableLayout;
use super::machine::{
    SortableDropOnto, SortableKeyboardMode, SortableMove, SortableMultiMove, SortablePhase, SortableState,
};
use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure, for_list};
use super::virtual_rows::{VirtualBuildArgs, VirtualOptions, VirtualSpec, build_virtual_list};
use crate::Kit;
use crate::overlays::combobox::builder_setters;

enum ScrollConfig {
    /// Default: non-virtual lists are unclipped; virtual lists auto-enable a built-in vertical
    /// scroll viewport unless [`SortableList::scroll_viewport_key`] is provided.
    Auto,
    /// Caller explicitly opted into a built-in vertical scroll viewport.
    Enabled(ScrollSpec),
    /// Caller explicitly passed `.scrollable(false)`.
    Disabled,
}

pub(super) enum ListContent<S: 'static> {
    Flat(Vec<SortableItem>),
    Grouped(Vec<SortableGroup>),
    Virtual(VirtualSpec<S>),
}

#[derive(Clone, Copy)]
struct BuildCtx<'a> {
    measure: &'a Rc<SortableMeasure>,
    scroll_key: &'a Option<String>,
    static_layout: &'a SortableLayout,
    selected_ids: &'a Option<Rc<[String]>>,
    list_spring: Spring,
    k: &'a Kit,
}

/// A general-purpose sortable list supporting mixed item heights, flat virtualized rows
/// ([`Self::virtual_rows`]), pointer drag with lifted or ghost visual presentation and
/// display-frame-paced edge auto-scroll, accessible keyboard reordering with live ARIA
/// announcements, and cross-group moves (including into empty groups and onto group headers).
pub struct SortableList<S: 'static> {
    key: String,
    label: Option<String>,
    tree: bool,
    pub(super) content: ListContent<S>,
    pub(super) virtual_opts: VirtualOptions<S>,
    gap: f32,
    group_gap: f32,
    scroll: ScrollConfig,
    external_scroll_key: Option<String>,
    no_scroll_anchor: bool,
    on_layout: Option<LayoutHandler>,
    on_viewport_layout: Option<LayoutHandler>,
    decorate_viewport: Option<Box<dyn FnOnce(El) -> El>>,
    keyboard_mode: SortableKeyboardMode,
    presentation: SortableDragPresentation,
    ghost_lock_x: Option<bool>,
    ghost_clamp_to_viewport: Option<bool>,
    inline_ghost: bool,
    allow_drop_onto: bool,
    motion: Option<Spring>,
    snapshot: SortableState,
    access: Option<StateAccess<S>>,
    on_move: Option<MoveHandler<S>>,
    on_move_multi: Option<MultiMoveHandler<S>>,
    on_drop_onto: Option<DropOntoHandler<S>>,
    can_drop_onto: Option<CanDropOntoFn<S>>,
    on_drag_start: Option<DragStartHandler<S>>,
    labels: Option<LabelsFn>,
}

impl<S: 'static> SortableList<S> {
    /// Creates a sortable list keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            tree: false,
            content: ListContent::Flat(Vec::new()),
            virtual_opts: VirtualOptions::default(),
            gap: 4.0,
            group_gap: 12.0,
            scroll: ScrollConfig::Auto,
            external_scroll_key: None,
            no_scroll_anchor: false,
            on_layout: None,
            on_viewport_layout: None,
            decorate_viewport: None,
            keyboard_mode: SortableKeyboardMode::Standard,
            presentation: SortableDragPresentation::default(),
            ghost_lock_x: None,
            ghost_clamp_to_viewport: None,
            inline_ghost: true,
            allow_drop_onto: false,
            motion: None,
            snapshot: SortableState::default(),
            access: None,
            on_move: None,
            on_move_multi: None,
            on_drop_onto: None,
            can_drop_onto: None,
            on_drag_start: None,
            labels: None,
        }
    }

    builder_setters! {
        /// Accessible label for the list container.
        [some_into] label(label: impl Into<String>) => label;
        /// Switches container and item roles together between `"list"`/`"listitem"` (default `false`)
        /// and `"tree"`/`"treeitem"` (`true`). Pair with [`SortableItem::level`],
        /// [`SortableItem::expanded`], and optional [`SortableItem::position_in_set`].
        [set] tree(tree: bool) => tree;
        /// Disables automatic scroll anchoring on the virtual rows body (when using
        /// [`Self::virtual_rows`]) and on the built-in vertical scroll viewport (when enabled),
        /// forwarding [`El::no_scroll_anchor`].
        [flag] no_scroll_anchor() => no_scroll_anchor;
    }

    /// Populates a flat (ungrouped) sortable list.
    pub fn items(mut self, items: impl IntoIterator<Item = SortableItem>) -> Self {
        match &mut self.content {
            ListContent::Flat(v) => v.extend(items),
            _ => self.content = ListContent::Flat(items.into_iter().collect()),
        }
        self
    }

    /// Appends one item to a flat (ungrouped) sortable list.
    pub fn item(self, item: SortableItem) -> Self {
        self.items(std::iter::once(item))
    }

    /// Populates a grouped sortable list.
    pub fn groups(mut self, groups: impl IntoIterator<Item = SortableGroup>) -> Self {
        match &mut self.content {
            ListContent::Grouped(v) => v.extend(groups),
            _ => self.content = ListContent::Grouped(groups.into_iter().collect()),
        }
        self
    }

    /// Appends one group to a grouped sortable list.
    pub fn group(self, group: SortableGroup) -> Self {
        self.groups(std::iter::once(group))
    }

    /// Observes layout geometry `[x, y, width, height]` of the virtual rows body element
    /// (`"{key}-body"`) when using [`Self::virtual_rows`], or of the list container (`"{key}"`)
    /// for eager lists, forwarding [`El::chain_on_layout_tx`].
    pub fn on_layout_tx(mut self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.on_layout = Some(LayoutHandler::new(f));
        self
    }

    /// Observes layout geometry `[x, y, width, height]` of the built-in vertical scroll viewport
    /// (`scroll_viewport_key(key)`) when enabled, forwarding [`El::chain_on_layout_tx`].
    ///
    /// When using an external scroll viewport via [`Self::scroll_viewport_key`], attach
    /// [`El::on_layout_tx`] directly to that external viewport instead.
    pub fn on_viewport_layout_tx(mut self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.on_viewport_layout = Some(LayoutHandler::new(f));
        self
    }

    /// Customizes the built-in vertical scroll viewport element (`scroll_viewport_key(key)`)
    /// before `SortableList` attaches its internal rect and scroll-offset watchers (e.g. to add
    /// `scroll_edge_fade`, `preserve_scroll_proportion`, or `on_scroll_offset`).
    ///
    /// Internal scroll-offset tracking is chained via [`El::chain_scroll_offset`], so any scroll
    /// offset listener registered inside `f` continues to fire. Ignored when no built-in scroll
    /// viewport is active.
    pub fn decorate_scroll_viewport(mut self, f: impl FnOnce(El) -> El + 'static) -> Self {
        self.decorate_viewport = Some(Box::new(f));
        self
    }

    builder_setters! {
        /// Vertical gap between items in points (default `4.0`).
        [max0] gap(points: f32) => gap;
        /// Vertical gap between groups in points (default `12.0`).
        [max0] group_gap(points: f32) => group_gap;
    }

    /// Wraps the list in a built-in vertical scroll viewport wired for edge auto-scroll.
    ///
    /// Passing `false` explicitly disables the built-in scroll viewport (including the automatic
    /// viewport enabled by [`Self::virtual_rows`]).
    pub fn scrollable(mut self, on: bool) -> Self {
        self.scroll = if on { ScrollConfig::Enabled(ScrollSpec::default()) } else { ScrollConfig::Disabled };
        self
    }

    /// Wraps the list in a built-in vertical scroll viewport with custom `ScrollSpec`, wired for
    /// edge auto-scroll.
    pub fn scroll(mut self, spec: ScrollSpec) -> Self {
        self.scroll = ScrollConfig::Enabled(spec);
        self
    }

    builder_setters! {
        /// Targets an enclosing app-owned scroll viewport keyed `viewport_key` for edge auto-scroll.
        /// Wrap that scroll viewport with [`watch_scroll_viewport`](super::watch_scroll_viewport).
        [some_into] scroll_viewport_key(viewport_key: impl Into<String>) => external_scroll_key;
        /// Configures keyboard reorder mode (default [`SortableKeyboardMode::Standard`]).
        [set] keyboard_mode(mode: SortableKeyboardMode) => keyboard_mode;
        /// Configures how pointer-dragged items are presented (default
        /// [`SortableDragPresentation::Lift`]).
        [set] drag_presentation(presentation: SortableDragPresentation) => presentation;
        /// Locks the floating drag ghost horizontally to the dragged item's column `x` origin in
        /// [`SortableDragPresentation::Ghost`] (default `false`, unconstrained 2D).
        [some] ghost_lock_x(lock: bool) => ghost_lock_x;
        /// Clamps the floating drag ghost inside the scroll viewport's bounds (falling back to the
        /// list container's bounds when not scrollable) in [`SortableDragPresentation::Ghost`]
        /// (default `false`, unclamped).
        [some] ghost_clamp_to_viewport(clamp: bool) => ghost_clamp_to_viewport;
        /// Controls whether [`Self::build`] mounts the floating drag ghost inside the list/scroll
        /// container (default `true`). Set `false` when mounting the ghost separately via
        /// [`Self::build_ghost`], or prefer [`Self::build_with_ghost`] / [`Self::build_layered`].
        [set] inline_ghost(inline: bool) => inline_ghost;
        /// Sets the default drop-onto-item behaviour for items in this list (default `false`).
        ///
        /// When `true`, pointer-dragging onto the middle 50% band of any non-dragged item targets it
        /// for [`Self::on_drop_onto`] (highlighting the row, hiding the insertion bar, and holding
        /// sibling `Lift` shifts at `0`), while the top and bottom 25% bands reorder before or after
        /// it. Override per row with [`SortableItem::allow_drop_onto`]. Pointer-only: keyboard lift
        /// and `Alt+Arrow` reordering remain unchanged.
        [set] allow_drop_onto(allow: bool) => allow_drop_onto;
        /// Evaluates `f(state, dragged_ids, target_id)` live during target resolution (`Phase::Move`
        /// and `Phase::Up` refresh) in both eager and virtual modes to allow or reject dropping onto
        /// `target_id`. Enables drop-onto checks automatically while honoring per-item
        /// `SortableItem::allow_drop_onto(false)` opt-outs.
        [rc] can_drop_onto(f: impl Fn(&S, &[String], &str) -> bool + 'static) => can_drop_onto;
        /// Overrides the spring used for sibling displacement and drop settling in
        /// [`SortableDragPresentation::Lift`] (defaults to `kit.motion.control`).
        [some] motion(spring: Spring) => motion;
    }

    /// Binds the app's [`SortableState`].
    pub fn state(
        mut self,
        state: &SortableState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut SortableState + 'static,
    ) -> Self {
        self.snapshot.clone_from(state);
        self.access = Some(Rc::new(access));
        self
    }

    /// Called when a single-item pointer drop or keyboard reorder commits a non-no-op move.
    ///
    /// Multi-item drops do not invoke `on_move`; use [`Self::on_move_multi`] when using
    /// [`SortableItem::selected`] or [`Self::virtual_selected`].
    pub fn on_move(self, f: impl Fn(&mut S, SortableMove) + 'static) -> Self {
        self.on_move_tx(move |s, mv, _| f(s, mv))
    }

    /// Called when any single- or multi-item reorder commits a non-no-op move.
    ///
    /// When registered, this receives both single-item and multi-item moves (superseding
    /// [`Self::on_move`]) so callers do not need duplicate plumbing.
    pub fn on_move_multi(self, f: impl Fn(&mut S, SortableMultiMove) + 'static) -> Self {
        self.on_move_multi_tx(move |s, mv, _| f(s, mv))
    }

    /// Called when a single- or multi-item pointer drag is released on the middle band of an item
    /// with drop-onto enabled (via [`Self::allow_drop_onto`], [`Self::can_drop_onto`], or [`SortableItem::allow_drop_onto`]).
    ///
    /// Does not invoke [`Self::on_move`] or [`Self::on_move_multi`].
    pub fn on_drop_onto(self, f: impl Fn(&mut S, SortableDropOnto) + 'static) -> Self {
        self.on_drop_onto_tx(move |s, onto, _| f(s, onto))
    }

    /// Called once when a pointer press crosses drag slop and enters
    /// [`SortablePhase::PointerDragging`] (e.g. to dismiss open popovers or context menus).
    ///
    /// When invoked, [`SortableState::dragging_id`] and [`SortableState::dragging_ids`] already
    /// reflect the active drag.
    pub fn on_drag_start(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_drag_start_tx(move |s, _| f(s))
    }

    builder_setters! {
        /// Like [`Self::on_move`], passing [`Tx`] so the caller can control motion or side effects.
        [rc] on_move_tx(f: impl Fn(&mut S, SortableMove, &mut Tx) + 'static) => on_move;
        /// Like [`Self::on_move_multi`], passing [`Tx`].
        [rc] on_move_multi_tx(f: impl Fn(&mut S, SortableMultiMove, &mut Tx) + 'static) => on_move_multi;
        /// Like [`Self::on_drop_onto`], passing [`Tx`] so the caller can control motion or side
        /// effects.
        [rc] on_drop_onto_tx(f: impl Fn(&mut S, SortableDropOnto, &mut Tx) + 'static) => on_drop_onto;
        /// Like [`Self::on_drag_start`], passing [`Tx`].
        [rc] on_drag_start_tx(f: impl Fn(&mut S, &mut Tx) + 'static) => on_drag_start;
        /// Translates or renames built-in visible and accessible strings (reorder actions, empty-group
        /// placeholder, and screen-reader live-region announcements).
        ///
        /// Returning `None` or a blank string keeps the default text, falling back to
        /// [`rune::Label::MoveUp`] / [`rune::Label::MoveDown`] for reorder actions and English
        /// otherwise.
        [rc] labels(f: impl Fn(SortableLabel<'_>) -> Option<String> + 'static) => labels;
    }

    fn resolve_scroll(&self, is_virtual: bool) -> Option<ScrollSpec> {
        match self.scroll {
            ScrollConfig::Enabled(spec) => Some(spec),
            ScrollConfig::Disabled => None,
            ScrollConfig::Auto => (is_virtual && self.external_scroll_key.is_none()).then(ScrollSpec::default),
        }
    }

    fn build_list_container(&self, list_spring: Spring) -> El {
        let list = col()
            .key(self.key.clone())
            .role(if self.tree { "tree" } else { "list" })
            .w_full()
            .gap(self.group_gap)
            .motion(list_spring);
        match &self.label {
            Some(label) => list.label(label.clone()),
            None => list,
        }
    }

    /// Builds the sortable list element.
    pub fn build(self, k: &Kit) -> El {
        let inline = self.inline_ghost;
        self.build_inner(k, inline, !inline).0
    }

    /// Builds the sortable list and returns any active floating drag ghost separately as
    /// `(list, ghost)` without mounting the ghost inside the list or scroll viewport.
    ///
    /// Mount `ghost` on an outer host outside any external scroll clip (at the window root such
    /// as [`crate::root`], or on an offset panel wrapped with
    /// [`watch_ghost_host`](super::watch_ghost_host)).
    pub fn build_with_ghost(self, k: &Kit) -> (El, Option<El>) {
        self.build_inner(k, false, false)
    }

    /// Like [`Self::build_with_ghost`], pushing any active floating drag ghost onto `layer` for
    /// mounting at the view root with [`crate::root`].
    pub fn build_layered(self, k: &Kit, layer: &mut Vec<El>) -> El {
        let (list, ghost) = self.build_with_ghost(k);
        if let Some(g) = ghost {
            layer.push(g);
        }
        list
    }

    /// Builds only the detached floating drag ghost for the active pointer drag, if any.
    ///
    /// Works standalone (with items/groups and `.drag_presentation(...)` configured) or paired
    /// with an earlier `.inline_ghost(false).build(...)` on the same list key.
    pub fn build_ghost(self, k: &Kit) -> Option<El> {
        build_detached_ghost(
            &self.key,
            self.presentation,
            self.ghost_lock_x,
            self.ghost_clamp_to_viewport,
            self.content,
            &self.snapshot,
            k,
        )
    }

    fn build_inner(mut self, k: &Kit, inline_ghost: bool, cache_detached: bool) -> (El, Option<El>) {
        let is_virtual = matches!(self.content, ListContent::Virtual(_));
        let effective_scroll = self.resolve_scroll(is_virtual);
        let measure = for_list(&self.key);
        let list_spring = self.motion.unwrap_or(k.motion.control);
        let active_scroll_key =
            effective_scroll.map(|_| scroll_viewport_key(&self.key)).or_else(|| self.external_scroll_key.clone());
        measure.configure_host_mode(inline_ghost, effective_scroll.is_some(), self.external_scroll_key.is_some());
        measure.set_ghost_options(GhostOptions {
            lock_x: self.ghost_lock_x.unwrap_or(false),
            clamp_to_viewport: self.ghost_clamp_to_viewport.unwrap_or(false),
        });

        let scroll_opts = ScrollWrapOptions {
            inline_ghost,
            no_scroll_anchor: self.no_scroll_anchor,
            on_viewport_layout: self.on_viewport_layout.take(),
            decorate_viewport: self.decorate_viewport.take(),
        };
        let content = std::mem::replace(&mut self.content, ListContent::Flat(Vec::new()));
        if let ListContent::Virtual(spec) = content {
            let list_base = self.build_list_container(list_spring);
            self.virtual_opts.no_scroll_anchor = self.no_scroll_anchor;
            self.virtual_opts.on_layout = self.on_layout.take();
            let built = build_virtual_list(
                VirtualBuildArgs {
                    list_key: self.key.clone(),
                    tree: self.tree,
                    gap: self.gap,
                    keyboard_mode: self.keyboard_mode,
                    presentation: self.presentation,
                    allow_drop_onto: self.allow_drop_onto,
                    list_spring,
                    snapshot: self.snapshot,
                    access: self.access,
                    on_move: self.on_move,
                    on_move_multi: self.on_move_multi,
                    on_drop_onto: self.on_drop_onto,
                    can_drop_onto: self.can_drop_onto,
                    on_drag_start: self.on_drag_start,
                    labels: self.labels,
                    measure: measure.clone(),
                    active_scroll_key,
                    cache_detached,
                    spec,
                    opts: self.virtual_opts,
                },
                k,
            );
            measure.set_detached_ghost(built.pending_ghost);
            let (inline_el, detached_el) = if inline_ghost { (built.ghost, None) } else { (None, built.ghost) };
            let list = (built.wire_container)(list_base.child(built.body));
            return (wrap_with_scroll(&self.key, list, inline_el, effective_scroll, scroll_opts, &measure), detached_el);
        }

        let (group_cap, static_layout, selected_ids) = match &content {
            ListContent::Flat(items) => (1, flat_static_layout(items), collect_selected_ids_from(items.iter())),
            ListContent::Grouped(groups) => (
                groups.len(),
                grouped_static_layout(groups),
                collect_selected_ids_from(groups.iter().flat_map(|g| g.items.iter())),
            ),
            ListContent::Virtual(_) => unreachable!("handled above"),
        };
        let ctx = BuildCtx {
            measure: &measure,
            scroll_key: &active_scroll_key,
            static_layout: &static_layout,
            selected_ids: &selected_ids,
            list_spring,
            k,
        };
        let mut measured_groups = Vec::with_capacity(group_cap);
        let mut body_children = Vec::with_capacity(group_cap);
        let mut ghost_payload: Option<GhostPayload> = None;

        match content {
            ListContent::Flat(items) => {
                let body_rect = Live::new([0.0; 4]);
                let (group_el, measured_items) =
                    self.build_items_column(None, items, &body_rect, &ctx, &mut ghost_payload);
                measured_groups.push(MeasuredGroup {
                    id: None,
                    label: String::new(),
                    collapsed: false,
                    header_rect: None,
                    body_rect,
                    items: measured_items,
                });
                body_children.push(group_el);
            }
            ListContent::Grouped(groups) => {
                for group in groups {
                    let (group_el, mg) = self.build_group(group, &ctx, &mut ghost_payload);
                    measured_groups.push(mg);
                    body_children.push(group_el);
                }
            }
            ListContent::Virtual(_) => unreachable!("handled above"),
        }

        measure.sync_groups(measured_groups);
        let (ghost_el, pending_ghost) = finalize_eager_ghost(
            &self.key,
            self.presentation,
            ghost_payload,
            &self.snapshot,
            &measure,
            cache_detached,
            k,
        );
        measure.set_detached_ghost(pending_ghost);

        let mut list = self.build_list_container(list_spring).children(body_children);
        if let Some(on_layout) = self.on_layout.take() {
            list = list.chain_on_layout_handler(on_layout);
        }
        if matches!(self.snapshot.phase(), SortablePhase::PointerDragging { .. })
            && let Some(access) = self.access.take()
        {
            measure.set_pointer_dragging(true);
            list = wire_scroll_resync_handler(
                list,
                DragHandlers {
                    list_key: self.key.clone(),
                    state: access,
                    on_move: self.on_move.take(),
                    on_move_multi: self.on_move_multi.take(),
                    on_drop_onto: self.on_drop_onto.take(),
                    can_drop_onto: self.can_drop_onto.take(),
                    on_drag_start: self.on_drag_start.take(),
                    labels: self.labels.take(),
                    measure: measure.clone(),
                    scroll_key: active_scroll_key,
                    presentation: self.presentation,
                    keyboard_mode: self.keyboard_mode,
                },
            );
        } else {
            measure.reset_scroll_resync();
        }

        let (inline_el, detached_el) = if inline_ghost { (ghost_el, None) } else { (None, ghost_el) };
        (wrap_with_scroll(&self.key, list, inline_el, effective_scroll, scroll_opts, &measure), detached_el)
    }

    fn build_group(
        &self,
        group: SortableGroup,
        ctx: &BuildCtx<'_>,
        ghost_payload: &mut Option<GhostPayload>,
    ) -> (El, MeasuredGroup) {
        let (k, gid, glabel, collapsed) = (ctx.k, group.id, group.label, group.collapsed);
        let (header_rect, body_rect) = (Live::new([0.0; 4]), Live::new([0.0; 4]));

        let target_on_header = !self.snapshot.is_target_noop()
            && self.snapshot.target().is_some_and(|t| t.on_header && t.group.as_deref() == Some(gid.as_str()));
        let header_el =
            build_group_header_el(&self.key, &gid, &glabel, group.header, &header_rect, target_on_header, k);

        let (items_el, measured_items) = if collapsed {
            let m_items = group
                .items
                .into_iter()
                .map(|it| MeasuredItem {
                    id: it.id,
                    label: it.label,
                    rect: Live::new([0.0; 4]),
                    allow_drop_onto: false,
                })
                .collect();
            (None, m_items)
        } else if group.items.is_empty() {
            let targeted =
                self.snapshot.target().is_some_and(|t| !t.on_header && t.group.as_deref() == Some(gid.as_str()));
            let empty_wrap = build_empty_group_el(
                &self.key,
                &gid,
                group.empty_placeholder,
                self.labels.as_ref(),
                &body_rect,
                targeted,
                k,
            );
            (Some(empty_wrap), Vec::new())
        } else {
            let (items_col, m_items) =
                self.build_items_column(Some(gid.as_str()), group.items, &body_rect, ctx, ghost_payload);
            (Some(items_col), m_items)
        };

        let mg = MeasuredGroup {
            id: Some(gid.clone()),
            label: glabel.clone(),
            collapsed,
            header_rect: Some(header_rect),
            body_rect,
            items: measured_items,
        };

        let mut group_col =
            col().key(group_key(&self.key, &gid)).role("group").label(glabel).w_full().gap(self.gap).child(header_el);
        if let Some(desc) = group.description {
            group_col = group_col.description(desc);
        }
        if let Some(items_el) = items_el {
            group_col = group_col.child(items_el);
        }
        (group_col, mg)
    }

    fn build_items_column(
        &self,
        group_id: Option<&str>,
        items: Vec<SortableItem>,
        body_rect: &Live<[f32; 4]>,
        ctx: &BuildCtx<'_>,
        ghost_payload: &mut Option<GhostPayload>,
    ) -> (El, Vec<MeasuredItem>) {
        let BuildCtx { measure, scroll_key, static_layout, selected_ids, list_spring, k } = *ctx;
        let count = items.len();
        let mut measured_items = Vec::with_capacity(count);
        let mut children = Vec::with_capacity(count);

        let active_target = self
            .snapshot
            .target()
            .filter(|t| !t.on_header && t.group.as_deref() == group_id && !self.snapshot.is_target_noop());
        let held = self.snapshot.is_held();
        let lifted_kbd_id = self.snapshot.keyboard_lifted_id();
        let pointer_drag_id = match self.snapshot.phase() {
            SortablePhase::PointerDragging { item_id, .. } => Some(item_id.as_str()),
            _ => None,
        };
        let drag_count = if pointer_drag_id.is_some() { self.snapshot.dragging_ids().len() } else { 0 };
        let show_drop_bar = match self.presentation {
            SortableDragPresentation::Lift => lifted_kbd_id.is_some() || drag_count > 1,
            SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Indicator => true,
        };

        let default_drop_onto = self.allow_drop_onto || self.can_drop_onto.is_some();
        for (index, item) in items.into_iter().enumerate() {
            let allow_drop_onto = item.allow_drop_onto.unwrap_or(default_drop_onto);
            let rect = Live::new([0.0; 4]);
            measured_items.push(MeasuredItem {
                id: item.id.clone(),
                label: item.label.clone(),
                rect: rect.clone(),
                allow_drop_onto,
            });

            let is_pointer_dragged = pointer_drag_id == Some(item.id.as_str());
            let is_in_drag_group = pointer_drag_id.is_some() && self.snapshot.is_dragging(&item.id);
            let is_drop_onto_target = allow_drop_onto
                && !is_in_drag_group
                && pointer_drag_id.is_some()
                && self.snapshot.is_drop_onto_target(group_id, &item.id);
            let is_kbd_lifted = lifted_kbd_id == Some(item.id.as_str());

            let has_handle = item.content.has_handle();
            let handle = if has_handle {
                if let Some(ref access) = self.access {
                    let drag_ids = if item.selected { selected_ids.clone() } else { None };
                    build_item_handle(
                        ItemBindCtx {
                            list_key: &self.key,
                            group_id: group_id.map(str::to_owned),
                            index,
                            item_id: item.id.clone(),
                            item_label: item.label.clone(),
                            drag_ids,
                            draggable: item.draggable,
                            held,
                            is_kbd_lifted,
                            keyboard_mode: self.keyboard_mode,
                            presentation: self.presentation,
                            access,
                            on_move: &self.on_move,
                            on_move_multi: &self.on_move_multi,
                            on_drop_onto: &self.on_drop_onto,
                            can_drop_onto: &self.can_drop_onto,
                            on_drag_start: &self.on_drag_start,
                            labels: &self.labels,
                            measure,
                            scroll_key,
                            static_layout,
                        },
                        k.c.border_focus,
                    )
                } else {
                    SortableHandle::inert()
                }
            } else {
                SortableHandle::inert()
            };
            let content = item.content.into_el(handle);

            if is_pointer_dragged && matches!(self.presentation, SortableDragPresentation::Ghost { .. }) {
                *ghost_payload = Some(match item.ghost {
                    Some(custom) => GhostPayload { content: custom.into_el(), is_custom: true },
                    None => GhostPayload { content: content.clone(), is_custom: false },
                });
            }

            let inner = style_item_inner(
                content,
                ItemStyleCtx {
                    list_key: &self.key,
                    item_id: &item.id,
                    group_id,
                    index,
                    gap: self.gap,
                    drag_count,
                    presentation: self.presentation,
                    list_spring,
                    snapshot: &self.snapshot,
                    is_pointer_dragged,
                    is_in_drag_group,
                    is_drop_onto_target,
                    is_kbd_lifted,
                    hide_inline_lift: false,
                },
                k,
            );

            let mut slot = apply_item_slot_a11y(
                el().key(item_key(&self.key, &item.id)),
                self.tree,
                item.label.clone(),
                item.description,
                item.selected,
                item.level,
                item.expanded,
                item.position_in_set,
                (index + 1, count),
            )
            .w_full()
            .drawn_rect_into(&rect)
            .child(inner);

            slot = attach_item_press_handlers(
                slot,
                item.on_press,
                item.on_double_press,
                !has_handle && self.access.is_some() && self.keyboard_mode != SortableKeyboardMode::Disabled,
                k,
            );

            if show_drop_bar {
                slot = attach_drop_indicator(slot, &self.key, self.gap, index, count, active_target, k);
            }

            if let Some(ref access) = self.access {
                if has_handle {
                    if held {
                        slot = wire_handle_slot_guard(slot, access, measure);
                    }
                } else {
                    let drag_ids = if item.selected { selected_ids.clone() } else { None };
                    slot = wire_item_handlers(
                        slot,
                        ItemBindCtx {
                            list_key: &self.key,
                            group_id: group_id.map(str::to_owned),
                            index,
                            item_id: item.id,
                            item_label: item.label,
                            drag_ids,
                            draggable: item.draggable,
                            held,
                            is_kbd_lifted,
                            keyboard_mode: self.keyboard_mode,
                            presentation: self.presentation,
                            access,
                            on_move: &self.on_move,
                            on_move_multi: &self.on_move_multi,
                            on_drop_onto: &self.on_drop_onto,
                            can_drop_onto: &self.can_drop_onto,
                            on_drag_start: &self.on_drag_start,
                            labels: &self.labels,
                            measure,
                            scroll_key,
                            static_layout,
                        },
                    );
                }
            }

            children.push(slot);
        }

        let body_key = match group_id {
            Some(gid) => format!("{}-body-{gid}", self.key),
            None => format!("{}-body", self.key),
        };
        let body = col().key(body_key).w_full().gap(self.gap).drawn_rect_into(body_rect).children(children);
        (body, measured_items)
    }
}
