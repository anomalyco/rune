//! Virtualized flat-row rendering support for [`SortableList`](super::SortableList), backed by
//! [`El::virtual_rows`].

mod handlers;
mod measure;
mod step;

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{El, GrowthSpec, LayoutHandler, Spring, StateAccess, StateRef, VisibleRowsHandler, col, el};

use super::confinement::{CanMoveFn, StateView};
use super::ghost::{PendingGhost, build_ghost_el, fallback_ghost_size};
use super::handlers::{
    CanDropOntoFn, DragHandlers, DragStartHandler, DropOntoHandler, MoveHandler, MultiMoveHandler, StateLens,
};
use super::items::{ItemStyleCtx, SortableDragPresentation, SortableHandle, SortableItem, item_key};
use super::labels::LabelsFn;
use super::list::SortableList;
use super::machine::{SortableKeyboardMode, SortablePhase, SortableState};
use super::types::SortableLiftStyle;
use super::measure::SortableMeasure;
use super::roles::{
    ItemA11yMeta, SortableItemRole, apply_host_content_a11y, apply_slot_a11y, apply_wrapper_role,
};
use crate::Kit;

use handlers::{
    VirtualCtx, VirtualItemArgs, build_virtual_item_handle, wire_virtual_container_handlers,
    wire_virtual_handle_slot_guard, wire_virtual_host_content_handlers, wire_virtual_item_handlers,
    wire_virtual_slot_scroll_resync,
};
pub(crate) use measure::VirtualMeasure;

pub(crate) type RowIdFn = Rc<dyn for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str>>;
pub(crate) type RowBuildFn = Rc<dyn Fn(StateRef<'_>, usize) -> SortableItem>;
pub(crate) type RowHeightFn = Rc<dyn Fn(StateRef<'_>, usize) -> Option<f32>>;
pub(crate) type RowSelectedFn = Rc<dyn Fn(StateRef<'_>, usize) -> bool>;
pub(crate) type RowDraggableFn = Rc<dyn Fn(StateRef<'_>, usize) -> bool>;
pub(crate) type VisibleRowsFn = Rc<dyn Fn(StateAccess<'_>, Range<usize>) -> bool>;

#[inline]
fn pin_row_id<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F {
    f
}

#[inline]
fn pin_row_build<F: Fn(StateRef<'_>, usize) -> El + 'static>(f: F) -> F {
    f
}

/// Primary virtual-row source attached via [`SortableList::virtual_rows`](super::SortableList::virtual_rows).
pub(crate) struct VirtualSpec {
    pub count: usize,
    pub estimated_row_height: f32,
    pub id_fn: RowIdFn,
    pub build_row: RowBuildFn,
}

/// Optional virtual-row modifiers that may be configured before or after
/// [`SortableList::virtual_rows`](super::SortableList::virtual_rows).
#[derive(Default)]
pub(crate) struct VirtualOptions {
    pub heights: Option<RowHeightFn>,
    pub overscan: Option<(f32, f32)>,
    pub version: Option<u64>,
    pub selected: Option<RowSelectedFn>,
    pub draggable: Option<RowDraggableFn>,
    pub reveal_selected: Option<bool>,
    pub selected_row: Option<Option<String>>,
    pub no_scroll_anchor: bool,
    pub on_visible_rows: Option<VisibleRowsFn>,
    pub on_layout: Option<LayoutHandler>,
    pub decorate_body: Option<Box<dyn FnOnce(El) -> El>>,
}

impl<S: 'static> SortableList<S> {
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
        self.inner.set_virtual_rows(VirtualSpec {
            count,
            estimated_row_height,
            id_fn: Rc::new(pin_row_id(move |s, i| id_fn(s.downcast::<S>(), i))),
            build_row: Rc::new(move |s: StateRef<'_>, i| build_row(s.downcast::<S>(), i)),
        });
        self
    }

    /// Forwards per-row known heights to [`El::virtual_row_heights`] for a virtualized list.
    ///
    /// Return either an `f32` or `Option<f32>` (`None` falls back to `estimated_row_height`). May
    /// be called before or after [`Self::virtual_rows`].
    pub fn virtual_row_heights<H: Into<Option<f32>>>(mut self, height: impl Fn(&S, usize) -> H + 'static) -> Self {
        self.inner.virtual_opts.heights = Some(Rc::new(move |s: StateRef<'_>, i| height(s.downcast::<S>(), i).into()));
        self
    }

    /// Forwards `(overscan, edge)` viewport multipliers to [`El::virtual_overscan`] for a
    /// virtualized list. Non-finite inputs are ignored. May be called before or after
    /// [`Self::virtual_rows`].
    pub fn virtual_overscan(mut self, overscan: f32, edge: f32) -> Self {
        if overscan.is_finite() && edge.is_finite() {
            self.inner.virtual_opts.overscan = Some((overscan, edge));
        }
        self
    }

    /// Forwards a key-version hash to [`El::virtual_rows_version`] so unchanged large lists skip
    /// calling `id_fn` for every row on commit. Bump `version` whenever rows are reordered or
    /// replaced without changing `count`. May be called before or after [`Self::virtual_rows`].
    pub fn virtual_rows_version(mut self, version: impl Hash) -> Self {
        let mut h = DefaultHasher::new();
        version.hash(&mut h);
        self.inner.virtual_opts.version = Some(h.finish());
        self
    }

    /// Supplies an offscreen selection predicate for multi-item drags in [`Self::virtual_rows`]
    /// mode so [`Self::on_move_multi`] includes selected rows scrolled outside the mounted window
    /// without allocating an ID `Vec` every frame.
    ///
    /// Evaluated on mounted rows and scanned once across `0..count` on pointer down when starting
    /// a drag from a selected row. May be called before or after [`Self::virtual_rows`].
    pub fn virtual_selected(mut self, selected: impl Fn(&S, usize) -> bool + 'static) -> Self {
        self.inner.virtual_opts.selected = Some(Rc::new(move |s: StateRef<'_>, i| selected(s.downcast::<S>(), i)));
        self
    }

    /// Supplies a per-row draggability predicate for [`Self::virtual_rows`] mode so offscreen
    /// locked/pinned rows are excluded from multi-item drags alongside mounted
    /// [`SortableItem::draggable`](super::SortableItem::draggable) flags.
    ///
    /// A row is draggable only when both its [`SortableItem::draggable`] flag and this predicate
    /// return `true`. May be called before or after [`Self::virtual_rows`].
    pub fn virtual_draggable(mut self, draggable: impl Fn(&S, usize) -> bool + 'static) -> Self {
        self.inner.virtual_opts.draggable = Some(Rc::new(move |s: StateRef<'_>, i| draggable(s.downcast::<S>(), i)));
        self
    }

    /// Forwards [`El::reveal_selected`] to the underlying [`El::virtual_rows`] body element so
    /// changing [`Self::virtual_selected_row`] scrolls that row into view automatically (except on
    /// hover-dispatching frames). May be called before or after [`Self::virtual_rows`].
    pub fn reveal_selected(mut self, enabled: bool) -> Self {
        self.inner.virtual_opts.reveal_selected = Some(enabled);
        self
    }

    /// Forwards [`El::virtual_selected_row`] to the underlying [`El::virtual_rows`] body element.
    ///
    /// Pass the caller's bare item id (the same string returned by `virtual_rows`'s `id_fn`), or
    /// `None` when nothing is selected; `SortableList` maps `Some(id)` through [`item_key`]
    /// automatically. Pair with [`Self::reveal_selected`]. May be called before or after
    /// [`Self::virtual_rows`].
    pub fn virtual_selected_row(mut self, item_id: Option<&str>) -> Self {
        self.inner.virtual_opts.selected_row = Some(item_id.map(str::to_owned));
        self
    }

    /// Forwards [`El::on_visible_rows`] for a virtualized list while preserving `SortableList`'s
    /// internal visible-range tracking. Return `true` if state read by the view changed. May be
    /// called before or after [`Self::virtual_rows`].
    pub fn on_visible_rows(mut self, f: impl Fn(&mut S, Range<usize>) -> bool + 'static) -> Self {
        self.inner.virtual_opts.on_visible_rows =
            Some(Rc::new(move |s: StateAccess<'_>, range| f(s.downcast::<S>(), range)));
        self
    }

    /// Customizes the underlying [`El::virtual_rows`] body element (`"{key}-body"`) before
    /// `SortableList` finishes attaching its internal `drawn_rect_into` and `on_visible_rows`
    /// trackers (e.g. to attach `virtual_rows_append_only`, `virtual_sticky_headers`, or padding).
    ///
    /// Use [`Self::on_visible_rows`] instead of calling [`El::on_visible_rows`] directly inside
    /// `f`, and prefer [`El::chain_on_layout_tx`] when combining with [`Self::on_layout_tx`].
    /// May be called before or after [`Self::virtual_rows`].
    pub fn decorate_virtual_body(mut self, f: impl FnOnce(El) -> El + 'static) -> Self {
        self.inner.virtual_opts.decorate_body = Some(Box::new(f));
        self
    }
}

/// All non-content builder inputs needed to construct a virtualized [`SortableList`].
pub(crate) struct VirtualBuildArgs {
    pub list_key: String,
    pub item_role: SortableItemRole,
    pub gap: f32,
    pub keyboard_mode: SortableKeyboardMode,
    pub presentation: SortableDragPresentation,
    pub lift_style: SortableLiftStyle,
    pub clamp_drag_to_viewport: bool,
    pub allow_drop_onto: bool,
    pub list_spring: Spring,
    pub snapshot: SortableState,
    pub access: Option<StateLens>,
    pub on_move: Option<MoveHandler>,
    pub on_move_multi: Option<MultiMoveHandler>,
    pub on_drop_onto: Option<DropOntoHandler>,
    pub can_drop_onto: Option<CanDropOntoFn>,
    pub can_move: Option<CanMoveFn>,
    pub on_drag_start: Option<DragStartHandler>,
    pub labels: Option<LabelsFn>,
    pub measure: Rc<SortableMeasure>,
    pub active_scroll_key: Option<String>,
    pub cache_detached: bool,
    pub spec: VirtualSpec,
    pub opts: VirtualOptions,
}

/// Result returned to [`SortableList::build`](super::SortableList::build): the virtual body column,
/// optional host-level floating ghost/lifted copy, and optional container-level handler attachment.
pub(crate) struct VirtualBuilt {
    pub body: El,
    pub ghost: Option<El>,
    pub pending_ghost: Option<PendingGhost>,
    pub wire_container: Box<dyn FnOnce(El) -> El>,
}

/// Builds the [`El::virtual_rows`] body column, caches pressed/dragged content for ghost and
/// offscreen-lift presentation, and wires container-level keyboard focus while lifted.
#[inline(never)]
pub(crate) fn build_virtual_list(args: VirtualBuildArgs, k: &Kit) -> VirtualBuilt {
    let VirtualBuildArgs {
        list_key,
        item_role,
        gap,
        keyboard_mode,
        presentation,
        lift_style,
        clamp_drag_to_viewport,
        allow_drop_onto: default_drop_onto,
        list_spring,
        snapshot,
        access,
        on_move,
        on_move_multi,
        on_drop_onto,
        can_drop_onto,
        can_move,
        on_drag_start,
        labels,
        measure,
        active_scroll_key,
        cache_detached,
        spec,
        opts,
    } = args;

    let count = spec.count;
    let est_h = if spec.estimated_row_height.is_finite() { spec.estimated_row_height.max(1.0) } else { 32.0 };
    let held = snapshot.is_held();
    let is_kbd_lifted_any = snapshot.keyboard_lifted_id().is_some();
    let vm = measure.virtual_measure();
    let build_gen = vm.begin_view_build(count, est_h, gap, held);
    if !is_kbd_lifted_any {
        vm.clear_lifted_focus_key();
    }

    let pointer_drag_info = match snapshot.phase() {
        SortablePhase::PointerDragging { item_id, from_index, .. } => Some((item_id.clone(), *from_index)),
        _ => None,
    };
    let is_pointer_dragging = pointer_drag_info.is_some() && access.is_some();
    measure.set_pointer_dragging(is_pointer_dragging);
    let pressed_or_dragged_id: Option<String> = match snapshot.phase() {
        SortablePhase::Pressed { item_id, .. } | SortablePhase::PointerDragging { item_id, .. } => {
            Some(item_id.clone())
        }
        _ => None,
    };
    let offscreen_lift = matches!(presentation, SortableDragPresentation::Lift)
        && pointer_drag_info.as_ref().is_some_and(|(_, from_idx)| !vm.is_row_visible(*from_idx));

    let (ghost_opacity, flat_surface) = match presentation {
        SortableDragPresentation::Ghost { opacity, .. } => (Some(opacity), false),
        SortableDragPresentation::Lift if offscreen_lift => match lift_style.flat_alpha() {
            Some(alpha) => (Some(alpha), true),
            None => (Some(1.0), false),
        },
        _ => (None, false),
    };
    let (ghost, pending_ghost) = match pointer_drag_info.as_ref().zip(ghost_opacity).and_then(|((drag_id, _), opacity)| {
        vm.cached_drag_content(drag_id).map(|(content, is_custom)| (drag_id.clone(), content, is_custom, opacity))
    }) {
        Some((drag_id, content, is_custom, opacity)) => {
            let fallback = fallback_ghost_size(&snapshot, is_custom);
            measure.set_ghost_meta(is_custom, fallback);
            measure.update_ghost_offset(snapshot.ghost_anchor());
            let pending = cache_detached.then(|| PendingGhost {
                item_id: drag_id,
                content: content.clone(),
                opacity,
                is_custom,
                flat_surface,
            });
            let el = build_ghost_el(&list_key, content, is_custom, opacity, flat_surface, &snapshot, &measure, k);
            (Some(el), pending)
        }
        None => (None, None),
    };

    let default_drop_onto = default_drop_onto || can_drop_onto.is_some();
    let ctx = access.map(|state| {
        Rc::new(VirtualCtx {
            core: DragHandlers {
                list_key: list_key.clone(),
                state,
                on_move,
                on_move_multi,
                on_drop_onto,
                can_drop_onto,
                can_move,
                on_drag_start,
                labels,
                measure: measure.clone(),
                scroll_key: active_scroll_key,
                presentation,
                keyboard_mode,
                horizontal: false,
                long_press_lift: false,
            },
            id_fn: spec.id_fn.clone(),
            build_row: spec.build_row.clone(),
            selected: opts.selected.clone(),
            draggable: opts.draggable.clone(),
            omits_container: item_role.omits_container(),
        })
    });

    let row_tokens = super::items::SortableRowTokens::from_kit(k);
    let lift_shadows: Option<Rc<[rune::Shadow]>> = (matches!(presentation, SortableDragPresentation::Lift)
        && pointer_drag_info.is_some()
        && !offscreen_lift)
        .then(|| k.shadow_layers(&k.elevation.raised).collect());
    let container_ctx = ctx.clone();
    let container_border_focus = row_tokens.border_focus;
    let wire_container: Box<dyn FnOnce(El) -> El> = Box::new(move |list| match container_ctx {
        Some(c) => {
            wire_virtual_container_handlers(list, &c, is_kbd_lifted_any, is_pointer_dragging, container_border_focus)
        }
        None => list,
    });

    let active_target =
        snapshot.target().filter(|t| !t.on_header && t.group.is_none() && !snapshot.is_target_noop()).cloned();
    let drag_count = if pointer_drag_info.is_some() { snapshot.dragging_ids().len() } else { 0 };
    let show_drop_bar = match presentation {
        SortableDragPresentation::Lift => is_kbd_lifted_any || drag_count > 1,
        SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Indicator => true,
    };
    let lift_clamp_bounds = (clamp_drag_to_viewport && matches!(presentation, SortableDragPresentation::Lift))
        .then(|| measure.clamp_bounds_rect())
        .flatten();
    let clamped_slot_min_h = lift_clamp_bounds
        .and_then(|_| snapshot.dragged_rect())
        .map(|r| r[3])
        .filter(|&h| h.is_finite() && h > 0.0);
    let key_list = list_key.clone();
    let key_id_fn = spec.id_fn.clone();

    let build_list_key = list_key.clone();
    let build_id_fn = spec.id_fn;
    let build_row_fn = spec.build_row;
    let build_selected = opts.selected;
    let build_draggable = opts.draggable;
    let build_measure = measure.clone();
    let build_snapshot = Rc::new(snapshot);
    let cache_for_presentation =
        matches!(presentation, SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Lift);
    let kbd_focusable = ctx.is_some() && keyboard_mode != SortableKeyboardMode::Disabled;

    let row_builder = pin_row_build(move |s, index| {
        let item_id = build_id_fn(s, index).into_owned();
        let item = build_row_fn(s, index);
        let allow_drop_onto = item.allow_drop_onto.unwrap_or(default_drop_onto);
        let pred_selected = build_selected.as_ref().is_some_and(|p| p(s, index));
        let is_selected = item.selected || pred_selected;
        let pred_draggable = build_draggable.as_ref().is_none_or(|p| p(s, index));
        let is_draggable = item.draggable && pred_draggable;

        let vm = build_measure.virtual_measure();
        let (rect, newly_mounted) =
            vm.register_row(build_gen, index, item_id.clone(), allow_drop_onto, is_selected, item.draggable);
        if is_pointer_dragging && newly_mounted {
            build_measure.mark_scroll_resync_pending();
        }

        let is_kbd_lifted = build_snapshot.keyboard_lifted_id() == Some(item_id.as_str());
        let can_move_row = ctx
            .as_ref()
            .and_then(|c| c.core.can_move.as_ref())
            .is_none_or(|pred| pred(StateView::Erased(s), std::slice::from_ref(&item_id), None));
        let has_handle = item.content.has_handle();
        let handle = if has_handle {
            if let Some(ref c) = ctx {
                build_virtual_item_handle(
                    c,
                    VirtualItemArgs {
                        index,
                        count,
                        item_id: item_id.clone(),
                        item_label: item.label.clone(),
                        selected: is_selected,
                        draggable: is_draggable,
                        can_move_row,
                    },
                    row_tokens.border_focus,
                )
            } else {
                SortableHandle::inert()
            }
        } else {
            SortableHandle::inert()
        };
        let mut content = item.content.into_el(handle);

        if cache_for_presentation && pressed_or_dragged_id.as_deref() == Some(item_id.as_str()) {
            let (drag_el, is_custom) = match (presentation, item.ghost) {
                (SortableDragPresentation::Ghost { .. }, Some(custom)) => (custom.into_el(), true),
                _ => (content.clone(), false),
            };
            vm.cache_drag_content(&item_id, drag_el, is_custom);
        }

        let is_pointer_dragged = pointer_drag_info.as_ref().is_some_and(|(id, _)| id.as_str() == item_id.as_str());
        let is_in_drag_group = pointer_drag_info.is_some() && build_snapshot.is_dragging(&item_id);
        let is_drop_onto_target = allow_drop_onto
            && !is_in_drag_group
            && pointer_drag_info.is_some()
            && build_snapshot.is_drop_onto_target(None, &item_id);
        let meta = ItemA11yMeta {
            label: item.label.clone(),
            description: item.description,
            selected: is_selected,
            level: item.level,
            expanded: item.expanded,
            position_in_set: item.position_in_set,
            fallback_pos: (index + 1, count),
        };

        if item_role.uses_host_item() {
            content = apply_host_content_a11y(content, meta);
            content = super::roles::attach_host_press_handlers_color(
                content,
                item.on_press,
                item.on_double_press,
                !has_handle && kbd_focusable,
                row_tokens.border_focus,
            );
            if !has_handle
                && let Some(ref c) = ctx
            {
                content = wire_virtual_host_content_handlers(
                    content,
                    c,
                    VirtualItemArgs {
                        index,
                        count,
                        item_id: item_id.clone(),
                        item_label: item.label,
                        selected: is_selected,
                        draggable: is_draggable,
                        can_move_row,
                    },
                );
            }
            let inner = super::items::style_item_inner_with(
                content,
                ItemStyleCtx {
                    list_key: &build_list_key,
                    item_id: &item_id,
                    group_id: None,
                    index,
                    gap,
                    drag_count,
                    presentation,
                    lift_style,
                    clamp_bounds: lift_clamp_bounds,
                    list_spring,
                    snapshot: &build_snapshot,
                    is_pointer_dragged,
                    is_in_drag_group,
                    is_drop_onto_target,
                    is_kbd_lifted,
                    hide_inline_lift: offscreen_lift,
                    transparent_wrapper: true,
                    horizontal: false,
                },
                row_tokens,
                lift_shadows.as_deref().unwrap_or(&[]),
            );
            let mut slot = el()
                .key(item_key(&build_list_key, &item_id))
                .role("none")
                .w_full()
                .drawn_rect_into(&rect)
                .child(inner);
            if is_pointer_dragged && !offscreen_lift && let Some(min_h) = clamped_slot_min_h {
                slot = slot.min_h(min_h);
            }
            if show_drop_bar {
                slot = super::items::attach_drop_indicator_with(
                    slot,
                    &build_list_key,
                    gap,
                    index,
                    count,
                    active_target.as_ref(),
                    row_tokens,
                );
            }
            if let Some(ref c) = ctx {
                if is_pointer_dragging {
                    slot = wire_virtual_slot_scroll_resync(slot, c);
                }
                if held {
                    slot = wire_virtual_handle_slot_guard(slot, c);
                }
            }
            return slot;
        }

        let inner = super::items::style_item_inner_with(
            content,
            ItemStyleCtx {
                list_key: &build_list_key,
                item_id: &item_id,
                group_id: None,
                index,
                gap,
                drag_count,
                presentation,
                lift_style,
                clamp_bounds: lift_clamp_bounds,
                list_spring,
                snapshot: &build_snapshot,
                is_pointer_dragged,
                is_in_drag_group,
                is_drop_onto_target,
                is_kbd_lifted,
                hide_inline_lift: offscreen_lift,
                transparent_wrapper: false,
                horizontal: false,
            },
            row_tokens,
            lift_shadows.as_deref().unwrap_or(&[]),
        );

        let mut slot = apply_slot_a11y(el().key(item_key(&build_list_key, &item_id)), item_role, meta)
            .w_full()
            .drawn_rect_into(&rect)
            .child(inner);
        if is_pointer_dragged && !offscreen_lift && let Some(min_h) = clamped_slot_min_h {
            slot = slot.min_h(min_h);
        }

        slot = super::items::attach_item_press_handlers_color(
            slot,
            item.on_press,
            item.on_double_press,
            !has_handle && kbd_focusable,
            row_tokens.border_focus,
        );

        if show_drop_bar {
            slot = super::items::attach_drop_indicator_with(
                slot,
                &build_list_key,
                gap,
                index,
                count,
                active_target.as_ref(),
                row_tokens,
            );
        }

        if let Some(ref c) = ctx {
            if has_handle {
                if is_pointer_dragging {
                    slot = wire_virtual_slot_scroll_resync(slot, c);
                }
                if held {
                    slot = wire_virtual_handle_slot_guard(slot, c);
                }
            } else {
                slot = wire_virtual_item_handlers(
                    slot,
                    c,
                    VirtualItemArgs {
                        index,
                        count,
                        item_id,
                        item_label: item.label,
                        selected: is_selected,
                        draggable: is_draggable,
                        can_move_row,
                    },
                    held,
                    is_pointer_dragging,
                );
            }
        }
        slot
    });

    let vis_measure = measure.clone();
    let user_visible_rows = opts.on_visible_rows;
    let mut body = apply_wrapper_role(
        col().key([list_key.as_str(), "-body"].concat()),
        item_role.transparent_body(),
    )
    .w_full()
    .gap(gap)
    .growth(GrowthSpec::default())
    .virtual_rows_erased(
        count,
        est_h,
        pin_row_id(move |s, i| Cow::Owned(item_key(&key_list, &key_id_fn(s, i)))),
        row_builder,
    );

    if let Some(heights) = opts.heights {
        body = body.virtual_row_heights_erased(move |s: StateRef<'_>, i| heights(s, i));
    }
    if let Some((overscan, edge)) = opts.overscan {
        body = body.virtual_overscan(overscan, edge);
    }
    if let Some(version) = opts.version {
        body = body.virtual_rows_version(version);
    }
    if let Some(reveal) = opts.reveal_selected {
        body = body.reveal_selected(reveal);
    }
    if let Some(selected_row) = opts.selected_row {
        let keyed = selected_row.as_deref().map(|id| item_key(&list_key, id));
        body = body.virtual_selected_row(keyed.as_deref());
    }
    if opts.no_scroll_anchor {
        body = body.no_scroll_anchor();
    }
    if let Some(on_layout) = opts.on_layout {
        body = body.chain_on_layout_handler(on_layout);
    }
    if let Some(decorate) = opts.decorate_body {
        body = decorate(body);
    }
    body = body.drawn_rect_into(measure.virtual_measure().body_rect()).on_visible_rows_handler(
        VisibleRowsHandler::from_erased(move |s: StateAccess<'_>, range| {
            vis_measure.virtual_measure().set_visible_range(range.clone());
            user_visible_rows.as_ref().is_some_and(|f| f(s, range))
        }),
    );

    VirtualBuilt { body, ghost, pending_ghost, wire_container }
}
