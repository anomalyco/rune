//! Subtree-solvability classification for isolated [`RetainedRegion`](crate::RetainedRegion) hosts.
//!
//! Keeps strictly fixed-size hosts on the existing zero-pin path (`ExactFixed`) and unlocks
//! optimistic subtree-only layout (`PinBoth` and `PinWidthAutoHeight`) when the host's border-box
//! width is proven parent-determined along a flex spine to root `0`. Any axis that could depend on
//! interior intrinsic sizing or baseline alignment fails closed to [`SubtreeMode::None`].

use super::eligibility::node_has_external_layout_dep;
use super::*;

/// How an isolated `RetainedRegion` host may be solved via `LayoutEngine::compute_subtree_layout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubtreeMode {
    /// Not independently solvable; fall back to full root-down layout.
    None,
    /// Authored finite `Length` width and height matching `old_bl` (no temporary style pin).
    ExactFixed,
    /// Parent-determined definite width and height matching `old_bl` (e.g. `w_full().h(40.0)`).
    PinBoth,
    /// Parent-determined definite width (`old_bl.w > 0`) with `Auto` height and fixed/auto
    /// vertical min/max bounds (e.g. `col().w_full()`). Solved optimistically and verified
    /// bit-exact against `old_bl`.
    PinWidthAutoHeight { parent_height_definite: bool },
}

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

#[inline]
fn resolve_raw(raw: CompactLength, parent_inner: Option<f32>) -> Option<f32> {
    match raw.tag() {
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(raw.value()),
        CompactLength::PERCENT_TAG if raw.value().is_finite() && raw.value() >= 0.0 => {
            let v = raw.value() * parent_inner?;
            v.is_finite().then_some(v)
        }
        _ => None,
    }
}

#[inline]
fn raw_def(raw: CompactLength, parent_def: bool) -> bool {
    raw.value().is_finite()
        && ((raw.tag() == CompactLength::LENGTH_TAG && raw.value() >= 0.0)
            || (parent_def && raw.tag() == CompactLength::PERCENT_TAG && raw.value() >= 0.0))
}

#[inline]
fn dim_def(d: Dimension, parent_def: bool) -> bool {
    raw_def(d.into_raw(), parent_def)
}

#[inline]
fn lpa_def(d: LengthPercentageAuto, parent_def: bool) -> bool {
    raw_def(d.into_raw(), parent_def)
}

#[inline]
fn lpa_auto_or_def(d: LengthPercentageAuto, parent_def: bool) -> bool {
    d.is_auto() || lpa_def(d, parent_def)
}

#[inline]
fn matches_def_len(d: Dimension, actual: f32, require_pos: bool) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && raw.value().is_finite()
        && actual.is_finite()
        && (!require_pos || actual > 0.0)
        && (raw.value() - actual).abs() < 1e-3
}

#[inline]
fn has_baseline_self(st: &CompactStyle) -> bool {
    st.align_self()
        .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        || GridItemStyle::justify_self(st).is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
}

#[inline]
fn has_baseline_any(st: &CompactStyle) -> bool {
    FlexboxContainerStyle::align_items(st).keyword == AlignItemsKeyword::Baseline
        || GridContainerStyle::justify_items(st).keyword == AlignItemsKeyword::Baseline
        || has_baseline_self(st)
}

#[inline]
fn plain_border_flex(st: &CompactStyle) -> bool {
    st.display() == Display::Flex
        && st.box_sizing() == BoxSizing::BorderBox
        && !st.is_replaced()
        && !st.is_compressible_replaced()
        && !st.is_table()
        && st.aspect_ratio().is_none()
}

fn axis_def_in_flex_parent(
    st: &CompactStyle,
    bl: BoxLayout,
    pst: &CompactStyle,
    pbl: BoxLayout,
    pw_def: bool,
    ph_def: bool,
) -> (bool, bool) {
    if pst.display() != Display::Flex
        || pst.flex_wrap() != FlexWrap::NoWrap
        || !st.flex_grow().is_finite()
        || !st.flex_shrink().is_finite()
        || !bl.w.is_finite()
        || bl.w <= 0.0
        || !bl.h.is_finite()
        || bl.h < 0.0
    {
        return (false, false);
    }
    let (sz, mn, mx) = (st.size(), st.min_size(), st.max_size());
    match st.position() {
        Position::Absolute => {
            if !pst.position().is_positioned() {
                return (false, false);
            }
            let ins = st.inset();
            let w_ok = lpa_auto_or_def(mn.width, pw_def)
                && lpa_auto_or_def(mx.width, pw_def)
                && ((pw_def && lpa_def(ins.left, true) && lpa_def(ins.right, true))
                    || dim_def(sz.width, pw_def));
            let h_ok = lpa_auto_or_def(mn.height, ph_def)
                && lpa_auto_or_def(mx.height, ph_def)
                && ((ph_def && lpa_def(ins.top, true) && lpa_def(ins.bottom, true))
                    || dim_def(sz.height, ph_def));
            (w_ok, h_ok)
        }
        Position::Relative | Position::Static => {
            let pi_w = (pbl.w - pbl.inset[0] - pbl.inset[2]).max(0.0);
            let pi_h = (pbl.h - pbl.inset[1] - pbl.inset[3]).max(0.0);
            if !pi_w.is_finite() || !pi_h.is_finite() {
                return (false, false);
            }
            let row = matches!(
                pst.flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let (ov, m) = (CoreStyle::overflow(st), CoreStyle::margin(st));
            let (
                m_sz,
                c_sz,
                m_min,
                c_min,
                m_max,
                c_max,
                m_ov,
                m_act,
                pm_def,
                pc_def,
                pm_in,
                c_auto_m,
            ) = if row {
                (
                    sz.width,
                    sz.height,
                    mn.width,
                    mn.height,
                    mx.width,
                    mx.height,
                    ov.x,
                    bl.w,
                    pw_def,
                    ph_def,
                    pi_w,
                    m.top.is_auto() || m.bottom.is_auto(),
                )
            } else {
                (
                    sz.height,
                    sz.width,
                    mn.height,
                    mn.width,
                    mx.height,
                    mx.width,
                    ov.y,
                    bl.h,
                    ph_def,
                    pw_def,
                    pi_h,
                    m.left.is_auto() || m.right.is_auto(),
                )
            };
            let fb = st.flex_basis();
            let basis_def = dim_def(fb, pm_def) || (fb.is_auto() && dim_def(m_sz, pm_def));
            let pm_opt = pm_def.then_some(pm_in);
            let res_basis = resolve_raw(
                if fb.is_auto() {
                    m_sz.into_raw()
                } else {
                    fb.into_raw()
                },
                pm_opt,
            );
            let m_min_ok = if m_min.is_auto() {
                let cap_ok = |raw: CompactLength| {
                    resolve_raw(raw, pm_opt).is_some_and(|cap| {
                        cap <= m_act + 1e-3
                            && st.flex_shrink() == 0.0
                            && res_basis.is_some_and(|b| b >= cap - 1e-3)
                    })
                };
                m_ov.is_scroll_container() || cap_ok(m_sz.into_raw()) || cap_ok(m_max.into_raw())
            } else {
                lpa_def(m_min, pm_def)
            };
            let m_def = basis_def
                && m_min_ok
                && lpa_auto_or_def(m_max, pm_def)
                && (st.flex_grow() == 0.0 || pm_def)
                && (st.flex_shrink() == 0.0 || pm_def);
            let stretched = pc_def
                && !c_auto_m
                && (c_sz.is_auto() || c_sz.is_stretch())
                && match st.align_self() {
                    Some(a) => a.keyword == AlignItemsKeyword::Stretch,
                    None => matches!(
                        FlexboxContainerStyle::align_items(pst).keyword,
                        AlignItemsKeyword::Normal | AlignItemsKeyword::Stretch
                    ),
                };
            let c_def = (dim_def(c_sz, pc_def) || stretched)
                && lpa_auto_or_def(c_min, pc_def)
                && lpa_auto_or_def(c_max, pc_def);
            if row { (m_def, c_def) } else { (c_def, m_def) }
        }
        Position::Fixed | Position::Sticky => (false, false),
    }
}

pub(super) fn subtree_solve_mode(taffy: &LayoutEngine, tree: &types::TreeState, idx: usize) -> SubtreeMode {
    if !tree.is_present(idx) {
        return SubtreeMode::None;
    }
    let Some(root_slot) = tree.root_slot() else {
        return SubtreeMode::None;
    };
    let n = tree.node(idx);
    if n.virtual_list()
        || n.virtual_items()
        || n.scroll.is_some()
        || n.growth.is_some()
        || n.sticky.is_some()
        || node_has_external_layout_dep(n)
    {
        return SubtreeMode::None;
    }
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return SubtreeMode::None;
    };
    // Require a positioned containing block so interior `Position::Absolute` descendants never
    // bubble `OofCandidates` past the subtree root into an unvisited ancestor.
    if matches!(st.display(), Display::None | Display::Block)
        || !st.position().is_positioned()
        || st.aspect_ratio().is_some()
        || has_baseline_self(st)
        || CoreStyle::scrollbar_width(st) != 0.0
    {
        return SubtreeMode::None;
    }
    let (pad, bdr) = (CoreStyle::padding(st), CoreStyle::border(st));
    if ![
        pad.left, pad.right, pad.top, pad.bottom, bdr.left, bdr.right, bdr.top, bdr.bottom,
    ]
    .into_iter()
    .all(is_fixed_lp)
    {
        return SubtreeMode::None;
    }
    let mut spine = [0usize; 64];
    let mut depth = 0usize;
    let mut cur = idx;
    let max_depth = tree.live_len();
    while let Some(p) = tree.node(cur).parent() {
        if p == cur || depth >= max_depth {
            return SubtreeMode::None;
        }
        let Some(pn) = tree.get_node(p) else {
            return SubtreeMode::None;
        };
        let Some(pst) = taffy.mounted_style(pn.id.0, pn.taffy) else {
            return SubtreeMode::None;
        };
        if pst.display() == Display::None
            || has_baseline_any(pst)
            || CoreStyle::scrollbar_width(pst) != 0.0
        {
            return SubtreeMode::None;
        }
        if depth < spine.len() {
            spine[depth] = p;
        }
        depth += 1;
        cur = p;
    }
    let bl = taffy.box_layout(n.taffy);
    let (min_sz, max_sz) = (st.min_size(), st.max_size());
    if st.flex_shrink() == 0.0
        && is_auto_or_fixed_lpa(min_sz.width)
        && is_auto_or_fixed_lpa(min_sz.height)
        && is_auto_or_fixed_lpa(max_sz.width)
        && is_auto_or_fixed_lpa(max_sz.height)
        && matches_def_len(st.size().width, bl.w, false)
        && matches_def_len(st.size().height, bl.h, false)
    {
        return SubtreeMode::ExactFixed;
    }
    if depth == 0
        || depth > spine.len()
        || cur != root_slot
        || !plain_border_flex(st)
        || !matches!(st.position(), Position::Relative | Position::Absolute)
        || !bl.x.is_finite()
        || !bl.y.is_finite()
        || !bl.w.is_finite()
        || bl.w <= 0.0
        || !bl.h.is_finite()
        || bl.h <= 0.0
    {
        return SubtreeMode::None;
    }
    let (m, ins, gap) = (CoreStyle::margin(st), st.inset(), st.gap());
    if ![
        m.left, m.right, m.top, m.bottom, ins.left, ins.right, ins.top, ins.bottom,
    ]
    .into_iter()
    .all(is_auto_or_fixed_lpa)
        || !is_fixed_lp(gap.width)
        || !is_fixed_lp(gap.height)
    {
        return SubtreeMode::None;
    }
    let edge_w = pad.left.into_raw().value()
        + pad.right.into_raw().value()
        + bdr.left.into_raw().value()
        + bdr.right.into_raw().value();
    let edge_h = pad.top.into_raw().value()
        + pad.bottom.into_raw().value()
        + bdr.top.into_raw().value()
        + bdr.bottom.into_raw().value();
    if bl.w < edge_w || bl.h < edge_h {
        return SubtreeMode::None;
    }
    let root = tree.node(root_slot);
    let rst = taffy.style(root.taffy);
    let rbl = taffy.box_layout(root.taffy);
    if root.hidden()
        || !plain_border_flex(rst)
        || !matches_def_len(rst.size().width, rbl.w, true)
        || !matches_def_len(rst.size().height, rbl.h, true)
    {
        return SubtreeMode::None;
    }
    let (mut w_def, mut h_def, mut open_h_ok) = (true, true, true);
    for j in (0..depth - 1).rev() {
        let an = tree.node(spine[j]);
        let pn = tree.node(spine[j + 1]);
        let (ast, pst) = (taffy.style(an.taffy), taffy.style(pn.taffy));
        if an.hidden() || !plain_border_flex(ast) {
            return SubtreeMode::None;
        }
        let (nw, nh) = axis_def_in_flex_parent(
            ast,
            taffy.box_layout(an.taffy),
            pst,
            taffy.box_layout(pn.taffy),
            w_def,
            h_def,
        );
        if nh {
            open_h_ok = true;
        } else {
            open_h_ok &= ast.position() == Position::Relative
                && ast.flex_wrap() == FlexWrap::NoWrap
                && ast.flex_grow() == 0.0
                && ast.flex_shrink() == 0.0
                && !ast.whole_rows_column()
                && an.scroll.is_none()
                && an.growth.is_none();
        }
        w_def = nw;
        h_def = nh;
    }
    let parent = tree.node(spine[0]);
    let (pst, pbl) = (taffy.style(parent.taffy), taffy.box_layout(parent.taffy));
    let (hw_def, hh_def) = axis_def_in_flex_parent(st, bl, pst, pbl, w_def, h_def);
    if hw_def && hh_def {
        return SubtreeMode::PinBoth;
    }
    let row_parent = matches!(
        pst.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let col_host = matches!(
        st.flex_direction(),
        FlexDirection::Column | FlexDirection::ColumnReverse
    );
    if hw_def
        && open_h_ok
        && st.position() == Position::Relative
        && st.size().height.is_auto()
        && is_auto_or_fixed_lpa(min_sz.height)
        && is_auto_or_fixed_lpa(max_sz.height)
        && pst.flex_wrap() == FlexWrap::NoWrap
        && !pst.whole_rows_column()
        && (!col_host || st.flex_wrap() == FlexWrap::NoWrap)
        && (row_parent
            || (st.flex_grow() == 0.0 && st.flex_shrink() == 0.0 && st.flex_basis().is_auto()))
    {
        SubtreeMode::PinWidthAutoHeight {
            parent_height_definite: !row_parent && h_def,
        }
    } else {
        SubtreeMode::None
    }
}
