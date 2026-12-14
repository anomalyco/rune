//! Edge-case and P1 regression 0-ULP differential tests for lazy `MinContent` deferral and the
//! single-line `NoWrap` Flexbox fast path.

#![forbid(unsafe_code)]

use std::cell::Cell;

use taffy::geometry::{Point, Size};
use taffy::style::{
    AlignContent, AlignItems, AvailableSpace, Display, FlexDirection, FlexWrap, JustifyContent,
    Overflow, Style,
};
use taffy::style_helpers::{auto, length};

use super::fast_line_tests::{
    Spec, assert_0ulp_parity, assert_bits, assert_box_exact, build_base, build_compact, gap_len,
    measure_leaf, rect_lp, sz_len,
};
use crate::{BoxLayout, SlotId};

/// P1 counterexample: a `256px` row containing an auto-width wrapping flex container whose sole
/// child has `width: 128px; max-width: 32px; min-width: 0`. In Taffy 0.15, the wrapping container's
/// `MinContent` is `128px` while its `MaxContent` is `32px`, so auto-sized container children must
/// measure `MinContent` eagerly rather than deferring based on `MaxContent`.
#[test]
fn wrapping_container_child_min_content_exceeds_max_content_0ulp_parity() {
    let inner_child = Spec::leaf(
        3,
        Style {
            size: Size {
                width: length(128.0),
                height: length(20.0),
            },
            max_size: Size {
                width: length(32.0),
                height: auto(),
            },
            min_size: Size {
                width: length(0.0),
                height: auto(),
            },
            ..Style::DEFAULT
        },
        128.0,
        20.0,
        Some(14.0),
    );
    let wrapping_child = Spec::container(
        2,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            ..Style::DEFAULT
        },
        vec![inner_child],
    );
    let root = Spec::container(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            size: sz_len(256.0, 60.0),
            ..Style::DEFAULT
        },
        vec![wrapping_child],
    );

    assert_0ulp_parity("p1/wrapping_min_gt_max", &root, 256.0, 60.0, false);

    let (mut store, root_slot, slots, intr) = build_compact(&root);
    let room = Size {
        width: AvailableSpace::Definite(256.0),
        height: AvailableSpace::Definite(60.0),
    };
    store.compute_layout(root_slot, room, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &intr, None)
    });
    let wrap_slot = slots.iter().find(|&&(k, _)| k == 2).unwrap().1;
    assert_bits(
        "p1/wrapping_min_gt_max",
        "wrap_child.w",
        store.box_layout(wrap_slot).w,
        128.0,
    );
}

/// P1 counterexample: horizontal `padding: 0.1 / 0.2` + `border: 1.0 / 1.0` produces
/// `(0.1 + 0.2) + (1.0 + 1.0) = 2.29999995` (`pb_main` / `flex_basis`) vs
/// `(0.1 + 1.0) + (0.2 + 1.0) = 2.30000019` (`pb_axes_sum_main`). Deferred min clamping must use
/// `pb_axes_sum_main` rather than `0.0` so the real `+1 ULP` freeze violation is preserved.
#[test]
fn fractional_padding_border_reassociation_pb_main_floor_0ulp_parity() {
    let reassociated_child = |flex_grow: f32| {
        Spec::leaf(
            2,
            Style {
                flex_grow,
                flex_shrink: 1.0,
                size: sz_len(0.0, 20.0),
                padding: rect_lp(0.1, 0.2, 0.0, 0.0),
                border: rect_lp(1.0, 1.0, 0.0, 0.0),
                ..Style::DEFAULT
            },
            0.0,
            20.0,
            Some(12.0),
        )
    };
    let growing_sibling = Spec::leaf(
        3,
        Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            size: sz_len(10.0, 20.0),
            ..Style::DEFAULT
        },
        10.0,
        20.0,
        Some(12.0),
    );
    let container_style = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        size: sz_len(100.0, 40.0),
        ..Style::DEFAULT
    };

    // Case 1: `flex_grow: 0.0, flex_shrink: 1.0` stays at `target_main == flex_basis (2.29999995)`,
    // triggering the `+1 ULP` freeze violation up to `pb_axes_sum_main (2.30000019)`.
    let freeze_spec = Spec::container(
        1,
        container_style.clone(),
        vec![reassociated_child(0.0), growing_sibling.clone()],
    );
    assert_0ulp_parity("p1/pb_reassoc_freeze", &freeze_spec, 100.0, 40.0, false);

    // Case 2: `flex_grow: 1.0` grows well above `2.30000019`, so no violation occurs and fast_line hits.
    let grow_spec = Spec::container(
        1,
        container_style,
        vec![reassociated_child(1.0), growing_sibling],
    );
    assert_0ulp_parity("p1/pb_reassoc_grow", &grow_spec, 100.0, 40.0, true);
}

#[test]
fn lazy_min_content_defers_probes_and_resolves_perpendicular_nested_shrink() {
    let make_20 = |w: f32| {
        Spec::container(
            1,
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                gap: gap_len(2.0, 0.0),
                size: sz_len(w, 40.0),
                ..Style::DEFAULT
            },
            (0..20u64)
                .map(|i| {
                    Spec::leaf(
                        10 + i,
                        Style {
                            flex_grow: if i % 4 == 0 { 1.0 } else { 0.0 },
                            flex_shrink: 1.0,
                            ..Style::DEFAULT
                        },
                        30.0,
                        20.0,
                        Some(14.0),
                    )
                })
                .collect(),
        )
    };
    let count_min_probes = |spec: &Spec, w: f32, h: f32| {
        let (mut s, r, _, intr) = build_compact(spec);
        let probes = Cell::new(0usize);
        let room = Size {
            width: AvailableSpace::Definite(w),
            height: AvailableSpace::Definite(h),
        };
        s.compute_layout(r, room, |inp, ctx, st| {
            measure_leaf(inp, ctx, st, &intr, Some(&probes))
        });
        probes.get()
    };

    let wide = make_20(1000.0);
    assert_eq!(
        count_min_probes(&wide, 1000.0, 40.0),
        0,
        "growing container must defer MinContent"
    );
    assert_0ulp_parity("lazy/wide_20", &wide, 1000.0, 40.0, false);

    let narrow = make_20(400.0);
    assert!(
        count_min_probes(&narrow, 400.0, 40.0) > 0,
        "shrinking min-width:auto must resolve MinContent"
    );
    assert_0ulp_parity("lazy/narrow_20", &narrow, 400.0, 40.0, false);

    // Perpendicular-axis nested shrink recursion: outer Column (`height: 110px`) has definite-height
    // Row children (`height: 80px`, `min-height: auto`), so outer defers `MinContent` via `size.height`
    // bound; during outer `resolve_flexible_lengths`, shrinking lazily measures each inner Row at
    // `AvailableSpace::MinContent` (Vertical) under `SizingMode::ContentSize`, causing each inner Row
    // to run its own `resolve_flexible_lengths` on its horizontal children while outer `flex_unfrozen` is live.
    let col_with_rows = Spec::container(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            gap: gap_len(0.0, 4.0),
            size: sz_len(200.0, 110.0),
            ..Style::DEFAULT
        },
        (0..3u64)
            .map(|r| {
                Spec::container(
                    100 + r * 10,
                    Style {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        flex_shrink: 1.0,
                        size: sz_len(180.0, 80.0),
                        gap: gap_len(4.0, 0.0),
                        ..Style::DEFAULT
                    },
                    vec![
                        Spec::leaf(
                            101 + r * 10,
                            Style {
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            110.0,
                            24.0,
                            Some(15.0),
                        ),
                        Spec::leaf(
                            102 + r * 10,
                            Style {
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            100.0,
                            22.0,
                            Some(14.0),
                        ),
                    ],
                )
            })
            .collect(),
    );
    assert_0ulp_parity("lazy/perp_col_rows", &col_with_rows, 200.0, 110.0, false);

    // Dual perpendicular direction: outer shrinking Row (`width: 140px`) containing definite-width
    // Column children (`width: 90px`, `min-width: auto`) whose own vertical children flex-shrink.
    let row_with_cols = Spec::container(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            gap: gap_len(4.0, 0.0),
            size: sz_len(140.0, 120.0),
            ..Style::DEFAULT
        },
        (0..3u64)
            .map(|c| {
                Spec::container(
                    200 + c * 10,
                    Style {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Column,
                        flex_shrink: 1.0,
                        size: sz_len(90.0, 100.0),
                        gap: gap_len(0.0, 4.0),
                        ..Style::DEFAULT
                    },
                    vec![
                        Spec::leaf(
                            201 + c * 10,
                            Style {
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            40.0,
                            70.0,
                            Some(15.0),
                        ),
                        Spec::leaf(
                            202 + c * 10,
                            Style {
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            35.0,
                            60.0,
                            Some(14.0),
                        ),
                    ],
                )
            })
            .collect(),
    );
    assert_0ulp_parity("lazy/perp_row_cols", &row_with_cols, 140.0, 120.0, false);
}

#[test]
fn fast_line_align_content_and_dirty_parent_warm_child_cache_hit_0ulp_parity() {
    let make_row = |w: f32| {
        Spec::container(
            1,
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::CENTER,
                align_content: AlignContent::CENTER,
                justify_content: JustifyContent::SPACE_BETWEEN,
                padding: rect_lp(12.0, 12.0, 4.0, 4.0),
                gap: gap_len(10.0, 0.0),
                size: sz_len(w, 34.0),
                ..Style::DEFAULT
            },
            vec![
                Spec::leaf(
                    2,
                    Style {
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: length(0.0),
                        min_size: Size {
                            width: length(0.0),
                            height: auto(),
                        },
                        overflow: Point {
                            x: Overflow::Hidden,
                            y: Overflow::Hidden,
                        },
                        ..Style::DEFAULT
                    },
                    260.0,
                    16.0,
                    Some(12.0),
                ),
                Spec::leaf(
                    3,
                    Style {
                        flex_grow: 0.0,
                        flex_shrink: 0.0,
                        size: sz_len(64.0, 20.0),
                        ..Style::DEFAULT
                    },
                    64.0,
                    20.0,
                    Some(13.0),
                ),
                Spec::leaf(
                    4,
                    Style {
                        flex_grow: 0.0,
                        flex_shrink: 0.0,
                        ..Style::DEFAULT
                    },
                    52.0,
                    14.0,
                    Some(11.0),
                ),
            ],
        )
    };

    let spec400 = make_row(400.0);
    assert_0ulp_parity("list_row_warm", &spec400, 400.0, 34.0, true);

    // Commit 1 at width 400px: warms CompactCache on parent + all 3 children with zero scratch.
    let (mut store, root, slots, intr) = build_compact(&spec400);
    let probes = Cell::new(0usize);
    let room400 = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(34.0),
    };
    store.compute_layout_with_parent_independent_measure(root, room400, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &intr, Some(&probes))
    });
    assert_eq!(
        probes.get(),
        0,
        "list row fast_line must emit zero MinContent probes"
    );
    assert_eq!(
        store.scratch.heap_bytes(),
        0,
        "list row must use zero SolverScratch"
    );

    let first_boxes: Vec<BoxLayout> = slots.iter().map(|&(_, s)| store.box_layout(s)).collect();
    store.compute_layout_with_parent_independent_measure(root, room400, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &intr, Some(&probes))
    });
    assert_eq!(store.last_computed_nodes(), 0);
    for (&(k, s), &first) in slots.iter().zip(first_boxes.iter()) {
        assert_box_exact("list_row_warm_2", k, store.box_layout(s), first);
    }

    // Dirty parent width (400 -> 520) while leaving definite child 3 and auto leaf 4 warm:
    // fast_line hits CompactCache directly for warm children (0 leaf measures for children 3 & 4)
    // and recomputes only dirty parent (1) + grown child 2's cross ComputeSize & PerformLayout (2).
    let mut dirty_parent = store.style(root).clone();
    dirty_parent.set_width(length(520.0));
    store.set_style_and_mark_ancestors(root, dirty_parent, core::iter::empty::<SlotId>());
    let room520 = Size {
        width: AvailableSpace::Definite(520.0),
        height: AvailableSpace::Definite(34.0),
    };
    let warm_child_measures = Cell::new(0usize);
    store.compute_layout_with_parent_independent_measure(root, room520, |inp, ctx, st| {
        // Indices: 0 = root, 1 = grown child 2, 2 = definite child 3, 3 = auto leaf 4.
        if matches!(ctx, Some(2 | 3)) {
            warm_child_measures.set(warm_child_measures.get() + 1);
        }
        measure_leaf(inp, ctx, st, &intr, Some(&probes))
    });
    assert_eq!(
        probes.get(),
        0,
        "dirty-parent resize must still emit zero MinContent probes"
    );
    assert_eq!(
        store.scratch.heap_bytes(),
        0,
        "dirty-parent resize must stay zero-scratch"
    );
    assert_eq!(
        warm_child_measures.get(),
        0,
        "warm definite child 3 and warm auto leaf 4 must hit CompactCache directly in fast_line"
    );
    assert_eq!(
        store.last_computed_nodes(),
        3,
        "only dirty parent (1) + grown child 2 cross ComputeSize & PerformLayout (2) should miss cache"
    );

    // Verify 0-ULP parity of dirty-parent resize against fresh BaselineLayoutStore at 520px.
    let (mut base, b_root, b_slots, b_intr) = build_base(&make_row(520.0));
    base.compute_layout(b_root, room520, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &b_intr, None)
    });
    for (&(ck, cs), &(_, bs)) in slots.iter().zip(b_slots.iter()) {
        assert_box_exact(
            "dirty_parent_520",
            ck,
            store.box_layout(cs),
            base.box_layout(bs),
        );
    }
}
