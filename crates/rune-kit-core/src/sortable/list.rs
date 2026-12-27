//! General-purpose grouped/flat/virtualized sortable list component built on [`SortableState`].

use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{El, LayoutHandler, ScrollSpec, Spring, StateAccess, StateRef, Tx, col};

use super::confinement::{CanMoveFn, StateView};
use super::eager::{EagerBuildArgs, EagerContent, build_eager_list};
use super::ghost::{GhostOptions, ScrollWrapOptions, build_detached_ghost, wrap_with_scroll};
use super::handlers::{
    CanDropOntoFn, DragStartHandler, DropOntoHandler, MoveHandler, MultiMoveHandler, StateLens,
};
pub use super::items::{
    DEFAULT_GHOST_OPACITY, DEFAULT_GHOST_SOURCE_OPACITY, SortableDragPresentation, SortableGroup, SortableHandle,
    SortableItem, drag_count_badge_key, drag_ghost_key, group_header_key, group_key, item_handle_key, item_key,
    scroll_viewport_key,
};
use super::labels::{LabelsFn, SortableLabel};
use super::machine::{SortableDropOnto, SortableKeyboardMode, SortableMove, SortableMultiMove, SortableState};
use super::measure::for_list;
use super::roles::{SortableItemRole, apply_container_a11y};
use super::types::{SortableAxis, SortableLiftStyle};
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

pub(super) enum ListContent {
    Flat(Vec<SortableItem>),
    Grouped(Vec<SortableGroup>),
    Virtual(VirtualSpec),
}

pub(super) struct SortableListInner {
    key: String,
    label: Option<String>,
    item_role: SortableItemRole,
    cross_group: bool,
    axis: SortableAxis,
    long_press_lift: bool,
    content: ListContent,
    pub(super) virtual_opts: VirtualOptions,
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
    lift_style: SortableLiftStyle,
    ghost_lock_x: Option<bool>,
    ghost_clamp_to_viewport: Option<bool>,
    clamp_drag_to_viewport: Option<bool>,
    inline_ghost: bool,
    allow_drop_onto: bool,
    motion: Option<Spring>,
    snapshot: SortableState,
    access: Option<StateLens>,
    on_move: Option<MoveHandler>,
    on_move_multi: Option<MultiMoveHandler>,
    on_drop_onto: Option<DropOntoHandler>,
    can_drop_onto: Option<CanDropOntoFn>,
    can_move: Option<CanMoveFn>,
    on_drag_start: Option<DragStartHandler>,
    labels: Option<LabelsFn>,
}

#[inline]
fn pin_state_lens<F: for<'a> Fn(StateAccess<'a>) -> &'a mut SortableState + 'static>(f: F) -> F {
    f
}

fn into_eager(content: ListContent) -> Result<EagerContent, VirtualSpec> {
    match content {
        ListContent::Flat(items) => Ok(EagerContent::Flat(items)),
        ListContent::Grouped(groups) => Ok(EagerContent::Grouped(groups)),
        ListContent::Virtual(spec) => Err(spec),
    }
}

macro_rules! erased_callback_setters {
    ($(
        $(#[$m:meta])*
        [$kind:ident($S:ident)] $name:ident ($f:ident : $Ty:ty) => $field:ident ($($arg:ident : $ArgTy:ty),*);
    )*) => {
        $(erased_callback_setters!(@one $(#[$m])* [$kind($S)] $name ($f : $Ty) => $field ($($arg : $ArgTy),*));)*
    };
    (@one $(#[$m:meta])* [mut_s($S:ident)] $name:ident ($f:ident : $Ty:ty) => $field:ident ($($arg:ident : $ArgTy:ty),*)) => {
        $(#[$m])*
        pub fn $name(mut self, $f: $Ty) -> Self {
            self.inner.$field = Some(Rc::new(move |s: StateAccess<'_> $(, $arg: $ArgTy)*| $f(s.downcast::<$S>() $(, $arg)*)));
            self
        }
    };
    (@one $(#[$m:meta])* [ref_s($S:ident)] $name:ident ($f:ident : $Ty:ty) => $field:ident ($($arg:ident : $ArgTy:ty),*)) => {
        $(#[$m])*
        pub fn $name(mut self, $f: $Ty) -> Self {
            self.inner.$field = Some(Rc::new(move |s: StateRef<'_> $(, $arg: $ArgTy)*| $f(s.downcast::<$S>() $(, $arg)*)));
            self
        }
    };
    (@one $(#[$m:meta])* [view_s($S:ident)] $name:ident ($f:ident : $Ty:ty) => $field:ident ($($arg:ident : $ArgTy:ty),*)) => {
        $(#[$m])*
        pub fn $name(mut self, $f: $Ty) -> Self {
            self.inner.$field = Some(Rc::new(move |s: StateView<'_> $(, $arg: $ArgTy)*| {
                s.get::<$S>().is_some_and(|st| $f(st $(, $arg)*))
            }));
            self
        }
    };
}

/// A general-purpose sortable list supporting mixed item heights, flat virtualized rows
/// ([`Self::virtual_rows`]), pointer drag with lifted or ghost visual presentation and
/// display-frame-paced edge auto-scroll, accessible keyboard reordering with live ARIA
/// announcements, and cross-group moves (including into empty groups and onto group headers).
pub struct SortableList<S: 'static> {
    pub(super) inner: SortableListInner,
    _state: PhantomData<fn(S) -> S>,
}

impl<S: 'static> SortableList<S> {
    /// Creates a sortable list keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self { inner: SortableListInner::new(key.into()), _state: PhantomData }
    }

    builder_setters! {
        /// Accessible label for the list container.
        [some_into] label(label: impl Into<String>) => inner.label;
        /// Configures the accessibility roles emitted for the list container and item slots
        /// (default [`SortableItemRole::List`]).
        ///
        /// Use [`SortableItemRole::Host`] when embedding a sortable list inside a host widget
        /// such as a `menu`, `listbox`, `grid`, or `tablist` so rows keep their own ARIA role
        /// (`menuitemcheckbox`, `option`, `row`, `tab`) directly under the host container.
        [set] item_role(role: SortableItemRole) => inner.item_role;
        /// Controls whether items may move across groups (default `true`).
        ///
        /// When `false`, pointer drags, keyboard lift/move/drop, `Alt+Arrow` direct moves,
        /// AccessKit move actions, and multi-select peer drags stay confined to each item's
        /// originating group. Combine with [`SortableGroup::locked`] or [`Self::can_move`] for
        /// per-group or dynamic rules.
        [set] cross_group(allow: bool) => inner.cross_group;
        /// Primary layout and reorder axis for eager lists (default [`SortableAxis::Vertical`]).
        ///
        /// [`SortableAxis::Horizontal`] lays items out in a row, resolves crossings and lift
        /// offsets along X, uses `Left`/`Right` arrows for keyboard reordering, and uses a
        /// horizontal `scroll_x` viewport with edge auto-scroll when [`Self::scrollable`] is set.
        [set] axis(axis: SortableAxis) => inner.axis;
        /// Starts pointer/touch drags on a long press (via [`El::on_long_press_drag`]) instead of
        /// immediately after drag slop, so a plain swipe continues to scroll the enclosing scroll
        /// view (default `false`).
        [set] long_press_lift(on: bool) => inner.long_press_lift;
        /// Disables automatic scroll anchoring on the virtual rows body (when using
        /// [`Self::virtual_rows`]) and on the built-in vertical scroll viewport (when enabled),
        /// forwarding [`El::no_scroll_anchor`].
        [flag] no_scroll_anchor() => inner.no_scroll_anchor;
    }

    /// Switches container and item roles together between `"list"`/`"listitem"` (default `false`)
    /// and `"tree"`/`"treeitem"` (`true`). Pair with [`SortableItem::level`],
    /// [`SortableItem::expanded`], and optional [`SortableItem::position_in_set`].
    ///
    /// Equivalent to calling [`Self::item_role`] with [`SortableItemRole::Tree`] or
    /// [`SortableItemRole::List`].
    pub fn tree(mut self, tree: bool) -> Self {
        self.inner.item_role = if tree { SortableItemRole::Tree } else { SortableItemRole::List };
        self
    }

    /// Populates a flat (ungrouped) sortable list.
    pub fn items(mut self, items: impl IntoIterator<Item = SortableItem>) -> Self {
        self.inner.extend_items(&mut items.into_iter());
        self
    }

    /// Appends one item to a flat (ungrouped) sortable list.
    pub fn item(mut self, item: SortableItem) -> Self {
        self.inner.push_item(item);
        self
    }

    /// Populates a grouped sortable list.
    pub fn groups(mut self, groups: impl IntoIterator<Item = SortableGroup>) -> Self {
        self.inner.extend_groups(&mut groups.into_iter());
        self
    }

    /// Appends one group to a grouped sortable list.
    pub fn group(mut self, group: SortableGroup) -> Self {
        self.inner.push_group(group);
        self
    }

    /// Observes layout geometry `[x, y, width, height]` of the virtual rows body element
    /// (`"{key}-body"`) when using [`Self::virtual_rows`], or of the list container (`"{key}"`)
    /// for eager lists, forwarding [`El::chain_on_layout_tx`].
    pub fn on_layout_tx(mut self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.inner.on_layout = Some(LayoutHandler::new(f));
        self
    }

    /// Observes layout geometry `[x, y, width, height]` of the built-in vertical scroll viewport
    /// (`scroll_viewport_key(key)`) when enabled, forwarding [`El::chain_on_layout_tx`].
    ///
    /// When using an external scroll viewport via [`Self::scroll_viewport_key`], attach
    /// [`El::on_layout_tx`] directly to that external viewport instead.
    pub fn on_viewport_layout_tx(mut self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.inner.on_viewport_layout = Some(LayoutHandler::new(f));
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
        self.inner.decorate_viewport = Some(Box::new(f));
        self
    }

    builder_setters! {
        /// Vertical gap between items in points (default `4.0`).
        [max0] gap(points: f32) => inner.gap;
        /// Vertical gap between groups in points (default `12.0`).
        [max0] group_gap(points: f32) => inner.group_gap;
    }

    /// Wraps the list in a built-in vertical scroll viewport wired for edge auto-scroll.
    ///
    /// Passing `false` explicitly disables the built-in scroll viewport (including the automatic
    /// viewport enabled by [`Self::virtual_rows`]).
    pub fn scrollable(mut self, on: bool) -> Self {
        self.inner.scroll = if on { ScrollConfig::Enabled(ScrollSpec::default()) } else { ScrollConfig::Disabled };
        self
    }

    /// Wraps the list in a built-in vertical scroll viewport with custom `ScrollSpec`, wired for
    /// edge auto-scroll.
    pub fn scroll(mut self, spec: ScrollSpec) -> Self {
        self.inner.scroll = ScrollConfig::Enabled(spec);
        self
    }

    builder_setters! {
        /// Targets an enclosing app-owned scroll viewport keyed `viewport_key` for edge auto-scroll.
        /// Wrap that scroll viewport with [`watch_scroll_viewport`](super::watch_scroll_viewport).
        [some_into] scroll_viewport_key(viewport_key: impl Into<String>) => inner.external_scroll_key;
        /// Configures keyboard reorder mode (default [`SortableKeyboardMode::Standard`]).
        [set] keyboard_mode(mode: SortableKeyboardMode) => inner.keyboard_mode;
        /// Configures how pointer-dragged items are presented (default
        /// [`SortableDragPresentation::Lift`]).
        [set] drag_presentation(presentation: SortableDragPresentation) => inner.presentation;
        /// Configures the visual surface treatment of the dragged item in
        /// [`SortableDragPresentation::Lift`] (default [`SortableLiftStyle::Elevated`]).
        [set] lift_style(style: SortableLiftStyle) => inner.lift_style;
        /// Locks the floating drag ghost horizontally to the dragged item's column `x` origin in
        /// [`SortableDragPresentation::Ghost`] (default `false`, unconstrained 2D).
        [some] ghost_lock_x(lock: bool) => inner.ghost_lock_x;
        /// Clamps the floating drag ghost inside the scroll viewport's bounds (falling back to the
        /// list container's bounds when not scrollable) in [`SortableDragPresentation::Ghost`]
        /// (default `false`, unclamped).
        [some] ghost_clamp_to_viewport(clamp: bool) => inner.ghost_clamp_to_viewport;
        /// Clamps the active pointer-drag visual inside the scroll viewport (falling back to the
        /// list container's bounds when not scrollable) in both [`SortableDragPresentation::Ghost`]
        /// and [`SortableDragPresentation::Lift`] (default `false`).
        [some] clamp_drag_to_viewport(clamp: bool) => inner.clamp_drag_to_viewport;
        /// Controls whether [`Self::build`] mounts the floating drag ghost inside the list/scroll
        /// container (default `true`). Set `false` when mounting the ghost separately via
        /// [`Self::build_ghost`], or prefer [`Self::build_with_ghost`] / [`Self::build_layered`].
        [set] inline_ghost(inline: bool) => inner.inline_ghost;
        /// Sets the default drop-onto-item behaviour for items in this list (default `false`).
        ///
        /// When `true`, pointer-dragging onto the middle 50% band of any non-dragged item targets it
        /// for [`Self::on_drop_onto`] (highlighting the row, hiding the insertion bar, and holding
        /// sibling `Lift` shifts at `0`), while the top and bottom 25% bands reorder before or after
        /// it. Override per row with [`SortableItem::allow_drop_onto`]. Pointer-only: keyboard lift
        /// and `Alt+Arrow` reordering remain unchanged.
        [set] allow_drop_onto(allow: bool) => inner.allow_drop_onto;
    }

    erased_callback_setters! {
        /// Evaluates `f(state, dragged_ids, target_id)` live during target resolution (`Phase::Move`
        /// and `Phase::Up` refresh) in both eager and virtual modes to allow or reject dropping onto
        /// `target_id`. Enables drop-onto checks automatically while honoring per-item
        /// `SortableItem::allow_drop_onto(false)` opt-outs.
        [ref_s(S)] can_drop_onto(f: impl Fn(&S, &[String], &str) -> bool + 'static) => can_drop_onto(ids: &[String], target: &str);
        /// Evaluates `f(state, dragged_ids, to_group)` live during pointer drag, scroll resync,
        /// keyboard lift/step/commit, `Alt+Arrow`, and AccessKit move resolution to allow or reject
        /// landing in `to_group` (`None` in flat lists). Intersects with [`Self::cross_group`] and
        /// [`SortableGroup::locked`].
        ///
        /// Automatically updates AccessKit `"Move up"` / `"Move down"` actions on both
        /// [`Self::virtual_rows`] and eager [`Self::build`] lists; pass `&S` via [`Self::build_for`]
        /// (or [`Self::build_with_ghost_for`] / [`Self::build_layered_for`]) to evaluate `can_move`
        /// synchronously on the first eager frame without a post-layout sync pass.
        [view_s(S)] can_move(f: impl Fn(&S, &[String], Option<&str>) -> bool + 'static) => can_move(ids: &[String], group: Option<&str>);
    }

    builder_setters! {
        /// Overrides the spring used for sibling displacement and drop settling in
        /// [`SortableDragPresentation::Lift`] (defaults to `kit.motion.control`).
        [some] motion(spring: Spring) => inner.motion;
    }

    /// Binds the app's [`SortableState`].
    pub fn state(
        mut self,
        state: &SortableState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut SortableState + 'static,
    ) -> Self {
        self.inner.set_state(state, Rc::new(pin_state_lens(move |s| access(s.downcast::<S>()))));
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
    /// [`SortablePhase::PointerDragging`](super::SortablePhase::PointerDragging) (e.g. to dismiss
    /// open popovers or context menus).
    ///
    /// When invoked, [`SortableState::dragging_id`] and [`SortableState::dragging_ids`] already
    /// reflect the active drag.
    pub fn on_drag_start(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_drag_start_tx(move |s, _| f(s))
    }

    erased_callback_setters! {
        /// Like [`Self::on_move`], passing [`Tx`] so the caller can control motion or side effects.
        [mut_s(S)] on_move_tx(f: impl Fn(&mut S, SortableMove, &mut Tx) + 'static) => on_move(mv: SortableMove, tx: &mut Tx);
        /// Like [`Self::on_move_multi`], passing [`Tx`].
        [mut_s(S)] on_move_multi_tx(f: impl Fn(&mut S, SortableMultiMove, &mut Tx) + 'static) => on_move_multi(mv: SortableMultiMove, tx: &mut Tx);
        /// Like [`Self::on_drop_onto`], passing [`Tx`] so the caller can control motion or side
        /// effects.
        [mut_s(S)] on_drop_onto_tx(f: impl Fn(&mut S, SortableDropOnto, &mut Tx) + 'static) => on_drop_onto(onto: SortableDropOnto, tx: &mut Tx);
        /// Like [`Self::on_drag_start`], passing [`Tx`].
        [mut_s(S)] on_drag_start_tx(f: impl Fn(&mut S, &mut Tx) + 'static) => on_drag_start(tx: &mut Tx);
    }

    builder_setters! {
        /// Translates or renames built-in visible and accessible strings (reorder actions, empty-group
        /// placeholder, and screen-reader live-region announcements).
        ///
        /// Returning `None` or a blank string keeps the default text, falling back to
        /// [`rune::Label::MoveUp`] / [`rune::Label::MoveDown`] for reorder actions and English
        /// otherwise.
        [rc] labels(f: impl Fn(SortableLabel<'_>) -> Option<String> + 'static) => inner.labels;
    }

    /// Builds the sortable list element.
    pub fn build(self, k: &Kit) -> El {
        self.inner.build(None, k)
    }

    /// Builds the sortable list element with read-only access to app state `s` so dynamic
    /// [`Self::can_move`] predicates are also evaluated when advertising `"Move up"` / `"Move down"`
    /// AccessKit actions on eager items.
    pub fn build_for(self, s: &S, k: &Kit) -> El {
        self.inner.build(Some(s), k)
    }

    /// Builds the sortable list and returns any active floating drag ghost separately as
    /// `(list, ghost)` without mounting the ghost inside the list or scroll viewport.
    ///
    /// Mount `ghost` on an outer host outside any external scroll clip (at the window root such
    /// as [`crate::root`], or on an offset panel wrapped with
    /// [`watch_ghost_host`](super::watch_ghost_host)).
    pub fn build_with_ghost(self, k: &Kit) -> (El, Option<El>) {
        self.inner.build_inner(None, k, false, false)
    }

    /// Like [`Self::build_with_ghost`], passing `&S` to evaluate [`Self::can_move`] when
    /// advertising AccessKit move actions on eager items.
    pub fn build_with_ghost_for(self, s: &S, k: &Kit) -> (El, Option<El>) {
        self.inner.build_inner(Some(s), k, false, false)
    }

    /// Like [`Self::build_with_ghost`], pushing any active floating drag ghost onto `layer` for
    /// mounting at the view root with [`crate::root`].
    pub fn build_layered(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.inner.build_layered(None, k, layer)
    }

    /// Like [`Self::build_layered`], passing `&S` to evaluate [`Self::can_move`] when advertising
    /// AccessKit move actions on eager items.
    pub fn build_layered_for(self, s: &S, k: &Kit, layer: &mut Vec<El>) -> El {
        self.inner.build_layered(Some(s), k, layer)
    }

    /// Builds only the detached floating drag ghost for the active pointer drag, if any.
    ///
    /// Works standalone (with items/groups and `.drag_presentation(...)` configured) or paired
    /// with an earlier `.inline_ghost(false).build(...)` on the same list key.
    pub fn build_ghost(self, k: &Kit) -> Option<El> {
        self.inner.build_ghost(k)
    }
}

impl SortableListInner {
    #[inline(never)]
    fn new(key: String) -> Self {
        Self {
            key,
            label: None,
            item_role: SortableItemRole::List,
            cross_group: true,
            axis: SortableAxis::Vertical,
            long_press_lift: false,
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
            lift_style: SortableLiftStyle::default(),
            ghost_lock_x: None,
            ghost_clamp_to_viewport: None,
            clamp_drag_to_viewport: None,
            inline_ghost: true,
            allow_drop_onto: false,
            motion: None,
            snapshot: SortableState::default(),
            access: None,
            on_move: None,
            on_move_multi: None,
            on_drop_onto: None,
            can_drop_onto: None,
            can_move: None,
            on_drag_start: None,
            labels: None,
        }
    }

    #[inline(never)]
    fn extend_items(&mut self, items: &mut dyn Iterator<Item = SortableItem>) {
        match &mut self.content {
            ListContent::Flat(v) => v.extend(items),
            _ => self.content = ListContent::Flat(items.collect()),
        }
    }

    #[inline(never)]
    fn push_item(&mut self, item: SortableItem) {
        match &mut self.content {
            ListContent::Flat(v) => v.push(item),
            _ => self.content = ListContent::Flat(vec![item]),
        }
    }

    #[inline(never)]
    fn extend_groups(&mut self, groups: &mut dyn Iterator<Item = SortableGroup>) {
        match &mut self.content {
            ListContent::Grouped(v) => v.extend(groups),
            _ => self.content = ListContent::Grouped(groups.collect()),
        }
    }

    #[inline(never)]
    fn push_group(&mut self, group: SortableGroup) {
        match &mut self.content {
            ListContent::Grouped(v) => v.push(group),
            _ => self.content = ListContent::Grouped(vec![group]),
        }
    }

    #[inline(never)]
    fn set_state(&mut self, state: &SortableState, access: StateLens) {
        self.snapshot.clone_from(state);
        self.access = Some(access);
    }

    #[inline(never)]
    pub(super) fn set_virtual_rows(&mut self, spec: VirtualSpec) {
        self.content = ListContent::Virtual(spec);
    }

    fn resolve_scroll(&self, is_virtual: bool) -> Option<ScrollSpec> {
        match self.scroll {
            ScrollConfig::Enabled(spec) => Some(spec),
            ScrollConfig::Disabled => None,
            ScrollConfig::Auto => (is_virtual && self.external_scroll_key.is_none()).then(ScrollSpec::default),
        }
    }

    #[inline(never)]
    fn build(self, view_state: Option<&dyn Any>, k: &Kit) -> El {
        let inline = self.inline_ghost;
        self.build_inner(view_state, k, inline, !inline).0
    }

    #[inline(never)]
    fn build_layered(self, view_state: Option<&dyn Any>, k: &Kit, layer: &mut Vec<El>) -> El {
        let (list, ghost) = self.build_inner(view_state, k, false, false);
        if let Some(g) = ghost {
            layer.push(g);
        }
        list
    }

    #[inline(never)]
    fn build_ghost(self, k: &Kit) -> Option<El> {
        build_detached_ghost(
            &self.key,
            self.presentation,
            self.ghost_lock_x,
            self.clamp_drag_to_viewport.or(self.ghost_clamp_to_viewport),
            self.content,
            &self.snapshot,
            k,
        )
    }

    #[inline(never)]
    fn build_inner(
        mut self,
        view_state: Option<&dyn Any>,
        k: &Kit,
        inline_ghost: bool,
        cache_detached: bool,
    ) -> (El, Option<El>) {
        let is_virtual = matches!(self.content, ListContent::Virtual(_));
        let effective_scroll = self.resolve_scroll(is_virtual);
        let measure = for_list(&self.key);
        let list_spring = self.motion.unwrap_or(k.motion.control);
        let active_scroll_key =
            effective_scroll.map(|_| scroll_viewport_key(&self.key)).or_else(|| self.external_scroll_key.clone());
        measure.configure_host_mode(inline_ghost, effective_scroll.is_some(), self.external_scroll_key.is_some());
        measure.set_cross_group(self.cross_group);
        let clamp_drag = self.clamp_drag_to_viewport.unwrap_or(false);
        measure.set_ghost_options(GhostOptions {
            lock_x: self.ghost_lock_x.unwrap_or(false),
            clamp_to_viewport: self.clamp_drag_to_viewport.or(self.ghost_clamp_to_viewport).unwrap_or(false),
        });

        let horizontal = !is_virtual && self.axis == SortableAxis::Horizontal;
        let scroll_opts = ScrollWrapOptions {
            inline_ghost,
            horizontal,
            no_scroll_anchor: self.no_scroll_anchor,
            transparent_wrappers: self.item_role.transparent_scroll_wrappers(),
            on_viewport_layout: self.on_viewport_layout.take(),
            decorate_viewport: self.decorate_viewport.take(),
        };
        let content = std::mem::replace(&mut self.content, ListContent::Flat(Vec::new()));
        let (list, ghost_el) = match into_eager(content) {
            Err(spec) => {
                let list_base = apply_container_a11y(
                    col().key(self.key.clone()).w_full().gap(self.group_gap).motion(list_spring),
                    self.item_role,
                    self.label.as_deref(),
                );
                self.virtual_opts.no_scroll_anchor = self.no_scroll_anchor;
                self.virtual_opts.on_layout = self.on_layout.take();
                let built = build_virtual_list(
                    VirtualBuildArgs {
                        list_key: self.key.clone(),
                        item_role: self.item_role,
                        gap: self.gap,
                        keyboard_mode: self.keyboard_mode,
                        presentation: self.presentation,
                        lift_style: self.lift_style,
                        clamp_drag_to_viewport: clamp_drag,
                        allow_drop_onto: self.allow_drop_onto,
                        list_spring,
                        snapshot: self.snapshot,
                        access: self.access,
                        on_move: self.on_move,
                        on_move_multi: self.on_move_multi,
                        on_drop_onto: self.on_drop_onto,
                        can_drop_onto: self.can_drop_onto,
                        can_move: self.can_move,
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
                ((built.wire_container)(list_base.child(built.body)), built.ghost)
            }
            Ok(eager_content) => build_eager_list(
                EagerBuildArgs {
                    list_key: self.key.clone(),
                    label: self.label,
                    item_role: self.item_role,
                    cross_group: self.cross_group,
                    horizontal,
                    long_press_lift: self.long_press_lift,
                    gap: self.gap,
                    group_gap: self.group_gap,
                    on_layout: self.on_layout.take(),
                    keyboard_mode: self.keyboard_mode,
                    presentation: self.presentation,
                    lift_style: self.lift_style,
                    clamp_drag_to_viewport: clamp_drag,
                    allow_drop_onto: self.allow_drop_onto,
                    list_spring,
                    snapshot: self.snapshot,
                    access: self.access,
                    on_move: self.on_move,
                    on_move_multi: self.on_move_multi,
                    on_drop_onto: self.on_drop_onto,
                    can_drop_onto: self.can_drop_onto,
                    can_move: self.can_move,
                    on_drag_start: self.on_drag_start,
                    labels: self.labels,
                    measure: measure.clone(),
                    active_scroll_key,
                    cache_detached,
                    content: eager_content,
                },
                view_state,
                k,
            ),
        };
        let (inline_el, detached_el) = if inline_ghost { (ghost_el, None) } else { (None, ghost_el) };
        (wrap_with_scroll(&self.key, list, inline_el, effective_scroll, scroll_opts, &measure), detached_el)
    }
}