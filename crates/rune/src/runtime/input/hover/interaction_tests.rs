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

#[test]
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
