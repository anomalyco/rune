//! Virtualized flat-row rendering support for [`SortableList`](super::SortableList), backed by
//! [`El::virtual_rows`].

mod handlers;
mod measure;
mod step;

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, GrowthSpec, Spring, col, el};

use super::handlers::{
    DragStartHandler, DropOntoHandler, MoveHandler, MultiMoveHandler, StateAccess,
};
use super::items::{
    ItemStyleCtx, SortableDragPresentation, SortableItem, attach_drop_indicator, build_ghost_el,
    item_key, style_item_inner,
};
use super::labels::LabelsFn;
use super::machine::{SortableKeyboardMode, SortablePhase, SortableState};
use super::measure::SortableMeasure;
use crate::Kit;

use handlers::{VirtualCtx, wire_virtual_container_handlers, wire_virtual_item_handlers};
pub(crate) use measure::VirtualMeasure;

pub(crate) type RowIdFn<S> = Rc<dyn for<'a> Fn(&'a S, usize) -> Cow<'a, str>>;
pub(crate) type RowBuildFn<S> = Rc<dyn Fn(&S, usize) -> SortableItem>;
pub(crate) type RowHeightFn<S> = Rc<dyn Fn(&S, usize) -> Option<f32>>;
pub(crate) type RowSelectedFn<S> = Rc<dyn Fn(&S, usize) -> bool>;

/// Primary virtual-row source attached via [`SortableList::virtual_rows`](super::SortableList::virtual_rows).
pub(crate) struct VirtualSpec<S: 'static> {
    pub count: usize,
    pub estimated_row_height: f32,
    pub id_fn: RowIdFn<S>,
    pub build_row: RowBuildFn<S>,
}

/// Optional virtual-row modifiers that may be configured before or after
/// [`SortableList::virtual_rows`](super::SortableList::virtual_rows).
pub(crate) struct VirtualOptions<S: 'static> {
    pub heights: Option<RowHeightFn<S>>,
    pub overscan: Option<(f32, f32)>,
    pub version: Option<u64>,
    pub selected: Option<RowSelectedFn<S>>,
}

impl<S: 'static> Default for VirtualOptions<S> {
    fn default() -> Self {
        Self { heights: None, overscan: None, version: None, selected: None }
    }
}

/// All non-content builder inputs needed to construct a virtualized [`SortableList`].
pub(crate) struct VirtualBuildArgs<S: 'static> {
    pub list_key: String,
    pub gap: f32,
    pub keyboard_mode: SortableKeyboardMode,
    pub presentation: SortableDragPresentation,
    pub allow_drop_onto: bool,
    pub list_spring: Spring,
    pub snapshot: SortableState,
    pub access: Option<StateAccess<S>>,
    pub on_move: Option<MoveHandler<S>>,
    pub on_move_multi: Option<MultiMoveHandler<S>>,
    pub on_drop_onto: Option<DropOntoHandler<S>>,
    pub on_drag_start: Option<DragStartHandler<S>>,
    pub labels: Option<LabelsFn>,
    pub measure: Rc<SortableMeasure>,
    pub active_scroll_key: Option<String>,
    pub spec: VirtualSpec<S>,
    pub opts: VirtualOptions<S>,
}

/// Result returned to [`SortableList::build`](super::SortableList::build): the virtual body column,
/// optional host-level floating ghost/lifted copy, and optional container-level handler attachment.
pub(crate) struct VirtualBuilt {
    pub body: El,
    pub ghost: Option<El>,
    pub wire_container: Box<dyn FnOnce(El) -> El>,
}

/// Builds the [`El::virtual_rows`] body column, caches pressed/dragged content for ghost and
/// offscreen-lift presentation, and wires container-level keyboard focus while lifted.
pub(crate) fn build_virtual_list<S: 'static>(args: VirtualBuildArgs<S>, k: &Kit) -> VirtualBuilt {
    let VirtualBuildArgs {
        list_key,
        gap,
        keyboard_mode,
        presentation,
        allow_drop_onto: default_drop_onto,
        list_spring,
        snapshot,
        access,
        on_move,
        on_move_multi,
        on_drop_onto,
        on_drag_start,
        labels,
        measure,
        active_scroll_key,
        spec,
        opts,
    } = args;

    let count = spec.count;
    let est_h = if spec.estimated_row_height.is_finite() {
        spec.estimated_row_height.max(1.0)
    } else {
        32.0
    };
    let held = snapshot.is_held();
    let vm = measure.virtual_measure();
    let build_gen = vm.begin_view_build(count, est_h, gap, held);

    let pointer_drag_info = match snapshot.phase() {
        SortablePhase::PointerDragging { item_id, from_index, .. } => {
            Some((item_id.clone(), *from_index))
        }
        _ => None,
    };
    let pressed_or_dragged_id: Option<String> = match snapshot.phase() {
        SortablePhase::Pressed { item_id, .. }
        | SortablePhase::PointerDragging { item_id, .. } => Some(item_id.clone()),
        _ => None,
    };
    let offscreen_lift = matches!(presentation, SortableDragPresentation::Lift)
        && pointer_drag_info.as_ref().is_some_and(|(_, from_idx)| !vm.is_row_visible(*from_idx));

    let ghost = match (&pointer_drag_info, presentation) {
        (Some((drag_id, _)), SortableDragPresentation::Ghost { opacity, .. }) => {
            vm.cached_drag_content(drag_id).map(|content| {
                measure.update_ghost_offset(snapshot.ghost_position());
                build_ghost_el(&list_key, content, opacity, &snapshot, &measure, k)
            })
        }
        (Some((drag_id, _)), SortableDragPresentation::Lift) if offscreen_lift => {
            vm.cached_drag_content(drag_id).map(|content| {
                measure.update_ghost_offset(snapshot.ghost_position());
                build_ghost_el(&list_key, content, 1.0, &snapshot, &measure, k)
            })
        }
        _ => None,
    };

    let ctx = access.map(|state| {
        Rc::new(VirtualCtx {
            list_key: list_key.clone(),
            state,
            id_fn: spec.id_fn.clone(),
            build_row: spec.build_row.clone(),
            selected: opts.selected.clone(),
            on_move,
            on_move_multi,
            on_drop_onto,
            on_drag_start,
            labels,
            measure: measure.clone(),
            scroll_key: active_scroll_key,
            presentation,
            keyboard_mode,
        })
    });

    let is_kbd_lifted_any = snapshot.keyboard_lifted_id().is_some();
    let container_ctx = ctx.clone();
    let wire_container: Box<dyn FnOnce(El) -> El> = Box::new(move |list| match container_ctx {
        Some(c) => wire_virtual_container_handlers(list, &c, is_kbd_lifted_any),
        None => list,
    });

    let active_target = snapshot
        .target()
        .filter(|t| !t.on_header && t.group.is_none() && !snapshot.is_target_noop())
        .cloned();
    let drag_count = if pointer_drag_info.is_some() { snapshot.dragging_ids().len() } else { 0 };
    let show_drop_bar = match presentation {
        SortableDragPresentation::Lift => is_kbd_lifted_any || drag_count > 1,
        SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Indicator => true,
    };

    let kit = Rc::new(k.clone());
    let key_list = list_key.clone();
    let key_id_fn = spec.id_fn.clone();


    let build_list_key = list_key.clone();
    let build_id_fn = spec.id_fn;
    let build_row_fn = spec.build_row;
    let build_selected = opts.selected;
    let build_measure = measure.clone();
    let build_snapshot = Rc::new(snapshot);
    let cache_for_presentation = matches!(
        presentation,
        SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Lift
    );

    let row_builder = move |s: &S, index: usize| -> El {
        let item_id = build_id_fn(s, index).into_owned();
        let item = build_row_fn(s, index);
        let allow_drop_onto = item.allow_drop_onto.unwrap_or(default_drop_onto);
        let pred_selected = build_selected.as_ref().is_some_and(|p| p(s, index));
        let is_selected = item.selected || pred_selected;

        let vm = build_measure.virtual_measure();
        let rect = vm.register_row(build_gen, index, item_id.clone(), allow_drop_onto, is_selected);

        if cache_for_presentation && pressed_or_dragged_id.as_deref() == Some(item_id.as_str()) {
            vm.cache_drag_content(&item_id, item.content.clone());
        }

        let is_pointer_dragged =
            pointer_drag_info.as_ref().is_some_and(|(id, _)| id.as_str() == item_id.as_str());
        let is_in_drag_group =
            pointer_drag_info.is_some() && build_snapshot.is_dragging(&item_id);
        let is_drop_onto_target = allow_drop_onto
            && !is_in_drag_group
            && pointer_drag_info.is_some()
            && build_snapshot.is_drop_onto_target(None, &item_id);
        let is_kbd_lifted = build_snapshot.keyboard_lifted_id() == Some(item_id.as_str());

        let inner = style_item_inner(
            item.content,
            ItemStyleCtx {
                list_key: &build_list_key,
                item_id: &item_id,
                group_id: None,
                index,
                gap,
                drag_count,
                presentation,
                list_spring,
                snapshot: &build_snapshot,
                is_pointer_dragged,
                is_in_drag_group,
                is_drop_onto_target,
                is_kbd_lifted,
                hide_inline_lift: offscreen_lift,
            },
            &kit,
        );

        let mut slot = el()
            .key(item_key(&build_list_key, &item_id))
            .role("listitem")
            .label(item.label.clone())
            .position_in_set(index + 1, count)
            .w_full()
            .drawn_rect_into(&rect)
            .child(inner);

        if show_drop_bar {
            slot = attach_drop_indicator(
                slot,
                &build_list_key,
                gap,
                index,
                count,
                active_target.as_ref(),
                &kit,
            );
        }

        if let Some(ref c) = ctx {
            slot = wire_virtual_item_handlers(
                slot,
                c,
                index,
                count,
                item_id,
                item.label,
                is_selected,
                held,
            );
        }
        slot
    };

    let vis_measure = measure.clone();
    let mut body = col()
        .key(format!("{list_key}-body"))
        .w_full()
        .gap(gap)
        .growth(GrowthSpec::default())
        .drawn_rect_into(measure.virtual_measure().body_rect())
        .virtual_rows(
            count,
            est_h,
            move |s: &S, i| Cow::Owned(item_key(&key_list, &key_id_fn(s, i))),
            row_builder,
        )
        .on_visible_rows(move |_: &mut S, range| {
            vis_measure.virtual_measure().set_visible_range(range);
            false
        });

    if let Some(heights) = opts.heights {
        body = body.virtual_row_heights(move |s: &S, i| heights(s, i));
    }
    if let Some((overscan, edge)) = opts.overscan {
        body = body.virtual_overscan(overscan, edge);
    }
    if let Some(version) = opts.version {
        body = body.virtual_rows_version(version);
    }

    VirtualBuilt { body, ghost, wire_container }
}
