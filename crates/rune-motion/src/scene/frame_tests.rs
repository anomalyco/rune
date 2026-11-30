use super::*;
use crate::{Curve, Easing, MotionTrace, SharedBuffer, TraceHeader, Transition};

fn assert_scenes_match(fast: &Scene, reference: &Scene, ids: &[NodeId], step: &str) {
    assert_eq!(fast.changed(), reference.changed(), "{step}: changed slice mismatch");
    for &id in ids {
        assert_eq!(fast.contains(id), reference.contains(id), "{step}: contains({id:?})");
        assert_eq!(fast.presented(id), reference.presented(id), "{step}: presented({id:?})");
        assert_eq!(fast.world(id), reference.world(id), "{step}: world({id:?})");
        assert_eq!(fast.rest(id), reference.rest(id), "{step}: rest({id:?})");
    }
    assert!(
        fast.nodes.iter().all(|n| !n.dirty && !n.paint_dirty && !n.cascades),
        "{step}: fast left stale dirty/cascades flags"
    );
    assert!(fast.dirty_slots.is_empty() && !fast.dirty_all, "{step}: fast left dirty queue");
}

#[test]
fn present_dirty_matches_full_walk_across_clean_paint_only_cascade_present_and_compact() {
    let mut fast = Scene::new();
    let mut ref_scene = Scene::new();
    ref_scene.force_full_present = true;
    let all_ids: Vec<NodeId> = (1..=30).map(NodeId).collect();

    // Build a 30-node multi-level hierarchy: 2 roots, parents, children, grandchildren.
    for s in [&mut fast, &mut ref_scene] {
        s.insert(NodeId(1), NodeSpec::new(Rect::new(0.0, 0.0, 500.0, 400.0)), Mount::Initial);
        s.insert(NodeId(2), NodeSpec::new(Rect::new(520.0, 0.0, 300.0, 400.0)), Mount::Initial);
        for p in 3..=8u64 {
            let root = if p <= 6 { NodeId(1) } else { NodeId(2) };
            s.insert(
                NodeId(p),
                NodeSpec::new(Rect::new(10.0, (p - 3) as f32 * 50.0, 200.0, 40.0))
                    .parent(root)
                    .transition(Transition::opacity()),
                Mount::Initial,
            );
        }
        for c in 9..=20u64 {
            let p = NodeId(3 + ((c - 9) % 6));
            s.insert(
                NodeId(c),
                NodeSpec::new(Rect::new(4.0, 4.0, 80.0, 16.0))
                    .parent(p)
                    .fill(Color::rgba(0.2, 0.3, 0.4, 1.0))
                    .radius(4.0),
                Mount::Initial,
            );
        }
        for g in 21..=30u64 {
            let c = NodeId(9 + ((g - 21) % 10));
            s.insert(
                NodeId(g),
                NodeSpec::new(Rect::new(2.0, 2.0, 20.0, 10.0)).parent(c),
                Mount::Initial,
            );
        }
        s.set_ride_trailing(NodeId(9), true);
        s.set_ride_vertical(NodeId(10), 1.0);
    }

    let step_both = |fast: &mut Scene, ref_scene: &mut Scene, t: f64, label: &str| {
        let fast_out = fast.frame_at(t).changed.to_vec();
        let ref_out = ref_scene.frame_at(t).changed.to_vec();
        assert_eq!(fast_out, ref_out, "{label}");
        assert_scenes_match(fast, ref_scene, &all_ids, label);
    };

    // 1. Initial full mount.
    step_both(&mut fast, &mut ref_scene, 0.0, "initial mount");

    // 2. Clean frames + clean present() after frame(): zero changed nodes.
    step_both(&mut fast, &mut ref_scene, 1.0 / 120.0, "clean frame 1");
    assert!(fast.changed().is_empty());
    fast.present();
    ref_scene.present();
    assert!(fast.changed().is_empty(), "clean present() after clean frame produces nothing");
    assert_scenes_match(&fast, &ref_scene, &all_ids, "clean present()");

    // 3. Paint-only dirty (FILL + RADIUS on two children in reverse order of tree order):
    //    children and grandchildren of NodeId(12) and NodeId(9) must NOT cascade!
    for s in [&mut fast, &mut ref_scene] {
        s.set(NodeId(12), prop::FILL, Color::rgba(0.8, 0.1, 0.2, 1.0));
        s.set(NodeId(9), prop::RADIUS, Corners::all(8.0));
    }
    step_both(&mut fast, &mut ref_scene, 2.0 / 120.0, "sparse paint-only set");
    assert_eq!(
        fast.changed().iter().map(|p| p.node).collect::<Vec<_>>(),
        vec![NodeId(9), NodeId(12)],
        "paint-only changes emit in tree order without cascading to grandchildren"
    );

    // 4. Child marked paint_dirty BEFORE parent marked dirty in the same commit:
    //    must still cascade from parent through child down to grandchild!
    for s in [&mut fast, &mut ref_scene] {
        s.set(NodeId(9), prop::FILL, Color::rgba(0.1, 0.9, 0.3, 1.0));
        s.set_frame(NodeId(3), Rect::new(24.0, 0.0, 240.0, 48.0), Spring::SMOOTH);
    }
    step_both(&mut fast, &mut ref_scene, 3.0 / 120.0, "child paint_dirty before parent dirty");
    step_both(&mut fast, &mut ref_scene, 4.0 / 120.0, "cascading spring tick");

    // 5. Post-frame present() with both land_frame and paint-only set (with trace enabled too).
    let fast_buf = SharedBuffer::default();
    let ref_buf = SharedBuffer::default();
    let hdr = TraceHeader { launch: "test".into(), width: 800.0, height: 600.0, hz: 120.0, scale: 1.0 };
    fast.set_trace(Some(MotionTrace::new(fast_buf.clone(), &hdr).unwrap()));
    ref_scene.set_trace(Some(MotionTrace::new(ref_buf.clone(), &hdr).unwrap()));
    step_both(&mut fast, &mut ref_scene, 5.0 / 120.0, "trace enabled dirty_all");
    for s in [&mut fast, &mut ref_scene] {
        s.land_frame(NodeId(5), Rect::new(18.0, 102.0, 200.0, 40.0));
        s.set(NodeId(14), prop::RADIUS, Corners::all(6.0));
        s.present();
    }
    assert_scenes_match(&fast, &ref_scene, &all_ids, "present() after frame()");

    // 6. Settle springs, unmount a subtree (animated exit + retirement), pixel scale, compact.
    for k in 6..120 {
        step_both(&mut fast, &mut ref_scene, k as f64 / 120.0, "settling");
    }
    for s in [&mut fast, &mut ref_scene] {
        s.remove(NodeId(8));
    }
    for k in 0..40 {
        step_both(&mut fast, &mut ref_scene, 1.1 + k as f64 / 120.0, "animated exit + retire");
    }
    for s in [&mut fast, &mut ref_scene] {
        s.unmount(NodeId(7));
        s.set_pixel_scale(2.0);
    }
    step_both(&mut fast, &mut ref_scene, 2.0, "unmount + pixel scale");
    for s in [&mut fast, &mut ref_scene] {
        s.set(NodeId(11), prop::FILL, Color::rgba(0.5, 0.5, 0.5, 1.0));
        s.shrink_to_live();
    }
    step_both(&mut fast, &mut ref_scene, 2.01, "dirty across shrink_to_live");

    // 7. Timed paint-only animation ticks only that single node per frame.
    for s in [&mut fast, &mut ref_scene] {
        s.animate(NodeId(11), prop::RADIUS, Corners::all(12.0), Curve::tween(0.1, Easing::EASE_OUT));
    }
    step_both(&mut fast, &mut ref_scene, 2.02, "timed radius start");
    step_both(&mut fast, &mut ref_scene, 2.05, "timed radius mid");
    assert_eq!(fast.changed().len(), 1);
    assert_eq!(fast.changed()[0].node, NodeId(11));
    assert_eq!(fast_buf.contents(), ref_buf.contents(), "JSONL motion trace matches bit-for-bit");
}
