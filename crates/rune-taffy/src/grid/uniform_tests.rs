#![forbid(unsafe_code)]

use taffy::tree::LayoutOutput;

use crate::prelude::*;
use crate::{BaselineLayoutStore, LayoutStore};

use super::{
    reset_uniform_grid_hits, uniform_grid_cache_hits, uniform_grid_child_computes,
    uniform_grid_hits, uniform_grid_incremental_hits, uniform_grid_validated_children,
};

fn assert_box_bit_eq(a: BoxLayout, b: BoxLayout, label: &str) {
    assert_eq!(
        a.x.to_bits(),
        b.x.to_bits(),
        "{label}.x ({} vs {})",
        a.x,
        b.x
    );
    assert_eq!(
        a.y.to_bits(),
        b.y.to_bits(),
        "{label}.y ({} vs {})",
        a.y,
        b.y
    );
    assert_eq!(
        a.w.to_bits(),
        b.w.to_bits(),
        "{label}.w ({} vs {})",
        a.w,
        b.w
    );
    assert_eq!(
        a.h.to_bits(),
        b.h.to_bits(),
        "{label}.h ({} vs {})",
        a.h,
        b.h
    );
    assert_eq!(
        a.inset.map(f32::to_bits),
        b.inset.map(f32::to_bits),
        "{label}.inset ({:?} vs {:?})",
        a.inset,
        b.inset
    );
}

fn layout_compact_flat(
    store: &mut LayoutStore,
    grid_style: CompactStyle,
    kids: &[CompactStyle],
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut slots = Vec::with_capacity(kids.len());
    for (i, cs) in kids.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(
            10 + i as u64,
            (i + 1) as u32,
            cs.clone(),
            None,
            false,
            cm,
            false,
        );
        slots.push(slot);
    }
    for &s in &slots {
        store.push_child(s);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
    });
    (root, slots)
}

fn layout_baseline_flat(
    store: &mut BaselineLayoutStore,
    grid_style: CompactStyle,
    kids: &[CompactStyle],
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut slots = Vec::with_capacity(kids.len());
    for (i, cs) in kids.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(
            10 + i as u64,
            (i + 1) as u32,
            cs.clone(),
            None,
            false,
            cm,
            false,
        );
        slots.push(slot);
    }
    for &s in &slots {
        store.push_child(s);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(
            crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size,
        )
    });
    (root, slots)
}

#[test]
fn uniform_fixed_tracks_match_baseline_bit_for_bit() {
    crate::register_css_grid_layout();
    let alignments = [
        (
            AlignContent::START,
            AlignContent::START,
            AlignItems::START,
            AlignItems::START,
        ),
        (
            AlignContent::CENTER,
            AlignContent::END,
            AlignItems::CENTER,
            AlignItems::END,
        ),
        (
            AlignContent::SPACE_BETWEEN,
            AlignContent::SPACE_EVENLY,
            AlignItems::END,
            AlignItems::CENTER,
        ),
    ];

    for (idx, &(jc, ac, ji, ai)) in alignments.iter().enumerate() {
        let grid_style = CompactStyle::from_style(Style {
            display: Display::Grid,
            size: Size {
                width: length(760.0),
                height: length(320.0),
            },
            padding: Rect {
                left: length(7.5),
                right: length(9.5),
                top: length(5.25),
                bottom: length(6.75),
            },
            border: Rect {
                left: length(1.0),
                right: length(2.0),
                top: length(1.5),
                bottom: length(2.5),
            },
            gap: Size {
                width: length(1.7),
                height: length(2.3),
            },
            justify_content: jc,
            align_content: ac,
            justify_items: ji,
            align_items: ai,
            grid_template_columns: vec![repeat(RepetitionCount::Count(9), vec![length(63.3)])],
            grid_template_rows: vec![repeat(RepetitionCount::Count(6), vec![length(27.7)])],
            ..Style::DEFAULT
        });
        // 39 items -> 4 full rows + 3-item partial last row + 1 empty explicit row.
        let kids: Vec<CompactStyle> = (0..39)
            .map(|i| {
                CompactStyle::from_style(Style {
                    size: Size {
                        width: length(50.0 + (i % 4) as f32 * 2.5),
                        height: length(20.0 + (i % 3) as f32 * 1.5),
                    },
                    padding: Rect {
                        left: length(2.0),
                        right: length(3.0),
                        top: length(1.0),
                        bottom: length(2.0),
                    },
                    border: Rect {
                        left: length(1.0),
                        right: length(1.0),
                        top: length(0.5),
                        bottom: length(0.5),
                    },
                    margin: Rect {
                        left: length((i % 2) as f32 * 1.5),
                        right: length(1.0),
                        top: length((i % 3) as f32 * 0.5),
                        bottom: length(0.5),
                    },
                    ..Style::DEFAULT
                })
            })
            .collect();
        let room = Size {
            width: AvailableSpace::Definite(760.0),
            height: AvailableSpace::Definite(320.0),
        };
        let mut comp = LayoutStore::new();
        let mut base = BaselineLayoutStore::new();
        reset_uniform_grid_hits();
        let (cr, ck) = layout_compact_flat(&mut comp, grid_style.clone(), &kids, room);
        assert!(
            uniform_grid_hits() > 0,
            "alignment case {idx} must hit uniform fixed-track grid fast path"
        );
        let (br, bk) = layout_baseline_flat(&mut base, grid_style, &kids, room);
        assert_box_bit_eq(
            comp.box_layout(cr),
            base.box_layout(br),
            &format!("align-{idx}-root"),
        );
        for i in 0..kids.len() {
            assert_box_bit_eq(
                comp.box_layout(ck[i]),
                base.box_layout(bk[i]),
                &format!("align-{idx}-cell-{i}"),
            );
        }
    }

    // Wide grid (> 128 columns) exercises the scratch fallback for column offsets.
    let wide_style = CompactStyle::from_style(Style {
        display: Display::Grid,
        size: Size {
            width: auto(),
            height: auto(),
        },
        gap: Size {
            width: length(1.3),
            height: length(1.9),
        },
        grid_template_columns: vec![repeat(RepetitionCount::Count(140), vec![length(12.3)])],
        grid_template_rows: vec![repeat(RepetitionCount::Count(2), vec![length(14.7)])],
        ..Style::DEFAULT
    });
    let wide_kids: Vec<CompactStyle> = (0..210)
        .map(|_| {
            let mut s = CompactStyle::rune_base(FlexDirection::Row);
            s.set_width(length(12.3));
            s.set_height(length(14.7));
            s
        })
        .collect();
    let wide_room = Size {
        width: AvailableSpace::Definite(4000.0),
        height: AvailableSpace::Definite(400.0),
    };
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    reset_uniform_grid_hits();
    let (cr, ck) = layout_compact_flat(&mut comp, wide_style.clone(), &wide_kids, wide_room);
    assert!(
        uniform_grid_hits() > 0,
        "140-col uniform grid must hit fast path"
    );
    let (br, bk) = layout_baseline_flat(&mut base, wide_style, &wide_kids, wide_room);
    assert_box_bit_eq(comp.box_layout(cr), base.box_layout(br), "wide-root");
    for i in 0..wide_kids.len() {
        assert_box_bit_eq(
            comp.box_layout(ck[i]),
            base.box_layout(bk[i]),
            &format!("wide-{i}"),
        );
    }
}

#[test]
fn uniform_auto_rows_virtual_grid_shape_matches_baseline_and_skips_clean_children() {
    crate::register_css_grid_layout();
    const COLS: usize = 50;
    let cell_count = 200usize;
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Column);
    grid_style.set_width(percent(1.0));
    grid_style.set_gap(2.0, 2.0);
    grid_style.set_grid_columns(&[(64.0, 0.0); COLS]);
    grid_style.set_pad_top(240.0);
    grid_style.set_pad_bottom(480.0);

    let make_cell = |pad_x: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(64.0));
        s.set_height(length(28.0));
        s.set_pad_left(pad_x);
        s.set_pad_right(pad_x);
        s
    };
    let mut leaf_style = CompactStyle::rune_base(FlexDirection::Row);
    leaf_style.set_width(length(40.0));
    leaf_style.set_height(length(14.0));

    let room = Size {
        width: AvailableSpace::Definite(3300.0),
        height: AvailableSpace::MaxContent,
    };

    let build_compact = |store: &mut LayoutStore, mutated: &[usize]| {
        store.begin_commit();
        let root_mark = store.begin_children();
        let mut cell_slots = Vec::with_capacity(cell_count);
        let mut leaf_slots = Vec::with_capacity(cell_count);
        for i in 0..cell_count {
            let lm = store.begin_children();
            let leaf_key = 10_000 + i as u64;
            let (lslot, ldirty) = store.sync_node(
                leaf_key,
                (1 + i * 2 + 1) as u32,
                leaf_style.clone(),
                None,
                false,
                lm,
                false,
            );
            let cm = store.begin_children();
            store.push_child(lslot);
            let pad = if mutated.contains(&i) { 6.0 } else { 4.0 };
            let (cslot, _) = store.sync_node(
                100 + i as u64,
                (1 + i * 2) as u32,
                make_cell(pad),
                None,
                false,
                cm,
                ldirty,
            );
            cell_slots.push(cslot);
            leaf_slots.push(lslot);
        }
        for &c in &cell_slots {
            store.push_child(c);
        }
        let (root, _) = store.sync_node(
            1,
            0,
            grid_style.clone(),
            None,
            false,
            root_mark,
            !mutated.is_empty(),
        );
        store.finish_flatten();
        store.compute_layout(root, room, |inputs, _, style| {
            crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
        });
        (root, cell_slots, leaf_slots)
    };

    let build_baseline = |store: &mut BaselineLayoutStore, mutated: &[usize]| {
        store.begin_commit();
        let root_mark = store.begin_children();
        let mut cell_slots = Vec::with_capacity(cell_count);
        let mut leaf_slots = Vec::with_capacity(cell_count);
        for i in 0..cell_count {
            let lm = store.begin_children();
            let leaf_key = 10_000 + i as u64;
            let (lslot, ldirty) = store.sync_node(
                leaf_key,
                (1 + i * 2 + 1) as u32,
                leaf_style.clone(),
                None,
                false,
                lm,
                false,
            );
            let cm = store.begin_children();
            store.push_child(lslot);
            let pad = if mutated.contains(&i) { 6.0 } else { 4.0 };
            let (cslot, _) = store.sync_node(
                100 + i as u64,
                (1 + i * 2) as u32,
                make_cell(pad),
                None,
                false,
                cm,
                ldirty,
            );
            cell_slots.push(cslot);
            leaf_slots.push(lslot);
        }
        for &c in &cell_slots {
            store.push_child(c);
        }
        let (root, _) = store.sync_node(
            1,
            0,
            grid_style.clone(),
            None,
            false,
            root_mark,
            !mutated.is_empty(),
        );
        store.finish_flatten();
        store.compute_layout(root, room, |inputs, _, style| {
            LayoutOutput::from_outer_size(
                crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size,
            )
        });
        (root, cell_slots, leaf_slots)
    };

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    // Cold layout: all cells computed; uniform auto-row fast path matches baseline 0-ULP.
    reset_uniform_grid_hits();
    let (cr0, cc0, cl0) = build_compact(&mut comp, &[]);
    assert!(
        uniform_grid_hits() > 0,
        "virtual grid shape must hit uniform fast path"
    );
    assert_eq!(
        uniform_grid_child_computes(),
        cell_count as u64,
        "cold layout must compute all {cell_count} cells"
    );
    assert_eq!(
        uniform_grid_cache_hits(),
        0,
        "cold layout must have 0 cache hits"
    );
    let (br0, bc0, bl0) = build_baseline(&mut base, &[]);
    assert_box_bit_eq(
        comp.box_layout(cr0),
        base.box_layout(br0),
        "vgrid-cold-root",
    );
    for i in 0..cell_count {
        assert_box_bit_eq(
            comp.box_layout(cc0[i]),
            base.box_layout(bc0[i]),
            &format!("vgrid-cold-cell-{i}"),
        );
        assert_box_bit_eq(
            comp.box_layout(cl0[i]),
            base.box_layout(bl0[i]),
            &format!("vgrid-cold-leaf-{i}"),
        );
    }

    // Warm layout mutating only 2 cells: O(dirty) incremental path validates & places only 2 cells.
    reset_uniform_grid_hits();
    let (cr1, cc1, cl1) = build_compact(&mut comp, &[3, 147]);
    assert!(
        uniform_grid_hits() > 0,
        "warm virtual grid must still hit uniform fast path"
    );
    assert_eq!(
        uniform_grid_incremental_hits(),
        1,
        "warm 2-cell mutation must hit O(dirty) incremental uniform grid path"
    );
    assert_eq!(
        uniform_grid_validated_children(),
        2,
        "only the 2 mutated cells must be validated"
    );
    assert_eq!(
        uniform_grid_cache_hits(),
        0,
        "198 untouched cells must be skipped without cache_get"
    );
    assert_eq!(
        uniform_grid_child_computes(),
        2,
        "only the 2 mutated cells must recurse compute_child_layout"
    );
    assert!(
        comp.last_computed_nodes() <= 10,
        "clean cached cells must not recurse compute_child_layout (computed={})",
        comp.last_computed_nodes()
    );
    let (br1, bc1, bl1) = build_baseline(&mut base, &[3, 147]);
    assert_box_bit_eq(
        comp.box_layout(cr1),
        base.box_layout(br1),
        "vgrid-warm-root",
    );
    for i in 0..cell_count {
        assert_box_bit_eq(
            comp.box_layout(cc1[i]),
            base.box_layout(bc1[i]),
            &format!("vgrid-warm-cell-{i}"),
        );
        assert_box_bit_eq(
            comp.box_layout(cl1[i]),
            base.box_layout(bl1[i]),
            &format!("vgrid-warm-leaf-{i}"),
        );
    }
}

#[test]
fn uniform_grid_fails_closed_on_non_uniform_and_exotic_cases() {
    crate::register_css_grid_layout();
    let base_cell = || {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(60.0));
        s.set_height(length(28.0));
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(400.0),
    };
    let fixed_grid = || Style {
        display: Display::Grid,
        size: Size {
            width: length(400.0),
            height: auto(),
        },
        gap: Size {
            width: length(4.0),
            height: length(4.0),
        },
        grid_template_columns: vec![length(60.0), length(60.0), length(60.0)],
        grid_template_rows: vec![length(28.0), length(28.0)],
        ..Style::DEFAULT
    };

    let cases: Vec<(&str, Style, Vec<CompactStyle>)> = vec![
        (
            "non-uniform-cols",
            Style {
                grid_template_columns: vec![length(60.0), length(80.0), length(60.0)],
                ..fixed_grid()
            },
            vec![base_cell(); 4],
        ),
        (
            "fr-cols",
            Style {
                grid_template_columns: vec![fr(1.0), fr(1.0)],
                ..fixed_grid()
            },
            vec![base_cell(); 4],
        ),
        (
            "span-2-item",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    grid_column: taffy::geometry::Line {
                        start: GridPlacement::Auto,
                        end: GridPlacement::Span(2),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
                base_cell(),
            ],
        ),
        (
            "explicit-placement",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    grid_column: Line {
                        start: line(2),
                        end: auto(),
                    },
                    grid_row: Line {
                        start: line(1),
                        end: auto(),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "auto-item-size",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    size: Size {
                        width: auto(),
                        height: length(28.0),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "negative-margin",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    margin: Rect {
                        left: length(-4.0),
                        right: length(0.0),
                        top: length(0.0),
                        bottom: length(0.0),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "display-none-item",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    display: Display::None,
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "position-absolute-item",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    position: taffy::style::Position::Absolute,
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "content-box-item",
            fixed_grid(),
            vec![
                CompactStyle::from_style(Style {
                    box_sizing: BoxSizing::ContentBox,
                    size: Size {
                        width: length(60.0),
                        height: length(28.0),
                    },
                    ..Style::DEFAULT
                }),
                base_cell(),
            ],
        ),
        (
            "auto-rows-mixed-heights",
            Style {
                grid_template_rows: vec![],
                ..fixed_grid()
            },
            vec![
                base_cell(),
                CompactStyle::from_style(Style {
                    size: Size {
                        width: length(60.0),
                        height: length(36.0),
                    },
                    ..Style::DEFAULT
                }),
            ],
        ),
        (
            "auto-rows-stretch-free-space",
            Style {
                size: Size {
                    width: length(400.0),
                    height: length(200.0),
                },
                align_content: AlignContent::STRETCH,
                grid_template_rows: vec![],
                ..fixed_grid()
            },
            vec![base_cell(); 4],
        ),
    ];

    for (name, style, kids) in cases {
        let cs = CompactStyle::from_style(style);
        let mut comp = LayoutStore::new();
        let mut base = BaselineLayoutStore::new();
        reset_uniform_grid_hits();
        let (cr, ck) = layout_compact_flat(&mut comp, cs.clone(), &kids, room);
        assert_eq!(
            uniform_grid_hits(),
            0,
            "{name} must fail closed off uniform fast path"
        );
        let (br, bk) = layout_baseline_flat(&mut base, cs, &kids, room);
        assert_box_bit_eq(
            comp.box_layout(cr),
            base.box_layout(br),
            &format!("{name}-root"),
        );
        for i in 0..kids.len() {
            assert_box_bit_eq(
                comp.box_layout(ck[i]),
                base.box_layout(bk[i]),
                &format!("{name}-{i}"),
            );
        }
    }
}

#[derive(Clone)]
struct BaselineChildSpec {
    overflow_y: taffy::style::Overflow,
    position: Position,
    inset_top: Option<f32>,
    inset_bottom: Option<f32>,
    baseline: Option<f32>,
}

impl BaselineChildSpec {
    const fn new(
        overflow_y: taffy::style::Overflow,
        position: Position,
        inset_top: Option<f32>,
        inset_bottom: Option<f32>,
        baseline: Option<f32>,
    ) -> Self {
        Self { overflow_y, position, inset_top, inset_bottom, baseline }
    }

    fn style(&self) -> CompactStyle {
        CompactStyle::from_style(Style {
            size: Size { width: length(60.0), height: length(20.0) },
            overflow: taffy::geometry::Point {
                x: taffy::style::Overflow::Visible,
                y: self.overflow_y,
            },
            position: self.position,
            inset: Rect {
                left: auto(),
                right: auto(),
                top: match self.inset_top { Some(v) => length(v), None => auto() },
                bottom: match self.inset_bottom { Some(v) => length(v), None => auto() },
            },
            ..Style::DEFAULT
        })
    }

    fn measure_hash(&self) -> u64 {
        self.baseline.map_or(1, |b| (u64::from(b.to_bits()) << 1) | 2)
    }
}

fn baseline_flex_and_leaf_styles() -> (CompactStyle, CompactStyle) {
    (
        CompactStyle::from_style(Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::BASELINE,
            size: Size { width: length(240.0), height: auto() },
            ..Style::DEFAULT
        }),
        CompactStyle::from_style(Style {
            size: Size { width: length(40.0), height: length(20.0) },
            ..Style::DEFAULT
        }),
    )
}

fn measure_baseline_leaf(
    inputs: taffy::tree::LayoutInput,
    ctx: Option<usize>,
    style: &CompactStyle,
    baselines: &[Option<f32>],
) -> LayoutOutput {
    let mut out = crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO);
    let b = match ctx {
        Some(1) => Some(12.0),
        Some(idx) if idx >= 10 => baselines.get(idx - 10).copied().flatten(),
        _ => None,
    };
    out.baselines = taffy::tree::Baselines::from_first(b);
    out
}

fn sync_flex_baseline_grid_compact(
    store: &mut LayoutStore,
    grid_style: CompactStyle,
    children: &[BaselineChildSpec],
    room: Size<AvailableSpace>,
) -> (SlotId, SlotId, SlotId, Vec<SlotId>) {
    let (flex_style, leaf_style) = baseline_flex_and_leaf_styles();
    store.begin_commit();
    let root_mark = store.begin_children();
    let leaf_mark = store.begin_children();
    let (leaf_slot, leaf_dirty) = store.sync_node(2, 1, leaf_style, Some(1), false, leaf_mark, false);
    let grid_mark = store.begin_children();
    let mut grid_kids = Vec::with_capacity(children.len());
    let mut grid_any_dirty = false;
    for (i, spec) in children.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, d) = store.sync_node(10 + i as u64, (10 + i) as u32, spec.style(), Some(spec.measure_hash()), false, cm, false);
        grid_any_dirty |= d;
        grid_kids.push(slot);
    }
    for &k in &grid_kids {
        store.push_child(k);
    }
    let (grid_slot, grid_dirty) = store.sync_node(3, 2, grid_style, None, false, grid_mark, grid_any_dirty);
    store.push_child(leaf_slot);
    store.push_child(grid_slot);
    let (root_slot, _) = store.sync_node(1, 0, flex_style, None, false, root_mark, leaf_dirty || grid_dirty);
    store.finish_flatten();
    let baselines: Vec<Option<f32>> = children.iter().map(|c| c.baseline).collect();
    store.compute_layout(root_slot, room, |i, ctx, st| measure_baseline_leaf(i, ctx, st, &baselines));
    (root_slot, leaf_slot, grid_slot, grid_kids)
}

fn layout_flex_baseline_grid_baseline_store(
    grid_style: CompactStyle,
    children: &[BaselineChildSpec],
    room: Size<AvailableSpace>,
) -> (BaselineLayoutStore, SlotId, SlotId, SlotId, Vec<SlotId>) {
    let mut store = BaselineLayoutStore::new();
    let (flex_style, leaf_style) = baseline_flex_and_leaf_styles();
    store.begin_commit();
    let root_mark = store.begin_children();
    let leaf_mark = store.begin_children();
    let (leaf_slot, _) = store.sync_node(2, 1, leaf_style, Some(1), false, leaf_mark, false);
    let grid_mark = store.begin_children();
    let mut grid_kids = Vec::with_capacity(children.len());
    for (i, spec) in children.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(10 + i as u64, (10 + i) as u32, spec.style(), Some(spec.measure_hash()), false, cm, false);
        grid_kids.push(slot);
    }
    for &k in &grid_kids {
        store.push_child(k);
    }
    let (grid_slot, _) = store.sync_node(3, 2, grid_style, None, false, grid_mark, false);
    store.push_child(leaf_slot);
    store.push_child(grid_slot);
    let (root_slot, _) = store.sync_node(1, 0, flex_style, None, false, root_mark, false);
    store.finish_flatten();
    let baselines: Vec<Option<f32>> = children.iter().map(|c| c.baseline).collect();
    store.compute_layout(root_slot, room, |i, ctx, st| measure_baseline_leaf(i, ctx, st, &baselines));
    (store, root_slot, leaf_slot, grid_slot, grid_kids)
}

fn baseline_store_propagates_grid_baselines() -> bool {
    let probe_grid = CompactStyle::from_style(Style {
        display: Display::Grid,
        grid_template_columns: vec![length(60.0)],
        grid_template_rows: vec![length(20.0)],
        ..Style::DEFAULT
    });
    let room = Size { width: AvailableSpace::Definite(240.0), height: AvailableSpace::Definite(120.0) };
    let child = BaselineChildSpec::new(taffy::style::Overflow::Visible, Position::Static, None, None, Some(12.0));
    let (base, _, leaf, _, _) = layout_flex_baseline_grid_baseline_store(probe_grid, &[child], room);
    base.box_layout(leaf).y.to_bits() == 0.0f32.to_bits()
}

#[test]
fn grid_baselines_match_taffy_0151_across_uniform_place_overflow_relative_and_contain() {
    use taffy::style::Overflow;
    crate::register_css_grid_layout();
    let base_supports_0151 = baseline_store_propagates_grid_baselines();
    let room = Size { width: AvailableSpace::Definite(240.0), height: AvailableSpace::Definite(160.0) };
    let make_grid = |uniform: bool, contain: Contain| {
        CompactStyle::from_style(Style {
            display: Display::Grid,
            padding: Rect { left: length(0.0), right: length(0.0), top: length(4.0), bottom: length(0.0) },
            grid_template_columns: if uniform { vec![length(60.0), length(60.0)] } else { vec![length(60.0), length(80.0)] },
            grid_template_rows: vec![length(20.0)],
            contain,
            ..Style::DEFAULT
        })
    };
    let sibling = BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(15.0));

    // (label, contain, child0, expected grid baseline, expected child0 y, taffy-0.15.0 agrees)
    let cases = [
        ("visible-normal", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(12.0)), Some(16.0f32), 4.0f32, false),
        ("visible-above-height", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(28.0)), Some(32.0), 4.0, false),
        ("visible-negative", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(-4.0)), Some(0.0), 4.0, false),
        ("visible-none", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, None), Some(24.0), 4.0, true),
        ("scroll-clamped-high", Contain::NONE, BaselineChildSpec::new(Overflow::Scroll, Position::Static, None, None, Some(28.0)), Some(24.0), 4.0, true),
        ("scroll-clamped-low", Contain::NONE, BaselineChildSpec::new(Overflow::Scroll, Position::Static, None, None, Some(-4.0)), Some(4.0), 4.0, false),
        ("relative-inset-top", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Relative, Some(10.0), None, Some(12.0)), Some(16.0), 14.0, false),
        ("relative-inset-bottom", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Relative, None, Some(6.0), Some(12.0)), Some(16.0), -2.0, false),
        ("contain-layout", Contain::LAYOUT, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(12.0)), None, 4.0, true),
    ];

    for uniform in [true, false] {
        let mode = if uniform { "uniform" } else { "place" };
        for (name, contain, c0, expected_b, expected_c0_y, agrees_0150) in &cases {
            let gs = make_grid(uniform, *contain);
            let kids = [c0.clone(), sibling.clone()];
            let mut comp = LayoutStore::new();
            reset_uniform_grid_hits();
            let (cr, cl, cg, ck) = sync_flex_baseline_grid_compact(&mut comp, gs.clone(), &kids, room);
            if uniform {
                assert!(uniform_grid_hits() >= 1, "{mode}/{name} must hit uniform fast path");
            } else {
                assert_eq!(uniform_grid_hits(), 0, "{mode}/{name} must use grid/place.rs");
            }
            assert_eq!(comp.first_baseline(cg).map(f32::to_bits), expected_b.map(f32::to_bits), "{mode}/{name} baseline");
            let eff_grid_b = expected_b.unwrap_or(24.0);
            let max_b = 12.0f32.max(eff_grid_b);
            assert_eq!(comp.box_layout(cl).y.to_bits(), (max_b - 12.0).to_bits(), "{mode}/{name} leaf.y");
            assert_eq!(comp.box_layout(cg).y.to_bits(), (max_b - eff_grid_b).to_bits(), "{mode}/{name} grid.y");
            assert_eq!(comp.box_layout(ck[0]).y.to_bits(), expected_c0_y.to_bits(), "{mode}/{name} child0.y");

            if base_supports_0151 || *agrees_0150 {
                let (base, br, bl, bg, bk) = layout_flex_baseline_grid_baseline_store(gs, &kids, room);
                assert_box_bit_eq(comp.box_layout(cr), base.box_layout(br), &format!("{mode}/{name}-root"));
                assert_box_bit_eq(comp.box_layout(cl), base.box_layout(bl), &format!("{mode}/{name}-leaf"));
                assert_box_bit_eq(comp.box_layout(cg), base.box_layout(bg), &format!("{mode}/{name}-grid"));
                for i in 0..kids.len() {
                    assert_box_bit_eq(comp.box_layout(ck[i]), base.box_layout(bk[i]), &format!("{mode}/{name}-k{i}"));
                }
            }
        }
    }

    // O(dirty) incremental mutations on order == 0 (baseline & relative inset) and order == 1.
    let uniform_gs = make_grid(true, Contain::NONE);
    let mut comp = LayoutStore::new();
    let mut kids = [
        BaselineChildSpec::new(Overflow::Visible, Position::Relative, Some(0.0), None, Some(12.0)),
        sibling,
    ];
    reset_uniform_grid_hits();
    let (_, cl, cg, ck) = sync_flex_baseline_grid_compact(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_hits() >= 1);
    assert_eq!(comp.first_baseline(cg).map(f32::to_bits), Some(16.0f32.to_bits()));

    // Step 1: mutate order == 0 baseline (12.0 -> 26.0) via O(dirty).
    kids[0].baseline = Some(26.0);
    reset_uniform_grid_hits();
    let (cr, _, _, _) = sync_flex_baseline_grid_compact(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 0 baseline mutation must hit O(dirty)");
    assert_eq!(comp.first_baseline(cg).map(f32::to_bits), Some(30.0f32.to_bits()));
    assert_eq!(comp.box_layout(cl).y.to_bits(), 18.0f32.to_bits());

    // Step 2: mutate order == 0 Position::Relative vertical inset (0.0 -> 10.0); baseline stays 30.0.
    kids[0].inset_top = Some(10.0);
    reset_uniform_grid_hits();
    let _ = sync_flex_baseline_grid_compact(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 0 inset mutation must hit O(dirty)");
    assert_eq!(comp.first_baseline(cg).map(f32::to_bits), Some(30.0f32.to_bits()));
    assert_eq!(comp.box_layout(ck[0]).y.to_bits(), 14.0f32.to_bits());
    assert_eq!(comp.box_layout(cl).y.to_bits(), 18.0f32.to_bits());

    // Step 3: mutate order == 1 baseline & inset; cached first_y/first_h (30.0) stays untouched.
    kids[1].position = Position::Relative;
    kids[1].inset_top = Some(8.0);
    kids[1].baseline = Some(4.0);
    reset_uniform_grid_hits();
    let _ = sync_flex_baseline_grid_compact(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 1 mutation must hit O(dirty)");
    assert_eq!(comp.first_baseline(cg).map(f32::to_bits), Some(30.0f32.to_bits()));
    assert_eq!(comp.box_layout(ck[1]).y.to_bits(), 12.0f32.to_bits());

    let mut cold = LayoutStore::new();
    let (cold_r, cold_l, cold_g, cold_k) = sync_flex_baseline_grid_compact(&mut cold, uniform_gs.clone(), &kids, room);
    assert_box_bit_eq(comp.box_layout(cr), cold.box_layout(cold_r), "odirty-cold-root");
    assert_box_bit_eq(comp.box_layout(cl), cold.box_layout(cold_l), "odirty-cold-leaf");
    assert_box_bit_eq(comp.box_layout(cg), cold.box_layout(cold_g), "odirty-cold-grid");
    assert_box_bit_eq(comp.box_layout(ck[0]), cold.box_layout(cold_k[0]), "odirty-cold-k0");
    assert_box_bit_eq(comp.box_layout(ck[1]), cold.box_layout(cold_k[1]), "odirty-cold-k1");
    assert_eq!(comp.first_baseline(cg).map(f32::to_bits), cold.first_baseline(cold_g).map(f32::to_bits));

    if base_supports_0151 {
        let (base, br, bl, bg, bk) = layout_flex_baseline_grid_baseline_store(uniform_gs, &kids, room);
        assert_box_bit_eq(comp.box_layout(cr), base.box_layout(br), "odirty-base-root");
        assert_box_bit_eq(comp.box_layout(cl), base.box_layout(bl), "odirty-base-leaf");
        assert_box_bit_eq(comp.box_layout(cg), base.box_layout(bg), "odirty-base-grid");
        assert_box_bit_eq(comp.box_layout(ck[0]), base.box_layout(bk[0]), "odirty-base-k0");
        assert_box_bit_eq(comp.box_layout(ck[1]), base.box_layout(bk[1]), "odirty-base-k1");
    }
}
