//! Flex base sizing, line breaking, container main sizing, flexible length resolution, and
//! hypothetical cross sizing for [`super::compute_flexbox_layout`].

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Size};
use taffy::style::{AlignSelf, AvailableSpace, BoxSizing, CoreStyle, FlexboxItemStyle};
use taffy::style_helpers::{TaffyMaxContent, TaffyMinContent};
use taffy::tree::{
    LayoutFlexboxContainer, LayoutInput, LayoutOutput, LayoutPartialTree, RunMode, SizingMode,
    TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve};

use super::{AlgoConstants, item_known_dimension_definiteness, measure_child_size};
use crate::scratch::{
    FlexLineRange, PointAxisExt, RectAxisExt, RectAxisSumExt, SizeAxisExt,
    SizingKeywordResolution,
    SolverScratch, dir_cross_axis, dir_main_axis, no_calc, overflow_auto_min,
    resolve_sizing_keyword, sum_axis_gaps,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;
#[inline]
fn child_cross_avail_and_known_dims(
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    child_size: Size<Option<f32>>,
    child_min_size: Size<Option<f32>>,
    child_max_size: Size<Option<f32>>,
    child_aspect: Option<f32>,
    child_align_self: AlignSelf,
    child_margin: taffy::geometry::Rect<f32>,
    child_margin_is_auto: taffy::geometry::Rect<bool>,
) -> (Size<Option<f32>>, Size<Option<f32>>, AvailableSpace, Size<Option<f32>>, bool) {
    let dir = constants.dir;
    let cross_axis_parent_size = constants.node_inner_size.cross_axis(dir);
    let transferred_min_size = child_min_size.maybe_apply_aspect_ratio(child_aspect);
    let transferred_max_size = child_max_size.maybe_apply_aspect_ratio(child_aspect);
    let child_min_cross = transferred_min_size.cross_axis(dir);
    let child_max_cross = transferred_max_size.cross_axis(dir);

    let cross_axis_available_space = match available_space.cross_axis(dir) {
        AvailableSpace::Definite(val) => AvailableSpace::Definite(
            (cross_axis_parent_size.unwrap_or(val) - child_margin.cross_axis_sum(dir))
                .max(0.0)
                .maybe_clamp(child_min_cross, child_max_cross),
        ),
        AvailableSpace::MinContent => match child_min_cross {
            Some(min) => AvailableSpace::Definite(min),
            None => AvailableSpace::MinContent,
        },
        AvailableSpace::MaxContent => match child_max_cross {
            Some(max) => AvailableSpace::Definite(max),
            None => AvailableSpace::MaxContent,
        },
    };

    let mut child_cross_size_is_definite = child_size.cross_axis(dir).is_some();
    let child_known_dimensions = {
        let mut ckd = child_size.with_main_axis(dir, None);
        ckd.set_cross_axis(dir, ckd.cross_axis(dir).maybe_clamp(child_min_cross, child_max_cross));
        if child_align_self == AlignSelf::STRETCH
            && !child_margin_is_auto.cross_start(dir)
            && !child_margin_is_auto.cross_end(dir)
            && ckd.cross_axis(dir).is_none()
        {
            ckd.set_cross_axis(dir, cross_axis_available_space.into_option());
            child_cross_size_is_definite =
                !constants.is_wrap && constants.has_definite_cross_size && cross_axis_parent_size.is_some();
        }
        ckd
    };
    (transferred_min_size, transferred_max_size, cross_axis_available_space, child_known_dimensions, child_cross_size_is_definite)
}

#[cold]
#[inline(never)]
fn resolve_deferred_minimum_main_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let child_parent_size = Size::from_cross(dir, constants.node_inner_size.cross_axis(dir));
    let (child_node, child_size, child_min_size, child_max_size, child_aspect, child_align_self, child_margin, child_margin_is_auto, child_padding, child_border) = {
        let c = &view.store.scratch.flex_items[item_idx];
        (c.node, c.size, c.min_size, c.max_size, c.aspect_ratio, c.align_self, c.margin, c.margin_is_auto, c.padding, c.border)
    };
    let (_, transferred_max_size, cross_axis_available_space, child_known_dimensions, _) =
        child_cross_avail_and_known_dims(
            constants, available_space, child_size, child_min_size, child_max_size,
            child_aspect, child_align_self, child_margin, child_margin_is_auto,
        );
    let child_avail = Size::MIN_CONTENT.with_cross_axis(dir, cross_axis_available_space);
    let min_content_main = measure_child_size(
        view, child_node, child_known_dimensions, child_parent_size, child_avail, SizingMode::ContentSize, dir_main_axis(dir),
    );
    let pb_axes_sums = (child_padding + child_border).sum_axes().map(Some);
    let clamped = min_content_main
        .maybe_min(child_size.main_axis(dir))
        .maybe_min(transferred_max_size.main_axis(dir));
    let resolved = clamped.maybe_max(pb_axes_sums.main_axis(dir));
    view.store.scratch.flex_items[item_idx].resolved_minimum_main_size = resolved;
    resolved
}

pub(super) fn determine_flex_base_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    item_base: usize,
    item_end: usize,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let child_parent_size = Size::from_cross(dir, constants.node_inner_size.cross_axis(dir));
    let percent_res_main =
        if constants.known_main_size_is_definite { constants.node_inner_size.main_axis(dir) } else { None };

    for i in item_base..item_end {
        let (
            child_node, child_size, child_size_style, child_min_size, child_max_size,
            child_aspect, child_align_self, child_margin, child_margin_is_auto,
            child_padding, child_border, child_overflow,
        ) = {
            let c = &view.store.scratch.flex_items[i];
            (
                c.node, c.size, c.size_style, c.min_size, c.max_size,
                c.aspect_ratio, c.align_self, c.margin, c.margin_is_auto,
                c.padding, c.border, c.overflow,
            )
        };

        let (transferred_min_size, transferred_max_size, cross_axis_available_space, child_known_dimensions, child_cross_size_is_definite) =
            child_cross_avail_and_known_dims(
                constants, available_space, child_size, child_min_size, child_max_size,
                child_aspect, child_align_self, child_margin, child_margin_is_auto,
            );

        let (flex_basis_style, flex_basis_resolved) = {
            let cs = view.get_flexbox_child_style(child_node);
            let box_sizing_adj = if cs.box_sizing() == BoxSizing::ContentBox {
                (child_padding + child_border).sum_axes().main_axis(dir)
            } else {
                0.0
            };
            let fb_style = cs.flex_basis();
            let fb = fb_style.maybe_resolve(percent_res_main, no_calc).maybe_add(box_sizing_adj);
            (fb_style, fb)
        };

        let mut flex_basis_is_definite = false;
        let mut measured_flex_basis_avail: Option<AvailableSpace> = None;
        let mut flex_basis = 'fb: {
            let main_size = child_size.main_axis(dir);
            let main_stretch_size = percent_res_main.maybe_sub(child_margin.main_axis_sum(dir)).maybe_max(0.0);

            let keyword_main_avail = if flex_basis_style.is_content() {
                None
            } else if flex_basis_style.is_sizing_keyword() {
                match resolve_sizing_keyword(flex_basis_style, main_stretch_size, percent_res_main) {
                    Some(SizingKeywordResolution::Exact(sz)) => {
                        flex_basis_is_definite = true;
                        break 'fb sz;
                    }
                    Some(SizingKeywordResolution::Measure(avail)) => Some(avail),
                    None => None,
                }
            } else {
                if let Some(fb) = flex_basis_resolved.or(main_size.filter(|_| flex_basis_style.is_auto())) {
                    flex_basis_is_definite = true;
                    break 'fb fb;
                }
                if flex_basis_style.is_auto() {
                    match resolve_sizing_keyword(child_size_style.main_axis(dir), main_stretch_size, percent_res_main) {
                        Some(SizingKeywordResolution::Exact(sz)) => {
                            flex_basis_is_definite = true;
                            break 'fb sz;
                        }
                        Some(SizingKeywordResolution::Measure(avail)) => Some(avail),
                        None => None,
                    }
                } else {
                    None
                }
            };

            if child_cross_size_is_definite
                && let (Some(ratio), Some(cross)) = (child_aspect, child_known_dimensions.cross_axis(dir))
            {
                flex_basis_is_definite = true;
                break 'fb if constants.is_row { cross * ratio } else { cross / ratio };
            }

            let main_avail = keyword_main_avail.unwrap_or(
                if available_space.main_axis(dir) == AvailableSpace::MinContent {
                    AvailableSpace::MinContent
                } else {
                    AvailableSpace::MaxContent
                },
            );
            let child_avail = Size::MAX_CONTENT
                .with_main_axis(dir, main_avail)
                .with_cross_axis(dir, cross_axis_available_space);
            measured_flex_basis_avail = Some(main_avail);
            measure_child_size(
                view, child_node, child_known_dimensions, child_parent_size, child_avail, SizingMode::ContentSize, dir_main_axis(dir),
            )
        };

        let raw_flex_basis = flex_basis;
        let pb_main = child_padding.main_axis_sum(dir) + child_border.main_axis_sum(dir);
        flex_basis = flex_basis.max(pb_main);
        let inner_flex_basis = flex_basis - child_padding.main_axis_sum(dir) - child_border.main_axis_sum(dir);
        let pb_axes_sums = (child_padding + child_border).sum_axes().map(Some);

        let style_min_main = child_min_size.or(child_overflow.map(overflow_auto_min).into()).main_axis(dir);
        let resolved_min_main = match style_min_main {
            Some(min_main) => min_main,
            None if measured_flex_basis_avail == Some(AvailableSpace::MinContent) => {
                raw_flex_basis
                    .maybe_min(child_size.main_axis(dir))
                    .maybe_min(transferred_max_size.main_axis(dir))
                    .maybe_max(pb_axes_sums.main_axis(dir))
            }
            None if constants.has_definite_main_size
                && (child_size.main_axis(dir).is_some_and(|sz| sz <= flex_basis)
                    || (measured_flex_basis_avail == Some(AvailableSpace::MaxContent)
                        && child_aspect.is_none()
                        && view.child_count(child_node) == 0)) =>
            {
                // Deferred sentinel: `determine_container_main_size` is skipped and the clamped min-content
                // suggestion is `<= flex_basis` (bounded by `size.main` per CSS Flexbox §4.5 or monotonic
                // leaf `MaxContent`); resolved lazily in `resolve_flexible_lengths` with exact `pb_axes_sum` floor.
                f32::NAN
            }
            None => {
                let child_avail = Size::MIN_CONTENT.with_cross_axis(dir, cross_axis_available_space);
                let min_content_main = measure_child_size(
                    view, child_node, child_known_dimensions, child_parent_size, child_avail, SizingMode::ContentSize, dir_main_axis(dir),
                );
                min_content_main
                    .maybe_min(child_size.main_axis(dir))
                    .maybe_min(transferred_max_size.main_axis(dir))
                    .maybe_max(pb_axes_sums.main_axis(dir))
            }
        };

        let hyp_inner_min_main = if resolved_min_main.is_nan() {
            pb_axes_sums.main_axis(dir).unwrap_or(0.0).maybe_max(transferred_min_size.main_axis(dir))
        } else {
            resolved_min_main.maybe_max(transferred_min_size.main_axis(dir)).maybe_max(pb_axes_sums.main_axis(dir))
        };
        let hyp_inner = flex_basis.maybe_clamp(Some(hyp_inner_min_main), transferred_max_size.main_axis(dir));
        let hyp_outer = hyp_inner + child_margin.main_axis_sum(dir);

        let c = &mut view.store.scratch.flex_items[i];
        c.flex_basis_is_definite = flex_basis_is_definite;
        c.flex_basis = flex_basis;
        c.inner_flex_basis = inner_flex_basis;
        c.resolved_minimum_main_size = resolved_min_main;
        c.hypothetical_inner_size.set_main_axis(dir, hyp_inner);
        c.hypothetical_outer_size.set_main_axis(dir, hyp_outer);
    }
}

#[inline]
pub(super) fn collect_flex_lines(
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    scratch: &mut SolverScratch,
    item_base: usize,
    item_end: usize,
) {
    let dir = constants.dir;
    if !constants.is_wrap || !constants.known_main_size_is_definite {
        scratch.flex_lines.push(FlexLineRange {
            start: item_base as u32,
            end: item_end as u32,
            cross_size: 0.0,
            offset_cross: 0.0,
        });
        return;
    }

    let main_avail = match constants.max_size.main_axis(dir) {
        Some(max_size) => AvailableSpace::Definite({
            let avail = available_space.main_axis(dir).into_option().unwrap_or(max_size);
            let avail = if constants.has_definite_main_size { avail } else { avail.min(max_size) };
            avail.maybe_max(constants.min_size.main_axis(dir))
        }),
        None if !constants.is_row
            && !constants.has_definite_main_size
            && available_space.main_axis(dir).is_definite() =>
        {
            AvailableSpace::MaxContent
        }
        None => available_space.main_axis(dir),
    };

    match main_avail {
        AvailableSpace::MaxContent => {
            scratch.flex_lines.push(FlexLineRange {
                start: item_base as u32,
                end: item_end as u32,
                cross_size: 0.0,
                offset_cross: 0.0,
            });
        }
        AvailableSpace::MinContent => {
            scratch.flex_lines.reserve(item_end - item_base);
            for idx in item_base..item_end {
                scratch.flex_lines.push(FlexLineRange {
                    start: idx as u32,
                    end: (idx + 1) as u32,
                    cross_size: 0.0,
                    offset_cross: 0.0,
                });
            }
        }
        AvailableSpace::Definite(avail_main) => {
            let main_gap = constants.gap.main_axis(dir);
            let items = &scratch.flex_items;
            let mut cursor = item_base;
            while cursor < item_end {
                let mut line_length = 0.0;
                let mut end = item_end;
                for idx in cursor..item_end {
                    let gap_contrib = if idx == cursor { 0.0 } else { main_gap };
                    line_length += items[idx].hypothetical_outer_size.main_axis(dir) + gap_contrib;
                    if line_length > avail_main && idx != cursor {
                        end = idx;
                        break;
                    }
                }
                scratch.flex_lines.push(FlexLineRange {
                    start: cursor as u32,
                    end: end as u32,
                    cross_size: 0.0,
                    offset_cross: 0.0,
                });
                cursor = end;
            }
        }
    }
}

#[inline]
pub(super) fn determine_container_main_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    available_space: Size<AvailableSpace>,
    line_base: usize,
    line_end: usize,
    constants: &mut AlgoConstants,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let main_inset = constants.content_box_inset.main_axis_sum(dir);

    let outer_main_size = constants.node_outer_size.main_axis(dir).unwrap_or_else(|| {
        match available_space.main_axis(dir) {
            AvailableSpace::Definite(avail_main) => {
                let main_gap = constants.gap.main_axis(dir);
                let scratch = &view.store.scratch;
                let longest_line: f32 = scratch.flex_lines[line_base..line_end]
                    .iter()
                    .map(|line| {
                        let slice = &scratch.flex_items[line.start as usize..line.end as usize];
                        let gap = sum_axis_gaps(main_gap, slice.len());
                        let total: f32 = slice
                            .iter()
                            .map(|c| {
                                let pb = (c.padding + c.border).main_axis_sum(dir);
                                (c.flex_basis.maybe_max(c.min_size.main_axis(dir)) + c.margin.main_axis_sum(dir))
                                    .max(pb)
                            })
                            .sum();
                        total + gap
                    })
                    .max_by(|a, b| a.total_cmp(b))
                    .unwrap_or(0.0);
                let size = longest_line + main_inset;
                if line_end - line_base > 1 { size.max(avail_main) } else { size }
            }
            AvailableSpace::MinContent if constants.is_wrap => {
                let main_gap = constants.gap.main_axis(dir);
                let scratch = &view.store.scratch;
                let longest_line: f32 = scratch.flex_lines[line_base..line_end]
                    .iter()
                    .map(|line| {
                        let slice = &scratch.flex_items[line.start as usize..line.end as usize];
                        let gap = sum_axis_gaps(main_gap, slice.len());
                        let total: f32 = slice
                            .iter()
                            .map(|c| {
                                let pb = (c.padding + c.border).main_axis_sum(dir);
                                (c.flex_basis.maybe_max(c.min_size.main_axis(dir)) + c.margin.main_axis_sum(dir))
                                    .max(pb)
                            })
                            .sum();
                        total + gap
                    })
                    .max_by(|a, b| a.total_cmp(b))
                    .unwrap_or(0.0);
                longest_line + main_inset
            }
            AvailableSpace::MinContent | AvailableSpace::MaxContent => {
                let mut main_size = 0.0f32;
                for li in line_base..line_end {
                    let (start, end) = {
                        let l = view.store.scratch.flex_lines[li];
                        (l.start as usize, l.end as usize)
                    };
                    for i in start..end {
                        let (
                            node, style_min, style_pref, style_max, flex_basis, inner_flex_basis,
                            flex_grow, flex_shrink, resolved_min, margin_main, pb_main, is_scroll,
                            item_size, item_min, item_max, item_aspect, item_align_self, margin_cross,
                        ) = {
                            let it = &view.store.scratch.flex_items[i];
                            (
                                it.node,
                                it.min_size.main_axis(dir),
                                it.size.main_axis(dir),
                                it.max_size.main_axis(dir),
                                it.flex_basis,
                                it.inner_flex_basis,
                                it.flex_grow,
                                it.flex_shrink,
                                it.resolved_minimum_main_size,
                                it.margin.main_axis_sum(dir),
                                it.padding.main_axis_sum(dir) + it.border.main_axis_sum(dir),
                                it.is_scroll_container(),
                                it.size,
                                it.min_size,
                                it.max_size,
                                it.aspect_ratio,
                                it.align_self,
                                it.margin.cross_axis_sum(dir),
                            )
                        };
                        debug_assert!(!resolved_min.is_nan(), "deferred min-content must never reach determine_container_main_size");
                        let clamping_basis = if constants.is_row {
                            Some(flex_basis).maybe_max(style_pref)
                        } else {
                            Some(flex_basis)
                        };
                        let flex_basis_min = clamping_basis.filter(|_| flex_shrink == 0.0);
                        let flex_basis_max = clamping_basis.filter(|_| flex_grow == 0.0);
                        let min_main = style_min
                            .maybe_max(flex_basis_min)
                            .or(flex_basis_min)
                            .unwrap_or(resolved_min)
                            .max(resolved_min);
                        let max_main = style_max.maybe_min(flex_basis_max).or(flex_basis_max).unwrap_or(f32::INFINITY);

                        let content_contribution = match (min_main, style_pref, max_main) {
                            (min, Some(pref), max) if max <= min || max <= pref => pref.min(max).max(min) + margin_main,
                            (min, _, max) if max <= min => min + margin_main,
                            _ if is_scroll => flex_basis + margin_main,
                            (_, Some(pref), _) => {
                                let inner_main = pref.max(pb_main);
                                if constants.is_row {
                                    (inner_main + margin_main).maybe_clamp(style_min, style_max)
                                } else {
                                    (inner_main.max(flex_basis) + margin_main).maybe_clamp(style_min, style_max)
                                }
                            }
                            _ => {
                                let cross_parent = constants.node_inner_size.cross_axis(dir);
                                let cross_avail = available_space
                                    .cross_axis(dir)
                                    .map_definite_value(|val| (cross_parent.unwrap_or(val) - margin_cross).max(0.0))
                                    .maybe_clamp(item_min.cross_axis(dir), item_max.cross_axis(dir));
                                let child_avail = available_space.with_cross_axis(dir, cross_avail);
                                let child_known = {
                                    let mut ckd = item_size.with_main_axis(dir, None);
                                    let t_min = item_min.maybe_apply_aspect_ratio(item_aspect);
                                    let t_max = item_max.maybe_apply_aspect_ratio(item_aspect);
                                    ckd.set_cross_axis(dir, ckd.cross_axis(dir).maybe_clamp(t_min.cross_axis(dir), t_max.cross_axis(dir)));
                                    if item_align_self == AlignSelf::STRETCH && ckd.cross_axis(dir).is_none() {
                                        ckd.set_cross_axis(dir, cross_avail.into_option());
                                    }
                                    ckd
                                };
                                let measured_main = measure_child_size(
                                    view,
                                    node,
                                    child_known,
                                    constants.node_inner_size,
                                    child_avail,
                                    SizingMode::ContentSize,
                                    dir_main_axis(dir),
                                );
                                let transferred_main = item_aspect
                                    .zip(child_known.cross_axis(dir))
                                    .map(|(ratio, cross)| if constants.is_row { cross * ratio } else { cross / ratio });
                                let inner_main = measured_main.maybe_max(transferred_main);
                                if constants.is_row {
                                    (inner_main + margin_main).maybe_clamp(style_min, style_max)
                                } else {
                                    (inner_main.max(flex_basis) + margin_main).maybe_clamp(style_min, style_max)
                                }
                            }
                        };

                        let diff = content_contribution - flex_basis;
                        view.store.scratch.flex_items[i].content_flex_fraction = if diff > 0.0 {
                            diff / 1.0_f32.max(flex_grow)
                        } else if diff < 0.0 {
                            diff / (1.0_f32.max(flex_shrink) * inner_flex_basis)
                        } else {
                            0.0
                        };
                    }

                    let item_sum: f32 = view.store.scratch.flex_items[start..end]
                        .iter_mut()
                        .map(|item| {
                            let ff = item.content_flex_fraction;
                            let contrib = if ff > 0.0 {
                                1.0_f32.max(item.flex_grow) * ff
                            } else if ff < 0.0 {
                                let ssf = 1.0_f32.max(item.flex_shrink) * item.inner_flex_basis;
                                if ssf == 0.0 { 0.0 } else { ssf * ff }
                            } else {
                                0.0
                            };
                            let sz = item.flex_basis + contrib;
                            item.outer_target_size.set_main_axis(dir, sz);
                            item.target_size.set_main_axis(dir, sz);
                            sz
                        })
                        .sum();
                    let gap_sum = sum_axis_gaps(constants.gap.main_axis(dir), end - start);
                    main_size = main_size.max(item_sum + gap_sum);
                }
                main_size + main_inset
            }
        }
    });

    let outer_main_size = outer_main_size
        .maybe_clamp(constants.min_size.main_axis(dir), constants.max_size.main_axis(dir))
        .max(main_inset - constants.scrollbar_gutter.main_axis(dir));
    let inner_main_size = (outer_main_size - main_inset).max(0.0);
    constants.container_size.set_main_axis(dir, outer_main_size);
    constants.inner_container_size.set_main_axis(dir, inner_main_size);
    constants.node_inner_size.set_main_axis(dir, Some(inner_main_size));
}

#[inline]
pub(super) fn resolve_flexible_lengths<F>(
    view: &mut LayoutStoreView<'_, F>,
    line_start: usize,
    line_end: usize,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let total_main_gap = sum_axis_gaps(constants.gap.main_axis(dir), line_end - line_start);
    let (used_flex_factor, growing, shrinking, initial_free_space) = {
        let items = &mut view.store.scratch.flex_items[line_start..line_end];
        let total_hyp_outer: f32 = items.iter().map(|c| c.hypothetical_outer_size.main_axis(dir)).sum();
        let used_flex_factor = total_main_gap + total_hyp_outer;
        let target_inner = constants.node_inner_size.main_axis(dir).unwrap_or(0.0);
        let growing = used_flex_factor < target_inner;
        let shrinking = used_flex_factor > target_inner;
        let exactly_sized = !growing & !shrinking;

        for child in items.iter_mut() {
            let inner_target = child.hypothetical_inner_size.main_axis(dir);
            child.target_size.set_main_axis(dir, inner_target);
            if exactly_sized
                || (child.flex_grow == 0.0 && child.flex_shrink == 0.0)
                || (growing && child.flex_basis > inner_target)
                || (shrinking && child.flex_basis < inner_target)
            {
                child.frozen = true;
                child.outer_target_size.set_main_axis(dir, inner_target + child.margin.main_axis_sum(dir));
            }
        }
        if exactly_sized {
            return;
        }

        let used_space: f32 = total_main_gap
            + items
                .iter()
                .map(|c| if c.frozen { c.outer_target_size.main_axis(dir) } else { c.flex_basis + c.margin.main_axis_sum(dir) })
                .sum::<f32>();
        let initial_free_space = constants.node_inner_size.main_axis(dir).maybe_sub(used_space).unwrap_or(0.0);
        (used_flex_factor, growing, shrinking, initial_free_space)
    };

    // Stack-index `flex_unfrozen` so lazy `MinContent` probes into nested flex containers never clobber it.
    let unfrozen_base = view.store.scratch.flex_unfrozen.len();
    loop {
        let unfrozen_end = {
            let scratch = &mut view.store.scratch;
            scratch.flex_unfrozen.truncate(unfrozen_base);
            let items = &mut scratch.flex_items[line_start..line_end];
            let mut items_used_space = 0.0f32;
            let mut sum_flex_grow = 0.0f32;
            let mut sum_flex_shrink = 0.0f32;
            for (idx, child) in items.iter().enumerate() {
                if child.frozen {
                    items_used_space += child.outer_target_size.main_axis(dir);
                } else {
                    items_used_space += child.flex_basis + child.margin.main_axis_sum(dir);
                    sum_flex_grow += child.flex_grow;
                    sum_flex_shrink += child.flex_shrink;
                    scratch.flex_unfrozen.push(idx as u32);
                }
            }
            let unfrozen_end = scratch.flex_unfrozen.len();
            scratch.peak_flex_unfrozen = scratch.peak_flex_unfrozen.max(unfrozen_end);
            if unfrozen_end == unfrozen_base {
                break;
            }
            let used_space = total_main_gap + items_used_space;
            let unfrozen = &scratch.flex_unfrozen[unfrozen_base..unfrozen_end];

            let free_space = if growing && sum_flex_grow < 1.0 {
                (initial_free_space * sum_flex_grow - total_main_gap)
                    .maybe_min(constants.node_inner_size.main_axis(dir).maybe_sub(used_space))
            } else if shrinking && sum_flex_shrink < 1.0 {
                (initial_free_space * sum_flex_shrink - total_main_gap)
                    .maybe_max(constants.node_inner_size.main_axis(dir).maybe_sub(used_space))
            } else {
                constants.node_inner_size.main_axis(dir).maybe_sub(used_space).unwrap_or(used_flex_factor - used_space)
            };

            if free_space.is_normal() {
                if growing && sum_flex_grow > 0.0 {
                    for &idx in unfrozen {
                        let c = &mut items[idx as usize];
                        c.target_size.set_main_axis(dir, c.flex_basis + free_space * (c.flex_grow / sum_flex_grow));
                    }
                } else if shrinking && sum_flex_shrink > 0.0 {
                    let sum_scaled: f32 = unfrozen.iter().map(|&idx| {
                        let c = &items[idx as usize];
                        c.inner_flex_basis * c.flex_shrink
                    }).sum();
                    if sum_scaled > 0.0 {
                        for &idx in unfrozen {
                            let c = &mut items[idx as usize];
                            let ssf = c.inner_flex_basis * c.flex_shrink;
                            c.target_size.set_main_axis(dir, c.flex_basis + free_space * (ssf / sum_scaled));
                        }
                    }
                }
            }
            unfrozen_end
        };

        let mut total_violation = 0.0f32;
        for u in unfrozen_base..unfrozen_end {
            let item_idx = line_start + view.store.scratch.flex_unfrozen[u] as usize;
            let (target_main, mut min_main, max_main, flex_basis, pb_axes_sum_main) = {
                let c = &view.store.scratch.flex_items[item_idx];
                (
                    c.target_size.main_axis(dir),
                    c.resolved_minimum_main_size,
                    c.max_size.main_axis(dir),
                    c.flex_basis,
                    (c.padding + c.border).sum_axes().main_axis(dir),
                )
            };
            if min_main.is_nan() {
                if target_main.maybe_min(max_main) < flex_basis {
                    min_main = resolve_deferred_minimum_main_size(view, item_idx, constants, available_space);
                } else {
                    min_main = pb_axes_sum_main;
                }
            }
            let c = &mut view.store.scratch.flex_items[item_idx];
            let clamped = target_main.maybe_clamp(Some(min_main), max_main).max(0.0);
            c.violation = clamped - target_main;
            c.target_size.set_main_axis(dir, clamped);
            c.outer_target_size.set_main_axis(dir, clamped + c.margin.main_axis_sum(dir));
            total_violation += c.violation;
        }

        let scratch = &mut view.store.scratch;
        let items = &mut scratch.flex_items[line_start..line_end];
        for &idx in &scratch.flex_unfrozen[unfrozen_base..unfrozen_end] {
            let c = &mut items[idx as usize];
            c.frozen = if total_violation > 0.0 {
                c.violation > 0.0
            } else if total_violation < 0.0 {
                c.violation < 0.0
            } else {
                true
            };
        }
    }
    view.store.scratch.flex_unfrozen.truncate(unfrozen_base);
}

pub(super) fn determine_hypothetical_cross_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    line_base: usize,
    line_end: usize,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    for li in line_base..line_end {
        let (start, end) = {
            let l = view.store.scratch.flex_lines[li];
            (l.start as usize, l.end as usize)
        };
        for i in start..end {
            let (
                child_node, pb_cross, margin_main, margin_cross, min_size, max_size,
                aspect_ratio, size, size_style, target_size, known_def,
            ) = {
                let c = &view.store.scratch.flex_items[i];
                (
                    c.node,
                    (c.padding + c.border).cross_axis_sum(dir),
                    c.margin.main_axis_sum(dir),
                    c.margin.cross_axis_sum(dir),
                    c.min_size,
                    c.max_size,
                    c.aspect_ratio,
                    c.size,
                    c.size_style,
                    c.target_size,
                    item_known_dimension_definiteness(constants, c),
                )
            };

            let child_avail_main = (constants.container_size.main_axis(dir) - margin_main).max(0.0).into();
            let t_min_cross = min_size.maybe_apply_aspect_ratio(aspect_ratio).cross_axis(dir);
            let t_max_cross = max_size.maybe_apply_aspect_ratio(aspect_ratio).cross_axis(dir);
            let child_cross = size.cross_axis(dir).maybe_clamp(t_min_cross, t_max_cross).maybe_max(pb_cross);

            let child_avail_cross = available_space
                .cross_axis(dir)
                .map_definite_value(|val| (val - margin_cross).max(0.0))
                .maybe_clamp(t_min_cross, t_max_cross)
                .maybe_max(pb_cross);
            let cross_stretch = constants.node_inner_size.cross_axis(dir).maybe_sub(margin_cross).maybe_max(0.0);
            let child_avail_cross = match resolve_sizing_keyword(
                size_style.cross_axis(dir),
                cross_stretch,
                constants.node_inner_size.cross_axis(dir),
            ) {
                Some(SizingKeywordResolution::Measure(avail)) => avail,
                _ => child_avail_cross,
            };

            let child_inner_cross = child_cross.unwrap_or_else(|| {
                view.compute_child_layout(
                    child_node,
                    LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: SizingMode::ContentSize,
                        axis: dir_cross_axis(dir).into(),
                        known_dimensions: Size {
                            width: if constants.is_row { Some(target_size.width) } else { child_cross },
                            height: if constants.is_row { child_cross } else { Some(target_size.height) },
                        },
                        known_dimensions_are_definite: known_def,
                        parent_size: constants.node_inner_size,
                        available_space: Size {
                            width: if constants.is_row { child_avail_main } else { child_avail_cross },
                            height: if constants.is_row { child_avail_cross } else { child_avail_main },
                        },
                        vertical_margins_are_collapsible: Line::FALSE,
                    },
                )
                .size
                .get_abs(dir_cross_axis(dir))
                .maybe_clamp(t_min_cross, t_max_cross)
                .max(pb_cross)
            });

            let c = &mut view.store.scratch.flex_items[i];
            c.hypothetical_inner_size.set_cross_axis(dir, child_inner_cross);
            c.hypothetical_outer_size.set_cross_axis(dir, child_inner_cross + margin_cross);
        }
    }
}
