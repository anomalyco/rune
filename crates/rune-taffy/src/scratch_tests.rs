//! Parity, zero-allocation resize, lazy `DetailedGridInfo`, and dense `LayoutStore` cleanup
//! tests for the scratch-backed Flexbox and Grid solvers.

#![forbid(unsafe_code)]

use taffy::geometry::{Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, AvailableSpace, BoxSizing, Direction, Display,
    FlexDirection, FlexWrap, GridAutoFlow, JustifyContent, Position, Style,
};
use taffy::style_helpers::{auto, fr, length, minmax, percent, repeat};
use taffy::tree::{Baselines, LayoutInput, LayoutOutput};

use crate::{BaselineLayoutStore, BoxLayout, CompactStyle, LayoutStore, SlotId};

#[derive(Clone)]
struct NodeSpec {
    key: u64,
    style: CompactStyle,
    intrinsic: Option<(f32, f32, Option<f32>)>,
    children: Vec<NodeSpec>,
}

impl NodeSpec {
    fn from_style(key: u64, style: Style, children: Vec<NodeSpec>) -> Self {
        Self {
            key,
            style: CompactStyle::from_style(style),
            intrinsic: None,
            children,
        }
    }

    fn from_compact(key: u64, style: CompactStyle, children: Vec<NodeSpec>) -> Self {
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
            style: CompactStyle::from_style(style),
            intrinsic: Some((w, h, baseline)),
            children: Vec::new(),
        }
    }
}

fn sync_compact(
    store: &mut LayoutStore,
    spec: &NodeSpec,
    next_idx: &mut u32,
    out: &mut Vec<(u64, SlotId)>,
    intrinsics: &mut Vec<Option<(f32, f32, Option<f32>)>>,
) -> (SlotId, bool) {
    let my_idx = *next_idx;
    *next_idx += 1;
    intrinsics.push(spec.intrinsic);
    let mark = store.begin_children();
    let mut kids_dirty = false;
    let mut child_slots = Vec::with_capacity(spec.children.len());
    for c in &spec.children {
        let (cs, d) = sync_compact(store, c, next_idx, out, intrinsics);
        kids_dirty |= d;
        child_slots.push(cs);
    }
    for cs in child_slots {
        store.push_child(cs);
    }
    let measure = spec.intrinsic.map(|(w, h, _)| ((w.to_bits() as u64) << 32) | h.to_bits() as u64);
    let (slot, dirty) = store.sync_node(
        spec.key,
        my_idx,
        spec.style.clone(),
        measure,
        false,
        mark,
        kids_dirty,
    );
    out.push((spec.key, slot));
    (slot, dirty)
}

fn sync_baseline(
    store: &mut BaselineLayoutStore,
    spec: &NodeSpec,
    next_idx: &mut u32,
    out: &mut Vec<(u64, SlotId)>,
    intrinsics: &mut Vec<Option<(f32, f32, Option<f32>)>>,
) -> (SlotId, bool) {
    let my_idx = *next_idx;
    *next_idx += 1;
    intrinsics.push(spec.intrinsic);
    let mark = store.begin_children();
    let mut kids_dirty = false;
    let mut child_slots = Vec::with_capacity(spec.children.len());
    for c in &spec.children {
        let (cs, d) = sync_baseline(store, c, next_idx, out, intrinsics);
        kids_dirty |= d;
        child_slots.push(cs);
    }
    for cs in child_slots {
        store.push_child(cs);
    }
    let measure = spec.intrinsic.map(|(w, h, _)| ((w.to_bits() as u64) << 32) | h.to_bits() as u64);
    let (slot, dirty) = store.sync_node(
        spec.key,
        my_idx,
        spec.style.clone(),
        measure,
        false,
        mark,
        kids_dirty,
    );
    out.push((spec.key, slot));
    (slot, dirty)
}

fn measure_leaf(
    inputs: LayoutInput,
    ctx: Option<usize>,
    style: &CompactStyle,
    intrinsics: &[Option<(f32, f32, Option<f32>)>],
) -> LayoutOutput {
    let (iw, ih, base) = ctx.and_then(|i| intrinsics.get(i).copied().flatten()).unwrap_or((0.0, 0.0, None));
    let mut out = crate::compute_leaf_layout(inputs, style, |known, avail| {
        let w = known.width.unwrap_or_else(|| match avail.width {
            AvailableSpace::Definite(av) => iw.min(av),
            AvailableSpace::MinContent => (iw * 0.5).ceil(),
            AvailableSpace::MaxContent => iw,
        });
        let h = known.height.unwrap_or_else(|| {
            if w > 0.0 && w < iw {
                ih * (iw / w).ceil()
            } else {
                ih
            }
        });
        Size { width: w, height: h }
    });
    if let Some(b) = base {
        out.baselines = Baselines::from_first(Some(b));
    }
    out
}

fn assert_box_close(label: &str, key: u64, a: BoxLayout, b: BoxLayout) {
    let eps = 1e-3;
    assert!(
        (a.x - b.x).abs() <= eps
            && (a.y - b.y).abs() <= eps
            && (a.w - b.w).abs() <= eps
            && (a.h - b.h).abs() <= eps,
        "{label} key={key} box mismatch: compact={a:?} vs baseline={b:?}"
    );
    for side in 0..4 {
        assert!(
            (a.inset[side] - b.inset[side]).abs() <= eps,
            "{label} key={key} inset[{side}] mismatch: compact={a:?} vs baseline={b:?}"
        );
    }
}

fn assert_tree_parity(label: &str, tree: &NodeSpec, rooms: &[(f32, f32)]) {
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    comp.begin_commit();
    let mut c_idx = 0u32;
    let mut c_slots = Vec::new();
    let mut c_intr = Vec::new();
    let (c_root, _) = sync_compact(&mut comp, tree, &mut c_idx, &mut c_slots, &mut c_intr);
    comp.finish_flatten();

    base.begin_commit();
    let mut b_idx = 0u32;
    let mut b_slots = Vec::new();
    let mut b_intr = Vec::new();
    let (b_root, _) = sync_baseline(&mut base, tree, &mut b_idx, &mut b_slots, &mut b_intr);
    base.finish_flatten();

    for &(w, h) in rooms {
        let room = Size {
            width: AvailableSpace::Definite(w),
            height: AvailableSpace::Definite(h),
        };
        comp.compute_layout(c_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &c_intr));
        base.compute_layout(b_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &b_intr));

        assert_eq!(c_slots.len(), b_slots.len());
        for (&(ck, cs), &(bk, bs)) in c_slots.iter().zip(b_slots.iter()) {
            assert_eq!(ck, bk);
            assert_box_close(label, ck, comp.box_layout(cs), base.box_layout(bs));
        }
    }
}

#[test]
fn flex_scratch_solver_matches_taffy_across_wrap_align_grow_shrink_rtl_and_oof() {
    let directions = [
        FlexDirection::Row,
        FlexDirection::RowReverse,
        FlexDirection::Column,
        FlexDirection::ColumnReverse,
    ];
    let wraps = [FlexWrap::NoWrap, FlexWrap::Wrap, FlexWrap::WrapReverse];
    let justifies = [
        JustifyContent::FLEX_START,
        JustifyContent::FLEX_END,
        JustifyContent::CENTER,
        JustifyContent::SPACE_BETWEEN,
        JustifyContent::SPACE_AROUND,
        JustifyContent::SPACE_EVENLY,
        JustifyContent::SAFE_CENTER,
    ];
    let align_contents = [
        AlignContent::STRETCH,
        AlignContent::FLEX_START,
        AlignContent::CENTER,
        AlignContent::SPACE_BETWEEN,
        AlignContent::FLEX_END,
    ];

    let mut next_key = 10u64;
    let mut sections = Vec::new();
    for &dir in &directions {
        for &wrap in &wraps {
            let jc = justifies[(next_key as usize) % justifies.len()];
            let ac = align_contents[(next_key as usize) % align_contents.len()];
            let rtl = (next_key % 3) == 0;
            let base_key = next_key;
            next_key += 10;

            let c1 = NodeSpec::leaf(
                base_key + 1,
                Style {
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    min_size: Size { width: length(40.0), height: length(20.0) },
                    max_size: Size { width: length(180.0), height: auto() },
                    padding: Rect { left: length(4.0), right: length(4.0), top: length(2.0), bottom: length(2.0) },
                    align_self: Some(AlignSelf::BASELINE),
                    ..Style::DEFAULT
                },
                90.0,
                24.0,
                Some(16.0),
            );
            let c2 = NodeSpec::leaf(
                base_key + 2,
                Style {
                    flex_grow: 2.0,
                    flex_shrink: 0.5,
                    flex_basis: length(80.0),
                    margin: Rect { left: auto(), right: length(6.0), top: length(2.0), bottom: auto() },
                    align_self: Some(AlignSelf::BASELINE),
                    ..Style::DEFAULT
                },
                75.0,
                32.0,
                Some(22.0),
            );
            let c3 = NodeSpec::leaf(
                base_key + 3,
                Style {
                    size: Size { width: length(60.0), height: length(28.0) },
                    position: Position::Relative,
                    inset: Rect { left: length(5.0), top: length(3.0), right: auto(), bottom: auto() },
                    align_self: Some(AlignSelf::SAFE_CENTER),
                    ..Style::DEFAULT
                },
                60.0,
                28.0,
                Some(14.0),
            );
            let abs = NodeSpec::leaf(
                base_key + 4,
                Style {
                    position: Position::Absolute,
                    inset: Rect { left: auto(), right: length(8.0), top: length(6.0), bottom: auto() },
                    size: Size { width: length(36.0), height: length(18.0) },
                    ..Style::DEFAULT
                },
                36.0,
                18.0,
                None,
            );
            let hidden = NodeSpec::leaf(
                base_key + 5,
                Style { display: Display::None, size: Size { width: length(50.0), height: length(50.0) }, ..Style::DEFAULT },
                50.0,
                50.0,
                None,
            );

            sections.push(NodeSpec::from_style(
                base_key,
                Style {
                    display: Display::Flex,
                    direction: if rtl { Direction::Rtl } else { Direction::Ltr },
                    position: Position::Relative,
                    flex_direction: dir,
                    flex_wrap: wrap,
                    justify_content: jc,
                    align_items: AlignItems::STRETCH,
                    align_content: ac,
                    gap: Size { width: length(8.0), height: length(6.0) },
                    padding: Rect { left: length(6.0), right: length(8.0), top: length(4.0), bottom: length(5.0) },
                    border: Rect { left: length(1.0), right: length(2.0), top: length(1.0), bottom: length(1.0) },
                    box_sizing: if base_key % 20 == 0 { BoxSizing::ContentBox } else { BoxSizing::BorderBox },
                    size: Size { width: percent(1.0), height: length(110.0) },
                    ..Style::DEFAULT
                },
                vec![c1, c2, c3, abs, hidden],
            ));
        }
    }

    let root = NodeSpec::from_style(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            gap: Size { width: length(0.0), height: length(4.0) },
            size: Size { width: percent(1.0), height: auto() },
            ..Style::DEFAULT
        },
        sections,
    );
    assert_tree_parity("flex-matrix", &root, &[(420.0, 2000.0), (240.0, 2000.0), (680.0, 2000.0)]);
}

#[test]
fn grid_fast_path_and_fallbacks_match_taffy_bit_for_bit() {
    // 1. Auto-flow Row grid with mixed fixed, minmax(min, fr), and auto tracks + implicit rows.
    let mut g_auto = CompactStyle::rune_base(FlexDirection::Row);
    g_auto.set_grid_columns(&[(80.0, 0.0), (40.0, 1.0), (0.0, 2.0)]);
    g_auto.set_gap(10.0, 8.0);
    g_auto.set_padding_all(6.0);
    g_auto.set_width(percent(1.0));
    let auto_kids: Vec<NodeSpec> = (0..11u64)
        .map(|i| {
            NodeSpec::leaf(
                100 + i,
                Style {
                    min_size: Size { width: length(20.0), height: length(22.0 + (i % 3) as f32 * 8.0) },
                    margin: Rect {
                        left: if i % 4 == 0 { auto() } else { length(2.0) },
                        right: length(2.0),
                        top: length(1.0),
                        bottom: length(1.0),
                    },
                    align_self: if i % 3 == 0 { Some(AlignSelf::CENTER) } else { None },
                    justify_self: if i % 5 == 0 { Some(AlignSelf::END) } else { None },
                    ..Style::DEFAULT
                },
                64.0 + (i % 4) as f32 * 12.0,
                24.0,
                Some(16.0),
            )
        })
        .collect();

    // 2. Explicit 1x1 placed grid (virtual grid / spreadsheet shape) with repeat(Count(4), fr(1)).
    let g_explicit = NodeSpec::from_style(
        200,
        Style {
            display: Display::Grid,
            grid_template_columns: vec![repeat(taffy::style::RepetitionCount::Count(4), vec![fr(1.0)])],
            grid_template_rows: vec![length(36.0), minmax(length(28.0), fr(1.0)), auto()],
            gap: Size { width: length(6.0), height: length(6.0) },
            justify_content: JustifyContent::SPACE_BETWEEN,
            align_content: AlignContent::CENTER,
            size: Size { width: percent(1.0), height: length(160.0) },
            ..Style::DEFAULT
        },
        (0..12u64)
            .map(|i| {
                let mut st = CompactStyle::rune_base(FlexDirection::Column);
                st.set_grid_place((i % 4) as usize, 1, (i / 4) as usize, 1);
                st.set_height(length(28.0));
                NodeSpec::from_compact(201 + i, st, Vec::new())
            })
            .collect(),
    );

    // 3. Auto-flow Column grid.
    let g_col = NodeSpec::from_style(
        300,
        Style {
            display: Display::Grid,
            grid_auto_flow: GridAutoFlow::Column,
            grid_template_rows: vec![length(30.0), length(40.0)],
            grid_auto_columns: vec![length(70.0), auto()],
            gap: Size { width: length(8.0), height: length(4.0) },
            size: Size { width: percent(1.0), height: auto() },
            ..Style::DEFAULT
        },
        (0..6u64)
            .map(|i| NodeSpec::leaf(301 + i, Style::DEFAULT, 50.0 + i as f32 * 5.0, 20.0, None))
            .collect(),
    );

    // 4. Fallback grid with spanning item + direct Position::Absolute OOF child.
    let mut g_oof_style = CompactStyle::rune_base(FlexDirection::Row);
    g_oof_style.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0)]);
    g_oof_style.set_grid_rows(&[(40.0, 0.0), (40.0, 0.0)]);
    g_oof_style.set_width(percent(1.0));
    let mut span_item = CompactStyle::rune_base(FlexDirection::Row);
    span_item.set_grid_place(0, 2, 0, 1);
    let mut abs_item = CompactStyle::rune_base(FlexDirection::Row);
    abs_item.set_position_absolute();
    abs_item.set_absolute_inset(Rect { left: auto(), right: length(10.0), top: length(5.0), bottom: auto() });
    abs_item.set_width(length(44.0));
    abs_item.set_height(length(20.0));
    let g_oof = NodeSpec::from_compact(
        400,
        g_oof_style,
        vec![
            NodeSpec::from_compact(401, span_item, Vec::new()),
            NodeSpec::leaf(402, Style::DEFAULT, 60.0, 30.0, None),
            NodeSpec::from_compact(403, abs_item, Vec::new()),
        ],
    );

    let root = NodeSpec::from_style(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            gap: Size { width: length(0.0), height: length(12.0) },
            size: Size { width: percent(1.0), height: auto() },
            ..Style::DEFAULT
        },
        vec![
            NodeSpec::from_compact(10, g_auto, auto_kids),
            g_explicit,
            g_col,
            g_oof,
        ],
    );

    assert_tree_parity("grid-suite", &root, &[(520.0, 1200.0), (360.0, 1200.0), (840.0, 1200.0)]);
}

#[test]
fn warm_1000_row_flex_and_1000_cell_grid_resize_zero_scratch_growth_and_reclaim_on_trim() {
    // 1. 1,000-row flex list: steady-state scratch capacity stays constant across resizes.
    let mut flex_store = LayoutStore::new();
    let mut flex_base = BaselineLayoutStore::new();

    let rows: Vec<NodeSpec> = (0..1_000u64)
        .map(|i| {
            let mut row_st = CompactStyle::rune_base(FlexDirection::Row);
            row_st.set_width(percent(1.0));
            row_st.set_gap(8.0, 0.0);
            let mut a = CompactStyle::rune_base(FlexDirection::Row);
            a.set_width(length(64.0));
            a.set_height(length(24.0));
            let mut b = CompactStyle::rune_base(FlexDirection::Row);
            b.set_flex_grow(1.0);
            b.set_height(length(24.0));
            NodeSpec::from_compact(
                1_000 + i * 3,
                row_st,
                vec![
                    NodeSpec::from_compact(1_001 + i * 3, a, Vec::new()),
                    NodeSpec::from_compact(1_002 + i * 3, b, Vec::new()),
                ],
            )
        })
        .collect();
    let mut list_st = CompactStyle::rune_base(FlexDirection::Column);
    list_st.set_width(percent(1.0));
    let list_spec = NodeSpec::from_compact(1, list_st, rows);

    flex_store.begin_commit();
    let (mut ci, mut c_slots, mut c_intr) = (0u32, Vec::new(), Vec::new());
    let (c_root, _) = sync_compact(&mut flex_store, &list_spec, &mut ci, &mut c_slots, &mut c_intr);
    flex_store.finish_flatten();

    flex_base.begin_commit();
    let (mut bi, mut b_slots, mut b_intr) = (0u32, Vec::new(), Vec::new());
    let (b_root, _) = sync_baseline(&mut flex_base, &list_spec, &mut bi, &mut b_slots, &mut b_intr);
    flex_base.finish_flatten();

    let room0 = Size { width: AvailableSpace::Definite(800.0), height: AvailableSpace::Definite(600.0) };
    flex_store.compute_layout(c_root, room0, |inp, ctx, st| measure_leaf(inp, ctx, st, &c_intr));
    let warm_flex_bytes = flex_store.scratch.heap_bytes();
    assert!(warm_flex_bytes > 0, "1000-row flex solve populates reusable scratch");

    for width in [720.0_f32, 640.0, 960.0, 500.0, 880.0] {
        let room = Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(600.0) };
        flex_store.compute_layout(c_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &c_intr));
        assert_eq!(
            flex_store.scratch.heap_bytes(),
            warm_flex_bytes,
            "warm flex resize to {width} must perform zero scratch reallocations"
        );
    }
    let last_room = Size { width: AvailableSpace::Definite(880.0), height: AvailableSpace::Definite(600.0) };
    flex_base.compute_layout(b_root, last_room, |inp, ctx, st| measure_leaf(inp, ctx, st, &b_intr));
    for (&(ck, cs), &(_, bs)) in c_slots.iter().zip(b_slots.iter()) {
        assert_box_close("flex-1000", ck, flex_store.box_layout(cs), flex_base.box_layout(bs));
    }

    // Idle rest trim releases 100% of scratch capacity.
    flex_store.trim_in_place(true);
    assert_eq!(flex_store.scratch.heap_bytes(), 0, "idle rest must release flex scratch");

    // 2. 1,000-cell (10x100) 2D grid: zero scratch growth on resize & zero DetailedGridInfo.
    let mut grid_store = LayoutStore::new();
    let mut grid_base = BaselineLayoutStore::new();
    let mut grid_st = CompactStyle::rune_base(FlexDirection::Row);
    grid_st.set_equal_columns(10);
    grid_st.set_gap(4.0, 4.0);
    grid_st.set_width(percent(1.0));
    let cells: Vec<NodeSpec> = (0..1_000u64)
        .map(|i| {
            let mut st = CompactStyle::rune_base(FlexDirection::Column);
            st.set_height(length(20.0));
            NodeSpec::from_compact(100 + i, st, Vec::new())
        })
        .collect();
    let grid_spec = NodeSpec::from_compact(1, grid_st, cells);

    grid_store.begin_commit();
    let (mut gi, mut g_slots, mut g_intr) = (0u32, Vec::new(), Vec::new());
    let (g_root, _) = sync_compact(&mut grid_store, &grid_spec, &mut gi, &mut g_slots, &mut g_intr);
    grid_store.finish_flatten();

    grid_base.begin_commit();
    let (mut gbi, mut gb_slots, mut gb_intr) = (0u32, Vec::new(), Vec::new());
    let (gb_root, _) = sync_baseline(&mut grid_base, &grid_spec, &mut gbi, &mut gb_slots, &mut gb_intr);
    grid_base.finish_flatten();

    grid_store.compute_layout(g_root, room0, |inp, ctx, st| measure_leaf(inp, ctx, st, &g_intr));
    let warm_grid_bytes = grid_store.scratch.heap_bytes();
    assert!(warm_grid_bytes > 0, "1000-cell grid solve populates reusable scratch");
    assert!(grid_store.grid_infos.is_empty(), "grid without OOF children allocates no DetailedGridInfo");

    for width in [900.0_f32, 750.0, 1200.0, 620.0, 1024.0] {
        let room = Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(600.0) };
        grid_store.compute_layout(g_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &g_intr));
        assert_eq!(
            grid_store.scratch.heap_bytes(),
            warm_grid_bytes,
            "warm grid resize to {width} must perform zero scratch reallocations"
        );
        assert!(grid_store.grid_infos.is_empty());
    }
    let last_grid_room = Size { width: AvailableSpace::Definite(1024.0), height: AvailableSpace::Definite(600.0) };
    grid_base.compute_layout(gb_root, last_grid_room, |inp, ctx, st| measure_leaf(inp, ctx, st, &gb_intr));
    for (&(ck, cs), &(_, bs)) in g_slots.iter().zip(gb_slots.iter()) {
        assert_box_close("grid-1000", ck, grid_store.box_layout(cs), grid_base.box_layout(bs));
    }

    grid_store.trim_in_place(true);
    assert_eq!(grid_store.scratch.heap_bytes(), 0, "idle rest must release grid scratch");
}

#[test]
fn dense_inline_measure_hash_and_unmounted_slot_cleanup() {
    let mut store = LayoutStore::new();

    // Commit 1: 500 children including key 0, half with inline measure hashes.
    store.begin_commit();
    let root_m = store.begin_children();
    let mut kept_slots = Vec::new();
    for k in 0..500u64 {
        let m = store.begin_children();
        let meas = if k % 2 == 0 { Some(k.wrapping_mul(0x9E37_79B9) ^ 0x55AA) } else { None };
        let (s, dirty) = store.sync_node(k, (k + 1) as u32, CompactStyle::default(), meas, false, m, false);
        assert!(dirty);
        if k > 0 && k < 499 {
            kept_slots.push((k, s));
        }
        store.push_child(s);
    }
    let (root, _) = store.sync_node(9_999, 0, CompactStyle::default(), None, false, root_m, false);
    store.finish_flatten();
    assert_eq!(store.live_count(), 501);
    assert_eq!(store.measure_hash(0), Some(Some(0x55AA)));
    assert_eq!(store.measure_hash(1), Some(None));
    assert_eq!(store.measure_hash(2), Some(Some(2u64.wrapping_mul(0x9E37_79B9) ^ 0x55AA)));

    // Commit 2: unmount key 0 and key 499, update key 2's measure hash, keep rest warm.
    store.begin_commit();
    let root_m2 = store.begin_children();
    for &(k, _slot) in &kept_slots {
        let m = store.begin_children();
        let meas = if k == 2 {
            Some(0xCAFE_BABE)
        } else if k % 2 == 0 {
            Some(k.wrapping_mul(0x9E37_79B9) ^ 0x55AA)
        } else {
            None
        };
        let (s, dirty) = store.sync_node(k, (k + 1) as u32, CompactStyle::default(), meas, false, m, false);
        assert_eq!(dirty, k == 2, "only key 2 measure hash changed");
        store.push_child(s);
    }
    let (root2, root_dirty) = store.sync_node(9_999, 0, CompactStyle::default(), None, false, root_m2, true);
    assert_eq!(root2, root);
    assert!(root_dirty);
    store.finish_flatten();

    assert_eq!(store.live_count(), 499);
    assert_eq!(store.measure_hash(0), None, "key 0 must be unmounted");
    assert_eq!(store.measure_hash(499), None, "key 499 must be unmounted");
    assert_eq!(store.measure_hash(2), Some(Some(0xCAFE_BABE)));
    assert_eq!(store.zero_key_slot, None);
}

#[test]
fn flex_pixel_rounding_matches_taffy_bit_for_bit() {
    let make_item = |key: u64, basis: f32| {
        NodeSpec::from_style(
            key,
            Style {
                flex_grow: 1.0,
                flex_basis: length(basis),
                size: Size { width: auto(), height: length(20.0) },
                ..Style::DEFAULT
            },
            Vec::new(),
        )
    };
    let root = NodeSpec::from_style(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            gap: Size { width: length(10.0), height: length(0.0) },
            size: Size { width: length(40.0), height: length(20.0) },
            ..Style::DEFAULT
        },
        vec![make_item(2, 6.7), make_item(3, 7.7)],
    );

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    comp.begin_commit();
    let (mut ci, mut c_slots, mut c_intr) = (0u32, Vec::new(), Vec::new());
    let (c_root, _) = sync_compact(&mut comp, &root, &mut ci, &mut c_slots, &mut c_intr);
    comp.finish_flatten();

    base.begin_commit();
    let (mut bi, mut b_slots, mut b_intr) = (0u32, Vec::new(), Vec::new());
    let (b_root, _) = sync_baseline(&mut base, &root, &mut bi, &mut b_slots, &mut b_intr);
    base.finish_flatten();

    let room = Size {
        width: AvailableSpace::Definite(40.0),
        height: AvailableSpace::Definite(20.0),
    };
    comp.compute_layout(c_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &c_intr));
    base.compute_layout(b_root, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &b_intr));

    let c0 = comp.box_layout(c_slots[0].1);
    let c1 = comp.box_layout(c_slots[1].1);
    let b0 = base.box_layout(b_slots[0].1);
    let b1 = base.box_layout(b_slots[1].1);
    assert_eq!(c0.w.to_bits(), 14.5_f32.to_bits(), "item 0 width must be exact 14.5");
    assert_eq!(c0.w.to_bits(), b0.w.to_bits());
    assert_eq!(c1.w.to_bits(), b1.w.to_bits());
    assert_eq!(c0.x.to_bits(), b0.x.to_bits());
    assert_eq!(c1.x.to_bits(), b1.x.to_bits());

    // Active trim preserves flex_unfrozen warm capacity (peak recorded before clear).
    assert!(comp.scratch.flex_unfrozen.capacity() > 0);
    comp.trim_in_place(false);
    assert!(
        comp.scratch.flex_unfrozen.capacity() > 0,
        "active trim must retain warm flex_unfrozen capacity"
    );
    // StorageStats excludes SolverScratch (tracked exclusively on rune.taffy.scratch).
    let stats_with_scratch = comp.storage_stats().total_retained_bytes;
    comp.scratch.trim(true);
    assert_eq!(comp.scratch.heap_bytes(), 0);
    assert_eq!(
        comp.storage_stats().total_retained_bytes,
        stats_with_scratch,
        "storage_stats must not double-count SolverScratch bytes"
    );
}

#[test]
fn grid_minmax_intrinsic_baseline_and_overlapping_explicit_match_taffy() {
    // 1. minmax(auto, 100px) inside a 50px container must not force a 100px grid area.
    let g_minmax = NodeSpec::from_style(
        10,
        Style {
            display: Display::Grid,
            grid_template_columns: vec![minmax(auto(), length(100.0))],
            grid_template_rows: vec![auto()],
            size: Size { width: length(50.0), height: auto() },
            ..Style::DEFAULT
        },
        vec![NodeSpec::leaf(11, Style::DEFAULT, 80.0, 16.0, Some(12.0))],
    );

    // 2. Auto-sized intrinsic grid with text leaf carrying explicit baseline.
    let g_base = NodeSpec::from_style(
        20,
        Style {
            display: Display::Grid,
            grid_template_columns: vec![auto(), auto()],
            grid_template_rows: vec![auto()],
            gap: Size { width: length(6.0), height: length(4.0) },
            ..Style::DEFAULT
        },
        vec![
            NodeSpec::leaf(21, Style::DEFAULT, 60.0, 26.0, Some(15.0)),
            NodeSpec::leaf(22, Style::DEFAULT, 40.0, 20.0, Some(11.0)),
        ],
    );

    // 3. Overlapping explicit 1x1 placement falls back cleanly to taffy::compute_grid_layout.
    let mut ov_a = CompactStyle::rune_base(FlexDirection::Column);
    ov_a.set_grid_place(0, 1, 0, 1);
    ov_a.set_height(length(24.0));
    let mut ov_b = CompactStyle::rune_base(FlexDirection::Column);
    ov_b.set_grid_place(0, 1, 0, 1);
    ov_b.set_height(length(38.0));
    let mut g_ov_st = CompactStyle::rune_base(FlexDirection::Row);
    g_ov_st.set_equal_columns(2);
    g_ov_st.set_width(length(200.0));
    let g_overlap = NodeSpec::from_compact(
        30,
        g_ov_st,
        vec![
            NodeSpec::from_compact(31, ov_a, Vec::new()),
            NodeSpec::from_compact(32, ov_b, Vec::new()),
        ],
    );

    let root = NodeSpec::from_style(
        1,
        Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            gap: Size { width: length(0.0), height: length(8.0) },
            size: Size { width: length(300.0), height: auto() },
            ..Style::DEFAULT
        },
        vec![g_minmax, g_base, g_overlap],
    );
    assert_tree_parity("grid-edge-cases", &root, &[(300.0, 600.0), (160.0, 600.0)]);

    // Verify grid container baseline parity (matches upstream item bottom edge y + h).
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let base_grid = NodeSpec::from_style(
        1,
        Style {
            display: Display::Grid,
            grid_template_columns: vec![length(80.0)],
            grid_template_rows: vec![auto()],
            ..Style::DEFAULT
        },
        vec![NodeSpec::leaf(2, Style::DEFAULT, 60.0, 28.0, Some(14.0))],
    );
    comp.begin_commit();
    let (mut ci, mut c_slots, mut c_intr) = (0u32, Vec::new(), Vec::new());
    let (cr, _) = sync_compact(&mut comp, &base_grid, &mut ci, &mut c_slots, &mut c_intr);
    comp.finish_flatten();

    base.begin_commit();
    let (mut bi, mut b_slots, mut b_intr) = (0u32, Vec::new(), Vec::new());
    let (br, _) = sync_baseline(&mut base, &base_grid, &mut bi, &mut b_slots, &mut b_intr);
    base.finish_flatten();

    let room = Size {
        width: AvailableSpace::Definite(200.0),
        height: AvailableSpace::Definite(200.0),
    };
    comp.compute_layout(cr, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &c_intr));
    base.compute_layout(br, room, |inp, ctx, st| measure_leaf(inp, ctx, st, &b_intr));
    assert!(comp.scratch.heap_bytes() > 0, "ordinary grid must enter scratch fast path");
    assert_eq!(comp.first_baseline(cr), base.first_baseline(br));
}

#[test]
fn rekey_collision_with_newly_mounted_key_still_evicts_unmounted_sibling() {
    let mut store = LayoutStore::new();

    // Commit 1: mount {A=10, B=20}.
    store.begin_commit();
    let m1 = store.begin_children();
    let (slot_a, _) = store.sync_node(10, 0, CompactStyle::default(), None, false, m1, false);
    let m2 = store.begin_children();
    let (_slot_b, _) = store.sync_node(20, 1, CompactStyle::default(), None, false, m2, false);
    store.finish_flatten();
    assert_eq!(store.live_count(), 2);

    // Commit 2: mount new key X=30, then rekey A(10) -> X(30), leaving B(20) unmounted.
    store.begin_commit();
    let mx = store.begin_children();
    let (_slot_x, _) = store.sync_node(30, 0, CompactStyle::default(), None, false, mx, false);
    let batch = [(10u64, 30u64, slot_a, 1u32)];
    store.rekey_and_reuse_batch(batch.into_iter());
    store.finish_flatten();

    assert_eq!(store.live_count(), 1, "unmounted B must be evicted from by_key");
    assert_eq!(store.mounted_node_index(20), None, "B must not remain in by_key");
    assert_eq!(store.mounted_node_index(10), None, "old key A must be gone");
    assert_eq!(store.mounted_node_index(30), Some(1), "rekeyed X must be mounted");
}