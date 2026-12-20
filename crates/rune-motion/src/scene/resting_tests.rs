use super::*;
use crate::trace::{MotionTrace, TraceHeader};

fn assert_presented_eq(a: Presented, b: Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(
        [a.rect.x.to_bits(), a.rect.y.to_bits(), a.rect.w.to_bits(), a.rect.h.to_bits()],
        [b.rect.x.to_bits(), b.rect.y.to_bits(), b.rect.w.to_bits(), b.rect.h.to_bits()],
        "{label}: rect bits",
    );
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity bits");
    assert_eq!(
        [
            a.transform.translate.x.to_bits(),
            a.transform.translate.y.to_bits(),
            a.transform.scale.x.to_bits(),
            a.transform.scale.y.to_bits(),
            a.transform.rotate.to_bits(),
        ],
        [
            b.transform.translate.x.to_bits(),
            b.transform.translate.y.to_bits(),
            b.transform.scale.x.to_bits(),
            b.transform.scale.y.to_bits(),
            b.transform.rotate.to_bits(),
        ],
        "{label}: transform bits",
    );
    assert_eq!(
        [a.anchor.x.to_bits(), a.anchor.y.to_bits()],
        [b.anchor.x.to_bits(), b.anchor.y.to_bits()],
        "{label}: anchor bits",
    );
    assert_eq!(a.blur.to_bits(), b.blur.to_bits(), "{label}: blur bits");
    assert_eq!(a.radius.0.map(f32::to_bits), b.radius.0.map(f32::to_bits), "{label}: radius bits");
    assert_eq!(
        [a.fill.r.to_bits(), a.fill.g.to_bits(), a.fill.b.to_bits(), a.fill.a.to_bits()],
        [b.fill.r.to_bits(), b.fill.g.to_bits(), b.fill.b.to_bits(), b.fill.a.to_bits()],
        "{label}: fill bits",
    );
    assert_eq!(a.mask, b.mask, "{label}: mask");
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw bits");
}

#[test]
fn static_tree_2000_nodes_stays_unmaterialized_and_matches_eager_bit_for_bit() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    const N: usize = 2_000;
    lazy.reserve_resting(N);

    let root_id = NodeId(1);
    let root_rect = Rect::new(0.0, 0.0, 800.0, 60_000.0);
    let root_slot = lazy.insert_lazy_resting(
        root_id,
        None,
        None,
        root_rect,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(root_id, NodeSpec::new(root_rect), Mount::Initial);

    for k in 1..N {
        let id = NodeId((k + 1) as u64);
        let row_y = ((k - 1) as f32) * 24.5;
        let rect = Rect::new(8.0, row_y, 784.0, 22.0);
        let op = if k % 17 == 0 { 0.8 } else { 1.0 };
        let rad = if k % 11 == 0 { Corners::all(4.0) } else { Corners::ZERO };
        lazy.insert_lazy_resting(
            id,
            Some(root_id),
            Some(root_slot),
            rect,
            op,
            rad,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(
            id,
            NodeSpec::new(rect).parent(root_id).opacity(op).radius(rad),
            Mount::Initial,
        );
    }

    assert_eq!(lazy.len(), N);
    assert_eq!(lazy.materialized_len(), 0, "no full active Node/Rest slots allocated");
    assert_eq!(lazy.resting_len(), N);
    assert!(lazy.presented(root_id).is_none(), "unpresented before first frame()");

    let out = lazy.frame_at(0.0);
    assert!(out.changed.is_empty(), "lazy resting mount avoids allocating Scene::out");
    assert!(out.exited.is_empty());
    assert!(!out.animating);
    assert_eq!(lazy.materialized_len(), 0);
    eager.frame_at(0.0);

    // Every query matches eager Scene bit-for-bit.
    for k in 0..N {
        let id = NodeId((k + 1) as u64);
        assert!(lazy.contains(id));
        assert_eq!(lazy.phase(id), Some(Phase::Present));
        assert_eq!(lazy.exact_rect(id), eager.exact_rect(id));
        assert_eq!(lazy.exact_x_f64(id), eager.exact_x_f64(id));
        assert_eq!(lazy.exact_y_f64(id), eager.exact_y_f64(id));
        assert_eq!(lazy.exact_scroll_pose(id), eager.exact_scroll_pose(id));
        assert_eq!(lazy.world(id), eager.world(id));
        assert_eq!(lazy.anchor_frac(id), eager.anchor_frac(id));
        assert_eq!(lazy.get(id, prop::OPACITY), eager.get(id, prop::OPACITY));
        assert_eq!(lazy.get(id, prop::FRAME), eager.get(id, prop::FRAME));
        assert_eq!(lazy.get(id, prop::RADIUS), eager.get(id, prop::RADIUS));
        let lp = lazy.presented(id).expect("lazy presented");
        let ep = eager.presented(id).expect("eager presented");
        assert_presented_eq(lp, ep, "static-2000");
    }

    // Memory footprint must be dramatically below eager Scene (Node + Rest + Presented out).
    let lazy_bytes = lazy.estimated_bytes();
    let eager_bytes = eager.estimated_bytes();
    assert!(
        lazy_bytes * 3 < eager_bytes,
        "expected >=3x smaller scene footprint: lazy={lazy_bytes}, eager={eager_bytes}",
    );
}

#[test]
fn resting_node_promotes_lazily_on_frame_2_and_animates_without_jump() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (root, card, child) = (NodeId(1), NodeId(2), NodeId(3));
    let root_r = Rect::new(10.0, 20.0, 400.0, 300.0);
    let card_r0 = Rect::new(12.0, 16.0, 100.0, 40.0);
    let child_r = Rect::new(4.0, 6.0, 40.0, 16.0);

    let rs = lazy.insert_lazy_resting(
        root,
        None,
        None,
        root_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    let cs = lazy.insert_lazy_resting(
        card,
        Some(root),
        Some(rs),
        card_r0,
        1.0,
        Corners::all(6.0),
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    lazy.insert_lazy_resting(
        child,
        Some(card),
        Some(cs),
        child_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(card, NodeSpec::new(card_r0).parent(root).radius(6.0), Mount::Initial);
    eager.insert(child, NodeSpec::new(child_r).parent(card), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);

    // Frame 2: animate `card`'s frame and opacity from its frame-1 resting pose.
    let card_r1 = Rect::new(112.0, 16.0, 160.0, 40.0);
    lazy.set_frame(card, card_r1, Spring::SMOOTH);
    eager.set_frame(card, card_r1, Spring::SMOOTH);
    lazy.animate(card, prop::OPACITY, 0.25, Spring::SMOOTH);
    eager.animate(card, prop::OPACITY, 0.25, Spring::SMOOTH);

    for step in 1..=20 {
        let t = (step as f64) / 60.0;
        lazy.frame_at(t);
        eager.frame_at(t);
        for id in [root, card, child] {
            let lp = lazy.presented(id).expect("lazy presented");
            let ep = eager.presented(id).expect("eager presented");
            assert_presented_eq(lp, ep, "mid-flight");
            assert_eq!(lazy.rest(id), eager.rest(id), "rest parity at step {step}");
        }
        assert!(
            lazy.paint_changed().contains(&child),
            "cascading child must report paint_changed at step {step}",
        );
    }
}

#[test]
fn parent_instant_size_only_resize_keeps_resting_children_unmaterialized() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let r0 = Rect::new(0.0, 0.0, 400.0, 300.0);
    scene.insert(root, NodeSpec::new(r0), Mount::Initial);
    for k in 0..128 {
        scene.insert_lazy_resting(
            NodeId(100 + k),
            Some(root),
            None,
            Rect::new(8.0, (k as f32) * 20.0, 200.0, 18.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    scene.frame_at(0.0);
    assert_eq!(scene.materialized_len(), 1);
    assert_eq!(scene.resting_len(), 128);

    // Resizing root's width/height at origin (0, 0) with LayoutAnim::INSTANT must not promote
    // plain resting children that do not ride trailing/vertical edges.
    scene.set_frame(root, Rect::new(0.0, 0.0, 640.0, 480.0), LayoutAnim::INSTANT);
    scene.frame_at(1.0 / 60.0);
    assert_eq!(scene.materialized_len(), 1);
    assert_eq!(scene.resting_len(), 128);
}

#[test]
fn resting_presence_exit_match_geometry_and_direct_store_mutation_work_identically() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (root, a, b, c) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let root_r = Rect::new(0.0, 0.0, 400.0, 300.0);
    let a_r = Rect::new(10.0, 10.0, 80.0, 30.0);
    let b_r = Rect::new(200.0, 100.0, 120.0, 44.0);
    let c_r = Rect::new(10.0, 60.0, 90.0, 24.0);

    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a, Some(root), Some(rs), a_r, 1.0, Corners::all(4.0), Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        b, Some(root), Some(rs), b_r, 1.0, Corners::all(12.0), Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        c, Some(root), Some(rs), c_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(a, NodeSpec::new(a_r).parent(root).radius(4.0), Mount::Initial);
    eager.insert(b, NodeSpec::new(b_r).parent(root).radius(12.0), Mount::Initial);
    eager.insert(c, NodeSpec::new(c_r).parent(root), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // 1. Matched geometry from resting `a` -> resting `b`.
    lazy.match_geometry(a, b, Spring::SMOOTH);
    eager.match_geometry(a, b, Spring::SMOOTH);
    assert!(!lazy.contains(a));
    assert!(!eager.contains(a));

    // 2. Presence exit on resting `c`.
    lazy.remove(c);
    eager.remove(c);
    assert!(matches!(lazy.phase(c), Some(Phase::Exiting { .. })));

    // 3. Direct `store_mut()` mutation on a newly mounted resting sibling.
    let d = NodeId(5);
    let d_r = Rect::new(10.0, 120.0, 50.0, 20.0);
    lazy.insert_lazy_resting(
        d, Some(root), None, d_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    eager.insert(d, NodeSpec::new(d_r).parent(root), Mount::Initial);
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    lazy.store_mut().set(d, prop::OPACITY, 1.0);
    eager.store_mut().set(d, prop::OPACITY, 1.0);
    lazy.store_mut().animate(d, prop::OPACITY, 0.2, Spring::SMOOTH);
    eager.store_mut().animate(d, prop::OPACITY, 0.2, Spring::SMOOTH);

    for step in 2..=30 {
        let t = (step as f64) / 60.0;
        lazy.frame_at(t);
        eager.frame_at(t);
        for id in [root, b, d] {
            assert_presented_eq(
                lazy.presented(id).unwrap(),
                eager.presented(id).unwrap(),
                "combined-motion",
            );
        }
        assert_eq!(lazy.phase(c), eager.phase(c));
        if let (Some(lp), Some(ep)) = (lazy.presented(c), eager.presented(c)) {
            assert_presented_eq(lp, ep, "exiting-c");
        }
    }
    lazy.frame_at(5.0);
    eager.frame_at(5.0);
    assert!(!lazy.contains(c));
    assert!(!eager.contains(c));
}

#[test]
fn unmount_resting_subtree_and_shrink_to_live_reclaim_storage_idempotently() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let rs = scene.insert_lazy_resting(
        root,
        None,
        None,
        Rect::new(0.0, 0.0, 400.0, 400.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    for k in 0..400 {
        scene.insert_lazy_resting(
            NodeId(10 + k),
            Some(root),
            Some(rs),
            Rect::new(0.0, (k as f32) * 10.0, 100.0, 10.0),
            1.0,
            Corners::all((k % 7) as f32),
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    scene.frame_at(0.0);
    let peak_bytes = scene.estimated_bytes();

    // Unmount 350 resting children directly without promoting.
    for k in 0..350 {
        scene.unmount(NodeId(10 + k));
    }
    assert_eq!(scene.materialized_len(), 0);
    assert_eq!(scene.resting_len(), 51);
    let out = scene.frame_at(1.0 / 60.0);
    assert_eq!(out.exited.len(), 350);

    scene.shrink_to_live();
    let shrunk_bytes = scene.estimated_bytes();
    assert!(shrunk_bytes < peak_bytes, "shrink_to_live must reclaim resting slots");
    scene.shrink_to_live();
    assert_eq!(scene.estimated_bytes(), shrunk_bytes, "shrink_to_live is idempotent");

    // Surviving children still present identically after compaction.
    for k in 350..400 {
        let p = scene.presented(NodeId(10 + k)).expect("surviving resting node");
        assert_eq!(p.rect.y, (k as f32) * 10.0);
    }

    // Unmount root -> unmounts entire remaining resting subtree cleanly.
    scene.unmount(root);
    let out2 = scene.frame_at(2.0 / 60.0);
    assert_eq!(out2.exited.len(), 51);
    assert!(scene.is_empty());
    assert_eq!(scene.resting_len(), 0);
    scene.shrink_to_live();
    assert_eq!(scene.resting.nodes.capacity(), 0);
}

#[test]
fn enabling_motion_trace_materializes_all_resting_nodes() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let child = NodeId(2);
    let rs = scene.insert_lazy_resting(
        root,
        None,
        None,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    scene.insert_lazy_resting(
        child,
        Some(root),
        Some(rs),
        Rect::new(10.0, 12.0, 50.0, 20.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    scene.frame_at(0.0);
    assert_eq!(scene.materialized_len(), 0);
    assert_eq!(scene.resting_len(), 2);

    let (trace, buf) = MotionTrace::in_memory(&TraceHeader {
        launch: "lazy-resting-test".to_owned(),
        width: 200.0,
        height: 100.0,
        hz: 60.0,
        scale: 1.0,
    });
    scene.set_trace(Some(trace));
    assert_eq!(scene.resting_len(), 0);
    assert_eq!(scene.materialized_len(), 2);
    let out = scene.frame_at(1.0 / 60.0);
    assert_eq!(out.changed.len(), 2);
    drop(scene.take_trace());
    assert!(!buf.contents().is_empty());
}

#[test]
fn resting_epoch_wraparound_preserves_presented_state() {
    let mut scene = Scene::new();
    scene.resting.current_epoch = u16::MAX;
    let a = NodeId(1);
    scene.insert_lazy_resting(
        a,
        None,
        None,
        Rect::new(0.0, 0.0, 40.0, 20.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    assert!(scene.presented(a).is_none());
    scene.frame_at(0.0);
    assert_eq!(scene.resting.current_epoch, 1);
    assert!(scene.presented(a).is_some(), "wrapped node stays presented");

    let b = NodeId(2);
    scene.insert_lazy_resting(
        b,
        None,
        None,
        Rect::new(50.0, 0.0, 40.0, 20.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    assert!(scene.presented(a).is_some());
    assert!(scene.presented(b).is_none());
    scene.frame_at(1.0 / 60.0);
    assert!(scene.presented(a).is_some());
    assert!(scene.presented(b).is_some());
}
#[test]
fn instant_frame_and_land_frame_preserve_pre_present_pose_and_emit_changed() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (root, a, a_child, b) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let root_r = Rect::new(0.0, 0.0, 400.0, 300.0);
    let a0 = Rect::new(10.0, 20.0, 100.0, 40.0);
    let ac0 = Rect::new(5.0, 6.0, 30.0, 12.0);
    let b0 = Rect::new(10.0, 80.0, 90.0, 30.0);

    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let aslot = lazy.insert_lazy_resting(
        a, Some(root), Some(rs), a0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a_child, Some(a), Some(aslot), ac0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        b, Some(root), Some(rs), b0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(a, NodeSpec::new(a0).parent(root), Mount::Initial);
    eager.insert(a_child, NodeSpec::new(ac0).parent(a), Mount::Initial);
    eager.insert(b, NodeSpec::new(b0).parent(root), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);

    let a1 = Rect::new(60.0, 20.0, 120.0, 40.0);
    let b1 = Rect::new(30.0, 100.0, 90.0, 30.0);
    lazy.set_frame(a, a1, LayoutAnim::INSTANT);
    eager.set_frame(a, a1, LayoutAnim::INSTANT);
    lazy.land_frame(b, b1);
    eager.land_frame(b, b1);

    // Before `frame()` / `present()`, `presented` and `exact_rect` still report the frame-0 pose.
    for id in [root, a, a_child, b] {
        assert_presented_eq(lazy.presented(id).unwrap(), eager.presented(id).unwrap(), "pre-present");
        assert_eq!(lazy.exact_rect(id), eager.exact_rect(id), "pre-present exact_rect {id:?}");
    }

    // Promoting `a_child` in the same commit before `frame()` must still see the frame-0 pose.
    lazy.animate(a_child, prop::OPACITY, 0.5, Spring::SMOOTH);
    eager.animate(a_child, prop::OPACITY, 0.5, Spring::SMOOTH);
    assert_presented_eq(
        lazy.presented(a_child).unwrap(),
        eager.presented(a_child).unwrap(),
        "pre-present-after-same-commit-promote",
    );

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert_eq!(lazy.changed(), eager.changed(), "changed parity on instant/land frame");
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "paint_changed parity");
    for id in [root, a, a_child, b] {
        assert_presented_eq(lazy.presented(id).unwrap(), eager.presented(id).unwrap(), "post-present");
    }
}

#[test]
fn pending_store_mut_frame_is_overridden_by_land_frame_and_instant_set_frame() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (root, n1, n2, n3) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let root_r = Rect::new(0.0, 0.0, 400.0, 300.0);
    let r_a = Rect::new(10.0, 10.0, 50.0, 20.0);
    let r_b = Rect::new(90.0, 90.0, 80.0, 40.0);
    let r_c = Rect::new(200.0, 40.0, 60.0, 24.0);

    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    for id in [n1, n2, n3] {
        lazy.insert_lazy_resting(
            id, Some(root), Some(rs), r_a, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
        );
    }
    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    for id in [n1, n2, n3] {
        eager.insert(id, NodeSpec::new(r_a).parent(root), Mount::Initial);
    }
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // 1. `store_mut().set(n1, FRAME, B)` -> `land_frame(n1, C)` => C wins.
    lazy.store_mut().set(n1, prop::FRAME, r_b);
    eager.store_mut().set(n1, prop::FRAME, r_b);
    lazy.land_frame(n1, r_c);
    eager.land_frame(n1, r_c);

    // 2. `store_mut().set(n2, FRAME, B)` -> `land_frame(n2, A)` (same as initial frame) => A wins.
    lazy.store_mut().set(n2, prop::FRAME, r_b);
    eager.store_mut().set(n2, prop::FRAME, r_b);
    lazy.land_frame(n2, r_a);
    eager.land_frame(n2, r_a);

    // 3. `store_mut().set(n3, FRAME, B)` -> `set_frame(n3, C, INSTANT)` => C wins.
    lazy.store_mut().set(n3, prop::FRAME, r_b);
    eager.store_mut().set(n3, prop::FRAME, r_b);
    lazy.set_frame(n3, r_c, LayoutAnim::INSTANT);
    eager.set_frame(n3, r_c, LayoutAnim::INSTANT);

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.presented(n1).unwrap().rect, r_c);
    assert_eq!(lazy.presented(n2).unwrap().rect, r_a);
    assert_eq!(lazy.presented(n3).unwrap().rect, r_c);
    for id in [root, n1, n2, n3] {
        assert_presented_eq(lazy.presented(id).unwrap(), eager.presented(id).unwrap(), "store-override");
    }
}

#[test]
fn pixel_scale_change_emits_changed_and_paint_changed_for_resting_nodes() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    let (root, child, grand) = (NodeId(1), NodeId(2), NodeId(3));
    let root_r = Rect::new(0.3, 0.7, 300.3, 200.7);
    let child_r = Rect::new(10.33, 12.66, 120.1, 30.2);
    let grand_r = Rect::new(4.17, 5.29, 40.3, 14.7);

    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let cs = lazy.insert_lazy_resting(
        child, Some(root), Some(rs), child_r, 1.0, Corners::all(3.0), Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        grand, Some(child), Some(cs), grand_r, 0.9, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(child, NodeSpec::new(child_r).parent(root).radius(3.0), Mount::Initial);
    eager.insert(grand, NodeSpec::new(grand_r).parent(child).opacity(0.9), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);

    // Change pixel scale from 1.5 -> 1.25: every presented resting node must emit in `changed`
    // and `paint_changed` identically to eager `Scene`, while remaining unmaterialized.
    lazy.set_pixel_scale(1.25);
    eager.set_pixel_scale(1.25);
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0, "scale change must not promote resting nodes");
    assert_eq!(lazy.changed().len(), eager.changed().len());
    assert_eq!(lazy.paint_changed(), eager.paint_changed());
    for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
        assert_presented_eq(*lp, *ep, "scale-change-changed");
    }
    for id in [root, child, grand] {
        assert_presented_eq(lazy.presented(id).unwrap(), eager.presented(id).unwrap(), "scale-change");
    }
}

#[test]
fn set_transition_preserves_prior_insertion_effect_on_resting_node() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (a, b) = (NodeId(1), NodeId(2));
    let rect = Rect::new(0.0, 0.0, 80.0, 30.0);
    let scale_tr = Transition::scale(0.9);
    let blur_tr = Transition::blur(8.0);
    let id_tr = Transition::identity();

    lazy.insert_lazy_resting(
        a, None, None, rect, 1.0, Corners::ZERO, Color::TRANSPARENT, Some(scale_tr), false, 0.0,
    );
    lazy.insert_lazy_resting(
        b, None, None, rect, 1.0, Corners::ZERO, Color::TRANSPARENT, Some(id_tr), false, 0.0,
    );
    eager.insert(a, NodeSpec::new(rect).transition(scale_tr), Mount::Initial);
    eager.insert(b, NodeSpec::new(rect).transition(id_tr), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert!(lazy.presence_scales(a));
    assert!(eager.presence_scales(a));
    assert!(!lazy.presence_scales(b));

    // Replacing a scale transition with a blur transition preserves the prior insertion effect
    // (`presence_scales()` stays true), matching eager `set_node_transition`.
    lazy.set_transition(a, blur_tr);
    eager.set_transition(a, blur_tr);
    assert_eq!(lazy.presence_scales(a), eager.presence_scales(a));
    assert!(lazy.presence_scales(a));

    // Replacing a `LandedIdentity` node's transition keeps `LandedIdentity` without promoting.
    lazy.set_transition(b, scale_tr);
    eager.set_transition(b, scale_tr);
    assert_eq!(lazy.presence_scales(b), eager.presence_scales(b));
    assert!(!lazy.presence_scales(b));
    assert_eq!(lazy.resting_len(), 1, "LandedIdentity node stays resting on transition swap");
}

#[test]
fn resting_bfs_scratch_reuses_capacity_across_resizes_and_trims_on_shrink_to_live() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    const ROWS: usize = 256;
    let root = NodeId(1);
    let root_r = Rect::new(0.0, 0.0, 800.0, (ROWS as f32) * 24.0);
    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    for k in 0..ROWS {
        let id = NodeId((k + 2) as u64);
        let r = Rect::new(8.0, (k as f32) * 24.0, if k % 2 == 0 { 784.0 } else { 120.0 }, 20.0);
        lazy.insert_lazy_resting(
            id, Some(root), Some(rs), r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
        );
        eager.insert(id, NodeSpec::new(r).parent(root), Mount::Initial);
    }

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0);
    assert_eq!(lazy.resting.batch_queue.capacity(), 0);

    let widths = [760.0f32, 720.0, 840.0, 680.0, 800.0];
    let mut steady_batch_cap = 0usize;
    let mut steady_roots_cap = 0usize;
    for (step, &w) in widths.iter().enumerate() {
        let rr = Rect::new(0.0, 0.0, w, (ROWS as f32) * 24.0);
        lazy.set_frame(root, rr, LayoutAnim::INSTANT);
        eager.set_frame(root, rr, LayoutAnim::INSTANT);
        for k in (0..ROWS).step_by(2) {
            let id = NodeId((k + 2) as u64);
            let cr = Rect::new(8.0, (k as f32) * 24.0, w - 16.0, 20.0);
            lazy.set_frame(id, cr, LayoutAnim::INSTANT);
            eager.set_frame(id, cr, LayoutAnim::INSTANT);
        }
        let t = ((step + 1) as f64) / 60.0;
        lazy.frame_at(t);
        eager.frame_at(t);

        assert_eq!(lazy.materialized_len(), 0, "step {step}: resize stays unmaterialized");
        assert_eq!(lazy.changed().len(), eager.changed().len(), "step {step}: changed len");
        assert_eq!(lazy.paint_changed(), eager.paint_changed(), "step {step}: paint_changed");
        for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
            assert_presented_eq(*lp, *ep, "resize-scratch");
        }
        assert_eq!(lazy.resting.bfs_queue.capacity(), 0, "single-root fast path skips bfs_queue");
        assert!(lazy.resting.batch_queue.is_empty());
        assert!(lazy.resting.pending_roots.is_empty());
        if step == 0 {
            steady_batch_cap = lazy.resting.batch_queue.capacity();
            steady_roots_cap = lazy.resting.pending_roots.capacity();
            assert!(steady_batch_cap >= 1 && steady_batch_cap < ROWS, "batch_queue skips leaf pushes: {steady_batch_cap}");
            assert!(steady_roots_cap >= 1, "pending_roots retains capacity");
        } else {
            assert_eq!(lazy.resting.batch_queue.capacity(), steady_batch_cap, "batch_queue reused without realloc");
            assert_eq!(lazy.resting.pending_roots.capacity(), steady_roots_cap, "pending_roots reused without realloc");
        }
    }

    let scratch_bytes = lazy
        .resting
        .batch_queue
        .capacity()
        .saturating_mul(size_of::<batch::RestingBatch>())
        .saturating_add(lazy.resting.pending_roots.capacity().saturating_mul(size_of::<u32>()));
    assert!(scratch_bytes > 0);
    assert!(lazy.resting.estimated_bytes() >= scratch_bytes);

    let peak_bytes = lazy.estimated_bytes();
    lazy.shrink_to_live();
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0, "shrink_to_live trims bfs_queue");
    assert_eq!(lazy.resting.batch_queue.capacity(), 0, "shrink_to_live trims batch_queue");
    assert_eq!(lazy.resting.pending_roots.capacity(), 0, "shrink_to_live trims pending_roots");
    assert_eq!(lazy.resting.active_seeds.capacity(), 0, "shrink_to_live trims active_seeds");
    assert_eq!(lazy.resting.promoted_active.capacity(), 0, "shrink_to_live trims promoted_active");
    assert_eq!(lazy.resting.cascaded_active_marks.capacity(), 0, "shrink_to_live trims cascaded_active_marks");
    let after_trim = lazy.estimated_bytes();
    assert!(after_trim < peak_bytes, "trim_scratch must reduce estimated_bytes");
    lazy.shrink_to_live();
    assert_eq!(lazy.estimated_bytes(), after_trim, "shrink_to_live remains idempotent");
}

#[test]
fn resting_mixed_sparse_scratch_and_detached_roots_match_eager_and_trim_cleanly() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    // Two detached resting roots so the sole-root short-circuit must NOT skip root_b's subtree.
    let (root_a, a1, root_b, b1) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let ra0 = Rect::new(0.0, 0.0, 200.0, 100.0);
    let a10 = Rect::new(10.0, 10.0, 60.0, 20.0);
    let rb0 = Rect::new(220.0, 0.0, 200.0, 100.0);
    let b10 = Rect::new(12.0, 12.0, 80.0, 24.0);

    let rsa = lazy.insert_lazy_resting(
        root_a, None, None, ra0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a1, Some(root_a), Some(rsa), a10, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let rsb = lazy.insert_lazy_resting(
        root_b, None, None, rb0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        b1, Some(root_b), Some(rsb), b10, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root_a, NodeSpec::new(ra0), Mount::Initial);
    eager.insert(a1, NodeSpec::new(a10).parent(root_a), Mount::Initial);
    eager.insert(root_b, NodeSpec::new(rb0), Mount::Initial);
    eager.insert(b1, NodeSpec::new(b10).parent(root_b), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // Update root_a (slot 0) AND detached child b1 on the same instant frame.
    let ra1 = Rect::new(0.0, 0.0, 240.0, 100.0);
    let b11 = Rect::new(16.0, 14.0, 90.0, 24.0);
    lazy.set_frame(root_a, ra1, LayoutAnim::INSTANT);
    eager.set_frame(root_a, ra1, LayoutAnim::INSTANT);
    lazy.set_frame(b1, b11, LayoutAnim::INSTANT);
    eager.set_frame(b1, b11, LayoutAnim::INSTANT);

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert_eq!(lazy.changed().len(), eager.changed().len(), "detached root pending child must emit");
    assert_eq!(lazy.paint_changed(), eager.paint_changed());
    for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
        assert_presented_eq(*lp, *ep, "detached-roots");
    }

    // Promote root_a then root_b (preserving tree root order) so both own resting children.
    // On the next frame, animate root_a's frame (cascading into a1 via promoted_active) while
    // queuing an instant resting frame on b1 under active root_b (exercising active_seeds).
    lazy.animate(root_a, prop::OPACITY, 0.95, Spring::SMOOTH);
    eager.animate(root_a, prop::OPACITY, 0.95, Spring::SMOOTH);
    lazy.animate(root_b, prop::OPACITY, 0.9, Spring::SMOOTH);
    eager.animate(root_b, prop::OPACITY, 0.9, Spring::SMOOTH);
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);

    let ra2 = Rect::new(20.0, 0.0, 240.0, 100.0);
    let b12 = Rect::new(16.0, 20.0, 96.0, 24.0);
    lazy.set_frame(root_a, ra2, Spring::SMOOTH);
    eager.set_frame(root_a, ra2, Spring::SMOOTH);
    lazy.set_frame(b1, b12, LayoutAnim::INSTANT);
    eager.set_frame(b1, b12, LayoutAnim::INSTANT);

    lazy.frame_at(3.0 / 60.0);
    eager.frame_at(3.0 / 60.0);
    assert_eq!(lazy.changed().len(), eager.changed().len(), "mixed sparse changed len");
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "mixed sparse paint_changed");
    for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
        assert_presented_eq(*lp, *ep, "mixed-sparse");
    }
    assert!(lazy.resting.bfs_queue.is_empty());
    assert!(lazy.resting.active_seeds.is_empty());
    assert!(lazy.resting.promoted_active.is_empty());
    assert!(lazy.resting.pending_roots.is_empty());

    lazy.shrink_to_live();
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0);
    assert_eq!(lazy.resting.active_seeds.capacity(), 0);
    assert_eq!(lazy.resting.promoted_active.capacity(), 0);
    assert_eq!(lazy.resting.pending_roots.capacity(), 0);
}

#[test]
fn quarter_octave_resting_and_index_growth_caps_at_163840_for_150k_nodes() {
    use super::arena::reserve_quarter_octave;

    let mut v: Vec<u32> = Vec::new();
    let mut prev_cap = 0usize;
    let mut total_copied = 0usize;
    let mut cap_at_150k = 0usize;
    for i in 0..200_000usize {
        reserve_quarter_octave(&mut v, 1);
        let cap = v.capacity();
        assert!(cap >= prev_cap);
        if cap > prev_cap {
            total_copied += i;
            prev_cap = cap;
        }
        v.push(i as u32);
        if v.len() == 150_003 {
            cap_at_150k = v.capacity();
        }
    }
    assert!(cap_at_150k >= 150_003 && cap_at_150k <= 163_840, "cap_at_150k = {cap_at_150k}");
    assert!(total_copied <= 200_000 * 8, "amortized copies = {total_copied}");

    let mut scene = Scene::new();
    let rect = Rect::new(0.0, 0.0, 100.0, 20.0);
    for id in 0..150_003u64 {
        scene.insert_lazy_resting(
            NodeId(id),
            None,
            None,
            rect,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    assert_eq!(scene.resting_len(), 150_003);
    assert!(
        scene.resting.nodes.capacity() <= 163_840,
        "resting.nodes cap = {}",
        scene.resting.nodes.capacity()
    );
    assert!(
        scene.index.dense.capacity() <= 163_840,
        "index.dense cap = {}",
        scene.index.dense.capacity()
    );
}
