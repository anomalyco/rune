#![forbid(unsafe_code)]

use taffy::geometry::Point;
use taffy::style::Overflow;
use taffy::tree::{Baselines, LayoutInput, LayoutOutput};

use crate::LayoutStore;
use crate::prelude::*;

use super::{
    reset_uniform_grid_hits, uniform_grid_hits, uniform_grid_incremental_hits,
    uniform_grid_validated_children,
};

#[derive(Clone)]
struct BaselineChildSpec {
    overflow_y: Overflow,
    position: Position,
    inset_top: Option<f32>,
    inset_bottom: Option<f32>,
    baseline: Option<f32>,
}

impl BaselineChildSpec {
    const fn new(
        overflow_y: Overflow,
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
            overflow: Point { x: Overflow::Visible, y: self.overflow_y },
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

struct RowSlots {
    root: SlotId,
    leaf: SlotId,
    grid: SlotId,
    kids: Vec<SlotId>,
}

fn assert_box_bit_eq(a: BoxLayout, b: BoxLayout, label: &str) {
    assert_eq!(a.x.to_bits(), b.x.to_bits(), "{label}.x ({} vs {})", a.x, b.x);
    assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}.y ({} vs {})", a.y, b.y);
    assert_eq!(a.w.to_bits(), b.w.to_bits(), "{label}.w ({} vs {})", a.w, b.w);
    assert_eq!(a.h.to_bits(), b.h.to_bits(), "{label}.h ({} vs {})", a.h, b.h);
    assert_eq!(
        a.inset.map(f32::to_bits),
        b.inset.map(f32::to_bits),
        "{label}.inset ({:?} vs {:?})",
        a.inset,
        b.inset
    );
}

fn measure_baseline_leaf(
    inputs: LayoutInput,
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
    out.baselines = Baselines::from_first(b);
    out
}

fn sync_flex_baseline_grid(
    store: &mut LayoutStore,
    grid_style: CompactStyle,
    children: &[BaselineChildSpec],
    room: Size<AvailableSpace>,
) -> RowSlots {
    let flex_style = CompactStyle::from_style(Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::BASELINE,
        size: Size { width: length(240.0), height: auto() },
        ..Style::DEFAULT
    });
    let leaf_style = CompactStyle::from_style(Style {
        size: Size { width: length(40.0), height: length(20.0) },
        ..Style::DEFAULT
    });
    store.begin_commit();
    let root_mark = store.begin_children();
    let leaf_mark = store.begin_children();
    let (leaf, leaf_dirty) = store.sync_node(2, 1, leaf_style, Some(1), false, leaf_mark, false);

    let grid_mark = store.begin_children();
    let mut kids = Vec::with_capacity(children.len());
    let mut grid_any_dirty = false;
    for (i, spec) in children.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, d) = store.sync_node(
            10 + i as u64,
            (10 + i) as u32,
            spec.style(),
            Some(spec.measure_hash()),
            false,
            cm,
            false,
        );
        grid_any_dirty |= d;
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (grid, grid_dirty) = store.sync_node(3, 2, grid_style, None, false, grid_mark, grid_any_dirty);
    store.push_child(leaf);
    store.push_child(grid);
    let (root, _) = store.sync_node(1, 0, flex_style, None, false, root_mark, leaf_dirty || grid_dirty);
    store.finish_flatten();

    let baselines: Vec<Option<f32>> = children.iter().map(|c| c.baseline).collect();
    store.compute_layout(root, room, |i, ctx, st| measure_baseline_leaf(i, ctx, st, &baselines));
    RowSlots { root, leaf, grid, kids }
}

fn make_baseline_grid_style(uniform: bool, contain: Contain) -> CompactStyle {
    CompactStyle::from_style(Style {
        display: Display::Grid,
        padding: Rect { left: length(0.0), right: length(0.0), top: length(4.0), bottom: length(0.0) },
        grid_template_columns: if uniform {
            vec![length(60.0), length(60.0)]
        } else {
            vec![length(60.0), length(80.0)]
        },
        grid_template_rows: vec![length(20.0)],
        contain,
        ..Style::DEFAULT
    })
}

fn assert_expected_row_geometry(
    store: &LayoutStore,
    slots: &RowSlots,
    expected_grid_baseline: Option<f32>,
    expected_child_y: [f32; 2],
    label: &str,
) {
    assert_eq!(
        store.first_baseline(slots.grid).map(f32::to_bits),
        expected_grid_baseline.map(f32::to_bits),
        "{label}: grid first_baseline"
    );
    let eff_grid_b = expected_grid_baseline.unwrap_or(24.0);
    let max_b = 12.0f32.max(eff_grid_b);
    let expected_leaf_y = max_b - 12.0;
    let expected_grid_y = max_b - eff_grid_b;
    let expected_root_h = (expected_leaf_y + 20.0).max(expected_grid_y + 24.0);

    assert_eq!(store.first_baseline(slots.root).map(f32::to_bits), Some(max_b.to_bits()), "{label}: root baseline");
    assert_eq!(store.box_layout(slots.root).h.to_bits(), expected_root_h.to_bits(), "{label}: root.h");
    assert_eq!(store.box_layout(slots.leaf).y.to_bits(), expected_leaf_y.to_bits(), "{label}: leaf.y");
    assert_eq!(store.box_layout(slots.grid).x.to_bits(), 40.0f32.to_bits(), "{label}: grid.x");
    assert_eq!(store.box_layout(slots.grid).y.to_bits(), expected_grid_y.to_bits(), "{label}: grid.y");
    assert_eq!(store.box_layout(slots.grid).h.to_bits(), 24.0f32.to_bits(), "{label}: grid.h");
    assert_eq!(store.box_layout(slots.kids[0]).x.to_bits(), 0.0f32.to_bits(), "{label}: child0.x");
    assert_eq!(store.box_layout(slots.kids[0]).y.to_bits(), expected_child_y[0].to_bits(), "{label}: child0.y");
    assert_eq!(store.box_layout(slots.kids[1]).x.to_bits(), 60.0f32.to_bits(), "{label}: child1.x");
    assert_eq!(store.box_layout(slots.kids[1]).y.to_bits(), expected_child_y[1].to_bits(), "{label}: child1.y");
}

#[test]
fn grid_baselines_match_css_across_uniform_and_place_paths() {
    crate::register_css_grid_layout();
    let room = Size { width: AvailableSpace::Definite(240.0), height: AvailableSpace::Definite(160.0) };
    let sibling = BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(15.0));

    // (label, contain, child0, expected grid baseline = y_without_rel + offset, expected child0.y)
    let cases = [
        ("visible-normal", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(12.0)), Some(16.0f32), 4.0f32),
        ("visible-above-height", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(28.0)), Some(32.0), 4.0),
        ("visible-negative", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(-4.0)), Some(0.0), 4.0),
        ("visible-none", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, None), Some(24.0), 4.0),
        ("scroll-clamped-high", Contain::NONE, BaselineChildSpec::new(Overflow::Scroll, Position::Static, None, None, Some(28.0)), Some(24.0), 4.0),
        ("scroll-clamped-low", Contain::NONE, BaselineChildSpec::new(Overflow::Scroll, Position::Static, None, None, Some(-4.0)), Some(4.0), 4.0),
        ("relative-inset-top", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Relative, Some(10.0), None, Some(12.0)), Some(16.0), 14.0),
        ("relative-inset-bottom", Contain::NONE, BaselineChildSpec::new(Overflow::Visible, Position::Relative, None, Some(6.0), Some(12.0)), Some(16.0), -2.0),
        ("contain-layout", Contain::LAYOUT, BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(12.0)), None, 4.0),
    ];

    let seed_c0 = BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(10.0));

    for (name, contain, c0, expected_b, expected_c0_y) in &cases {
        let kids = [c0.clone(), sibling.clone()];
        let uniform_style = make_baseline_grid_style(true, *contain);

        let mut uniform = LayoutStore::new();
        reset_uniform_grid_hits();
        let u = sync_flex_baseline_grid(&mut uniform, uniform_style.clone(), &kids, room);
        assert!(uniform_grid_hits() >= 1, "uniform/{name} must hit uniform fast path");
        assert_expected_row_geometry(&uniform, &u, *expected_b, [*expected_c0_y, 4.0], &format!("uniform/{name}"));

        // Warm uniform solve followed by an O(dirty) child-0 mutation into this exact case.
        let mut inc = LayoutStore::new();
        let seed_kids = [seed_c0.clone(), sibling.clone()];
        reset_uniform_grid_hits();
        let _ = sync_flex_baseline_grid(&mut inc, uniform_style.clone(), &seed_kids, room);
        assert!(uniform_grid_hits() >= 1, "odirty-seed/{name} must warm uniform cache");
        reset_uniform_grid_hits();
        let i = sync_flex_baseline_grid(&mut inc, uniform_style, &kids, room);
        assert!(uniform_grid_incremental_hits() >= 1, "odirty/{name} must hit O(dirty) path");
        assert_eq!(
            uniform_grid_validated_children(),
            uniform_grid_incremental_hits(),
            "odirty/{name} must validate only the 1 dirty child without falling back to full solve"
        );
        assert_expected_row_geometry(&inc, &i, *expected_b, [*expected_c0_y, 4.0], &format!("odirty/{name}"));
        assert_box_bit_eq(inc.box_layout(i.root), uniform.box_layout(u.root), &format!("odirty-vs-full/{name}-root"));
        assert_box_bit_eq(inc.box_layout(i.leaf), uniform.box_layout(u.leaf), &format!("odirty-vs-full/{name}-leaf"));
        assert_box_bit_eq(inc.box_layout(i.grid), uniform.box_layout(u.grid), &format!("odirty-vs-full/{name}-grid"));
        assert_box_bit_eq(inc.box_layout(i.kids[0]), uniform.box_layout(u.kids[0]), &format!("odirty-vs-full/{name}-k0"));
        assert_box_bit_eq(inc.box_layout(i.kids[1]), uniform.box_layout(u.kids[1]), &format!("odirty-vs-full/{name}-k1"));

        let mut place = LayoutStore::new();
        reset_uniform_grid_hits();
        let p = sync_flex_baseline_grid(&mut place, make_baseline_grid_style(false, *contain), &kids, room);
        assert_eq!(uniform_grid_hits(), 0, "place/{name} must execute grid/place.rs");
        assert!(place.scratch.heap_bytes() > 0, "place/{name} must enter scratch grid path");
        assert_expected_row_geometry(&place, &p, *expected_b, [*expected_c0_y, 4.0], &format!("place/{name}"));

        // Unconditional 0-ULP vertical and baseline parity between uniform and grid/place.rs.
        assert_eq!(uniform.first_baseline(u.grid).map(f32::to_bits), place.first_baseline(p.grid).map(f32::to_bits), "{name}: uniform vs place baseline");
        assert_eq!(uniform.first_baseline(u.root).map(f32::to_bits), place.first_baseline(p.root).map(f32::to_bits), "{name}: uniform vs place root baseline");
        assert_box_bit_eq(uniform.box_layout(u.leaf), place.box_layout(p.leaf), &format!("{name}: uniform vs place leaf"));
        assert_eq!(uniform.box_layout(u.grid).y.to_bits(), place.box_layout(p.grid).y.to_bits(), "{name}: uniform vs place grid.y");
        assert_eq!(uniform.box_layout(u.kids[0]).y.to_bits(), place.box_layout(p.kids[0]).y.to_bits(), "{name}: uniform vs place child0.y");
        assert_eq!(uniform.box_layout(u.kids[1]).y.to_bits(), place.box_layout(p.kids[1]).y.to_bits(), "{name}: uniform vs place child1.y");
    }
}

#[test]
fn grid_baselines_stay_exact_across_odirty_order0_and_order1_mutations() {
    crate::register_css_grid_layout();
    let room = Size { width: AvailableSpace::Definite(240.0), height: AvailableSpace::Definite(160.0) };
    let uniform_gs = make_baseline_grid_style(true, Contain::NONE);
    let place_gs = make_baseline_grid_style(false, Contain::NONE);

    let mut comp = LayoutStore::new();
    let mut kids = [
        BaselineChildSpec::new(Overflow::Visible, Position::Relative, Some(0.0), None, Some(12.0)),
        BaselineChildSpec::new(Overflow::Visible, Position::Static, None, None, Some(15.0)),
    ];

    // Initial full uniform solve.
    reset_uniform_grid_hits();
    let c = sync_flex_baseline_grid(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_hits() >= 1);
    assert_expected_row_geometry(&comp, &c, Some(16.0), [4.0, 4.0], "odirty-init");

    // Step 1: mutate order == 0 baseline (12.0 -> 26.0) via O(dirty).
    kids[0].baseline = Some(26.0);
    reset_uniform_grid_hits();
    let _ = sync_flex_baseline_grid(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 0 baseline mutation must hit O(dirty)");
    assert_expected_row_geometry(&comp, &c, Some(30.0), [4.0, 4.0], "odirty-order0-baseline");

    // Step 2: mutate order == 0 Position::Relative vertical inset (0.0 -> 10.0); baseline stays 30.0.
    kids[0].inset_top = Some(10.0);
    reset_uniform_grid_hits();
    let _ = sync_flex_baseline_grid(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 0 inset mutation must hit O(dirty)");
    assert_expected_row_geometry(&comp, &c, Some(30.0), [14.0, 4.0], "odirty-order0-inset");

    // Step 3: mutate order == 1 baseline & relative inset; cached first_y/first_h (30.0) stays untouched.
    kids[1].position = Position::Relative;
    kids[1].inset_top = Some(8.0);
    kids[1].baseline = Some(4.0);
    reset_uniform_grid_hits();
    let _ = sync_flex_baseline_grid(&mut comp, uniform_gs.clone(), &kids, room);
    assert!(uniform_grid_incremental_hits() >= 1, "order 1 mutation must hit O(dirty)");
    assert_expected_row_geometry(&comp, &c, Some(30.0), [14.0, 12.0], "odirty-order1-mutate");

    // Unconditional 0-ULP parity against a fresh cold uniform solve and a grid/place.rs solve.
    let mut cold = LayoutStore::new();
    let cold_s = sync_flex_baseline_grid(&mut cold, uniform_gs, &kids, room);
    assert_box_bit_eq(comp.box_layout(c.root), cold.box_layout(cold_s.root), "odirty-vs-cold-root");
    assert_box_bit_eq(comp.box_layout(c.leaf), cold.box_layout(cold_s.leaf), "odirty-vs-cold-leaf");
    assert_box_bit_eq(comp.box_layout(c.grid), cold.box_layout(cold_s.grid), "odirty-vs-cold-grid");
    assert_box_bit_eq(comp.box_layout(c.kids[0]), cold.box_layout(cold_s.kids[0]), "odirty-vs-cold-k0");
    assert_box_bit_eq(comp.box_layout(c.kids[1]), cold.box_layout(cold_s.kids[1]), "odirty-vs-cold-k1");
    assert_eq!(comp.first_baseline(c.grid).map(f32::to_bits), cold.first_baseline(cold_s.grid).map(f32::to_bits));

    let mut place = LayoutStore::new();
    reset_uniform_grid_hits();
    let p = sync_flex_baseline_grid(&mut place, place_gs, &kids, room);
    assert_eq!(uniform_grid_hits(), 0);
    assert_expected_row_geometry(&place, &p, Some(30.0), [14.0, 12.0], "odirty-vs-place");
    assert_box_bit_eq(comp.box_layout(c.leaf), place.box_layout(p.leaf), "odirty-vs-place-leaf");
    assert_eq!(comp.first_baseline(c.grid).map(f32::to_bits), place.first_baseline(p.grid).map(f32::to_bits));
}
