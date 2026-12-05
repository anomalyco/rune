//! General-purpose grouped/flat sortable list component built on [`SortableState`].

use std::rc::Rc;

use rune::{Anim, El, Live, MotionIntent, ScrollSpec, Spring, Transition, Tx, col, el, text};

use super::handlers::{
    DragStartHandler, DropOntoHandler, ItemBindCtx, MoveHandler, MultiMoveHandler, StateAccess,
    wire_item_handlers,
};
use super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::layout::{SortableGroupLayout, SortableItemLayout, SortableLayout};
use super::machine::{
    SortableDropOnto, SortableKeyboardMode, SortableMove, SortableMultiMove, SortablePhase,
    SortableState,
};
use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure, for_list, watch_scroll_inner};
use crate::Kit;

/// Default opacity of the floating dragged copy in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_OPACITY: f32 = 0.95;
/// Default opacity of the dimmed source slot in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_SOURCE_OPACITY: f32 = 0.5;
/// Opacity used for dimmed source rows in [`SortableDragPresentation::Indicator`] and secondary
/// selected rows left in place during a multi-item [`SortableDragPresentation::Lift`] drag.
const DIMMED_ROW_OPACITY: f32 = 0.45;
/// Background tint alpha for highlighted drop targets (group headers and drop-onto items).
const DROP_TARGET_FILL_ALPHA: f32 = 0.14;
/// Focus-border width in points for highlighted drop targets (group headers and drop-onto items).
const DROP_TARGET_BORDER_WIDTH: f32 = 1.5;

/// How a pointer-dragged item is presented while dragging in a [`SortableList`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum SortableDragPresentation {
    /// Lift the dragged item directly out of the list (the
    /// [`SidebarRow::reorder`](crate::SidebarRow::reorder) look): it follows the pointer while
    /// raised and elevated, neighbouring items spring aside to open the landing gap, and on drop
    /// the item settles into its new slot on the list's spring (landing at once under Reduce
    /// Motion).
    #[default]
    Lift,
    /// Keep the dimmed source item in its original slot and draw the 2-point insertion bar at the
    /// landing gap (no sibling motion), while drawing a raised, elevated copy of the item at the
    /// pointer's grab offset.
    Ghost {
        /// Opacity of the raised copy following the pointer (`0.0..=1.0`, default `0.95`).
        opacity: f32,
        /// Opacity of the dimmed source slot left in place (`0.0..=1.0`, default `0.5`).
        source_opacity: f32,
    },
    /// Indicator-only presentation: dim the item in place (`opacity(0.45)`) and draw only the
    /// 2-point insertion bar at the landing gap, with no floating copy or sibling motion.
    Indicator,
}

impl SortableDragPresentation {
    /// Creates [`Self::Ghost`] with the default `0.95` copy opacity and `0.5` dimmed source
    /// opacity.
    pub const fn ghost() -> Self {
        Self::Ghost {
            opacity: DEFAULT_GHOST_OPACITY,
            source_opacity: DEFAULT_GHOST_SOURCE_OPACITY,
        }
    }

    /// Creates [`Self::Ghost`] with custom `opacity` (copy) and `source_opacity` (dimmed slot),
    /// each clamped to `0.0..=1.0`.
    pub fn ghost_with(opacity: f32, source_opacity: f32) -> Self {
        let clamp = |v: f32, fallback: f32| {
            if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback }
        };
        Self::Ghost {
            opacity: clamp(opacity, DEFAULT_GHOST_OPACITY),
            source_opacity: clamp(source_opacity, DEFAULT_GHOST_SOURCE_OPACITY),
        }
    }
}

/// Stable element key for an item slot inside a [`SortableList`] keyed `list_key`.
pub fn item_key(list_key: &str, item_id: &str) -> String {
    format!("{list_key}-item-{item_id}")
}

/// Stable element key for a group container inside a [`SortableList`] keyed `list_key`.
pub fn group_key(list_key: &str, group_id: &str) -> String {
    format!("{list_key}-group-{group_id}")
}

/// Stable element key for a group header inside a [`SortableList`] keyed `list_key`.
pub fn group_header_key(list_key: &str, group_id: &str) -> String {
    format!("{list_key}-header-{group_id}")
}

/// Stable element key for the built-in scroll viewport of a [`SortableList`] keyed `list_key`.
pub fn scroll_viewport_key(list_key: &str) -> String {
    format!("{list_key}-scroll")
}

/// Stable element key for the floating ghost copy in [`SortableDragPresentation::Ghost`] inside a
/// [`SortableList`] keyed `list_key`.
pub fn drag_ghost_key(list_key: &str) -> String {
    format!("{list_key}-ghost")
}

/// Stable element key for the count badge shown during a multi-item drag inside a
/// [`SortableList`] keyed `list_key`.
pub fn drag_count_badge_key(list_key: &str) -> String {
    format!("{list_key}-drag-count")
}

/// One sortable item wrapping any arbitrary [`El`] (of any height).
pub struct SortableItem {
    id: String,
    label: String,
    content: El,
    selected: bool,
    allow_drop_onto: Option<bool>,
}

impl SortableItem {
    /// Creates a sortable item with a stable `id`, accessible `label` (used for screen-reader
    /// announcements and `El::label`), and arbitrary `content` element.
    pub fn new(id: impl Into<String>, label: impl Into<String>, content: El) -> Self {
        Self { id: id.into(), label: label.into(), content, selected: false, allow_drop_onto: None }
    }

    /// Marks this item as selected for multi-item pointer drags (default `false`).
    ///
    /// Dragging a selected item carries every selected item across the list in display order;
    /// dragging an unselected item moves only that item. Register [`SortableList::on_move_multi`]
    /// (or [`SortableList::on_move_multi_tx`]) to receive multi-item commits.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Overrides [`SortableList::allow_drop_onto`] for this item.
    ///
    /// When `true`, pointer-dragging another item into the middle 50% band of this row targets it
    /// for [`SortableList::on_drop_onto`] while the top and bottom 25% bands reorder before or
    /// after it. When `false`, the entire row falls back to gap reordering (useful when inspecting
    /// [`SortableState::dragging_ids`] to exclude descendants of a dragged row or locked items).
    pub fn allow_drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = Some(allow);
        self
    }
}

/// A named group inside a [`SortableList`], supporting cross-group moves, header drops,
/// collapsed groups, and empty-group drop zones.
pub struct SortableGroup {
    id: String,
    label: String,
    header: Option<El>,
    collapsed: bool,
    empty_placeholder: Option<El>,
    items: Vec<SortableItem>,
}

impl SortableGroup {
    /// Creates a new group with a stable `id` and display/accessible `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            header: None,
            collapsed: false,
            empty_placeholder: None,
            items: Vec::new(),
        }
    }

    /// Replaces the default themed group header with a custom element. Dragging an item from
    /// another group onto the header appends it to this group.
    pub fn header(mut self, header: El) -> Self {
        self.header = Some(header);
        self
    }

    /// Collapses or expands this group. Collapsed groups hide their items while keeping their
    /// header as a drop target (appending dropped items to the group).
    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// Custom placeholder shown when the group has no items.
    pub fn empty_placeholder(mut self, placeholder: El) -> Self {
        self.empty_placeholder = Some(placeholder);
        self
    }

    /// Appends one item to the group.
    pub fn item(mut self, item: SortableItem) -> Self {
        self.items.push(item);
        self
    }

    /// Appends an iterator of items to the group.
    pub fn items(mut self, items: impl IntoIterator<Item = SortableItem>) -> Self {
        self.items.extend(items);
        self
    }
}

enum ListContent {
    Flat(Vec<SortableItem>),
    Grouped(Vec<SortableGroup>),
}

/// A general-purpose sortable list supporting mixed item heights, pointer drag with lifted or
/// ghost visual presentation and display-frame-paced edge auto-scroll, accessible keyboard
/// reordering with live ARIA announcements, and cross-group moves (including into empty groups
/// and onto group headers).
pub struct SortableList<S: 'static> {
    key: String,
    label: Option<String>,
    content: ListContent,
    gap: f32,
    group_gap: f32,
    scroll: Option<ScrollSpec>,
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
            gap: 4.0,
            group_gap: 12.0,
            scroll: None,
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
            ListContent::Grouped(_) => self.content = ListContent::Flat(items.into_iter().collect()),
        }
        self
    }

    /// Appends one item to a flat (ungrouped) sortable list.
    pub fn item(mut self, item: SortableItem) -> Self {
        match &mut self.content {
            ListContent::Flat(v) => v.push(item),
            ListContent::Grouped(_) => self.content = ListContent::Flat(vec![item]),
        }
        self
    }

    /// Populates a grouped sortable list.
    pub fn groups(mut self, groups: impl IntoIterator<Item = SortableGroup>) -> Self {
        match &mut self.content {
            ListContent::Grouped(v) => v.extend(groups),
            ListContent::Flat(_) => self.content = ListContent::Grouped(groups.into_iter().collect()),
        }
        self
    }

    /// Appends one group to a grouped sortable list.
    pub fn group(mut self, group: SortableGroup) -> Self {
        match &mut self.content {
            ListContent::Grouped(v) => v.push(group),
            ListContent::Flat(_) => self.content = ListContent::Grouped(vec![group]),
        }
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
    pub fn scrollable(mut self, on: bool) -> Self {
        self.scroll = on.then(ScrollSpec::default);
        self
    }

    /// Wraps the list in a built-in vertical scroll viewport with custom `ScrollSpec`, wired for
    /// edge auto-scroll.
    pub fn scroll(mut self, spec: ScrollSpec) -> Self {
        self.scroll = Some(spec);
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
    /// [`SortableItem::selected`].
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

    /// Builds the sortable list element.
    pub fn build(mut self, k: &Kit) -> El {
        let measure = for_list(&self.key);
        let list_spring = self.motion.unwrap_or(k.motion.control);
        let active_scroll_key = if self.scroll.is_some() {
            Some(scroll_viewport_key(&self.key))
        } else {
            self.external_scroll_key.clone()
        };

        let mut measured_groups = Vec::new();
        let content = std::mem::replace(&mut self.content, ListContent::Flat(Vec::new()));
        let static_layout = build_static_layout(&content);
        let selected_ids = collect_selected_ids(&content);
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
        }

        measure.sync_groups(measured_groups);
        measure.set_host_is_scrolled(self.scroll.is_none() && self.external_scroll_key.is_some());

        let ghost_el = match (self.presentation, ghost_content) {
            (SortableDragPresentation::Ghost { opacity, .. }, Some(content)) => {
                measure.update_ghost_offset(self.snapshot.ghost_position());
                Some(self.build_ghost(content, opacity, &measure, k))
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

        if let Some(spec) = self.scroll {
            let sk = scroll_viewport_key(&self.key);
            let viewport = watch_scroll_inner(
                col().key(sk).w_full().h_full().scroll(spec).child(list),
                &measure,
            );
            el().key(format!("{}-host", self.key))
                .w_full()
                .h_full()
                .drawn_rect_into(measure.host_rect())
                .child(viewport)
                .children(ghost_el)
        } else {
            list.drawn_rect_into(measure.host_rect()).children(ghost_el)
        }
    }

    fn build_ghost(&self, content: El, opacity: f32, measure: &SortableMeasure, k: &Kit) -> El {
        let alpha = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { DEFAULT_GHOST_OPACITY };
        let mut ghost = el()
            .key(drag_ghost_key(&self.key))
            .absolute(0.0, 0.0)
            .live_offset(measure.ghost_offset())
            .radius(k.radius.sm)
            .fill(crate::over(k.c.layer_02, k.c.bg_base))
            .layer_opacity(alpha)
            .raise()
            .transition(Transition::none())
            .motion_intent(MotionIntent::CUT)
            .a11y_hidden()
            .focusable(false)
            .hover_passes_below()
            .child(content);
        let drag_count = self.snapshot.dragging_ids().len();
        if drag_count > 1 {
            ghost = ghost.child(drag_count_badge(&self.key, drag_count, k));
        }
        if let Some([_, _, w, h]) = self.snapshot.dragged_rect()
            && w > 0.0
            && h > 0.0
        {
            ghost = ghost.size(w, h);
        }
        k.elevate(ghost, &k.elevation.raised)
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
            let is_secondary_dragged = is_in_drag_group && !is_pointer_dragged;
            let is_drop_onto_target = allow_drop_onto
                && !is_in_drag_group
                && pointer_drag_id.is_some()
                && self.snapshot.is_drop_onto_target(group_id, &item.id);
            let is_kbd_lifted = lifted_kbd_id == Some(item.id.as_str());

            if is_pointer_dragged && matches!(self.presentation, SortableDragPresentation::Ghost { .. }) {
                *ghost_content = Some(item.content.clone());
            }

            let mut inner = el().key("inner").w_full().radius(k.radius.sm).child(item.content);
            match self.presentation {
                SortableDragPresentation::Lift => {
                    let shift = self.snapshot.item_shift(group_id, index, self.gap);
                    inner = inner
                        .opacity_motion(Anim::INSTANT)
                        .matched(format!("{}-fly-{}", self.key, item.id))
                        .matched_motion(list_spring)
                        .offset(0.0, shift);
                    if is_pointer_dragged {
                        if drag_count > 1 {
                            inner = inner.child(drag_count_badge(&self.key, drag_count, k));
                        }
                        inner = k.elevate(
                            inner
                                .raise()
                                .offset_motion(Anim::INSTANT)
                                .fill(crate::over(k.c.layer_02, k.c.bg_base)),
                            &k.elevation.raised,
                        );
                    } else if is_secondary_dragged {
                        inner = inner.opacity(DIMMED_ROW_OPACITY).motion_intent(MotionIntent::CUT);
                    } else if is_drop_onto_target {
                        inner = inner
                            .fill(k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
                            .border(DROP_TARGET_BORDER_WIDTH, k.c.border_focus);
                    } else if is_kbd_lifted {
                        inner = inner.fill(k.c.bg_accent.alpha(0.10)).border(1.5, k.c.border_focus);
                    }
                }
                SortableDragPresentation::Ghost { source_opacity, .. } => {
                    inner = inner.opacity_motion(Anim::INSTANT);
                    if is_in_drag_group {
                        let alpha = if source_opacity.is_finite() {
                            source_opacity.clamp(0.0, 1.0)
                        } else {
                            DEFAULT_GHOST_SOURCE_OPACITY
                        };
                        inner = inner.opacity(alpha).motion_intent(MotionIntent::CUT);
                    } else if is_drop_onto_target {
                        inner = inner
                            .fill(k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
                            .border(DROP_TARGET_BORDER_WIDTH, k.c.border_focus);
                    } else if is_kbd_lifted {
                        inner = inner.fill(k.c.bg_accent.alpha(0.10)).border(1.5, k.c.border_focus);
                    }
                }
                SortableDragPresentation::Indicator => {
                    inner = inner.opacity_motion(Anim::INSTANT);
                    if is_in_drag_group {
                        inner = inner.opacity(DIMMED_ROW_OPACITY).motion_intent(MotionIntent::CUT);
                    } else if is_drop_onto_target {
                        inner = inner
                            .fill(k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
                            .border(DROP_TARGET_BORDER_WIDTH, k.c.border_focus);
                    } else if is_kbd_lifted {
                        inner = inner.fill(k.c.bg_accent.alpha(0.10)).border(1.5, k.c.border_focus);
                    }
                }
            }

            let mut slot = el()
                .key(item_key(&self.key, &item.id))
                .role("listitem")
                .label(item.label.clone())
                .position_in_set(index + 1, count)
                .w_full()
                .drawn_rect_into(&rect)
                .child(inner);

            // Overlay drop indicator with zero layout shift so measured midpoints never oscillate.
            if show_drop_bar && let Some(t) = active_target {
                let half_gap = self.gap * 0.5;
                if t.gap == index {
                    let bar = drop_indicator_bar(&self.key, k)
                        .pin(Some(0.0), Some(-1.0 - half_gap), Some(0.0), None);
                    slot = slot.child(bar);
                } else if t.gap == count && index + 1 == count {
                    let bar = drop_indicator_bar(&self.key, k)
                        .pin(Some(0.0), None, Some(0.0), Some(-1.0 - half_gap));
                    slot = slot.child(bar);
                }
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

fn drop_indicator_bar(list_key: &str, k: &Kit) -> El {
    el().key(format!("{list_key}-drop-bar"))
        .h(2.0)
        .radius(1.0)
        .fill(k.c.border_focus)
        .transition(Transition::none())
        .motion_intent(MotionIntent::CUT)
}

fn drag_count_badge(list_key: &str, count: usize, k: &Kit) -> El {
    el().key(drag_count_badge_key(list_key))
        .pin(None, Some(4.0), Some(6.0), None)
        .h(18.0)
        .min_w(18.0)
        .px(5.0)
        .radius(9.0)
        .center()
        .fill(k.c.bg_accent)
        .a11y_hidden()
        .focusable(false)
        .hover_passes_below()
        .child(text(count.to_string()).font(k.ty.small_medium).color(k.c.text_contrast))
}

fn collect_selected_ids(content: &ListContent) -> Option<Rc<Vec<String>>> {
    let mut ids: Vec<String> = Vec::new();
    let mut seen: Option<std::collections::HashSet<String>> = None;
    let mut push_unique = |item: &SortableItem| {
        if !item.selected {
            return;
        }
        if let Some(set) = &mut seen {
            if set.insert(item.id.clone()) {
                ids.push(item.id.clone());
            }
        } else if !ids.iter().any(|existing| existing == &item.id) {
            ids.push(item.id.clone());
            if ids.len() >= 16 {
                seen = Some(ids.iter().cloned().collect());
            }
        }
    };
    match content {
        ListContent::Flat(items) => items.iter().for_each(&mut push_unique),
        ListContent::Grouped(groups) => {
            for g in groups {
                g.items.iter().for_each(&mut push_unique);
            }
        }
    }
    (ids.len() > 1).then(|| Rc::new(ids))
}

fn build_static_layout(content: &ListContent) -> SortableLayout {
    let groups = match content {
        ListContent::Flat(items) => vec![SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: None,
            collapsed: false,
            items: items
                .iter()
                .map(|it| SortableItemLayout {
                    id: it.id.clone(),
                    label: it.label.clone(),
                    rect: [0.0; 4],
                })
                .collect(),
        }],
        ListContent::Grouped(groups) => groups
            .iter()
            .map(|g| SortableGroupLayout {
                id: Some(g.id.clone()),
                label: g.label.clone(),
                header_rect: None,
                body_rect: None,
                collapsed: g.collapsed,
                items: g
                    .items
                    .iter()
                    .map(|it| SortableItemLayout {
                        id: it.id.clone(),
                        label: it.label.clone(),
                        rect: [0.0; 4],
                    })
                    .collect(),
            })
            .collect(),
    };
    SortableLayout { groups, viewport_rect: None, scroll_offset: 0.0, max_scroll: 0.0 }
}