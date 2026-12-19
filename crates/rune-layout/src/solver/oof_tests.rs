//! Unit tests for inline `OofCandidates` storage/iteration and flex/block/grid OOF positioning.

use crate::geom::{Line, Point, Rect, Size};
use crate::length::{LengthPercentageAuto, auto, length};
use crate::solver::leaf::compute_leaf_layout;
use crate::store::{LayoutStore, SlotId};
use crate::style::LayoutStyle;
use crate::types::{
    AxisStaticPosition, Display, LayoutInput, LayoutOutput, NodeId, OofCandidate, OofCandidates,
    Position,
};

fn cand(node: u64, order: u32) -> OofCandidate {
    OofCandidate {
        node: NodeId::new(node),
        order,
        position: Position::Absolute,
        static_position: Point::new(AxisStaticPosition::default(), AxisStaticPosition::default()),
    }
}

fn from_slice(items: &[OofCandidate]) -> OofCandidates {
    let mut out = OofCandidates::new();
    for &item in items {
        out.push(item);
    }
    out
}

fn add_node(st: &mut LayoutStore, id: u32, style: LayoutStyle, children: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &child in children {
        st.push_child(child);
    }
    st.sync_node(u64::from(id), id, style, None, false, m, false).0
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn assert_box(st: &LayoutStore, slot: SlotId, expected: [f32; 4]) {
    let b = st.box_layout(slot);
    let actual = [b.x, b.y, b.w, b.h];
    for (a, e) in actual.into_iter().zip(expected) {
        assert!((a - e).abs() <= 1e-2, "expected {expected:?}, got {actual:?}");
    }
}

#[test]
fn oof_candidates_empty_one_many_slices_take_append_and_into_iter() {
    const EMPTY: OofCandidates = OofCandidates::NONE;
    let c0 = cand(10, 0);
    let c1 = cand(11, 1);
    let c2 = cand(12, 2);
    let c3 = cand(13, 3);

    let mut list = OofCandidates::new();
    assert_eq!(list, EMPTY);
    assert_eq!(list, OofCandidates::default());
    assert!(list.is_empty());
    assert_eq!(list.len(), 0);
    assert_eq!(list.heap_bytes(), 0);
    assert!(list.as_slice().is_empty());
    assert!(list.as_mut_slice().is_empty());
    assert!(list.take().into_vec().is_empty());

    let mut empty_it = EMPTY.into_iter();
    assert_eq!(empty_it.len(), 0);
    assert_eq!(empty_it.size_hint(), (0, Some(0)));
    assert_eq!(empty_it.next(), None);
    assert_eq!(empty_it.next_back(), None);
    assert_eq!(empty_it.next(), None);

    list.push(c1);
    assert!(!list.is_empty());
    assert_eq!(list.len(), 1);
    assert_eq!(list.heap_bytes(), 0);
    assert_eq!(list.as_slice(), &[c1]);
    list.as_mut_slice()[0].order = 99;
    assert_eq!(list.as_slice()[0].order, 99);
    list.as_mut_slice()[0].order = 1;
    let one_clone = list.clone();
    assert_eq!(one_clone, list);
    assert_eq!(one_clone.heap_bytes(), 0);

    let mut one_fwd = one_clone.clone().into_iter();
    assert_eq!(one_fwd.len(), 1);
    assert_eq!(one_fwd.size_hint(), (1, Some(1)));
    assert_eq!(one_fwd.next(), Some(c1));
    assert_eq!(one_fwd.len(), 0);
    assert_eq!(one_fwd.size_hint(), (0, Some(0)));
    assert_eq!(one_fwd.next(), None);
    assert_eq!(one_fwd.next_back(), None);

    let mut one_rev = one_clone.into_iter();
    assert_eq!(one_rev.next_back(), Some(c1));
    assert_eq!(one_rev.len(), 0);
    assert_eq!(one_rev.next(), None);

    let taken_one = list.take();
    assert!(list.is_empty());
    assert_eq!(taken_one.heap_bytes(), 0);
    assert_eq!(taken_one.into_vec(), vec![c1]);

    list.push(c1);
    list.push(c2);
    list.push(c3);
    assert_eq!(list.len(), 3);
    assert!(list.heap_bytes() >= 3 * core::mem::size_of::<OofCandidate>());
    assert_eq!(list.as_slice(), &[c1, c2, c3]);
    list.as_mut_slice()[1].order = 42;
    assert_eq!(list.as_slice()[1].order, 42);
    list.as_mut_slice()[1].order = 2;

    let mut many_it = list.clone().into_iter();
    assert_eq!(many_it.len(), 3);
    assert_eq!(many_it.size_hint(), (3, Some(3)));
    assert_eq!(many_it.next(), Some(c1));
    assert_eq!(many_it.len(), 2);
    assert_eq!(many_it.size_hint(), (2, Some(2)));
    assert_eq!(many_it.next_back(), Some(c3));
    assert_eq!(many_it.len(), 1);
    assert_eq!(many_it.size_hint(), (1, Some(1)));
    assert_eq!(many_it.next(), Some(c2));
    assert_eq!(many_it.len(), 0);
    assert_eq!(many_it.size_hint(), (0, Some(0)));
    assert_eq!(many_it.next(), None);
    assert_eq!(many_it.next_back(), None);
    assert_eq!(list.take().into_vec(), vec![c1, c2, c3]);
    assert!(list.is_empty());

    let mut translated = from_slice(&[c1]);
    translated.translate(Point::new(5.0, -3.0));
    assert_eq!(translated.as_slice()[0].static_position.x.area, Line { start: 5.0, end: 5.0 });
    assert_eq!(translated.as_slice()[0].static_position.y.area, Line { start: -3.0, end: -3.0 });

    let pairs: [(&[OofCandidate], &[OofCandidate]); 9] = [
        (&[], &[]),
        (&[], &[c0]),
        (&[c0], &[]),
        (&[c0], &[c1]),
        (&[c0], &[c1, c2]),
        (&[c0, c1], &[c2]),
        (&[c0, c1], &[c2, c3]),
        (&[], &[c1, c2]),
        (&[c0, c1], &[]),
    ];
    for (lhs, rhs) in pairs {
        let mut dst = from_slice(lhs);
        let mut src = from_slice(rhs);
        dst.append(&mut src);
        assert!(src.is_empty());
        assert_eq!(src.heap_bytes(), 0);
        let mut expected = lhs.to_vec();
        expected.extend_from_slice(rhs);
        assert_eq!(dst.as_slice(), expected.as_slice());
        if expected.len() <= 1 {
            assert_eq!(dst.heap_bytes(), 0);
        }
    }
}

#[test]
fn flex_block_and_grid_oof_positioning_for_zero_one_and_three_children() {
    let specs: [(f32, f32, Rect<LengthPercentageAuto>, [f32; 4]); 3] = [
        (
            24.0,
            16.0,
            Rect { left: length(10.0), right: auto(), top: length(8.0), bottom: auto() },
            [10.0, 8.0, 24.0, 16.0],
        ),
        (
            30.0,
            20.0,
            Rect { left: auto(), right: length(14.0), top: length(12.0), bottom: auto() },
            [156.0, 12.0, 30.0, 20.0],
        ),
        (
            40.0,
            18.0,
            Rect { left: length(25.0), right: auto(), top: auto(), bottom: length(22.0) },
            [25.0, 80.0, 40.0, 18.0],
        ),
    ];

    for display in [Display::Flex, Display::Block, Display::Grid] {
        for count in [0usize, 1, 3] {
            let mut st = LayoutStore::new();
            st.begin_commit();

            let mut flow_style = LayoutStyle::default();
            flow_style.set_size(Size::new(length(100.0), length(40.0)));
            let in_flow = add_node(&mut st, 2, flow_style, &[]);

            let mut children = vec![in_flow];
            let mut oof_slots = Vec::new();
            for (idx, &(w, h, inset, _)) in specs.iter().take(count).enumerate() {
                let mut s = LayoutStyle::default();
                s.set_size(Size::new(length(w), length(h)));
                s.set_absolute_inset(inset);
                let slot = add_node(&mut st, 10 + idx as u32, s, &[]);
                children.push(slot);
                oof_slots.push(slot);
            }

            let mut root_style = LayoutStyle::default();
            root_style.set_display(display);
            root_style.set_position(Position::Relative);
            root_style.set_size(Size::new(length(200.0), length(120.0)));
            if display == Display::Grid {
                root_style.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
                root_style.set_grid_rows(&[(60.0, 0.0), (60.0, 0.0)]);
            }
            let root = add_node(&mut st, 1, root_style, &children);
            st.finish_flatten();

            st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
            assert_box(&st, in_flow, [0.0, 0.0, 100.0, 40.0]);
            for (slot, &(_, _, _, expected)) in oof_slots.into_iter().zip(specs.iter()) {
                assert_box(&st, slot, expected);
            }
        }
    }
}

#[test]
fn nested_oof_drains_inline_single_and_many_without_dropping() {
    for count in [1usize, 3] {
        let mut st = LayoutStore::new();
        st.begin_commit();

        let mut inner_abs_style = LayoutStyle::default();
        inner_abs_style.set_size(Size::new(length(16.0), length(12.0)));
        inner_abs_style.set_absolute_inset(Rect {
            left: length(6.0),
            right: auto(),
            top: length(4.0),
            bottom: auto(),
        });
        let bubbled_abs = add_node(&mut st, 2, inner_abs_style, &[]);

        let mut wrapper_style = LayoutStyle::default();
        wrapper_style.set_size(Size::new(length(120.0), length(40.0)));
        let wrapper = add_node(&mut st, 3, wrapper_style, &[bubbled_abs]);

        let mut fixed_slots = Vec::new();
        for i in 0..count {
            let mut fs = LayoutStyle::default();
            fs.set_size(Size::new(length(20.0), length(10.0)));
            fs.set_position(Position::Fixed);
            fs.set_inset(Rect {
                left: auto(),
                right: length(5.0 + (i as f32) * 25.0),
                top: auto(),
                bottom: length(10.0),
            });
            fixed_slots.push(add_node(&mut st, 10 + i as u32, fs, &[]));
        }

        let mut abs_parent_style = LayoutStyle::default();
        abs_parent_style.set_size(Size::new(length(100.0), length(80.0)));
        abs_parent_style.set_absolute_inset(Rect {
            left: length(20.0),
            right: auto(),
            top: length(15.0),
            bottom: auto(),
        });
        let abs_parent = add_node(&mut st, 4, abs_parent_style, &fixed_slots);

        let mut root_style = LayoutStyle::default();
        root_style.set_position(Position::Relative);
        root_style.set_size(Size::new(length(300.0), length(200.0)));
        let root = add_node(&mut st, 1, root_style, &[wrapper, abs_parent]);
        st.finish_flatten();

        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        assert_box(&st, bubbled_abs, [6.0, 4.0, 16.0, 12.0]);
        assert_box(&st, abs_parent, [20.0, 15.0, 100.0, 80.0]);
        for (i, slot) in fixed_slots.into_iter().enumerate() {
            assert_box(&st, slot, [275.0 - (i as f32) * 25.0, 180.0, 20.0, 10.0]);
        }
    }
}
