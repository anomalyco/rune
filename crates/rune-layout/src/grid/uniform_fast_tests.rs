//! Unit and parity tests for the fused `UniformGrid` validation, bloom-masked dirty set, and
//! `ComputeSize` -> `PerformLayout` child-proof reuse.

use crate::compute_leaf_layout;
use crate::geom::{AvailableSpace, Line, Rect, Size};
use crate::length::{GridTrack, auto, length};
use crate::store::uniform::{
    MAX_UNIFORM_GRID_DIRTY, UniformDirtyEvent, UniformDirtyState, UniformGridCache,
};
use crate::store::{LayoutStore, SlotId};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContent, AlignItems, AlignSelf, Baselines, FlexDirection, JustifyContent, JustifySelf,
    LayoutInput, LayoutOutput, Position, RequestedAxis, RunMode, SizingMode,
};

use super::{
    DirtyValidation, UniformAttempt, enter_compute_size, resolve_uniform_header,
    scan_cached_oof_children, validate_all_children, validate_dirty_slice,
};

fn approx(a: f32, b: f32, label: &str) {
    assert!((a - b).abs() <= 1e-3, "{label}: expected {b}, got {a} (diff {})", (a - b).abs());
}

fn assert_parity(fast: &LayoutStore, reference: &LayoutStore, slots: &[SlotId], ctx: &str) {
    for (i, &id) in slots.iter().enumerate() {
        let fb = fast.box_layout(id);
        let rb = reference.box_layout(id);
        approx(fb.x, rb.x, &format!("{ctx}[{i}].x"));
        approx(fb.y, rb.y, &format!("{ctx}[{i}].y"));
        approx(fb.w, rb.w, &format!("{ctx}[{i}].w"));
        approx(fb.h, rb.h, &format!("{ctx}[{i}].h"));
        for side in 0..4 {
            approx(fb.inset[side], rb.inset[side], &format!("{ctx}[{i}].inset[{side}]"));
        }
        let fc = fast.content_size(id);
        let rc = reference.content_size(id);
        approx(fc.width, rc.width, &format!("{ctx}[{i}].content.w"));
        approx(fc.height, rc.height, &format!("{ctx}[{i}].content.h"));
        match (fast.first_baseline(id), reference.first_baseline(id)) {
            (Some(fb), Some(rb)) => approx(fb, rb, &format!("{ctx}[{i}].first_baseline")),
            (None, None) => {}
            (fb, rb) => panic!("{ctx}[{i}].first_baseline: expected {rb:?}, got {fb:?}"),
        }
    }
}

fn compute_size_input() -> LayoutInput {
    LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size { width: false, height: false },
        parent_size: Size::NONE,
        available_space: Size::MAX_CONTENT,
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

fn base_cell() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_align_self(Some(AlignSelf::START));
    s.set_justify_self(Some(JustifySelf::START));
    s
}

fn sync_wrapped_grid_open(
    st: &mut LayoutStore,
    count: usize,
    root_width: Option<f32>,
    root_align: AlignItems,
    grid_style: LayoutStyle,
    mut cfg_cell: impl FnMut(usize, &mut LayoutStyle) -> Option<u64>,
) -> (SlotId, SlotId, SlotId, Vec<SlotId>) {
    st.begin_commit();
    let mut kids = Vec::with_capacity(count);
    let mut grid_dirty = false;
    for i in 0..count {
        let m = st.begin_children();
        let mut s = base_cell();
        let hash = cfg_cell(i, &mut s);
        let (id, d) = st.sync_node(100 + i as u64, 10 + i as u32, s, hash, false, m, false);
        grid_dirty |= d;
        kids.push(id);
    }
    let gm = st.begin_children();
    for &c in &kids {
        st.push_child(c);
    }
    let (grid, gd) = st.sync_node(2, 1, grid_style, None, false, gm, grid_dirty);
    let sm = st.begin_children();
    let mut ss = LayoutStyle::rune_base(FlexDirection::Row);
    ss.set_size(Size::new(length(20.0), length(10.0)));
    let (sib, sd) = st.sync_node(3, 2, ss, None, false, sm, false);
    let rm = st.begin_children();
    st.push_child(grid);
    st.push_child(sib);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_align_items(root_align);
    if let Some(w) = root_width {
        rs.set_width(length(w));
    }
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, gd || sd);
    (root, grid, sib, kids)
}

fn sync_wrapped_grid(
    st: &mut LayoutStore,
    count: usize,
    root_width: Option<f32>,
    root_align: AlignItems,
    grid_style: LayoutStyle,
    cfg_cell: impl FnMut(usize, &mut LayoutStyle) -> Option<u64>,
) -> (SlotId, SlotId, SlotId, Vec<SlotId>) {
    let out = sync_wrapped_grid_open(st, count, root_width, root_align, grid_style, cfg_cell);
    st.finish_flatten();
    out
}

fn leaf_measure(inp: LayoutInput, ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    let idx = ctx.unwrap_or(0);
    let w = 12.0 + (idx % 7) as f32 * 2.0;
    let h = 10.0 + (idx % 5) as f32 * 2.0;
    let out = compute_leaf_layout(inp, st, |_, _| Size::new(w, h));
    LayoutOutput::from_sizes_and_baselines(
        out.size,
        out.scrollable_overflow_rect,
        Baselines::from_first(Some((h * 0.5).floor())),
    )
}

#[test]
fn dirty_state_bloom_mask_collisions_and_overflow() {
    let mut state = UniformDirtyState::Clean;
    assert!(state.all_children_validated());
    assert_eq!(state.dirty_slice(), Some(&[][..]));

    // Mod-64 colliding ordinals (0, 64, 128) must all be retained and deduplicated accurately.
    state.step(UniformDirtyEvent::MarkChild(0));
    state.step(UniformDirtyEvent::MarkChild(64));
    state.step(UniformDirtyEvent::MarkChild(0));
    state.step(UniformDirtyEvent::MarkChild(128));
    state.step(UniformDirtyEvent::MarkChild(64));
    assert_eq!(state.dirty_slice(), Some(&[0, 64, 128][..]));
    assert!(!state.all_children_validated());
    match &state {
        UniformDirtyState::Dirty { len, validated, mask, .. } => {
            assert_eq!(*len, 3);
            assert!(!*validated);
            assert_eq!(*mask, 1u64);
        }
        other => panic!("expected Dirty, got {other:?}"),
    }

    // Duplicate MarkChild must clear `validated` so a re-mutated cell is re-checked.
    state.mark_validated();
    assert!(state.all_children_validated());
    state.step(UniformDirtyEvent::MarkChild(64));
    assert!(!state.all_children_validated());
    assert_eq!(state.dirty_slice(), Some(&[0, 64, 128][..]));

    // Filling to MAX_UNIFORM_GRID_DIRTY (64) keeps Dirty; duplicates do not overflow; 65th does.
    let mut full = UniformDirtyState::Clean;
    for i in 0..MAX_UNIFORM_GRID_DIRTY as u32 {
        full.step(UniformDirtyEvent::MarkChild(i));
    }
    assert_eq!(full.dirty_slice().map(<[u32]>::len), Some(MAX_UNIFORM_GRID_DIRTY));
    for i in 0..MAX_UNIFORM_GRID_DIRTY as u32 {
        full.step(UniformDirtyEvent::MarkChild(i));
    }
    assert_eq!(full.dirty_slice().map(<[u32]>::len), Some(MAX_UNIFORM_GRID_DIRTY));
    full.step(UniformDirtyEvent::MarkChild(64));
    assert_eq!(full, UniformDirtyState::Overflow);
    assert!(!full.all_children_validated());
    assert_eq!(full.dirty_slice(), None);

    // Prevalidated drops to Overflow on MarkChild (never Dirty) and on Overflow.
    let mut pre = UniformDirtyState::Prevalidated;
    assert!(pre.is_prevalidated());
    assert!(pre.all_children_validated());
    assert_eq!(pre.dirty_slice(), None);
    pre.step(UniformDirtyEvent::MarkChild(5));
    assert_eq!(pre, UniformDirtyState::Overflow);
    pre.mark_validated();
    assert_eq!(pre, UniformDirtyState::Prevalidated);
    pre.step(UniformDirtyEvent::Overflow);
    assert_eq!(pre, UniformDirtyState::Overflow);
}

#[test]
fn parity_cold_resize_and_prevalidated_proof_invalidation() {
    let mut fast = LayoutStore::new();
    let mut reference = LayoutStore::new();
    reference.set_retain_grid_info(true);

    let make_gs = || {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(40.0, 0.0); 4]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        gs.set_justify_content(JustifyContent::CENTER);
        gs.set_align_content(AlignContent::CENTER);
        gs
    };

    let (rf, gf, sf, kf) = sync_wrapped_grid(&mut fast, 12, Some(240.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    let (rr, gr, sr, kr) = sync_wrapped_grid(&mut reference, 12, Some(240.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    assert_eq!((rf, gf, sf), (rr, gr, sr));
    let key = gf.0 as u64;

    // Cold ComputeSize records a Prevalidated child-proof marker with non-finite overflow.
    let m = fast.meta[gf.0 as usize];
    let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), 12).unwrap();
    assert!(matches!(
        enter_compute_size(&mut fast, key, m.child_start as usize, 12, &hdr),
        UniformAttempt::Entered(None, _)
    ));
    let ug = fast.uniform_grids.get(&key).expect("prevalidated cache entry");
    assert!(ug.dirty.is_prevalidated());
    assert!(!ug.overflow.finite);
    assert_eq!(ug.dirty.dirty_slice(), None);

    // Mutating a child before PerformLayout transitions Prevalidated -> Overflow, then evicts on bail-out.
    sync_wrapped_grid(&mut fast, 12, Some(240.0), AlignItems::STRETCH, make_gs(), |i, s| {
        if i == 5 {
            s.set_align_self(Some(AlignSelf::BASELINE));
        }
        Some(1)
    });
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Overflow);
    sync_wrapped_grid(&mut reference, 12, Some(240.0), AlignItems::STRETCH, make_gs(), |i, s| {
        if i == 5 {
            s.set_align_self(Some(AlignSelf::BASELINE));
        }
        Some(1)
    });
    let mut all = vec![rf, gf, sf];
    all.extend_from_slice(&kf);
    assert_eq!(kf, kr);
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(!fast.uniform_grids.contains_key(&key));
    assert_parity(&fast, &reference, &all, "prevalidated-invalidated");

    // Restore valid children, run cold solve, then stretch-resize parent across 240 -> 360 -> 200
    // without changing `grid`'s own style so the warm `Clean` entry persists across `sig` changes.
    for (step, w) in [240.0, 360.0, 200.0].into_iter().enumerate() {
        sync_wrapped_grid(&mut fast, 12, Some(w), AlignItems::STRETCH, make_gs(), |_, _| Some(2));
        sync_wrapped_grid(&mut reference, 12, Some(w), AlignItems::STRETCH, make_gs(), |_, _| Some(2));
        if step > 0 {
            assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean);
        }
        let avail = Size::new(AvailableSpace::Definite(w), AvailableSpace::MaxContent);
        fast.compute_layout(rf, avail, leaf_measure);
        reference.compute_layout(rr, avail, leaf_measure);
        let ug = fast.uniform_grids.get(&key).unwrap();
        assert_eq!(ug.dirty, UniformDirtyState::Clean);
        approx(f32::from_bits(ug.sig.outer_w_bits), w, &format!("resize-sig-{w}"));
        assert_parity(&fast, &reference, &all, &format!("resize-{w}"));
    }
}

#[test]
fn parity_incremental_dirty_1_to_65_and_mod64_collisions() {
    const COUNT: usize = 80;
    let mut fast = LayoutStore::new();
    let mut reference = LayoutStore::new();
    reference.set_retain_grid_info(true);

    let make_gs = || {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(24.0, 0.0); 8]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(18.0)]);
        gs
    };
    let solve_with_hashes = |st: &mut LayoutStore, root: SlotId, hashes: &[u64; COUNT]| {
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let ord = ctx.and_then(|c| c.checked_sub(10)).unwrap_or(0).min(COUNT - 1);
            let hv = hashes[ord];
            let w = 10.0 + ((hv + ord as u64) % 11) as f32;
            let h = 8.0 + ((hv * 3 + ord as u64) % 9) as f32;
            let out = compute_leaf_layout(inp, s, |_, _| Size::new(w, h));
            LayoutOutput::from_sizes_and_baselines(
                out.size,
                out.scrollable_overflow_rect,
                Baselines::from_first(Some((h * 0.5).floor())),
            )
        });
    };
    let mut hashes = [1u64; COUNT];
    let (rf, gf, sf, kf) = sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    let (rr, gr, sr, kr) = sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    assert_eq!((rf, gf, sf), (rr, gr, sr));
    assert_eq!(kf, kr);
    let mut all = vec![rf, gf, sf];
    all.extend_from_slice(&kf);
    let key = gf.0 as u64;

    solve_with_hashes(&mut fast, rf, &hashes);
    solve_with_hashes(&mut reference, rr, &hashes);
    assert_parity(&fast, &reference, &all, "inc-cold");

    // Two commits before solving: mod-64 collision (0 and 64), prevalidation, then duplicate 0.
    hashes[0] = 2;
    hashes[64] = 5;
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty.dirty_slice(), Some(&[0, 64][..]));
    let m = fast.meta[gf.0 as usize];
    let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), COUNT).unwrap();
    assert!(matches!(
        enter_compute_size(&mut fast, key, m.child_start as usize, COUNT, &hdr),
        UniformAttempt::Entered(None, _)
    ));
    assert!(fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());

    hashes[0] = 7;
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
    let ug = fast.uniform_grids.get(&key).unwrap();
    assert_eq!(ug.dirty.dirty_slice(), Some(&[0, 64][..]));
    assert!(!ug.dirty.all_children_validated());

    solve_with_hashes(&mut fast, rf, &hashes);
    solve_with_hashes(&mut reference, rr, &hashes);
    assert_parity(&fast, &reference, &all, "inc-mod64");

    // Exercise 1..=65 dirty counts in one commit per batch (64 stays Dirty, 65 overflows).
    for (step, dirty_n) in [1usize, 17, 63, 64, 65].into_iter().enumerate() {
        let next_h = 10 + step as u64;
        for h in hashes.iter_mut().take(dirty_n) {
            *h = next_h;
        }
        sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
        sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |i, _| Some(hashes[i]));
        let dirty = &fast.uniform_grids.get(&key).unwrap().dirty;
        if dirty_n <= MAX_UNIFORM_GRID_DIRTY {
            assert_eq!(dirty.dirty_slice().map(<[u32]>::len), Some(dirty_n));
        } else {
            assert_eq!(*dirty, UniformDirtyState::Overflow);
        }
        solve_with_hashes(&mut fast, rf, &hashes);
        solve_with_hashes(&mut reference, rr, &hashes);
        assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean);
        assert_parity(&fast, &reference, &all, &format!("inc-{dirty_n}"));
    }
}

#[test]
fn parity_oof_eviction_baseline_bailout_and_tail_scan() {
    const COUNT: usize = 16;
    let mut fast = LayoutStore::new();
    let mut reference = LayoutStore::new();
    reference.set_retain_grid_info(true);

    let make_gs = || {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(40.0, 0.0); 4]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        gs
    };
    let (rf, gf, sf, kf) = sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |_, _| Some(1));
    let (rr, gr, sr, kr) = sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |_, _| Some(1));
    assert_eq!((rf, gf, sf), (rr, gr, sr));
    assert_eq!(kf, kr);
    let mut all = vec![rf, gf, sf];
    all.extend_from_slice(&kf);
    let key = gf.0 as u64;

    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(fast.uniform_grids.contains_key(&key));

    // (a) Baseline bail-out at k = 3 with no OOF tail -> evicted, no detailed_grid_info.
    let cfg_baseline = |i: usize, s: &mut LayoutStyle| {
        if i == 3 {
            s.set_align_self(Some(AlignSelf::BASELINE));
        }
        Some(1)
    };
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), cfg_baseline);
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), cfg_baseline);
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(!fast.uniform_grids.contains_key(&key));
    assert!(fast.detailed_grid_info(gf).is_none());
    assert_parity(&fast, &reference, &all, "baseline-only");

    // (b) Baseline at k = 3 plus Position::Absolute at k = 12 -> tail scan reports has_oof = true.
    let cfg_base_oof = |i: usize, s: &mut LayoutStyle| {
        if i == 3 {
            s.set_align_self(Some(AlignSelf::BASELINE));
        } else if i == 12 {
            s.set_position(Position::Absolute);
            s.set_inset(Rect { left: length(8.0), top: length(6.0), right: auto(), bottom: auto() });
        }
        Some(1)
    };
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), cfg_base_oof);
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), cfg_base_oof);
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(!fast.uniform_grids.contains_key(&key));
    assert!(fast.detailed_grid_info(gf).is_some());
    assert_parity(&fast, &reference, &all, "baseline-plus-oof");

    // Direct slice helper checks: Baseline followed by Absolute in dirty slice, and OOB fallback.
    let m = fast.meta[gf.0 as usize];
    let start = m.child_start as usize;
    assert_eq!(
        validate_dirty_slice(&fast.curr_children[start..start + COUNT], &fast.styles, &[0, 3, 12]),
        DirtyValidation::Invalid { has_oof: true },
    );
    assert_eq!(
        validate_dirty_slice(&fast.curr_children[start..start + COUNT], &fast.styles, &[0, 3, 999]),
        DirtyValidation::Invalid { has_oof: true },
    );
    assert_eq!(
        validate_dirty_slice(&fast.curr_children[start..start + COUNT], &fast.styles, &[0, 999]),
        DirtyValidation::OutOfBounds,
    );
    assert_eq!(
        validate_all_children(&fast.curr_children[start..start + COUNT], &fast.styles),
        Some(true),
    );

    // (c) Hidden + Absolute at k = 7 matches grid_has_oof_children (has_oof = true).
    let cfg_hidden_oof = |i: usize, s: &mut LayoutStyle| {
        if i == 7 {
            s.set_hidden(true);
            s.set_position(Position::Absolute);
        } else {
            s.set_position(Position::Static);
        }
        Some(1)
    };
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), cfg_hidden_oof);
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), cfg_hidden_oof);
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(!fast.uniform_grids.contains_key(&key));
    assert!(fast.detailed_grid_info(gf).is_some());
    assert_parity(&fast, &reference, &all, "hidden-oof");

    // (d) Flip back to uniform -> re-enters cache, then flip warm cell 11 to Position::Absolute.
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), |_, _| Some(1));
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), |_, _| Some(1));
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(fast.uniform_grids.contains_key(&key));
    assert_parity(&fast, &reference, &all, "restored-uniform");

    let cfg_warm_oof = |i: usize, s: &mut LayoutStyle| {
        if i == 11 {
            s.set_position(Position::Absolute);
            s.set_inset(Rect { left: length(4.0), top: length(2.0), right: auto(), bottom: auto() });
        }
        Some(1)
    };
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, make_gs(), cfg_warm_oof);
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, make_gs(), cfg_warm_oof);
    assert!(!fast.uniform_grids.contains_key(&key));
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert!(fast.detailed_grid_info(gf).is_some());
    assert_parity(&fast, &reference, &all, "warm-to-oof");

    // (e) Re-warm, then test SpaceBetween / AlignItems::BASELINE evicting Prevalidated on PerformLayout.
    let mut sb = make_gs();
    sb.set_width(length(240.0));
    sb.set_justify_content(JustifyContent::SPACE_BETWEEN);
    sb.set_align_items(AlignItems::BASELINE);
    sync_wrapped_grid(&mut fast, COUNT, None, AlignItems::START, sb.clone(), |_, _| Some(1));
    sync_wrapped_grid(&mut reference, COUNT, None, AlignItems::START, sb, |_, _| Some(1));
    let start = fast.meta[gf.0 as usize].child_start as usize;
    let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), COUNT).unwrap();
    fast.uniform_grids.insert(key, UniformGridCache::prevalidated(hdr.sig));
    assert!(!scan_cached_oof_children(&mut fast, key, start, COUNT, false));
    assert!(fast.uniform_grids.contains_key(&key));
    assert!(!scan_cached_oof_children(&mut fast, key, start, COUNT, true));
    assert!(!fast.uniform_grids.contains_key(&key));
    fast.compute_layout(rf, Size::MAX_CONTENT, leaf_measure);
    reference.compute_layout(rr, Size::MAX_CONTENT, leaf_measure);
    assert_parity(&fast, &reference, &all, "space-between-baseline");

    // (f) OOB ordinal in cached Dirty entry evicts and returns true full-scan OOF result (false here).
    let start = fast.meta[gf.0 as usize].child_start as usize;
    let mut indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
    indices[0] = 999;
    let mut cache = UniformGridCache::prevalidated(hdr.sig);
    cache.dirty = UniformDirtyState::Dirty { len: 1, validated: false, mask: 1u64 << (999 & 63), indices };
    fast.uniform_grids.insert(key, cache);
    assert!(!scan_cached_oof_children(&mut fast, key, start, COUNT, false));
    assert!(!fast.uniform_grids.contains_key(&key));
}

fn const_leaf_measure(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    let out = compute_leaf_layout(inp, st, |_, _| Size::new(16.0, 12.0));
    LayoutOutput::from_sizes_and_baselines(
        out.size,
        out.scrollable_overflow_rect,
        Baselines::from_first(Some(6.0)),
    )
}

fn sync_partial_cell1_and_root(
    st: &mut LayoutStore,
    root: SlotId,
    grid: SlotId,
    sib: SlotId,
    kids: &[SlotId],
    grid_style: LayoutStyle,
    cell1_style: LayoutStyle,
    cell1_hash: u64,
    root_width: f32,
) {
    st.begin_partial_commit([root, grid, kids[1]]);
    let m1 = st.begin_children();
    let (c1, d1) = st.sync_node(101, 11, cell1_style, Some(cell1_hash), false, m1, false);
    assert_eq!(c1, kids[1]);
    let gm = st.begin_children();
    for &c in kids {
        st.push_child(c);
    }
    let (g2, gd) = st.sync_node(2, 1, grid_style, None, false, gm, d1);
    assert_eq!(g2, grid);
    let rm = st.begin_children();
    st.push_child(grid);
    st.push_child(sib);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_align_items(AlignItems::STRETCH);
    rs.set_width(length(root_width));
    let (r2, _) = st.sync_node(1, 0, rs, None, false, rm, gd);
    assert_eq!(r2, root);
}

#[test]
fn rollback_removes_newly_created_uniform_entries_on_full_and_partial_abort() {
    let make_gs = || {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(40.0, 0.0); 2]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        gs.set_justify_content(JustifyContent::CENTER);
        gs
    };
    let abs_cell = |i: usize, s: &mut LayoutStyle| {
        if i == 1 {
            s.set_position(Position::Absolute);
            s.set_inset(Rect { left: length(10.0), top: length(8.0), right: auto(), bottom: auto() });
        }
        Some(1)
    };
    let rel_cell = |i: usize, s: &mut LayoutStyle| {
        if i == 1 {
            s.set_position(Position::Relative);
        }
        Some(1)
    };

    for is_partial in [false, true] {
        for probe_only in [false, true] {
            let tag = format!("partial={is_partial}-probe={probe_only}");
            let mut fast = LayoutStore::new();
            let mut reference = LayoutStore::new();
            reference.set_retain_grid_info(true);

            let (rf, gf, sf, kf) =
                sync_wrapped_grid(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), abs_cell);
            let (rr, gr, sr, kr) =
                sync_wrapped_grid(&mut reference, 4, Some(200.0), AlignItems::STRETCH, make_gs(), abs_cell);
            assert_eq!((rf, gf, sf), (rr, gr, sr));
            assert_eq!(kf, kr);
            let mut all = vec![rf, gf, sf];
            all.extend_from_slice(&kf);
            let key = gf.0 as u64;

            let a200 = Size::new(AvailableSpace::Definite(200.0), AvailableSpace::MaxContent);
            fast.compute_layout(rf, a200, const_leaf_measure);
            reference.compute_layout(rr, a200, const_leaf_measure);
            fast.clear_box_written();
            reference.clear_box_written();
            assert!(!fast.uniform_grids.contains_key(&key), "{tag}: initial abs must not cache");
            assert!(fast.detailed_grid_info(gf).is_some(), "{tag}: initial abs keeps detail");

            // Tentative commit flips absolute child 1 -> relative and resizes root to 280.
            let mut c1_rel = base_cell();
            c1_rel.set_position(Position::Relative);
            if is_partial {
                sync_partial_cell1_and_root(&mut fast, rf, gf, sf, &kf, make_gs(), c1_rel, 1, 280.0);
            } else {
                sync_wrapped_grid_open(&mut fast, 4, Some(280.0), AlignItems::STRETCH, make_gs(), rel_cell);
                fast.stage_unvisited_retire();
            }

            if probe_only {
                let m = fast.meta[gf.0 as usize];
                let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), 4).unwrap();
                assert!(matches!(
                    enter_compute_size(&mut fast, key, m.child_start as usize, 4, &hdr),
                    UniformAttempt::Entered(None, _)
                ));
                assert!(fast.uniform_grids.get(&key).unwrap().dirty.is_prevalidated(), "{tag}");
            } else {
                let a280 = Size::new(AvailableSpace::Definite(280.0), AvailableSpace::MaxContent);
                fast.compute_layout(rf, a280, const_leaf_measure);
                assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean, "{tag}");
            }

            if is_partial {
                fast.abort_partial_commit();
            } else {
                fast.abort_full_commit();
            }
            assert!(!fast.uniform_grids.contains_key(&key), "{tag}: abort must remove new cache entry");

            // Re-solve at original width and at a new width (different `sig`, bypassing CompactCache).
            fast.compute_layout(rf, a200, const_leaf_measure);
            assert!(!fast.uniform_grids.contains_key(&key), "{tag}: restored abs must not re-enter");
            assert!(fast.detailed_grid_info(gf).is_some(), "{tag}: restored abs keeps detail");
            assert_parity(&fast, &reference, &all, &format!("{tag}-restored-200"));

            sync_wrapped_grid(&mut fast, 4, Some(320.0), AlignItems::STRETCH, make_gs(), abs_cell);
            sync_wrapped_grid(&mut reference, 4, Some(320.0), AlignItems::STRETCH, make_gs(), abs_cell);
            let a320 = Size::new(AvailableSpace::Definite(320.0), AvailableSpace::MaxContent);
            fast.compute_layout(rf, a320, const_leaf_measure);
            reference.compute_layout(rr, a320, const_leaf_measure);
            assert!(!fast.uniform_grids.contains_key(&key), "{tag}: resized abs must not re-enter");
            assert!(fast.detailed_grid_info(gf).is_some(), "{tag}: resized abs keeps detail");
            assert_parity(&fast, &reference, &all, &format!("{tag}-resized-320"));
        }
    }
}

#[test]
fn rollback_restores_preexisting_dirty_overflow_and_clean_entries() {
    let make_gs = || {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(40.0, 0.0); 2]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        gs
    };
    let mut fast = LayoutStore::new();
    let mut reference = LayoutStore::new();
    reference.set_retain_grid_info(true);

    let (rf, gf, sf, kf) =
        sync_wrapped_grid(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    let (rr, _, _, _) =
        sync_wrapped_grid(&mut reference, 4, Some(200.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    let mut all = vec![rf, gf, sf];
    all.extend_from_slice(&kf);
    let key = gf.0 as u64;
    let a200 = Size::new(AvailableSpace::Definite(200.0), AvailableSpace::MaxContent);
    fast.compute_layout(rf, a200, const_leaf_measure);
    reference.compute_layout(rr, a200, const_leaf_measure);
    fast.clear_box_written();
    reference.clear_box_written();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean);

    // (a) Pre-existing Clean evicted via set_style_and_mark_ancestors inside full commit -> restored.
    fast.begin_commit();
    let mut abs_s = base_cell();
    abs_s.set_position(Position::Absolute);
    fast.set_style_and_mark_ancestors(kf[1], abs_s, [gf, rf]);
    assert!(!fast.uniform_grids.contains_key(&key));
    fast.abort_full_commit();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean);

    // (b) Pre-existing Dirty { validated: false } with un-solved Baseline cell 1.
    let baseline_cell = |i: usize, s: &mut LayoutStyle| {
        if i == 1 {
            s.set_align_self(Some(AlignSelf::BASELINE));
        }
        Some(1)
    };
    sync_wrapped_grid(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), baseline_cell);
    sync_wrapped_grid(&mut reference, 4, Some(200.0), AlignItems::STRETCH, make_gs(), baseline_cell);
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty.dirty_slice(), Some(&[1][..]));
    assert!(!fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());

    // Full abort after tentatively fixing cell 1 and solving to Clean restores Dirty { validated: false }.
    fast.clear_box_written();
    sync_wrapped_grid_open(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    fast.stage_unvisited_retire();
    fast.compute_layout(rf, a200, const_leaf_measure);
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Clean);
    fast.abort_full_commit();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty.dirty_slice(), Some(&[1][..]));
    assert!(!fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());

    // Partial abort after tentatively fixing cell 1 and marking validated via enter_compute_size.
    fast.clear_box_written();
    sync_partial_cell1_and_root(&mut fast, rf, gf, sf, &kf, make_gs(), base_cell(), 1, 200.0);
    let m = fast.meta[gf.0 as usize];
    let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), 4).unwrap();
    assert!(matches!(
        enter_compute_size(&mut fast, key, m.child_start as usize, 4, &hdr),
        UniformAttempt::Entered(None, _)
    ));
    assert!(fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());
    fast.abort_partial_commit();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty.dirty_slice(), Some(&[1][..]));
    assert!(!fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());

    // Solving now must see the restored Baseline cell 1 and match reference.
    fast.compute_layout(rf, a200, const_leaf_measure);
    reference.compute_layout(rr, a200, const_leaf_measure);
    assert!(!fast.uniform_grids.contains_key(&key));
    assert_parity(&fast, &reference, &all, "dirty-baseline-restored");

    // (c) Empty-scope partial abort restores Dirty { validated: false } and full abort restores Overflow.
    sync_wrapped_grid(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), |_, _| Some(1));
    fast.compute_layout(rf, a200, const_leaf_measure);
    sync_wrapped_grid(&mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(), |i, _| {
        Some(if i == 1 { 2 } else { 1 })
    });
    assert!(!fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());
    fast.clear_box_written();
    fast.begin_partial_commit([]);
    let m = fast.meta[gf.0 as usize];
    let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), 4).unwrap();
    assert!(matches!(
        enter_compute_size(&mut fast, key, m.child_start as usize, 4, &hdr),
        UniformAttempt::Entered(None, _)
    ));
    assert!(fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());
    fast.abort_partial_commit();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty.dirty_slice(), Some(&[1][..]));
    assert!(!fast.uniform_grids.get(&key).unwrap().dirty.all_children_validated());

    let mut narrow = base_cell();
    narrow.set_width(length(14.0));
    fast.set_style_and_mark_ancestors(kf[1], narrow, [gf, rf]);
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Overflow);
    fast.clear_box_written();
    fast.begin_commit();
    assert!(matches!(
        enter_compute_size(&mut fast, key, m.child_start as usize, 4, &hdr),
        UniformAttempt::Entered(None, _)
    ));
    assert!(fast.uniform_grids.get(&key).unwrap().dirty.is_prevalidated());
    fast.abort_full_commit();
    assert_eq!(fast.uniform_grids.get(&key).unwrap().dirty, UniformDirtyState::Overflow);
}

#[test]
fn rollback_partial_unjournaled_set_style_does_not_restore_stale_cache() {
    let make_gs = |jc: JustifyContent| {
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(40.0, 0.0); 2]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        gs.set_justify_content(jc);
        gs
    };
    let make_root = |w: f32| {
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_align_items(AlignItems::STRETCH);
        rs.set_width(length(w));
        rs
    };
    let mut abs_s = base_cell();
    abs_s.set_position(Position::Absolute);
    abs_s.set_inset(Rect { left: length(10.0), top: length(8.0), right: auto(), bottom: auto() });
    let a200 = Size::new(AvailableSpace::Definite(200.0), AvailableSpace::MaxContent);
    let a280 = Size::new(AvailableSpace::Definite(280.0), AvailableSpace::MaxContent);
    let a320 = Size::new(AvailableSpace::Definite(320.0), AvailableSpace::MaxContent);

    for case in 0..4u8 {
        let mut fast = LayoutStore::new();
        let mut reference = LayoutStore::new();
        reference.set_retain_grid_info(true);
        let (rf, gf, sf, kf) = sync_wrapped_grid(
            &mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(JustifyContent::CENTER), |_, _| Some(1),
        );
        let (rr, gr, sr, kr) = sync_wrapped_grid(
            &mut reference, 4, Some(200.0), AlignItems::STRETCH, make_gs(JustifyContent::CENTER), |_, _| Some(1),
        );
        assert_eq!((rf, gf, sf), (rr, gr, sr));
        assert_eq!(kf, kr);
        let mut all = vec![rf, gf, sf];
        all.extend_from_slice(&kf);
        let key = gf.0 as u64;
        fast.compute_layout(rf, a200, const_leaf_measure);
        reference.compute_layout(rr, a200, const_leaf_measure);
        if case == 3 {
            // Dirty child 1 so `enter_compute_size` logs `(key, Some(Dirty { validated: false }))`.
            sync_wrapped_grid(
                &mut fast, 4, Some(200.0), AlignItems::STRETCH, make_gs(JustifyContent::CENTER),
                |i, _| Some(if i == 1 { 2 } else { 1 }),
            );
            sync_wrapped_grid(
                &mut reference, 4, Some(200.0), AlignItems::STRETCH, make_gs(JustifyContent::CENTER),
                |i, _| Some(if i == 1 { 2 } else { 1 }),
            );
        }
        fast.clear_box_written();
        reference.clear_box_written();

        match case {
            0 => {
                // Direct `set_style_and_mark_ancestors` inside `begin_partial_commit([])`.
                fast.begin_partial_commit([]);
            }
            1 | 2 => {
                // Seed `partial.uniform_grid_undo` with `(key, Some(Clean))` first; case 2 also
                // empties `uniform_grids` via a style change on `gf` before the unjournaled mutation.
                fast.begin_partial_commit([rf, gf]);
                let gm = fast.begin_children();
                for &c in &kf {
                    fast.push_child(c);
                }
                let jc = if case == 2 { JustifyContent::START } else { JustifyContent::CENTER };
                fast.sync_node(2, 1, make_gs(jc), None, false, gm, false);
                let rm = fast.begin_children();
                fast.push_child(gf);
                fast.push_child(sf);
                fast.sync_node(1, 0, make_root(280.0), None, false, rm, true);
                if case == 1 {
                    fast.compute_layout(rf, a280, const_leaf_measure);
                } else {
                    assert!(fast.uniform_grids.is_empty());
                }
            }
            _ => {
                // Earlier `ComputeSize` probe promotes `Dirty { validated: false -> true }`.
                fast.begin_partial_commit([]);
                let m = fast.meta[gf.0 as usize];
                let hdr = resolve_uniform_header(&fast.styles[gf.0 as usize], compute_size_input(), 4).unwrap();
                assert!(matches!(
                    enter_compute_size(&mut fast, key, m.child_start as usize, 4, &hdr),
                    UniformAttempt::Entered(None, _)
                ));
            }
        }

        fast.set_style_and_mark_ancestors(kf[1], abs_s.clone(), [gf, rf]);
        fast.abort_partial_commit();
        assert!(!fast.uniform_grids.contains_key(&key), "case {case}: stale entry restored");

        // Mirror the surviving unjournaled `Absolute` style in `reference`, then force a fresh
        // solve at 320.0 (different `sig`, bypassing `CompactCache` without touching `uniform_grids`).
        reference.set_style_and_mark_ancestors(kr[1], abs_s.clone(), [gr, rr]);
        fast.set_style_and_mark_ancestors(rf, make_root(320.0), []);
        reference.set_style_and_mark_ancestors(rr, make_root(320.0), []);
        fast.compute_layout(rf, a320, const_leaf_measure);
        reference.compute_layout(rr, a320, const_leaf_measure);
        assert!(!fast.uniform_grids.contains_key(&key), "case {case}: must stay evicted");
        assert!(fast.detailed_grid_info(gf).is_some(), "case {case}: OOF must retain detail");
        assert_parity(&fast, &reference, &all, &format!("partial-unjournaled-{case}"));
    }

    // `mark_slot_exiting` during `Flattening` overwrites style without journaling; abort must not
    // restore a stale `Clean` entry over the cleared default style.
    let mut st = LayoutStore::new();
    let (r, g, _, _) = sync_wrapped_grid(
        &mut st, 4, Some(200.0), AlignItems::STRETCH, make_gs(JustifyContent::CENTER), |_, _| Some(1),
    );
    st.compute_layout(r, a200, const_leaf_measure);
    st.clear_box_written();
    assert!(st.uniform_grids.contains_key(&(g.0 as u64)));
    st.begin_commit();
    st.mark_slot_exiting(g);
    st.abort_full_commit();
    assert!(!st.uniform_grids.contains_key(&(g.0 as u64)));
}
