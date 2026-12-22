use crate::{Color, Cx, El, Env, Runtime, col, el};

fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect("keyed node")
}

#[test]
fn pointer_hovers_matches_ancestor_descendant_and_overlapping_sibling() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let hit_parent = el()
            .key("hit-parent")
            .absolute(10.0, 10.0)
            .size(120.0, 80.0)
            .hit()
            .hover(Color::WHITE)
            .child(
                el().key("unhit-child-a")
                    .absolute(0.0, 0.0)
                    .size(50.0, 40.0)
                    .hover(Color::WHITE),
            )
            .child(
                el().key("unhit-child-b")
                    .absolute(60.0, 0.0)
                    .size(50.0, 40.0)
                    .hover(Color::WHITE),
            );
        let overlapping_sibling = el()
            .key("overlap-sibling")
            .absolute(10.0, 10.0)
            .size(120.0, 80.0)
            .hover(Color::WHITE);
        let disjoint_sibling = el()
            .key("disjoint-sibling")
            .absolute(160.0, 10.0)
            .size(80.0, 80.0)
            .hit()
            .hover(Color::WHITE);
        el().key("root")
            .size(300.0, 120.0)
            .child(overlapping_sibling)
            .child(hit_parent)
            .child(disjoint_sibling)
    }

    let mut rt = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let root = node_index_by_key(&rt, "root");
    let hit_parent = node_index_by_key(&rt, "hit-parent");
    let child_a = node_index_by_key(&rt, "unhit-child-a");
    let child_b = node_index_by_key(&rt, "unhit-child-b");
    let overlap_sib = node_index_by_key(&rt, "overlap-sibling");
    let disjoint_sib = node_index_by_key(&rt, "disjoint-sibling");

    // Pointer inside `unhit-child-a`, whose topmost hit is its ancestor `hit-parent`.
    rt.pointer_move(25.0, 25.0);
    let top = rt.core().pos_top();
    assert_eq!(top, Some(hit_parent));

    let core = rt.core();
    // Ancestor (`root`) and hit itself (`hit-parent`) hover via `node_holds(i, t)`.
    assert!(core.pointer_hovers(root, top));
    assert!(core.pointer_hovers(hit_parent, top));
    // Descendant containing the pointer (`unhit-child-a`) hovers; sibling descendant outside does not.
    assert!(core.pointer_hovers(child_a, top));
    assert!(!core.pointer_hovers(child_b, top));
    // Sibling underneath `hit-parent` overlaps `(25, 25)` geometrically, yet must NOT hover.
    assert!(core.node_contains(overlap_sib, 25.0, 25.0));
    assert!(!core.node_holds(hit_parent, overlap_sib));
    assert!(!core.pointer_hovers(overlap_sib, top));
    assert!(!core.pointer_hovers(disjoint_sib, top));

    // When `top` is `None`, geometric containment decides hover.
    assert!(core.pointer_hovers(overlap_sib, None));
    assert!(core.pointer_hovers(child_a, None));
    assert!(!core.pointer_hovers(child_b, None));
}

#[test]
fn interaction_changes_reuses_hover_hold_scratch_and_matches_known_top() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(300.0, 160.0)
            .child(
                el().key("shared-a")
                    .size(120.0, 32.0)
                    .hit()
                    .hover(Color::WHITE)
                    .press(Color::WHITE)
                    .hover_group_shared("pair")
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("shared-b")
                    .size(120.0, 32.0)
                    .hit()
                    .hover(Color::WHITE)
                    .hover_group_shared("pair"),
            )
            .child(
                el().key("stacked-row")
                    .size(120.0, 32.0)
                    .child(
                        el().key("below")
                            .absolute(0.0, 0.0)
                            .size(120.0, 32.0)
                            .hit()
                            .hover(Color::WHITE),
                    )
                    .child(
                        // Sibling (not descendant) painted above `below` with `hover_passes_below`:
                        // `top_hit` lands here while `top_hover_hit` must fall through to `below`.
                        el().key("pass-through")
                            .absolute(0.0, 0.0)
                            .size(120.0, 32.0)
                            .hit()
                            .hover_passes_below(),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Prime hover on `shared-a` and settle so scratch buffers have capacity.
    assert!(rt.observe_pointer(40.0, 16.0));
    rt.frame(1.0 / 60.0);
    let cand_cap = rt.core().pointer.hover_hold.candidates.capacity();
    let shared_cap = rt.core().pointer.hover_hold.shared_hovered.capacity();
    assert!(cand_cap >= 1, "candidates scratch allocated");
    assert!(shared_cap >= 1, "shared_hovered scratch allocated");
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());

    // Moving within `shared-a` exercises `observe_pointer`'s cached-hit path quietly and reuses
    // both scratch allocations, leaving both cleared on restore.
    assert!(!rt.observe_pointer(55.0, 16.0));
    assert_eq!(rt.core().pointer.hover_hold.candidates.capacity(), cand_cap);
    assert_eq!(rt.core().pointer.hover_hold.shared_hovered.capacity(), shared_cap);
    assert!(rt.core().pointer.hover_hold.candidates.is_empty());
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());

    // Moving onto the overlapping sibling `pass-through` cover drops cached `known_hover_top`
    // and still detects `below` entering hover via live `pos_top()`, clearing both scratch vecs
    // even on early `true` return.
    let below_i = node_index_by_key(&rt, "below");
    let pass_i = node_index_by_key(&rt, "pass-through");
    assert!(!rt.core().node_holds(below_i, pass_i));
    assert!(rt.observe_pointer(40.0, 80.0));
    assert_eq!(rt.core().top_hit(40.0, 80.0), Some(pass_i));
    let top = rt.core().pos_top();
    assert_eq!(top, Some(below_i));
    let via_pos = rt.core_mut().interaction_changes();
    let via_known = rt.core_mut().interaction_changes_with_top(Some(top));
    assert!(via_pos);
    assert_eq!(via_known, via_pos);
    assert_eq!(rt.core().pointer.hover_hold.candidates.capacity(), cand_cap);
    assert_eq!(rt.core().pointer.hover_hold.shared_hovered.capacity(), shared_cap);
    assert!(
        rt.core().pointer.hover_hold.candidates.is_empty(),
        "candidates must be cleared and restored even on early true return"
    );
    assert!(
        rt.core().pointer.hover_hold.shared_hovered.is_empty(),
        "shared_hovered must be cleared and restored even on early true return"
    );

    // After settling on `below`, both `interaction_changes()` and `with_top(Some(top))` return false.
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().interaction_changes());
    assert!(!rt.core_mut().interaction_changes_with_top(Some(top)));
    assert!(rt.core().pointer.hover_hold.candidates.is_empty());
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());

    // When `flips_ready` is armed, `interaction_changes` leaves precomputed `candidates` intact.
    rt.core_mut().pointer.hover_hold.candidates.clear();
    rt.core_mut().pointer.hover_hold.candidates.push(below_i as u32);
    rt.core_mut().pointer.hover_hold.flips_ready = true;
    assert!(!rt.core_mut().interaction_changes());
    assert!(rt.core().pointer.hover_hold.flips_ready);
    assert_eq!(rt.core().pointer.hover_hold.candidates.as_slice(), &[below_i as u32]);
    rt.core_mut().pointer.hover_hold.flips_ready = false;
    rt.core_mut().pointer.hover_hold.candidates.clear();

    // Pressing on `shared-a` and moving outside it updates press-inside cleanly without eager drag clones.
    rt.pointer_down(40.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.observe_pointer(45.0, 16.0), "staying inside pressed button without drag handler is quiet");
    assert!(rt.observe_pointer(260.0, 140.0), "leaving pressed button wakes to drop press visual");
    rt.pointer_up(260.0, 140.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn observe_pointer_falls_back_to_live_hit_when_retained_layers_are_active() {
    use crate::present::{PropertyUpdate, RetainedLayerId, RetainedLayerSpec};
    use rune_motion::Vec2;

    fn retained_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(400.0, 240.0)
            .child(
                el().key("ret-box")
                    .absolute(10.0, 10.0)
                    .size(80.0, 40.0)
                    .hit()
                    .hover(Color::WHITE)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(91))
                            .with_translation(Vec2::new(150.0, 40.0)),
                    ),
            )
    }

    let mut rt = Runtime::new((), retained_view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().has_active_retained_layers());
    let ret_box = node_index_by_key(&rt, "ret-box");

    // Base (untranslated) coordinates do not hit the retained layer.
    assert!(!rt.observe_pointer(40.0, 25.0));
    assert_eq!(rt.core().pos_top(), None);

    // Presented coordinates `(160..240, 50..90)` hit `ret-box` via live retained hit-testing.
    assert!(rt.observe_pointer(190.0, 65.0));
    assert_eq!(rt.core().pos_top(), Some(ret_box));
    rt.frame(1.0 / 60.0);
    assert!(!rt.observe_pointer(200.0, 65.0), "staying inside settled retained layer is quiet");

    // Presenter-only translation update advances live hit geometry without changing `commit_gen`.
    let gen_before = rt.core().commit.commit_gen();
    assert!(
        rt.present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(91),
            target: Vec2::new(220.0, 80.0),
            spring: None,
        })
        .is_some()
    );
    assert_eq!(rt.core().commit.commit_gen(), gen_before);
    // Old presented position `(200, 65)` now misses `ret-box`, and new `(255, 105)` hits it.
    assert!(rt.observe_pointer(201.0, 65.0));
    assert_eq!(rt.core().pos_top(), None);
    rt.frame(1.0 / 60.0);
    assert!(rt.observe_pointer(255.0, 105.0));
    assert_eq!(rt.core().pos_top(), Some(ret_box));
}

#[test]
fn node_lists_hover_or_press_nodes_is_sparse_and_covers_all_predicates() {
    use crate::Anim;
    use crate::runtime::node_lists::NodeLists;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().key("root").size(400.0, 400.0);
        for i in 0..60 {
            root = root.child(el().key(format!("plain-{i}")).size(4.0, 2.0));
        }
        root.child(el().key("p-hover").size(4.0, 2.0).hover(Color::WHITE))
            .child(el().key("p-hover-fill").size(4.0, 2.0).hover_fill(Color::WHITE))
            .child(el().key("p-hover-border").size(4.0, 2.0).hover_border(Color::WHITE))
            .child(el().key("p-hover-radius").size(4.0, 2.0).hover_radius(4.0))
            .child(el().key("p-hover-bright").size(4.0, 2.0).hover_brightness(1.1))
            .child(el().key("p-hover-group").size(4.0, 2.0).hover_group())
            .child(el().key("p-hover-alone").size(4.0, 2.0).hover_alone())
            .child(el().key("p-hover-share").size(4.0, 2.0).hover_group_shared("g"))
            .child(el().key("p-hover-scale").size(4.0, 2.0).hover_scale(1.05))
            .child(el().key("p-group-scale").size(4.0, 2.0).group_scale(1.05))
            .child(el().key("p-group-motion").size(4.0, 2.0).group_motion(Anim::INSTANT, Anim::INSTANT))
            .child(el().key("p-press").size(4.0, 2.0).press(Color::WHITE))
            .child(el().key("p-press-color").size(4.0, 2.0).press_color(Color::WHITE))
            .child(el().key("p-press-fill").size(4.0, 2.0).press_fill(Color::WHITE))
            .child(el().key("p-press-border").size(4.0, 2.0).press_border(Color::WHITE))
            .child(el().key("p-press-bright").size(4.0, 2.0).press_brightness(0.9))
            .child(el().key("p-press-scale").size(4.0, 2.0).press_scale(0.95))
            .child(el().key("p-press-inset").size(4.0, 2.0).press_scale_inset(2.0, 2.0))
            .child(el().key("p-press-offset").size(4.0, 2.0).press_offset(0.0, 1.0))
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let keys = [
        "p-hover",
        "p-hover-fill",
        "p-hover-border",
        "p-hover-radius",
        "p-hover-bright",
        "p-hover-group",
        "p-hover-alone",
        "p-hover-share",
        "p-hover-scale",
        "p-group-scale",
        "p-group-motion",
        "p-press",
        "p-press-color",
        "p-press-fill",
        "p-press-border",
        "p-press-bright",
        "p-press-scale",
        "p-press-inset",
        "p-press-offset",
    ];
    let mut expected: Vec<usize> = keys.iter().map(|k| node_index_by_key(&rt, k)).collect();
    expected.sort_unstable();

    let lists = rt.core_mut().node_lists();
    assert_eq!(*lists, NodeLists::of(&rt.tree.nodes));
    assert!(
        lists.hover_or_press_nodes.windows(2).all(|w| w[0] < w[1]),
        "hover_or_press_nodes must stay strictly ascending"
    );
    assert_eq!(lists.hover_or_press_nodes, expected);
    assert_eq!(keys.len(), 19);
    assert!(rt.tree.nodes.len() >= 80);
    assert!(rt.tree.fresh_node_lists(rt.commit.commit_gen()).is_some());

    let mut candidates = Vec::new();
    rt.core().fill_candidates(None, None, &mut candidates);
    let expected_seen: Vec<u32> = expected
        .iter()
        .copied()
        .filter(|&i| rt.core().paint.seen()[i])
        .map(|i| i as u32)
        .collect();
    assert_eq!(candidates, expected_seen);
    assert!(candidates.len() <= keys.len());
}

#[test]
fn interaction_changes_short_circuits_same_top_leaf_and_plain_container() {
    use crate::runtime::motion::props::P_HOVER;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el().key("root").size(300.0, 200.0);
        for i in 0..20 {
            root = root.child(
                el().key(format!("plain-{i}"))
                    .absolute(0.0, 140.0)
                    .size(4.0, 4.0),
            );
        }
        root.child(
            el().key("leaf-a")
                .absolute(10.0, 10.0)
                .size(100.0, 40.0)
                .hit()
                .hover(Color::WHITE),
        )
        .child(
            el().key("leaf-b")
                .absolute(130.0, 10.0)
                .size(100.0, 40.0)
                .hit()
                .hover(Color::WHITE),
        )
        .child(
            el().key("plain-container")
                .absolute(10.0, 70.0)
                .size(100.0, 40.0)
                .hit()
                .hover(Color::WHITE)
                .child(el().key("plain-child-1").size(20.0, 20.0))
                .child(el().key("plain-child-2").size(20.0, 20.0)),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let leaf_a = node_index_by_key(&rt, "leaf-a");
    let leaf_b = node_index_by_key(&rt, "leaf-b");
    let plain_container = node_index_by_key(&rt, "plain-container");
    let leaf_a_id = rt.tree.nodes[leaf_a].id;
    let leaf_b_id = rt.tree.nodes[leaf_b].id;

    // Settle on `leaf-a`.
    rt.pointer_move(30.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pos_top(), Some(leaf_a));
    assert!(!rt.core().top_has_hover_or_press_descendants(leaf_a));
    let s1 = rt.core().interaction_stamp();
    assert_eq!(s1.top_pos(), Some(leaf_a));

    // Moving within `leaf-a` keeps the same top-keyed stamp, leaves `hover_dirty` clear, and
    // skips `fill_candidates`.
    assert!(!rt.core().pointer.hover_dirty);
    rt.core_mut().pointer.hover_hold.candidates = Vec::new();
    assert!(!rt.observe_pointer(80.0, 25.0));
    assert!(
        !rt.core().pointer.hover_dirty,
        "same-top leaf observe_pointer must not mark hover_dirty"
    );
    assert_eq!(rt.core().interaction_stamp(), s1);
    assert_eq!(
        rt.core().pointer.hover_hold.candidates.capacity(),
        0,
        "same-top leaf move must short-circuit without populating candidates"
    );

    // `refresh_hover` also keeps `hover_dirty` clear when unchanged, and marks it when `top` changes.
    rt.core_mut().refresh_hover(80.0, 25.0);
    assert!(!rt.core().pointer.hover_dirty);
    rt.core_mut().refresh_hover(160.0, 25.0);
    assert!(rt.core().pointer.hover_dirty);

    // Transitioning onto `leaf-b` wakes and flips hover tracks cleanly.
    assert!(rt.observe_pointer(160.0, 25.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.store().target(leaf_b_id, P_HOVER), Some(1.0));
    assert_eq!(rt.core().scene.store().target(leaf_a_id, P_HOVER), Some(0.0));

    // Non-leaf `plain-container` with no hover/press descendants also short-circuits.
    rt.pointer_move(20.0, 85.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pos_top(), Some(plain_container));
    assert!(!rt.core().top_has_hover_or_press_descendants(plain_container));
    let sc1 = rt.core().interaction_stamp();
    assert_eq!(sc1.top_pos(), Some(plain_container));
    assert!(!rt.core().pointer.hover_dirty);
    rt.core_mut().pointer.hover_hold.candidates = Vec::new();
    assert!(!rt.observe_pointer(70.0, 85.0));
    assert!(!rt.core().pointer.hover_dirty);
    assert_eq!(rt.core().interaction_stamp(), sc1);
    assert_eq!(rt.core().pointer.hover_hold.candidates.capacity(), 0);
}

#[test]
fn non_leaf_top_with_hover_descendant_does_not_short_circuit() {
    use crate::runtime::motion::props::P_HOVER;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(300.0, 200.0)
            .child(
                el().key("parent")
                    .absolute(10.0, 10.0)
                    .size(140.0, 60.0)
                    .hit()
                    .hover(Color::WHITE)
                    .child(
                        el().key("unhit-child")
                            .absolute(80.0, 10.0)
                            .size(40.0, 40.0)
                            .hover(Color::WHITE),
                    ),
            )
            .child(
                el().key("grand-parent")
                    .absolute(10.0, 90.0)
                    .size(140.0, 60.0)
                    .hit()
                    .hover(Color::WHITE)
                    .child(
                        el().key("mid").absolute(0.0, 0.0).size(140.0, 60.0).child(
                            el().key("grand-child")
                                .absolute(80.0, 10.0)
                                .size(40.0, 40.0)
                                .hover(Color::WHITE),
                        ),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let parent = node_index_by_key(&rt, "parent");
    let child = node_index_by_key(&rt, "unhit-child");
    let grand_parent = node_index_by_key(&rt, "grand-parent");
    let grand_child = node_index_by_key(&rt, "grand-child");
    let child_id = rt.tree.nodes[child].id;
    let grand_child_id = rt.tree.nodes[grand_child].id;

    rt.pointer_move(25.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pos_top(), Some(parent));
    assert!(rt.core().top_has_hover_or_press_descendants(parent));
    let s1 = rt.core().interaction_stamp();
    assert_eq!(s1.top_pos(), None);

    rt.core_mut().pointer.hover_hold.candidates = Vec::new();
    assert!(!rt.observe_pointer(35.0, 25.0));
    assert_ne!(rt.core().interaction_stamp(), s1);
    assert!(rt.core().pointer.hover_hold.candidates.capacity() > 0);

    assert_eq!(rt.core().top_hover_hit(100.0, 30.0), Some(parent));
    assert!(rt.observe_pointer(100.0, 30.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.store().target(child_id, P_HOVER), Some(1.0));

    // Nested hover descendant behind a plain intermediate node is also detected.
    rt.pointer_move(25.0, 110.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pos_top(), Some(grand_parent));
    assert!(rt.core().top_has_hover_or_press_descendants(grand_parent));
    assert_eq!(rt.core().top_hover_hit(100.0, 110.0), Some(grand_parent));
    assert!(rt.observe_pointer(100.0, 110.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.store().target(grand_child_id, P_HOVER), Some(1.0));
}

#[test]
fn empty_top_with_unhit_hover_node_does_not_short_circuit() {
    use crate::runtime::motion::props::P_HOVER;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(200.0, 100.0).child(
            el().key("unhit")
                .absolute(100.0, 20.0)
                .size(60.0, 40.0)
                .hover(Color::WHITE),
        )
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let unhit_id = rt.tree.nodes[node_index_by_key(&rt, "unhit")].id;

    rt.pointer_move(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().pos_top(), None);
    assert_eq!(rt.core().interaction_stamp().top_pos(), None);

    assert!(rt.observe_pointer(120.0, 30.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.store().target(unhit_id, P_HOVER), Some(1.0));
}
