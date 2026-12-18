//! Unit tests for `TinyBuf` inline/spill behavior and auto-width block OOF static-position bounds.

use crate::geom::{Rect, Size};
use crate::length::{auto, length};
use crate::solver::aspect::ContainerCtx;
use crate::solver::leaf::compute_leaf_layout;
use crate::solver::root::root_layout_input;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::style::LayoutStyle;
use crate::types::{Display, LayoutInput};

use super::{TinyBuf, enter_block, step_block};

#[test]
fn tiny_buf_inline_and_spill_preserve_order_and_clone() {
    let mut buf: TinyBuf<u32, 4> = TinyBuf::new();
    assert!(buf.is_empty());
    assert_eq!(buf.len(), 0);
    assert!(!buf.spilled());
    for i in 0..4 {
        buf.push(i * 10);
        assert!(!buf.spilled());
    }
    assert_eq!(buf.len(), 4);
    assert_eq!(buf.as_slice(), &[0, 10, 20, 30]);
    let inline_clone = buf.clone();
    assert!(!inline_clone.spilled());
    assert_eq!(inline_clone.as_slice(), &[0, 10, 20, 30]);

    buf.push(40);
    assert!(buf.spilled());
    assert_eq!(buf.len(), 5);
    assert_eq!(buf.as_slice(), &[0, 10, 20, 30, 40]);
    let heap_clone = buf.clone();
    assert!(heap_clone.spilled());
    assert_eq!(heap_clone.as_slice(), &[0, 10, 20, 30, 40]);
}

fn add_node(st: &mut LayoutStore, id: u32, style: LayoutStyle, children: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &child in children {
        st.push_child(child);
    }
    st.sync_node(u64::from(id), id, style, None, false, m, false)
        .0
}

#[test]
fn auto_width_block_updates_direct_oof_static_area_end_before_and_after_spill() {
    for (align_count, oof_count) in [(2, 4), (4, 8), (5, 9), (7, 11)] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut next_id = 2u32;
        let mut alloc_id = || {
            let id = next_id;
            next_id += 1;
            id
        };
        let mut root_children = Vec::new();
        let mut direct_oof = Vec::with_capacity(oof_count);
        let split = oof_count / 2;

        let push_abs = |st: &mut LayoutStore, id: u32, w: f32, h: f32| {
            let mut s = LayoutStyle::default();
            s.set_position_absolute();
            s.set_size(Size::new(length(w), length(h)));
            add_node(st, id, s, &[])
        };

        for _ in 0..split {
            let slot = push_abs(&mut st, alloc_id(), 20.0, 8.0);
            root_children.push(slot);
            direct_oof.push(slot);
        }

        let mut first_nested = None;
        let mut last_nested = None;
        for i in 0..align_count {
            let w = 40.0 + (i as f32) * 10.0;
            let mut cs = LayoutStyle::default();
            cs.set_display(Display::Block);
            cs.set_size(Size::new(length(w), length(10.0)));
            let right_margin = if i % 2 == 0 { auto() } else { length(0.0) };
            cs.set_margin(Rect {
                left: auto(),
                right: right_margin,
                top: length(0.0),
                bottom: length(0.0),
            });
            let slot = if i == 0 || i == align_count - 1 {
                let nested = push_abs(&mut st, alloc_id(), 12.0, 6.0);
                if i == 0 {
                    first_nested = Some(nested);
                } else {
                    last_nested = Some(nested);
                }
                add_node(&mut st, alloc_id(), cs, &[nested])
            } else {
                add_node(&mut st, alloc_id(), cs, &[])
            };
            root_children.push(slot);
        }

        for _ in split..oof_count {
            let slot = push_abs(&mut st, alloc_id(), 20.0, 8.0);
            root_children.push(slot);
            direct_oof.push(slot);
        }

        let mut ws = LayoutStyle::default();
        ws.set_display(Display::Block);
        ws.set_size(Size::new(length(400.0), length(10.0)));
        root_children.push(add_node(&mut st, alloc_id(), ws, &[]));

        let mut rs = LayoutStyle::default();
        rs.set_display(Display::FlowRoot);
        rs.set_padding_all(10.0);
        let root = add_node(&mut st, 1, rs, &root_children);
        st.finish_flatten();

        let input = root_layout_input(&st, root, Size::MAX_CONTENT);
        let mut measure = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
            compute_leaf_layout(inp, s, |_, _| Size::ZERO)
        };
        let mut solver = LayoutSolver {
            store: &mut st,
            measure: &mut measure,
            leaf_parent_independent: false,
            computed_nodes: 0,
            completed: true,
        };
        let (mut state, mut outcome) =
            enter_block(&mut solver, root, input, ContainerCtx::new(&input));
        let out = loop {
            match outcome {
                StepOutcome::Done(out) => break out,
                StepOutcome::PushChild {
                    slot,
                    input: child_input,
                    ..
                } => {
                    let (child_state, child_outcome) = enter_block(
                        &mut solver,
                        slot,
                        child_input,
                        ContainerCtx::new(&child_input),
                    );
                    assert!(child_state.is_none());
                    let StepOutcome::Done(child_out) = child_outcome else {
                        panic!("expected block child with only OOF grandchild to finish");
                    };
                    outcome = step_block(
                        &mut solver,
                        state.as_mut().expect("active root block state"),
                        Some(child_out),
                    );
                }
            }
        };

        let final_state = state.expect("root block state after push");
        assert_eq!(final_state.deferred_align.spilled(), align_count > 4);
        assert_eq!(final_state.direct_oof_indices.spilled(), oof_count > 8);

        let cands = out.oof_candidates.as_slice();
        assert_eq!(cands.len(), oof_count + 2);
        for slot in direct_oof {
            let cand = cands
                .iter()
                .find(|c| c.node == slot.to_node())
                .expect("direct OOF candidate");
            assert_eq!(cand.static_position.x.area.start, 10.0);
            assert_eq!(cand.static_position.x.area.end, 410.0);
        }

        let first = first_nested.expect("first nested OOF").to_node();
        let first_cand = cands
            .iter()
            .find(|c| c.node == first)
            .expect("first nested candidate");
        assert_eq!(first_cand.static_position.x.area.start, 190.0);
        assert_eq!(first_cand.static_position.x.area.end, 230.0);

        let last = align_count - 1;
        let last_w = 40.0 + (last as f32) * 10.0;
        let last_x = if last % 2 == 0 {
            10.0 + (400.0 - last_w) * 0.5
        } else {
            10.0 + (400.0 - last_w)
        };
        let last_node = last_nested.expect("last nested OOF").to_node();
        let last_cand = cands
            .iter()
            .find(|c| c.node == last_node)
            .expect("last nested candidate");
        assert_eq!(last_cand.static_position.x.area.start, last_x);
        assert_eq!(last_cand.static_position.x.area.end, last_x + last_w);
    }
}
