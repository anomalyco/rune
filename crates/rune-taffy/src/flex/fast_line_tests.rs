//! 0-ULP differential tests for lazy `MinContent` deferral (`sizing.rs`) and the zero-scratch
//! stack-inline single-line `NoWrap` Flexbox fast path (`fast_line.rs`).

#![forbid(unsafe_code)]

use std::cell::Cell;

use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, AvailableSpace, BoxSizing, Direction, Display,
    FlexDirection, FlexWrap, JustifyContent, LengthPercentage, LengthPercentageAuto, Overflow,
    Position, Style,
};
use taffy::style_helpers::{auto, length, percent};
use taffy::tree::{Baselines, LayoutInput, LayoutOutput, RequestedAxis, RunMode, SizingMode};

use super::cull::ScrollCullTarget;
use super::fast_line::try_compute_fast_single_line_layout;
use super::{compute_flexbox_layout, compute_preliminary};
use crate::view::LayoutStoreView;
use crate::{BaselineLayoutStore, BoxLayout, CompactStyle, LayoutStore, SlotId};

#[derive(Clone)]
struct Spec {
    key: u64,
    style: Style,
    intrinsic: Option<(f32, f32, Option<f32>)>,
    children: Vec<Spec>,
}

impl Spec {
    fn container(key: u64, style: Style, children: Vec<Spec>) -> Self {
        Self {
            key,
            style,
            intrinsic: None,
            children,
        }
    }
    fn leaf(key: u64, style: Style, w: f32, h: f32, baseline: Option<f32>) -> Self {
        Self {
            key,
            style,
            intrinsic: Some((w, h, baseline)),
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
fn sz_len(w: f32, h: f32) -> Size<taffy::style::Dimension> {
    Size {
        width: length(w),
        height: length(h),
    }
}
fn lpa_len(w: f32, h: f32) -> Size<LengthPercentageAuto> {
    Size {
        width: length(w),
        height: length(h),
    }
}
fn gap_len(w: f32, h: f32) -> Size<LengthPercentage> {
    Size {
        width: length(w),
        height: length(h),
    }
}

type Intrinsics = Vec<Option<(f32, f32, Option<f32>)>>;

fn sync_compact(
    s: &mut LayoutStore,
    sp: &Spec,
    n: &mut u32,
    sl: &mut Vec<(u64, SlotId)>,
    i: &mut Intrinsics,
) -> SlotId {
    let idx = *n;
    *n += 1;
    i.push(sp.intrinsic);
    let mark = s.begin_children();
    let kids: Vec<_> = sp
        .children
        .iter()
        .map(|c| sync_compact(s, c, n, sl, i))
        .collect();
    for k in kids {
        s.push_child(k);
    }
    let m = sp
        .intrinsic
        .map(|(w, h, _)| ((w.to_bits() as u64) << 32) | h.to_bits() as u64);
    let (slot, _) = s.sync_node(
        sp.key,
        idx,
        CompactStyle::from_style(sp.style.clone()),
        m,
        false,
        mark,
        false,
    );
    sl.push((sp.key, slot));
    slot
}

fn build_compact(spec: &Spec) -> (LayoutStore, SlotId, Vec<(u64, SlotId)>, Intrinsics) {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let (mut idx, mut slots, mut intr) = (0u32, Vec::new(), Vec::new());
    let root = sync_compact(&mut store, spec, &mut idx, &mut slots, &mut intr);
    store.finish_flatten();
    (store, root, slots, intr)
}

fn build_base(spec: &Spec) -> (BaselineLayoutStore, SlotId, Vec<(u64, SlotId)>, Intrinsics) {
    fn rec(
        s: &mut BaselineLayoutStore,
        sp: &Spec,
        n: &mut u32,
        sl: &mut Vec<(u64, SlotId)>,
        i: &mut Intrinsics,
    ) -> SlotId {
        let idx = *n;
        *n += 1;
        i.push(sp.intrinsic);
        let mark = s.begin_children();
        let kids: Vec<_> = sp.children.iter().map(|c| rec(s, c, n, sl, i)).collect();
        for k in kids {
            s.push_child(k);
        }
        let m = sp
            .intrinsic
            .map(|(w, h, _)| ((w.to_bits() as u64) << 32) | h.to_bits() as u64);
        let (slot, _) = s.sync_node(
            sp.key,
            idx,
            CompactStyle::from_style(sp.style.clone()),
            m,
            false,
            mark,
            false,
        );
        sl.push((sp.key, slot));
        slot
    }
    let mut store = BaselineLayoutStore::new();
    store.begin_commit();
    let (mut idx, mut slots, mut intr) = (0u32, Vec::new(), Vec::new());
    let root = rec(&mut store, spec, &mut idx, &mut slots, &mut intr);
    store.finish_flatten();
    (store, root, slots, intr)
}

fn measure_leaf(
    inputs: LayoutInput,
    ctx: Option<usize>,
    style: &CompactStyle,
    intr: &[Option<(f32, f32, Option<f32>)>],
    min_probes: Option<&Cell<usize>>,
) -> LayoutOutput {
    if inputs.run_mode == RunMode::ComputeSize
        && (inputs.available_space.width == AvailableSpace::MinContent
            || inputs.available_space.height == AvailableSpace::MinContent)
        && let Some(c) = min_probes
    {
        c.set(c.get() + 1);
    }
    let (iw, ih, base) = ctx
        .and_then(|i| intr.get(i).copied().flatten())
        .unwrap_or((0.0, 0.0, None));
    let mut out = crate::compute_leaf_layout(inputs, style, |known, avail| {
        let w = known.width.unwrap_or_else(|| match avail.width {
            AvailableSpace::Definite(av) => iw.min(av),
            AvailableSpace::MinContent => (iw * 0.4).ceil().min(iw),
            AvailableSpace::MaxContent => iw,
        });
        let h = known.height.unwrap_or_else(|| match avail.height {
            AvailableSpace::MinContent => (ih * 0.5).ceil().min(ih),
            _ if w > 0.0 && w < iw => ih * (iw / w).ceil(),
            _ => ih,
        });
        Size {
            width: w,
            height: h,
        }
    });
    if let Some(b) = base {
        out.baselines = Baselines::from_first(Some(b));
    }
    out
}

fn assert_bits(label: &str, field: &str, a: f32, b: f32) {
    assert_eq!(a.to_bits(), b.to_bits(), "{label} {field}: {a:?} != {b:?}");
}

fn assert_opt_bits(label: &str, field: &str, a: Option<f32>, b: Option<f32>) {
    assert_eq!(
        a.map(f32::to_bits),
        b.map(f32::to_bits),
        "{label} {field}: {a:?} != {b:?}"
    );
}

fn assert_box_exact(label: &str, key: u64, a: BoxLayout, b: BoxLayout) {
    let t = format!("{label}[k={key}]");
    assert_bits(&t, "x", a.x, b.x);
    assert_bits(&t, "y", a.y, b.y);
    assert_bits(&t, "w", a.w, b.w);
    assert_bits(&t, "h", a.h, b.h);
    for side in 0..4 {
        assert_bits(&t, &format!("inset[{side}]"), a.inset[side], b.inset[side]);
    }
}

fn assert_output_exact(label: &str, a: &LayoutOutput, b: &LayoutOutput) {
    assert_bits(label, "w", a.size.width, b.size.width);
    assert_bits(label, "h", a.size.height, b.size.height);
    assert_bits(
        label,
        "ov.l",
        a.scrollable_overflow_rect.left,
        b.scrollable_overflow_rect.left,
    );
    assert_bits(
        label,
        "ov.r",
        a.scrollable_overflow_rect.right,
        b.scrollable_overflow_rect.right,
    );
    assert_bits(
        label,
        "ov.t",
        a.scrollable_overflow_rect.top,
        b.scrollable_overflow_rect.top,
    );
    assert_bits(
        label,
        "ov.b",
        a.scrollable_overflow_rect.bottom,
        b.scrollable_overflow_rect.bottom,
    );
    assert_opt_bits(label, "base.first", a.baselines.first, b.baselines.first);
    assert_opt_bits(label, "base.last", a.baselines.last, b.baselines.last);
    match (a.oof_positioning_area, b.oof_positioning_area) {
        (Some(pa), Some(pb)) => {
            assert_bits(label, "oof.w", pa.size.width, pb.size.width);
            assert_bits(label, "oof.h", pa.size.height, pb.size.height);
            assert_bits(label, "oof.x", pa.offset.x, pb.offset.x);
            assert_bits(label, "oof.y", pa.offset.y, pb.offset.y);
        }
        (None, None) => {}
        (x, y) => panic!("{label} oof area mismatch: {x:?} vs {y:?}"),
    }
}

fn perform_input(w: f32, h: f32) -> LayoutInput {
    LayoutInput {
        run_mode: RunMode::PerformLayout,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size {
            width: Some(w),
            height: Some(h),
        },
        known_dimensions_are_definite: Size {
            width: true,
            height: true,
        },
        parent_size: Size {
            width: Some(w),
            height: Some(h),
        },
        available_space: Size {
            width: AvailableSpace::Definite(w),
            height: AvailableSpace::Definite(h),
        },
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

type LeafFn<'a> = &'a mut dyn FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput;

fn with_view<R>(
    store: &mut LayoutStore,
    intr: &[Option<(f32, f32, Option<f32>)>],
    f: impl FnOnce(&mut LayoutStoreView<'_, LeafFn<'_>>) -> R,
) -> R {
    let mut cb = |inp, ctx, st: &CompactStyle| measure_leaf(inp, ctx, st, intr, None);
    let mut view = LayoutStoreView {
        store,
        measure_leaf: &mut cb as LeafFn<'_>,
        leaf_parent_independent: false,
        in_whole_rows_col: false,
        keep_grid_info: false,
        container_ctx: None,
        computed_nodes: 0,
    };
    f(&mut view)
}

fn assert_0ulp_parity(label: &str, spec: &Spec, w: f32, h: f32, expect_fast_hit: bool) {
    let (mut fast_store, f_root, f_slots, f_intr) = build_compact(spec);
    let (mut prelim_store, p_root, p_slots, p_intr) = build_compact(spec);
    let input = perform_input(w, h);

    let fast_out = with_view(&mut fast_store, &f_intr, |view| {
        try_compute_fast_single_line_layout(view, f_root.to_taffy(), input)
    });
    assert_eq!(
        fast_out.is_some(),
        expect_fast_hit,
        "{label}: fast_line hit mismatch"
    );

    let prelim_out = with_view(&mut prelim_store, &p_intr, |view| {
        let ib = view.store.scratch.flex_items.len();
        let lb = view.store.scratch.flex_lines.len();
        let out = compute_preliminary(view, p_root.to_taffy(), input, ib, lb);
        view.store.scratch.flex_items.truncate(ib);
        view.store.scratch.flex_lines.truncate(lb);
        out
    });

    if let Some(ref f_out) = fast_out {
        assert_eq!(
            fast_store.scratch.heap_bytes(),
            0,
            "{label}: fast_line touched scratch"
        );
        assert_output_exact(label, f_out, &prelim_out);
        for (&(fk, fs), &(_, ps)) in f_slots.iter().zip(p_slots.iter()) {
            if fs != f_root {
                assert_box_exact(
                    label,
                    fk,
                    fast_store.box_layout(fs),
                    prelim_store.box_layout(ps),
                );
            }
        }
    }

    // 2. Direct upstream `taffy::compute_flexbox_layout` 0-ULP comparison (verifies overflow,
    //    baselines, and lazy MinContent deferral in `compute_preliminary` against Taffy 0.15).
    let (mut ref_store, r_root, r_slots, r_intr) = build_compact(spec);
    let ref_out = with_view(&mut ref_store, &r_intr, |view| {
        taffy::compute::compute_flexbox_layout(view, r_root.to_taffy(), input)
    });
    assert_output_exact(&format!("{label}/taffy_ref"), &prelim_out, &ref_out);
    for (&(pk, ps), &(_, rs)) in p_slots.iter().zip(r_slots.iter()) {
        if ps != p_root {
            assert_box_exact(
                &format!("{label}/taffy_ref"),
                pk,
                prelim_store.box_layout(ps),
                ref_store.box_layout(rs),
            );
        }
    }

    // 3. End-to-end 0-ULP comparison against BaselineLayoutStore (upstream TaffyTree).
    let (mut comp, c_root, c_slots, c_intr) = build_compact(spec);
    let (mut base, b_root, b_slots, b_intr) = build_base(spec);
    let room = Size {
        width: AvailableSpace::Definite(w),
        height: AvailableSpace::Definite(h),
    };
    comp.compute_layout(c_root, room, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &c_intr, None)
    });
    base.compute_layout(b_root, room, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &b_intr, None)
    });
    for (&(ck, cs), &(_, bs)) in c_slots.iter().zip(b_slots.iter()) {
        assert_box_exact(
            &format!("{label}/base"),
            ck,
            comp.box_layout(cs),
            base.box_layout(bs),
        );
    }
}

#[test]
fn fast_line_flex_grow_variants_0ulp_parity() {
    let cases = [
        ("grow_lt_1", 0.25, 0.35, 0.0, false),
        ("grow_eq_1", 0.4, 0.6, 0.0, false),
        ("grow_gt_1", 1.5, 2.5, 1.0, false),
        ("grow_mixed_zero", 0.0, 1.0, 2.0, false),
        ("grow_lt_1_neg_free", 0.15, 0.15, 0.0, true),
    ];
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        for (name, g0, g1, g2, neg_free) in cases {
            let child = |g: f32, main: f32| Style {
                flex_grow: g,
                flex_shrink: 1.0,
                size: if dir == FlexDirection::Row {
                    sz_len(main, 24.0)
                } else {
                    sz_len(80.0, main)
                },
                margin: rect_lpa(2.0, 3.0, 1.0, 2.0),
                padding: rect_lp(3.0, 3.0, 2.0, 2.0),
                border: rect_lp(1.0, 1.0, 1.0, 1.0),
                ..Style::DEFAULT
            };
            let root_style = Style {
                display: Display::Flex,
                flex_direction: dir,
                gap: if neg_free {
                    gap_len(40.0, 40.0)
                } else {
                    gap_len(14.0, 14.0)
                },
                padding: rect_lp(6.0, 8.0, 4.0, 5.0),
                border: rect_lp(1.0, 2.0, 1.0, 1.0),
                size: sz_len(320.0, 260.0),
                ..Style::DEFAULT
            };
            let kids = if neg_free {
                vec![
                    Spec::leaf(2, child(g0, 90.0), 80.0, 20.0, Some(14.0)),
                    Spec::leaf(3, child(g1, 90.0), 70.0, 20.0, Some(14.0)),
                ]
            } else {
                vec![
                    Spec::leaf(2, child(g0, 48.0), 48.0, 24.0, Some(15.0)),
                    Spec::leaf(3, child(g1, 56.0), 56.0, 24.0, Some(15.0)),
                    Spec::leaf(4, child(g2, 40.0), 40.0, 24.0, Some(15.0)),
                ]
            };
            assert_0ulp_parity(
                &format!("{dir:?}/{name}"),
                &Spec::container(1, root_style, kids),
                320.0,
                260.0,
                !neg_free,
            );
        }
    }
}

#[test]
fn fast_line_flex_shrink_auto_min_vs_overflow_hidden_0ulp_parity() {
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let make = |ov: Overflow, min_zero: bool| {
            let mk = |k: u64, w: f32, h: f32| {
                Spec::leaf(
                    k,
                    Style {
                        flex_grow: 0.0,
                        flex_shrink: 1.0,
                        overflow: Point { x: ov, y: ov },
                        min_size: if min_zero {
                            lpa_len(0.0, 0.0)
                        } else {
                            Size::auto()
                        },
                        padding: rect_lp(4.0, 4.0, 2.0, 2.0),
                        ..Style::DEFAULT
                    },
                    w,
                    h,
                    Some(12.0),
                )
            };
            Spec::container(
                1,
                Style {
                    display: Display::Flex,
                    flex_direction: dir,
                    gap: gap_len(6.0, 6.0),
                    padding: rect_lp(4.0, 4.0, 4.0, 4.0),
                    size: sz_len(120.0, 90.0),
                    ..Style::DEFAULT
                },
                vec![mk(2, 100.0, 70.0), mk(3, 90.0, 60.0)],
            )
        };
        assert_0ulp_parity(
            &format!("{dir:?}/shrink_auto_min"),
            &make(Overflow::Visible, false),
            120.0,
            90.0,
            false,
        );
        assert_0ulp_parity(
            &format!("{dir:?}/shrink_ov_hidden"),
            &make(Overflow::Hidden, false),
            120.0,
            90.0,
            true,
        );
        assert_0ulp_parity(
            &format!("{dir:?}/shrink_min_zero"),
            &make(Overflow::Visible, true),
            120.0,
            90.0,
            true,
        );
    }
}

#[test]
fn fast_line_min_max_freeze_violations_grow_and_shrink_0ulp_parity() {
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let grow_max = Spec::container(
            1,
            Style {
                display: Display::Flex,
                flex_direction: dir,
                gap: gap_len(8.0, 8.0),
                size: sz_len(300.0, 300.0),
                ..Style::DEFAULT
            },
            vec![
                Spec::leaf(
                    2,
                    Style {
                        flex_grow: 1.0,
                        flex_basis: length(0.0),
                        min_size: lpa_len(0.0, 0.0),
                        max_size: lpa_len(80.0, 80.0),
                        ..Style::DEFAULT
                    },
                    40.0,
                    20.0,
                    Some(12.0),
                ),
                Spec::leaf(
                    3,
                    Style {
                        flex_grow: 1.0,
                        flex_basis: length(0.0),
                        min_size: lpa_len(0.0, 0.0),
                        ..Style::DEFAULT
                    },
                    40.0,
                    20.0,
                    Some(12.0),
                ),
            ],
        );
        assert_0ulp_parity(
            &format!("{dir:?}/grow_max_freeze"),
            &grow_max,
            300.0,
            300.0,
            false,
        );

        let shrink_min = Spec::container(
            1,
            Style {
                display: Display::Flex,
                flex_direction: dir,
                size: sz_len(150.0, 150.0),
                ..Style::DEFAULT
            },
            vec![
                Spec::leaf(
                    2,
                    Style {
                        flex_shrink: 1.0,
                        size: sz_len(120.0, 120.0),
                        min_size: lpa_len(100.0, 100.0),
                        ..Style::DEFAULT
                    },
                    120.0,
                    120.0,
                    Some(14.0),
                ),
                Spec::leaf(
                    3,
                    Style {
                        flex_shrink: 1.0,
                        size: sz_len(120.0, 120.0),
                        min_size: lpa_len(10.0, 10.0),
                        ..Style::DEFAULT
                    },
                    120.0,
                    120.0,
                    Some(14.0),
                ),
            ],
        );
        assert_0ulp_parity(
            &format!("{dir:?}/shrink_min_freeze"),
            &shrink_min,
            150.0,
            150.0,
            false,
        );
    }
}

#[test]
fn fast_line_all_justify_content_and_align_items_modes_0ulp_parity() {
    let justifies = [
        JustifyContent::START,
        JustifyContent::FLEX_START,
        JustifyContent::CENTER,
        JustifyContent::END,
        JustifyContent::FLEX_END,
        JustifyContent::SPACE_BETWEEN,
        JustifyContent::SPACE_AROUND,
        JustifyContent::SPACE_EVENLY,
        JustifyContent::SAFE_CENTER,
    ];
    let aligns = [
        AlignItems::STRETCH,
        AlignItems::START,
        AlignItems::FLEX_START,
        AlignItems::CENTER,
        AlignItems::END,
        AlignItems::FLEX_END,
        AlignItems::SAFE_CENTER,
    ];
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        for jc in justifies {
            for ai in aligns {
                let spec = Spec::container(
                    1,
                    Style {
                        display: Display::Flex,
                        flex_direction: dir,
                        justify_content: jc,
                        align_items: ai,
                        gap: gap_len(6.0, 8.0),
                        padding: rect_lp(5.0, 7.0, 3.0, 4.0),
                        border: rect_lp(1.0, 2.0, 1.0, 1.0),
                        overflow: Point {
                            x: Overflow::Scroll,
                            y: Overflow::Visible,
                        },
                        scrollbar_width: 8.0,
                        size: sz_len(280.0, 160.0),
                        ..Style::DEFAULT
                    },
                    vec![
                        Spec::leaf(
                            2,
                            Style {
                                size: Size {
                                    width: length(44.0),
                                    height: auto(),
                                },
                                margin: rect_lpa(2.0, 4.0, 3.0, 1.0),
                                padding: rect_lp(2.0, 2.0, 1.0, 1.0),
                                border: rect_lp(1.0, 1.0, 1.0, 1.0),
                                overflow: Point {
                                    x: Overflow::Visible,
                                    y: Overflow::Scroll,
                                },
                                scrollbar_width: 6.0,
                                ..Style::DEFAULT
                            },
                            44.0,
                            22.0,
                            Some(15.0),
                        ),
                        Spec::leaf(
                            3,
                            Style {
                                size: Size {
                                    width: auto(),
                                    height: length(30.0),
                                },
                                align_self: Some(AlignSelf::CENTER),
                                margin: rect_lpa(1.0, 1.0, 2.0, 2.0),
                                ..Style::DEFAULT
                            },
                            52.0,
                            30.0,
                            Some(19.0),
                        ),
                        Spec::leaf(
                            4,
                            Style {
                                size: Size::auto(),
                                margin: rect_lpa(3.0, 2.0, 0.0, 4.0),
                                ..Style::DEFAULT
                            },
                            38.0,
                            18.0,
                            None,
                        ),
                    ],
                );
                assert_0ulp_parity(&format!("{dir:?}/{jc:?}/{ai:?}"), &spec, 280.0, 160.0, true);
            }
        }
    }
}

#[test]
fn fast_line_fails_closed_on_reverse_and_all_ineligible_cases() {
    let kid = || {
        Spec::leaf(
            2,
            Style {
                size: sz_len(40.0, 20.0),
                ..Style::DEFAULT
            },
            40.0,
            20.0,
            Some(12.0),
        )
    };
    let base = || Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        size: sz_len(200.0, 80.0),
        ..Style::DEFAULT
    };
    let ctr = |st: Style, k: Vec<Spec>| Spec::container(1, st, k);

    for dir in [FlexDirection::RowReverse, FlexDirection::ColumnReverse] {
        assert_0ulp_parity(
            &format!("rev/{dir:?}"),
            &ctr(
                Style {
                    flex_direction: dir,
                    ..base()
                },
                vec![kid()],
            ),
            200.0,
            80.0,
            false,
        );
    }

    let kid_with = |st: Style| {
        Spec::leaf(
            2,
            Style {
                size: sz_len(30.0, 20.0),
                ..st
            },
            30.0,
            20.0,
            None,
        )
    };
    let mut c_wrap = base();
    c_wrap.flex_wrap = FlexWrap::Wrap;
    let mut c_rtl = base();
    c_rtl.direction = Direction::Rtl;
    let mut c_cb = base();
    c_cb.box_sizing = BoxSizing::ContentBox;
    let mut c_ar = base();
    c_ar.aspect_ratio = Some(2.0);
    let mut c_pg = base();
    c_pg.gap.width = percent(0.05);
    let mut c_bl = base();
    c_bl.align_items = AlignItems::BASELINE;
    let mut k_abs = Style::DEFAULT;
    k_abs.position = Position::Absolute;
    let mut k_rel = Style::DEFAULT;
    k_rel.position = Position::Relative;
    k_rel.inset.left = length(4.0);
    let mut k_am = Style::DEFAULT;
    k_am.margin.left = auto();
    let mut k_dn = Style::DEFAULT;
    k_dn.display = Display::None;
    let kids17 = (0..17u64)
        .map(|i| {
            Spec::leaf(
                2 + i,
                Style {
                    size: sz_len(8.0, 16.0),
                    ..Style::DEFAULT
                },
                8.0,
                16.0,
                None,
            )
        })
        .collect();
    let ineligible: [(&str, Spec); 11] = [
        ("wrap", ctr(c_wrap, vec![kid()])),
        ("rtl", ctr(c_rtl, vec![kid()])),
        ("content_box", ctr(c_cb, vec![kid()])),
        ("aspect", ctr(c_ar, vec![kid()])),
        ("pct_gap", ctr(c_pg, vec![kid()])),
        ("baseline", ctr(c_bl, vec![kid()])),
        ("abs", ctr(base(), vec![kid_with(k_abs)])),
        ("rel_inset", ctr(base(), vec![kid_with(k_rel)])),
        ("auto_m", ctr(base(), vec![kid_with(k_am)])),
        ("disp_none", ctr(base(), vec![kid_with(k_dn)])),
        ("17_kids", ctr(base(), kids17)),
    ];
    for (name, spec) in ineligible {
        assert_0ulp_parity(&format!("ineligible/{name}"), &spec, 200.0, 80.0, false);
    }

    // scroll_cull_targets container must never be intercepted by fast_line even with <= 16 children.
    let col_spec = ctr(
        Style {
            flex_direction: FlexDirection::Column,
            ..base()
        },
        vec![kid()],
    );
    let (mut store, root, _, intr) = build_compact(&col_spec);
    store.set_scroll_cull_targets(vec![ScrollCullTarget::new(
        root,
        root,
        0.0,
        1.0,
        false,
        Vec::new(),
    )]);
    let _ = with_view(&mut store, &intr, |view| {
        compute_flexbox_layout(view, root.to_taffy(), perform_input(200.0, 80.0))
    });
    assert!(
        store.scratch.heap_bytes() > 0,
        "scroll_cull_targets must bypass fast_line"
    );
}

#[test]
fn lazy_min_content_defers_probes_and_resolves_nested_shrink() {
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

    // Nested flex shrinking inside outer lazy MinContent resolution (stack-indexed flex_unfrozen).
    let nested = Spec::container(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            gap: gap_len(4.0, 0.0),
            size: sz_len(220.0, 80.0),
            ..Style::DEFAULT
        },
        (0..4u64)
            .map(|g| {
                Spec::container(
                    100 + g * 10,
                    Style {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        flex_shrink: 1.0,
                        gap: gap_len(2.0, 0.0),
                        ..Style::DEFAULT
                    },
                    vec![
                        Spec::leaf(
                            101 + g * 10,
                            Style {
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            60.0,
                            24.0,
                            Some(15.0),
                        ),
                        Spec::leaf(
                            102 + g * 10,
                            Style {
                                flex_shrink: 1.0,
                                ..Style::DEFAULT
                            },
                            50.0,
                            24.0,
                            Some(15.0),
                        ),
                    ],
                )
            })
            .collect(),
    );
    assert_0ulp_parity("lazy/nested_shrink", &nested, 220.0, 80.0, false);
}

#[test]
fn fast_line_align_content_and_warm_cache_hit_0ulp_parity() {
    let spec = Spec::container(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            align_content: AlignContent::CENTER,
            justify_content: JustifyContent::SPACE_BETWEEN,
            padding: rect_lp(12.0, 12.0, 4.0, 4.0),
            gap: gap_len(10.0, 0.0),
            size: sz_len(400.0, 34.0),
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
                    ..Style::DEFAULT
                },
                64.0,
                14.0,
                Some(11.0),
            ),
        ],
    );
    assert_0ulp_parity("list_row_warm", &spec, 400.0, 34.0, true);

    let (mut store, root, slots, intr) = build_compact(&spec);
    let probes = Cell::new(0usize);
    let room = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(34.0),
    };
    store.compute_layout(root, room, |inp, ctx, st| {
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
    store.compute_layout(root, room, |inp, ctx, st| {
        measure_leaf(inp, ctx, st, &intr, Some(&probes))
    });
    assert_eq!(store.last_computed_nodes(), 0);
    for (&(k, s), &first) in slots.iter().zip(first_boxes.iter()) {
        assert_box_exact("list_row_warm_2", k, store.box_layout(s), first);
    }
}
