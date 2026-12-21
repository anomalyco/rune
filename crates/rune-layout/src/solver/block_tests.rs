//! Unit tests for scratch-backed block resume buffers, grid track flattening capacity, and parked
//! subtree splice dirty-bitset boundaries.

use core::mem::size_of;

use crate::CompactCache;
use crate::geom::{Rect, Size};
use crate::length::{
    AutoRepeatMode, GridTemplateComponent, GridTrack, MAX_GRID_TRACKS, RepetitionCount, TrackDef,
    auto, length, minmax, repeat,
};
use crate::scratch::SolverScratch;
use crate::solver::aspect::ContainerCtx;
use crate::solver::leaf::compute_leaf_layout;
use crate::solver::root::root_layout_input;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::style::LayoutStyle;
use crate::types::{Display, LayoutInput, Style};

use super::{DeferredAlignChild, enter_block, step_block};

fn add_node(st: &mut LayoutStore, id: u32, style: LayoutStyle, children: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &child in children {
        st.push_child(child);
    }
    st.sync_node(u64::from(id), id, style, None, false, m, false)
        .0
}

#[test]
fn auto_width_block_updates_direct_oof_static_area_end_with_scratch() {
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
                StepOutcome::PushChild { slot, input: child_input, .. }
                | StepOutcome::PushUncachedChild { slot, input: child_input, .. } => {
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
        assert_eq!(final_state.deferred_base, 0);
        assert_eq!(final_state.oof_idx_base, 0);
        assert!(solver.store.scratch.block_deferred_align.is_empty());
        assert!(solver.store.scratch.block_oof_indices.is_empty());
        assert!(solver.store.scratch.block_deferred_align.capacity() >= align_count);
        assert!(solver.store.scratch.block_oof_indices.capacity() >= oof_count);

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

#[test]
fn nested_auto_width_blocks_preserve_outer_scratch_and_truncate_on_finish() {
    let mut st = LayoutStore::new();
    st.begin_commit();

    let push_abs = |st: &mut LayoutStore, id: u32, w: f32, h: f32| {
        let mut s = LayoutStyle::default();
        s.set_position_absolute();
        s.set_size(Size::new(length(w), length(h)));
        add_node(st, id, s, &[])
    };

    let outer_oof_before = push_abs(&mut st, 2, 20.0, 8.0);
    let mut outer_aligned_s = LayoutStyle::default();
    outer_aligned_s.set_display(Display::Block);
    outer_aligned_s.set_size(Size::new(length(60.0), length(10.0)));
    outer_aligned_s.set_margin(Rect {
        left: auto(),
        right: auto(),
        top: length(0.0),
        bottom: length(0.0),
    });
    let outer_aligned = add_node(&mut st, 3, outer_aligned_s, &[]);

    let inner_oof = push_abs(&mut st, 4, 10.0, 6.0);
    let mut inner_aligned_s = LayoutStyle::default();
    inner_aligned_s.set_display(Display::Block);
    inner_aligned_s.set_size(Size::new(length(40.0), length(10.0)));
    inner_aligned_s.set_margin(Rect {
        left: auto(),
        right: length(0.0),
        top: length(0.0),
        bottom: length(0.0),
    });
    let inner_aligned = add_node(&mut st, 5, inner_aligned_s, &[]);

    let mut inner_sub_leaf_s = LayoutStyle::default();
    inner_sub_leaf_s.set_size(Size::new(length(120.0), length(10.0)));
    let inner_sub_leaf = add_node(&mut st, 6, inner_sub_leaf_s, &[]);
    let mut inner_sub_s = LayoutStyle::default();
    inner_sub_s.set_display(Display::Block);
    inner_sub_s.set_size(Size::new(length(120.0), length(10.0)));
    let inner_sub = add_node(&mut st, 7, inner_sub_s, &[inner_sub_leaf]);

    let mut inner_s = LayoutStyle::default();
    inner_s.set_display(Display::Block);
    inner_s.set_padding_all(5.0);
    inner_s.set_margin(Rect {
        left: auto(),
        right: auto(),
        top: length(0.0),
        bottom: length(0.0),
    });
    let inner = add_node(&mut st, 8, inner_s, &[inner_oof, inner_aligned, inner_sub]);

    let outer_oof_after = push_abs(&mut st, 9, 20.0, 8.0);
    let mut outer_wide_s = LayoutStyle::default();
    outer_wide_s.set_display(Display::Block);
    outer_wide_s.set_size(Size::new(length(300.0), length(10.0)));
    let outer_wide = add_node(&mut st, 10, outer_wide_s, &[]);

    let mut outer_s = LayoutStyle::default();
    outer_s.set_display(Display::FlowRoot);
    outer_s.set_padding_all(10.0);
    let outer = add_node(
        &mut st,
        1,
        outer_s,
        &[outer_oof_before, outer_aligned, inner, outer_oof_after, outer_wide],
    );
    st.finish_flatten();

    let input = root_layout_input(&st, outer, Size::MAX_CONTENT);
    let mut measure = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    let outer_out = {
        let mut solver = LayoutSolver {
            store: &mut st,
            measure: &mut measure,
            leaf_parent_independent: false,
            computed_nodes: 0,
            completed: true,
        };

        let (outer_state, outer_outcome) =
            enter_block(&mut solver, outer, input, ContainerCtx::new(&input));
        let mut outer_state = outer_state.expect("outer block suspends on inner block");
        let StepOutcome::PushChild { slot: pushed_inner, input: inner_input, .. } = outer_outcome
        else {
            panic!("expected outer block to push inner block");
        };
        assert_eq!(pushed_inner, inner);
        assert_eq!(outer_state.deferred_base, 0);
        assert_eq!(outer_state.oof_idx_base, 0);
        assert_eq!(solver.store.scratch.block_deferred_align.len(), 1);
        assert_eq!(solver.store.scratch.block_oof_indices.len(), 1);
        assert_eq!(solver.store.scratch.block_deferred_align[0].slot_idx, outer_aligned.0);

        let (inner_state, inner_outcome) =
            enter_block(&mut solver, inner, inner_input, ContainerCtx::new(&inner_input));
        let mut inner_state = inner_state.expect("inner block suspends on inner_sub");
        let StepOutcome::PushChild { slot: pushed_sub, input: sub_input, .. } = inner_outcome
        else {
            panic!("expected inner block to push inner_sub");
        };
        assert_eq!(pushed_sub, inner_sub);
        assert_eq!(inner_state.deferred_base, 1);
        assert_eq!(inner_state.oof_idx_base, 1);
        assert_eq!(solver.store.scratch.block_deferred_align.len(), 2);
        assert_eq!(solver.store.scratch.block_oof_indices.len(), 2);
        assert_eq!(solver.store.scratch.block_deferred_align[0].slot_idx, outer_aligned.0);
        assert_eq!(solver.store.scratch.block_deferred_align[1].slot_idx, inner_aligned.0);

        let (sub_state, sub_outcome) =
            enter_block(&mut solver, inner_sub, sub_input, ContainerCtx::new(&sub_input));
        assert!(sub_state.is_none());
        let StepOutcome::Done(sub_out) = sub_outcome else {
            panic!("expected fixed-width inner_sub to finish immediately");
        };
        assert_eq!(solver.store.scratch.block_deferred_align.len(), 2);
        assert_eq!(solver.store.scratch.block_oof_indices.len(), 2);

        let StepOutcome::Done(inner_out) = step_block(&mut solver, &mut inner_state, Some(sub_out))
        else {
            panic!("expected inner block to finish after inner_sub");
        };
        assert_eq!(inner_out.size.width, 130.0);
        assert_eq!(solver.store.scratch.block_deferred_align.len(), 1);
        assert_eq!(solver.store.scratch.block_oof_indices.len(), 1);
        assert_eq!(solver.store.scratch.block_deferred_align[0].slot_idx, outer_aligned.0);

        let StepOutcome::Done(outer_out) =
            step_block(&mut solver, &mut outer_state, Some(inner_out))
        else {
            panic!("expected outer block to finish after inner");
        };
        outer_out
    };

    assert!(st.scratch.block_deferred_align.is_empty());
    assert!(st.scratch.block_oof_indices.is_empty());
    assert!(st.scratch.block_deferred_align.capacity() >= 2);
    assert!(st.scratch.block_oof_indices.capacity() >= 2);
    assert_eq!(outer_out.size.width, 320.0);
    assert_eq!(st.box_layout(outer_aligned).x, 130.0);
    assert_eq!(st.box_layout(inner).x, 95.0);
    assert_eq!(st.box_layout(inner_aligned).x, 85.0);

    let cands = outer_out.oof_candidates.as_slice();
    assert_eq!(cands.len(), 3);
    for slot in [outer_oof_before, outer_oof_after] {
        let cand = cands
            .iter()
            .find(|c| c.node == slot.to_node())
            .expect("outer direct OOF candidate");
        assert_eq!(cand.static_position.x.area.start, 10.0);
        assert_eq!(cand.static_position.x.area.end, 310.0);
    }
    let inner_cand = cands
        .iter()
        .find(|c| c.node == inner_oof.to_node())
        .expect("inner OOF candidate");
    assert_eq!(inner_cand.static_position.x.area.start, 100.0);
    assert_eq!(inner_cand.static_position.x.area.end, 220.0);
}

#[test]
fn block_scratch_clear_transient_heap_bytes_and_trim() {
    let mut scratch = SolverScratch::new();
    assert_eq!(scratch.block_deferred_align.capacity(), 0);
    assert_eq!(scratch.block_oof_indices.capacity(), 0);
    assert_eq!(scratch.heap_bytes(), 0);

    scratch.block_deferred_align.resize(40, DeferredAlignChild::default());
    scratch.block_oof_indices.resize(40, 7);
    let def_cap = scratch.block_deferred_align.capacity();
    let oof_cap = scratch.block_oof_indices.capacity();
    assert!(def_cap >= 40);
    assert!(oof_cap >= 40);
    assert_eq!(
        scratch.heap_bytes(),
        def_cap * size_of::<DeferredAlignChild>() + oof_cap * size_of::<u32>(),
    );

    scratch.note_block_peaks();
    scratch.clear_transient();
    assert!(scratch.block_deferred_align.is_empty());
    assert!(scratch.block_oof_indices.is_empty());
    assert_eq!(scratch.block_deferred_align.capacity(), def_cap);
    assert_eq!(scratch.block_oof_indices.capacity(), oof_cap);

    // Active trim preserves capacity within `max(peak * 2, 16)`, then drops once quiet.
    scratch.trim(false);
    assert_eq!(scratch.block_deferred_align.capacity(), def_cap);
    assert_eq!(scratch.block_oof_indices.capacity(), oof_cap);
    scratch.trim(false);
    assert_eq!(scratch.block_deferred_align.capacity(), 0);
    assert_eq!(scratch.block_oof_indices.capacity(), 0);
    assert_eq!(scratch.heap_bytes(), 0);

    // Active trim shrinks an oversized spike down toward the active floor when peak is small.
    scratch.block_deferred_align.reserve(128);
    scratch.block_oof_indices.reserve(128);
    scratch.block_deferred_align.push(DeferredAlignChild::default());
    scratch.block_oof_indices.push(1);
    scratch.note_block_peaks();
    scratch.clear_transient();
    scratch.trim(false);
    assert!(scratch.block_deferred_align.capacity() >= 16);
    assert!(scratch.block_deferred_align.capacity() < 128);
    assert!(scratch.block_oof_indices.capacity() >= 16);
    assert!(scratch.block_oof_indices.capacity() < 128);

    // Idle-rest trim releases both buffers immediately.
    scratch.trim(true);
    assert_eq!(scratch.block_deferred_align.capacity(), 0);
    assert_eq!(scratch.block_oof_indices.capacity(), 0);
    assert_eq!(scratch.heap_bytes(), 0);

    // Dropping an incomplete `LayoutSolver` clears both transient block vectors.
    let mut st = LayoutStore::new();
    let mut measure = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    {
        let solver = LayoutSolver {
            store: &mut st,
            measure: &mut measure,
            leaf_parent_independent: false,
            computed_nodes: 0,
            completed: false,
        };
        solver.store.scratch.block_deferred_align.push(DeferredAlignChild::default());
        solver.store.scratch.block_oof_indices.push(3);
    }
    assert!(st.scratch.block_deferred_align.is_empty());
    assert!(st.scratch.block_oof_indices.is_empty());
}

#[test]
fn components_to_track_def_exact_capacity_and_clamping() {
    let flatten = |comps: Vec<GridTemplateComponent>| {
        let mut raw = Style::DEFAULT;
        raw.grid_template_columns = comps;
        LayoutStyle::from_style(raw).grid_style().and_then(|g| g.cols.clone())
    };
    let t1 = GridTrack::fixed(10.0);
    let t2 = GridTrack::fixed(20.0);
    let t3 = GridTrack::fr(1.0);

    assert_eq!(flatten(Vec::new()), None);
    assert_eq!(flatten(vec![repeat(RepetitionCount::Count(0), vec![t1, t2])]), None);
    assert_eq!(
        flatten(vec![
            repeat(RepetitionCount::Count(u16::MAX), Vec::new()),
            repeat(RepetitionCount::AutoFit, Vec::new()),
            repeat(RepetitionCount::AutoFill, Vec::new()),
        ]),
        None,
    );

    assert!(matches!(
        flatten(vec![repeat(RepetitionCount::AutoFit, vec![minmax(t1, t3)])]),
        Some(TrackDef::AutoRepeat { mode: AutoRepeatMode::AutoFit, min_px, share })
            if min_px == 10.0 && share == 1.0
    ));

    let mixed = flatten(vec![
        GridTemplateComponent::Single(t1),
        repeat(RepetitionCount::Count(0), vec![t3]),
        repeat(RepetitionCount::Count(4), Vec::new()),
        repeat(RepetitionCount::Count(2), vec![t2, t3]),
        repeat(RepetitionCount::AutoFit, vec![t1, t2]),
        repeat(RepetitionCount::AutoFill, vec![t3, t1]),
    ]);
    assert_eq!(
        mixed,
        Some(TrackDef::Explicit(vec![t1, t2, t3, t2, t3, t1, t2, t3, t1].into_boxed_slice())),
    );

    for n in [MAX_GRID_TRACKS - 1, MAX_GRID_TRACKS, MAX_GRID_TRACKS + 1] {
        let Some(TrackDef::Explicit(tracks)) =
            flatten(vec![GridTemplateComponent::Single(t1); n])
        else {
            panic!("expected explicit track definition for n = {n}");
        };
        assert_eq!(tracks.len(), n.min(MAX_GRID_TRACKS));
    }

    let Some(TrackDef::Explicit(clamped)) = flatten(vec![
        GridTemplateComponent::Single(t1),
        repeat(RepetitionCount::Count(u16::MAX), vec![t2, t3, t1]),
    ]) else {
        panic!("expected clamped explicit track definition");
    };
    assert_eq!(clamped.len(), MAX_GRID_TRACKS);
    assert_eq!(clamped[0], t1);
    assert_eq!(clamped[MAX_GRID_TRACKS - 1], [t2, t3, t1][(MAX_GRID_TRACKS - 2) % 3]);
}

#[test]
fn splice_parked_subtree_dirty_bitset_boundaries() {
    let mut node_style = LayoutStyle::default();
    node_style.set_size(Size::new(length(10.0), length(10.0)));

    let mut snap_store = LayoutStore::new();
    snap_store.begin_commit();
    let leaf = add_node(&mut snap_store, 1, node_style.clone(), &[]);
    snap_store.finish_flatten();
    snap_store.compute_layout(leaf, Size::MAX_CONTENT, |inp, _, s| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    let warm_snap = snap_store.snapshot_parked_slot(leaf);
    assert!(!warm_snap.cache.is_empty());

    for len in [512usize, 513, 2048, 2049] {
        let styles = vec![node_style.clone(); len];
        let child_ends = vec![(len - 1) as u32; len];
        let children: Vec<u32> = (1..len as u32).collect();

        for dirty_idx in [None, Some(len - 1)] {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut nodes: Vec<(u64, SlotId)> =
                (0..len).map(|i| (i as u64 + 1, SlotId(0))).collect();
            let mut warm = vec![warm_snap; len];
            if let Some(idx) = dirty_idx {
                warm[idx].cache = CompactCache::new();
            }
            let (root, dirty) = st.splice_parked_subtree(
                &mut nodes,
                0,
                &styles,
                &[],
                &child_ends,
                &children,
                Some(&warm),
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
            assert_eq!(root, nodes[0].1);
            assert_ne!(nodes[len - 1].1, root);
            assert_eq!(dirty, dirty_idx.is_some(), "len={len}, dirty_idx={dirty_idx:?}");
            st.finish_flatten();
        }
    }
}
