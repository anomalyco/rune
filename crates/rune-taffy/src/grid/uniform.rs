//! O(cols + rows) uniform fixed-track `Display::Grid` fast path.
//!
//! Covers `GridAutoFlow::Row` auto-placed 1x1 grids whose columns are uniform fixed `Length(w)`
//! tracks and whose rows are either uniform fixed `Length(h)` tracks or implicit `auto` tracks
//! filled by uniform definite `Length(h)` items (such as virtualized 2D grids), with non-negative
//! fixed gaps and margins, `BorderBox` sizing, and no spans, explicit placements, `Display::None`,
//! or out-of-flow children.
//!
//! Skips staging `FastGridItem`s and `FastTrack` sizing sweeps while matching `run_track_sizing`
//! and `align_tracks` floating-point addition order bit-for-bit, and resolves clean cached cells
//! directly via `CacheTree::cache_get` before recursing into `compute_child_layout`.

#![forbid(unsafe_code)]

use taffy::CacheTree;
use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace, BoxGenerationMode,
    BoxSizing, CompactLength, Contain, CoreStyle, Direction, GenericGridTemplateComponent,
    GenericRepetition, GridAutoFlow, GridContainerStyle, GridItemStyle, JustifyItems,
    LengthPercentage, Overflow, Position, RepetitionCount, TrackSizingFunction,
};
use taffy::style_helpers::TaffyZero;
use taffy::tree::{
    Baselines, Layout, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, NodeId,
    OofCandidates, OofPositioningArea, RequestedAxis, RunMode, SizingMode, TraversePartialTree,
};
use taffy::util::MaybeMath;

use crate::scratch::{
    FastTrack, apply_alignment_fallback, compute_alignment_offset,
    compute_scrollable_overflow_contribution, no_calc, resolve_self_alignment_safety,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

use super::{MAX_FAST_GRID_TRACKS, SimplePlace, parse_simple_placement};

#[cfg(test)]
thread_local! {
    static UNIFORM_GRID_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_CACHE_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_CHILD_COMPUTES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn uniform_grid_hits() -> u64 {
    UNIFORM_GRID_HITS.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_cache_hits() -> u64 {
    UNIFORM_GRID_CACHE_HITS.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_child_computes() -> u64 {
    UNIFORM_GRID_CHILD_COMPUTES.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_uniform_grid_hits() {
    UNIFORM_GRID_HITS.with(|c| c.set(0));
    UNIFORM_GRID_CACHE_HITS.with(|c| c.set(0));
    UNIFORM_GRID_CHILD_COMPUTES.with(|c| c.set(0));
}

pub(super) struct UniformGridCtx {
    pub(super) inputs: LayoutInput,
    pub(super) col_base: usize,
    pub(super) contain: Contain,
    pub(super) padding: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) padding_border_size: Size<f32>,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) preferred_size: Size<Option<f32>>,
    pub(super) scrollbar_gutter: Point<f32>,
    pub(super) is_scroll_container: bool,
    pub(super) content_box_inset: Rect<f32>,
    pub(super) align_content: AlignContent,
    pub(super) justify_content: AlignContent,
    pub(super) align_items: AlignItems,
    pub(super) justify_items: JustifyItems,
    pub(super) inner_min_size: Size<Option<f32>>,
    pub(super) inner_node_size: Size<Option<f32>>,
    pub(super) flow: GridAutoFlow,
    pub(super) gap: Size<LengthPercentage>,
}

#[derive(Clone, Copy)]
enum UniformRowSpec {
    Fixed { explicit_rows: usize, row_h: f32 },
    AutoFromItems,
}

#[inline(always)]
fn fixed_track_length(t: TrackSizingFunction) -> Option<f32> {
    let min_raw = t.min.into_raw();
    let max_raw = t.max.into_raw();
    if min_raw.tag() == CompactLength::LENGTH_TAG && max_raw.tag() == CompactLength::LENGTH_TAG {
        let min_v = min_raw.value();
        let max_v = max_raw.value();
        if min_v >= 0.0
            && !min_v.is_sign_negative()
            && min_v.is_finite()
            && min_v.to_bits() == max_v.to_bits()
        {
            return Some(min_v);
        }
    }
    None
}

#[inline(always)]
fn non_neg_length(raw: CompactLength) -> Option<f32> {
    if raw.tag() == CompactLength::LENGTH_TAG {
        let v = raw.value();
        if v >= 0.0 && !v.is_sign_negative() && v.is_finite() {
            return Some(v);
        }
    }
    None
}

fn inspect_uniform_explicit_axis(
    style: &CompactStyle,
    is_col: bool,
) -> Option<(usize, Option<f32>)> {
    let list = if is_col {
        style.grid_template_columns()
    } else {
        style.grid_template_rows()
    };
    let mut count = 0usize;
    let mut uniform: Option<f32> = None;
    if let Some(list) = list {
        for comp in list {
            match comp {
                GenericGridTemplateComponent::Single(t) => {
                    let v = fixed_track_length(t)?;
                    match uniform {
                        Some(prev) if prev.to_bits() != v.to_bits() => return None,
                        None => uniform = Some(v),
                        _ => {}
                    }
                    count = count.checked_add(1)?;
                    if count > MAX_FAST_GRID_TRACKS {
                        return None;
                    }
                }
                GenericGridTemplateComponent::Repeat(rep) => {
                    let RepetitionCount::Count(n) = rep.count() else {
                        return None;
                    };
                    if n == 0 || rep.lines_names().any(|mut names| names.next().is_some()) {
                        return None;
                    }
                    let rep_len = rep.tracks().len();
                    if rep_len == 0 {
                        return None;
                    }
                    for t in rep.tracks() {
                        let v = fixed_track_length(t)?;
                        match uniform {
                            Some(prev) if prev.to_bits() != v.to_bits() => return None,
                            None => uniform = Some(v),
                            _ => {}
                        }
                    }
                    let added = (n as usize).checked_mul(rep_len)?;
                    count = count.checked_add(added)?;
                    if count > MAX_FAST_GRID_TRACKS {
                        return None;
                    }
                }
            }
        }
    }
    Some((count, uniform))
}

/// Sums `[0.0, track_sz, gap, track_sz, gap, ..., track_sz, 0.0]` in the exact left-associative
/// order used by `grid_cols.iter().map(|t| t.base_size).sum()` for 0-ULP parity.
#[inline]
fn uniform_track_sum(count: usize, track_sz: f32, gap: f32) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..count {
        if i > 0 {
            sum += gap;
        }
        sum += track_sz;
    }
    sum
}

#[inline]
fn align_uniform_item_axis(
    area: Line<f32>,
    align: AlignSelf,
    resolved_size: f32,
    position: Position,
    inset: Line<Option<f32>>,
    margin: Line<f32>,
) -> f32 {
    let area_size = (area.end - area.start).max(0.0);
    let overflows = resolved_size + margin.sum() > area_size;
    let kw = resolve_self_alignment_safety(align, overflows);
    let offset = match kw {
        AlignItemsKeyword::Start
        | AlignItemsKeyword::FlexStart
        | AlignItemsKeyword::Baseline
        | AlignItemsKeyword::Stretch => margin.start,
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => {
            area_size - resolved_size - margin.end
        }
        AlignItemsKeyword::Center => (area_size - resolved_size + margin.start - margin.end) / 2.0,
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => {
            unreachable!()
        }
    };
    let mut start = area.start + offset;
    if position == Position::Relative {
        start += inset.start.or(inset.end.map(|p| -p)).unwrap_or(0.0);
    }
    start
}

pub(super) fn try_compute_uniform_grid<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    if ctx.flow != GridAutoFlow::Row {
        return None;
    }
    let col_gap = non_neg_length(ctx.gap.width.into_raw())?;
    let row_gap = non_neg_length(ctx.gap.height.into_raw())?;
    let child_count = view.child_count(node);
    if child_count == 0 {
        return None;
    }

    let (cols, col_w, row_spec) = {
        let style = &view.store.slots[u64::from(node) as usize].style;
        let (explicit_cols, col_w) = inspect_uniform_explicit_axis(style, true)?;
        let col_w = col_w?;
        if explicit_cols == 0 || explicit_cols > MAX_FAST_GRID_TRACKS {
            return None;
        }
        let (explicit_rows, explicit_row_h) = inspect_uniform_explicit_axis(style, false)?;
        let total_rows = explicit_rows.max(child_count.div_ceil(explicit_cols));
        if total_rows > MAX_FAST_GRID_TRACKS {
            return None;
        }
        let row_spec = if explicit_rows > 0 {
            let row_h = explicit_row_h?;
            if total_rows > explicit_rows {
                let auto_it = style.grid_auto_rows();
                if auto_it.len() == 0 {
                    return None;
                }
                for t in auto_it {
                    let v = fixed_track_length(t)?;
                    if v.to_bits() != row_h.to_bits() {
                        return None;
                    }
                }
            }
            UniformRowSpec::Fixed {
                explicit_rows,
                row_h,
            }
        } else {
            let auto_it = style.grid_auto_rows();
            if auto_it.len() == 0 {
                UniformRowSpec::AutoFromItems
            } else {
                let mut auto_h: Option<f32> = None;
                for t in auto_it {
                    let v = fixed_track_length(t)?;
                    match auto_h {
                        Some(prev) if prev.to_bits() != v.to_bits() => return None,
                        None => auto_h = Some(v),
                        _ => {}
                    }
                }
                UniformRowSpec::Fixed {
                    explicit_rows: 0,
                    row_h: auto_h?,
                }
            }
        };
        (explicit_cols, col_w, row_spec)
    };

    let explicit_rows = match row_spec {
        UniformRowSpec::Fixed { explicit_rows, .. } => explicit_rows,
        UniformRowSpec::AutoFromItems => 0,
    };
    let rows = explicit_rows.max(child_count.div_ceil(cols));

    // Validate every item before writing any child layout so non-uniform or exotic items fall back
    // cleanly with zero side effects.
    let mut auto_row_h: Option<f32> = None;
    for order in 0..child_count {
        let child = view.get_child_id(node, order);
        let cs = view.get_grid_child_style(child);
        if cs.box_generation_mode() == BoxGenerationMode::None
            || cs.position().is_out_of_flow()
            || cs.aspect_ratio().is_some()
            || cs.is_replaced()
            || cs.is_compressible_replaced()
            || cs.box_sizing() != BoxSizing::BorderBox
        {
            return None;
        }
        let item_dir = cs.direction();
        let align_self = cs
            .align_self()
            .unwrap_or(ctx.align_items)
            .resolve_self_relative(item_dir, Direction::Ltr, false);
        if align_self.keyword == AlignItemsKeyword::Baseline {
            return None;
        }
        if !matches!(
            parse_simple_placement(cs.grid_column()),
            Some(SimplePlace::Auto)
        ) || !matches!(
            parse_simple_placement(cs.grid_row()),
            Some(SimplePlace::Auto)
        ) {
            return None;
        }
        let size = cs.size();
        let item_w = non_neg_length(size.width.into_raw())?;
        let item_h = non_neg_length(size.height.into_raw())?;
        let min_s = cs.min_size();
        let max_s = cs.max_size();
        if !min_s.width.is_auto()
            || !min_s.height.is_auto()
            || !max_s.width.is_auto()
            || !max_s.height.is_auto()
        {
            return None;
        }
        let m = cs.margin();
        let _ = non_neg_length(m.left.into_raw())?;
        let _ = non_neg_length(m.right.into_raw())?;
        let m_top = non_neg_length(m.top.into_raw())?;
        let m_bottom = non_neg_length(m.bottom.into_raw())?;

        let p = cs.padding();
        let b = cs.border();
        let pad_l = non_neg_length(p.left.into_raw())?;
        let pad_r = non_neg_length(p.right.into_raw())?;
        let pad_t = non_neg_length(p.top.into_raw())?;
        let pad_b = non_neg_length(p.bottom.into_raw())?;
        let brd_l = non_neg_length(b.left.into_raw())?;
        let brd_r = non_neg_length(b.right.into_raw())?;
        let brd_t = non_neg_length(b.top.into_raw())?;
        let brd_b = non_neg_length(b.bottom.into_raw())?;
        let pb_w = (pad_l + brd_l) + (pad_r + brd_r);
        let pb_h = (pad_t + brd_t) + (pad_b + brd_b);
        if item_w < pb_w || item_h < pb_h {
            return None;
        }
        if matches!(row_spec, UniformRowSpec::AutoFromItems) {
            let eff_h = item_h + (m_top + m_bottom);
            match auto_row_h {
                Some(prev) if prev.to_bits() != eff_h.to_bits() => return None,
                None => auto_row_h = Some(eff_h),
                _ => {}
            }
        }
    }

    let (row_h, rows_are_auto) = match row_spec {
        UniformRowSpec::Fixed { row_h, .. } => (row_h, false),
        UniformRowSpec::AutoFromItems => (auto_row_h?, true),
    };

    let initial_col_sum = uniform_track_sum(cols, col_w, col_gap);
    if ctx.inputs.run_mode == RunMode::ComputeSize && ctx.inputs.axis == RequestedAxis::Horizontal {
        #[cfg(test)]
        UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        let width = (initial_col_sum + ctx.content_box_inset.horizontal_axis_sum())
            .maybe_clamp(ctx.min_size.width, ctx.max_size.width)
            .max(ctx.padding_border_size.width);
        return Some(LayoutOutput::from_outer_size(Size { width, height: 0.0 }));
    }

    let initial_row_sum = uniform_track_sum(rows, row_h, row_gap);
    if rows_are_auto && ctx.align_content == AlignContent::STRETCH {
        let free = if let Some(avail) = ctx.inner_node_size.height {
            avail - initial_row_sum
        } else {
            ctx.inner_min_size
                .height
                .map_or(0.0, |s| s - initial_row_sum)
        };
        if free > 0.0 {
            return None;
        }
    }

    let resolved_style_size = ctx.inputs.known_dimensions.or(ctx.preferred_size);
    let container_border_box = Size {
        width: resolved_style_size
            .width
            .unwrap_or_else(|| initial_col_sum + ctx.content_box_inset.horizontal_axis_sum())
            .maybe_clamp(ctx.min_size.width, ctx.max_size.width)
            .max(ctx.padding_border_size.width),
        height: resolved_style_size
            .height
            .unwrap_or_else(|| initial_row_sum + ctx.content_box_inset.vertical_axis_sum())
            .maybe_clamp(ctx.min_size.height, ctx.max_size.height)
            .max(ctx.padding_border_size.height),
    };
    if ctx.inputs.run_mode == RunMode::ComputeSize {
        #[cfg(test)]
        UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        return Some(LayoutOutput::from_outer_size(container_border_box));
    }

    debug_assert!(!view.in_whole_rows_col);
    let container_content_box = Size {
        width: (container_border_box.width - ctx.content_box_inset.horizontal_axis_sum()).max(0.0),
        height: (container_border_box.height - ctx.content_box_inset.vertical_axis_sum()).max(0.0),
    };

    // Column offsets in exact `align_tracks` addition order (stack for <= 128 cols).
    let mut col_stack = [0.0f32; 128];
    let use_stack = cols <= col_stack.len();
    {
        let free = container_content_box.width - initial_col_sum;
        let mode = apply_alignment_fallback(free, cols, ctx.justify_content);
        let first_off = compute_alignment_offset(free, cols, 0.0, mode, false, true);
        let step_off = compute_alignment_offset(free, cols, 0.0, mode, false, false);
        let mut cursor = ctx.padding.left + ctx.border.left;
        if use_stack {
            for (c, slot) in col_stack[..cols].iter_mut().enumerate() {
                let off = if c == 0 {
                    first_off
                } else {
                    cursor += col_gap;
                    step_off
                };
                let left = cursor + off;
                *slot = left;
                cursor = left + col_w;
            }
        } else {
            view.store.scratch.grid_cols.reserve(cols);
            for c in 0..cols {
                let off = if c == 0 {
                    first_off
                } else {
                    cursor += col_gap;
                    step_off
                };
                let left = cursor + off;
                cursor = left + col_w;
                let mut t = FastTrack::gutter(LengthPercentage::ZERO);
                t.offset = left;
                view.store.scratch.grid_cols.push(t);
            }
        }
    }

    let row_free = container_content_box.height - initial_row_sum;
    let row_mode = apply_alignment_fallback(row_free, rows, ctx.align_content);
    let row_first_off = compute_alignment_offset(row_free, rows, 0.0, row_mode, false, true);
    let row_step_off = compute_alignment_offset(row_free, rows, 0.0, row_mode, false, false);
    let mut row_cursor = ctx.padding.top + ctx.border.top;

    let mut item_overflow_rect = Rect::ZERO;
    let mut oof_candidates = OofCandidates::new();
    let mut first_y = 0.0f32;
    let mut first_h = 0.0f32;

    let mut order = 0usize;
    for r in 0..rows {
        if order >= child_count {
            break;
        }
        let row_off = if r == 0 {
            row_first_off
        } else {
            row_cursor += row_gap;
            row_step_off
        };
        let row_top = row_cursor + row_off;
        let row_bottom = row_top + row_h;
        row_cursor = row_bottom;

        for c in 0..cols {
            if order >= child_count {
                break;
            }
            let child = view.get_child_id(node, order);
            let col_left = if use_stack {
                col_stack[c]
            } else {
                view.store.scratch.grid_cols[ctx.col_base + c].offset
            };
            let col_right = col_left + col_w;
            let area_size = Size {
                width: col_right - col_left,
                height: row_bottom - row_top,
            };

            let (
                item_w,
                item_h,
                padding,
                border,
                resolved_margin,
                inset_h,
                inset_v,
                align_h,
                align_v,
                position,
                overflow,
                contain,
                scrollbar_width,
            ) = {
                let cs = view.get_grid_child_style(child);
                let size = cs.size();
                let item_w = size.width.into_raw().value();
                let item_h = size.height.into_raw().value();
                let p = cs.padding();
                let b = cs.border();
                let padding = Rect {
                    left: p.left.into_raw().value(),
                    right: p.right.into_raw().value(),
                    top: p.top.into_raw().value(),
                    bottom: p.bottom.into_raw().value(),
                };
                let border = Rect {
                    left: b.left.into_raw().value(),
                    right: b.right.into_raw().value(),
                    top: b.top.into_raw().value(),
                    bottom: b.bottom.into_raw().value(),
                };
                let m = cs.margin();
                let resolved_margin = Rect {
                    left: m.left.into_raw().value(),
                    right: m.right.into_raw().value(),
                    top: m.top.into_raw().value(),
                    bottom: m.bottom.into_raw().value(),
                };
                let ins = cs.inset();
                let inset_h = ins
                    .horizontal_components()
                    .map(|s| s.resolve_to_option(area_size.width, no_calc));
                let inset_v = ins
                    .vertical_components()
                    .map(|s| s.resolve_to_option(area_size.height, no_calc));
                let item_dir = cs.direction();
                let justify_self = cs
                    .justify_self()
                    .unwrap_or(ctx.justify_items)
                    .resolve_self_relative(item_dir, Direction::Ltr, true);
                let align_self = cs
                    .align_self()
                    .unwrap_or(ctx.align_items)
                    .resolve_self_relative(item_dir, Direction::Ltr, false);
                let align_h = match justify_self.keyword {
                    AlignItemsKeyword::Normal => AlignSelf::START,
                    _ => justify_self,
                };
                let align_v = match align_self.keyword {
                    AlignItemsKeyword::Normal => AlignSelf::START,
                    _ => align_self,
                };
                (
                    item_w,
                    item_h,
                    padding,
                    border,
                    resolved_margin,
                    inset_h,
                    inset_v,
                    align_h,
                    align_v,
                    cs.position(),
                    cs.overflow(),
                    cs.contain(),
                    cs.scrollbar_width(),
                )
            };

            let area_minus_m = Size {
                width: (area_size.width - resolved_margin.left - resolved_margin.right).max(0.0),
                height: (area_size.height - resolved_margin.top - resolved_margin.bottom).max(0.0),
            };
            let child_input = LayoutInput {
                known_dimensions: Size {
                    width: Some(item_w),
                    height: Some(item_h),
                },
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
            };
            let mut layout_output = if let Some(cached) = view.cache_get(child, &child_input) {
                #[cfg(test)]
                UNIFORM_GRID_CACHE_HITS.with(|c| c.set(c.get().wrapping_add(1)));
                cached
            } else {
                #[cfg(test)]
                UNIFORM_GRID_CHILD_COMPUTES.with(|c| c.set(c.get().wrapping_add(1)));
                view.compute_child_layout(child, child_input)
            };

            let x = align_uniform_item_axis(
                Line {
                    start: col_left,
                    end: col_right,
                },
                align_h,
                item_w,
                position,
                inset_h,
                resolved_margin.horizontal_components(),
            );
            let y = align_uniform_item_axis(
                Line {
                    start: row_top,
                    end: row_bottom,
                },
                align_v,
                item_h,
                position,
                inset_v,
                resolved_margin.vertical_components(),
            );
            if order == 0 {
                first_y = y;
                first_h = item_h;
            }

            let scrollbar_size = Size {
                width: if overflow.y == Overflow::Scroll {
                    scrollbar_width
                } else {
                    0.0
                },
                height: if overflow.x == Overflow::Scroll {
                    scrollbar_width
                } else {
                    0.0
                },
            };
            let mut item_cands = layout_output.oof_candidates.take();
            if !item_cands.is_empty() {
                item_cands.translate(Point { x, y });
                oof_candidates.append(&mut item_cands);
            }
            view.set_unrounded_layout(
                child,
                &Layout {
                    order: order as u32,
                    location: Point { x, y },
                    size: Size {
                        width: item_w,
                        height: item_h,
                    },
                    scrollable_overflow_rect: layout_output.scrollable_overflow_rect,
                    scrollbar_size,
                    padding,
                    border,
                    margin: resolved_margin,
                },
            );
            let contrib = compute_scrollable_overflow_contribution(
                Point {
                    x: x - ctx.border.left,
                    y: y - ctx.border.top,
                },
                Size {
                    width: item_w,
                    height: item_h,
                },
                layout_output.scrollable_overflow_rect,
                overflow,
                contain,
                ctx.is_scroll_container,
            );
            item_overflow_rect = item_overflow_rect.union(contrib);
            order += 1;
        }
    }

    let abs_inset = ctx.border
        + Rect {
            left: 0.0,
            right: ctx.scrollbar_gutter.x,
            top: 0.0,
            bottom: ctx.scrollbar_gutter.y,
        };
    let oof_positioning_area = Some(OofPositioningArea {
        size: container_border_box - abs_inset.sum_axes(),
        offset: Point {
            x: abs_inset.left,
            y: abs_inset.top,
        },
    });
    if ctx.is_scroll_container {
        item_overflow_rect.right += ctx.padding.right;
        item_overflow_rect.bottom += ctx.padding.bottom;
    }
    let grid_baseline = if ctx.contain.suppresses_baseline() {
        None
    } else {
        Some(first_y + first_h)
    };
    if !view.store.grid_infos.is_empty() {
        view.store.grid_infos.remove(&u64::from(node));
    }
    #[cfg(test)]
    UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));

    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_border_box,
        item_overflow_rect,
        Baselines::from_first(grid_baseline),
    );
    output.oof_candidates = oof_candidates;
    output.oof_positioning_area = oof_positioning_area;
    Some(output)
}

#[cfg(test)]
#[path = "uniform_tests.rs"]
mod uniform_tests;
