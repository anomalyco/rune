//! Item, group, drag-presentation builders, stable key helpers, and shared slot styling for
//! [`SortableList`](super::SortableList).

use rune::{Anim, Color, El, IntoPressHandler, Live, MotionIntent, Spring, Transition, Tx, TxHandler, el, text};

use super::ghost::SortableGhostContent;
use super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::machine::{SortableState, SortableTarget};
use super::types::SortableLiftStyle;
use crate::{Kit, nonblank};

/// Default opacity of the floating dragged copy in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_OPACITY: f32 = 0.95;
/// Default opacity of the dimmed source slot in [`SortableDragPresentation::Ghost`].
pub const DEFAULT_GHOST_SOURCE_OPACITY: f32 = 0.5;
/// Opacity used for dimmed source rows in [`SortableDragPresentation::Indicator`] and secondary
/// selected rows left in place during a multi-item [`SortableDragPresentation::Lift`] drag.
pub(crate) const DIMMED_ROW_OPACITY: f32 = 0.45;
/// Background tint alpha for highlighted drop targets (group headers and drop-onto items).
pub(crate) const DROP_TARGET_FILL_ALPHA: f32 = 0.14;
/// Focus-border width in points for highlighted drop targets (group headers and drop-onto items).
pub(crate) const DROP_TARGET_BORDER_WIDTH: f32 = 1.5;
/// Height in points of the drop indicator bar drawn between sortable rows.
pub(crate) const DROP_INDICATOR_HEIGHT: f32 = 2.0;
/// Inset focus-ring stroke width in points matching `ListRow`.
const SLOT_FOCUS_RING_WIDTH: f32 = 2.0;
/// Inset focus-ring offset in points matching `ListRow` so clipped scroll viewports do not clip
/// `w_full()` sortable slots.
const SLOT_FOCUS_RING_OFFSET: f32 = -2.0;

/// How a pointer-dragged item is presented while dragging in a [`SortableList`](super::SortableList).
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

/// Stable element key for an item slot inside a [`SortableList`](super::SortableList) keyed `list_key`.
pub fn item_key(list_key: &str, item_id: &str) -> String {
    format!("{list_key}-item-{item_id}")
}

/// Stable element key for the default drag handle of a [`SortableItem::with_handle`] item keyed
/// `item_id` inside a [`SortableList`](super::SortableList) keyed `list_key`.
///
/// Assigned automatically by [`SortableHandle::bind`] when the bound handle element does not
/// already carry a non-empty [`El::key`].
pub fn item_handle_key(list_key: &str, item_id: &str) -> String {
    format!("{list_key}-handle-{item_id}")
}

/// Stable element key for a group container inside a [`SortableList`](super::SortableList) keyed `list_key`.
pub fn group_key(list_key: &str, group_id: &str) -> String {
    format!("{list_key}-group-{group_id}")
}

/// Stable element key for a group header inside a [`SortableList`](super::SortableList) keyed `list_key`.
pub fn group_header_key(list_key: &str, group_id: &str) -> String {
    format!("{list_key}-header-{group_id}")
}

/// Stable element key for the built-in scroll viewport of a [`SortableList`](super::SortableList) keyed `list_key`.
pub fn scroll_viewport_key(list_key: &str) -> String {
    format!("{list_key}-scroll")
}

/// Stable element key for the floating ghost copy in [`SortableDragPresentation::Ghost`] inside a
/// [`SortableList`](super::SortableList) keyed `list_key`.
pub fn drag_ghost_key(list_key: &str) -> String {
    format!("{list_key}-ghost")
}

/// Stable element key for the count badge shown during a multi-item drag inside a
/// [`SortableList`](super::SortableList) keyed `list_key`.
pub fn drag_count_badge_key(list_key: &str) -> String {
    format!("{list_key}-drag-count")
}

/// Dedicated drag-handle binder passed to [`SortableItem::with_handle`]'s content closure.
///
/// Call [`Self::bind`] on the element inside the item that should act as the drag and
/// keyboard-reorder handle. Pointer drag capture, keyboard lift/move/drop and `Alt+Arrow`
/// handlers, focusability, the kit focus ring, and `"Move up"` / `"Move down"` accessibility
/// actions attach strictly to that bound element instead of the outer item slot.
pub struct SortableHandle {
    binder: Option<Box<dyn FnOnce(El) -> El>>,
}

impl SortableHandle {
    /// Returns an inert binder that leaves elements unchanged (for read-only lists without
    /// `.state(...)` or cached drag-preview snapshots).
    pub(crate) fn inert() -> Self {
        Self { binder: None }
    }

    /// Creates a handle binder backed by `bind`.
    pub(crate) fn new(bind: impl FnOnce(El) -> El + 'static) -> Self {
        Self { binder: Some(Box::new(bind)) }
    }

    /// Attaches sortable pointer drag capture, keyboard reorder handlers, focusability, the kit
    /// focus ring, and reorder accessibility actions onto `handle`.
    ///
    /// Preserves any non-empty [`El::key`] and [`El::label`] already set on `handle`; otherwise
    /// assigns [`item_handle_key`] and falls back to the item's accessible label.
    pub fn bind(self, handle: El) -> El {
        match self.binder {
            Some(bind) => bind(handle),
            None => handle,
        }
    }
}

pub(crate) enum SortableItemContent {
    Direct(El),
    WithHandle(Box<dyn FnOnce(SortableHandle) -> El>),
}

impl SortableItemContent {
    pub(crate) fn has_handle(&self) -> bool {
        matches!(self, Self::WithHandle(_))
    }

    pub(crate) fn into_el(self, handle: SortableHandle) -> El {
        match self {
            Self::Direct(el) => el,
            Self::WithHandle(build) => build(handle),
        }
    }
}

/// One sortable item wrapping any arbitrary [`El`] (of any height).
pub struct SortableItem {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
    pub(crate) content: SortableItemContent,
    pub(crate) ghost: Option<SortableGhostContent>,
    pub(crate) selected: bool,
    pub(crate) draggable: bool,
    pub(crate) allow_drop_onto: Option<bool>,
    pub(crate) level: Option<u32>,
    pub(crate) expanded: Option<bool>,
    pub(crate) position_in_set: Option<(usize, usize)>,
    pub(crate) on_press: Option<TxHandler>,
    pub(crate) on_double_press: Option<TxHandler>,
}

impl SortableItem {
    /// Creates a sortable item with a stable `id`, accessible `label` (used for screen-reader
    /// announcements and `El::label`), and arbitrary `content` element.
    #[inline]
    pub fn new(id: impl Into<String>, label: impl Into<String>, content: El) -> Self {
        Self::new_inner(id.into(), label.into(), SortableItemContent::Direct(content))
    }

    /// Creates a sortable item whose pointer drag capture, keyboard reorder handlers, focus, and
    /// `"Move up"` / `"Move down"` accessibility actions attach strictly to the element bound via
    /// [`SortableHandle::bind`] inside `build`, rather than the entire item slot.
    ///
    /// Dragging inside the rest of the item body does not start a reorder drag, and the outer
    /// `listitem` / `treeitem` slot is not made `.focusable(true)` unless [`Self::on_press`] is
    /// set.
    #[inline]
    pub fn with_handle(
        id: impl Into<String>,
        label: impl Into<String>,
        build: impl FnOnce(SortableHandle) -> El + 'static,
    ) -> Self {
        Self::new_inner(id.into(), label.into(), SortableItemContent::WithHandle(Box::new(build)))
    }

    fn new_inner(id: String, label: String, content: SortableItemContent) -> Self {
        Self {
            id,
            label,
            description: None,
            content,
            ghost: None,
            selected: false,
            draggable: true,
            allow_drop_onto: None,
            level: None,
            expanded: None,
            position_in_set: None,
            on_press: None,
            on_double_press: None,
        }
    }

    /// Sets an optional accessible description on the rendered `listitem` or `treeitem` slot
    /// (via [`El::description`]). Blank values are omitted, matching
    /// [`ListRow::description`](crate::ListRow::description).
    ///
    /// Unlike the item `label` passed to [`Self::new`], this text is not included in drag or
    /// reorder announcements, keeping secondary status text (such as warnings or sync state) out
    /// of pickup/move/drop announcements.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Supplies custom floating drag-ghost content rendered when this item is pointer-dragged
    /// under [`SortableDragPresentation::Ghost`] instead of cloning the full item `content`.
    ///
    /// Unlike the default cloned ghost (which sizes to `SortableState::dragged_rect()`), a custom
    /// ghost sizes naturally to `ghost` so dragging a tall expanded card or accordion section can
    /// render a compact chip or header bar. Use [`Self::ghost_with`] to construct the element
    /// lazily only while this item is actively dragged.
    pub fn ghost(mut self, ghost: El) -> Self {
        self.ghost = Some(SortableGhostContent::El(ghost));
        self
    }

    /// Lazily supplies custom floating drag-ghost content under [`SortableDragPresentation::Ghost`],
    /// invoking `build` only when this item is actively dragged.
    ///
    /// Sizes naturally to the returned element without forcing the source item's full height.
    pub fn ghost_with(mut self, build: impl FnOnce() -> El + 'static) -> Self {
        self.ghost = Some(SortableGhostContent::Lazy(Box::new(build)));
        self
    }

    /// Marks this item as selected for multi-item pointer drags and accessibility (default `false`).
    ///
    /// Forwards to `El::focus_selected` on the rendered `listitem` or `treeitem` slot so screen
    /// readers expose the selection state. Dragging a selected item carries every selected,
    /// draggable item across the list in display order; dragging an unselected item moves only
    /// that item. Register [`SortableList::on_move_multi`](super::SortableList::on_move_multi) (or
    /// [`SortableList::on_move_multi_tx`](super::SortableList::on_move_multi_tx)) to receive
    /// multi-item commits.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Controls whether this item can be dragged or reordered (default `true`).
    ///
    /// When `false`, disables pointer drag, keyboard lift (`Space`/`Enter`), `Alt+Arrow` direct
    /// moves, and `"move-up"`/`"move-down"` accessibility actions on this slot, and excludes the
    /// item from [`SortableState::dragging_ids`] during multi-item drags. Slot press handlers
    /// ([`Self::on_press`], [`Self::on_double_press`]) remain active, and other items can still
    /// reorder around or drop onto this row. For offscreen selected rows in virtualized lists,
    /// pair with [`SortableList::virtual_draggable`](super::SortableList::virtual_draggable).
    pub fn draggable(mut self, draggable: bool) -> Self {
        self.draggable = draggable;
        self
    }

    /// Overrides [`SortableList::allow_drop_onto`](super::SortableList::allow_drop_onto) (and opts
    /// this row out of [`SortableList::can_drop_onto`](super::SortableList::can_drop_onto) when
    /// `false`).
    ///
    /// When `true`, pointer-dragging another item into the middle 50% band of this row targets it
    /// for [`SortableList::on_drop_onto`](super::SortableList::on_drop_onto) while the top and
    /// bottom 25% bands reorder before or after it. When `false`, the entire row falls back to gap
    /// reordering even when [`SortableList::can_drop_onto`](super::SortableList::can_drop_onto) is
    /// registered.
    pub fn allow_drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = Some(allow);
        self
    }

    /// Sets the item's 1-based outline depth for accessibility (`aria-level` via [`El::level`]).
    ///
    /// Typically paired with [`SortableList::tree`](super::SortableList::tree) on flattened
    /// hierarchical trees.
    pub fn level(mut self, level: u32) -> Self {
        self.level = Some(level);
        self
    }

    /// Sets whether this branch item is expanded for accessibility (`aria-expanded` via
    /// [`El::expanded`]). Leave unset on leaf items that cannot open.
    pub fn expanded(mut self, open: bool) -> Self {
        self.expanded = Some(open);
        self
    }

    /// Sets explicit 1-based `(position, size)` for accessibility (`aria-posinset` /
    /// `aria-setsize` via [`El::position_in_set`]), overriding the default flat
    /// `(index + 1, count)` (for example, sibling-scoped counts inside flattened trees).
    pub fn position_in_set(mut self, position: usize, size: usize) -> Self {
        self.position_in_set = Some((position, size));
        self
    }

    /// Runs when this row is clicked without dragging past click slop, or activated via
    /// keyboard `Enter` / `Space` whenever keyboard reordering does not claim those keys
    /// (for example under `AltArrowsOnly`, `Disabled`, non-draggable items, or read-only lists).
    /// Installed directly on the sortable item slot alongside `on_drag` (marking the slot
    /// focusable with `El::press_on_return`) so single clicks, double clicks, keyboard
    /// activation, and drags share one `"listitem"` / `"treeitem"` target without adding an
    /// extra Tab stop.
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_press = Some(handler.into_tx_handler());
        self
    }

    /// Runs on the second click of a double-click on this item slot (pointer only; suppressed when
    /// either press drags past click slop).
    pub fn on_double_press<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_double_press_tx(move |s: &mut S, _| f(s))
    }

    /// Like [`Self::on_double_press`], passing [`Tx`].
    pub fn on_double_press_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_double_press = Some(TxHandler::new(f));
        self
    }
}

/// Applies the kit's inset focus ring (matching `ListRow`) using `border_focus`.
pub(crate) fn apply_slot_focus_ring_color(slot: El, border_focus: Color) -> El {
    slot.focus_ring(SLOT_FOCUS_RING_WIDTH, SLOT_FOCUS_RING_OFFSET, border_focus)
}

/// Attaches optional slot-level press and double-press handlers while keeping the slot's
/// `"listitem"` or `"treeitem"` role intact, and applies the kit's inset focus ring when the
/// slot is focusable via `on_press` or keyboard reordering.
pub(crate) fn attach_item_press_handlers_color(
    mut slot: El,
    on_press: Option<TxHandler>,
    on_double_press: Option<TxHandler>,
    kbd_focusable: bool,
    border_focus: Color,
) -> El {
    let has_press = on_press.is_some();
    if let Some(h) = on_press {
        slot = slot.focusable(true).press_on_return().on_press(h);
    }
    if let Some(h) = on_double_press {
        slot = slot.on_double_press(h);
    }
    if has_press || kbd_focusable {
        slot = apply_slot_focus_ring_color(slot, border_focus);
    }
    slot
}

pub(crate) fn attach_item_press_handlers(slot: El, on_press: Option<TxHandler>, on_double_press: Option<TxHandler>, kbd_focusable: bool, k: &Kit) -> El {
    attach_item_press_handlers_color(slot, on_press, on_double_press, kbd_focusable, k.c.border_focus)
}

/// A named group inside a [`SortableList`](super::SortableList), supporting cross-group moves,
/// header drops, collapsed groups, and empty-group drop zones.
pub struct SortableGroup {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
    pub(crate) header: Option<El>,
    pub(crate) collapsed: bool,
    pub(crate) locked: bool,
    pub(crate) empty_placeholder: Option<El>,
    pub(crate) items: Vec<SortableItem>,
}

impl SortableGroup {
    /// Creates a new group with a stable `id` and display/accessible `label`.
    #[inline]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new_inner(id.into(), label.into())
    }

    fn new_inner(id: String, label: String) -> Self {
        Self {
            id,
            label,
            description: None,
            header: None,
            collapsed: false,
            locked: false,
            empty_placeholder: None,
            items: Vec::new(),
        }
    }

    /// Sets an optional accessible description on the rendered `group` container element
    /// (via [`El::description`]). Blank values are omitted, matching
    /// [`ListRow::description`](crate::ListRow::description).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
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

    /// Confines this group so items inside it may still reorder within it, but cannot move out of
    /// it and items from other groups cannot move into it (default `false`).
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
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

pub(crate) struct ItemStyleCtx<'a> {
    pub list_key: &'a str,
    pub item_id: &'a str,
    pub group_id: Option<&'a str>,
    pub index: usize,
    pub gap: f32,
    pub drag_count: usize,
    pub presentation: SortableDragPresentation,
    pub lift_style: SortableLiftStyle,
    pub clamp_bounds: Option<[f32; 4]>,
    pub list_spring: Spring,
    pub snapshot: &'a SortableState,
    pub is_pointer_dragged: bool,
    pub is_in_drag_group: bool,
    pub is_drop_onto_target: bool,
    pub is_kbd_lifted: bool,
    /// When `true` in `Lift` mode, the dragged item is rendered by the host-level floating copy
    /// because its source slot has scrolled outside the visible virtual viewport.
    pub hide_inline_lift: bool,
    /// When `true` (host-owned item roles), marks the `"inner"` layout wrapper `role("none")` so
    /// AccessKit does not interpose a `Role::Group` around the host row.
    pub transparent_wrapper: bool,
    pub horizontal: bool,
}

pub(crate) use super::ghost::SortableRowTokens;

/// Wraps an item's arbitrary content element with Lift / Ghost / Indicator styling using compact
/// [`SortableRowTokens`] and an optional pre-resolved shadow slice (populated only while actively
/// pointer-dragging an inline lifted row).
pub(crate) fn style_item_inner_with(
    content: El,
    ctx: ItemStyleCtx<'_>,
    tok: SortableRowTokens,
    raised_shadows: &[rune::Shadow],
) -> El {
    let is_secondary_dragged = ctx.is_in_drag_group && !ctx.is_pointer_dragged;
    let mut inner = (if ctx.horizontal { el().key("inner") } else { el().key("inner").w_full() }).radius(tok.radius_sm).child(content);
    if ctx.transparent_wrapper {
        inner = inner.role("none");
    }
    let mut handled_drag = false;
    match ctx.presentation {
        SortableDragPresentation::Lift => {
            let raw_shift = if ctx.is_pointer_dragged && ctx.hide_inline_lift {
                0.0
            } else {
                ctx.snapshot.item_shift_axis(ctx.group_id, ctx.index, ctx.gap, ctx.horizontal)
            };
            let (shift, clamp_vh) = if ctx.is_pointer_dragged && !ctx.hide_inline_lift && !ctx.horizontal && ctx.clamp_bounds.is_some() {
                super::ghost::clamp_lift_shift(
                    raw_shift,
                    ctx.snapshot.dragged_rect(),
                    ctx.snapshot.current_scroll_offset() - ctx.snapshot.start_scroll_offset(),
                    ctx.clamp_bounds,
                )
            } else {
                (raw_shift, None)
            };
            if let Some(vh) = clamp_vh {
                inner = inner.max_h(vh).clip_soft(0.0);
            }
            inner = inner
                .opacity_motion(Anim::INSTANT)
                .matched(format!("{}-fly-{}", ctx.list_key, ctx.item_id))
                .matched_motion(ctx.list_spring)
                .offset(if ctx.horizontal { shift } else { 0.0 }, if ctx.horizontal { 0.0 } else { shift });
            if ctx.is_pointer_dragged {
                handled_drag = true;
                if ctx.hide_inline_lift {
                    inner = inner.opacity(0.0).motion_intent(MotionIntent::CUT);
                } else {
                    if ctx.drag_count > 1 {
                        inner = inner.child(super::ghost::drag_count_badge_with(
                            ctx.list_key,
                            ctx.drag_count,
                            tok.bg_accent,
                            tok.badge_font,
                            tok.text_contrast,
                        ));
                    }
                    inner = inner.raise().offset_motion(Anim::INSTANT);
                    match ctx.lift_style.flat_alpha() {
                        Some(alpha) => inner = inner.layer_opacity(alpha),
                        None => {
                            inner = inner.fill(tok.lifted_fill);
                            for &s in raised_shadows {
                                inner = inner.box_shadow(s);
                            }
                        }
                    }
                }
            } else if is_secondary_dragged {
                handled_drag = true;
                inner = inner.opacity(DIMMED_ROW_OPACITY).motion_intent(MotionIntent::CUT);
            }
        }
        SortableDragPresentation::Ghost { source_opacity, .. } => {
            inner = inner.opacity_motion(Anim::INSTANT);
            if ctx.is_in_drag_group {
                handled_drag = true;
                let alpha = if source_opacity.is_finite() {
                    source_opacity.clamp(0.0, 1.0)
                } else {
                    DEFAULT_GHOST_SOURCE_OPACITY
                };
                inner = inner.opacity(alpha).motion_intent(MotionIntent::CUT);
            }
        }
        SortableDragPresentation::Indicator => {
            inner = inner.opacity_motion(Anim::INSTANT);
            if ctx.is_in_drag_group {
                handled_drag = true;
                inner = inner.opacity(DIMMED_ROW_OPACITY).motion_intent(MotionIntent::CUT);
            }
        }
    }
    if !handled_drag {
        if ctx.is_drop_onto_target {
            inner = inner
                .fill(tok.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
                .border(DROP_TARGET_BORDER_WIDTH, tok.border_focus);
        } else if ctx.is_kbd_lifted {
            inner = inner.fill(tok.bg_accent.alpha(0.10)).border(1.5, tok.border_focus);
        }
    }
    inner
}

/// Wraps an item's arbitrary content element with Lift / Ghost / Indicator styling.
pub(crate) fn style_item_inner(content: El, ctx: ItemStyleCtx<'_>, k: &Kit) -> El {
    let tok = SortableRowTokens::from_kit(k);
    let needs_shadows = matches!(ctx.presentation, SortableDragPresentation::Lift)
        && ctx.is_pointer_dragged && !ctx.hide_inline_lift && ctx.lift_style.flat_alpha().is_none();
    let shadows: Vec<rune::Shadow> = if needs_shadows { k.shadow_layers(&k.elevation.raised).collect() } else { Vec::new() };
    style_item_inner_with(content, ctx, tok, &shadows)
}

/// Computes the vertical pin offset (`top` for `t.gap == index`, `bottom` for `t.gap == count`)
/// for the 2-point drop indicator bar.
///
/// Interior gaps (`0 < gap_index < count`) and list edges with `half_gap >= 1.0` stay centered at
/// `-1.0 - half_gap`. At the leading (`gap_index == 0`) or trailing (`gap_index == count`) edge,
/// clamping the pin offset to `0.0` whenever `half_gap < 1.0` keeps the full 2-point bar inside
/// the slot instead of pushing half of it outside a clipped scroll container.
pub(crate) fn drop_indicator_pin_offset(gap: f32, is_list_edge: bool) -> f32 {
    let half_bar = DROP_INDICATOR_HEIGHT * 0.5;
    let half_gap = gap * 0.5;
    if is_list_edge && half_gap < half_bar { 0.0 } else { -half_bar - half_gap }
}

/// Overlays the 2-point drop indicator bar with zero layout shift so measured midpoints never
/// oscillate.
pub(crate) fn attach_drop_indicator_with(
    mut slot: El,
    list_key: &str,
    gap: f32,
    index: usize,
    count: usize,
    active_target: Option<&SortableTarget>,
    tok: SortableRowTokens,
) -> El {
    let Some(t) = active_target else {
        return slot;
    };
    if t.gap == index {
        let top = drop_indicator_pin_offset(gap, t.gap == 0);
        let bar = drop_indicator_bar_with(list_key, tok.radius_xs, tok.border_focus)
            .pin(Some(0.0), Some(top), Some(0.0), None);
        slot = slot.child(bar);
    } else if t.gap == count && index + 1 == count {
        let bottom = drop_indicator_pin_offset(gap, true);
        let bar = drop_indicator_bar_with(list_key, tok.radius_xs, tok.border_focus)
            .pin(Some(0.0), None, Some(0.0), Some(bottom));
        slot = slot.child(bar);
    }
    slot
}

pub(crate) fn attach_drop_indicator(slot: El, list_key: &str, gap: f32, index: usize, count: usize, active_target: Option<&SortableTarget>, k: &Kit) -> El {
    attach_drop_indicator_with(slot, list_key, gap, index, count, active_target, SortableRowTokens::from_kit(k))
}

pub(crate) fn drop_indicator_bar_with(list_key: &str, radius_xs: f32, border_focus: Color) -> El {
    el().key(format!("{list_key}-drop-bar"))
        .h(DROP_INDICATOR_HEIGHT)
        .radius(radius_xs.min(DROP_INDICATOR_HEIGHT * 0.5))
        .fill(border_focus)
        .transition(Transition::none())
        .motion_intent(MotionIntent::CUT)
        .a11y_hidden()
}

pub(crate) fn build_group_header_el(
    list_key: &str,
    gid: &str,
    glabel: &str,
    custom_header: Option<El>,
    header_rect: &Live<[f32; 4]>,
    targeted: bool,
    k: &Kit,
) -> El {
    let header_content = custom_header.unwrap_or_else(|| {
        el().w_full().px(8.0).py(4.0).child(text(glabel).font(k.ty.small_medium).color(k.c.text_muted))
    });
    let mut header_el = el()
        .key(group_header_key(list_key, gid))
        .w_full()
        .radius(k.radius.sm)
        .drawn_rect_into(header_rect)
        .child(header_content);
    if targeted {
        header_el = header_el
            .fill(k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA))
            .border(DROP_TARGET_BORDER_WIDTH, k.c.border_focus);
    }
    header_el
}

pub(crate) fn build_empty_group_el(
    list_key: &str,
    gid: &str,
    custom_placeholder: Option<El>,
    labels: Option<&LabelsFn>,
    body_rect: &Live<[f32; 4]>,
    targeted: bool,
    k: &Kit,
) -> El {
    let placeholder = custom_placeholder.unwrap_or_else(|| {
        el().w_full()
            .min_h(k.text_size(36.0))
            .px(10.0)
            .py(8.0)
            .radius(k.radius.sm)
            .border(1.0, k.c.border_muted)
            .child(text(resolve_label(labels, SortableLabel::DropItemsHere)).font(k.ty.small).color(k.c.text_muted))
    });
    let mut empty_wrap =
        el().key(format!("{list_key}-empty-{gid}")).w_full().radius(k.radius.sm).drawn_rect_into(body_rect).child(placeholder);
    if targeted {
        empty_wrap = empty_wrap.fill(k.c.bg_accent.alpha(0.12)).border(1.5, k.c.border_focus);
    }
    empty_wrap
}

#[inline(never)]
pub(crate) fn collect_selected_ids_from<'a>(
    items: &mut dyn Iterator<Item = &'a SortableItem>,
) -> Option<std::rc::Rc<[String]>> {
    let mut refs: Vec<&'a str> = Vec::new();
    let mut seen: Option<std::collections::HashSet<&'a str>> = None;
    for item in items {
        if !item.selected || !item.draggable {
            continue;
        }
        let id = item.id.as_str();
        if let Some(set) = &mut seen {
            if set.insert(id) {
                refs.push(id);
            }
        } else if !refs.contains(&id) {
            refs.push(id);
            if refs.len() >= 16 {
                seen = Some(refs.iter().copied().collect());
            }
        }
    }
    (refs.len() > 1).then(|| refs.into_iter().map(str::to_owned).collect())
}

pub(crate) fn flat_static_layout(items: &[SortableItem]) -> super::layout::SortableLayout {
    super::layout::SortableLayout {
        groups: vec![super::layout::SortableGroupLayout {
            id: None,
            label: String::new(),
            header_rect: None,
            body_rect: None,
            collapsed: false,
            items: items
                .iter()
                .map(|it| super::layout::SortableItemLayout {
                    id: it.id.clone(),
                    label: it.label.clone(),
                    rect: [0.0; 4],
                })
                .collect(),
        }],
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}

pub(crate) fn grouped_static_layout(groups: &[SortableGroup]) -> super::layout::SortableLayout {
    super::layout::SortableLayout {
        groups: groups
            .iter()
            .map(|g| super::layout::SortableGroupLayout {
                id: Some(g.id.clone()),
                label: g.label.clone(),
                header_rect: None,
                body_rect: None,
                collapsed: g.collapsed,
                items: g
                    .items
                    .iter()
                    .map(|it| super::layout::SortableItemLayout {
                        id: it.id.clone(),
                        label: it.label.clone(),
                        rect: [0.0; 4],
                    })
                    .collect(),
            })
            .collect(),
        viewport_rect: None,
        scroll_offset: 0.0,
        max_scroll: 0.0,
    }
}
