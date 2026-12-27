//! Eager (flat and grouped) view assembly for [`SortableList`](super::SortableList).

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use rune::{El, LayoutHandler, Live, MotionIntent, Spring, StateAccess, Transition, Tx, col, el, row};

use super::confinement::{
    ActionMask, CanMoveFn, Confinement, StateView, allowed_groups_for, collect_selected_ids_for_group,
    compute_can_move_actions, group_locked_flags, static_allowed_groups,
};
use super::ghost::{GhostPayload, finalize_eager_ghost};
use super::handlers::{
    CanDropOntoFn, DragHandlers, DragStartHandler, DropOntoHandler, ItemBindCtx, MoveHandler, MultiMoveHandler,
    StateLens, build_item_handle, wire_handle_slot_guard, wire_host_content_handlers, wire_item_handlers,
    wire_scroll_resync_handler,
};
use super::items::{
    ItemStyleCtx, SortableDragPresentation, SortableGroup, SortableHandle, SortableItem, attach_drop_indicator,
    attach_item_press_handlers, build_empty_group_el, build_group_header_el, collect_selected_ids_from,
    flat_static_layout, group_key, grouped_static_layout, item_key, style_item_inner,
};
use super::labels::LabelsFn;
use super::layout::{KeyboardStep, SortableLayout, can_step_from};
use super::machine::{SortableKeyboardMode, SortablePhase, SortableState};
use super::types::SortableLiftStyle;
use super::measure::{MeasuredGroup, MeasuredItem, SortableMeasure};
use super::roles::{
    ItemA11yMeta, SortableItemRole, apply_container_a11y, apply_host_content_a11y, apply_slot_a11y,
    apply_wrapper_role, attach_host_press_handlers,
};
use crate::Kit;

pub(crate) enum EagerContent {
    Flat(Vec<SortableItem>),
    Grouped(Vec<SortableGroup>),
}

pub(crate) struct EagerBuildArgs {
    pub list_key: String,
    pub label: Option<String>,
    pub item_role: SortableItemRole,
    pub cross_group: bool,
    pub horizontal: bool,
    pub long_press_lift: bool,
    pub gap: f32,
    pub group_gap: f32,
    pub on_layout: Option<LayoutHandler>,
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
    pub content: EagerContent,
}

#[derive(Clone, Copy)]
struct BuildCtx<'a> {
    measure: &'a Rc<SortableMeasure>,
    scroll_key: &'a Option<String>,
    static_layout: &'a SortableLayout,
    group_locked: &'a [bool],
    view_state: Option<&'a dyn Any>,
    built_actions: Option<&'a RefCell<ActionMask>>,
    list_spring: Spring,
    k: &'a Kit,
}

/// Builds an eager (flat or grouped) [`SortableList`](super::SortableList) container and optional
/// floating drag ghost.
#[inline(never)]
pub(crate) fn build_eager_list(mut args: EagerBuildArgs, view_state: Option<&dyn Any>, k: &Kit) -> (El, Option<El>) {
    let content = std::mem::replace(&mut args.content, EagerContent::Flat(Vec::new()));
    let (group_cap, static_layout, group_locked, per_group_selected) = match &content {
        EagerContent::Flat(items) => {
            (1, flat_static_layout(items), vec![false], vec![collect_selected_ids_from(&mut items.iter())])
        }
        EagerContent::Grouped(groups) => {
            let locked = group_locked_flags(groups);
            let selected = if args.cross_group && !locked.iter().any(|&l| l) {
                let all = collect_selected_ids_from(&mut groups.iter().flat_map(|g| g.items.iter()));
                vec![all; groups.len()]
            } else {
                (0..groups.len()).map(|i| collect_selected_ids_for_group(groups, i, args.cross_group)).collect()
            };
            (groups.len(), grouped_static_layout(groups), locked, selected)
        }
    };

    let needs_probe_sync = view_state.is_none()
        && args.can_move.is_some()
        && args.access.is_some()
        && args.keyboard_mode != SortableKeyboardMode::Disabled;
    if !needs_probe_sync {
        args.measure.clear_can_move_actions();
    }
    let built_actions_cell = needs_probe_sync.then(|| RefCell::new(ActionMask::default()));
    let ctx = BuildCtx {
        measure: &args.measure,
        scroll_key: &args.active_scroll_key,
        static_layout: &static_layout,
        group_locked: &group_locked,
        view_state,
        built_actions: built_actions_cell.as_ref(),
        list_spring: args.list_spring,
        k,
    };

    let mut measured_groups = Vec::with_capacity(group_cap);
    let mut body_children = Vec::with_capacity(group_cap);
    let mut ghost_payload: Option<GhostPayload> = None;

    match content {
        EagerContent::Flat(items) => {
            let body_rect = Live::new([0.0; 4]);
            let selected_ids = per_group_selected.first().and_then(Clone::clone);
            let (group_el, measured_items) =
                build_items_column(&args, None, items, &selected_ids, &body_rect, &ctx, &mut ghost_payload);
            measured_groups.push(MeasuredGroup {
                id: None,
                label: String::new(),
                collapsed: false,
                locked: false,
                header_rect: None,
                body_rect,
                items: measured_items,
            });
            body_children.push(group_el);
        }
        EagerContent::Grouped(groups) => {
            for (group, selected_ids) in groups.into_iter().zip(per_group_selected.iter()) {
                let (group_el, mg) = build_group(&args, group, selected_ids, &ctx, &mut ghost_payload);
                measured_groups.push(mg);
                body_children.push(group_el);
            }
        }
    }

    args.measure.sync_groups(measured_groups);
    let (ghost_el, pending_ghost) = finalize_eager_ghost(
        &args.list_key,
        args.presentation,
        ghost_payload,
        &args.snapshot,
        &args.measure,
        args.cache_detached,
        k,
    );
    args.measure.set_detached_ghost(pending_ghost);

    let mut list = apply_container_a11y(
        (if args.horizontal { row().key(args.list_key.clone()) } else { col().key(args.list_key.clone()).w_full() })
            .gap(args.group_gap)
            .motion(args.list_spring),
        args.item_role,
        args.label.as_deref(),
    )
    .children(body_children);

    if let Some(built_cell) = built_actions_cell {
        args.measure.record_built_can_move_actions(built_cell.into_inner());
        if !args.measure.take_can_move_rebuilt_from_sync()
            && let Some(probe_can_move) = args.can_move.clone()
        {
            let probe_gen = args.measure.next_can_move_probe_gen();
            let probe_measure = args.measure.clone();
            let probe = el()
                .key(format!("{}-cm-sync-{probe_gen}", args.list_key))
                .role("none")
                .a11y_hidden()
                .focusable(false)
                .hover_passes_below()
                .wheel_passes_below()
                .opacity(0.0)
                .absolute(0.0, 0.0)
                .size(1.0, 1.0)
                .on_layout_handler(LayoutHandler::from_erased(move |s: StateAccess<'_>, _, tx: &mut Tx| {
                    let state_ref = s.as_state_ref();
                    let changed = probe_measure.with_confinement_snapshot(|layout, _, cross_group, group_locked| {
                        let next =
                            compute_can_move_actions(state_ref, layout, cross_group, group_locked, &probe_can_move);
                        probe_measure.apply_synced_can_move_actions(next)
                    });
                    if !changed {
                        tx.live_only();
                    }
                }));
            list = list.child(probe);
        }
    }

    if let Some(on_layout) = args.on_layout.take() {
        list = list.chain_on_layout_handler(on_layout);
    }
    if matches!(args.snapshot.phase(), SortablePhase::PointerDragging { .. })
        && let Some(access) = args.access.take()
    {
        args.measure.set_pointer_dragging(true);
        list = wire_scroll_resync_handler(
            list,
            DragHandlers {
                list_key: args.list_key,
                state: access,
                on_move: args.on_move.take(),
                on_move_multi: args.on_move_multi.take(),
                on_drop_onto: args.on_drop_onto.take(),
                can_drop_onto: args.can_drop_onto.take(),
                can_move: args.can_move.take(),
                on_drag_start: args.on_drag_start.take(),
                labels: args.labels.take(),
                measure: args.measure,
                scroll_key: args.active_scroll_key,
                presentation: args.presentation,
                keyboard_mode: args.keyboard_mode,
                horizontal: args.horizontal,
                long_press_lift: args.long_press_lift,
            },
        );
    } else {
        args.measure.reset_scroll_resync();
    }

    (list, ghost_el)
}

#[inline(never)]
fn build_group(
    args: &EagerBuildArgs,
    group: SortableGroup,
    selected_ids: &Option<Rc<[String]>>,
    ctx: &BuildCtx<'_>,
    ghost_payload: &mut Option<GhostPayload>,
) -> (El, MeasuredGroup) {
    let (k, gid, glabel, collapsed, locked) = (ctx.k, group.id, group.label, group.collapsed, group.locked);
    let (header_rect, body_rect) = (Live::new([0.0; 4]), Live::new([0.0; 4]));

    let target_on_header = !args.snapshot.is_target_noop()
        && args.snapshot.target().is_some_and(|t| t.on_header && t.group.as_deref() == Some(gid.as_str()));
    let header_el =
        build_group_header_el(&args.list_key, &gid, &glabel, group.header, &header_rect, target_on_header, k);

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
            args.snapshot.target().is_some_and(|t| !t.on_header && t.group.as_deref() == Some(gid.as_str()));
        let empty_wrap = build_empty_group_el(
            &args.list_key,
            &gid,
            group.empty_placeholder,
            args.labels.as_ref(),
            &body_rect,
            targeted,
            k,
        );
        (Some(empty_wrap), Vec::new())
    } else {
        let (items_col, m_items) = build_items_column(
            args,
            Some(gid.as_str()),
            group.items,
            selected_ids,
            &body_rect,
            ctx,
            ghost_payload,
        );
        (Some(items_col), m_items)
    };

    let mg = MeasuredGroup {
        id: Some(gid.clone()),
        label: glabel.clone(),
        collapsed,
        locked,
        header_rect: Some(header_rect),
        body_rect,
        items: measured_items,
    };

    let mut group_col =
        (if args.horizontal { row() } else { col().w_full() })
            .key(group_key(&args.list_key, &gid))
            .role("group")
            .label(glabel)
            .gap(args.gap)
            .child(header_el);
    if let Some(desc) = group.description {
        group_col = group_col.description(desc);
    }
    if let Some(items_el) = items_el {
        group_col = group_col.child(items_el);
    }
    (group_col, mg)
}

#[inline(never)]
fn build_items_column(
    args: &EagerBuildArgs,
    group_id: Option<&str>,
    items: Vec<SortableItem>,
    selected_ids: &Option<Rc<[String]>>,
    body_rect: &Live<[f32; 4]>,
    ctx: &BuildCtx<'_>,
    ghost_payload: &mut Option<GhostPayload>,
) -> (El, Vec<MeasuredItem>) {
    let BuildCtx { measure, scroll_key, static_layout, group_locked, view_state, built_actions, list_spring, k } = *ctx;
    let count = items.len();
    let mut measured_items = Vec::with_capacity(count);
    let mut children = Vec::with_capacity(count);

    let active_target = args
        .snapshot
        .target()
        .filter(|t| !t.on_header && t.group.as_deref() == group_id && !args.snapshot.is_target_noop());
    let held = args.snapshot.is_held();
    let lifted_kbd_id = args.snapshot.keyboard_lifted_id();
    let pointer_drag_id = match args.snapshot.phase() {
        SortablePhase::PointerDragging { item_id, .. } => Some(item_id.as_str()),
        _ => None,
    };
    let drag_count = if pointer_drag_id.is_some() { args.snapshot.dragging_ids().len() } else { 0 };
    let show_drop_bar = match args.presentation {
        SortableDragPresentation::Lift => lifted_kbd_id.is_some() || drag_count > 1,
        SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Indicator => true,
    };
    let lift_clamp_bounds = (args.clamp_drag_to_viewport && matches!(args.presentation, SortableDragPresentation::Lift))
        .then(|| measure.clamp_bounds_rect())
        .flatten();
    let clamped_slot_min_h = lift_clamp_bounds
        .and_then(|_| args.snapshot.dragged_rect())
        .map(|r| r[3])
        .filter(|&h| h.is_finite() && h > 0.0);
    let uses_host = args.item_role.uses_host_item();
    let kbd_focusable = args.access.is_some() && args.keyboard_mode != SortableKeyboardMode::Disabled;
    let static_allowed = static_allowed_groups(static_layout, group_id, args.cross_group, group_locked);
    let default_drop_onto = args.allow_drop_onto || args.can_drop_onto.is_some();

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
        let is_in_drag_group = pointer_drag_id.is_some() && args.snapshot.is_dragging(&item.id);
        let is_drop_onto_target = allow_drop_onto
            && !is_in_drag_group
            && pointer_drag_id.is_some()
            && args.snapshot.is_drop_onto_target(group_id, &item.id);
        let is_kbd_lifted = lifted_kbd_id == Some(item.id.as_str());
        let has_handle = item.content.has_handle();
        let dynamic_allowed = if let (Some(view), Some(pred)) = (view_state, args.can_move.as_ref()) {
            Some(allowed_groups_for(
                StateView::Direct(view),
                static_layout,
                Confinement { from_group: group_id, cross_group: args.cross_group, group_locked },
                std::slice::from_ref(&item.id),
                Some(pred),
            ))
        } else {
            None
        };
        let effective_allowed = match &dynamic_allowed {
            Some(mask) => mask.as_deref(),
            None => static_allowed.as_deref(),
        };
        let mut can_move_up = can_step_from(static_layout, group_id, index, KeyboardStep::Up, effective_allowed);
        let mut can_move_down = can_step_from(static_layout, group_id, index, KeyboardStep::Down, effective_allowed);
        if let Some(built) = built_actions {
            if let Some((dyn_up, dyn_down)) = measure.cached_can_move_action(group_id, &item.id) {
                can_move_up &= dyn_up;
                can_move_down &= dyn_down;
            }
            built.borrow_mut().insert((group_id.map(str::to_owned), item.id.clone()), (can_move_up, can_move_down));
        }

        let handle = if has_handle {
            if let Some(ref access) = args.access {
                let drag_ids = if item.selected { selected_ids.clone() } else { None };
                build_item_handle(
                    ItemBindCtx {
                        list_key: &args.list_key,
                        group_id: group_id.map(str::to_owned),
                        index,
                        item_id: item.id.clone(),
                        item_label: item.label.clone(),
                        drag_ids,
                        draggable: item.draggable,
                        held,
                        is_kbd_lifted,
                        keyboard_mode: args.keyboard_mode,
                        presentation: args.presentation,
                        access,
                        on_move: &args.on_move,
                        on_move_multi: &args.on_move_multi,
                        on_drop_onto: &args.on_drop_onto,
                        can_drop_onto: &args.can_drop_onto,
                        can_move: &args.can_move,
                        on_drag_start: &args.on_drag_start,
                        labels: &args.labels,
                        measure,
                        scroll_key,
                        can_move_up,
                        can_move_down,
                        horizontal: args.horizontal,
                        long_press_lift: args.long_press_lift,
                    },
                    k.c.border_focus,
                )
            } else {
                SortableHandle::inert()
            }
        } else {
            SortableHandle::inert()
        };
        let mut content = item.content.into_el(handle);

        if is_pointer_dragged && matches!(args.presentation, SortableDragPresentation::Ghost { .. }) {
            *ghost_payload = Some(match item.ghost {
                Some(custom) => GhostPayload { content: custom.into_el(), is_custom: true },
                None => GhostPayload { content: content.clone(), is_custom: false },
            });
        }

        let meta = ItemA11yMeta {
            label: item.label.clone(),
            description: item.description,
            selected: item.selected,
            level: item.level,
            expanded: item.expanded,
            position_in_set: item.position_in_set,
            fallback_pos: (index + 1, count),
        };

        let slot = if uses_host {
            content = apply_host_content_a11y(content, meta);
            content = attach_host_press_handlers(
                content,
                item.on_press,
                item.on_double_press,
                !has_handle && kbd_focusable,
                k,
            );
            if !has_handle
                && let Some(ref access) = args.access
            {
                let drag_ids = if item.selected { selected_ids.clone() } else { None };
                content = wire_host_content_handlers(
                    content,
                    ItemBindCtx {
                        list_key: &args.list_key,
                        group_id: group_id.map(str::to_owned),
                        index,
                        item_id: item.id.clone(),
                        item_label: item.label,
                        drag_ids,
                        draggable: item.draggable,
                        held,
                        is_kbd_lifted,
                        keyboard_mode: args.keyboard_mode,
                        presentation: args.presentation,
                        access,
                        on_move: &args.on_move,
                        on_move_multi: &args.on_move_multi,
                        on_drop_onto: &args.on_drop_onto,
                        can_drop_onto: &args.can_drop_onto,
                        can_move: &args.can_move,
                        on_drag_start: &args.on_drag_start,
                        labels: &args.labels,
                        measure,
                        scroll_key,
                        can_move_up,
                        can_move_down,
                        horizontal: args.horizontal,
                        long_press_lift: args.long_press_lift,
                    },
                );
            }
            let inner = style_item_inner(
                content,
                ItemStyleCtx {
                    list_key: &args.list_key,
                    item_id: &item.id,
                    group_id,
                    index,
                    gap: args.gap,
                    drag_count,
                    presentation: args.presentation,
                    lift_style: args.lift_style,
                    clamp_bounds: lift_clamp_bounds,
                    list_spring,
                    snapshot: &args.snapshot,
                    is_pointer_dragged,
                    is_in_drag_group,
                    is_drop_onto_target,
                    is_kbd_lifted,
                    hide_inline_lift: false,
                    transparent_wrapper: true,
                    horizontal: args.horizontal,
                },
                k,
            );
            let mut slot =
                (if args.horizontal { el() } else { el().w_full() }).key(item_key(&args.list_key, &item.id)).role("none").drawn_rect_into(&rect).child(inner);
            if is_pointer_dragged && let Some(min_h) = clamped_slot_min_h {
                slot = slot.min_h(min_h);
            }
            if show_drop_bar {
                slot = if args.horizontal { attach_drop_indicator_h(slot, &args.list_key, args.gap, index, count, active_target, k) } else { attach_drop_indicator(slot, &args.list_key, args.gap, index, count, active_target, k) };
            }
            if held
                && let Some(ref access) = args.access
            {
                slot = wire_handle_slot_guard(slot, access, measure);
            }
            slot
        } else {
            let inner = style_item_inner(
                content,
                ItemStyleCtx {
                    list_key: &args.list_key,
                    item_id: &item.id,
                    group_id,
                    index,
                    gap: args.gap,
                    drag_count,
                    presentation: args.presentation,
                    lift_style: args.lift_style,
                    clamp_bounds: lift_clamp_bounds,
                    list_spring,
                    snapshot: &args.snapshot,
                    is_pointer_dragged,
                    is_in_drag_group,
                    is_drop_onto_target,
                    is_kbd_lifted,
                    hide_inline_lift: false,
                    transparent_wrapper: false,
                    horizontal: args.horizontal,
                },
                k,
            );
            let slot_base = apply_slot_a11y(el().key(item_key(&args.list_key, &item.id)), args.item_role, meta);
            let mut slot = (if args.horizontal { slot_base } else { slot_base.w_full() })
                .drawn_rect_into(&rect)
                .child(inner);
            if is_pointer_dragged && let Some(min_h) = clamped_slot_min_h {
                slot = slot.min_h(min_h);
            }
            slot = attach_item_press_handlers(
                slot,
                item.on_press,
                item.on_double_press,
                !has_handle && kbd_focusable,
                k,
            );
            if show_drop_bar {
                slot = if args.horizontal { attach_drop_indicator_h(slot, &args.list_key, args.gap, index, count, active_target, k) } else { attach_drop_indicator(slot, &args.list_key, args.gap, index, count, active_target, k) };
            }
            if let Some(ref access) = args.access {
                if has_handle {
                    if held {
                        slot = wire_handle_slot_guard(slot, access, measure);
                    }
                } else {
                    let drag_ids = if item.selected { selected_ids.clone() } else { None };
                    slot = wire_item_handlers(
                        slot,
                        ItemBindCtx {
                            list_key: &args.list_key,
                            group_id: group_id.map(str::to_owned),
                            index,
                            item_id: item.id,
                            item_label: item.label,
                            drag_ids,
                            draggable: item.draggable,
                            held,
                            is_kbd_lifted,
                            keyboard_mode: args.keyboard_mode,
                            presentation: args.presentation,
                            access,
                            on_move: &args.on_move,
                            on_move_multi: &args.on_move_multi,
                            on_drop_onto: &args.on_drop_onto,
                            can_drop_onto: &args.can_drop_onto,
                            can_move: &args.can_move,
                            on_drag_start: &args.on_drag_start,
                            labels: &args.labels,
                            measure,
                            scroll_key,
                            can_move_up,
                            can_move_down,
                            horizontal: args.horizontal,
                            long_press_lift: args.long_press_lift,
                        },
                    );
                }
            }
            slot
        };

        children.push(slot);
    }

    let body_key = match group_id {
        Some(gid) => format!("{}-body-{gid}", args.list_key),
        None => format!("{}-body", args.list_key),
    };
    let body = apply_wrapper_role(
        (if args.horizontal { row() } else { col().w_full() }).key(body_key).gap(args.gap).drawn_rect_into(body_rect).children(children),
        args.item_role.transparent_body(),
    );
    (body, measured_items)
}

fn attach_drop_indicator_h(
    mut slot: El,
    list_key: &str,
    gap: f32,
    index: usize,
    count: usize,
    active_target: Option<&super::machine::SortableTarget>,
    k: &Kit,
) -> El {
    let Some(t) = active_target else { return slot };
    let make_bar = || {
        el().key(format!("{list_key}-drop-bar"))
            .w(2.0)
            .radius(k.radius.xs.min(1.0))
            .fill(k.c.border_focus)
            .transition(Transition::none())
            .motion_intent(MotionIntent::CUT)
            .a11y_hidden()
    };
    if t.gap == index {
        let left = super::items::drop_indicator_pin_offset(gap, t.gap == 0);
        slot = slot.child(make_bar().pin(Some(left), Some(0.0), None, Some(0.0)));
    } else if t.gap == count && index + 1 == count {
        let right = super::items::drop_indicator_pin_offset(gap, true);
        slot = slot.child(make_bar().pin(None, Some(0.0), Some(right), Some(0.0)));
    }
    slot
}
