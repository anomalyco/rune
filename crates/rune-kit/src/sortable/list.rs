//! General-purpose grouped/flat sortable list component built on [`SortableState`].

use std::rc::Rc;

use rune::{Anim, El, Live, MotionIntent, ScrollSpec, Spring, Transition, Tx, col, el, text};

use super::handlers::{ItemBindCtx, MoveHandler, StateAccess, wire_item_handlers};
use super::layout::{SortableGroupLayout, SortableItemLayout, SortableLayout};
use super::machine::{
    SortableKeyboardMode, SortableMove, SortablePhase, SortableState, SortableTarget,
};
use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure, for_list, watch_scroll_inner};
use crate::Kit;

/// Default opacity of the floating dragged copy in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_OPACITY: f32 = 0.95;
/// Default opacity of the dimmed source slot in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_SOURCE_OPACITY: f32 = 0.5;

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

/// One sortable item wrapping any arbitrary [`El`] (of any height).
pub struct SortableItem {
    id: String,
    label: String,
    content: El,
}

impl SortableItem {
    /// Creates a sortable item with a stable `id`, accessible `label` (used for screen-reader
    /// announcements and `El::label`), and arbitrary `content` element.
    pub fn new(id: impl Into<String>, label: impl Into<String>, content: El) -> Self {
        Self { id: id.into(), label: label.into(), content }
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
    motion: Option<Spring>,
    snapshot: SortableState,
    access: Option<StateAccess<S>>,
    on_move: Option<MoveHandler<S>>,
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
            motion: None,
            snapshot: SortableState::default(),
            access: None,
            on_move: None,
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

    /// Called when a pointer drop or keyboard reorder commits a non-no-op move.
    pub fn on_move(mut self, f: impl Fn(&mut S, SortableMove) + 'static) -> Self {
        self.on_move = Some(Rc::new(move |s, mv, _| f(s, mv)));
        self
    }

    /// Like [`Self::on_move`], passing [`Tx`] so the caller can control motion or side effects.
    pub fn on_move_tx(mut self, f: impl Fn(&mut S, SortableMove, &mut Tx) + 'static) -> Self {
        self.on_move = Some(Rc::new(f));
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
        list_spring: Spring,
        ghost_content: &mut Option<El>,
        k: &Kit,
    ) -> (El, MeasuredGroup) {
        let gid = group.id;
        let glabel = group.label;
        let collapsed = group.collapsed;
        let header_rect = Live::new([0.0; 4]);
        let body_rect = Live::new([0.0; 4]);

        let target_on_header = self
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
            header_el = header_el.fill(k.c.bg_accent.alpha(0.14)).border(1.5, k.c.border_focus);
        }

        let (items_el, measured_items) = if collapsed {
            let m_items: Vec<MeasuredItem> = group
                .items
                .into_iter()
                .map(|it| MeasuredItem { id: it.id, label: it.label, rect: Live::new([0.0; 4]) })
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
                    .child(text("Drop items here").font(k.ty.small).color(k.c.text_muted))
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
        list_spring: Spring,
        ghost_content: &mut Option<El>,
        k: &Kit,
    ) -> (El, Vec<MeasuredItem>) {
        let count = items.len();
        let mut measured_items = Vec::with_capacity(count);
        let mut children = Vec::with_capacity(count);

        let active_target = self.snapshot.target().filter(|t| {
            !t.on_header && t.group.as_deref() == group_id && !self.is_target_noop(t)
        });
        let held = self.snapshot.is_held();
        let lifted_kbd_id = self.snapshot.keyboard_lifted_id();
        let pointer_drag_id = match self.snapshot.phase() {
            SortablePhase::PointerDragging { item_id, .. } => Some(item_id.as_str()),
            _ => None,
        };
        let show_drop_bar = match self.presentation {
            SortableDragPresentation::Lift => lifted_kbd_id.is_some(),
            SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Indicator => true,
        };

        for (index, item) in items.into_iter().enumerate() {
            let rect = Live::new([0.0; 4]);
            measured_items.push(MeasuredItem {
                id: item.id.clone(),
                label: item.label.clone(),
                rect: rect.clone(),
            });

            let is_pointer_dragged = pointer_drag_id == Some(item.id.as_str());
            let is_kbd_lifted = lifted_kbd_id == Some(item.id.as_str());

            if is_pointer_dragged && matches!(self.presentation, SortableDragPresentation::Ghost { .. }) {
                *ghost_content = Some(item.content.clone());
            }

            let mut inner = el().key("inner").w_full().radius(k.radius.sm).child(item.content);
            match self.presentation {
                SortableDragPresentation::Lift => {
                    let shift = self.snapshot.item_shift(group_id, index, self.gap);
                    inner = inner
                        .matched(format!("{}-fly-{}", self.key, item.id))
                        .matched_motion(list_spring)
                        .offset(0.0, shift);
                    if is_pointer_dragged {
                        inner = k.elevate(
                            inner
                                .raise()
                                .offset_motion(Anim::INSTANT)
                                .fill(crate::over(k.c.layer_02, k.c.bg_base)),
                            &k.elevation.raised,
                        );
                    } else if is_kbd_lifted {
                        inner = inner.fill(k.c.bg_accent.alpha(0.10)).border(1.5, k.c.border_focus);
                    }
                }
                SortableDragPresentation::Ghost { source_opacity, .. } => {
                    inner = inner.opacity_motion(Anim::INSTANT);
                    if is_pointer_dragged {
                        let alpha = if source_opacity.is_finite() {
                            source_opacity.clamp(0.0, 1.0)
                        } else {
                            DEFAULT_GHOST_SOURCE_OPACITY
                        };
                        inner = inner.opacity(alpha).motion_intent(MotionIntent::CUT);
                    } else if is_kbd_lifted {
                        inner = inner.fill(k.c.bg_accent.alpha(0.10)).border(1.5, k.c.border_focus);
                    }
                }
                SortableDragPresentation::Indicator => {
                    inner = inner.opacity_motion(Anim::INSTANT);
                    if is_pointer_dragged {
                        inner = inner.opacity(0.45).motion_intent(MotionIntent::CUT);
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
                    let bar = drop_indicator_bar(k).pin(Some(0.0), Some(-1.0 - half_gap), Some(0.0), None);
                    slot = slot.child(bar);
                } else if t.gap == count && index + 1 == count {
                    let bar = drop_indicator_bar(k).pin(Some(0.0), None, Some(0.0), Some(-1.0 - half_gap));
                    slot = slot.child(bar);
                }
            }

            if let Some(ref access) = self.access {
                slot = wire_item_handlers(
                    slot,
                    ItemBindCtx {
                        list_key: &self.key,
                        group_id: group_id.map(str::to_owned),
                        index,
                        item_id: item.id,
                        item_label: item.label,
                        held,
                        is_kbd_lifted,
                        keyboard_mode: self.keyboard_mode,
                        presentation: self.presentation,
                        access,
                        on_move: &self.on_move,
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

    fn is_target_noop(&self, target: &SortableTarget) -> bool {
        match self.snapshot.phase() {
            SortablePhase::PointerDragging { from_group, from_index, .. }
            | SortablePhase::KeyboardLifted { from_group, from_index, .. } => {
                target.group == *from_group && target.index == *from_index
            }
            SortablePhase::Idle | SortablePhase::Pressed { .. } => true,
        }
    }
}

fn drop_indicator_bar(k: &Kit) -> El {
    el().h(2.0).radius(1.0).fill(k.c.border_focus)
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