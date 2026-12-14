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