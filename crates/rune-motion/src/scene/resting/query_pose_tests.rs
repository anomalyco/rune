use super::*;

fn rect_bits(r: Rect) -> [u32; 4] {
    [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()]
}

#[test]
fn offscreen_and_rigid_pose_match_presented_and_rest_bit_for_bit() {
    for scale in [1.0_f32, 1.052_083_4, 1.25, 2.0] {
        let mut s = Scene::new();
        s.set_pixel_scale(scale);
        let count = 70usize; // exceeds 64-entry stack
        let mut prev = None;
        for idx in 0..count {
            let id = NodeId(idx as u64 + 1);
            let parent = (idx > 0).then_some(NodeId(idx as u64));
            let frame = match idx {
                0 => Rect::new(-0.0, -0.0, 900.0, 700.0),
                4 => Rect::new(0.1, 0.2, 100.3, 33.7),
                _ => Rect::new((idx as f32) * 0.37 + 0.1, (idx as f32) * 0.19, 200.5, 40.25),
            };
            let op = match idx {
                4 => 0.7,
                6 => 1.5, // clamps to 1.0
                _ => 1.0,
            };
            let rad = if idx == 3 { Corners::all(6.0) } else { Corners::ZERO };
            let c = Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 };
            prev = Some(s.insert_lazy_resting(id, parent, prev, frame, op, rad, c, None, false, 0.0));
        }
        assert!(s.offscreen_rect_with_parent_origin(NodeId(1), None, [0.0; 2], 0).is_none());
        assert!(s.rigid_child_pose_with_parent_origin(NodeId(1), None, [0.0; 2], 0, true).is_none());
        assert!(s.offscreen_rect_with_parent_origin(NodeId(99_999), None, [0.0; 2], 0).is_none());

        // Active siblings with non-default opacity, blur, rotate, scale, mask, and plain defaults.
        let root = NodeId(1);
        let a_plain = NodeId(200);
        let a_op = NodeId(201);
        let a_blur = NodeId(202);
        let a_rot = NodeId(203);
        let a_scale = NodeId(204);
        let a_mask = NodeId(205);
        for id in [a_plain, a_op, a_blur, a_rot, a_scale, a_mask] {
            s.insert(id, NodeSpec::new(Rect::new(12.3, 45.6, 80.0, 20.0)).parent(root), Mount::Initial);
        }
        s.set(a_op, prop::OPACITY, 0.5);
        s.set(a_blur, prop::BLUR, 2.0);
        s.set(a_rot, prop::ROTATION, 0.25);
        s.set(a_scale, prop::SCALE, 1.25);
        s.set(a_mask, prop::MASK, Sides::all(2.0));

        // Frame 0 presents resting chain + active siblings and updates cached `presented_snap`.
        s.frame_at(0.0);
        assert_eq!(s.presented_snap().scale().to_bits(), scale.to_bits());

        // Keep NodeId(2) active with nonzero cascaded intent, while NodeId(3..) stay resting.
        let a2 = s.active_or_promote(NodeId(2)).expect("active prefix");
        assert!(s.is_resting(NodeId(3)));
        s.nodes[a2].last = LastPose::from_presented_resting(1.0, Intent::OPACITY << 8);
        for k in 3u64..=7 {
            if let Some(SlotRef::Resting(rk)) = s.slot_ref(NodeId(k)) {
                s.resting.nodes[rk].set_ancestor_presented(k != 5);
                if k == 4 || k == 6 {
                    s.resting.nodes[rk].set_edge_frame(true);
                }
            }
        }
        // Queue an unpresented pending frame to verify queries still observe the presented pose.
        s.land_frame(NodeId(7), Rect::new(50.0, 60.0, 100.0, 20.0));

        // Check both stationary active ancestor, sub-f32-delta moving ancestor, and visibly moving.
        for &(moving, ox, rx) in &[
            (false, 1024.0 + 3e-5, 1024.0 + 3e-5),
            (true, 1.0, 1.0 + 1e-10),
            (true, 10.0, 42.5),
        ] {
            s.rests[a2].moving = moving;
            s.rests[a2].origin_x = ox;
            s.rests[a2].rest_x = rx;
            s.rests[a2].origin_y = 2.0;
            s.rests[a2].rest_y = 2.0;
            s.nodes[a2].origin = Vec2::new(ox as f32, 2.0);
            // Keep child 3 at 0 (same f32 origin/rest) and cancel at child 4 so `anc_moving` stays true.
            if let Some(SlotRef::Resting(r3)) = s.slot_ref(NodeId(3))
                && let Some(SlotRef::Resting(r4)) = s.slot_ref(NodeId(4))
            {
                let sub = (ox - 1.0).abs() < 1e-12;
                s.resting.nodes[r3].frame.x = if sub { 0.0 } else { 0.84 };
                s.resting.nodes[r4].frame.x = if sub { -1.0 } else { 1.21 };
            }

            let mut off_stack = [(NodeId(0), [0.0_f64; 2], 0u32); 64];
            let mut off_len = 0usize;
            let mut rig_stack = [(NodeId(0), [0.0_f64; 2], 0u32, true); 64];
            let mut rig_len = 0usize;
            for idx in 0..count {
                let id = NodeId(idx as u64 + 1);
                let wp = (idx > 0).then_some(NodeId(idx as u64));
                let exp = s.presented(id).expect("expected");
                let exp_rest = s.rest(id).is_some();

                let (opid, oporig, opint) = match wp {
                    Some(p) if off_len > 0 && off_stack[off_len - 1].0 == p => {
                        (Some(p), off_stack[off_len - 1].1, off_stack[off_len - 1].2)
                    }
                    _ => (None, [0.0; 2], 0),
                };
                let exp_plain = exp.opacity == 1.0
                    && exp.blur == 0.0
                    && exp.mask.is_none()
                    && exp.transform.rotate == 0.0
                    && exp.transform.scale.x == 1.0
                    && exp.phase == Phase::Present;
                match s.offscreen_rect_with_parent_origin(id, opid, oporig, opint) {
                    Some((edges, orig, cint)) => {
                        assert!(exp_plain, "s={scale} idx={idx} moving={moving}");
                        let r = Rect::from_edges(edges[0], edges[1], edges[2], edges[3]);
                        assert_eq!(rect_bits(r), rect_bits(exp.rect), "off rect s={scale} idx={idx}");
                        assert_eq!(orig[0].to_bits(), s.exact_x_f64(id).unwrap().to_bits());
                        assert_eq!(orig[1].to_bits(), s.exact_y_f64(id).unwrap().to_bits());
                        if off_len < off_stack.len() {
                            off_stack[off_len] = (id, orig, cint);
                            off_len += 1;
                        }
                    }
                    None => assert!(!exp_plain, "s={scale} idx={idx} expected plain"),
                }

                let (rpid, rporig, rpint, rpmov) = match wp {
                    Some(p) if rig_len > 0 && rig_stack[rig_len - 1].0 == p => {
                        let e = rig_stack[rig_len - 1];
                        (Some(p), e.1, e.2, e.3)
                    }
                    _ => (None, [0.0; 2], 0, true),
                };
                let (rp, rorig, rcint, rmov) =
                    s.rigid_child_pose_with_parent_origin(id, rpid, rporig, rpint, rpmov).expect("rigid");
                assert_eq!(rp.has_rest, exp_rest, "has_rest s={scale} idx={idx} moving={moving}");
                assert_eq!(rp.is_resting, s.is_resting(id));
                assert_eq!(rect_bits(rp.rect), rect_bits(exp.rect), "rig rect s={scale} idx={idx}");
                assert_eq!(rorig[0].to_bits(), s.exact_x_f64(id).unwrap().to_bits());
                assert_eq!(rorig[1].to_bits(), s.exact_y_f64(id).unwrap().to_bits());
                if rp.is_resting {
                    assert_eq!(rp.anchor.x.to_bits(), exp.anchor.x.to_bits());
                    assert_eq!(rp.anchor.y.to_bits(), exp.anchor.y.to_bits());
                    assert_eq!(rp.opacity.to_bits(), exp.opacity.to_bits());
                    assert_eq!(rp.radius.0.map(f32::to_bits), exp.radius.0.map(f32::to_bits));
                    assert_eq!(
                        [rp.fill.r, rp.fill.g, rp.fill.b, rp.fill.a].map(f32::to_bits),
                        [exp.fill.r, exp.fill.g, exp.fill.b, exp.fill.a].map(f32::to_bits)
                    );
                    assert_eq!(rp.flags, exp.flags, "rig flags s={scale} idx={idx}");
                }
                if rig_len < rig_stack.len() {
                    rig_stack[rig_len] = (id, rorig, rcint, rmov);
                    rig_len += 1;
                }
            }
        }

        // Active plain vs filtered nodes + bogus parent mismatch fallback.
        let (pe, _, _) = s.offscreen_rect_with_parent_origin(a_plain, None, [0.0; 2], 0).expect("plain active");
        assert_eq!(
            rect_bits(Rect::from_edges(pe[0], pe[1], pe[2], pe[3])),
            rect_bits(s.presented(a_plain).unwrap().rect)
        );
        for id in [a_op, a_blur, a_rot, a_scale, a_mask] {
            assert!(s.offscreen_rect_with_parent_origin(id, None, [0.0; 2], 0).is_none(), "active {id:?}");
        }
        let (fb, fbo, _) = s
            .offscreen_rect_with_parent_origin(NodeId(6), Some(NodeId(55)), [9999.0, -9999.0], 0xff)
            .unwrap();
        assert_eq!(
            rect_bits(Rect::from_edges(fb[0], fb[1], fb[2], fb[3])),
            rect_bits(s.presented(NodeId(6)).unwrap().rect)
        );
        assert_eq!(fbo[0].to_bits(), s.exact_x_f64(NodeId(6)).unwrap().to_bits());
        let (rfb, _, _, _) = s
            .rigid_child_pose_with_parent_origin(NodeId(6), Some(NodeId(55)), [9999.0, -9999.0], 0xff, false)
            .unwrap();
        assert_eq!(rfb.has_rest, s.rest(NodeId(6)).is_some());
        assert_eq!(rect_bits(rfb.rect), rect_bits(s.presented(NodeId(6)).unwrap().rect));

        // Unpresented active parent hides resting child.
        s.nodes[a2].last = LastPose::NONE;
        assert!(s.offscreen_rect_with_parent_origin(NodeId(3), Some(NodeId(2)), [0.0; 2], 0).is_none());
        assert!(s.rigid_child_pose_with_parent_origin(NodeId(3), Some(NodeId(2)), [0.0; 2], 0, false).is_none());
    }
}

#[test]
fn is_presented_matches_presented_is_some_across_states() {
    let mut s = Scene::new();
    let count = 70u64; // exceeds 64-entry resting pose stack
    let mut prev = None;
    let c = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
    for k in 1..=count {
        let id = NodeId(k);
        let parent = (k > 1).then_some(NodeId(k - 1));
        prev = Some(s.insert_lazy_resting(id, parent, prev, Rect::new(1.0, 2.0, 30.0, 12.0), 1.0, Corners::ZERO, c, None, false, 0.0));
    }
    let active_child = NodeId(200);
    s.insert(active_child, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)).parent(NodeId(1)), Mount::Initial);
    let check_all = |scene: &Scene, tag: &str| {
        assert!(!scene.is_presented(NodeId(99_999)), "{tag}: missing node");
        for k in 1..=count {
            let id = NodeId(k);
            assert_eq!(scene.is_presented(id), scene.presented(id).is_some(), "{tag}: resting {k}");
        }
        assert_eq!(scene.is_presented(active_child), scene.presented(active_child).is_some(), "{tag}: active");
        assert_eq!(scene.is_presented(NodeId(201)), scene.presented(NodeId(201)).is_some(), "{tag}: late resting");
    };

    check_all(&s, "before-frame");
    assert!(!s.is_presented(NodeId(1)));
    assert!(!s.is_presented(active_child));

    s.frame_at(0.0);
    check_all(&s, "after-frame");
    assert!(s.is_presented(NodeId(count)));
    assert!(s.is_presented(active_child));

    // Pending frame on a presented resting node keeps it presented.
    s.land_frame(NodeId(7), Rect::new(5.0, 6.0, 20.0, 10.0));
    check_all(&s, "pending-frame");
    assert!(s.is_presented(NodeId(7)));

    // Newly inserted resting child before next frame is unpresented while parent stays presented.
    s.insert_lazy_resting(NodeId(201), Some(NodeId(1)), None, Rect::new(0.0, 0.0, 8.0, 8.0), 1.0, Corners::ZERO, c, None, false, 0.0);
    check_all(&s, "late-resting");
    assert!(!s.is_presented(NodeId(201)));
    assert!(s.is_presented(NodeId(1)));

    // Promote NodeId(2) active; unpresenting it hides direct and deep resting descendants.
    let a2 = s.active_or_promote(NodeId(2)).expect("active");
    s.nodes[a2].last = LastPose::NONE;
    check_all(&s, "unpresented-active-ancestor");
    assert!(s.is_presented(NodeId(1)));
    assert!(!s.is_presented(NodeId(2)));
    assert!(!s.is_presented(NodeId(3)));
    assert!(!s.is_presented(NodeId(count)));

    // Restoring NodeId(2) and toggling `ancestor_presented` on a resting node still matches.
    s.nodes[a2].last = LastPose::from_presented_resting(1.0, 0);
    if let Some(SlotRef::Resting(r5)) = s.slot_ref(NodeId(5)) {
        s.resting.nodes[r5].set_ancestor_presented(false);
    }
    check_all(&s, "restored-active-ancestor");

    // Unmounting removes presentation.
    s.unmount(NodeId(count));
    s.unmount(active_child);
    check_all(&s, "unmounted");
    assert!(!s.is_presented(NodeId(count)));
    assert!(!s.is_presented(active_child));
}
