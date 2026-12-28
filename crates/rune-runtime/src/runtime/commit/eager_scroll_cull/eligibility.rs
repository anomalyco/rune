//! Fail-closed style eligibility & per-row pinning predicates for eager scroll culling.

use rune_layout::prelude::{Direction, ExpandedDimension, Overflow};

use super::super::*;
use crate::el::{Flow, Pin};

#[inline(always)]
fn fixed_lp(d: LengthPercentage) -> Option<f32> {
    let raw = d.into_raw();
    (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()).then(|| raw.value())
}

#[inline(always)]
fn fixed_or_auto_lpa(v: LengthPercentageAuto) -> Option<Option<f32>> {
    let raw = v.into_raw();
    match raw.tag() {
        CompactLength::AUTO_TAG => Some(None),
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(Some(raw.value())),
        _ => None,
    }
}

#[inline(always)]
fn rect_lp_all_fixed(r: Rect<LengthPercentage>) -> bool {
    fixed_lp(r.left).is_some()
        && fixed_lp(r.right).is_some()
        && fixed_lp(r.top).is_some()
        && fixed_lp(r.bottom).is_some()
}

#[inline(always)]
fn lpa_non_neg_no_auto(v: LengthPercentageAuto) -> bool {
    let raw = v.into_raw();
    matches!(
        raw.tag(),
        CompactLength::LENGTH_TAG | CompactLength::PERCENT_TAG
    ) && raw.value().is_finite()
        && raw.value() >= 0.0
}

#[inline(always)]
#[doc(hidden)] pub fn margin_non_neg_no_auto(r: Rect<LengthPercentageAuto>) -> bool {
    lpa_non_neg_no_auto(r.left)
        && lpa_non_neg_no_auto(r.right)
        && lpa_non_neg_no_auto(r.top)
        && lpa_non_neg_no_auto(r.bottom)
}

#[inline(always)]
#[doc(hidden)] pub fn inset_all_auto(r: Rect<LengthPercentageAuto>) -> bool {
    r.left.is_auto() && r.right.is_auto() && r.top.is_auto() && r.bottom.is_auto()
}

/// Fast fail-closed style check matching `rune_layout::flex::cull::try_compute_culled_column_layout`.
#[inline]
#[doc(hidden)] pub fn list_style_eligible(st: &CompactStyle) -> bool {
    st.display() == Display::Flex
        && st.flex_direction() == FlexDirection::Column
        && st.flex_wrap() == FlexWrap::NoWrap
        && st.direction() == Direction::Ltr
        && st.box_sizing() == BoxSizing::BorderBox
        && st.aspect_ratio().is_none()
        && !st.whole_rows_column()
        && st.scrollbar_width() == 0.0
        && matches!(
            st.justify_content().keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
        )
        && matches!(
            st.align_content().keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
        )
        && fixed_lp(st.gap().height).is_some_and(|g| g >= 0.0)
}

/// Mirrors `rune_layout::flex::cull::derive_nowrap_row_height`: verifies an `Auto`-height `NoWrap`
/// horizontal `FlexDirection::Row` child has `> 0` fixed-height in-flow children and no
/// unclamped `Overflow::Visible` overflow against `max_size.height`.
#[inline]
fn derived_nowrap_row_eligible(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    row_slot: usize,
    cs: &CompactStyle,
) -> bool {
    if cs.display() != Display::Flex
        || cs.flex_direction() != FlexDirection::Row
        || cs.flex_wrap() != FlexWrap::NoWrap
        || cs.flex_basis().expand() != ExpandedDimension::Auto
        || cs.align_items().keyword == AlignItemsKeyword::Baseline
    {
        return false;
    }
    let Some(min_h) = fixed_or_auto_lpa(cs.min_size().height) else {
        return false;
    };
    let Some(max_h) = fixed_or_auto_lpa(cs.max_size().height) else {
        return false;
    };
    if min_h.is_some_and(|v| v < 0.0) || max_h.is_some_and(|v| v < 0.0) {
        return false;
    }
    let pad = cs.padding();
    let bdr = cs.border();
    let (Some(pt), Some(pb), Some(bt), Some(bb)) = (
        fixed_lp(pad.top),
        fixed_lp(pad.bottom),
        fixed_lp(bdr.top),
        fixed_lp(bdr.bottom),
    ) else {
        return false;
    };
    let pb_y = (pt + bt) + (pb + bb);
    let check_visible_clamp = max_h.is_some() && cs.overflow().y == Overflow::Visible;
    let mut max_child_outer_h = 0.0f32;
    let mut in_flow_count = 0usize;
    for child_slot in tree.children(row_slot) {
        if !tree.is_present(child_slot) {
            continue;
        }
        let child = tree.node(child_slot);
        let gs = taffy.style(child.taffy);
        if gs.display() == Display::None {
            continue;
        }
        if !matches!(gs.position(), Position::Static | Position::Relative)
            || (gs.position() == Position::Relative && !inset_all_auto(gs.inset()))
            || gs.box_sizing() != BoxSizing::BorderBox
            || gs.aspect_ratio().is_some()
            || gs
                .align_self()
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        {
            return false;
        }
        let ExpandedDimension::Length(gh) = gs.size().height.expand() else {
            return false;
        };
        if !gh.is_finite() || gh < 0.0 {
            return false;
        }
        let (Some(gc_min_h), Some(gc_max_h)) = (
            fixed_or_auto_lpa(gs.min_size().height),
            fixed_or_auto_lpa(gs.max_size().height),
        ) else {
            return false;
        };
        let (gp, gb, gm) = (gs.padding(), gs.border(), gs.margin());
        let (Some(gpt), Some(gpb), Some(gbt), Some(gbb)) = (
            fixed_lp(gp.top),
            fixed_lp(gp.bottom),
            fixed_lp(gb.top),
            fixed_lp(gb.bottom),
        ) else {
            return false;
        };
        if !lpa_non_neg_no_auto(gm.top) || !lpa_non_neg_no_auto(gm.bottom) {
            return false;
        }
        if check_visible_clamp {
            let gc_pb_y = (gpt + gbt) + (gpb + gbb);
            let gc_h = gh.maybe_clamp(gc_min_h, gc_max_h).max(gc_pb_y);
            let (rt, rb) = (gm.top.into_raw(), gm.bottom.into_raw());
            if rt.tag() == CompactLength::PERCENT_TAG || rb.tag() == CompactLength::PERCENT_TAG {
                return false;
            }
            max_child_outer_h = max_child_outer_h.max(gc_h + (rt.value() + rb.value()));
        }
        in_flow_count += 1;
    }
    if in_flow_count == 0 {
        return false;
    }
    if check_visible_clamp {
        let line_cross =
            max_child_outer_h.maybe_clamp(min_h.maybe_sub(pb_y), max_h.maybe_sub(pb_y));
        let h = (line_cross + pb_y).maybe_clamp(min_h, max_h).max(pb_y);
        if (max_child_outer_h + pb_y) > h {
            return false;
        }
    }
    true
}

/// Whether a viewport's single direct child `col()` wrapper is eligible to act as the culled row
/// list container.
#[inline]
pub(super) fn wrapper_style_eligible(cn: &Node, cst: &CompactStyle) -> bool {
    !cn.hidden()
        && !cn.virtual_list()
        && !cn.virtual_items()
        && cn.scroll.is_none()
        && cn.growth.is_none()
        && cn.above.is_none()
        && cn.sticky.is_none()
        && cn.flow() == Flow::Ltr
        && cn.in_flow()
        && !node_has_transform_or_motion(cn)
        && list_style_eligible(cst)
        && matches!(cst.position(), Position::Static | Position::Relative)
        && (cst.position() != Position::Relative || inset_all_auto(cst.inset()))
        && margin_non_neg_no_auto(cst.margin())
}

#[inline]
#[doc(hidden)] pub fn child_row_style_eligible(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    row_slot: usize,
    list_align: AlignItems,
) -> bool {
    let cs = taffy.style(tree.node(row_slot).taffy);
    if cs.display() == Display::None
        || !matches!(cs.position(), Position::Static | Position::Relative)
        || (cs.position() == Position::Relative && !inset_all_auto(cs.inset()))
        || cs.box_sizing() != BoxSizing::BorderBox
        || cs.direction() != Direction::Ltr
        || cs.aspect_ratio().is_some()
        || cs.flex_grow() != 0.0
        || cs.flex_shrink() != 0.0
        || cs.scrollbar_width() != 0.0
        || !margin_non_neg_no_auto(cs.margin())
        || !rect_lp_all_fixed(cs.padding())
        || !rect_lp_all_fixed(cs.border())
    {
        return false;
    }
    let eff_align = match cs.align_self().unwrap_or(list_align).keyword {
        AlignItemsKeyword::Normal => AlignItemsKeyword::Stretch,
        kw => kw,
    };
    let width_ok = match cs.size().width.expand() {
        ExpandedDimension::Length(v) => v.is_finite(),
        ExpandedDimension::Percent(p) => p.is_finite(),
        ExpandedDimension::Auto => eff_align == AlignItemsKeyword::Stretch,
        ExpandedDimension::Stretch => true,
        _ => false,
    };
    if !width_ok {
        return false;
    }
    match cs.size().height.expand() {
        ExpandedDimension::Length(h) if h.is_finite() && h >= 0.0 => {
            match cs.flex_basis().expand() {
                ExpandedDimension::Auto => {}
                ExpandedDimension::Length(fb) if fb == h => {}
                _ => return false,
            }
            if fixed_or_auto_lpa(cs.min_size().height).is_none_or(|mn| mn.is_some_and(|v| v > h)) {
                return false;
            }
            if fixed_or_auto_lpa(cs.max_size().height).is_none_or(|mx| mx.is_some_and(|v| v < h)) {
                return false;
            }
            true
        }
        ExpandedDimension::Auto => derived_nowrap_row_eligible(tree, taffy, row_slot, cs),
        _ => false,
    }
}

#[doc(hidden)] pub struct PinContext<'a> {
    #[doc(hidden)] pub focused: Option<&'a str>,
    #[doc(hidden)] pub web_focus: bool,
    #[doc(hidden)] pub layout_reads: &'a layout_read::LayoutReads,
    #[doc(hidden)] pub external_targets: &'a [&'a str],
}

/// Whether `n` carries any visual offset, scale, rotation, 2D/3D transform, or active motion that
/// could shift painted geometry relative to its layout box.
#[inline]
#[doc(hidden)] pub fn node_has_transform_or_motion(n: &Node) -> bool {
    if n.vis_flags.raise() || n.scale_track() {
        return true;
    }
    if let Some(vc) = n.vis.cold.get()
        && let Some(vr) = vc.rare.get()
        && (vr.offset != [0.0, 0.0]
            || vr.offset_motion.is_some()
            || vr.rotate != 0.0
            || vr.rotate_x != 0.0
            || vr.rotate_y != 0.0
            || vr.slant != 0.0
            || vr.scale_motion.is_some()
            || vr.rotate_motion.is_some()
            || vr.rotate_x_motion.is_some()
            || vr.rotate_y_motion.is_some()
            || vr.affine.is_some()
            || vr.transform_3d.is_some()
            || vr.screen_box
            || vr.screen_units != crate::el::ScreenUnitOverride::INHERIT
            || vr.reflow_motion
            || vr.hold_landing)
    {
        return true;
    }
    if n.has_inline_transition() || n.has_inline_frame_motion() {
        return true;
    }
    if let Some(c) = n.cold.get() {
        if c.transition.is_some() || c.static_scale != 1.0 {
            return true;
        }
        if let Some(r) = c.rare.get()
            && (!r.live.is_empty()
                || r.looping.is_some()
                || r.matched.is_some()
                || r.frame_motion.is_some()
                || r.transition_motion.is_some()
                || r.glide.is_some()
                || r.ride_bottom.is_some())
        {
            return true;
        }
    }
    false
}

/// Whether any strict ancestor of `j` inside the row rooted at `row_slot` (inclusive of `row_slot`)
/// is hidden, inert, or hard-disabled.
#[inline]
fn ancestor_blocks_focus(tree: &types::TreeState, row_slot: usize, j: usize) -> bool {
    if j == row_slot {
        return false;
    }
    let mut cur = tree.node(j).parent();
    while let Some(p) = cur {
        let Some(anc) = tree.get_node(p) else {
            break;
        };
        if anc.hidden()
            || anc.inert()
            || anc
                .cold
                .get()
                .and_then(|c| c.focus.get())
                .is_some_and(|f| f.disabled)
        {
            return true;
        }
        if p == row_slot {
            break;
        }
        cur = anc.parent();
    }
    false
}

/// Whether `tree.node(j)` and all of its ancestors within `row_slot`'s subtree allow focus.
#[inline]
fn node_focus_eligible(tree: &types::TreeState, row_slot: usize, j: usize) -> bool {
    let n = tree.node(j);
    !n.hidden()
        && !n.inert()
        && !n
            .cold
            .get()
            .and_then(|c| c.focus.get())
            .is_some_and(|f| f.disabled || f.opt_out)
        && !ancestor_blocks_focus(tree, row_slot, j)
}

/// Whether `tree.node(j)` is currently live and eligible to hold keyboard focus inside `row_slot`.
#[inline]
fn node_is_live_focus_target(
    tree: &types::TreeState,
    row_slot: usize,
    j: usize,
    web_focus: bool,
) -> bool {
    if !node_focus_eligible(tree, row_slot, j) {
        return false;
    }
    let n = tree.node(j);
    if n.cold
        .get()
        .and_then(|c| c.focus.get())
        .is_some_and(|f| f.enabled || f.autofocus || f.group)
    {
        return true;
    }
    if n.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.input.is_some() || r.native_view.is_some())
    {
        return true;
    }
    if n.text_spec()
        .is_some_and(|spec| spec.cold.get().is_some_and(|c| !c.links.is_empty()))
    {
        return true;
    }
    web_focus && n.handlers.get().is_some_and(|h| h.on_press.is_some())
}

/// Whether `row_slot`'s present subtree contains a live, non-disabled focusable node at `fp`.
#[inline]
#[doc(hidden)] pub fn row_contains_live_focus_target(
    tree: &types::TreeState,
    row_slot: usize,
    fp: &str,
    web_focus: bool,
) -> bool {
    tree.walk_present_from(row_slot)
        .any(|j| tree.node(j).path.as_str() == fp && node_is_live_focus_target(tree, row_slot, j, web_focus))
}

/// Whether `tree.node(j)` (inside row rooted at `row_slot`) carries any feature that requires
/// eager layout/shaping even while offscreen (out-of-flow positioning, transforms/offsets/scales/
/// motion, focusability, links, overlays, sticky, nested scroll/growth/virtual, inputs,
/// live/animated bindings, layout/visibility observers, external anchor targets, secure/redacted/
/// inline/reveal text, focus, or layout reads).
#[inline]
#[doc(hidden)] pub fn node_pins_row(
    tree: &types::TreeState,
    row_slot: usize,
    j: usize,
    ctx: &PinContext<'_>,
) -> bool {
    let n = tree.node(j);
    if !n.in_flow()
        || node_has_transform_or_motion(n)
        || n.virtual_list()
        || n.virtual_items()
        || n.is_secure()
        || n.in_secure()
        || n.flow() != Flow::Ltr
        || n.pin() != Pin::Flowing
    {
        return true;
    }
    if let Some(fp) = ctx.focused
        && n.path.as_str() == fp
        && node_is_live_focus_target(tree, row_slot, j, ctx.web_focus)
    {
        return true;
    }
    if !ctx.layout_reads.is_empty() {
        let path = n.path.as_str();
        let matches_selector = |sel: &str| {
            n.named(sel)
                || n.text_spec().is_some_and(|spec| {
                    spec.cold.get().is_some_and(|c| {
                        c.highlights.iter().any(|h| {
                            h.key
                                .as_deref()
                                .is_some_and(|hk| crate::flight::selects_under(sel, path, hk))
                        })
                    })
                })
        };
        if ctx.layout_reads.iter().any(|r| {
            let (scope, target) = layout_read::unwrap_key(&r.key);
            matches_selector(target) || scope.is_some_and(matches_selector)
        }) {
            return true;
        }
    }
    if !ctx.external_targets.is_empty() && ctx.external_targets.iter().any(|&t| n.named(t)) {
        return true;
    }
    if let Some(c) = n.cold.get() {
        if c.scroll.is_some()
            || (c.focus
                .get()
                .is_some_and(|f| !f.disabled && !f.opt_out && (f.enabled || f.autofocus || f.group))
                && node_focus_eligible(tree, row_slot, j))
        {
            return true;
        }
        if let Some(r) = c.rare.get()
            && (r.input.is_some()
                || r.above.is_some()
                || r.portal.is_some()
                || r.span_y_of.is_some()
                || r.contents
                || r.sticky.is_some()
                || r.growth.is_some()
                || r.aspect_fit.is_some()
                || r.pixel_aspect.is_some()
                || r.native_view.is_some())
        {
            return true;
        }
    }
    if let Some(h) = n.handlers.get() {
        if ctx.web_focus && h.on_press.is_some() && node_focus_eligible(tree, row_slot, j) {
            return true;
        }
        if let Some(m) = h.mid.get()
            && (m.on_layout.is_some()
                || m.on_visible.is_some()
                || m.rare.get().is_some_and(|r| {
                    r.on_screen_layout.is_some()
                        || r.on_drawn_layout.is_some()
                        || r.on_intersection.is_some()
                        || r.drawn_rect.is_some()
                        || r.reveal_caret.is_some()
                }))
        {
            return true;
        }
    }
    if let Some(spec) = n.text_spec()
        && (spec.reveal >= 0.0
            || spec.redacted
            || spec.by_paragraph(false)
            || spec
                .cold
                .get()
                .is_some_and(|c| !c.links.is_empty() || c.live.is_some() || c.advance_in.is_some())
            || text_layout::needs_inline_placement(spec))
    {
        return true;
    }
    false
}

/// Whether `row_slot`'s present subtree contains the target element or text highlight for a scroll
/// reveal request (`(scope, key, highlight)`), respecting `in_scope` and `!n.is_secure()`.
#[inline]
#[doc(hidden)] pub fn row_matches_reveal(
    tree: &types::TreeState,
    row_slot: usize,
    scope: Option<&str>,
    key: &str,
    highlight: Option<&str>,
) -> bool {
    let has_highlight = |n: &Node, hkey: &str| {
        !n.is_secure()
            && n.text_spec().is_some_and(|spec| {
                let path = n.path.as_str();
                spec.cold.get().is_some_and(|c| {
                    c.highlights.iter().any(|h| {
                        h.key
                            .as_deref()
                            .is_some_and(|hk| crate::flight::selects_under(hkey, path, hk))
                    })
                })
            })
    };
    if let Some(hkey) = highlight {
        let has_key = tree.walk_present_from(row_slot).any(|s| {
            let n = tree.node(s);
            super::super::path::in_scope(n.path.as_str(), scope) && n.named(key)
        });
        if !has_key {
            return false;
        }
        return tree.walk_present_from(row_slot).any(|s| {
            let n = tree.node(s);
            super::super::path::in_scope(n.path.as_str(), scope) && has_highlight(n, hkey)
        });
    }
    tree.walk_present_from(row_slot).any(|s| {
        let n = tree.node(s);
        super::super::path::in_scope(n.path.as_str(), scope)
            && (n.named(key) || has_highlight(n, key))
    })
}
