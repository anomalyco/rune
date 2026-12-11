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
fn presence_blur_budget_preserves_small_arrivals_and_caps_large_bursts_without_flicker() {
    let mut scene = Scene::new();
    let tr = Transition::scale(0.96)
        .combined(Transition::opacity())
        .combined(Transition::blur(2.0));
    let cap = Scene::MAX_CONCURRENT_PRESENCE_BLURS;

    // 1. Small arrival (<= MAX_CONCURRENT_PRESENCE_BLURS): every element keeps its blur.
    for i in 0..cap as u64 {
        scene.insert(
            NodeId(1 + i),
            spec(i as f32 * 24.0, 0.0, 20.0, 20.0).transition(tr),
            Mount::Animated,
        );
    }
    assert_eq!(scene.active_presence_blurs(), cap);
    scene.frame_at(0.0);
    for i in 0..cap as u64 {
        let p = scene.presented(NodeId(1 + i)).unwrap();
        assert_eq!(p.phase, Phase::Entering);
        assert!(p.blur > 1.5, "small arrival node {i} must start blurred, got {}", p.blur);
    }
    scene.frame_at(0.05);
    for i in 0..cap as u64 {
        let p = scene.presented(NodeId(1 + i)).unwrap();
        assert!(p.blur > 0.0, "small arrival node {i} stays blurred mid-entrance");
    }

    // Settle all small arrivals: active blur counter and slab return to zero.
    scene.frame_at(3.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(scene.presences.live_len(), 0);

    // 2. Large staggered burst (64 tiles): at most MAX_CONCURRENT_PRESENCE_BLURS blur at once,
    //    capped tiles never flicker blur on/off mid-animation, and scale + opacity still play.
    let burst = 64u64;
    for i in 0..burst {
        scene.insert_delayed(
            NodeId(100 + i),
            spec((i % 8) as f32 * 30.0, (i / 8) as f32 * 30.0, 24.0, 24.0).transition(tr),
            Mount::Animated,
            i as f32 * 0.008,
        );
    }
    assert_eq!(scene.active_presence_blurs(), cap);

    // Check initial pose at t = 3.0 before advancing monotonically: capped tiles still start
    // their scale + opacity entrance while dropping only transient blur.
    scene.frame_at(3.0);
    let capped_start = scene.presented(NodeId(100 + cap as u64)).unwrap();
    assert_eq!(capped_start.phase, Phase::Entering);
    assert!(capped_start.opacity < 1e-3);
    assert!((capped_start.transform.scale.x - 0.96).abs() < 1e-4);
    assert_eq!(capped_start.blur, 0.0);

    for t in [3.02, 3.08, 3.16, 3.30, 3.50] {
        scene.frame_at(t);
        let blurring = (0..burst)
            .filter(|&i| scene.presented(NodeId(100 + i)).unwrap().blur > 0.0)
            .count();
        assert!(
            blurring <= cap,
            "at t={t}: {blurring} blurred transitions exceeded cap {cap}",
        );
        for i in cap as u64..burst {
            let p = scene.presented(NodeId(100 + i)).unwrap();
            assert_eq!(
                p.blur, 0.0,
                "at t={t}: capped node {i} must never flicker blur mid-animation",
            );
        }
    }
    // By t = 3.50 (well past its 64 ms delay), capped node 8 has progressed smoothly in opacity and scale.
    let capped_mid = scene.presented(NodeId(100 + cap as u64)).unwrap();
    assert!(capped_mid.opacity > 0.5, "capped tile must still fade in: {}", capped_mid.opacity);
    assert!(capped_mid.transform.scale.x > 0.98, "capped tile must still scale in: {}", capped_mid.transform.scale.x);

    // Once the burst settles, all slab entries (including capped ones) return cleanly to zero.
    scene.frame_at(10.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(scene.presences.live_len(), 0, "settled capped nodes must not leak PresenceSlab entries");

    // 3. Subsequent single arrival blurs cleanly once the budget is free again.
    let fresh = NodeId(999);
    scene.insert(fresh, spec(0.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    assert_eq!(scene.active_presence_blurs(), 1);
    scene.frame_at(10.0);
    assert!(scene.presented(fresh).unwrap().blur > 1.5);
}

#[test]
fn presence_blur_budget_caps_bulk_exits_and_preserves_explicit_prop_blur() {
    let mut scene = Scene::new();
    let tr = Transition::opacity().combined(Transition::blur(2.0));
    let cap = Scene::MAX_CONCURRENT_PRESENCE_BLURS;

    for i in 0..30u64 {
        scene.insert(
            NodeId(1 + i),
            spec(i as f32 * 10.0, 0.0, 10.0, 10.0).transition(tr),
            Mount::Initial,
        );
    }
    // Explicit El::blur (`prop::BLUR`) on node 30 must remain intact regardless of presence cap.
    let explicit_id = NodeId(30);
    scene.set(explicit_id, prop::BLUR, 3.0);
    scene.frame_at(0.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert!((scene.presented(explicit_id).unwrap().blur - 3.0).abs() < 1e-4);

    // Remove all 30 simultaneously: at most `cap` exits carry transient blur.
    for i in 0..30u64 {
        scene.remove(NodeId(1 + i));
    }
    assert_eq!(scene.active_presence_blurs(), cap);
    scene.frame_at(0.05);
    let transient_blurred = (0..29u64)
        .filter(|&i| scene.presented(NodeId(1 + i)).is_some_and(|p| p.blur > 0.0))
        .count();
    assert!(transient_blurred <= cap, "bulk exit blurs {transient_blurred} exceeded cap {cap}");
    let explicit_mid = scene.presented(explicit_id).unwrap();
    assert!(
        (explicit_mid.blur - 3.0).abs() < 1e-4,
        "explicit prop::BLUR must never be dropped by presence budget: got {}",
        explicit_mid.blur,
    );

    // After exits retire, active_presence_blurs and PresenceSlab drain to zero.
    scene.frame_at(4.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(scene.presences.live_len(), 0);
}

#[test]
fn presence_blur_budget_tracks_land_now_and_unmount_accurately() {
    let mut scene = Scene::new();
    let tr = Transition::blur(2.0);
    let cap = Scene::MAX_CONCURRENT_PRESENCE_BLURS;

    for i in 0..cap as u64 {
        scene.insert(NodeId(1 + i), spec(0.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    }
    assert_eq!(scene.active_presence_blurs(), cap);

    scene.enter_now(NodeId(1));
    assert_eq!(scene.active_presence_blurs(), cap - 1);

    scene.unmount(NodeId(2));
    assert_eq!(scene.active_presence_blurs(), cap - 2);

    // Two slots freed -> next two blur, third degrades cleanly to landed (blur-only transition).
    let a = NodeId(100);
    let b = NodeId(101);
    let c = NodeId(102);
    scene.insert(a, spec(0.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    scene.insert(b, spec(0.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    scene.insert(c, spec(0.0, 0.0, 20.0, 20.0).transition(tr), Mount::Animated);
    assert_eq!(scene.active_presence_blurs(), cap);
    scene.frame_at(0.0);
    assert!(scene.presented(a).unwrap().blur > 1.5);
    assert!(scene.presented(b).unwrap().blur > 1.5);
    assert_eq!(scene.presented(c).unwrap().blur, 0.0);
    assert_eq!(scene.phase(c), Some(Phase::Present));
}

#[test]
fn reduced_motion_match_geometry_fade_in_respects_presence_blur_cap() {
    let mut scene = Scene::new();
    let cap = Scene::MAX_CONCURRENT_PRESENCE_BLURS;
    let tr = Transition::opacity().combined(Transition::blur(2.0));
    let travel = LayoutAnim::new(Spring::snappy(0.25, 0.0));

    // Fill the concurrent blur budget with `cap` active blurred entrances.
    for i in 0..cap as u64 {
        scene.insert(
            NodeId(1 + i),
            spec(i as f32 * 24.0, 0.0, 20.0, 20.0).transition(tr),
            Mount::Animated,
        );
    }
    assert_eq!(scene.active_presence_blurs(), cap);

    // Under Reduce Motion, matched geometry routes `to` through `FadeIn`. Its blur must be
    // stripped so `active_presence_blurs` never exceeds `MAX_CONCURRENT_PRESENCE_BLURS`.
    scene.set_reduced_motion(true);
    for i in 0..12u64 {
        let from = NodeId(100 + i * 2);
        let to = NodeId(101 + i * 2);
        scene.insert(from, spec(0.0, 40.0, 32.0, 20.0).transition(tr), Mount::Initial);
        scene.insert(to, spec(80.0, 40.0, 32.0, 20.0).transition(tr), Mount::Initial);
        scene.match_geometry(from, to, travel);
        assert!(
            scene.active_presence_blurs() <= cap,
            "pair {i}: reduced-motion match_geometry exceeded blur cap ({} > {cap})",
            scene.active_presence_blurs(),
        );
        assert_eq!(scene.phase(to), Some(Phase::Entering));
        assert!(
            !scene.presence_has_active_blur(scene.slot(to).unwrap()),
            "pair {i}: reduced-motion FadeIn must strip transient blur",
        );
    }

    scene.frame_at(0.05);
    assert!(scene.active_presence_blurs() <= cap);
    for i in 0..12u64 {
        let to = NodeId(101 + i * 2);
        assert_eq!(scene.presented(to).unwrap().blur, 0.0);
    }

    // Settling clears all active blurs and compacts all landed FadeIn nodes back out of the slab.
    scene.frame_at(6.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(scene.presences.live_len(), 0);

    // Also verify a standalone reduced-motion matched geometry with an empty blur budget strips
    // blur on `to` rather than counting a phantom blur in `active_presence_blurs`.
    let from = NodeId(500);
    let to = NodeId(501);
    scene.insert(from, spec(0.0, 0.0, 24.0, 24.0), Mount::Initial);
    scene.insert(to, spec(40.0, 0.0, 24.0, 24.0).transition(tr), Mount::Initial);
    scene.match_geometry(from, to, travel);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert!(!scene.presence_has_active_blur(scene.slot(to).unwrap()));
    scene.frame_at(10.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(scene.presences.live_len(), 0);
}

#[test]
fn scaled_child_under_fading_ancestor_compacts_presence_slab_after_landing() {
    let mut scene = Scene::new();
    let cap = Scene::MAX_CONCURRENT_PRESENCE_BLURS;
    scene.insert(NodeId(999), spec(0.0, 0.0, 1.0, 1.0), Mount::Initial);
    scene.frame_at(0.0);

    // 1. Single suppressed lane (opacity): scaled+fading child under fading ancestor.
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

    // 2. Two suppressed lanes (opacity + blur): scaled+fading+blurred child under fading ancestor
    //    while the concurrent blur budget is already full.
    let blur_tr = Transition::opacity().combined(Transition::blur(2.0));
    for i in 0..cap as u64 {
        scene.insert(
            NodeId(10 + i),
            spec(i as f32 * 16.0, 220.0, 14.0, 14.0).transition(blur_tr),
            Mount::Animated,
        );
    }
    assert_eq!(scene.active_presence_blurs(), cap);

    let parent2 = NodeId(100);
    let child2 = NodeId(101);
    scene.insert(parent2, spec(0.0, 0.0, 200.0, 200.0), Mount::Animated);
    scene.insert(
        child2,
        spec(20.0, 20.0, 80.0, 80.0).parent(parent2).transition(
            Transition::scale(0.96)
                .combined(Transition::opacity())
                .combined(Transition::blur(2.0)),
        ),
        Mount::Animated,
    );
    assert_eq!(scene.active_presence_blurs(), cap);
    scene.frame_at(4.0);
    let c2 = scene.presented(child2).unwrap();
    assert_eq!(c2.phase, Phase::Entering);
    assert_eq!(c2.opacity, 1.0);
    assert_eq!(c2.blur, 0.0);
    assert!((c2.transform.scale.x - 0.96).abs() < 1e-4);

    scene.frame_at(10.0);
    assert_eq!(scene.active_presence_blurs(), 0);
    assert_eq!(
        scene.nodes[scene.slot(child2).unwrap()].presence,
        PresenceSlot::LandedTransition,
        "settled child with both opacity and blur suppressed must compact to LandedTransition",
    );
    assert_eq!(scene.presences.live_len(), 0, "two-lane suppressed child must not leak a slab entry");
}
