use super::*;
use crate::{Curve, Easing, MotionTrace, SharedBuffer, TraceHeader, Transition};

fn assert_scenes_match(fast: &Scene, reference: &Scene, ids: &[NodeId], step: &str) {
    assert_eq!(fast.changed(), reference.changed(), "{step}: changed slice mismatch");
    for &id in ids {
        assert_eq!(fast.contains(id), reference.contains(id), "{step}: contains({id:?})");
        assert_eq!(fast.presented(id), reference.presented(id), "{step}: presented({id:?})");
        assert_eq!(fast.exact_rect(id), reference.exact_rect(id), "{step}: exact_rect({id:?})");
        assert_eq!(fast.world(id), reference.world(id), "{step}: world({id:?})");
        assert_eq!(fast.rest(id), reference.rest(id), "{step}: rest({id:?})");
    }
    assert!(
        fast.nodes.iter().all(|n| !n.is_dirty() && !n.is_paint_dirty() && !n.cascades()),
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

#[test]
fn shrink_to_live_with_many_live_nodes_preserves_order_and_is_idempotent() {
    let mut scene = Scene::new();
    scene.insert(NodeId(1), NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
    for i in 2..=100u64 {
        scene.insert(
            NodeId(i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 10.0, 120.0, 8.0)).parent(NodeId(1)),
            Mount::Initial,
        );
    }
    scene.frame_at(0.0);
    assert_eq!(scene.len(), 100);
    assert!(!scene.order_dirty && scene.order.len() == 100);
    let nodes_ptr = scene.nodes.as_ptr();
    let order_ptr = scene.order.as_ptr();
    let dirty_cap = scene.dirty_slots.capacity();
    assert!(dirty_cap >= 100);

    // >64 live nodes and 0 dead nodes: shrink_to_live must be a true no-op.
    scene.shrink_to_live();
    assert_eq!(scene.nodes.as_ptr(), nodes_ptr, "nodes must not reallocate with 0 dead nodes");
    assert_eq!(scene.order.as_ptr(), order_ptr, "order must not be cleared or reallocated");
    assert_eq!(scene.order.len(), 100);
    assert!(!scene.order_dirty);
    assert_eq!(scene.dirty_slots.capacity(), dirty_cap);

    // Unmount 50 nodes after growing sparse (500 temporary nodes), then dirty >=33 live nodes
    // before shrink_to_live: first call compacts, second call allocates and moves nothing.
    for i in 200..700u64 {
        scene.insert(NodeId(i), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)).parent(NodeId(1)), Mount::Initial);
    }
    scene.frame_at(0.1);
    for i in (51..=100u64).chain(200..700u64) {
        scene.unmount(NodeId(i));
    }
    scene.frame_at(0.2);
    assert_eq!(scene.len(), 50);
    for i in 2..=40u64 {
        scene.set(NodeId(i), prop::OPACITY, 0.75);
    }
    assert!(scene.dirty_slots.len() >= 33);

    scene.shrink_to_live();
    let nodes_ptr1 = scene.nodes.as_ptr();
    let rests_ptr1 = scene.rests.as_ptr();
    let dirty_ptr1 = scene.dirty_slots.as_ptr();
    let dirty_cap1 = scene.dirty_slots.capacity();

    scene.shrink_to_live();
    assert_eq!(scene.nodes.as_ptr(), nodes_ptr1, "second shrink_to_live must be idempotent on nodes");
    assert_eq!(scene.rests.as_ptr(), rests_ptr1, "second shrink_to_live must be idempotent on rests");
    assert_eq!(scene.dirty_slots.as_ptr(), dirty_ptr1, "second shrink_to_live must be idempotent on dirty_slots");
    assert_eq!(scene.dirty_slots.capacity(), dirty_cap1);
}

#[test]
fn exact_rect_preserves_unquantized_shown_rect() {
    for scale in [1.0f32, 1.5, 2.0] {
        let mut scene = Scene::new();
        scene.set_pixel_scale(scale);
        let parent = NodeId(1);
        let child = NodeId(2);
        let p_frame = Rect::new(1.1111, 2.2222, 200.0, 200.0);
        let c_frame = Rect::new(11.2345, 2.5669, 48.0049, 48.0049);
        scene.insert(parent, NodeSpec::new(p_frame), Mount::Initial);
        scene.insert(child, NodeSpec::new(c_frame).parent(parent), Mount::Initial);

        assert_eq!(scene.exact_rect(child), None, "scale {scale}: None before first present");
        scene.frame_at(0.0);

        let expected = Rect::new(p_frame.x + c_frame.x, p_frame.y + c_frame.y, c_frame.w, c_frame.h);
        let exact = scene.exact_rect(child).expect("exact_rect present after frame");
        let snapped = scene.presented(child).expect("presented present after frame").rect;
        assert_eq!(exact, expected, "scale {scale}: exact_rect must match unquantized shown rect");
        assert_ne!(snapped, exact, "scale {scale}: Presented::rect stays 1/64-quantized");

        let off = Vec2::new(0.0031, -0.0027);
        scene.set(child, prop::OFFSET, off);
        scene.frame_at(1.0 / 60.0);
        let expected_off = Rect::new(
            (f64::from(p_frame.x) + f64::from(c_frame.x) + f64::from(off.x)) as f32,
            (f64::from(p_frame.y) + f64::from(c_frame.y) + f64::from(off.y)) as f32,
            c_frame.w,
            c_frame.h,
        );
        assert_eq!(scene.exact_rect(child), Some(expected_off), "scale {scale}: exact_rect includes offset");

        scene.shrink_to_live();
        assert_eq!(scene.exact_rect(child), Some(expected_off), "scale {scale}: survives compaction");

        scene.unmount(child);
        assert_eq!(scene.exact_rect(child), None, "scale {scale}: None after unmount");
    }
}

#[test]
fn paint_changed_omits_unmoved_children_on_parent_size_only_resize() {
    let mut scene = Scene::new();
    let parent = NodeId(1);
    let fixed = NodeId(2);
    let grand = NodeId(3);
    let trailing = NodeId(4);
    scene.insert(parent, NodeSpec::new(Rect::new(0.0, 0.0, 300.0, 200.0)), Mount::Initial);
    scene.insert(fixed, NodeSpec::new(Rect::new(10.0, 10.0, 50.0, 20.0)).parent(parent), Mount::Initial);
    scene.insert(grand, NodeSpec::new(Rect::new(2.0, 2.0, 12.0, 12.0)).parent(fixed), Mount::Initial);
    scene.insert(trailing, NodeSpec::new(Rect::new(260.0, 10.0, 30.0, 20.0)).parent(parent), Mount::Initial);
    scene.set_ride_trailing(trailing, true);
    scene.frame_at(0.0);

    // Width-only resize at same origin (0, 0): `fixed` and `grand` keep bit-identical presented
    // pose, exact rect, and rest state, so `paint_changed` skips them while `changed` keeps all.
    scene.land_frame(parent, Rect::new(0.0, 0.0, 301.0, 200.0));
    scene.frame_at(1.0 / 165.0);
    assert!(scene.paint_changed().contains(&parent));
    assert!(!scene.paint_changed().contains(&fixed), "unmoved child omitted from paint_changed");
    assert!(!scene.paint_changed().contains(&grand), "unmoved grandchild omitted from paint_changed");

    // Child with its own paint-only change IS still reported.
    scene.land_frame(parent, Rect::new(0.0, 0.0, 302.0, 200.0));
    scene.set(fixed, prop::FILL, Color::rgba(1.0, 0.0, 0.0, 1.0));
    scene.frame_at(2.0 / 165.0);
    assert!(scene.paint_changed().contains(&parent));
    assert!(scene.paint_changed().contains(&fixed), "own paint_dirty child included");
    assert!(!scene.paint_changed().contains(&grand), "unchanged grandchild still omitted");

    // Origin shift moves descendants' root-space rects: all children ARE reported.
    scene.land_frame(parent, Rect::new(1.0, 0.0, 302.0, 200.0));
    scene.frame_at(3.0 / 165.0);
    assert!(scene.paint_changed().contains(&parent));
    assert!(scene.paint_changed().contains(&fixed));
    assert!(scene.paint_changed().contains(&grand));
    assert!(scene.paint_changed().contains(&trailing));
}

#[test]
fn counter_slide_cancels_bit_identically_across_binade_boundaries() {
    for scale in [1.0f32, 1.5, 2.0] {
        for base_x in [240.3f32, 250.25, 255.75, 490.3, 505.25, 511.75] {
            let mut scene = Scene::new();
            scene.set_pixel_scale(scale);
            let ancestor = NodeId(1);
            let label = NodeId(2);
            let base_text = NodeId(3);
            let sheen = NodeId(4);
            let lit = NodeId(5);
            let lit_text = NodeId(6);

            scene.insert(ancestor, NodeSpec::new(Rect::new(0.0, 0.0, 900.0, 80.0)), Mount::Initial);
            scene.insert(label, NodeSpec::new(Rect::new(base_x, 12.25, 160.0, 20.0)).parent(ancestor), Mount::Initial);
            scene.insert(base_text, NodeSpec::new(Rect::new(0.0, 0.0, 160.0, 20.0)).parent(label), Mount::Initial);
            scene.insert(sheen, NodeSpec::new(Rect::new(0.0, 0.0, 48.0, 20.0)).parent(label), Mount::Initial);
            scene.insert(lit, NodeSpec::new(Rect::new(0.0, 0.0, 48.0, 20.0)).parent(sheen), Mount::Initial);
            scene.insert(lit_text, NodeSpec::new(Rect::new(0.0, 0.0, 160.0, 20.0)).parent(lit), Mount::Initial);
            scene.frame_at(0.0);

            // Sweep across 256 / 512 pt binades at rest: lit_text stays bit-identical to base_text.
            for step in 1..=40 {
                let ow = -48.0 + (step as f32) * 5.7131;
                scene.set(sheen, prop::OFFSET, Vec2::new(ow, 0.0));
                scene.set(lit, prop::OFFSET, Vec2::new(-ow, 0.0));
                scene.frame_at(step as f64 / 60.0);
                assert_eq!(
                    scene.exact_rect(lit_text).unwrap().x.to_bits(),
                    scene.exact_rect(base_text).unwrap().x.to_bits(),
                    "scale {scale} base_x {base_x} ow {ow}: exact_rect.x must cancel bit-identically",
                );
                assert_eq!(
                    scene.presented(lit_text).unwrap().rect.x.to_bits(),
                    scene.presented(base_text).unwrap().rect.x.to_bits(),
                    "scale {scale} base_x {base_x} ow {ow}: Presented::rect.x must cancel bit-identically",
                );
                assert_eq!(scene.rest(lit_text), None);
                assert!(!scene.paint_changed().contains(&lit_text), "stationary lit_text omitted from paint_changed");
            }

            // Animate ancestor offset while sweeping: rest() and exact_rest() must stay bit-identical
            // to base_text so pixel_snap::Glide preserves g.rest == m.rest continuity.
            scene.animate(ancestor, prop::OFFSET, Vec2::new(14.3, 0.0), Spring::new(0.3, 0.0));
            for step in 1..=20 {
                let ow = -48.0 + (step as f32) * 11.317;
                scene.set(sheen, prop::OFFSET, Vec2::new(ow, 0.0));
                scene.set(lit, prop::OFFSET, Vec2::new(-ow, 0.0));
                scene.frame_at(1.0 + step as f64 / 60.0);
                assert_eq!(
                    scene.exact_rect(lit_text).unwrap().x.to_bits(),
                    scene.exact_rect(base_text).unwrap().x.to_bits(),
                    "animated scale {scale} base_x {base_x} ow {ow}: exact_rect.x",
                );
                assert_eq!(
                    scene.exact_rest(lit_text).map(|r| r.x.to_bits()),
                    scene.exact_rest(base_text).map(|r| r.x.to_bits()),
                    "animated scale {scale} base_x {base_x} ow {ow}: exact_rest.x",
                );
                assert_eq!(
                    scene.rest(lit_text).map(|r| r.x.to_bits()),
                    scene.rest(base_text).map(|r| r.x.to_bits()),
                    "animated scale {scale} base_x {base_x} ow {ow}: rest.x",
                );
            }
        }
    }
}

#[test]
fn exact_scroll_pose_and_exact_rest_with_y_f64_match_individual_queries() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);
    let parent = NodeId(1);
    let default_child = NodeId(2);
    let anchored_child = NodeId(3);
    let custom_anchor = Vec2::new(0.2, 0.8);

    scene.insert(parent, NodeSpec::new(Rect::new(1.25, 3.125, 240.0, 200.0)), Mount::Initial);
    scene.insert(
        default_child,
        NodeSpec::new(Rect::new(4.0, 12.3333, 80.0, 24.0)).parent(parent),
        Mount::Initial,
    );
    scene.insert(
        anchored_child,
        NodeSpec::new(Rect::new(4.0, 48.6667, 80.0, 24.0))
            .parent(parent)
            .transition(Transition::asymmetric(
                Transition::scale_anchor(0.92, custom_anchor),
                Transition::scale_anchor(0.95, Vec2::new(0.9, 0.1)),
            )),
        Mount::Initial,
    );

    // Before first present: both bundled queries return None.
    for id in [parent, default_child, anchored_child, NodeId(999)] {
        assert_eq!(scene.exact_scroll_pose(id), None);
        assert_eq!(scene.exact_rest_with_y_f64(id), None);
    }

    scene.frame_at(0.0);
    for id in [parent, default_child, anchored_child] {
        let expected_pose = Some((
            scene.exact_rect(id).unwrap(),
            scene.exact_y_f64(id).unwrap(),
            scene.anchor_frac(id).unwrap().y,
        ));
        assert_eq!(scene.exact_scroll_pose(id), expected_pose);
        assert_eq!(scene.exact_rest_with_y_f64(id), None);
    }
    assert_eq!(scene.exact_scroll_pose(default_child).unwrap().2, 0.5);
    assert_eq!(scene.exact_scroll_pose(anchored_child).unwrap().2, custom_anchor.y);

    // While animating, `exact_rest_with_y_f64` matches `(exact_rest, exact_rest_y_f64)` bit-for-bit.
    scene.animate(anchored_child, prop::OFFSET, Vec2::new(0.0, 33.3333), Spring::new(0.3, 0.0));
    scene.frame_at(1.0 / 60.0);
    let expected_rest = (
        scene.exact_rest(anchored_child).expect("moving exact_rest"),
        scene.exact_rest_y_f64(anchored_child).expect("moving exact_rest_y_f64"),
    );
    let bundled_rest = scene.exact_rest_with_y_f64(anchored_child).expect("bundled rest");
    assert_eq!(bundled_rest.0, expected_rest.0);
    assert_eq!(bundled_rest.1.to_bits(), expected_rest.1.to_bits());

    // Survives compaction and clears on unmount.
    scene.shrink_to_live();
    assert_eq!(
        scene.exact_scroll_pose(anchored_child),
        Some((
            scene.exact_rect(anchored_child).unwrap(),
            scene.exact_y_f64(anchored_child).unwrap(),
            scene.anchor_frac(anchored_child).unwrap().y,
        ))
    );
    scene.unmount(anchored_child);
    assert_eq!(scene.exact_scroll_pose(anchored_child), None);
    assert_eq!(scene.exact_rest_with_y_f64(anchored_child), None);
}

#[test]
fn rest_omits_same_grid_cell_deltas_while_preserving_exact_rest_and_multi_cell_motion() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(2.0);
    let id = NodeId(1);
    scene.insert(id, NodeSpec::new(Rect::new(0.0, 200.0, 400.0, 50.0)), Mount::Initial);
    scene.frame_at(0.0);

    // Animate by +1.0 pt on a 1.0 s linear tween so we can sample exact sub-grid and >= 1-cell
    // residuals without spring early-settling.
    scene.animate(id, prop::OFFSET, Vec2::new(0.0, 1.0), Curve::linear(1.0));
    let target = Rect::new(0.0, 201.0, 400.0, 50.0);

    // At 2x scale one grid cell is 1/128 pt (0.0078125).
    // 1. Exactly 1 grid cell away: presented and target land on distinct grid cells.
    scene.frame_at(127.0 / 128.0);
    assert_eq!(scene.presented(id).unwrap().rect, Rect::new(0.0, 200.0 + 127.0 / 128.0, 400.0, 50.0));
    assert_eq!(scene.rest(id), Some(target));
    assert_eq!(scene.exact_rest(id), Some(target));

    // 2. Within half a grid cell (0.002 pt): both snap to the exact same presented cell.
    scene.frame_at(0.998);
    assert_eq!(scene.presented(id).unwrap().rect, target);
    assert_eq!(scene.rest(id), None);
    assert_eq!(scene.exact_rest(id), Some(target));
    assert_ne!(scene.exact_rect(id).unwrap(), target);

    // 3. Single f32 ULP below 201.0 (1/65536 pt): rest() reports no motion, exact_rest() keeps it.
    scene.frame_at(1.0 - 1.0 / 65_536.0);
    assert_eq!(scene.presented(id).unwrap().rect, target);
    assert_eq!(scene.rest(id), None);
    assert_eq!(scene.exact_rest(id), Some(target));
    assert_eq!(scene.exact_rect(id).unwrap().y, 201.0f32 - (1.0f32 / 65_536.0));
}

#[test]
fn rest_uses_last_presented_pixel_scale_and_snaps_fractional_targets() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.0);
    let id = NodeId(1);
    scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)), Mount::Initial);
    scene.frame_at(0.0);

    // At 1x scale one grid cell is 1/64 pt (0.015625), half a cell is 1/128 pt (0.0078125).
    // At t = 0.994 the remaining delta is 0.006 pt: same cell at 1x, distinct cell at 4x (1/256 pt).
    scene.animate(id, prop::OFFSET, Vec2::new(0.0, 1.0), Curve::linear(1.0));
    scene.frame_at(0.994);
    let target = Rect::new(0.0, 1.0, 40.0, 20.0);
    assert_eq!(scene.presented(id).unwrap().rect, target);
    assert_eq!(scene.rest(id), None);
    assert_eq!(scene.exact_rest(id), Some(target));

    // Changing pixel scale before presenting must keep rest() on the last presented 1x grid.
    scene.set_pixel_scale(4.0);
    assert_eq!(scene.presented(id).unwrap().rect, target);
    assert_eq!(scene.rest(id), None);

    // Presenting on the 4x grid resolves the 0.006 pt delta onto distinct cells.
    scene.present();
    assert_eq!(scene.presented(id).unwrap().rect, Rect::new(0.0, 254.0 / 256.0, 40.0, 20.0));
    assert_eq!(scene.rest(id), Some(target));

    // Genuine >= 1-cell motion toward a non-grid-aligned target returns the snapped target while
    // exact_rest() stays unquantized.
    let frac_id = NodeId(2);
    scene.insert(frac_id, NodeSpec::new(Rect::new(0.0, 200.0, 400.0, 50.0)), Mount::Initial);
    scene.frame_at(2.0);
    scene.set_pixel_scale(2.0);
    scene.animate(frac_id, prop::OFFSET, Vec2::new(0.0, 1.01), Curve::linear(1.0));
    scene.frame_at(2.5);
    let exact_target = Rect::new(0.0, 201.01, 400.0, 50.0);
    let snapped_target = snap_rect(exact_target, 2.0);
    assert_ne!(snapped_target, exact_target);
    assert_eq!(scene.rest(frac_id), Some(snapped_target));
    assert_eq!(scene.exact_rest(frac_id), Some(exact_target));
}

#[test]
fn custom_prop_ticks_stay_self_only_without_cascading_active_or_resting_descendants() {
    const CUSTOM_MIN: Prop<f32> = Prop::custom(64, crate::PropClass::Other);
    const CUSTOM_W: Prop<f32> = Prop::custom(103, crate::PropClass::Shape);

    let mut scene = Scene::new();
    let (root, active_child, active_grand, resting_child, resting_grand) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 200.0, 120.0)), Mount::Initial);
    scene.insert(active_child, NodeSpec::new(Rect::new(10.0, 12.0, 80.0, 30.0)).parent(root), Mount::Initial);
    scene.insert(active_grand, NodeSpec::new(Rect::new(4.0, 6.0, 24.0, 12.0)).parent(active_child), Mount::Initial);
    let rc_slot = scene.insert_lazy_resting(
        resting_child,
        Some(root),
        None,
        Rect::new(10.0, 50.0, 80.0, 30.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    scene.insert_lazy_resting(
        resting_grand,
        Some(resting_child),
        Some(rc_slot),
        Rect::new(6.0, 4.0, 20.0, 10.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    scene.frame_at(0.0);
    assert_eq!((scene.materialized_len(), scene.resting_len()), (3, 2));
    let desc = [active_child, active_grand, resting_child, resting_grand];
    let before: Vec<Presented> = desc.iter().map(|&id| scene.presented(id).unwrap()).collect();

    scene.set(root, CUSTOM_MIN, 0.0);
    scene.animate(root, CUSTOM_MIN, 1.0, Spring::SMOOTH);
    scene.set(root, CUSTOM_W, 200.0);
    scene.animate(root, CUSTOM_W, 320.0, Spring::SMOOTH);
    let ri = scene.slot(root).unwrap();
    assert!(!scene.nodes[ri].is_dirty() && scene.nodes[ri].is_paint_dirty());

    assert!(scene.frame_at(1.0 / 60.0).animating);
    assert_eq!(scene.changed().len(), 1);
    assert_eq!(scene.changed()[0].node, root);
    assert_eq!(scene.paint_changed(), &[root]);
    assert_eq!((scene.materialized_len(), scene.resting_len()), (3, 2));
    let w1 = scene.store().get(root, CUSTOM_W).unwrap();
    assert!(w1 > 200.0 && w1 < 320.0, "w1={w1}");
    assert_eq!(scene.get(root, CUSTOM_W), Some(w1));

    // Subsequent tick arrives strictly via `store.touched_tracks()`.
    assert!(scene.frame_at(2.0 / 60.0).animating);
    assert_eq!(scene.changed().len(), 1);
    assert_eq!(scene.changed()[0].node, root);
    assert_eq!(scene.paint_changed(), &[root]);
    assert!(scene.is_resting(resting_child) && scene.is_resting(resting_grand));
    let w2 = scene.store().get(root, CUSTOM_W).unwrap();
    assert!(w2 > w1 && w2 < 320.0, "w1={w1} w2={w2}");
    for (&id, expected) in desc.iter().zip(&before) {
        assert_eq!(scene.presented(id).unwrap(), *expected);
    }

    // Settling custom tracks remains self-only; an explicit `land_frame` still updates descendants.
    assert!(!scene.frame_at(10.0).animating);
    assert_eq!(scene.changed().len(), 1);
    assert_eq!(scene.changed()[0].node, root);
    assert_eq!(scene.store().get(root, CUSTOM_W), Some(320.0));
    assert_eq!(scene.store().get(root, CUSTOM_MIN), Some(1.0));
    assert_eq!((scene.materialized_len(), scene.resting_len()), (3, 2));

    scene.land_frame(root, Rect::new(20.0, 0.0, 320.0, 120.0));
    scene.present();
    assert_eq!(scene.presented(active_child).unwrap().rect.x, 30.0);
    assert_eq!(scene.presented(resting_child).unwrap().rect.x, 30.0);
    assert_eq!((scene.materialized_len(), scene.resting_len()), (3, 2));
}

#[allow(clippy::too_many_arguments)]
fn ref_same_paint_pose(
    prev: &Presented,
    cur: &Presented,
    pw: Rect,
    cw: Rect,
    po: Vec2,
    co: Vec2,
    pr: Rest,
    cr: Rest,
) -> bool {
    const ANIM_MASK: u32 = flags::ANIMATED | flags::ANCESTOR_ANIMATED;
    let r_eq = |a: Rect, b: Rect| {
        a.x.to_bits() == b.x.to_bits()
            && a.y.to_bits() == b.y.to_bits()
            && a.w.to_bits() == b.w.to_bits()
            && a.h.to_bits() == b.h.to_bits()
    };
    let v_eq = |a: Vec2, b: Vec2| a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits();
    r_eq(prev.rect, cur.rect)
        && r_eq(pw, cw)
        && v_eq(po, co)
        && pr.origin_x.to_bits() == cr.origin_x.to_bits()
        && pr.origin_y.to_bits() == cr.origin_y.to_bits()
        && pr.moving == cr.moving
        && (!cr.moving
            || (pr.w.to_bits() == cr.w.to_bits()
                && pr.h.to_bits() == cr.h.to_bits()
                && pr.rest_x.to_bits() == cr.rest_x.to_bits()
                && pr.rest_y.to_bits() == cr.rest_y.to_bits()
                && (prev.flags & ANIM_MASK != 0) == (cur.flags & ANIM_MASK != 0)))
        && prev.opacity.to_bits() == cur.opacity.to_bits()
        && v_eq(prev.transform.translate, cur.transform.translate)
        && v_eq(prev.transform.scale, cur.transform.scale)
        && prev.transform.rotate.to_bits() == cur.transform.rotate.to_bits()
        && v_eq(prev.anchor, cur.anchor)
        && prev.blur.to_bits() == cur.blur.to_bits()
        && prev.radius.0.map(f32::to_bits) == cur.radius.0.map(f32::to_bits)
        && [prev.fill.r, prev.fill.g, prev.fill.b, prev.fill.a].map(f32::to_bits)
            == [cur.fill.r, cur.fill.g, cur.fill.b, cur.fill.a].map(f32::to_bits)
        && prev.mask.inset.0.map(f32::to_bits) == cur.mask.inset.0.map(f32::to_bits)
        && prev.mask.feather.0.map(f32::to_bits) == cur.mask.feather.0.map(f32::to_bits)
        && prev.phase == cur.phase
        && prev.in_flow == cur.in_flow
        && prev.draw.to_bits() == cur.draw.to_bits()
}

#[test]
fn same_paint_pose_compact_matches_reference_and_plain_active_fast_path() {
    let capture = |s: &Scene, i: usize| -> (storage::PrevPaintPose, Presented) {
        let n = &s.nodes[i];
        let extra = n.last.has_extra().then(|| s.presented_extras.get(&(i as u32)).copied()).flatten();
        let prev = storage::PrevPaintPose {
            last: n.last,
            extra,
            world: n.world,
            origin: n.origin,
            rest: s.rests[i],
            scale: s.presented_scale,
        };
        (prev, s.presented_slot(i).expect("presented"))
    };

    let mut s = Scene::new();
    s.set_pixel_scale(1.0);
    let n = NodeId(1);
    let exact = NodeId(2);
    s.insert(n, NodeSpec::new(Rect::new(0.01, 0.0, 20.0, 10.0)).transition(Transition::opacity()), Mount::Initial);
    s.insert(exact, NodeSpec::new(Rect::new(1.0, 0.0, 20.0, 10.0)), Mount::Initial);
    s.frame_at(0.0);
    let ni = s.slot(n).unwrap();
    let ei = s.slot(exact).unwrap();

    // Scale change: fractional edge diverges between 1x and 2x; integer edge matches at 4x.
    let (prev_n, pres_n) = capture(&s, ni);
    let cur_2x = Presented { rect: snap_rect(Rect::new(0.01, 0.0, 20.0, 10.0), 2.0), ..pres_n };
    let vis_n = s.node_visual(ni);
    let anc_n = s.node_anchor(ni);
    let got_2x = storage::same_paint_pose_compact(
        &prev_n, &cur_2x, prev_n.world, prev_n.origin, prev_n.rest, 2.0, vis_n, anc_n, 0, true,
    );
    assert!(!got_2x);
    assert_eq!(got_2x, ref_same_paint_pose(&pres_n, &cur_2x, prev_n.world, prev_n.world, prev_n.origin, prev_n.origin, prev_n.rest, prev_n.rest));

    let (prev_e, pres_e) = capture(&s, ei);
    let cur_4x = Presented { rect: snap_rect(Rect::new(1.0, 0.0, 20.0, 10.0), 4.0), ..pres_e };
    assert!(storage::same_paint_pose_compact(
        &prev_e, &cur_4x, prev_e.world, prev_e.origin, prev_e.rest, 4.0, s.node_visual(ei), s.node_anchor(ei), 0, false,
    ));

    // Non-base visual difference with `prev.extra == None` (`cur_matches_base = false`).
    let mut diff_fill = pres_n;
    diff_fill.fill = Color::rgba(0.5, 0.2, 0.1, 1.0);
    assert!(!storage::same_paint_pose_compact(
        &prev_n, &diff_fill, prev_n.world, prev_n.origin, prev_n.rest, 1.0, vis_n, anc_n, 0, false,
    ));

    // `rest.moving` gates rest-rect and `ANIMATED | ANCESTOR_ANIMATED` comparisons.
    let mut p_mov = prev_n;
    let mut r_mov = prev_n.rest;
    p_mov.rest.moving = true;
    r_mov.moving = true;
    p_mov.last.flags = flags::ANIMATED;
    let mut c_mov = Presented { flags: 0, ..pres_n };
    let pres_mov = Presented { flags: flags::ANIMATED, ..pres_n };
    assert_eq!(
        storage::same_paint_pose_compact(&p_mov, &c_mov, p_mov.world, p_mov.origin, r_mov, 1.0, vis_n, anc_n, 0, true),
        ref_same_paint_pose(&pres_mov, &c_mov, p_mov.world, p_mov.world, p_mov.origin, p_mov.origin, p_mov.rest, r_mov),
    );
    assert!(!storage::same_paint_pose_compact(
        &p_mov, &c_mov, p_mov.world, p_mov.origin, r_mov, 1.0, vis_n, anc_n, 0, true,
    ));
    c_mov.flags = flags::ANIMATED;
    r_mov.rest_x += 1.0;
    assert!(!storage::same_paint_pose_compact(
        &p_mov, &c_mov, p_mov.world, p_mov.origin, r_mov, 1.0, vis_n, anc_n, 0, true,
    ));
    p_mov.rest.moving = false;
    r_mov.moving = false;
    c_mov.flags = 0;
    assert!(storage::same_paint_pose_compact(
        &p_mov, &c_mov, p_mov.world, p_mov.origin, r_mov, 1.0, vis_n, anc_n, 0, true,
    ));
    assert!(ref_same_paint_pose(&pres_mov, &c_mov, p_mov.world, p_mov.world, p_mov.origin, p_mov.origin, p_mov.rest, r_mov));

    // `has_extra` via non-base fill and anchor snapshot, then `Phase::Exiting { generation }`.
    let next_anc = Vec2::new(0.2, 0.8);
    s.snapshot_anchor_before_change(ei, next_anc);
    s.set_node_anchor(ei, next_anc);
    let (prev_anc, pres_anc) = capture(&s, ei);
    assert!(prev_anc.extra.is_some());
    let shifted_anc = Presented { anchor: Vec2::new(1.0 + 0.2 * 20.0, 0.8 * 10.0), ..pres_anc };
    assert!(!storage::same_paint_pose_compact(
        &prev_anc, &shifted_anc, prev_anc.world, prev_anc.origin, prev_anc.rest, 1.0, s.node_visual(ei), next_anc, 0, false,
    ));

    s.set(n, prop::FILL, Color::rgba(0.9, 0.2, 0.1, 1.0));
    s.frame_at(0.01);
    s.remove(n);
    s.frame_at(0.02);
    let (prev_ex, pres_ex) = capture(&s, ni);
    assert!(prev_ex.extra.is_some());
    let Phase::Exiting { generation } = pres_ex.phase else { panic!("expected exiting phase") };
    assert!(storage::same_paint_pose_compact(
        &prev_ex, &pres_ex, prev_ex.world, prev_ex.origin, prev_ex.rest, 1.0, s.node_visual(ni), anc_n, 0, false,
    ));
    let mut bad_gen = pres_ex;
    bad_gen.phase = Phase::Exiting { generation: generation + 1 };
    assert!(!storage::same_paint_pose_compact(
        &prev_ex, &bad_gen, prev_ex.world, prev_ex.origin, prev_ex.rest, 1.0, s.node_visual(ni), anc_n, 0, false,
    ));
    let mut bad_mask = pres_ex;
    bad_mask.mask = Mask { inset: Sides([1.0; 4]), feather: Sides::ZERO };
    assert!(!storage::same_paint_pose_compact(
        &prev_ex, &bad_mask, prev_ex.world, prev_ex.origin, prev_ex.rest, 1.0, s.node_visual(ni), anc_n, 0, false,
    ));

    // Plain-active fast path matches full `compute` bit-for-bit (including `edge_frame` and moving parent).
    let (mut fast, mut ref_s) = (Scene::new(), Scene::new());
    let (parent, child) = (NodeId(10), NodeId(11));
    let edge_rect = Rect::new(1000.0, 0.0, 1e-4, 10.0);
    for sc in [&mut fast, &mut ref_s] {
        sc.set_pixel_scale(1.5);
        sc.insert(parent, NodeSpec::new(Rect::new(5.0, 8.0, 200.0, 100.0)), Mount::Initial);
        sc.insert(child, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)).parent(parent).opacity(0.75).radius(4.0), Mount::Initial);
        sc.frame_at(0.0);
        sc.land_frame(child, edge_rect);
        sc.set_frame(parent, Rect::new(60.0, 20.0, 200.0, 100.0), Spring::SMOOTH);
        sc.set_time(0.02);
        sc.store.tick();
    }
    let pi = fast.slot(parent).unwrap();
    let ci = fast.slot(child).unwrap();
    assert!(fast.nodes[ci].edge_frame());
    assert!(fast.plain_active_frame(pi).is_none());
    let (fp_p, fp_v, _) = fast.compute(pi, 1.5, false, true, false, true);
    fast.store_last_pose(pi, &fp_p, true, fp_v);
    let (rp_p, rp_v, _) = ref_s.compute(pi, 1.5, false, true, false, true);
    ref_s.store_last_pose(pi, &rp_p, true, rp_v);
    let local = fast.plain_active_frame(ci).expect("plain active child");
    let (fp, fv) = fast.compute_plain(ci, local, 1.5, false, true);
    let (rp, rv, _) = ref_s.compute(ci, 1.5, false, false, true, true);
    assert_eq!(fp, rp);
    assert_eq!(fv, rv);
    assert_eq!(fast.rests[ci].origin_x.to_bits(), ref_s.rests[ci].origin_x.to_bits());
    assert_eq!(fast.rests[ci].origin_y.to_bits(), ref_s.rests[ci].origin_y.to_bits());
    assert_eq!(fast.rests[ci].rest_x.to_bits(), ref_s.rests[ci].rest_x.to_bits());
    assert_eq!(fast.rests[ci].rest_y.to_bits(), ref_s.rests[ci].rest_y.to_bits());
    assert_eq!(fast.rests[ci].moving, ref_s.rests[ci].moving);
    assert!(fast.rests[ci].moving);
}
