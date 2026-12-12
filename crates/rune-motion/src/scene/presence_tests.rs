use super::*;
use crate::Edge;

fn spec(x: f32, y: f32, w: f32, h: f32) -> NodeSpec {
    NodeSpec::new(Rect::new(x, y, w, h))
}

#[test]
fn a_child_under_a_removed_parent_roots_instead_of_panicking() {
    let mut scene = Scene::new();
    let gone = NodeId(7);
    scene.insert(gone, spec(0.0, 0.0, 10.0, 10.0), Mount::Initial);
    scene.unmount(gone);
    assert!(scene.slot(gone).is_none(), "the parent is gone from the scene");
    let child = NodeId(8);
    scene.insert(child, spec(0.0, 0.0, 5.0, 5.0).parent(gone), Mount::Initial);
    let i = scene.slot(child).expect("the child still mounts");
    assert!(scene.nodes[i].is_alive());
    assert_eq!(scene.nodes[i].parent, NONE, "a stale parent id roots the node");
}

#[test]
fn child_scale_entrance_plays_under_entering_fading_parent_without_doubling_fade() {
    let mut scene = Scene::new();
    let (parent, card, label) = (NodeId(1), NodeId(2), NodeId(3));
    scene.insert(NodeId(99), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.insert(parent, spec(0.0, 0.0, 400.0, 400.0), Mount::Animated);
    scene.insert(
        card,
        spec(50.0, 50.0, 100.0, 100.0)
            .parent(parent)
            .transition(Transition::scale(0.9).combined(Transition::opacity())),
        Mount::Animated,
    );
    scene.insert(label, spec(10.0, 10.0, 40.0, 20.0).parent(card), Mount::Animated);

    scene.frame_at(0.0);
    let pp0 = scene.presented(parent).unwrap();
    let cp0 = scene.presented(card).unwrap();
    let lp0 = scene.presented(label).unwrap();
    assert_eq!(pp0.phase, Phase::Entering);
    assert!(pp0.opacity < 1e-3, "parent starts faded out: {}", pp0.opacity);
    assert_eq!(cp0.phase, Phase::Entering, "card plays its own scale entrance");
    assert!((cp0.transform.scale.x - 0.9).abs() < 1e-4, "card starts at scale 0.9: {}", cp0.transform.scale.x);
    assert_eq!(cp0.opacity, 1.0, "card merges its fade into the fading parent so fades do not multiply");
    assert_eq!(lp0.phase, Phase::Present, "plain grandchild rides the entering card");
    assert_eq!(lp0.opacity, 1.0);

    scene.frame_at(1.0 / 60.0);
    let cp1 = scene.presented(card).unwrap();
    assert!(cp1.transform.scale.x > 0.9 && cp1.transform.scale.x < 1.0, "card scales in: {}", cp1.transform.scale.x);
    assert_eq!(cp1.opacity, 1.0);

    scene.frame_at(2.0);
    assert_eq!(scene.phase(parent), Some(Phase::Present));
    assert_eq!(scene.phase(card), Some(Phase::Present));
    assert!((scene.presented(card).unwrap().transform.scale.x - 1.0).abs() < 1e-4);

    // Removing the card alone later still uses its full scale + opacity removal transition.
    scene.remove(card);
    scene.frame_at(2.0 + 0.05);
    let ex = scene.presented(card).unwrap();
    assert!(matches!(ex.phase, Phase::Exiting { .. }));
    assert!(ex.transform.scale.x < 1.0, "card still scales out on exit: {}", ex.transform.scale.x);
    assert!(ex.opacity < 1.0, "card still fades out on exit: {}", ex.opacity);
}

#[test]
fn child_scale_keeps_its_fade_under_non_fading_entering_parent() {
    let mut scene = Scene::new();
    let (parent, card) = (NodeId(10), NodeId(11));
    scene.insert(NodeId(99), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.insert(
        parent,
        spec(0.0, 0.0, 200.0, 200.0).transition(Transition::move_edge(Edge::Leading)),
        Mount::Animated,
    );
    scene.insert(
        card,
        spec(20.0, 20.0, 80.0, 80.0).parent(parent).transition(Transition::scale(0.9)),
        Mount::Animated,
    );

    scene.frame_at(0.0);
    let pp = scene.presented(parent).unwrap();
    let cp = scene.presented(card).unwrap();
    assert_eq!(pp.opacity, 1.0, "slide parent does not fade");
    assert_eq!(cp.phase, Phase::Entering);
    assert!((cp.transform.scale.x - 0.9).abs() < 1e-4);
    assert!(cp.opacity < 1e-3, "child keeps its fade when parent is not fading: {}", cp.opacity);
}

#[test]
fn child_offset_reveal_and_delay_play_under_entering_parent() {
    let mut scene = Scene::new();
    let (parent, slid, wiped, delayed) = (NodeId(20), NodeId(21), NodeId(22), NodeId(23));
    scene.insert(NodeId(99), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.insert(parent, spec(0.0, 0.0, 300.0, 300.0), Mount::Animated);
    scene.insert(
        slid,
        spec(0.0, 10.0, 100.0, 40.0).parent(parent).transition(Transition::offset(0.0, 20.0)),
        Mount::Animated,
    );
    scene.insert(
        wiped,
        spec(0.0, 60.0, 100.0, 40.0).parent(parent).transition(Transition::reveal(Edge::Top)),
        Mount::Animated,
    );
    scene.insert_delayed(delayed, spec(0.0, 110.0, 100.0, 40.0).parent(parent), Mount::Animated, 0.15);

    scene.frame_at(0.0);
    assert_eq!(scene.phase(slid), Some(Phase::Entering));
    assert!((scene.presented(slid).unwrap().rect.y - 30.0).abs() < 1e-3);
    assert_eq!(scene.phase(wiped), Some(Phase::Entering));
    assert!(scene.presented(wiped).unwrap().mask.inset.0[3] > 30.0, "reveal mask starts closed");
    assert_eq!(scene.phase(delayed), Some(Phase::Entering));
    assert_eq!(scene.presented(delayed).unwrap().opacity, 0.0, "delayed child waits hidden");

    scene.frame_at(0.05);
    assert_eq!(scene.presented(delayed).unwrap().opacity, 0.0, "still waiting before 0.15 s");

    scene.frame_at(0.20);
    assert!(scene.presented(delayed).unwrap().opacity > 0.0, "delayed child fades in after delay");
}

#[test]
fn plain_children_ride_entering_parent_and_nested_exit_unmounts_subtree() {
    let mut scene = Scene::new();
    let (parent, plain_child, plain_grand, scaled_child) = (NodeId(30), NodeId(31), NodeId(32), NodeId(33));
    scene.insert(NodeId(99), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.insert(parent, spec(0.0, 0.0, 200.0, 200.0), Mount::Animated);
    scene.insert(plain_child, spec(0.0, 0.0, 100.0, 100.0).parent(parent), Mount::Animated);
    scene.insert(plain_grand, spec(0.0, 0.0, 50.0, 50.0).parent(plain_child), Mount::Animated);
    scene.insert(
        scaled_child,
        spec(10.0, 10.0, 80.0, 80.0).parent(parent).transition(Transition::scale(0.9)),
        Mount::Animated,
    );

    scene.frame_at(0.0);
    assert_eq!(scene.phase(parent), Some(Phase::Entering));
    assert_eq!(scene.phase(plain_child), Some(Phase::Present));
    assert_eq!(scene.phase(plain_grand), Some(Phase::Present));
    assert_eq!(scene.phase(scaled_child), Some(Phase::Entering));

    scene.frame_at(2.0);
    scene.remove(parent);
    let mut t = 2.0;
    while t < 3.0 {
        t += 1.0 / 120.0;
        if scene.frame_at(t).exited.contains(&parent) {
            break;
        }
    }
    assert!(!scene.contains(parent));
    assert!(!scene.contains(plain_child));
    assert!(!scene.contains(plain_grand));
    assert!(!scene.contains(scaled_child));
}

#[test]
fn child_mounting_under_exiting_parent_rides_exit_even_with_own_entrance() {
    let mut scene = Scene::new();
    let (parent, scaled, delayed) = (NodeId(40), NodeId(41), NodeId(42));
    scene.insert(parent, spec(0.0, 0.0, 200.0, 200.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.remove(parent);
    scene.insert(
        scaled,
        spec(10.0, 10.0, 60.0, 60.0).parent(parent).transition(Transition::scale(0.9)),
        Mount::Animated,
    );
    scene.insert_delayed(delayed, spec(10.0, 80.0, 60.0, 40.0).parent(parent), Mount::Animated, 0.1);

    scene.frame_at(0.0);
    assert_eq!(scene.phase(scaled), Some(Phase::Present));
    assert_eq!(scene.phase(delayed), Some(Phase::Present));
}

#[test]
fn reduced_motion_suppresses_child_spatial_entrance_without_doubling_fade() {
    let mut scene = Scene::new();
    scene.set_reduced_motion(true);
    let (fade_parent, fade_child, slide_parent, slide_child) = (NodeId(50), NodeId(51), NodeId(52), NodeId(53));
    scene.insert(NodeId(99), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    scene.insert(fade_parent, spec(0.0, 0.0, 200.0, 200.0), Mount::Animated);
    scene.insert(
        fade_child,
        spec(20.0, 20.0, 80.0, 80.0)
            .parent(fade_parent)
            .transition(Transition::scale(0.9).combined(Transition::opacity())),
        Mount::Animated,
    );
    scene.insert(
        slide_parent,
        spec(220.0, 0.0, 200.0, 200.0).transition(Transition::move_edge(Edge::Leading)),
        Mount::Animated,
    );
    scene.insert(
        slide_child,
        spec(20.0, 20.0, 80.0, 80.0).parent(slide_parent).transition(Transition::scale(0.9)),
        Mount::Animated,
    );

    scene.frame_at(0.0);
    let fp = scene.presented(fade_parent).unwrap();
    let fc = scene.presented(fade_child).unwrap();
    assert_eq!(fp.phase, Phase::Entering);
    assert!(fp.opacity < 1e-3);
    assert_eq!(fc.phase, Phase::Present, "under Reduce Motion, card rides its fading parent");
    assert_eq!(fc.transform.scale.x, 1.0);
    assert_eq!(fc.opacity, 1.0);

    let sc = scene.presented(slide_child).unwrap();
    assert_eq!(sc.phase, Phase::Entering, "under non-fading parent, child keeps its Reduce Motion fade");
    assert_eq!(sc.transform.scale.x, 1.0);
    assert!(sc.opacity < 1e-3);

    scene.frame_at(0.09);
    let fp_mid = scene.presented(fade_parent).unwrap();
    let sc_mid = scene.presented(slide_child).unwrap();
    assert!(fp_mid.opacity > 0.3 && fp_mid.opacity < 0.7, "fade_parent mid crossfade: {}", fp_mid.opacity);
    assert!(sc_mid.opacity > 0.3 && sc_mid.opacity < 0.7, "slide_child mid crossfade: {}", sc_mid.opacity);
    assert_eq!(sc_mid.transform.scale.x, 1.0);

    scene.frame_at(0.25);
    assert_eq!(scene.phase(fade_parent), Some(Phase::Present));
    assert_eq!(scene.phase(slide_child), Some(Phase::Present));
}

#[test]
fn presence_blur_never_drops_for_any_count_entrance_exit_or_swap() {
    let tr = Transition::scale(0.96)
        .combined(Transition::opacity())
        .combined(Transition::blur(2.0));

    // 1. Entrances for N in {1, 8, 9, 64, 100, 256}: every element keeps its blur (no cap).
    for &n in &[1u64, 8, 9, 64, 100, 256] {
        let mut scene = Scene::new();
        for i in 0..n {
            scene.insert_delayed(
                NodeId(1 + i),
                spec((i % 10) as f32 * 30.0, (i / 10) as f32 * 20.0, 24.0, 16.0).transition(tr),
                Mount::Animated,
                i as f32 * 0.008,
            );
        }
        scene.frame_at(0.0);
        for i in 0..n {
            let p = scene.presented(NodeId(1 + i)).unwrap();
            assert_eq!(p.phase, Phase::Entering);
            assert!(p.blur > 1.5, "N={n} node {i} must start blurred, got {}", p.blur);
        }
        // Sample the last tile mid-entrance (delay + 50 ms) so even node N-1 blurs actively.
        let last_mid = (n.saturating_sub(1) as f64) * 0.008 + 0.05;
        scene.frame_at(last_mid);
        let p_last = scene.presented(NodeId(n)).unwrap();
        assert!(p_last.blur > 0.1, "N={n} last node must blur mid-entrance, got {}", p_last.blur);
        scene.frame_at(last_mid + 6.0);
        assert_eq!(scene.presences.live_len(), 0, "N={n}: settled nodes must drain PresenceSlab");
    }

    // 2. Bulk exits (256 tiles) + explicit prop::BLUR: every exit blurs; explicit blur stays intact.
    let mut scene = Scene::new();
    for i in 0..256u64 {
        scene.insert(
            NodeId(1 + i),
            spec((i % 16) as f32 * 10.0, (i / 16) as f32 * 10.0, 10.0, 10.0).transition(tr),
            Mount::Initial,
        );
    }
    let explicit_id = NodeId(256);
    scene.set(explicit_id, prop::BLUR, 3.0);
    scene.frame_at(0.0);
    for i in 0..256u64 {
        scene.remove(NodeId(1 + i));
    }
    scene.frame_at(0.05);
    for i in 0..255u64 {
        let p = scene.presented(NodeId(1 + i)).unwrap();
        assert!(p.blur > 0.0, "bulk exit tile {i} must stay blurred, got {}", p.blur);
    }
    assert!(scene.presented(explicit_id).unwrap().blur >= 3.0 - 1e-4);
    scene.frame_at(4.0);
    assert_eq!(scene.presences.live_len(), 0);

    // 3. Swap: remove 50 and insert 50 in one build — all 100 in-flight nodes blur.
    for i in 0..50u64 {
        scene.insert(NodeId(10_000 + i), spec(i as f32 * 10.0, 0.0, 10.0, 10.0).transition(tr), Mount::Initial);
    }
    scene.frame_at(5.0);
    for i in 0..50u64 {
        scene.remove(NodeId(10_000 + i));
        scene.insert(NodeId(20_000 + i), spec(i as f32 * 10.0, 20.0, 10.0, 10.0).transition(tr), Mount::Animated);
    }
    scene.frame_at(5.05);
    for i in 0..50u64 {
        assert!(scene.presented(NodeId(10_000 + i)).unwrap().blur > 0.0, "swap exiting {i} must blur");
        assert!(scene.presented(NodeId(20_000 + i)).unwrap().blur > 0.0, "swap entering {i} must blur");
    }
    scene.frame_at(10.0);
    assert_eq!(scene.presences.live_len(), 0);
}

#[test]
fn reduced_motion_is_the_only_path_that_drops_presence_blur_and_compacts_slab() {
    let mut scene = Scene::new();
    let tr = Transition::opacity().combined(Transition::blur(2.0));
    let travel = LayoutAnim::new(Spring::snappy(0.25, 0.0));
    scene.set_reduced_motion(true);

    // 1. Reduce Motion entrances drop transient blur.
    for i in 0..16u64 {
        scene.insert(NodeId(1 + i), spec(i as f32 * 24.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    }
    scene.frame_at(0.05);
    for i in 0..16u64 {
        assert_eq!(scene.presented(NodeId(1 + i)).unwrap().blur, 0.0);
    }

    // 2. Reduce Motion matched geometry FadeIn strips blur and compacts cleanly after settling.
    for i in 0..12u64 {
        let from = NodeId(100 + i * 2);
        let to = NodeId(101 + i * 2);
        scene.insert(from, spec(0.0, 40.0, 32.0, 20.0).transition(tr), Mount::Initial);
        scene.insert(to, spec(80.0, 40.0, 32.0, 20.0).transition(tr), Mount::Initial);
        scene.match_geometry(from, to, travel);
        assert_eq!(scene.phase(to), Some(Phase::Entering));
    }
    scene.frame_at(0.1);
    for i in 0..12u64 {
        assert_eq!(scene.presented(NodeId(101 + i * 2)).unwrap().blur, 0.0);
    }
    scene.frame_at(6.0);
    assert_eq!(scene.presences.live_len(), 0);
}

#[test]
fn scaled_child_under_fading_ancestor_compacts_presence_slab_after_landing() {
    let mut scene = Scene::new();
    scene.insert(NodeId(99_999), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    let parent = NodeId(1);
    let child = NodeId(2);
    scene.insert(parent, spec(0.0, 0.0, 200.0, 200.0), Mount::Animated);
    scene.insert(
        child,
        spec(20.0, 20.0, 80.0, 80.0)
            .parent(parent)
            .transition(Transition::scale(0.96).combined(Transition::opacity())),
        Mount::Animated,
    );
    scene.frame_at(0.0);
    assert_eq!(scene.phase(child), Some(Phase::Entering));
    assert_eq!(scene.presented(child).unwrap().opacity, 1.0);
    assert!((scene.presented(child).unwrap().transform.scale.x - 0.96).abs() < 1e-4);

    scene.frame_at(4.0);
    assert_eq!(scene.phase(parent), Some(Phase::Present));
    assert_eq!(scene.phase(child), Some(Phase::Present));
    assert_eq!(
        scene.nodes[scene.slot(child).unwrap()].presence,
        PresenceSlot::LandedTransition,
        "settled scaled child with suppressed opacity must compact to LandedTransition",
    );
    assert_eq!(scene.presences.live_len(), 0, "no PresenceSlab entry may leak after landing");
}
