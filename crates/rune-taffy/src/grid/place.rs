//! Final grid item alignment, layout emission, and scrollable overflow contribution for
//! [`super::try_compute_grid_layout`].

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignItemsKeyword, AlignSelf, AvailableSpace, BoxSizing, CoreStyle, Overflow, Position,
};
use taffy::tree::{
    Layout, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, OofCandidates,
    RequestedAxis, RunMode, SizingMode,
};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::scratch::{
    FastGridItem, compute_scrollable_overflow_contribution, no_calc, resolve_self_alignment_safety,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

use super::grid_child_baseline_offset;

pub(super) fn align_and_position_item<F>(
    view: &mut LayoutStoreView<'_, F>,
    item: FastGridItem,
    grid_area: Rect<f32>,
    container_border: Rect<f32>,
    container_is_scroll_container: bool,
    bubbled_candidates: &mut OofCandidates,
) -> (Rect<f32>, f32, f32)
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let area_size = Size {
        width: grid_area.right - grid_area.left,
        height: grid_area.bottom - grid_area.top,
    };
    let (inset_h, inset_v) = {
        let cs = view.get_grid_child_style(item.node);
        let ins = cs.inset();
        (
            ins.horizontal_components()
                .map(|s| s.resolve_to_option(area_size.width, no_calc)),
            ins.vertical_components()
                .map(|s| s.resolve_to_option(area_size.height, no_calc)),
        )
    };
    let padding = item
        .padding
        .map(|p| p.resolve_or_zero(Some(area_size.width), no_calc));
    let border = item
        .border
        .map(|p| p.resolve_or_zero(Some(area_size.width), no_calc));
    let pb_size = (padding + border).sum_axes();
    let box_adj = if item.box_sizing == BoxSizing::ContentBox {
        pb_size
    } else {
        Size::ZERO
    };

    let inherent = item.size.maybe_resolve(area_size, no_calc).maybe_add(box_adj);
    let min_size = item
        .min_size
        .maybe_resolve(area_size, no_calc)
        .maybe_add(box_adj)
        .or(pb_size.map(Some))
        .maybe_max(pb_size);
    let max_size = item
        .max_size
        .maybe_resolve(area_size, no_calc)
        .maybe_add(box_adj);

    let align_h = match item.justify_self.keyword {
        AlignItemsKeyword::Normal => {
            if inherent.width.is_some() {
                AlignSelf::START
            } else {
                AlignSelf::STRETCH
            }
        }
        _ => item.justify_self,
    };
    let align_v = match item.align_self.keyword {
        AlignItemsKeyword::Normal => {
            if inherent.height.is_some() {
                AlignSelf::START
            } else {
                AlignSelf::STRETCH
            }
        }
        _ => item.align_self,
    };

    let margin = item
        .margin
        .map(|m| m.resolve_to_option(area_size.width, no_calc));
    let area_minus_m = Size {
        width: area_size
            .width
            .maybe_sub(margin.left)
            .maybe_sub(margin.right)
            .max(0.0),
        height: area_size
            .height
            .maybe_sub(margin.top)
            .maybe_sub(margin.bottom)
            .max(0.0),
    };

    let width = inherent.width.or_else(|| {
        if margin.left.is_some() && margin.right.is_some() && align_h == AlignSelf::STRETCH {
            Some(area_minus_m.width)
        } else {
            None
        }
    });
    let height = inherent.height.or_else(|| {
        if margin.top.is_some() && margin.bottom.is_some() && align_v == AlignSelf::STRETCH {
            Some(area_minus_m.height)
        } else {
            None
        }
    });
    let known_size = Size { width, height }.maybe_clamp(min_size, max_size);

    let mut layout_output = view.compute_child_layout(
        item.node,
        LayoutInput {
            known_dimensions: known_size,
            known_dimensions_are_definite: Size {
                width: true,
                height: true,
            },
            parent_size: area_size.map(Some),
            available_space: area_minus_m.map(AvailableSpace::Definite),
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Both,
            run_mode: RunMode::PerformLayout,
            vertical_margins_are_collapsible: Line::FALSE,
        },
    );
    let Size { width, height } = known_size
        .unwrap_or(layout_output.size)
        .maybe_clamp(min_size, max_size);

    let (x, _, x_margin) = align_item_axis(
        Line {
            start: grid_area.left,
            end: grid_area.right,
        },
        align_h,
        width,
        item.position,
        inset_h,
        margin.horizontal_components(),
    );
    let (y, y_without_rel, y_margin) = align_item_axis(
        Line {
            start: grid_area.top,
            end: grid_area.bottom,
        },
        align_v,
        height,
        item.position,
        inset_v,
        margin.vertical_components(),
    );

    let scrollbar_size = Size {
        width: if item.overflow.y == Overflow::Scroll {
            item.scrollbar_width
        } else {
            0.0
        },
        height: if item.overflow.x == Overflow::Scroll {
            item.scrollbar_width
        } else {
            0.0
        },
    };
    let resolved_margin = Rect {
        left: x_margin.start,
        right: x_margin.end,
        top: y_margin.start,
        bottom: y_margin.end,
    };

    let mut item_cands = layout_output.oof_candidates.take();
    if !item_cands.is_empty() {
        item_cands.translate(Point { x, y });
        bubbled_candidates.append(&mut item_cands);
    }

    view.set_unrounded_layout(
        item.node,
        &Layout {
            order: item.order,
            location: Point { x, y },
            size: Size { width, height },
            scrollable_overflow_rect: layout_output.scrollable_overflow_rect,
            scrollbar_size,
            padding,
            border,
            margin: resolved_margin,
        },
    );

    let contrib = compute_scrollable_overflow_contribution(
        Point {
            x: x - container_border.left,
            y: y - container_border.top,
        },
        Size { width, height },
        layout_output.scrollable_overflow_rect,
        item.overflow,
        item.contain,
        container_is_scroll_container,
    );
    let baseline = grid_child_baseline_offset(layout_output.baselines.first, height, item.overflow.y);
    (contrib, y_without_rel, baseline)
}

#[inline]
fn align_item_axis(
    area: Line<f32>,
    align: AlignSelf,
    resolved_size: f32,
    position: Position,
    inset: Line<Option<f32>>,
    margin: Line<Option<f32>>,
) -> (f32, f32, Line<f32>) {
    let non_auto = Line {
        start: margin.start.unwrap_or(0.0),
        end: margin.end.unwrap_or(0.0),
    };
    let area_size = (area.end - area.start).max(0.0);
    let free = (area_size - resolved_size - non_auto.sum()).max(0.0);
    let auto_cnt = margin.start.is_none() as u8 + margin.end.is_none() as u8;
    let auto_sz = if auto_cnt > 0 {
        free / auto_cnt as f32
    } else {
        0.0
    };
    let resolved_m = Line {
        start: margin.start.unwrap_or(auto_sz),
        end: margin.end.unwrap_or(auto_sz),
    };
    let overflows = resolved_size + non_auto.sum() > area_size;
    let kw = resolve_self_alignment_safety(align, overflows);
    let offset = match kw {
        AlignItemsKeyword::Start
        | AlignItemsKeyword::FlexStart
        | AlignItemsKeyword::Baseline
        | AlignItemsKeyword::Stretch => resolved_m.start,
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => {
            area_size - resolved_size - resolved_m.end
        }
        AlignItemsKeyword::Center => {
            (area_size - resolved_size + resolved_m.start - resolved_m.end) / 2.0
        }
        AlignItemsKeyword::Normal
        | AlignItemsKeyword::SelfStart
        | AlignItemsKeyword::SelfEnd => unreachable!(),
    };
    let without_rel = area.start + offset;
    let with_rel = if position == Position::Relative {
        without_rel + inset.start.or(inset.end.map(|p| -p)).unwrap_or(0.0)
    } else {
        without_rel
    };
    (with_rel, without_rel, resolved_m)
}