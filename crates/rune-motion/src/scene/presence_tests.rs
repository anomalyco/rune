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

#[test]
fn insert_resting_child_matches_insert_delayed_bit_for_bit() {
    fn assert_scene_parity(fast: &Scene, slow: &Scene, live_ids: &[NodeId], label: &str) {
        assert_eq!(fast.mutation_gen(), slow.mutation_gen(), "{label}: mutation_gen");
        assert_eq!(fast.presence_gen(), slow.presence_gen(), "{label}: presence_gen");
        assert_eq!(fast.len(), slow.len(), "{label}: len");
        assert_eq!(fast.root_head, slow.root_head, "{label}: root_head");
        assert_eq!(fast.root_tail, slow.root_tail, "{label}: root_tail");
        assert_eq!(fast.transitions.len(), slow.transitions.len(), "{label}: transitions.len");
        assert_eq!(fast.visuals.len(), slow.visuals.len(), "{label}: visuals.len");
        for &id in live_ids {
            let fi = fast.slot(id).unwrap_or_else(|| panic!("{label}: fast missing {id:?}"));
            let si = slow.slot(id).unwrap_or_else(|| panic!("{label}: slow missing {id:?}"));
            assert_eq!(fi, si, "{label}: slot mismatch for {id:?}");
            let (fn_, sn) = (&fast.nodes[fi], &slow.nodes[si]);
            assert_eq!(fn_.parent, sn.parent, "{label}: parent {id:?}");
            assert_eq!(fn_.first_child, sn.first_child, "{label}: first_child {id:?}");
            assert_eq!(fn_.last_child, sn.last_child, "{label}: last_child {id:?}");
            assert_eq!(fn_.next_sibling, sn.next_sibling, "{label}: next_sibling {id:?}");
            assert_eq!(fn_.prev_sibling, sn.prev_sibling, "{label}: prev_sibling {id:?}");
            assert_eq!(
                [fn_.frame.x.to_bits(), fn_.frame.y.to_bits(), fn_.frame.w.to_bits(), fn_.frame.h.to_bits()],
                [sn.frame.x.to_bits(), sn.frame.y.to_bits(), sn.frame.w.to_bits(), sn.frame.h.to_bits()],
                "{label}: frame bits {id:?}",
            );
            assert_eq!(fn_.opacity.to_bits(), sn.opacity.to_bits(), "{label}: opacity bits {id:?}");
            assert_eq!(fn_.presence, sn.presence, "{label}: presence slot {id:?}");
            assert_eq!(fn_.generation, sn.generation, "{label}: generation {id:?}");
            assert_eq!(fn_.node_flags, sn.node_flags, "{label}: node_flags {id:?}");
            assert_eq!(fn_.track_mask, sn.track_mask, "{label}: track_mask {id:?}");
            assert_eq!(fn_.hot_slot, sn.hot_slot, "{label}: hot_slot {id:?}");
            assert_eq!(fast.phase(id), slow.phase(id), "{label}: phase {id:?}");
            assert_eq!(fast.node_transition(fi), slow.node_transition(si), "{label}: transition {id:?}");
            let (fr, fc) = fast.node_visual(fi);
            let (sr, sc) = slow.node_visual(si);
            assert_eq!(fr.0.map(f32::to_bits), sr.0.map(f32::to_bits), "{label}: radius bits {id:?}");
            assert_eq!(
                [fc.r.to_bits(), fc.g.to_bits(), fc.b.to_bits(), fc.a.to_bits()],
                [sc.r.to_bits(), sc.g.to_bits(), sc.b.to_bits(), sc.a.to_bits()],
                "{label}: fill bits {id:?}",
            );
            assert_eq!(fast.node_anchor(fi), slow.node_anchor(si), "{label}: anchor {id:?}");
            assert_eq!(fast.node_reveal(fi), slow.node_reveal(si), "{label}: reveal {id:?}");
            assert_eq!(
                fast.node_ride_vertical(fi).to_bits(),
                slow.node_ride_vertical(si).to_bits(),
                "{label}: ride_vertical {id:?}",
            );
        }
    }

    let mut fast = Scene::new();
    let mut slow = Scene::new();

    let items: &[(NodeId, Option<NodeId>, Rect, f32, Corners, Color, Option<Transition>, bool, f32)] = &[
        (
            NodeId(1),
            None,
            Rect::new(0.0, 0.0, 400.0, 300.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        ),
        (
            NodeId(2),
            Some(NodeId(1)),
            Rect::new(8.0, 12.0, 120.0, 32.0),
            0.75,
            Corners([2.0, 4.0, 6.0, 8.0]),
            Color::rgba(0.2, 0.5, 0.8, 0.9),
            None,
            true,
            0.5,
        ),
        (
            NodeId(3),
            Some(NodeId(1)),
            Rect::new(8.0, 50.0, 120.0, 32.0),
            1.0,
            Corners([-0.0, 0.0, 0.0, 0.0]),
            Color::TRANSPARENT,
            Some(Transition::identity()),
            false,
            0.0,
        ),
        (
            NodeId(4),
            Some(NodeId(2)),
            Rect::new(4.0, 4.0, 40.0, 16.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            Some(Transition::scale_anchor(0.95, Vec2::new(0.25, 0.75))),
            false,
            1.0,
        ),
        (
            NodeId(5),
            Some(NodeId(2)),
            Rect::new(48.0, 4.0, 60.0, 16.0),
            0.5,
            Corners::all(4.0),
            Color::rgba(0.9, 0.1, 0.2, 1.0),
            Some(Transition::reveal(Edge::Top)),
            true,
            0.0,
        ),
    ];

    let mut slots = std::collections::HashMap::new();
    for &(id, parent, frame, opacity, radius, fill, transition, ride_trailing, ride_vertical) in items {
        let pslot = parent.and_then(|p| slots.get(&p).copied());
        let slot = fast.insert_resting_child(
            id,
            parent,
            pslot,
            frame,
            opacity,
            radius,
            fill,
            transition,
            ride_trailing,
            ride_vertical,
        );
        slots.insert(id, slot);
        assert_eq!(fast.slot_of(id), Some(slot));

        let mut sp = NodeSpec::new(frame).opacity(opacity).radius(radius).fill(fill);
        if let Some(p) = parent {
            sp = sp.parent(p);
        }
        if let Some(t) = transition {
            sp = sp.transition(t);
        }
        slow.insert_delayed(id, sp, Mount::Initial, 0.0);
        slow.set_ride_trailing(id, ride_trailing);
        slow.set_ride_vertical(id, ride_vertical);
    }

    let mut live: Vec<NodeId> = items.iter().map(|x| x.0).collect();
    assert_scene_parity(&fast, &slow, &live, "initial-mount");

    // Free-list reuse parity: unmount NodeId(3), mount NodeId(6) into recycled slot.
    fast.unmount(NodeId(3));
    slow.unmount(NodeId(3));
    live.retain(|&id| id != NodeId(3));
    // Pass a stale/mismatched slot hint (NodeId(2)'s slot) for parent NodeId(1): identity
    // validation must reject the mismatched slot and resolve NodeId(1)'s real slot.
    let recycled_slot = fast.insert_resting_child(
        NodeId(6),
        Some(NodeId(1)),
        slots.get(&NodeId(2)).copied(),
        Rect::new(8.0, 90.0, 100.0, 24.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    slow.insert_delayed(
        NodeId(6),
        NodeSpec::new(Rect::new(8.0, 90.0, 100.0, 24.0)).parent(NodeId(1)),
        Mount::Initial,
        0.0,
    );
    slots.insert(NodeId(6), recycled_slot);
    live.push(NodeId(6));
    assert_scene_parity(&fast, &slow, &live, "recycled-slot");

    // Existing-node fallback parity: re-inserting NodeId(2) clears ride flags identically.
    let updated_slot = fast.insert_resting_child(
        NodeId(2),
        Some(NodeId(1)),
        slots.get(&NodeId(1)).copied(),
        Rect::new(8.0, 12.0, 120.0, 32.0),
        0.75,
        Corners([2.0, 4.0, 6.0, 8.0]),
        Color::rgba(0.2, 0.5, 0.8, 0.9),
        None,
        false,
        0.0,
    );
    assert_eq!(updated_slot, slots[&NodeId(2)]);
    slow.insert_delayed(
        NodeId(2),
        NodeSpec::new(Rect::new(8.0, 12.0, 120.0, 32.0))
            .parent(NodeId(1))
            .opacity(0.75)
            .radius(Corners([2.0, 4.0, 6.0, 8.0]))
            .fill(Color::rgba(0.2, 0.5, 0.8, 0.9)),
        Mount::Initial,
        0.0,
    );
    slow.set_ride_trailing(NodeId(2), false);
    slow.set_ride_vertical(NodeId(2), 0.0);
    assert_scene_parity(&fast, &slow, &live, "existing-node-fallback");

    // Present both scenes and verify bit-identical Presented output.
    fast.frame_at(0.0);
    slow.frame_at(0.0);
    for &id in &live {
        assert_eq!(fast.presented(id), slow.presented(id), "presented parity for {id:?}");
    }
}

#[test]
fn presence_gen_tracks_presence_and_stays_constant_on_steady_steps() {
    let mut scene = Scene::new();
    let g0 = scene.presence_gen();

    let a = NodeId(10);
    let b = NodeId(11);
    scene.insert(a, spec(0.0, 0.0, 100.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    let g1 = scene.presence_gen();
    assert!(g1 > g0, "initial insert must bump presence_gen");

    // Re-inserting an already-present node bumps mutation_gen but leaves presence_gen unchanged.
    let mut_before = scene.mutation_gen();
    scene.insert(a, spec(0.0, 0.0, 120.0, 40.0).transition(Transition::opacity()), Mount::Initial);
    assert_ne!(scene.mutation_gen(), mut_before);
    assert_eq!(scene.presence_gen(), g1, "re-inserting a present node must not bump presence_gen");

    // Routine track animations, stepping frames, and compaction leave presence_gen unchanged.
    scene.animate(a, prop::OPACITY, 0.4, crate::Curve::tween(0.4, crate::Easing::LINEAR));
    scene.frame_at(0.0);
    scene.frame_at(0.1);
    scene.frame_at(0.2);
    scene.frame_at(1.0);
    scene.shrink_to_live();
    assert_eq!(
        scene.presence_gen(),
        g1,
        "steady-state track ticks and compaction must not bump presence_gen",
    );

    // Animated mount enters -> bump; mid-entrance tick stays constant; landing -> bump.
    let tween = crate::Curve::tween(0.5, crate::Easing::LINEAR);
    scene.set_transition_motion(b, tween, tween);
    scene.insert(b, spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);
    scene.frame_at(1.0);
    assert_eq!(scene.phase(b), Some(Phase::Entering));
    let g2 = scene.presence_gen();
    assert!(g2 > g1, "animated insert must bump presence_gen");

    scene.frame_at(1.1);
    assert_eq!(scene.phase(b), Some(Phase::Entering));
    assert_eq!(scene.presence_gen(), g2, "mid-entrance tick must not bump presence_gen");

    scene.frame_at(2.0);
    assert_eq!(scene.phase(b), Some(Phase::Present));
    let g3 = scene.presence_gen();
    assert!(g3 > g2, "Entering -> Present transition must bump presence_gen");

    // Starting an exit bumps presence_gen; reviving mid-exit bumps presence_gen.
    scene.remove(b);
    assert!(matches!(scene.phase(b), Some(Phase::Exiting { .. })));
    let g4 = scene.presence_gen();
    assert!(g4 > g3, "Present -> Exiting transition must bump presence_gen");

    scene.frame_at(2.05);
    assert!(matches!(scene.phase(b), Some(Phase::Exiting { .. })));
    assert_eq!(scene.presence_gen(), g4, "mid-exit tick must not bump presence_gen");

    scene.insert(b, spec(0.0, 0.0, 40.0, 40.0).transition(Transition::opacity()), Mount::Animated);
    assert_eq!(scene.phase(b), Some(Phase::Entering));
    let g5 = scene.presence_gen();
    assert!(g5 > g4, "reviving an exiting node must bump presence_gen");

    // Finish entrance, remove, and let the exit retire and unmount.
    scene.frame_at(3.0);
    assert_eq!(scene.phase(b), Some(Phase::Present));
    scene.remove(b);
    let g6 = scene.presence_gen();
    scene.frame_at(4.0);
    assert!(!scene.contains(b));
    let g7 = scene.presence_gen();
    assert!(g7 > g6, "retiring an exiting node must bump presence_gen");

    // Re-entering and unmounting an active node both bump presence_gen.
    scene.reenter(a);
    let g8 = scene.presence_gen();
    assert!(g8 > g7, "reenter must bump presence_gen");

    scene.unmount(a);
    let g9 = scene.presence_gen();
    assert!(g9 > g8, "unmount must bump presence_gen");
}
