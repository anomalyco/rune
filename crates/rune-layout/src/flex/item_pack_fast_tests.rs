//! Unit and end-to-end parity tests for packed `FlexItem` storage (`OptF32`, `OptSize`, `flags`,
//! cached `flex_basis_style`) and redundant `resolve_flex_child_sizing` elimination.

use core::mem::{align_of, size_of};

use crate::compute_leaf_layout;
use crate::prelude::*;
use crate::scratch::{FlexItem, OptF32, OptSize, SizeAxisExt};
use crate::types::OofCandidates;

const _: () = assert!(size_of::<OptF32>() == 4);
const _: () = assert!(align_of::<OptF32>() == 4);
const _: () = assert!(size_of::<OptSize>() == 8);
const _: () = assert!(align_of::<OptSize>() == 4);

fn set_pad(s: &mut LayoutStyle, l: f32, r: f32, t: f32, b: f32) {
    s.set_pad_left(l);
    s.set_pad_right(r);
    s.set_pad_top(t);
    s.set_pad_bottom(b);
}

fn add_leaf(st: &mut LayoutStore, key: u64, idx: u32, style: LayoutStyle, meas: Option<u64>) -> SlotId {
    let m = st.begin_children();
    st.sync_node(key, idx, style, meas, false, m, false).0
}

fn add_node(st: &mut LayoutStore, key: u64, idx: u32, style: LayoutStyle, kids: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, style, None, false, m, false).0
}

fn run_flex(
    root_style: LayoutStyle,
    children: &[LayoutStyle],
    avail: Size<AvailableSpace>,
) -> (BoxLayout, Vec<BoxLayout>) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let slots: Vec<SlotId> = children
        .iter()
        .enumerate()
        .map(|(i, s)| add_leaf(&mut st, (i + 2) as u64, (i + 1) as u32, s.clone(), None))
        .collect();
    let root = add_node(&mut st, 1, 0, root_style, &slots);
    st.finish_flatten();
    st.compute_layout(root, avail, |inp, _, s| compute_leaf_layout(inp, s, |_, _| Size::ZERO));
    assert!(
        st.scratch.flex_items.capacity() >= children.len(),
        "expected general FlexItem solver (cap={}, children={})",
        st.scratch.flex_items.capacity(),
        children.len(),
    );
    (st.box_layout(root), slots.into_iter().map(|id| st.box_layout(id)).collect())
}

fn assert_box_bits(b: BoxLayout, x: f32, y: f32, w: f32, h: f32, label: &str) {
    assert_eq!(b.x.to_bits(), x.to_bits(), "{label}.x: got {}, expected {x}", b.x);
    assert_eq!(b.y.to_bits(), y.to_bits(), "{label}.y: got {}, expected {y}", b.y);
    assert_eq!(b.w.to_bits(), w.to_bits(), "{label}.w: got {}, expected {w}", b.w);
    assert_eq!(b.h.to_bits(), h.to_bits(), "{label}.h: got {}, expected {h}", b.h);
}

fn dummy_item() -> FlexItem {
    FlexItem {
        node: NodeId::new(1),
        order: 0,
        css_order: 0,
        size: OptSize::from_option(Size::NONE),
        size_style: Size::new(Dimension::AUTO, Dimension::AUTO),
        flex_basis_style: Dimension::AUTO,
        min_size: OptSize::from_option(Size::NONE),
        max_size: OptSize::from_option(Size::NONE),
        aspect_ratio: OptF32::NONE,
        align_self: AlignSelf::STRETCH,
        overflow: Point { x: Overflow::Visible, y: Overflow::Visible },
        contain: Contain::NONE,
        flags: 0,
        scrollbar_width: 0.0,
        flex_shrink: 1.0,
        flex_grow: 0.0,
        resolved_minimum_main_size: 0.0,
        relative_inset: Size::ZERO,
        margin: Rect::ZERO,
        padding: Rect::ZERO,
        border: Rect::ZERO,
        flex_basis: 0.0,
        inner_flex_basis: 0.0,
        violation: 0.0,
        content_flex_fraction: 0.0,
        hypothetical_inner_size: Size::ZERO,
        hypothetical_outer_size: Size::ZERO,
        target_size: Size::ZERO,
        outer_target_size: Size::ZERO,
        baseline: 0.0,
        offset_main: 0.0,
        offset_cross: 0.0,
        oof_candidates: OofCandidates::NONE,
    }
}

#[test]
fn opt_f32_and_opt_size_round_trip() {
    let none = OptF32::from_option(None);
    assert!(none.is_none());
    assert!(!none.is_some());
    assert!(none.to_option().is_none());
    assert_eq!(none.unwrap_or(42.5_f32).to_bits(), 42.5_f32.to_bits());
    assert_eq!(format!("{none:?}"), "None");
    assert!(OptF32::NONE.is_none());

    let exact_values: [f32; 13] = [
        0.0_f32, -0.0_f32, f32::MIN_POSITIVE, -f32::MIN_POSITIVE,
        f32::from_bits(1), f32::from_bits(0x8000_0001), f32::from_bits(0x007f_ffff),
        f32::MAX, f32::INFINITY, f32::NEG_INFINITY, f32::NAN,
        f32::from_bits(0x7ff8_0000), f32::from_bits(0xfff8_0001),
    ];
    for val in exact_values {
        let packed = OptF32::from_option(Some(val));
        assert!(packed.is_some() && !packed.is_none(), "bits {:#x} must remain Some", val.to_bits());
        let unpacked = packed.to_option().expect("Some round-trip");
        assert_eq!(unpacked.to_bits(), val.to_bits(), "bit mismatch for {:#x}", val.to_bits());
        assert_eq!(packed.unwrap_or(99.0_f32).to_bits(), val.to_bits());
    }

    // The sentinel quiet NaN must canonicalize to `f32::NAN` instead of collapsing to `None`.
    let sentinel = f32::from_bits(OptF32::NONE_BITS);
    assert!(sentinel.is_nan());
    let packed_sentinel = OptF32::from_option(Some(sentinel));
    assert!(packed_sentinel.is_some() && !packed_sentinel.is_none());
    let canon = packed_sentinel.to_option().expect("sentinel must stay Some(NaN)");
    assert!(canon.is_nan());
    assert_eq!(canon.to_bits(), f32::NAN.to_bits());
    assert_eq!(packed_sentinel.unwrap_or(0.0_f32).to_bits(), f32::NAN.to_bits());

    let sz = OptSize::from_option(Size::new(Some(-0.0_f32), None));
    assert!(sz.main_axis(FlexDirection::Row).is_some() && sz.cross_axis(FlexDirection::Row).is_none());
    assert!(sz.main_axis(FlexDirection::Column).is_none() && sz.cross_axis(FlexDirection::Column).is_some());
    let sz_opt = sz.to_option();
    assert_eq!(sz_opt.width.expect("width").to_bits(), (-0.0_f32).to_bits());
    assert!(sz_opt.height.is_none());
    assert_eq!(format!("{:?}", OptF32::from_option(Some(12.0_f32))), "Some(12.0)");
}

#[test]
fn flex_item_flags_pack_seven_independent_bits() {
    let mut item = dummy_item();
    item.align_self = AlignSelf::BASELINE;
    assert_eq!(
        FlexItem::MARGIN_TOP
            | FlexItem::MARGIN_RIGHT
            | FlexItem::MARGIN_BOTTOM
            | FlexItem::MARGIN_LEFT
            | FlexItem::FLEX_BASIS_DEFINITE
            | FlexItem::FROZEN
            | FlexItem::CONTENT_BOX,
        0b0111_1111,
    );
    for mask in 0_u8..32_u8 {
        let top = (mask & 1) != 0;
        let right = (mask & 2) != 0;
        let bottom = (mask & 4) != 0;
        let left = (mask & 8) != 0;
        let content_box = (mask & 16) != 0;
        let rect = Rect { left, right, top, bottom };
        item.flags = FlexItem::pack_flags(rect, content_box);
        assert_eq!(item.flags & (1 << 7), 0);
        assert_eq!(item.margin_is_auto(), rect);
        assert_eq!(item.is_content_box(), content_box);
        assert!(!item.flex_basis_is_definite() && !item.is_frozen());
        assert_eq!(item.participates_in_baseline_alignment(FlexDirection::Row), !top && !bottom);
        assert_eq!(item.participates_in_baseline_alignment(FlexDirection::Column), !left && !right);
        for def in [true, false] {
            item.set_flex_basis_is_definite(def);
            for frozen in [true, false] {
                item.set_frozen(frozen);
                assert_eq!(item.flex_basis_is_definite(), def);
                assert_eq!(item.is_frozen(), frozen);
                assert_eq!(item.margin_is_auto(), rect);
                assert_eq!(item.is_content_box(), content_box);
                assert_eq!(item.flags & (1 << 7), 0);
            }
        }
    }
}

#[test]
fn flex_item_layout_size_bounds() {
    assert_eq!(size_of::<Dimension>(), 8);
    assert!(
        size_of::<FlexItem>() <= 256,
        "FlexItem exceeded 4 cache lines (256 B): {} B",
        size_of::<FlexItem>(),
    );
    assert!(
        size_of::<FlexItem>() <= 208 + size_of::<OofCandidates>(),
        "non-OOF FlexItem payload exceeded 208 B: total {} B, OofCandidates {} B",
        size_of::<FlexItem>(),
        size_of::<OofCandidates>(),
    );
}

#[test]
fn row_and_column_box_sizing_basis_and_percent_max_cross() {
    // Row: 420x220 BorderBox, pad (l=8,r=8,t=4,b=4), border [t=1,r=2,b=1,l=2] -> inner 400x210.
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_size(Size::new(length(420.0), length(220.0)));
    set_pad(&mut rs, 8.0, 8.0, 4.0, 4.0);
    rs.set_border([1.0, 2.0, 1.0, 2.0]);
    let mut c0 = LayoutStyle::rune_base(FlexDirection::Row);
    c0.set_box_sizing(BoxSizing::ContentBox);
    c0.set_flex_basis(length(80.0));
    set_pad(&mut c0, 6.0, 4.0, 3.0, 5.0);
    c0.set_border([1.0, 2.0, 1.0, 2.0]);
    c0.set_max_height(percent(0.5));
    let mut c1 = LayoutStyle::rune_base(FlexDirection::Row);
    c1.set_flex_basis(percent(0.25));
    c1.set_padding_all(5.0);
    c1.set_max_height(percent(0.5));
    let mut c2 = LayoutStyle::rune_base(FlexDirection::Row);
    c2.set_box_sizing(BoxSizing::ContentBox);
    c2.set_width(length(60.0));
    set_pad(&mut c2, 4.0, 4.0, 2.0, 2.0);
    let (rb, kids) = run_flex(rs, &[c0, c1, c2], Size::MAX_CONTENT);
    assert_box_bits(rb, 0.0, 0.0, 420.0, 220.0, "row.root");
    assert_box_bits(kids[0], 10.0, 5.0, 94.0, 115.0, "row.c0");
    assert_box_bits(kids[1], 104.0, 5.0, 100.0, 105.0, "row.c1");
    assert_box_bits(kids[2], 204.0, 5.0, 68.0, 210.0, "row.c2");

    // Column: 220x420 BorderBox, pad (l=8,r=8,t=4,b=4), border [t=1,r=2,b=1,l=2] -> inner 200x410.
    let mut cs = LayoutStyle::rune_base(FlexDirection::Column);
    cs.set_size(Size::new(length(220.0), length(420.0)));
    set_pad(&mut cs, 8.0, 8.0, 4.0, 4.0);
    cs.set_border([1.0, 2.0, 1.0, 2.0]);
    let mut k0 = LayoutStyle::rune_base(FlexDirection::Row);
    k0.set_box_sizing(BoxSizing::ContentBox);
    k0.set_flex_basis(length(50.0));
    set_pad(&mut k0, 3.0, 5.0, 6.0, 4.0);
    k0.set_border([2.0, 1.0, 2.0, 1.0]);
    k0.set_max_width(percent(0.5));
    let mut k1 = LayoutStyle::rune_base(FlexDirection::Row);
    k1.set_flex_basis(percent(0.25));
    k1.set_padding_all(5.0);
    k1.set_max_width(percent(0.5));
    let mut k2 = LayoutStyle::rune_base(FlexDirection::Row);
    k2.set_box_sizing(BoxSizing::ContentBox);
    k2.set_height(length(40.0));
    set_pad(&mut k2, 2.0, 2.0, 4.0, 4.0);
    let (cb, ckids) = run_flex(cs, &[k0, k1, k2], Size::MAX_CONTENT);
    assert_box_bits(cb, 0.0, 0.0, 220.0, 420.0, "col.root");
    assert_box_bits(ckids[0], 10.0, 5.0, 110.0, 64.0, "col.k0");
    assert_box_bits(ckids[1], 10.0, 69.0, 100.0, 102.5, "col.k1");
    assert_box_bits(ckids[2], 10.0, 171.5, 200.0, 48.0, "col.k2");
}

#[test]
fn whole_rows_aspect_ratio_and_indefinite_main_pct_max_cross() {
    let mut wr = LayoutStyle::rune_base(FlexDirection::Column);
    wr.set_size(Size::new(length(200.0), length(300.0)));
    wr.set_box_sizing(BoxSizing::ContentBox);
    wr.set_whole_rows();
    let mut w0 = LayoutStyle::rune_base(FlexDirection::Row);
    w0.set_box_sizing(BoxSizing::ContentBox);
    w0.set_flex_basis(length(30.25));
    set_pad(&mut w0, 2.0, 2.0, 3.0, 3.0);
    let mut w1 = LayoutStyle::rune_base(FlexDirection::Row);
    w1.set_flex_basis(length(30.5));
    w1.set_max_height(length(25.75));
    let mut w2 = LayoutStyle::rune_base(FlexDirection::Row);
    w2.set_height(length(19.75));
    w2.set_min_height(length(22.5));
    let (_, wk) = run_flex(wr, &[w0, w1, w2], Size::MAX_CONTENT);
    assert_box_bits(wk[0], 0.0, 0.0, 200.0, 36.0, "wr.w0");
    assert_box_bits(wk[1], 0.0, 36.0, 200.0, 26.0, "wr.w1");
    assert_box_bits(wk[2], 0.0, 62.0, 200.0, 23.0, "wr.w2");

    let mut ar = LayoutStyle::rune_base(FlexDirection::Row);
    ar.set_size(Size::new(length(400.0), length(200.0)));
    ar.set_box_sizing(BoxSizing::ContentBox);
    let mut a0 = LayoutStyle::rune_base(FlexDirection::Row);
    a0.set_height(length(50.0));
    a0.set_aspect_ratio(Some(2.0));
    let mut a1 = LayoutStyle::rune_base(FlexDirection::Row);
    a1.set_height(length(40.0));
    a1.set_aspect_ratio(Some(2.0));
    a1.set_flex_basis(percent(0.5));
    let mut a2 = LayoutStyle::rune_base(FlexDirection::Row);
    a2.set_width(length(120.0));
    a2.set_max_width(length(60.0));
    a2.set_aspect_ratio(Some(2.0));
    a2.set_align_self(Some(AlignSelf::FLEX_START));
    let (_, ak) = run_flex(ar, &[a0, a1, a2], Size::MAX_CONTENT);
    assert_box_bits(ak[0], 0.0, 0.0, 100.0, 50.0, "ar.a0");
    assert_box_bits(ak[1], 100.0, 0.0, 200.0, 40.0, "ar.a1");
    assert_box_bits(ak[2], 300.0, 0.0, 60.0, 30.0, "ar.a2");

    // Indefinite main axis updates `node_inner_size` mid-solve; cross percentage max stays fixed.
    let mut ir = LayoutStyle::rune_base(FlexDirection::Row);
    ir.set_height(length(200.0));
    ir.set_box_sizing(BoxSizing::ContentBox);
    let mut i0 = LayoutStyle::rune_base(FlexDirection::Row);
    i0.set_box_sizing(BoxSizing::ContentBox);
    i0.set_flex_basis(length(60.0));
    set_pad(&mut i0, 5.0, 5.0, 4.0, 4.0);
    i0.set_max_height(percent(0.5));
    let mut i1 = LayoutStyle::rune_base(FlexDirection::Row);
    i1.set_flex_basis(length(80.0));
    i1.set_max_height(percent(0.25));
    let (irb, ik) = run_flex(
        ir,
        &[i0, i1],
        Size::new(AvailableSpace::Definite(500.0), AvailableSpace::Definite(200.0)),
    );
    assert_box_bits(irb, 0.0, 0.0, 150.0, 200.0, "indef_row.root");
    assert_box_bits(ik[0], 0.0, 0.0, 70.0, 108.0, "indef_row.i0");
    assert_box_bits(ik[1], 70.0, 0.0, 80.0, 50.0, "indef_row.i1");

    let mut ic = LayoutStyle::rune_base(FlexDirection::Column);
    ic.set_width(length(200.0));
    ic.set_box_sizing(BoxSizing::ContentBox);
    let mut j0 = LayoutStyle::rune_base(FlexDirection::Row);
    j0.set_box_sizing(BoxSizing::ContentBox);
    j0.set_flex_basis(length(40.0));
    set_pad(&mut j0, 4.0, 4.0, 5.0, 5.0);
    j0.set_max_width(percent(0.5));
    let mut j1 = LayoutStyle::rune_base(FlexDirection::Row);
    j1.set_flex_basis(length(60.0));
    j1.set_max_width(percent(0.25));
    let (icb, jk) = run_flex(
        ic,
        &[j0, j1],
        Size::new(AvailableSpace::Definite(200.0), AvailableSpace::Definite(500.0)),
    );
    assert_box_bits(icb, 0.0, 0.0, 200.0, 110.0, "indef_col.root");
    assert_box_bits(jk[0], 0.0, 0.0, 108.0, 50.0, "indef_col.j0");
    assert_box_bits(jk[1], 0.0, 50.0, 50.0, 60.0, "indef_col.j1");
}

#[test]
fn auto_margins_freeze_loop_dead_probe_skip_and_remeasure() {
    let mut mr = LayoutStyle::rune_base(FlexDirection::Row);
    mr.set_size(Size::new(length(300.0), length(100.0)));
    mr.set_box_sizing(BoxSizing::ContentBox);
    let mut m0 = LayoutStyle::rune_base(FlexDirection::Row);
    m0.set_size(Size::new(length(40.0), length(20.0)));
    m0.set_margin(Rect { left: length(0.0), right: auto(), top: auto(), bottom: length(0.0) });
    let mut m1 = LayoutStyle::rune_base(FlexDirection::Row);
    m1.set_size(Size::new(length(60.0), length(30.0)));
    m1.set_margin(Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: auto() });
    let mut m2 = LayoutStyle::rune_base(FlexDirection::Row);
    m2.set_size(Size::new(length(40.0), length(20.0)));
    m2.set_margin(Rect { left: auto(), right: length(0.0), top: auto(), bottom: auto() });
    let (_, mk) = run_flex(mr, &[m0, m1, m2], Size::MAX_CONTENT);
    assert_box_bits(mk[0], 0.0, 80.0, 40.0, 20.0, "margin.m0");
    assert_box_bits(mk[1], 120.0, 0.0, 60.0, 30.0, "margin.m1");
    assert_box_bits(mk[2], 260.0, 40.0, 40.0, 20.0, "margin.m2");

    let mut gr = LayoutStyle::rune_base(FlexDirection::Row);
    gr.set_size(Size::new(length(310.0), length(40.0)));
    gr.set_box_sizing(BoxSizing::ContentBox);
    let mut g0 = LayoutStyle::rune_base(FlexDirection::Row);
    g0.set_height(length(20.0));
    g0.set_grow(1.0);
    g0.set_max_width(length(40.0));
    let mut g1 = LayoutStyle::rune_base(FlexDirection::Row);
    g1.set_height(length(20.0));
    g1.set_grow(1.0);
    let mut g2 = LayoutStyle::rune_base(FlexDirection::Row);
    g2.set_height(length(20.0));
    g2.set_grow(2.0);
    let (_, gk) = run_flex(gr, &[g0, g1, g2], Size::MAX_CONTENT);
    assert_box_bits(gk[0], 0.0, 0.0, 40.0, 20.0, "grow.g0");
    assert_box_bits(gk[1], 40.0, 0.0, 90.0, 20.0, "grow.g1");
    assert_box_bits(gk[2], 130.0, 0.0, 180.0, 20.0, "grow.g2");

    let mut sr = LayoutStyle::rune_base(FlexDirection::Row);
    sr.set_size(Size::new(length(220.0), length(40.0)));
    sr.set_box_sizing(BoxSizing::ContentBox);
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_height(length(20.0));
    s0.set_flex_basis(length(200.0));
    s0.set_flex_shrink(1.0);
    s0.set_min_width(length(150.0));
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_height(length(20.0));
    s1.set_flex_basis(length(200.0));
    s1.set_flex_shrink(1.0);
    s1.set_min_width(length(0.0));
    let (_, sk) = run_flex(sr, &[s0, s1], Size::MAX_CONTENT);
    assert_box_bits(sk[0], 0.0, 0.0, 150.0, 20.0, "shrink.s0");
    assert_box_bits(sk[1], 150.0, 0.0, 70.0, 20.0, "shrink.s1");

    // Stretched auto-cross child skips the dead hypothetical cross probe and respects pct max-height.
    let mut dp_root = LayoutStyle::rune_base(FlexDirection::Row);
    dp_root.set_size(Size::new(length(400.0), length(200.0)));
    dp_root.set_box_sizing(BoxSizing::ContentBox);
    let mut dp_child = LayoutStyle::rune_base(FlexDirection::Row);
    dp_child.set_width(length(100.0));
    dp_child.set_max_height(percent(0.75));
    let mut st_dp = LayoutStore::new();
    st_dp.begin_commit();
    let dpc = add_leaf(&mut st_dp, 2, 1, dp_child, Some(1));
    let r_dp = add_node(&mut st_dp, 1, 0, dp_root, &[dpc]);
    st_dp.finish_flatten();
    let mut vert_probes = 0_usize;
    st_dp.compute_layout(r_dp, Size::MAX_CONTENT, |inp, ctx, style| {
        if ctx == Some(1) && inp.run_mode == RunMode::ComputeSize && inp.axis == RequestedAxis::Vertical {
            vert_probes += 1;
        }
        compute_leaf_layout(inp, style, |_, _| Size::new(100.0, 30.0))
    });
    assert_eq!(vert_probes, 0);
    assert_box_bits(st_dp.box_layout(dpc), 0.0, 0.0, 100.0, 150.0, "dead_probe.child");

    // Post-clamp column re-measurement unfreezes items via `set_frozen(false)`.
    let mut rm_root = LayoutStyle::rune_base(FlexDirection::Column);
    rm_root.set_width(length(300.0));
    rm_root.set_align_items(AlignItems::FLEX_START);
    rm_root.set_box_sizing(BoxSizing::ContentBox);
    let mut rm_child = LayoutStyle::rune_base(FlexDirection::Row);
    rm_child.set_max_width(length(100.0));
    let mut st_rm = LayoutStore::new();
    st_rm.begin_commit();
    let rmc = add_leaf(&mut st_rm, 2, 1, rm_child, Some(1));
    let r_rm = add_node(&mut st_rm, 1, 0, rm_root, &[rmc]);
    st_rm.finish_flatten();
    st_rm.compute_layout(
        r_rm,
        Size::new(AvailableSpace::Definite(300.0), AvailableSpace::Definite(400.0)),
        |inp, ctx, style| {
            compute_leaf_layout(inp, style, |known, _| {
                if ctx == Some(1) && known.width.is_some_and(|w| w <= 100.0) {
                    Size::new(100.0, 60.0)
                } else {
                    Size::new(200.0, 20.0)
                }
            })
        },
    );
    assert!(st_rm.scratch.flex_items.capacity() >= 1);
    assert_box_bits(st_rm.box_layout(r_rm), 0.0, 0.0, 300.0, 60.0, "remeasure.root");
    assert_box_bits(st_rm.box_layout(rmc), 0.0, 0.0, 100.0, 60.0, "remeasure.child");
}
