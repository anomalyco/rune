//! Flex container constant computation and anonymous flex item generation.

use crate::geom::{AvailableSpace, MaybeMath, MaybeResolve, Rect, ResolveOrZero, Size};
use crate::length::{CompactLength, LengthPercentageAuto};
use crate::scratch::{
    FlexItem, RectAxisExt, SizeAxisExt, sort_by_order_keys, wrap_is_multi_line, wrap_is_reverse,
};
use crate::solver::LayoutSolver;
use crate::solver::aspect::{ContainerCtx, resolve_container_size_and_ratio, resolve_flex_child_sizing};
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItemsKeyword, BoxGenerationMode, BoxSizing, Direction,
    Display, FlexDirection, FlexWrap, JustifyContent, OofCandidates, Overflow, Position,
};

use super::fast_row::FastChild;
use super::{AlgoConstants, resolve_normal_alignment};

pub(super) fn compute_constants(
    style: &LayoutStyle,
    ctx: ContainerCtx,
    known_dimensions: Size<Option<f32>>,
    known_dimensions_are_definite: Size<bool>,
    parent_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
) -> AlgoConstants {
    let dir = style.flex_direction();
    let is_row = dir.is_row();
    let is_column = dir.is_column();
    let wrap = style.flex_wrap();
    let (_, aspect_ratio) = resolve_container_size_and_ratio(style, ctx);
    let padding = style.padding().resolve_or_zero(parent_size.width);
    let border = style.border().resolve_or_zero(parent_size.width);
    let pb_sum = padding.sum_axes() + border.sum_axes();
    let adj = if style.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let align_items = resolve_normal_alignment(style.align_items());
    let align_content = match style.align_content() {
        AlignContent { keyword: AlignContentKeyword::Normal, .. } => AlignContent::STRETCH,
        ac => ac,
    };
    let justify_content = match style.justify_content() {
        JustifyContent { keyword: AlignContentKeyword::Normal, .. } => JustifyContent::FLEX_START,
        jc => jc,
    };
    let layout_direction = style.direction();
    let overflow = style.overflow();
    let sw = style.scrollbar_width();
    let scrollbar_gutter = overflow.transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let mut content_box_inset = padding + border;
    content_box_inset.bottom += scrollbar_gutter.y;
    match layout_direction {
        Direction::Ltr => content_box_inset.right += scrollbar_gutter.x,
        Direction::Rtl => content_box_inset.left += scrollbar_gutter.x,
    }
    let node_inner_size = known_dimensions.maybe_sub(content_box_inset.sum_axes());
    let known_main_size_is_definite = known_dimensions_are_definite.main_axis(dir);
    let has_definite_main_size = known_main_size_is_definite && known_dimensions.main_axis(dir).is_some();
    let has_definite_cross_size =
        known_dimensions_are_definite.cross_axis(dir) && known_dimensions.cross_axis(dir).is_some();
    let cross_axis_available_space_is_definite =
        has_definite_cross_size || available_space.cross_axis(dir).is_definite();
    let gap = style.gap().resolve_or_zero(node_inner_size.or(Size::ZERO.map(Some)));

    AlgoConstants {
        dir,
        layout_direction,
        is_row,
        is_column,
        is_wrap: wrap_is_multi_line(wrap),
        is_wrap_reverse: wrap_is_reverse(wrap),
        min_size: style.min_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(adj),
        max_size: style.max_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(adj),
        border,
        gap,
        content_box_inset,
        scrollbar_gutter,
        is_scroll_container,
        align_items,
        align_content,
        justify_content,
        node_outer_size: known_dimensions,
        node_inner_size,
        known_main_size_is_definite,
        has_definite_main_size,
        has_definite_cross_size,
        cross_axis_available_space_is_definite,
        container_size: Size::ZERO,
        inner_container_size: Size::ZERO,
    }
}

#[inline]
fn resolve_relative_inset(inset: Rect<Option<f32>>, c: &AlgoConstants) -> Size<f32> {
    let dir = c.dir;
    let main = if c.is_row && c.layout_direction.is_rtl() {
        inset.main_end(dir).or(inset.main_start(dir).map(|p| -p)).unwrap_or(0.0)
    } else {
        inset.main_start(dir).or(inset.main_end(dir).map(|p| -p)).unwrap_or(0.0)
    };
    let cross = if c.is_column && c.layout_direction.is_rtl() {
        inset.cross_end(dir).map(|p| -p).or(inset.cross_start(dir)).unwrap_or(0.0)
    } else {
        inset.cross_start(dir).or(inset.cross_end(dir).map(|p| -p)).unwrap_or(0.0)
    };
    Size::ZERO.with_main_axis(dir, main).with_cross_axis(dir, cross)
}

pub(super) fn generate_anonymous_flex_items(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    ctx: ContainerCtx,
    c: &AlgoConstants,
    in_whole_rows_col: bool,
) {
    let pct_res = if c.known_main_size_is_definite {
        c.node_inner_size
    } else {
        c.node_inner_size.with_main_axis(c.dir, None)
    };
    let m = solver.store.meta[node.0 as usize];
    let c_start = m.child_start as usize;
    let count = m.child_len() as usize;
    let base = solver.store.scratch.flex_items.len();
    solver.store.scratch.flex_items.reserve(count);
    let mut any_order = false;
    for index in 0..count {
        let child = SlotId(solver.store.curr_children[c_start + index]);
        let cs = &solver.store.styles[child.0 as usize];
        if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let parent_style = &solver.store.styles[node.0 as usize];
        let sizing = resolve_flex_child_sizing(parent_style, ctx, cs, in_whole_rows_col);
        let padding = cs.padding().resolve_or_zero(c.node_inner_size.width);
        let border = cs.border().resolve_or_zero(c.node_inner_size.width);
        let pb_sum = (padding + border).sum_axes();
        let adj = if cs.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
        let rel = if cs.position() == Position::Relative {
            let ins = cs.inset().zip_with_size(c.node_inner_size, |p, s| p.maybe_resolve(s));
            resolve_relative_inset(ins, c)
        } else {
            Size::ZERO
        };
        let css_order = cs.order();
        if css_order != 0 {
            any_order = true;
        }
        solver.store.scratch.flex_items.push(FlexItem {
            node: child.to_node(),
            order: index as u32,
            css_order,
            size: sizing.size.maybe_resolve(pct_res).maybe_apply_aspect_ratio(sizing.aspect_ratio).maybe_add(adj),
            size_style: sizing.size,
            min_size: sizing.min_size.maybe_resolve(pct_res).maybe_add(adj),
            max_size: sizing.max_size.maybe_resolve(pct_res).maybe_add(adj),
            aspect_ratio: sizing.aspect_ratio,
            relative_inset: rel,
            margin: cs.margin().resolve_or_zero(c.node_inner_size.width),
            margin_is_auto: cs.margin().map(LengthPercentageAuto::is_auto),
            padding,
            border,
            align_self: resolve_normal_alignment(cs.align_self().unwrap_or(c.align_items))
                .resolve_self_relative(cs.direction(), c.layout_direction, c.is_column),
            overflow: cs.overflow(),
            contain: cs.contain(),
            scrollbar_width: cs.scrollbar_width(),
            flex_grow: cs.flex_grow(),
            flex_shrink: cs.flex_shrink(),
            flex_basis_is_definite: false,
            flex_basis: 0.0,
            inner_flex_basis: 0.0,
            violation: 0.0,
            frozen: false,
            resolved_minimum_main_size: 0.0,
            hypothetical_inner_size: Size::ZERO,
            hypothetical_outer_size: Size::ZERO,
            target_size: Size::ZERO,
            outer_target_size: Size::ZERO,
            content_flex_fraction: 0.0,
            baseline: 0.0,
            offset_main: 0.0,
            offset_cross: 0.0,
            oof_candidates: OofCandidates::NONE,
        });
    }
    if any_order {
        let sc = &mut solver.store.scratch;
        let items = &mut sc.flex_items[base..];
        if !items.is_sorted_by_key(|it| it.css_order) {
            sort_by_order_keys(
                items,
                &mut sc.order_keys,
                &mut sc.peak_order_keys,
                |it| u64::from((it.css_order as u32) ^ (1u32 << 31)),
                super::sort_flex_items_by_keys,
            );
        }
    }
}

#[inline]
pub(super) fn determine_available_space(
    known: Size<Option<f32>>,
    outer: Size<AvailableSpace>,
    c: &AlgoConstants,
) -> Size<AvailableSpace> {
    Size {
        width: match known.width {
            Some(w) => AvailableSpace::Definite((w - c.content_box_inset.horizontal_axis_sum()).max(0.0)),
            None => outer.width.maybe_sub(c.content_box_inset.horizontal_axis_sum()).maybe_max(0.0),
        },
        height: match known.height {
            Some(h) => AvailableSpace::Definite((h - c.content_box_inset.vertical_axis_sum()).max(0.0)),
            None => outer.height.maybe_sub(c.content_box_inset.vertical_axis_sum()).maybe_max(0.0),
        },
    }
}

pub(in crate::flex) fn item_known_dimension_definiteness(c: &AlgoConstants, item: &FlexItem) -> Size<bool> {
    let dir = c.dir;
    let main_def = c.has_definite_main_size || item.flex_basis_is_definite;
    let has_auto = item.margin_is_auto.cross_start(dir) || item.margin_is_auto.cross_end(dir);
    let cross_sz = item.size_style.cross_axis(dir);
    let stretched = !has_auto
        && (cross_sz.is_stretch()
            || (item.align_self.keyword == AlignItemsKeyword::Stretch && cross_sz.is_auto()));
    let cross_def = stretched || item.size.cross_axis(dir).is_some() || (!c.is_row && c.cross_axis_available_space_is_definite);
    Size { width: true, height: true }.with_main_axis(dir, main_def).with_cross_axis(dir, cross_def)
}
/// Checks whether evaluating an auto-height child once in `PerformLayout` with
/// `known_dimensions.height = None` matches generic `enter_flex`'s two-pass `ComputeSize` +
/// `PerformLayout` (`known_dimensions.height = Some(h)`) output. When `definite_parent_h` is set,
/// non-leaf children are restricted to start-justified `Column` + `NoWrap` containers whose
/// visible grandchildren are parent-height-independent non-flexing leaves.
pub(super) fn auto_height_child_safe(
    store: &LayoutStore,
    child: SlotId,
    cs: &LayoutStyle,
    meta: SlotMeta,
    fc: &FastChild,
    definite_parent_h: bool,
) -> bool {
    let gc_len = meta.child_len() as usize;
    if gc_len == 0 {
        // `compute_leaf_layout` passes `known.width` on `ComputeSize` and `Size::NONE` plus
        // `avail.width = known.width - inset_sum.width` on `PerformLayout`. Require zero
        // horizontal inset so callbacks such as `picture_size` see the identical width.
        return fc.padding.left == 0.0
            && fc.padding.right == 0.0
            && fc.border.left == 0.0
            && fc.border.right == 0.0
            && (fc.overflow.y != Overflow::Scroll || fc.scrollbar_width == 0.0);
    }
    if !store.scroll_cull_targets.is_empty()
        && store.scroll_cull_targets.iter().any(|t| t.list_slot == child || t.vp_slot == child)
    {
        return false;
    }
    if cs.display() != Display::Flex
        || cs.flex_wrap() != FlexWrap::NoWrap
        || cs.gap().height.into_raw().is_percent()
        || (cs.overflow().x == Overflow::Scroll && cs.scrollbar_width() != 0.0)
    {
        return false;
    }
    let dir = cs.flex_direction();
    if definite_parent_h
        && (dir != FlexDirection::Column
            || !matches!(
                cs.justify_content().keyword(),
                AlignContentKeyword::Normal
                    | AlignContentKeyword::FlexStart
                    | AlignContentKeyword::Start
            ))
    {
        return false;
    }
    let is_row = dir.is_row();
    let gc_start = meta.child_start as usize;
    for j in 0..gc_len {
        let gc_idx = store.curr_children[gc_start + j] as usize;
        let gc = &store.styles[gc_idx];
        if gc.box_generation_mode() == BoxGenerationMode::None || gc.position().is_out_of_flow() {
            continue;
        }
        if !gc.is_inline_only() {
            if gc.position() == Position::Relative {
                let ins = gc.inset();
                if ins.top.into_raw().uses_percentage() || ins.bottom.into_raw().uses_percentage() {
                    return false;
                }
            }
            if definite_parent_h {
                let m = gc.margin();
                if m.top.is_auto() || m.bottom.is_auto() {
                    return false;
                }
            }
        }
        if definite_parent_h {
            let gc_h = gc.size().height;
            let gc_fb = gc.flex_basis();
            if store.meta[gc_idx].child_len() != 0
                || !gc.ignores_parent_height()
                || gc.flex_grow() != 0.0
                || gc.flex_shrink() != 0.0
                || !(gc_h.is_auto() || gc_h.into_raw().is_length())
                || !(gc_fb.is_auto() || gc_fb.into_raw().is_length())
            {
                return false;
            }
        } else if is_row {
            // Inside `Row`/`RowReverse`, generic `FinalPass` supplies definite height availability;
            // admit only explicit finite `Length`-height leaves so neither nested containers nor
            // height-sensitive leaf callbacks observe `MaxContent` vs definite height.
            let h_raw = gc.size().height.into_raw();
            if !gc.ignores_parent_height()
                || store.meta[gc_idx].child_len() != 0
                || !h_raw.is_length()
                || !h_raw.value().is_finite()
            {
                return false;
            }
        } else if gc.flex_grow() != 0.0 {
            return false;
        }
    }
    true
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn raw_is_neg_or_non_finite(raw: CompactLength) -> bool {
    if raw.is_auto() {
        false
    } else {
        let v = raw.value();
        !v.is_finite() || v < 0.0
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn node_height_monotonic(st: &LayoutStyle, has_children: bool) -> bool {
    let fg = st.flex_grow();
    let fs = st.flex_shrink();
    if st.aspect_ratio().is_some()
        || !fg.is_finite()
        || fg < 0.0
        || !fs.is_finite()
        || fs < 0.0
        || st.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
    {
        return false;
    }
    if has_children
        && (st.display() != Display::Flex
            || st.flex_wrap() != FlexWrap::NoWrap
            || st.whole_rows_column()
            || st.align_items().keyword == AlignItemsKeyword::Baseline
            || raw_is_neg_or_non_finite(st.gap().height.into_raw()))
    {
        return false;
    }
    let pad = st.padding();
    if raw_is_neg_or_non_finite(pad.top.into_raw())
        || raw_is_neg_or_non_finite(pad.bottom.into_raw())
    {
        return false;
    }
    if !st.is_inline_only() {
        let m = st.margin();
        let (mt, mb) = (m.top.into_raw(), m.bottom.into_raw());
        let b = st.border();
        let sw = st.scrollbar_width();
        let zero_or_auto = |r: CompactLength| r.is_auto() || ((r.is_length() || r.is_percent()) && r.value() == 0.0);
        if raw_is_neg_or_non_finite(mt)
            || raw_is_neg_or_non_finite(mb)
            || (!(zero_or_auto(mt) && zero_or_auto(mb)) && !st.max_size().height.is_auto())
            || raw_is_neg_or_non_finite(b.top.into_raw())
            || raw_is_neg_or_non_finite(b.bottom.into_raw())
            || !sw.is_finite()
            || sw < 0.0
        {
            return false;
        }
    }
    true
}

/// Returns whether `root`'s in-flow subtree is guaranteed monotonic in vertical available space
/// (`MinContent <= MaxContent`), memoized across solves in `SolverScratch::height_mono` and
/// invalidated via `LayoutStore::invalidate_cull_column_slot` / `clear_cull_column_caches`.
///
/// Rejects non-flex containers (`Grid` / `Block`), wrapped flex containers (preventing cross-axis
/// wrap coupling), `aspect_ratio`, `whole_rows_column`, `baseline` alignment, non-finite/negative
/// flex factors, and non-finite/negative vertical margins, padding, borders, gaps, or scrollbars.
/// Out-of-flow and `Display::None` descendants are skipped because they do not affect intrinsic height.
pub(super) fn subtree_height_monotonic(store: &mut LayoutStore, root: SlotId) -> bool {
    let root_idx = root.0 as usize;
    if let Some(&cached) = store.scratch.height_mono.get(root_idx)
        && cached != 0
    {
        return cached == 1;
    }
    let n = store.meta.len();
    if store.scratch.height_mono.len() < n {
        store.scratch.height_mono.resize(n, 0);
        store.scratch.peak_height_mono = store.scratch.peak_height_mono.max(n);
    }
    let meta = &store.meta;
    let styles = &store.styles;
    let children = &store.curr_children;
    let memo = &mut store.scratch.height_mono;
    let stack = &mut store.scratch.height_mono_stack;
    stack.clear();
    stack.push((root.0, 0));
    let mut last_bad = false;
    'dfs: while let Some(&(raw, mut next_j)) = stack.last() {
        let top_idx = stack.len() - 1;
        let idx = raw as usize;
        if next_j > 0 && last_bad {
            memo[idx] = 2;
            stack.pop();
            continue;
        }
        last_bad = false;
        let m = meta[idx];
        let c_len = m.child_len();
        if next_j == 0 {
            match memo[idx] {
                1 => {
                    stack.pop();
                    continue;
                }
                2 => {
                    last_bad = true;
                    stack.pop();
                    continue;
                }
                _ => {}
            }
            let st = &styles[idx];
            if st.box_generation_mode() == BoxGenerationMode::None {
                memo[idx] = 1;
                stack.pop();
                continue;
            }
            if !node_height_monotonic(st, c_len > 0) {
                memo[idx] = 2;
                last_bad = true;
                stack.pop();
                continue;
            }
        }
        let c_start = m.child_start as usize;
        while next_j < c_len {
            let c_raw = children[c_start + next_j as usize];
            next_j += 1;
            let ci = c_raw as usize;
            let cs = &styles[ci];
            if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            match memo[ci] {
                1 => continue,
                2 => {
                    memo[idx] = 2;
                    last_bad = true;
                    stack.pop();
                    continue 'dfs;
                }
                _ => {
                    stack[top_idx].1 = next_j;
                    stack.push((c_raw, 0));
                    continue 'dfs;
                }
            }
        }
        memo[idx] = 1;
        stack.pop();
    }
    memo[root_idx] == 1
}
