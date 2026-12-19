use super::*;

fn assert_presented_pose_eq(a: &Presented, b: &Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(
        a.rect.edges().map(f32::to_bits),
        b.rect.edges().map(f32::to_bits),
        "{label}: rect"
    );
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity");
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
        "{label}: transform"
    );
    assert_eq!(a.anchor.x.to_bits(), b.anchor.x.to_bits(), "{label}: ax");
    assert_eq!(a.anchor.y.to_bits(), b.anchor.y.to_bits(), "{label}: ay");
    assert_eq!(a.blur.to_bits(), b.blur.to_bits(), "{label}: blur");
    assert_eq!(
        a.radius.0.map(f32::to_bits),
        b.radius.0.map(f32::to_bits),
        "{label}: radius"
    );
    assert_eq!(
        [
            a.fill.r.to_bits(),
            a.fill.g.to_bits(),
            a.fill.b.to_bits(),
            a.fill.a.to_bits(),
        ],
        [
            b.fill.r.to_bits(),
            b.fill.g.to_bits(),
            b.fill.b.to_bits(),
            b.fill.a.to_bits(),
        ],
        "{label}: fill"
    );
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw");
}

#[test]
fn promote_resting_matches_eager_for_inline_and_spilled_chains() {
    for depth in [1usize, 6, 16, 17, 24] {
        let mut lazy = Scene::new();
        let mut eager = Scene::new();
        lazy.set_pixel_scale(1.5);
        eager.set_pixel_scale(1.5);

        let mut prev_slot = None;
        for k in 1..=depth {
            let id = NodeId(k as u64);
            let parent = (k > 1).then_some(NodeId((k - 1) as u64));
            let rect = Rect::new(
                1.25 + k as f32 * 0.5,
                2.5 + k as f32 * 0.25,
                200.0 - k as f32 * 2.0,
                40.0,
            );
            let slot = lazy.insert_lazy_resting(
                id,
                parent,
                prev_slot,
                rect,
                1.0,
                Corners::ZERO,
                Color::TRANSPARENT,
                None,
                false,
                0.0,
            );
            let spec = match parent {
                Some(pid) => NodeSpec::new(rect).parent(pid),
                None => NodeSpec::new(rect),
            };
            eager.insert(id, spec, Mount::Initial);
            prev_slot = Some(slot);
        }

        // Unrelated resting root stays resting when promoting the deep chain.
        let sibling = NodeId(10_000);
        lazy.insert_lazy_resting(
            sibling,
            None,
            None,
            Rect::new(50.0, 50.0, 10.0, 10.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(
            sibling,
            NodeSpec::new(Rect::new(50.0, 50.0, 10.0, 10.0)),
            Mount::Initial,
        );

        lazy.frame_at(0.0);
        eager.frame_at(0.0);
        assert_eq!(lazy.resting_len(), depth + 1);
        assert_eq!(lazy.materialized_len(), 0);

        let leaf_slot = prev_slot.expect("chain has at least one node");
        let Some(SlotRef::Resting(leaf_r)) = decode_slot(leaf_slot) else {
            panic!("expected resting leaf slot for depth={depth}");
        };
        let active_leaf = lazy.promote_resting(leaf_r);
        assert_eq!(lazy.nodes[active_leaf].id, NodeId(depth as u64));
        assert_eq!(lazy.resting_len(), 1);
        assert_eq!(lazy.materialized_len(), depth);
        assert!(lazy.is_resting(sibling));

        for k in 1..=depth {
            let id = NodeId(k as u64);
            assert!(!lazy.is_resting(id), "depth={depth} k={k} must be active");
            assert_eq!(
                lazy.exact_x_f64(id).unwrap().to_bits(),
                eager.exact_x_f64(id).unwrap().to_bits(),
                "depth={depth} k={k}: exact_x_f64"
            );
            assert_eq!(
                lazy.exact_y_f64(id).unwrap().to_bits(),
                eager.exact_y_f64(id).unwrap().to_bits(),
                "depth={depth} k={k}: exact_y_f64"
            );
            assert_presented_pose_eq(
                &lazy.presented(id).unwrap(),
                &eager.presented(id).unwrap(),
                &format!("depth={depth} k={k}"),
            );
        }
    }
}

#[test]
fn promote_and_present_resting_subtree_preserves_bfs_order_and_poses_past_inline_cap() {
    for (children, per_child) in [(3usize, 1usize), (4, 3), (6, 3), (8, 3)] {
        let mut lazy = Scene::new();
        let mut eager = Scene::new();
        lazy.set_pixel_scale(1.5);
        eager.set_pixel_scale(1.5);

        let root = NodeId(1);
        let root_rect = Rect::new(4.0, 8.0, 400.0, 300.0);
        let root_slot = lazy.insert_lazy_resting(
            root,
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
        eager.insert(root, NodeSpec::new(root_rect), Mount::Initial);

        let mut expected_children = Vec::with_capacity(children);
        let mut expected_grand = Vec::with_capacity(children * per_child);
        for c in 0..children {
            let cid = NodeId(100 + c as u64);
            let crect = Rect::new(10.0 + c as f32 * 5.0, 12.0 + c as f32 * 3.0, 80.0, 40.0);
            let cslot = lazy.insert_lazy_resting(
                cid,
                Some(root),
                Some(root_slot),
                crect,
                1.0,
                Corners::ZERO,
                Color::TRANSPARENT,
                None,
                false,
                0.0,
            );
            eager.insert(cid, NodeSpec::new(crect).parent(root), Mount::Initial);
            expected_children.push(cid);

            for g in 0..per_child {
                let gid = NodeId(10_000 + (c * per_child + g) as u64);
                let grect = Rect::new(2.0 + g as f32 * 4.0, 3.0, 16.0, 12.0);
                lazy.insert_lazy_resting(
                    gid,
                    Some(cid),
                    Some(cslot),
                    grect,
                    1.0,
                    Corners::ZERO,
                    Color::TRANSPARENT,
                    None,
                    false,
                    0.0,
                );
                eager.insert(gid, NodeSpec::new(grect).parent(cid), Mount::Initial);
                expected_grand.push(gid);
            }
        }
        let mut expected_bfs = expected_children;
        expected_bfs.extend(expected_grand);

        lazy.frame_at(0.0);
        eager.frame_at(0.0);

        let Some(SlotRef::Resting(root_r)) = decode_slot(root_slot) else {
            panic!("expected resting root");
        };
        let active_root = lazy.promote_resting(root_r);
        assert!(lazy.nodes[active_root].has_resting_children());
        assert_eq!(lazy.resting_len(), expected_bfs.len());

        let prev = {
            let n = &lazy.nodes[active_root];
            let r = &lazy.rests[active_root];
            PrevActivePose {
                presented: n.last.is_presented(),
                origin_x: r.origin_x,
                origin_y: r.origin_y,
                rest_x: r.rest_x,
                rest_y: r.rest_y,
                origin_moving: r.origin_x.to_bits() != r.rest_x.to_bits()
                    || r.origin_y.to_bits() != r.rest_y.to_bits(),
                parent_intent: n.last.cascaded_intent_bits(),
            }
        };

        lazy.out.clear();
        lazy.promote_and_present_resting_subtree(active_root, prev, 1.5, false);

        assert_eq!(lazy.resting_len(), 0);
        assert!(!lazy.nodes[active_root].has_resting_children());
        let emitted: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
        assert_eq!(
            emitted, expected_bfs,
            "BFS order for ({children}, {per_child})"
        );
        for &id in &expected_bfs {
            assert!(!lazy.is_resting(id));
            assert_presented_pose_eq(
                &lazy.presented(id).unwrap(),
                &eager.presented(id).unwrap(),
                &format!("subtree ({children}, {per_child}) node {}", id.0),
            );
        }

        // Calling again with no remaining resting children is a no-op.
        lazy.out.clear();
        lazy.promote_and_present_resting_subtree(active_root, prev, 1.5, false);
        assert!(lazy.changed().is_empty());
    }
}

#[test]
fn promote_and_present_resting_subtree_reuses_work_queue_and_trims_on_shrink_to_live() {
    let mut scene = Scene::new();
    let mount_subtree = |scene: &mut Scene, base: u64| -> u32 {
        let root = NodeId(base);
        let root_slot = scene.insert_lazy_resting(
            root,
            None,
            None,
            Rect::new(0.0, 0.0, 300.0, 200.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        for c in 0..6u64 {
            let cid = NodeId(base + 1 + c);
            let cslot = scene.insert_lazy_resting(
                cid,
                Some(root),
                Some(root_slot),
                Rect::new(4.0, (c as f32) * 20.0, 200.0, 18.0),
                1.0,
                Corners::ZERO,
                Color::TRANSPARENT,
                None,
                false,
                0.0,
            );
            for g in 0..4u64 {
                let gid = NodeId(base + 100 + c * 4 + g);
                scene.insert_lazy_resting(
                    gid,
                    Some(cid),
                    Some(cslot),
                    Rect::new((g as f32) * 16.0, 2.0, 12.0, 12.0),
                    1.0,
                    Corners::ZERO,
                    Color::TRANSPARENT,
                    None,
                    false,
                    0.0,
                );
            }
        }
        root_slot
    };

    let slot_a = mount_subtree(&mut scene, 1);
    let slot_b = mount_subtree(&mut scene, 1_000);
    scene.frame_at(0.0);
    assert_eq!(scene.resting.promote_work.capacity(), 0);

    let prev_of = |scene: &Scene, active: usize| {
        let n = &scene.nodes[active];
        let r = &scene.rests[active];
        PrevActivePose {
            presented: n.last.is_presented(),
            origin_x: r.origin_x,
            origin_y: r.origin_y,
            rest_x: r.rest_x,
            rest_y: r.rest_y,
            origin_moving: false,
            parent_intent: n.last.cascaded_intent_bits(),
        }
    };

    let Some(SlotRef::Resting(ra)) = decode_slot(slot_a) else { panic!("expected resting root_a") };
    let active_a = scene.promote_resting(ra);
    let prev_a = prev_of(&scene, active_a);
    scene.promote_and_present_resting_subtree(active_a, prev_a, 1.0, false);
    assert!(scene.resting.promote_work.is_empty());
    let cap_a = scene.resting.promote_work.capacity();
    assert!(cap_a >= 24, "promote_work must hold depth-2 frontier: {cap_a}");
    assert!(
        scene.resting.estimated_bytes() >= cap_a * core::mem::size_of::<PromoteWorkItem>(),
        "estimated_bytes must account for promote_work capacity"
    );

    let Some(SlotRef::Resting(rb)) = decode_slot(slot_b) else { panic!("expected resting root_b") };
    let active_b = scene.promote_resting(rb);
    let prev_b = prev_of(&scene, active_b);
    scene.promote_and_present_resting_subtree(active_b, prev_b, 1.0, false);
    assert!(scene.resting.promote_work.is_empty());
    assert_eq!(scene.resting.promote_work.capacity(), cap_a, "promote_work reused without realloc");

    let peak_bytes = scene.estimated_bytes();
    scene.shrink_to_live();
    assert_eq!(scene.resting.promote_work.capacity(), 0, "shrink_to_live releases promote_work");
    assert_eq!(scene.resting.estimated_bytes(), 0);
    let after_trim = scene.estimated_bytes();
    assert!(after_trim < peak_bytes, "shrink_to_live must drop retained bytes");
    scene.shrink_to_live();
    assert_eq!(scene.estimated_bytes(), after_trim, "shrink_to_live remains idempotent");
}
