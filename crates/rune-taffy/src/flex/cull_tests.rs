//! Bit-exact parity and fail-closed tests for derived definite `NoWrap` horizontal `Row` heights
//! in [`super::try_compute_culled_column_layout`].

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignItems, AlignSelf, AvailableSpace, Dimension, Display, FlexDirection, FlexWrap,
    LengthPercentage, LengthPercentageAuto, Overflow, Position, Style,
};
use taffy::style_helpers::{auto, length, percent};
use taffy::tree::{LayoutInput, LayoutOutput, RequestedAxis, RunMode, SizingMode};

use super::super::compute_flexbox_layout;
use super::{MIN_SCROLL_CULL_ROWS, ScrollCullTarget};
use crate::view::LayoutStoreView;
use crate::{BoxLayout, CompactStyle, LayoutStore, SlotId};

#[derive(Clone)]
struct NodeSpec {
    key: u64,
    style: Style,
    intrinsic: Option<(f32, f32)>,
    children: Vec<NodeSpec>,
}

impl NodeSpec {
    fn container(key: u64, style: Style, children: Vec<NodeSpec>) -> Self {
        Self {
            key,
            style,
            intrinsic: None,
            children,
        }
    }

    fn leaf(key: u64, style: Style, w: f32, h: f32) -> Self {
        Self {
            key,
            style,
            intrinsic: Some((w, h)),
            children: Vec::new(),
        }
    }
}

fn rect_lp(l: f32, r: f32, t: f32, b: f32) -> Rect<LengthPercentage> {
    Rect {
        left: length(l),
        right: length(r),
        top: length(t),
        bottom: length(b),
    }
}

fn rect_lpa(l: f32, r: f32, t: f32, b: f32) -> Rect<LengthPercentageAuto> {
    Rect {
        left: length(l),
        right: length(r),
        top: length(t),
        bottom: length(b),
    }
}

fn sz_len(w: f32, h: f32) -> Size<Dimension> {
    Size {
        width: length(w),
        height: length(h),
    }
}

fn sync_tree(
    store: &mut LayoutStore,
    spec: &NodeSpec,
    next_idx: &mut u32,
    row_slots: &mut Vec<(u64, SlotId)>,
    intrinsics: &mut Vec<Option<(f32, f32)>>,
) -> SlotId {
    let idx = *next_idx;
    *next_idx += 1;
    intrinsics.push(spec.intrinsic);
    let mark = store.begin_children();
    let kids: Vec<_> = spec
        .children
        .iter()
        .map(|c| sync_tree(store, c, next_idx, row_slots, intrinsics))
        .collect();
    for k in kids {
        store.push_child(k);
    }
    let measure = spec
        .intrinsic
        .map(|(w, h)| ((w.to_bits() as u64) << 32) | h.to_bits() as u64);
    let (slot, _) = store.sync_node(
        spec.key,
        idx,
        CompactStyle::from_style(spec.style.clone()),
        measure,
        false,
        mark,
        false,
    );
    row_slots.push((spec.key, slot));
    slot
}

fn build_tree(
    spec: &NodeSpec,
) -> (
    LayoutStore,
    SlotId,
    Vec<(u64, SlotId)>,
    Vec<Option<(f32, f32)>>,
) {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let (mut next_idx, mut slots, mut intr) = (0u32, Vec::new(), Vec::new());
    let root = sync_tree(&mut store, spec, &mut next_idx, &mut slots, &mut intr);
    store.finish_flatten();
    (store, root, slots, intr)
}

fn run_root(
    store: &mut LayoutStore,
    root: SlotId,
    intr: &[Option<(f32, f32)>],
    vp_w: f32,
    vp_h: f32,
) -> LayoutOutput {
    let mut measure = |inputs: LayoutInput, node_idx: Option<usize>, _cs: &CompactStyle| {
        let (iw, ih) = node_idx
            .and_then(|i| intr.get(i).copied().flatten())
            .unwrap_or((0.0, 0.0));
        LayoutOutput::from_outer_size(Size {
            width: inputs.known_dimensions.width.unwrap_or(iw),
            height: inputs.known_dimensions.height.unwrap_or(ih),
        })
    };
    let mut view = LayoutStoreView {
        store,
        measure_leaf: &mut measure,
        leaf_parent_independent: false,
        in_whole_rows_col: false,
        keep_grid_info: false,
        container_ctx: None,
        computed_nodes: 0,
    };
    compute_flexbox_layout(
        &mut view,
        root.to_taffy(),
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size {
                width: Some(vp_w),
                height: Some(vp_h),
            },
            known_dimensions_are_definite: Size {
                width: true,
                height: true,
            },
            parent_size: Size {
                width: Some(vp_w),
                height: Some(vp_h),
            },
            available_space: Size {
                width: AvailableSpace::Definite(vp_w),
                height: AvailableSpace::Definite(vp_h),
            },
            vertical_margins_are_collapsible: Line::FALSE,
        },
    )
}

fn assert_box_bit_eq(a: BoxLayout, b: BoxLayout, label: &str) {
    assert_eq!(a.x.to_bits(), b.x.to_bits(), "{label}: x {a:?} != {b:?}");
    assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: y {a:?} != {b:?}");
    assert_eq!(a.w.to_bits(), b.w.to_bits(), "{label}: w {a:?} != {b:?}");
    assert_eq!(a.h.to_bits(), b.h.to_bits(), "{label}: h {a:?} != {b:?}");
    assert_eq!(
        a.inset.map(f32::to_bits),
        b.inset.map(f32::to_bits),
        "{label}: inset {a:?} != {b:?}"
    );
}

fn scroll_col_style(gap_y: f32) -> Style {
    let mut st = Style::DEFAULT;
    st.display = Display::Flex;
    st.flex_direction = FlexDirection::Column;
    st.flex_wrap = FlexWrap::NoWrap;
    st.overflow.y = Overflow::Scroll;
    st.gap.height = length(gap_y);
    st
}

fn nowrap_row_style() -> Style {
    let mut st = Style::DEFAULT;
    st.display = Display::Flex;
    st.flex_direction = FlexDirection::Row;
    st.flex_wrap = FlexWrap::NoWrap;
    st.flex_grow = 0.0;
    st.flex_shrink = 0.0;
    st.gap.width = length(2.0);
    st
}

fn fixed_cell(key: u64, w: f32, h: f32) -> NodeSpec {
    let mut st = Style::DEFAULT;
    st.display = Display::Flex;
    st.size = sz_len(w, h);
    st.flex_grow = 0.0;
    st.flex_shrink = 0.0;
    NodeSpec::leaf(key, st, w, h)
}

fn assert_culled_vs_unculled_parity(
    label: &str,
    rows: Vec<NodeSpec>,
    scroll_y: f32,
    expect_culled: bool,
) {
    let vp_w = 800.0;
    let vp_h = 300.0;
    let row_keys: Vec<u64> = rows.iter().map(|r| r.key).collect();
    let root_spec = NodeSpec::container(1, scroll_col_style(2.0), rows);

    let (mut ref_store, ref_root, ref_slots, ref_intr) = build_tree(&root_spec);
    let ref_out = run_root(&mut ref_store, ref_root, &ref_intr, vp_w, vp_h);

    let (mut cull_store, cull_root, cull_slots, cull_intr) = build_tree(&root_spec);
    cull_store.set_scroll_cull_targets(vec![ScrollCullTarget::new(
        cull_root,
        cull_root,
        scroll_y,
        1.0,
        false,
        Vec::new(),
    )]);
    let cull_out = run_root(&mut cull_store, cull_root, &cull_intr, vp_w, vp_h);

    assert_eq!(
        cull_out.size.width.to_bits(),
        ref_out.size.width.to_bits(),
        "{label}: root width"
    );
    assert_eq!(
        cull_out.size.height.to_bits(),
        ref_out.size.height.to_bits(),
        "{label}: root height"
    );
    assert_eq!(
        cull_out.scrollable_overflow_rect.bottom.to_bits(),
        ref_out.scrollable_overflow_rect.bottom.to_bits(),
        "{label}: root scrollable_overflow_rect.bottom"
    );

    let result = cull_store.scroll_cull_targets()[0].result;
    if expect_culled {
        let res = result.unwrap_or_else(|| panic!("{label}: expected ScrollCullTarget to engage"));
        assert!(res.culled_count > 0, "{label}: expected >0 culled rows");
        // Compare outer layout of every single row (both active and culled) bit-for-bit,
        // and interior cells of every active row bit-for-bit.
        for (ord, &rk) in row_keys.iter().enumerate() {
            let rs = ref_slots.iter().find(|&&(k, _)| k == rk).unwrap().1;
            let cs = cull_slots.iter().find(|&&(k, _)| k == rk).unwrap().1;
            assert_box_bit_eq(
                cull_store.box_layout(cs),
                ref_store.box_layout(rs),
                &format!("{label}: row {ord}"),
            );
            if ord == 0 || (res.active_start..res.active_end).contains(&(ord as u32)) {
                let ref_slot = &ref_store.slots[rs.0 as usize];
                let ref_kids: Vec<SlotId> = ref_store.curr_children[ref_slot.child_start as usize
                    ..ref_slot.child_start as usize + ref_slot.child_len() as usize]
                    .iter()
                    .map(|&idx| SlotId(idx))
                    .collect();
                let cull_slot = &cull_store.slots[cs.0 as usize];
                let cull_kids: Vec<SlotId> =
                    cull_store.curr_children[cull_slot.child_start as usize
                        ..cull_slot.child_start as usize + cull_slot.child_len() as usize]
                        .iter()
                        .map(|&idx| SlotId(idx))
                        .collect();
                assert_eq!(cull_kids.len(), ref_kids.len());
                for (ci, (ck, rk_slot)) in cull_kids.into_iter().zip(ref_kids).enumerate() {
                    assert_box_bit_eq(
                        cull_store.box_layout(ck),
                        ref_store.box_layout(rk_slot),
                        &format!("{label}: row {ord} cell {ci}"),
                    );
                }
            }
        }
    } else {
        assert!(
            result.is_none(),
            "{label}: expected ScrollCullTarget to fail closed, got {result:?}"
        );
        for (&(k, rs), &(ck, cs)) in ref_slots.iter().zip(&cull_slots) {
            assert_eq!(k, ck);
            assert_box_bit_eq(
                cull_store.box_layout(cs),
                ref_store.box_layout(rs),
                &format!("{label}: fallback node {k}"),
            );
        }
    }
}

#[test]
fn derived_nowrap_row_uniform_fixed_cells_matches_unculled_bit_exact() {
    let n_rows = MIN_SCROLL_CULL_ROWS + 36;
    let mut next_key = 10u64;
    let mut rows = Vec::with_capacity(n_rows);
    for _ in 0..n_rows {
        let rk = next_key;
        next_key += 1;
        let cells = (0..10)
            .map(|_| {
                let k = next_key;
                next_key += 1;
                fixed_cell(k, 64.0, 28.0)
            })
            .collect();
        rows.push(NodeSpec::container(rk, nowrap_row_style(), cells));
    }
    assert_culled_vs_unculled_parity("uniform-nowrap-rows", rows, 420.0, true);
}

#[test]
fn derived_nowrap_row_mixed_cell_heights_padding_border_margin_minmax_matches_unculled() {
    let n_rows = MIN_SCROLL_CULL_ROWS + 20;
    let mut next_key = 10u64;
    let mut rows = Vec::with_capacity(n_rows);
    for r in 0..n_rows {
        let rk = next_key;
        next_key += 1;
        let mut rst = nowrap_row_style();
        rst.padding = rect_lp(4.0, 4.0, 3.0, 5.0);
        rst.border = rect_lp(1.0, 1.0, 2.0, 2.0);
        rst.margin = rect_lpa(0.0, 0.0, 1.0, 3.0);
        if r % 6 == 1 {
            rst.min_size.height = length(54.0);
        } else if r % 6 == 2 {
            rst.max_size.height = length(30.0);
            rst.overflow.y = Overflow::Hidden;
        } else if r % 6 == 3 {
            rst.min_size.height = length(20.0);
            rst.max_size.height = length(48.0);
        } else if r % 6 == 4 {
            // `max_size.height < pb_y` (12.0) tests `pb_y` border-box floor (clipped overflow).
            rst.max_size.height = length(6.0);
            rst.overflow.y = Overflow::Hidden;
        } else if r % 6 == 5 {
            // `min_size.height > max_size.height` tests CSS min-over-max precedence.
            rst.min_size.height = length(44.0);
            rst.max_size.height = length(24.0);
            rst.overflow.y = Overflow::Hidden;
        }

        let mut c0 = fixed_cell(next_key, 40.0, 18.0);
        next_key += 1;
        c0.style.margin = rect_lpa(0.0, 0.0, 2.0, 4.0);
        let mut c1 = fixed_cell(next_key, 40.0, 26.0 + (r % 3) as f32 * 5.0);
        next_key += 1;
        c1.style.padding = rect_lp(2.0, 2.0, 3.0, 3.0);
        let mut c2 = fixed_cell(next_key, 40.0, 24.0);
        next_key += 1;
        // Fractional `0.2` top+bottom margin exercises exact `gc_h + (m_top + m_bot)` 0-ULP grouping.
        c2.style.margin = rect_lpa(0.0, 0.0, 0.2, 0.2);
        let mut c3 = fixed_cell(next_key, 40.0, 10.0);
        next_key += 1;
        c3.style.min_size.height = length(22.0);
        rows.push(NodeSpec::container(rk, rst, vec![c0, c1, c2, c3]));
    }
    assert_culled_vs_unculled_parity("mixed-pb-margin-minmax", rows, 600.0, true);
}

#[test]
fn derived_nowrap_row_ignores_display_none_children_and_fails_closed_when_all_none() {
    let n_rows = MIN_SCROLL_CULL_ROWS + 16;
    let mut next_key = 10u64;
    let mut rows = Vec::with_capacity(n_rows);
    for _ in 0..n_rows {
        let rk = next_key;
        next_key += 1;
        let mut hidden = fixed_cell(next_key, 40.0, 99.0);
        next_key += 1;
        hidden.style.display = Display::None;
        let vis = fixed_cell(next_key, 40.0, 24.0);
        next_key += 1;
        rows.push(NodeSpec::container(
            rk,
            nowrap_row_style(),
            vec![hidden, vis],
        ));
    }
    assert_culled_vs_unculled_parity("display-none-ignored", rows, 200.0, true);

    // Row whose only child is `Display::None` has 0 in-flow children -> must fail closed.
    let mut next_key = 10u64;
    let mut rows_all_none = Vec::with_capacity(n_rows);
    for r in 0..n_rows {
        let rk = next_key;
        next_key += 1;
        let mut child = fixed_cell(next_key, 40.0, 24.0);
        next_key += 1;
        if r == 5 {
            child.style.display = Display::None;
        }
        rows_all_none.push(NodeSpec::container(rk, nowrap_row_style(), vec![child]));
    }
    assert_culled_vs_unculled_parity("all-display-none-fails-closed", rows_all_none, 200.0, false);
}

#[test]
fn derived_nowrap_row_fails_closed_on_auto_child_wrap_absolute_baseline_aspect_and_percent() {
    let n_rows = MIN_SCROLL_CULL_ROWS + 10;
    let build_with_bad_row = |mutate_row: fn(&mut NodeSpec)| -> Vec<NodeSpec> {
        let mut next_key = 10u64;
        (0..n_rows)
            .map(|r| {
                let rk = next_key;
                next_key += 1;
                let c0 = fixed_cell(next_key, 40.0, 24.0);
                next_key += 1;
                let c1 = fixed_cell(next_key, 40.0, 28.0);
                next_key += 1;
                let mut row = NodeSpec::container(rk, nowrap_row_style(), vec![c0, c1]);
                if r == 7 {
                    mutate_row(&mut row);
                }
                row
            })
            .collect()
    };

    assert_culled_vs_unculled_parity(
        "auto-height-child",
        build_with_bad_row(|row| {
            row.children[1].style.size.height = auto();
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "flex-wrap",
        build_with_bad_row(|row| {
            row.style.flex_wrap = FlexWrap::Wrap;
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "absolute-child",
        build_with_bad_row(|row| {
            row.children[1].style.position = Position::Absolute;
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "baseline-row",
        build_with_bad_row(|row| {
            row.style.align_items = AlignItems::BASELINE;
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "baseline-child",
        build_with_bad_row(|row| {
            row.children[1].style.align_self = Some(AlignSelf::BASELINE);
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "aspect-ratio-child",
        build_with_bad_row(|row| {
            row.children[1].style.aspect_ratio = Some(2.0);
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "percent-height-child",
        build_with_bad_row(|row| {
            row.children[1].style.size.height = percent(0.5);
        }),
        200.0,
        false,
    );
    assert_culled_vs_unculled_parity(
        "max-height-overflow-visible",
        build_with_bad_row(|row| {
            // Child height (28.0) overflows `max_height` (16.0) with `Overflow::Visible`:
            // must fail closed so scrollable overflow extent stays bit-exact.
            row.style.max_size.height = length(16.0);
            row.style.overflow.y = Overflow::Visible;
        }),
        200.0,
        false,
    );
}
