//! General-purpose grouped/flat/virtualized sortable list component built on [`SortableState`].

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, Live, ScrollSpec, Spring, Tx, col, el, text};

use super::handlers::{
    DragStartHandler, DropOntoHandler, ItemBindCtx, MoveHandler, MultiMoveHandler, StateAccess,
    wire_item_handlers,
};
pub use super::items::{
    DEFAULT_GHOST_OPACITY, DEFAULT_GHOST_SOURCE_OPACITY, SortableDragPresentation, SortableGroup,
    SortableItem, drag_count_badge_key, drag_ghost_key, group_header_key, group_key, item_key,
    scroll_viewport_key,
};
use super::items::{
    DROP_TARGET_BORDER_WIDTH, DROP_TARGET_FILL_ALPHA, ItemStyleCtx, attach_drop_indicator,
    build_ghost_el, collect_selected_ids_from, flat_static_layout, grouped_static_layout,
    style_item_inner, wrap_with_scroll,
};
use super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::layout::SortableLayout;
use super::machine::{
    SortableDropOnto, SortableKeyboardMode, SortableMove, SortableMultiMove, SortablePhase,
    SortableState,
};
use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure, for_list};
use super::virtual_rows::{VirtualBuildArgs, VirtualOptions, VirtualSpec, build_virtual_list};
use crate::Kit;

enum ScrollConfig {
    /// Default: non-virtual lists are unclipped; virtual lists auto-enable a built-in vertical
    /// scroll viewport unless [`SortableList::scroll_viewport_key`] is provided.
    Auto,
    /// Caller explicitly opted into a built-in vertical scroll viewport.
    Enabled(ScrollSpec),
    /// Caller explicitly passed `.scrollable(false)`.
    Disabled,
}

enum ListContent<S: 'static> {
    Flat(Vec<SortableItem>),
    Grouped(Vec<SortableGroup>),
    Virtual(VirtualSpec<S>),
}

/// A general-purpose sortable list supporting mixed item heights, flat virtualized rows
/// ([`Self::virtual_rows`]), pointer drag with lifted or ghost visual presentation and
/// display-frame-paced edge auto-scroll, accessible keyboard reordering with live ARIA
/// announcements, and cross-group moves (including into empty groups and onto group headers).
pub struct SortableList<S: 'static> {
    key: String,
    label: Option<String>,
    content: ListContent<S>,
    virtual_opts: VirtualOptions<S>,
    gap: f32,
    group_gap: f32,
    scroll: ScrollConfig,
    external_scroll_key: Option<String>,
    keyboard_mode: SortableKeyboardMode,
    presentation: SortableDragPresentation,
    allow_drop_onto: bool,
    motion: Option<Spring>,
    snapshot: SortableState,
    access: Option<StateAccess<S>>,
    on_move: Option<MoveHandler<S>>,
    on_move_multi: Option<MultiMoveHandler<S>>,
    on_drop_onto: Option<DropOntoHandler<S>>,
    on_drag_start: Option<DragStartHandler<S>>,
    labels: Option<LabelsFn>,
}

impl<S: 'static> SortableList<S> {
    /// Creates a sortable list keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            content: ListContent::Flat(Vec::new()),
            virtual_opts: VirtualOptions::default(),
            gap: 4.0,
            group_gap: 12.0,
            scroll: ScrollConfig::Auto,
            external_scroll_key: None,
            keyboard_mode: SortableKeyboardMode::Standard,
            presentation: SortableDragPresentation::default(),
            allow_drop_onto: false,
            motion: None,
            snapshot: SortableState::default(),
            access: None,
            on_move: None,
            on_move_multi: None,
            on_drop_onto: None,
            on_drag_start: None,
            labels: None,
        }
    }

    /// Accessible label for the list container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Populates a flat (ungrouped) sortable list.
    pub fn items(mut self, items: impl IntoIterator<Item = SortableItem>) -> Self {
        match &mut self.content {
            ListContent::Flat(v) => v.extend(items),
            ListContent::Grouped(_) | ListContent::Virtual(_) => {
                self.content = ListContent::Flat(items.into_iter().collect());
            }
        }
        self
    }

    /// Appends one item to a flat (ungrouped) sortable list.
    pub fn item(mut self, item: SortableItem) -> Self {
        match &mut self.content {
            ListContent::Flat(v) => v.push(item),
            ListContent::Grouped(_) | ListContent::Virtual(_) => {
                self.content = ListContent::Flat(vec![item]);
            }
        }
        self
    }

    /// Populates a grouped sortable list.
    pub fn groups(mut self, groups: impl IntoIterator<Item = SortableGroup>) -> Self {
        match &mut self.content {
            ListContent::Grouped(v) => v.extend(groups),
            ListContent::Flat(_) | ListContent::Virtual(_) => {
                self.content = ListContent::Grouped(groups.into_iter().collect());
            }
        }
        self
    }

    /// Appends one group to a grouped sortable list.
    pub fn group(mut self, group: SortableGroup) -> Self {
        match &mut self.content {
            ListContent::Grouped(v) => v.push(group),
            ListContent::Flat(_) | ListContent::Virtual(_) => {
                self.content = ListContent::Grouped(vec![group]);
            }
        }
        self
    }

    /// Populates a flat virtualized sortable list backed by [`El::virtual_rows`], building only
    /// rows inside the mounted scroll window (replaces any eager items or groups).
    ///
    /// - `count`: total number of rows (`0..count`).
    /// - `estimated_row_height`: uniform height estimate in points for unvisited rows (or supply
    ///   exact per-row heights with [`Self::virtual_row_heights`]).
    /// - `id_fn`: returns the stable item id for row `i` from window state `&S`.
    /// - `build_row`: lazily builds the [`SortableItem`] for row `i` only when mounted.
    ///
    /// When neither [`Self::scrollable`], [`Self::scroll`], nor [`Self::scroll_viewport_key`] is
    /// configured, the built-in vertical scroll viewport is enabled automatically (matching
    /// [`Table`](crate::Table)). Callers can still override scroll settings or attach an external
    /// viewport via [`Self::scroll_viewport_key`] and [`watch_scroll_viewport`](super::watch_scroll_viewport).
    ///
    /// Hierarchical trees flatten to indexed rows and can control nesting per row via
    /// [`SortableItem::allow_drop_onto`]. For multi-item drags that include offscreen selected
    /// rows, pair with [`Self::virtual_selected`].
    pub fn virtual_rows(
        mut self,
        count: usize,
        estimated_row_height: f32,
        id_fn: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build_row: impl Fn(&S, usize) -> SortableItem + 'static,
    ) -> Self {
        self.content = ListContent::Virtual(VirtualSpec {
            count,
            estimated_row_height,
            id_fn: Rc::new(id_fn),
            build_row: Rc::new(build_row),
        });
        self
    }

    /// Forwards per-row known heights to [`El::virtual_row_heights`] for a virtualized list.
    ///
    /// Return either an `f32` or `Option<f32>` (`None` falls back to `estimated_row_height`). May
    /// be called before or after [`Self::virtual_rows`].
    pub fn virtual_row_heights<H: Into<Option<f32>>>(
        mut self,
        height: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        self.virtual_opts.heights = Some(Rc::new(move |s, i| height(s, i).into()));
        self
    }

    /// Forwards `(overscan, edge)` viewport multipliers to [`El::virtual_overscan`] for a
    /// virtualized list. Non-finite inputs are ignored. May be called before or after
    /// [`Self::virtual_rows`].
    pub fn virtual_overscan(mut self, overscan: f32, edge: f32) -> Self {
        if overscan.is_finite() && edge.is_finite() {
            self.virtual_opts.overscan = Some((overscan, edge));
        }
        self
    }

    /// Forwards a key-version hash to [`El::virtual_rows_version`] so unchanged large lists skip
    /// calling `id_fn` for every row on commit. Bump `version` whenever rows are reordered or
    /// replaced without changing `count`. May be called before or after [`Self::virtual_rows`].
    pub fn virtual_rows_version(mut self, version: impl Hash) -> Self {
        let mut h = DefaultHasher::new();
        version.hash(&mut h);
        self.virtual_opts.version = Some(h.finish());
        self
    }

    /// Supplies an offscreen selection predicate for multi-item drags in [`Self::virtual_rows`]
    /// mode so [`Self::on_move_multi`] includes selected rows scrolled outside the mounted window
    /// without allocating an ID `Vec` every frame.
    ///
    /// Evaluated on mounted rows and scanned once across `0..count` on pointer down when starting
    /// a drag from a selected row. May be called before or after [`Self::virtual_rows`].
    pub fn virtual_selected(mut self, selected: impl Fn(&S, usize) -> bool + 'static) -> Self {
        self.virtual_opts.selected = Some(Rc::new(selected));
        self
    }

    /// Vertical gap between items in points (default `4.0`).
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = points.max(0.0);
        self
    }

    /// Vertical gap between groups in points (default `12.0`).
    pub fn group_gap(mut self, points: f32) -> Self {
        self.group_gap = points.max(0.0);
        self
    }

    /// Wraps the list in a built-in vertical scroll viewport wired for edge auto-scroll.
    ///
    /// Passing `false` explicitly disables the built-in scroll viewport (including the automatic
    /// viewport enabled by [`Self::virtual_rows`]).
    pub fn scrollable(mut self, on: bool) -> Self {
        self.scroll =
            if on { ScrollConfig::Enabled(ScrollSpec::default()) } else { ScrollConfig::Disabled };
        self
    }

    /// Wraps the list in a built-in vertical scroll viewport with custom `ScrollSpec`, wired for
    /// edge auto-scroll.
    pub fn scroll(mut self, spec: ScrollSpec) -> Self {
        self.scroll = ScrollConfig::Enabled(spec);
        self
    }

    /// Targets an enclosing app-owned scroll viewport keyed `viewport_key` for edge auto-scroll.
    /// Wrap that scroll viewport with [`watch_scroll_viewport`](super::watch_scroll_viewport).
    pub fn scroll_viewport_key(mut self, viewport_key: impl Into<String>) -> Self {
        self.external_scroll_key = Some(viewport_key.into());
        self
    }

    /// Configures keyboard reorder mode (default [`SortableKeyboardMode::Standard`]).
    pub fn keyboard_mode(mut self, mode: SortableKeyboardMode) -> Self {
        self.keyboard_mode = mode;
        self
    }

    /// Configures how pointer-dragged items are presented (default
    /// [`SortableDragPresentation::Lift`]).
    pub fn drag_presentation(mut self, presentation: SortableDragPresentation) -> Self {
        self.presentation = presentation;
        self
    }

    /// Sets the default drop-onto-item behaviour for items in this list (default `false`).
    ///
    /// When `true`, pointer-dragging onto the middle 50% band of any non-dragged item targets it
    /// for [`Self::on_drop_onto`] (highlighting the row, hiding the insertion bar, and holding
    /// sibling `Lift` shifts at `0`), while the top and bottom 25% bands reorder before or after
    /// it. Override per row with [`SortableItem::allow_drop_onto`]. Pointer-only: keyboard lift
    /// and `Alt+Arrow` reordering remain unchanged.
    pub fn allow_drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = allow;
        self
    }

    /// Overrides the spring used for sibling displacement and drop settling in
    /// [`SortableDragPresentation::Lift`] (defaults to `kit.motion.control`).
    pub fn motion(mut self, spring: Spring) -> Self {
        self.motion = Some(spring);
        self
    }

    /// Binds the app's [`SortableState`].
    pub fn state(
        mut self,
        state: &SortableState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut SortableState + 'static,
    ) -> Self {
        self.snapshot = state.clone();
        self.access = Some(Rc::new(access));
        self
    }

    /// Called when a single-item pointer drop or keyboard reorder commits a non-no-op move.
    ///
    /// Multi-item drops do not invoke `on_move`; use [`Self::on_move_multi`] when using
    /// [`SortableItem::selected`] or [`Self::virtual_selected`].
    pub fn on_move(mut self, f: impl Fn(&mut S, SortableMove) + 'static) -> Self {
        self.on_move = Some(Rc::new(move |s, mv, _| f(s, mv)));
        self
    }

    /// Like [`Self::on_move`], passing [`Tx`] so the caller can control motion or side effects.
    pub fn on_move_tx(mut self, f: impl Fn(&mut S, SortableMove, &mut Tx) + 'static) -> Self {
        self.on_move = Some(Rc::new(f));
        self
    }

    /// Called when any single- or multi-item reorder commits a non-no-op move.
    ///
    /// When registered, this receives both single-item and multi-item moves (superseding
    /// [`Self::on_move`]) so callers do not need duplicate plumbing.
    pub fn on_move_multi(mut self, f: impl Fn(&mut S, SortableMultiMove) + 'static) -> Self {
        self.on_move_multi = Some(Rc::new(move |s, mv, _| f(s, mv)));
        self
    }

    /// Like [`Self::on_move_multi`], passing [`Tx`].
    pub fn on_move_multi_tx(
        mut self,
        f: impl Fn(&mut S, SortableMultiMove, &mut Tx) + 'static,
    ) -> Self {
        self.on_move_multi = Some(Rc::new(f));
        self
    }

    /// Called when a single- or multi-item pointer drag is released on the middle band of an item
    /// with drop-onto enabled (via [`Self::allow_drop_onto`] or [`SortableItem::allow_drop_onto`]).
    ///
    /// Does not invoke [`Self::on_move`] or [`Self::on_move_multi`].
    pub fn on_drop_onto(mut self, f: impl Fn(&mut S, SortableDropOnto) + 'static) -> Self {
        self.on_drop_onto = Some(Rc::new(move |s, onto, _| f(s, onto)));
        self
    }

    /// Like [`Self::on_drop_onto`], passing [`Tx`] so the caller can control motion or side
    /// effects.
    pub fn on_drop_onto_tx(
        mut self,
        f: impl Fn(&mut S, SortableDropOnto, &mut Tx) + 'static,
    ) -> Self {
        self.on_drop_onto = Some(Rc::new(f));
        self
    }

    /// Called once when a pointer press crosses drag slop and enters
    /// [`SortablePhase::PointerDragging`] (e.g. to dismiss open popovers or context menus).
    ///
    /// When invoked, [`SortableState::dragging_id`] and [`SortableState::dragging_ids`] already
    /// reflect the active drag.
    pub fn on_drag_start(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_drag_start = Some(Rc::new(move |s, _| f(s)));
        self
    }

    /// Like [`Self::on_drag_start`], passing [`Tx`].
    pub fn on_drag_start_tx(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_drag_start = Some(Rc::new(f));
        self
    }

    /// Translates or renames built-in visible and accessible strings (reorder actions, empty-group
    /// placeholder, and screen-reader live-region announcements).
    ///
    /// Returning `None` or a blank string keeps the default text, falling back to
    /// [`rune::Label::MoveUp`] / [`rune::Label::MoveDown`] for reorder actions and English
    /// otherwise.
    pub fn labels(mut self, f: impl Fn(SortableLabel<'_>) -> Option<String> + 'static) -> Self {
        self.labels = Some(Rc::new(f));
        self
    }

    fn resolve_scroll(&self, is_virtual: bool) -> Option<ScrollSpec> {
        match self.scroll {
            ScrollConfig::Enabled(spec) => Some(spec),
            ScrollConfig::Disabled => None,
            ScrollConfig::Auto => {
                (is_virtual && self.external_scroll_key.is_none()).then(ScrollSpec::default)
            }
        }
    }

    /// Builds the sortable list element.
    pub fn build(mut self, k: &Kit) -> El {
        let is_virtual = matches!(self.content, ListContent::Virtual(_));
        let effective_scroll = self.resolve_scroll(is_virtual);
        let measure = for_list(&self.key);
        let list_spring = self.motion.unwrap_or(k.motion.control);
        let active_scroll_key = if effective_scroll.is_some() {
            Some(scroll_viewport_key(&self.key))
        } else {
            self.external_scroll_key.clone()
        };
        measure.set_host_is_scrolled(effective_scroll.is_none() && self.external_scroll_key.is_some());

        let content = std::mem::replace(&mut self.content, ListContent::Flat(Vec::new()));
        if let ListContent::Virtual(spec) = content {
            let built = build_virtual_list(
                VirtualBuildArgs {
                    list_key: self.key.clone(),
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
                    on_drag_start: self.on_drag_start,
                    labels: self.labels,
                    measure: measure.clone(),
                    active_scroll_key,
                    spec,
                    opts: self.virtual_opts,
                },
                k,
            );
            let mut list = col()
                .key(self.key.clone())
                .role("list")
                .w_full()
                .gap(self.group_gap)
                .motion(list_spring)
                .child(built.body);
            if let Some(ref label) = self.label {
                list = list.label(label.clone());
            }
            list = (built.wire_container)(list);
            return wrap_with_scroll(&self.key, list, built.ghost, effective_scroll, &measure);
        }

        let mut measured_groups = Vec::new();
        let (static_layout, selected_ids) = match &content {
            ListContent::Flat(items) => (flat_static_layout(items), collect_selected_ids_from(items.iter())),
            ListContent::Grouped(groups) => (
                grouped_static_layout(groups),
                collect_selected_ids_from(groups.iter().flat_map(|g| g.items.iter())),
            ),
            ListContent::Virtual(_) => unreachable!("handled above"),
        };
        let mut body_children = Vec::new();
        let mut ghost_content: Option<El> = None;

        match content {
            ListContent::Flat(items) => {
                let body_rect = Live::new([0.0; 4]);
                let (group_el, measured_items) = self.build_items_column(
                    None,
                    items,
                    &body_rect,
                    &measure,
                    &active_scroll_key,
                    &static_layout,
                    &selected_ids,
                    list_spring,
                    &mut ghost_content,
                    k,
                );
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
                    let (group_el, mg) = self.build_group(
                        group,
                        &measure,
                        &active_scroll_key,
                        &static_layout,
                        &selected_ids,
                        list_spring,
                        &mut ghost_content,
                        k,
                    );
                    measured_groups.push(mg);
                    body_children.push(group_el);
                }
            }
            ListContent::Virtual(_) => unreachable!("handled above"),
        }

        measure.sync_groups(measured_groups);

        let ghost_el = match (self.presentation, ghost_content) {
            (SortableDragPresentation::Ghost { opacity, .. }, Some(content)) => {
                measure.update_ghost_offset(self.snapshot.ghost_position());
                Some(build_ghost_el(&self.key, content, opacity, &self.snapshot, &measure, k))
            }
            _ => None,
        };

        let mut list = col()
            .key(self.key.clone())
            .role("list")
            .w_full()
            .gap(self.group_gap)
            .motion(list_spring)
            .children(body_children);
        if let Some(ref label) = self.label {
            list = list.label(label.clone());
        }

        wrap_with_scroll(&self.key, list, ghost_el, effective_scroll, &measure)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_group(
        &self,
        group: SortableGroup,
        measure: &Rc<SortableMeasure>,
        active_scroll_key: &Option<String>,
        static_layout: &SortableLayout,
        selected_ids: &Option<Rc<Vec<String>>>,
        list_spring: Spring,
        ghost_content: &mut Option<El>,
        k: &Kit,
    ) -> (El, MeasuredGroup) {
        let gid = group.id;
        let glabel = group.label;
        let collapsed = group.collapsed;
        let header_rect = Live::new([0.0; 4]);
        let body_rect = Live::new([0.0; 4]);

        let target_on_header = !self.snapshot.is_target_noop()
            && self
                .snapshot
                .target()
                .is_some_and(|t| t.on_header && t.group.as_deref() == Some(gid.as_str()));

        let header_content = group.header.unwrap_or_else(|| {
            el().w_full()
                .px(8.0)
                .py(4.0)
                .child(text(&glabel).font(k.ty.small_medium).color(k.c.text_muted))
        });
        let mut header_el = el()
            .key(group_header_key(&self.key, &gid))
            .w_full()
            .radius(k.radius.sm)
            .drawn_rect_into(&header_rect)
            .child(header_content);
        if target_on_header {
            header_el = header_el
                .fill(k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
                .border(DROP_TARGET_BORDER_WIDTH, k.c.border_focus);
        }

        let (items_el, measured_items) = if collapsed {
            let m_items: Vec<MeasuredItem> = group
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
            let targeted = self
                .snapshot
                .target()
                .is_some_and(|t| !t.on_header && t.group.as_deref() == Some(gid.as_str()));
            let placeholder = group.empty_placeholder.unwrap_or_else(|| {
                el().w_full()
                    .min_h(36.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(k.radius.sm)
                    .border(1.0, k.c.border_muted)
                    .child(
                        text(resolve_label(self.labels.as_ref(), SortableLabel::DropItemsHere))
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                    )
            });
            let mut empty_wrap = el()
                .key(format!("{}-empty-{gid}", self.key))
                .w_full()
                .radius(k.radius.sm)
                .drawn_rect_into(&body_rect)
                .child(placeholder);
            if targeted {
                empty_wrap = empty_wrap.fill(k.c.bg_accent.alpha(0.12)).border(1.5, k.c.border_focus);
            }
            (Some(empty_wrap), Vec::new())
        } else {
            let (items_col, m_items) = self.build_items_column(
                Some(gid.as_str()),
                group.items,
                &body_rect,
                measure,
                active_scroll_key,
                static_layout,
                selected_ids,
                list_spring,
                ghost_content,
                k,
            );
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

        let mut group_col = col()
            .key(group_key(&self.key, &gid))
            .role("group")
            .label(glabel)
            .w_full()
            .gap(self.gap)
            .child(header_el);
        if let Some(items_el) = items_el {
            group_col = group_col.child(items_el);
        }
        (group_col, mg)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_items_column(
        &self,
        group_id: Option<&str>,
        items: Vec<SortableItem>,
        body_rect: &Live<[f32; 4]>,
        measure: &Rc<SortableMeasure>,
        scroll_key: &Option<String>,
        static_layout: &SortableLayout,
        selected_ids: &Option<Rc<Vec<String>>>,
        list_spring: Spring,
        ghost_content: &mut Option<El>,
        k: &Kit,
    ) -> (El, Vec<MeasuredItem>) {
        let count = items.len();
        let mut measured_items = Vec::with_capacity(count);
        let mut children = Vec::with_capacity(count);

        let active_target = self.snapshot.target().filter(|t| {
            !t.on_header && t.group.as_deref() == group_id && !self.snapshot.is_target_noop()
        });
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

        for (index, item) in items.into_iter().enumerate() {
            let allow_drop_onto = item.allow_drop_onto.unwrap_or(self.allow_drop_onto);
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

            if is_pointer_dragged && matches!(self.presentation, SortableDragPresentation::Ghost { .. }) {
                *ghost_content = Some(item.content.clone());
            }

            let inner = style_item_inner(
                item.content,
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

            let mut slot = el()
                .key(item_key(&self.key, &item.id))
                .role("listitem")
                .label(item.label.clone())
                .position_in_set(index + 1, count)
                .w_full()
                .drawn_rect_into(&rect)
                .child(inner);

            if show_drop_bar {
                slot = attach_drop_indicator(slot, &self.key, self.gap, index, count, active_target, k);
            }

            if let Some(ref access) = self.access {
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
                        held,
                        is_kbd_lifted,
                        keyboard_mode: self.keyboard_mode,
                        presentation: self.presentation,
                        access,
                        on_move: &self.on_move,
                        on_move_multi: &self.on_move_multi,
                        on_drop_onto: &self.on_drop_onto,
                        on_drag_start: &self.on_drag_start,
                        labels: &self.labels,
                        measure,
                        scroll_key,
                        static_layout,
                    },
                );
            }

            children.push(slot);
        }

        let body_key = match group_id {
            Some(gid) => format!("{}-body-{gid}", self.key),
            None => format!("{}-body", self.key),
        };
        let body = col()
            .key(body_key)
            .w_full()
            .gap(self.gap)
            .drawn_rect_into(body_rect)
            .children(children);
        (body, measured_items)
    }
}

