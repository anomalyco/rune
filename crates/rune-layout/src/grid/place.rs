//! Grid item alignment, final placement, baseline computation, and `DetailedGridInfo` recording.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::scratch::{
    GridItemState, GridTrackState, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety,
};
use crate::types::{
    AlignItemsKeyword, AlignSelf, BoxSizing, DetailedGridInfo, DetailedGridItemsInfo,
    DetailedGridTracksInfo, Layout, LayoutInput, LayoutOutput, Overflow, Position, RequestedAxis,
    RunMode, SizingMode,
};

use super::{finite_or_zero, finite_pos_or_zero};

#[inline]
pub(super) fn item_grid_area(
    cols: &[GridTrackState],
    rows: &[GridTrackState],
    item: &GridItemState,
) -> Rect<f32> {
    let cs = 2 * item.col_start as usize + 1;
    let ce = 2 * item.col_end.saturating_sub(1) as usize + 1;
    let rs = 2 * item.row_start as usize + 1;
    let re = 2 * item.row_end.saturating_sub(1) as usize + 1;
    let left = cols.get(cs).map_or(0.0, |t| t.offset);
    let right = cols.get(ce).map_or(left, |t| t.offset + t.base_size);
    let top = rows.get(rs).map_or(0.0, |t| t.offset);
    let bottom = rows.get(re).map_or(top, |t| t.offset + t.base_size);
    Rect { left, right, top, bottom }
}

pub(super) struct PreparedPlacement {
    pub(super) area: Rect<f32>,
    pub(super) known: Size<Option<f32>>,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) padding: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) margin: Rect<Option<f32>>,
    pub(super) align_h: AlignSelf,
    pub(super) align_v: AlignSelf,
    pub(super) input: LayoutInput,
}

pub(super) fn prepare_item_placement(item: &GridItemState, area: Rect<f32>) -> PreparedPlacement {
    let area_size = Size {
        width: (area.right - area.left).max(0.0),
        height: (area.bottom - area.top).max(0.0),
    };
    let padding = item.padding.resolve_or_zero(Some(area_size.width)).map(finite_or_zero);
    let border = item.border.resolve_or_zero(Some(area_size.width)).map(finite_or_zero);
    let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
    let pb = (padding + border).sum_axes().map(finite_or_zero);
    let adj = if item.box_sizing == BoxSizing::ContentBox { pb } else { Size::ZERO };
    let inherent = item.size.maybe_resolve(area_size).maybe_add(adj).map(finite);
    let min_size = item.min_size.maybe_resolve(area_size).maybe_add(adj).map(finite).or(pb.map(Some)).maybe_max(pb);
    let max_size = item.max_size.maybe_resolve(area_size).maybe_add(adj).map(finite);
    let align_h = match item.justify_self.keyword {
        AlignItemsKeyword::Normal => if inherent.width.is_some() { AlignSelf::START } else { AlignSelf::STRETCH },
        _ => item.justify_self,
    };
    let align_v = match item.align_self.keyword {
        AlignItemsKeyword::Normal => if inherent.height.is_some() { AlignSelf::START } else { AlignSelf::STRETCH },
        _ => item.align_self,
    };
    let margin = item.margin.map(|m| m.resolve_to_option(Some(area_size.width)).map(finite_or_zero));
    let area_minus_m = Size {
        width: finite_or_zero(area_size.width.maybe_sub(margin.left).maybe_sub(margin.right)).max(0.0),
        height: finite_or_zero(area_size.height.maybe_sub(margin.top).maybe_sub(margin.bottom)).max(0.0),
    };
    let width = inherent.width.or_else(|| {
        if margin.left.is_some() && margin.right.is_some() && align_h.keyword == AlignItemsKeyword::Stretch {
            Some(area_minus_m.width)
        } else {
            None
        }
    });
    let height = inherent.height.or_else(|| {
        if margin.top.is_some() && margin.bottom.is_some() && align_v.keyword == AlignItemsKeyword::Stretch {
            Some(area_minus_m.height)
        } else {
            None
        }
    });
    let known = Size { width, height }.maybe_apply_aspect_ratio(item.aspect_ratio).map(finite).maybe_clamp(min_size, max_size);
    let input = LayoutInput {
        known_dimensions: known,
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: area_size.map(Some),
        available_space: area_minus_m.map(AvailableSpace::Definite),
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        run_mode: RunMode::PerformLayout,
        vertical_margins_are_collapsible: Line::FALSE,
    };
    PreparedPlacement { area, known, min_size, max_size, padding, border, margin, align_h, align_v, input }
}

pub(super) fn finalize_item_layout(
    item: &GridItemState,
    prep: &PreparedPlacement,
    inset_h: Line<Option<f32>>,
    inset_v: Line<Option<f32>>,
    row_max_baseline: Option<f32>,
    container_border: Rect<f32>,
    container_is_scroll: bool,
    out: &LayoutOutput,
) -> (Layout, Rect<f32>, f32, f32) {
    let out_size = out.size.map(|v| if v.is_finite() { v } else { 0.0 });
    let size = prep.known.unwrap_or(out_size).maybe_clamp(prep.min_size, prep.max_size);
    let (x, _, xm) = align_item_axis(
        prep.area.horizontal_components(),
        prep.align_h,
        size.width,
        item.position,
        inset_h,
        prep.margin.horizontal_components(),
        0.0,
    );
    let b_shift = if item.align_self.keyword == AlignItemsKeyword::Baseline
        && let (Some(max_b), Some(own_b)) = (row_max_baseline, item.baseline)
    {
        finite_or_zero(max_b - own_b).max(0.0)
    } else {
        0.0
    };
    let (y, y_no_rel, ym) = align_item_axis(
        prep.area.vertical_components(),
        prep.align_v,
        size.height,
        item.position,
        inset_v,
        prep.margin.vertical_components(),
        b_shift,
    );
    let layout = Layout {
        order: item.order,
        location: Point { x, y },
        size,
        scrollable_overflow_rect: out.scrollable_overflow_rect,
        scrollbar_size: {
            let sw = finite_pos_or_zero(item.scrollbar_width);
            Size {
                width: if item.overflow.y == Overflow::Scroll { sw } else { 0.0 },
                height: if item.overflow.x == Overflow::Scroll { sw } else { 0.0 },
            }
        },
        padding: prep.padding,
        border: prep.border,
        margin: Rect { left: xm.start, right: xm.end, top: ym.start, bottom: ym.end },
    };
    let contrib = compute_scrollable_overflow_contribution(
        Point { x: x - container_border.left, y: y - container_border.top },
        size,
        out.scrollable_overflow_rect,
        item.overflow,
        item.contain,
        container_is_scroll,
    );
    let baseline = grid_child_baseline(out.baselines.first, size.height, item.overflow.y);
    (layout, contrib, y_no_rel, baseline)
}

#[inline]
pub(super) fn grid_child_baseline(first: Option<f32>, height: f32, overflow_y: Overflow) -> f32 {
    let height = finite_or_zero(height);
    let first = first.filter(|v| v.is_finite());
    if overflow_y.is_scroll_container() {
        first.unwrap_or(height).min(height).max(0.0)
    } else {
        first.unwrap_or(height)
    }
}

#[inline]
pub(super) fn align_item_axis(
    area: Line<f32>,
    align: AlignSelf,
    resolved_size: f32,
    position: Position,
    inset: Line<Option<f32>>,
    margin: Line<Option<f32>>,
    baseline_shift: f32,
) -> (f32, f32, Line<f32>) {
    let margin = margin.map(|m| m.map(finite_or_zero));
    let inset = inset.map(|i| i.map(finite_or_zero));
    let non_auto = finite_or_zero(margin.start.unwrap_or(0.0) + margin.end.unwrap_or(0.0));
    let area_len = (area.end - area.start).max(0.0);
    let free = finite_or_zero(area_len - resolved_size - non_auto).max(0.0);
    let auto_cnt = margin.start.is_none() as u8 + margin.end.is_none() as u8;
    let auto_sz = if auto_cnt > 0 { free / auto_cnt as f32 } else { 0.0 };
    let rm = Line { start: margin.start.unwrap_or(auto_sz), end: margin.end.unwrap_or(auto_sz) };
    let kw = resolve_self_alignment_safety(align, resolved_size + non_auto > area_len);
    let offset = match kw {
        AlignItemsKeyword::Baseline => rm.start + baseline_shift,
        AlignItemsKeyword::Start | AlignItemsKeyword::FlexStart | AlignItemsKeyword::Stretch => rm.start,
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => area_len - resolved_size - rm.end,
        AlignItemsKeyword::Center => (area_len - resolved_size + rm.start - rm.end) * 0.5,
        _ => rm.start,
    };
    let no_rel = area.start + offset;
    let with_rel = if position == Position::Relative {
        no_rel + inset.start.or(inset.end.map(|p| -p)).unwrap_or(0.0)
    } else {
        no_rel
    };
    (with_rel, no_rel, rm)
}

pub(super) fn fill_detailed_grid_info(
    dst: &mut DetailedGridInfo,
    cols: &[GridTrackState],
    rows: &[GridTrackState],
    items: &[GridItemState],
    col_neg: u16,
    col_exp: u16,
    col_count: u16,
    row_neg: u16,
    row_exp: u16,
    row_count: u16,
) {
    let fill_tracks =
        |out: &mut DetailedGridTracksInfo, ts: &[GridTrackState], neg: u16, exp: u16, total: u16| {
            let DetailedGridTracksInfo {
                negative_implicit_tracks,
                explicit_tracks,
                positive_implicit_tracks,
                positions,
                collapsed_tracks,
            } = out;
            *negative_implicit_tracks = neg;
            *explicit_tracks = exp;
            *positive_implicit_tracks = total.saturating_sub(neg.saturating_add(exp));
            positions.clear();
            positions.reserve(total as usize);
            collapsed_tracks.clear();
            for c in 0..total as usize {
                let t = &ts[2 * c + 1];
                positions.push(Line { start: t.offset, end: t.offset + t.base_size });
                if t.is_collapsed {
                    collapsed_tracks.push(c..c + 1);
                }
            }
        };
    let DetailedGridInfo { columns, rows: dst_rows, items: dst_items } = dst;
    fill_tracks(columns, cols, col_neg, col_exp, col_count);
    fill_tracks(dst_rows, rows, row_neg, row_exp, row_count);
    dst_items.clear();
    dst_items.reserve(items.len());
    dst_items.extend(items.iter().map(|it| DetailedGridItemsInfo {
        row_start: it.row_start.saturating_add(1),
        row_end: it.row_end.saturating_add(1),
        column_start: it.col_start.saturating_add(1),
        column_end: it.col_end.saturating_add(1),
    }));
}