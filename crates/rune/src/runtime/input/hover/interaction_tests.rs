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
                el().key("below")
                    .size(120.0, 32.0)
                    .hit()
                    .hover(Color::WHITE)
                    .child(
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

    // Moving within `shared-a` stays quiet and reuses both scratch allocations without growing.
    assert!(!rt.observe_pointer(55.0, 16.0));
    assert_eq!(rt.core().pointer.hover_hold.candidates.capacity(), cand_cap);
    assert_eq!(rt.core().pointer.hover_hold.shared_hovered.capacity(), shared_cap);
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());

    // Moving to `below` (covered by a `hover_passes_below` layer) triggers an interaction change
    // and still restores and clears `shared_hovered` on early return.
    assert!(rt.observe_pointer(40.0, 80.0));
    let top = rt.core().pos_top();
    let below_i = node_index_by_key(&rt, "below");
    assert_eq!(top, Some(below_i));
    let via_pos = rt.core_mut().interaction_changes();
    let via_known = rt.core_mut().interaction_changes_with_top(Some(top));
    assert!(via_pos);
    assert_eq!(via_known, via_pos);
    assert_eq!(rt.core().pointer.hover_hold.candidates.capacity(), cand_cap);
    assert_eq!(rt.core().pointer.hover_hold.shared_hovered.capacity(), shared_cap);
    assert!(
        rt.core().pointer.hover_hold.shared_hovered.is_empty(),
        "shared_hovered must be cleared and restored even on early true return"
    );

    // After settling on `below`, both `interaction_changes()` and `with_top(Some(top))` return false.
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().interaction_changes());
    assert!(!rt.core_mut().interaction_changes_with_top(Some(top)));
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());

    // Pressing on `shared-a` and moving outside it updates press-inside cleanly without eager drag clones.
    rt.pointer_down(40.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.observe_pointer(45.0, 16.0), "staying inside pressed button without drag handler is quiet");
    assert!(rt.observe_pointer(260.0, 140.0), "leaving pressed button wakes to drop press visual");
    rt.pointer_up(260.0, 140.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().pointer.hover_hold.shared_hovered.is_empty());
}