//! Iterative, persistent packed-memo auto-height single-pass eligibility and subtree
//! height-monotonicity checks shared by `fast_col`, `fast_row`, and generic flex `basis`.

#![forbid(unsafe_code)]

use crate::length::{CompactLength, LengthPercentage};
use crate::scratch::HEIGHT_MONO_SHIFT;
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, BoxGenerationMode, BoxSizing, Direction,
    Display, FlexDirection, FlexWrap, Overflow, Position,
};

use super::fast_row::FastChild;
use super::resolve_normal_alignment;

const AH_UNKNOWN: u8 = 0;
const AH_OK: u8 = 1;
const AH_NO: u8 = 2;
const AH_MASK: u8 = 0b11;
const SHIFT_FALSE: u8 = 0;
const SHIFT_TRUE: u8 = 2;
const SHIFT_TWO_PASS_ROW: u8 = 4;

const _: () = assert!(SHIFT_TWO_PASS_ROW + 2 <= HEIGHT_MONO_SHIFT);

enum ChildCheck {
    Accept,
    Reject,
    Recurse { allow_two_pass_row: bool },
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn memo_get(byte: u8, shift: u8) -> u8 {
    (byte >> shift) & AH_MASK
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn memo_set(memo: &mut [u8], idx: usize, shift: u8, val: u8) {
    memo[idx] = (memo[idx] & !(AH_MASK << shift)) | ((val & AH_MASK) << shift);
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn memo_lookup_safe(byte: u8, def: bool) -> u8 {
    let direct = memo_get(byte, if def { SHIFT_TRUE } else { SHIFT_FALSE });
    if direct != AH_UNKNOWN {
        return direct;
    }
    // `safe(node, true) ==> safe(node, false)` across every branch of `auto_height_container_safe`.
    if !def && memo_get(byte, SHIFT_TRUE) == AH_OK {
        return AH_OK;
    }
    if def && memo_get(byte, SHIFT_FALSE) == AH_NO {
        return AH_NO;
    }
    AH_UNKNOWN
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn ensure_height_memo(store: &mut LayoutStore) {
    let n = store.meta.len();
    if store.scratch.height_mono.len() < n {
        store.scratch.height_mono.resize(n, 0);
        store.scratch.peak_height_mono = store.scratch.peak_height_mono.max(n);
    }
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn def_finite_lp(r: CompactLength) -> bool {
    (r.is_length() || r.is_percent()) && r.value().is_finite()
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn has_zero_vert_pb(st: &LayoutStyle) -> bool {
    let z = |lp: LengthPercentage| {
        let r = lp.into_raw();
        (r.is_length() || r.is_percent()) && r.value() == 0.0
    };
    let p = st.padding();
    z(p.top)
        && z(p.bottom)
        && (st.is_inline_only() || {
            let b = st.border();
            z(b.top) && z(b.bottom)
        })
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn row_child_main_definite(gc: &LayoutStyle) -> bool {
    let fb = gc.flex_basis().into_raw();
    let main_def = def_finite_lp(fb) || (fb.is_auto() && def_finite_lp(gc.size().width.into_raw()));
    main_def
        && ((gc.flex_grow() == 0.0 && gc.flex_shrink() == 0.0 && fb.is_auto())
            || def_finite_lp(gc.min_size().width.into_raw())
            || gc.overflow().x.is_scroll_container())
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn row_relax_allowed(cs: &LayoutStyle, align_items: AlignItems) -> bool {
    cs.flex_direction() == FlexDirection::Row
        && cs.direction() == Direction::Ltr
        && align_items.keyword != AlignItemsKeyword::Baseline
        && has_zero_vert_pb(cs)
        && cs.box_sizing() == BoxSizing::BorderBox
        && matches!(
            cs.align_content().keyword(),
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
        )
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn auto_height_header(
    store: &LayoutStore,
    node: SlotId,
    cs: &LayoutStyle,
    node_def: bool,
) -> Option<(bool, bool, AlignItems)> {
    if !store.scroll_cull_targets.is_empty()
        && store.scroll_cull_targets.iter().any(|t| t.list_slot == node || t.vp_slot == node)
    {
        return None;
    }
    if cs.display() != Display::Flex
        || cs.flex_wrap() != FlexWrap::NoWrap
        || cs.gap().height.into_raw().is_percent()
        || (cs.overflow().x == Overflow::Scroll && cs.scrollbar_width() != 0.0)
    {
        return None;
    }
    let dir = cs.flex_direction();
    let is_row = dir.is_row();
    let align_items = resolve_normal_alignment(cs.align_items());
    let row_relax_ok = is_row && row_relax_allowed(cs, align_items);
    if node_def
        && (if is_row {
            !row_relax_ok
        } else {
            dir != FlexDirection::Column
                || !matches!(
                    cs.justify_content().keyword(),
                    AlignContentKeyword::Normal
                        | AlignContentKeyword::FlexStart
                        | AlignContentKeyword::Start
                )
        })
    {
        return None;
    }
    Some((is_row, row_relax_ok, align_items))
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn classify_auto_height_child(
    cs_whole_rows: bool,
    is_row: bool,
    row_relax_ok: bool,
    align_items: AlignItems,
    node_def: bool,
    gc: &LayoutStyle,
    gc_len: u32,
) -> ChildCheck {
    if gc.box_generation_mode() == BoxGenerationMode::None || gc.position().is_out_of_flow() {
        return ChildCheck::Accept;
    }
    let (mut auto_vm, mut auto_hm) = (false, false);
    if !gc.is_inline_only() {
        if gc.position() == Position::Relative {
            let ins = gc.inset();
            if ins.top.into_raw().uses_percentage() || ins.bottom.into_raw().uses_percentage() {
                return ChildCheck::Reject;
            }
        }
        let m = gc.margin();
        (auto_vm, auto_hm) =
            (m.top.is_auto() || m.bottom.is_auto(), m.left.is_auto() || m.right.is_auto());
        if node_def && !is_row && auto_vm {
            return ChildCheck::Reject;
        }
    }
    let h_raw = gc.size().height.into_raw();
    let aself = resolve_normal_alignment(gc.align_self().unwrap_or(align_items)).keyword;
    if is_row {
        if !gc.ignores_parent_height() {
            return ChildCheck::Reject;
        }
        if !node_def && gc_len == 0 && h_raw.is_length() && h_raw.value().is_finite() {
            return ChildCheck::Accept;
        }
        if !row_relax_ok
            || aself == AlignItemsKeyword::Baseline
            || !row_child_main_definite(gc)
            || (gc_len > 0 && gc.display() != Display::Flex)
        {
            return ChildCheck::Reject;
        }
        if h_raw.is_length() && h_raw.value().is_finite() && h_raw.value() >= 0.0 {
            return ChildCheck::Accept;
        }
        if h_raw.is_auto() && node_height_monotonic(gc, gc_len > 0) {
            if aself == AlignItemsKeyword::Stretch && !auto_vm {
                return ChildCheck::Accept;
            }
            if gc_len > 0
                && gc.flex_direction() == FlexDirection::Column
                && gc.min_size().height.is_auto()
                && gc.max_size().height.is_auto()
            {
                return ChildCheck::Recurse { allow_two_pass_row: false };
            }
        }
        ChildCheck::Reject
    } else if node_def {
        let fb_raw = gc.flex_basis().into_raw();
        if !gc.ignores_parent_height()
            || gc.flex_grow() != 0.0
            || gc.flex_shrink() != 0.0
            || !(h_raw.is_auto() || (h_raw.is_length() && h_raw.value().is_finite()))
            || !(fb_raw.is_auto() || (fb_raw.is_length() && fb_raw.value().is_finite()))
        {
            return ChildCheck::Reject;
        }
        if gc_len == 0 {
            return ChildCheck::Accept;
        }
        if cs_whole_rows
            || gc.display() != Display::Flex
            || !node_height_monotonic(gc, true)
            || !gc.min_size().height.is_auto()
            || !gc.max_size().height.is_auto()
        {
            return ChildCheck::Reject;
        }
        if h_raw.is_length()
            && h_raw.value() >= 0.0
            && (fb_raw.is_auto() || fb_raw.value() == h_raw.value())
        {
            return ChildCheck::Accept;
        }
        let def_w = def_finite_lp(gc.size().width.into_raw())
            || (gc.size().width.is_auto() && !auto_hm && aself == AlignItemsKeyword::Stretch);
        if h_raw.is_auto() && fb_raw.is_auto() && def_w {
            return ChildCheck::Recurse { allow_two_pass_row: true };
        }
        ChildCheck::Reject
    } else if gc.flex_grow() != 0.0 {
        ChildCheck::Reject
    } else {
        ChildCheck::Accept
    }
}

/// Returns whether a `Row` container evaluated in 2-pass (`ComputeSize` then
/// `PerformLayout(known=(Some(w), Some(h_k)))`) yields bit-identical output regardless of whether
/// its parent supplies `known_dimensions_are_definite.height = true` or `false`,
/// `parent_size.height = Some(_)` or `None`, and `available_space.height = Definite(_)` or
/// `MaxContent`. Memoized persistently in bits `4..6` of `SolverScratch::height_mono`.
#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn two_pass_kdef_invariant_row(store: &mut LayoutStore, node: SlotId) -> bool {
    if let Some(&b) = store.scratch.height_mono.get(node.0 as usize) {
        let v = memo_get(b, SHIFT_TWO_PASS_ROW);
        if v != AH_UNKNOWN {
            return v == AH_OK;
        }
    }
    two_pass_kdef_invariant_row_slow(store, node)
}

#[cold]
#[inline(never)]
fn two_pass_kdef_invariant_row_slow(store: &mut LayoutStore, node: SlotId) -> bool {
    let idx = node.0 as usize;
    let ok = if !store.scroll_cull_targets.is_empty()
        && store.scroll_cull_targets.iter().any(|t| t.list_slot == node || t.vp_slot == node)
    {
        false
    } else {
        let meta = store.meta[idx];
        let c_len = meta.child_len() as usize;
        let cs = &store.styles[idx];
        let align_items = resolve_normal_alignment(cs.align_items());
        let header_ok = c_len > 0
            && cs.display() == Display::Flex
            && cs.flex_wrap() == FlexWrap::NoWrap
            && cs.flex_direction() == FlexDirection::Row
            && cs.direction() == Direction::Ltr
            && cs.box_sizing() == BoxSizing::BorderBox
            && cs.aspect_ratio().is_none()
            && cs.ignores_parent_height()
            && !cs.gap().height.into_raw().is_percent()
            && !(cs.overflow().x == Overflow::Scroll && cs.scrollbar_width() != 0.0)
            && align_items.keyword != AlignItemsKeyword::Baseline;
        if !header_ok {
            false
        } else {
            let c_start = meta.child_start as usize;
            let mut children_ok = true;
            for j in 0..c_len {
                let ggc = &store.styles[store.curr_children[c_start + j] as usize];
                if ggc.box_generation_mode() == BoxGenerationMode::None
                    || ggc.position().is_out_of_flow()
                {
                    continue;
                }
                if ggc.aspect_ratio().is_some()
                    || !row_child_main_definite(ggc)
                    || resolve_normal_alignment(ggc.align_self().unwrap_or(align_items)).keyword
                        == AlignItemsKeyword::Baseline
                {
                    children_ok = false;
                    break;
                }
            }
            children_ok && subtree_height_monotonic(store, node)
        }
    };
    ensure_height_memo(store);
    memo_set(
        &mut store.scratch.height_mono,
        idx,
        SHIFT_TWO_PASS_ROW,
        if ok { AH_OK } else { AH_NO },
    );
    ok
}

#[cold]
#[inline(never)]
fn auto_height_container_safe_slow(store: &mut LayoutStore, root: SlotId, root_def: bool) -> bool {
    let root_idx = root.0 as usize;
    ensure_height_memo(store);
    store.scratch.auto_height_stack.clear();
    store.scratch.auto_height_stack.push((root.0, 0));
    let mut last_bad = false;
    'dfs: while let Some(&(raw, mut next_j)) = store.scratch.auto_height_stack.last() {
        let top_idx = store.scratch.auto_height_stack.len() - 1;
        let idx = raw as usize;
        // Every downward edge enforces `definite_parent_h = true`.
        let node_def = if top_idx == 0 { root_def } else { true };
        let shift = if node_def { SHIFT_TRUE } else { SHIFT_FALSE };
        let m = store.meta[idx];
        let c_start = m.child_start as usize;
        let c_len = m.child_len();
        if next_j > 0 && last_bad {
            let is_row = store.styles[idx].flex_direction().is_row();
            let prev_raw = store.curr_children[c_start + (next_j - 1) as usize];
            if !is_row && node_def && two_pass_kdef_invariant_row(store, SlotId(prev_raw)) {
                last_bad = false;
            } else {
                memo_set(&mut store.scratch.height_mono, idx, shift, AH_NO);
                store.scratch.auto_height_stack.pop();
                continue;
            }
        }
        last_bad = false;
        let (is_row, row_relax_ok, align_items) = if next_j == 0 {
            match memo_lookup_safe(store.scratch.height_mono[idx], node_def) {
                AH_OK => {
                    store.scratch.auto_height_stack.pop();
                    continue;
                }
                AH_NO => {
                    last_bad = true;
                    store.scratch.auto_height_stack.pop();
                    continue;
                }
                _ => {}
            }
            let Some(hdr) = auto_height_header(store, SlotId(raw), &store.styles[idx], node_def)
            else {
                memo_set(&mut store.scratch.height_mono, idx, shift, AH_NO);
                last_bad = true;
                store.scratch.auto_height_stack.pop();
                continue;
            };
            hdr
        } else {
            let cs = &store.styles[idx];
            let is_row = cs.flex_direction().is_row();
            let align_items = resolve_normal_alignment(cs.align_items());
            (is_row, is_row && row_relax_allowed(cs, align_items), align_items)
        };
        let cs_whole_rows = store.styles[idx].whole_rows_column();
        while next_j < c_len {
            let gc_raw = store.curr_children[c_start + next_j as usize];
            next_j += 1;
            let gc_idx = gc_raw as usize;
            let gc_len = store.meta[gc_idx].child_len();
            let check = classify_auto_height_child(
                cs_whole_rows,
                is_row,
                row_relax_ok,
                align_items,
                node_def,
                &store.styles[gc_idx],
                gc_len,
            );
            match check {
                ChildCheck::Accept => {}
                ChildCheck::Reject => {
                    memo_set(&mut store.scratch.height_mono, idx, shift, AH_NO);
                    last_bad = true;
                    store.scratch.auto_height_stack.pop();
                    continue 'dfs;
                }
                ChildCheck::Recurse { allow_two_pass_row } => {
                    match memo_lookup_safe(store.scratch.height_mono[gc_idx], true) {
                        AH_OK => {}
                        AH_NO => {
                            if allow_two_pass_row
                                && two_pass_kdef_invariant_row(store, SlotId(gc_raw))
                            {
                                continue;
                            }
                            memo_set(&mut store.scratch.height_mono, idx, shift, AH_NO);
                            last_bad = true;
                            store.scratch.auto_height_stack.pop();
                            continue 'dfs;
                        }
                        _ => {
                            store.scratch.auto_height_stack[top_idx].1 = next_j;
                            store.scratch.auto_height_stack.push((gc_raw, 0));
                            continue 'dfs;
                        }
                    }
                }
            }
        }
        memo_set(&mut store.scratch.height_mono, idx, shift, AH_OK);
        store.scratch.auto_height_stack.pop();
    }
    memo_lookup_safe(store.scratch.height_mono[root_idx], root_def) == AH_OK
}

/// Checks whether evaluating an auto-height child once in `PerformLayout` with
/// `known_dimensions.height = None` matches generic `enter_flex`'s two-pass `ComputeSize` +
/// `PerformLayout` (`known_dimensions.height = Some(h)`) output, using an iterative, persistently
/// memoized height-independence walk for nested `Row` and `Column` containers.
#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn auto_height_child_safe(
    store: &mut LayoutStore,
    child: SlotId,
    meta: SlotMeta,
    fc: &FastChild,
    definite_parent_h: bool,
) -> bool {
    if meta.child_len() == 0 {
        // `compute_leaf_layout` passes `known.width` on `ComputeSize` and `Size::NONE` plus
        // `avail.width = known.width - inset_sum.width` on `PerformLayout`. Require zero
        // horizontal inset so callbacks such as `picture_size` see the identical width.
        return fc.padding.left == 0.0
            && fc.padding.right == 0.0
            && fc.border.left == 0.0
            && fc.border.right == 0.0
            && (fc.overflow.y != Overflow::Scroll || fc.scrollbar_width == 0.0);
    }
    if let Some(&b) = store.scratch.height_mono.get(child.0 as usize) {
        let v = memo_lookup_safe(b, definite_parent_h);
        if v != AH_UNKNOWN {
            return v == AH_OK;
        }
    }
    auto_height_container_safe_slow(store, child, definite_parent_h)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn raw_is_neg_or_non_finite(raw: CompactLength) -> bool {
    if raw.is_auto() {
        false
    } else {
        let v = raw.value();
        !v.is_finite() || v < 0.0
    }
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn node_height_monotonic(st: &LayoutStyle, has_children: bool) -> bool {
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
        let zero_or_auto = |r: CompactLength| {
            r.is_auto() || ((r.is_length() || r.is_percent()) && r.value() == 0.0)
        };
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
/// (`MinContent <= MaxContent`), memoized across solves in bits `6..8` of
/// `SolverScratch::height_mono` and invalidated via `LayoutStore::invalidate_cull_column_slot` /
/// `clear_cull_column_caches`.
///
/// Rejects non-flex containers (`Grid` / `Block`), wrapped flex containers (preventing cross-axis
/// wrap coupling), `aspect_ratio`, `whole_rows_column`, `baseline` alignment, non-finite/negative
/// flex factors, and non-finite/negative vertical margins, padding, borders, gaps, or scrollbars.
/// Out-of-flow and `Display::None` descendants are skipped because they do not affect intrinsic height.
pub(super) fn subtree_height_monotonic(store: &mut LayoutStore, root: SlotId) -> bool {
    let root_idx = root.0 as usize;
    if let Some(&cached) = store.scratch.height_mono.get(root_idx) {
        let v = memo_get(cached, HEIGHT_MONO_SHIFT);
        if v != AH_UNKNOWN {
            return v == AH_OK;
        }
    }
    ensure_height_memo(store);
    let meta = &store.meta;
    let styles = &store.styles;
    let children = &store.curr_children;
    let memo = store.scratch.height_mono.as_mut_slice();
    let stack = &mut store.scratch.height_mono_stack;
    stack.clear();
    stack.push((root.0, 0));
    let mut last_bad = false;
    'dfs: while let Some(&(raw, mut next_j)) = stack.last() {
        let top_idx = stack.len() - 1;
        let idx = raw as usize;
        if next_j > 0 && last_bad {
            memo_set(memo, idx, HEIGHT_MONO_SHIFT, AH_NO);
            stack.pop();
            continue;
        }
        last_bad = false;
        let m = meta[idx];
        let c_len = m.child_len();
        if next_j == 0 {
            match memo_get(memo[idx], HEIGHT_MONO_SHIFT) {
                AH_OK => {
                    stack.pop();
                    continue;
                }
                AH_NO => {
                    last_bad = true;
                    stack.pop();
                    continue;
                }
                _ => {}
            }
            let st = &styles[idx];
            if st.box_generation_mode() == BoxGenerationMode::None {
                memo_set(memo, idx, HEIGHT_MONO_SHIFT, AH_OK);
                stack.pop();
                continue;
            }
            if !node_height_monotonic(st, c_len > 0) {
                memo_set(memo, idx, HEIGHT_MONO_SHIFT, AH_NO);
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
            if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None
            {
                continue;
            }
            match memo_get(memo[ci], HEIGHT_MONO_SHIFT) {
                AH_OK => continue,
                AH_NO => {
                    memo_set(memo, idx, HEIGHT_MONO_SHIFT, AH_NO);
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
        memo_set(memo, idx, HEIGHT_MONO_SHIFT, AH_OK);
        stack.pop();
    }
    memo_get(memo[root_idx], HEIGHT_MONO_SHIFT) == AH_OK
}
