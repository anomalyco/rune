//! End-to-end parity tests for in-place `BatchGeomPatch` emission (including `NodeMore` pruning on
//! `transform: Some -> None`, collapsed-bounds transitions, `CHECK_SENT`, `HeadlessCommitTarget`
//! `TreeUpdate` parity, and `BridgeChangeHandler` flags) and `BuildScratch` reuse / `rest()`.

use std::mem::size_of;

use rune_a11y::{
    A11yTree as CanonicalTree, Action, Affine, BridgeChangeHandler, ChangeFlags, Node as AkNode,
    NodeId as AkId, NodeRef, SharedA11yTree,
};
use rune_runtime::a11y::batch::{A11yCommitBatch, RecycledBatchBufs};

use super::*;
use crate::a11y::tree::update::last_geom_patched;
use crate::a11y::tree::{
    BoundsMode, CHECK_SENT, TreeCommitTarget, sync_in_place, update_with_revision,
};

struct RecordingCommitTarget {
    updated: Vec<(AkId, ChangeFlags)>,
}

impl RecordingCommitTarget {
    fn new() -> Self {
        Self { updated: Vec::new() }
    }
}

impl BridgeChangeHandler for RecordingCommitTarget {
    fn node_added(&mut self, _node: &NodeRef<'_>) {}
    fn node_updated(&mut self, _old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
        self.updated.push((new.id(), flags));
    }
    fn focus_moved(&mut self, _old: Option<&NodeRef<'_>>, _new: Option<&NodeRef<'_>>) {}
    fn node_removed(&mut self, _node: &NodeRef<'_>) {}
}

impl TreeCommitTarget for RecordingCommitTarget {
    fn commit_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut CanonicalTree),
        _apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    ) {
        apply_reset(&mut shared.write());
    }

    fn commit_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    ) {
        apply(&mut shared.write(), self);
    }
}

fn find_by_label<'a>(mirror: &'a TreeMirror, label: &str) -> (AkId, &'a AkNode) {
    mirror
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(label))
        .map(|(id, n)| (*id, n))
        .unwrap_or_else(|| panic!("missing node with label {label:?}"))
}

#[test]
fn geom_patch_parity_and_node_more_pruning_under_check_sent() {
    let prev_check = CHECK_SENT.replace(true);
    struct ResetCheck(bool);
    impl Drop for ResetCheck {
        fn drop(&mut self) {
            CHECK_SENT.set(self.0);
        }
    }
    let _guard = ResetCheck(prev_check);

    struct S {
        sidebar_w: LiveValue<f32>,
        box_w: LiveValue<f32>,
        focus_w: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut buttons = col().size(200.0, 200.0);
        for i in 0..8 {
            buttons = buttons.child(
                el().key(format!("btn-{i}"))
                    .role("button")
                    .label(format!("Btn {i}"))
                    .size(120.0, 20.0),
            );
        }
        // Intentionally unkeyed so `Node::author_id` does not allocate `NodeMore`: only
        // `Affine::translate` (when `sidebar_w > 0`) allocates `NodeMore`.
        let panel = col()
            .role("region")
            .label("Panel")
            .size(160.0, 60.0)
            .child(el().key("inner").role("button").label("Inner").size(80.0, 24.0));
        row()
            .key("root")
            .size(800.0, 400.0)
            .child(el().w(0.0).h(400.0).live_width(&s.sidebar_w))
            .child(panel)
            .child(buttons)
            .child(el().key("bar").role("region").label("Bar").w(80.0).h(20.0).live_width(&s.box_w))
            .child(
                el().key("fbtn")
                    .role("button")
                    .label("FocusBtn")
                    .focusable(true)
                    .w(80.0)
                    .h(20.0)
                    .live_width(&s.focus_w),
            )
    }

    let sidebar_w = LiveValue::new(0.0_f32);
    let box_w = LiveValue::new(80.0_f32);
    let focus_w = LiveValue::new(80.0_f32);
    let mut rt = Runtime::new(
        S {
            sidebar_w: sidebar_w.clone(),
            box_w: box_w.clone(),
            focus_w: focus_w.clone(),
        },
        view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let panel_id = find_by_label(&mirror, "Panel").0;
    let bar_id = mirror.by_key("bar").expect("bar").0;
    let fbtn_id = mirror.by_key("fbtn").expect("fbtn").0;
    let (panel_bytes_init, panel_tf_init) = {
        let tree = rt.core().semantic_view().a11y().expect("active");
        let shared = tree.shared.read();
        assert_eq!(shared.tracked_node_heap_bytes(), shared.exact_node_heap_bytes());
        let n = &shared.entry(panel_id).expect("panel entry").node;
        (n.heap_bytes(), n.transform().copied())
    };
    assert_eq!(panel_tf_init, None, "panel at x=0 starts without transform");
    assert!(mirror.by_key("fbtn").expect("fbtn").1.supports_action(Action::Focus));

    // 1. Shift sidebar 0 -> 120 under `BoundsMode::Emit`: panel gains `Affine::translate((120, 0))`
    //    and sibling buttons shift via `BatchGeomPatch` with exact `CHECK_SENT` + mirror parity.
    sidebar_w.set(120.0);
    rt.frame(1.0 / 60.0);
    let (upd_emit, _) = update_with_revision(&mut rt.core_mut().semantic_host(), BoundsMode::Emit)
        .expect("emit update");
    assert!(
        last_geom_patched() >= 9,
        "expected panel + 8 buttons patched in place, got {}",
        last_geom_patched()
    );
    assert!(upd_emit.nodes.iter().any(|(id, _)| *id == panel_id));
    mirror.apply(upd_emit);
    mirror.assert_matches_full(&rt, "emit sidebar shift 0 -> 120");
    let panel_bytes_shifted = {
        let tree = rt.core().semantic_view().a11y().expect("active");
        let shared = tree.shared.read();
        assert_eq!(shared.tracked_node_heap_bytes(), shared.exact_node_heap_bytes());
        let n = &shared.entry(panel_id).expect("panel entry").node;
        assert_eq!(n.transform().copied(), Some(Affine::translate((120.0, 0.0))));
        n.heap_bytes()
    };
    assert!(
        panel_bytes_shifted > panel_bytes_init,
        "setting transform must allocate NodeMore ({panel_bytes_shifted} > {panel_bytes_init})"
    );

    // 2. Shift sidebar back 120 -> 0 under `BoundsMode::ForceFlush`: `transform: Some -> None`
    //    prunes `NodeMore` back to `panel_bytes_init`.
    sidebar_w.set(0.0);
    rt.frame(1.0 / 60.0);
    let (upd_flush, _) =
        update_with_revision(&mut rt.core_mut().semantic_host(), BoundsMode::ForceFlush)
            .expect("force-flush update");
    assert!(last_geom_patched() >= 9);
    mirror.apply(upd_flush);
    mirror.assert_matches_full(&rt, "force-flush sidebar shift 120 -> 0");
    {
        let tree = rt.core().semantic_view().a11y().expect("active");
        let shared = tree.shared.read();
        assert_eq!(shared.tracked_node_heap_bytes(), shared.exact_node_heap_bytes());
        let n = &shared.entry(panel_id).expect("panel entry").node;
        assert_eq!(n.transform(), None);
        assert_eq!(
            n.heap_bytes(),
            panel_bytes_init,
            "clearing transform must prune empty NodeMore back to initial heap_bytes"
        );
    }

    // 3. Collapsed-bounds transitions:
    //    - Non-focusable `bar` collapses 80 -> 0 and expands 0 -> 80 via `BatchGeomPatch`.
    //    - Focusable `fbtn` collapses 80 -> 0 (dropping `Action::Focus`) and expands 0 -> 80
    //      (restoring `Action::Focus`), staying in exact parity under `CHECK_SENT`.
    box_w.set(0.0);
    focus_w.set(0.0);
    rt.frame(1.0 / 60.0);
    let (upd_collapse, _) =
        update_with_revision(&mut rt.core_mut().semantic_host(), BoundsMode::Emit)
            .expect("collapse update");
    assert!(last_geom_patched() >= 1, "non-focusable collapsed bar must use BatchGeomPatch");
    mirror.apply(upd_collapse);
    mirror.assert_matches_full(&rt, "collapse bar and fbtn");
    assert_eq!(mirror.nodes.get(&bar_id).expect("bar").bounds().map(|r| r.width()), Some(0.0));
    assert!(!mirror.nodes.get(&fbtn_id).expect("fbtn").supports_action(Action::Focus));

    box_w.set(80.0);
    focus_w.set(80.0);
    rt.frame(1.0 / 60.0);
    let (upd_expand, _) =
        update_with_revision(&mut rt.core_mut().semantic_host(), BoundsMode::Emit)
            .expect("expand update");
    assert!(last_geom_patched() >= 1, "non-focusable expanded bar must use BatchGeomPatch");
    mirror.apply(upd_expand);
    mirror.assert_matches_full(&rt, "expand bar and fbtn");
    assert!(mirror.nodes.get(&fbtn_id).expect("fbtn").supports_action(Action::Focus));

    // 4. `BridgeChangeHandler` receives `BOUNDS_OR_TRANSFORM` and `changes.moved == true` via
    //    `sync_in_place` when only `BatchGeomPatch`es fire.
    let mut rec = RecordingCommitTarget::new();
    sidebar_w.set(64.0);
    rt.frame(1.0 / 60.0);
    let _ = sync_in_place(
        &mut rt.core_mut().semantic_host(),
        BoundsMode::Emit,
        &mut rec,
        &mut |_| {},
    )
    .expect("sync_in_place");
    assert!(last_geom_patched() >= 9);
    assert!(rec.updated.contains(&(panel_id, ChangeFlags::BOUNDS_OR_TRANSFORM)));
    assert!(crate::a11y::tree::changes(rt.core().semantic_view()).moved);

    // 5. Inspect raw `A11yCommitBatch::Delta` via `prepare_batch_with_bufs`: pure geometry move
    //    produces empty `nodes` and populated `geom_patches`, and recycles `geom_patches`.
    sidebar_w.set(32.0);
    rt.frame(1.0 / 60.0);
    let mut bufs = RecycledBatchBufs::default();
    let mut prepared = link
        .prepare_batch_with_bufs(rt.core_mut(), &mut bufs)
        .expect("prepared geom-patch batch");
    match &prepared.batch {
        A11yCommitBatch::Delta {
            nodes,
            geom_patches,
            ..
        } => {
            assert!(nodes.is_empty(), "expected zero rebuilt nodes, got {}", nodes.len());
            assert!(geom_patches.iter().any(|p| p.id == panel_id));
        }
        _ => panic!("expected A11yCommitBatch::Delta"),
    }
    let mut raw_out = Vec::new();
    let outcome = prepared.batch.commit_to_target_recycling(
        &mut prepared.shared,
        &mut rec,
        Some(&mut raw_out),
        Some(&mut bufs),
    );
    assert!(outcome.changes.moved);
    assert!(raw_out.iter().any(|(id, _)| *id == panel_id));
    assert!(bufs.geom_patches.capacity() > 0 && bufs.geom_patches.is_empty());
}

#[test]
fn build_scratch_reused_accounted_and_freed_on_rest() {
    struct S {
        count: usize,
        tick: usize,
        offset: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col().key("list").size(240.0, 800.0);
        for i in 0..s.count {
            let label = if i == 0 {
                format!("Row 0 ({})", s.tick)
            } else {
                format!("Row {i}")
            };
            list = list.child(el().key(format!("r-{i}")).role("button").label(label).size(120.0, 16.0));
        }
        row()
            .key("root")
            .size(400.0, 800.0)
            .child(el().w(0.0).h(800.0).live_width(&s.offset))
            .child(list)
    }

    let offset = LiveValue::new(0.0_f32);
    let mut rt = Runtime::new(
        S {
            count: 600,
            tick: 0,
            offset: offset.clone(),
        },
        view,
        (400.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Move once to populate `elem_kids`, then remove one item to populate `live_slots`.
    offset.set(20.0);
    rt.frame(1.0 / 60.0);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "populate elem_kids");
    rt.update(|s, tx| {
        s.count = 599;
        s.tick = 1;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "populate live_slots");

    let (warm_caps, warm_bytes) = {
        let tree = rt.core().semantic_view().a11y().expect("active");
        let c = tree.build_scratch.capacities();
        let expected = c[0] * size_of::<u32>()
            + c[1] * size_of::<u32>()
            + c[2] * size_of::<u32>()
            + c[3] * size_of::<AkId>()
            + c[4] * size_of::<(u64, u32)>()
            + c[5] * size_of::<(AkId, AkNode)>()
            + c[6] * size_of::<u64>();
        assert_eq!(tree.build_scratch.heap_bytes(), expected);
        assert!(c[0] >= 600 && c[3] >= 599 && c[4] >= 600 && c[6] >= 599);
        if procwatch::gauges_enabled() {
            assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
        }
        (c, expected)
    };

    // Steady-state removal/edit reuses `build_scratch` without growing `slot_bucket` / `live_slots`.
    rt.update(|s, tx| {
        s.count = 598;
        s.tick = 2;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "reuse scratch");
    let steady_caps = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active")
        .build_scratch
        .capacities();
    assert_eq!(steady_caps[0], warm_caps[0]);
    assert_eq!(steady_caps[4], warm_caps[4]);
    assert_eq!(steady_caps[6], warm_caps[6]);

    // Resting `build_scratch` drops `heap_bytes()` by exact `cur_bytes`.
    {
        let mut host = rt.core_mut().semantic_host();
        let tree = host.a11y_mut().expect("active");
        let cur_bytes = tree.build_scratch.heap_bytes();
        let cur_total = tree.heap_bytes();
        assert!(cur_bytes >= warm_bytes);
        tree.build_scratch.rest();
        tree.sync_gauge();
        assert_eq!(tree.build_scratch.capacities(), [0; 7]);
        assert_eq!(tree.build_scratch.heap_bytes(), 0);
        assert_eq!(tree.heap_bytes(), cur_total - cur_bytes);
        if procwatch::gauges_enabled() {
            assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
        }
    }

    // Re-populate at 600, drop to 10, verify `shrink_if_oversized` trims idempotently, then `rest()`.
    rt.update(|s, tx| {
        s.count = 600;
        s.tick = 3;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "regrow 600");
    rt.update(|s, tx| {
        s.count = 10;
        s.tick = 4;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "shrink to 10");
    {
        let mut host = rt.core_mut().semantic_host();
        let tree = host.a11y_mut().expect("active");
        assert!(!tree.is_oversized(), "post-update shrink must leave build_scratch within hysteresis");
        let trimmed = tree.build_scratch.capacities();
        assert!(trimmed[0] <= 512 && trimmed[3] <= 512 && trimmed[4] <= 512 && trimmed[6] <= 512);
        tree.rest();
        assert_eq!(tree.build_scratch.capacities(), [0; 7]);
        assert_eq!(tree.build_scratch.heap_bytes(), 0);
    }
}

#[test]
fn geom_patch_skips_relational_slot_when_presentation_target_collapses() {
    let prev_check = CHECK_SENT.replace(true);
    struct ResetCheck(bool);
    impl Drop for ResetCheck {
        fn drop(&mut self) {
            CHECK_SENT.set(self.0);
        }
    }
    let _guard = ResetCheck(prev_check);

    struct S {
        pres_w: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .key("root")
            .size(400.0, 200.0)
            .child(
                el().key("pres-target")
                    .role("presentation")
                    .focusable(true)
                    .w(80.0)
                    .h(20.0)
                    .live_width(&s.pres_w),
            )
            .child(
                el().key("ctrl")
                    .role("button")
                    .label("Toggle")
                    .controls("pres-target")
                    .size(80.0, 20.0),
            )
            .child(el().key("plain").role("button").label("Plain").size(80.0, 20.0))
    }

    let pres_w = LiveValue::new(80.0_f32);
    let mut rt = Runtime::new(S { pres_w: pres_w.clone() }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let target_id = mirror.by_key("pres-target").expect("focusable presentation target emitted").0;
    assert_eq!(mirror.by_key("ctrl").expect("ctrl").1.controls(), &[target_id]);

    // Collapse the focusable presentation target via live_width (no commit, `relations_dirty == false`)
    // while translating its `.controls()` sibling: the target leaves the tree and `ctrl` must be
    // rebuilt (not geometry-patched) so its stale `controls` relation is cleared.
    let commits_before = rt.core().semantic_view().commits();
    pres_w.set(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "collapse presentation target");
    assert!(mirror.by_key("pres-target").is_none());
    assert!(mirror.by_key("ctrl").expect("ctrl").1.controls().is_empty());
    assert!(last_geom_patched() >= 1, "non-relational sibling still uses BatchGeomPatch");

    // Re-expanding restores both the presentation target and `ctrl.controls()`.
    pres_w.set(80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "expand presentation target");
    assert!(mirror.by_key("pres-target").is_some());
    assert_eq!(mirror.by_key("ctrl").expect("ctrl").1.controls(), &[target_id]);
}

#[test]
fn text_out_trim_does_not_flush_line_cache() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().key("root").size(300.0, 120.0).child(
                text("Selectable item")
                    .key("sel")
                    .selectable(true)
                    .size(200.0, 20.0),
            )
        },
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (_link, _mirror) = activate_mirror(&mut rt);

    let mut host = rt.core_mut().semantic_host();
    let tree = host.a11y_mut().expect("active tree");
    let lc_before = tree.line_cache.borrow().len();
    assert!(lc_before >= 1, "expected populated line_cache, got {lc_before}");

    tree.build_scratch.reserve_text_out(128);
    assert!(tree.build_scratch.capacities()[5] >= 128);
    assert!(!tree.is_oversized(), "oversized text_out must not trigger global shrink_buffers");

    tree.shrink_if_oversized(true);
    tree.sync_gauge();
    assert!(tree.build_scratch.capacities()[5] <= 32, "text_out trimmed independently");
    assert_eq!(tree.line_cache.borrow().len(), lc_before, "line_cache preserved");
    if procwatch::gauges_enabled() {
        assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
    }

    tree.rest();
    assert_eq!(tree.build_scratch.capacities()[5], 0);
}

#[test]
fn per_frame_sync_commits_final_bounds_when_slide_lands_before_animating_clears() {
    use crate::Spring;
    use crate::runtime::AnimSource;

    struct FoldApp {
        h: f32,
        bottom: f32,
        dim: bool,
    }
    fn view(s: &FoldApp, _: &mut Cx<FoldApp>) -> El {
        let mut tabs = row()
            .key("tabs")
            .absolute(0.0, s.h - 56.0 - s.bottom)
            .w_full()
            .h(56.0 + s.bottom);
        for i in 0..5 {
            tabs = tabs.child(
                el().key(format!("tab-{i}"))
                    .role("tab")
                    .label(format!("Tab {i}"))
                    .size(64.0, 56.0),
            );
        }
        el().key("root")
            .size(360.0, s.h)
            .child(
                el().key("header")
                    .role("heading")
                    .label("Header")
                    .size(360.0, 44.0)
                    .opacity(if s.dim { 0.5 } else { 1.0 }),
            )
            .child(tabs)
    }

    // Start unfolded in portrait and activate the canonical tree via `sync_in_place`
    // (the `BoundsMode::Emit` path used on every Android and iOS frame).
    let mut rt = Runtime::new(
        FoldApp { h: 700.0, bottom: 0.0, dim: false },
        view,
        (400.0, 700.0),
        Env::new(true, 2.5),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Fold");
    let mut rec = RecordingCommitTarget::new();
    assert!(link.sync_in_place(rt.core_mut(), &mut rec));

    // Fold to a taller cover display with a scale change and animate the tab bar downward.
    rt.set_viewport((360.0, 800.0), 2.75);
    rt.update(|s, tx| {
        s.h = 800.0;
        tx.animated();
        tx.motion(Spring::new(0.2, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().animating, "fold slide must animate");
    let _ = link.sync_in_place(rt.core_mut(), &mut rec);

    // Advance a couple of frames, then land a mid-slide commit (e.g. safe-area inset update)
    // alongside a slower non-geometry opacity transition so `animating` outlives the slide.
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
        let _ = link.sync_in_place(rt.core_mut(), &mut rec);
    }
    rt.update(|s, tx| {
        s.bottom = 16.0;
        s.dim = true;
        tx.motion(Spring::new(0.2, 0.0));
    });
    rt.frame(1.0 / 60.0);
    let _ = link.sync_in_place(rt.core_mut(), &mut rec);

    // Sync on every frame (like Android's `sync_on_frame`), holding `animating = true` with a
    // trailing `SCALE_SETTLE` on the exact frame the slide finishes so `drawn_gen` stays constant
    // across the later `animating: true -> false` transition.
    rec.updated.clear();
    let mut settled_drawn_gen = None;
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if !rt.core().animating {
            settled_drawn_gen = Some(rt.core().semantic_view().drawn_gen());
            rt.core_mut().set_anim_state_for_test(true, AnimSource::SCALE_SETTLE, true);
            let _ = link.sync_in_place(rt.core_mut(), &mut rec);
            break;
        }
        let _ = link.sync_in_place(rt.core_mut(), &mut rec);
    }
    let gen_at_land = settled_drawn_gen.expect("fold slide must settle");

    // Next frame: `animating` flips `true -> false` without bumping `drawn_gen`.
    rt.core_mut().set_anim_state_for_test(false, 0, false);
    assert_eq!(rt.core().semantic_view().drawn_gen(), gen_at_land);
    let synced_on_settle = link.sync_in_place(rt.core_mut(), &mut rec);
    assert!(synced_on_settle, "final settled bounds must commit when animating clears");

    let expected_y0_px = (800.0 - 56.0 - 16.0) * 2.75;
    let shared = rt.core().semantic_view().a11y().expect("active tree").shared.clone();
    let tree = shared.read();
    let full = crate::a11y::tree::accessibility_tree(rt.core().semantic_view());
    let mut saw_tabs = 0usize;
    for (id, expected) in &full.nodes {
        let actual = tree.node_by_id(*id).expect("node in canonical tree");
        assert_eq!(actual.data().bounds(), expected.bounds(), "node {id:?} bounds diverged");
        assert_eq!(actual.data().transform(), expected.transform(), "node {id:?} transform diverged");
        let Some(key) = expected.author_id() else { continue };
        if key.starts_with("tab-") {
            saw_tabs += 1;
            let bbox = actual.bounding_box().expect("tab bounding_box");
            assert!(
                (bbox.y0 - expected_y0_px).abs() < 2.0,
                "{key} stuck at y0_px={}, expected ~{expected_y0_px}",
                bbox.y0,
            );
        }
    }
    assert_eq!(saw_tabs, 5);
    assert!(
        rec.updated.iter().any(|&(_, flags)| (flags.0 & ChangeFlags::BOUNDS_OR_TRANSFORM.0) != 0),
        "settle commit must report BOUNDS_OR_TRANSFORM to the platform bridge",
    );
    drop(tree);
    // Steady frame after settle emits nothing.
    assert!(!link.sync_in_place(rt.core_mut(), &mut rec));
}

#[test]
fn per_frame_sync_flushes_settled_slide_while_non_spatial_anim_continues() {
    use crate::Spring;
    use crate::runtime::AnimSource;

    struct App {
        y: f32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        el().key("root").size(300.0, 400.0).child(
            el().key("bar")
                .absolute(0.0, s.y)
                .role("tab")
                .label("Home")
                .size(100.0, 40.0),
        )
    }

    let mut rt = Runtime::new(App { y: 100.0 }, view, (300.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    rt.update(|s, tx| {
        s.y = 300.0;
        tx.motion(Spring::new(0.2, 0.0));
    });
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if !rt.core().animating {
            // Simulate a continuous non-spatial animation (e.g. caret pulse or retired text fill)
            // keeping `animating == true` after the spatial slide finishes.
            rt.core_mut().set_anim_state_for_test(true, AnimSource::CARET_PULSE, true);
            if let Some(upd) = link.service(&mut rt, "Window") {
                mirror.apply(upd);
            }
            break;
        }
        if let Some(upd) = link.service(&mut rt, "Window") {
            mirror.apply(upd);
        }
    }
    assert!(rt.core().animating, "slide must have settled into CARET_PULSE");
    mirror.assert_matches_full(&rt, "settled slide during CARET_PULSE");
    let bar_y0 = mirror.by_key("bar").expect("bar").1.bounds().expect("bounds").y0;
    assert!((bar_y0 - 300.0).abs() < 1.0, "bar stuck at y0={bar_y0}, expected 300");
}

#[test]
fn per_frame_sync_with_concurrent_scroll_keeps_final_slide_bounds() {
    use crate::Spring;

    struct App {
        y: f32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut list = col()
            .key("list")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false });
        for i in 0..20 {
            list = list.child(text(format!("Row {i}")).h(24.0));
        }
        el().key("root")
            .size(300.0, 400.0)
            .child(list)
            .child(
                el().key("bar")
                    .absolute(0.0, s.y)
                    .role("tab")
                    .label("Home")
                    .size(100.0, 40.0),
            )
    }

    let mut rt = Runtime::new(App { y: 220.0 }, view, (300.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    rt.update(|s, tx| {
        s.y = 340.0;
        tx.motion(Spring::new(0.2, 0.0));
    });
    rt.frame(1.0 / 60.0);
    if let Some(upd) = link.service(&mut rt, "Window") {
        mirror.apply(upd);
    }
    // Scroll mid-slide on the very next frame so `stamp.scrolls` changes while `TRACKS` runs.
    let _ = rt.update_if(|_, tx| {
        tx.scroll_to_instant("list", 0.0, 48.0);
        false
    });
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if let Some(upd) = link.service(&mut rt, "Window") {
            mirror.apply(upd);
        }
        if !rt.core().animating {
            break;
        }
    }
    assert!(!rt.core().animating, "slide must settle");
    mirror.assert_matches_full(&rt, "settled slide after concurrent scroll");
    let bar_y0 = mirror.by_key("bar").expect("bar").1.bounds().expect("bounds").y0;
    assert!((bar_y0 - 340.0).abs() < 1.0, "bar stuck at y0={bar_y0}, expected 340");
}
