use super::*;

fn assert_presented_bits_eq(a: &Presented, b: &Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(
        a.rect.edges().map(f32::to_bits),
        b.rect.edges().map(f32::to_bits),
        "{label}: rect"
    );
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity");
    assert_eq!(
        a.transform.translate.x.to_bits(),
        b.transform.translate.x.to_bits(),
        "{label}: tx"
    );
    assert_eq!(
        a.transform.translate.y.to_bits(),
        b.transform.translate.y.to_bits(),
        "{label}: ty"
    );
    assert_eq!(
        a.transform.scale.x.to_bits(),
        b.transform.scale.x.to_bits(),
        "{label}: sx"
    );
    assert_eq!(
        a.transform.scale.y.to_bits(),
        b.transform.scale.y.to_bits(),
        "{label}: sy"
    );
    assert_eq!(
        a.transform.rotate.to_bits(),
        b.transform.rotate.to_bits(),
        "{label}: rot"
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
        [a.fill.r, a.fill.g, a.fill.b, a.fill.a].map(f32::to_bits),
        [b.fill.r, b.fill.g, b.fill.b, b.fill.a].map(f32::to_bits),
        "{label}: fill"
    );
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw");
}

#[test]
fn presented_resting_with_parent_origin_matches_presented_bit_for_bit() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);

    let frames = [
        Rect::new(0.3, 0.7, 800.0, 600.0),
        Rect::new(12.15, 24.35, 320.25, 240.75),
        Rect::new(3.333_333_3, 7.666_666_5, 180.5, 90.25),
        Rect::new(0.125, 19.875, 120.0, 40.0),
        Rect::new(4.1, 2.9, 64.0, 20.0),
    ];
    let mut prev_slot = None;
    for (idx, &frame) in frames.iter().enumerate() {
        let id = NodeId(idx as u64 + 1);
        let parent_id = (idx > 0).then_some(NodeId(idx as u64));
        let slot = scene.insert_lazy_resting(
            id,
            parent_id,
            prev_slot,
            frame,
            if idx == 3 { 0.65 } else { 1.0 },
            Corners([idx as f32 * 2.0; 4]),
            Color { r: 0.1 * idx as f32, g: 0.2, b: 0.3, a: 1.0 },
            None,
            false,
            0.0,
        );
        prev_slot = Some(slot);
    }

    // Before `frame_at`, resting nodes are unpresented -> both return None.
    for idx in 0..frames.len() {
        let id = NodeId(idx as u64 + 1);
        assert!(scene.presented(id).is_none());
        assert!(scene.presented_resting_with_parent_origin(id, [0.0, 0.0]).is_none());
    }

    scene.frame_at(0.0);
    assert!(scene.is_all_resting(), "lazy resting mount stays entirely in resting tier");

    let mut parent_origin = [0.0_f64; 2];
    for idx in 0..frames.len() {
        let id = NodeId(idx as u64 + 1);
        assert!(scene.is_resting(id));
        let expected = scene.presented(id).expect("presented resting node");
        let (actual, next_origin) = scene
            .presented_resting_with_parent_origin(id, parent_origin)
            .expect("fast resting lookup must succeed");
        assert_presented_bits_eq(&actual, &expected, &format!("depth-{idx}"));
        assert_eq!(
            next_origin[0].to_bits(),
            scene.exact_x_f64(id).unwrap().to_bits(),
            "depth-{idx}: origin_x64 must match exact_x_f64"
        );
        assert_eq!(
            next_origin[1].to_bits(),
            scene.exact_y_f64(id).unwrap().to_bits(),
            "depth-{idx}: origin_y64 must match exact_y_f64"
        );
        parent_origin = next_origin;
    }

    // Promote depth-1 (NodeId(2)) into the active tier via an animated spring move:
    // NodeId(2) and its direct child NodeId(3) must return None from the fast path.
    scene.set_frame(
        NodeId(2),
        Rect::new(15.0, 24.35, 320.25, 240.75),
        LayoutAnim::new(Spring::SNAPPY),
    );
    scene.frame_at(1.0 / 60.0);
    assert!(!scene.is_all_resting());
    assert!(!scene.is_resting(NodeId(2)));
    assert!(scene.presented_resting_with_parent_origin(NodeId(2), [0.3, 0.7]).is_none());
    assert!(scene.presented_resting_with_parent_origin(NodeId(3), [15.3, 25.05]).is_none());
}