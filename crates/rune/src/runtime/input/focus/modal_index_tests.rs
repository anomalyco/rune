//! Regression and parity tests for indexed `ModalScope` closure, per-modal pre-order root spans,
//! `TabBaseCache` reuse/invalidation, focus-group subtree traversal, and `default_ring_owner`.

use super::query::{count_modal_mask_visits, count_tab_base_builds};
use super::*;
use crate::{
    Color, Cx, El, Env, KeyEvent, Mods, NativeView, OverlayTarget, Runtime, col, el, row,
};
use rune_runtime::runtime::selectable::caret_browse::TabFilterCtx;

fn btn(key: &str) -> El {
    el().key(key).size(80.0, 24.0).role("button").label(key).focusable(true)
}

fn send<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..4 {
        rt.frame(0.016);
    }
}

fn send_shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    for _ in 0..4 {
        rt.frame(0.016);
    }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

fn slot_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn keys_of<S: 'static>(rt: &Runtime<S>, slots: &[usize]) -> Vec<String> {
    slots
        .iter()
        .filter_map(|&i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
        .collect()
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element info {key:?}"))
}

#[test]
fn empty_modal_refresh_is_o1_and_preserves_tab_base_cache() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(600.0, 400.0)
            .child(el().size(10.0, 10.0).children((0..600).map(|i| el().key(format!("bg-{i}")).size(2.0, 2.0))))
            .child(btn("a"))
            .child(btn("b"))
    }
    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let (_, visits) = count_modal_mask_visits(|| rt.core_mut().refresh_modal_index());
    assert_eq!(visits, 0, "empty modal refresh must do zero mask visits");
    assert_eq!(rt.core().active_modal(), None);

    rt.core_mut().rest();
    let (first, builds1) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(builds1, 1);
    assert_eq!(keys_of(&rt, &first), vec!["a", "b"]);

    // Repeated empty-modal refresh must not bump modal_scope_gen or invalidate TabBaseCache.
    rt.core_mut().refresh_modal_index();
    let (second, builds2) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(builds2, 0);
    assert_eq!(second, first);
}

#[test]
fn open_modal_mask_closure_scales_with_modal_and_bridges_not_background() {
    struct S {
        open: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(600.0, 400.0)
            .child(el().key("anchor-0").size(10.0, 10.0))
            .child(el().size(10.0, 10.0).children((0..800).map(|i| el().key(format!("bg-{i}")).size(2.0, 2.0))))
            .children((0..12).map(|i| {
                el().key(format!("tip-{i}"))
                    .size(10.0, 10.0)
                    .above("anchor-0", 4.0)
            }));
        if s.open {
            root = root.child(
                col()
                    .key("dlg")
                    .absolute(100.0, 100.0)
                    .size(200.0, 120.0)
                    .role("dialog")
                    .label("Dialog")
                    .modal(true, |s: &mut S| s.open = false)
                    .child(btn("ok"))
                    .child(btn("cancel")),
            );
        }
        root
    }

    let mut rt = Runtime::new(S { open: true }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    let (_, visits) = count_modal_mask_visits(|| rt.core_mut().refresh_modal_index());
    assert!(
        visits < 80,
        "modal mask closure should stay O(|modal| + |bridges|), got {visits} visits for 800+ background nodes"
    );

    let dlg = slot_of(&rt, "dlg");
    let ok = slot_of(&rt, "ok");
    let cancel = slot_of(&rt, "cancel");
    let bg0 = slot_of(&rt, "bg-0");
    let tip0 = slot_of(&rt, "tip-0");
    assert_eq!(rt.core().active_modal(), Some(dlg));
    assert!(rt.core().modal_own_member(dlg, dlg));
    assert!(rt.core().modal_own_member(dlg, ok));
    assert!(rt.core().modal_own_member(dlg, cancel));
    assert!(!rt.core().modal_member(bg0));
    assert!(!rt.core().modal_member(tip0));
    let scope = rt.core().kbd.modal_scope.as_ref().expect("active modal scope");
    assert!(
        scope.layers[0].surface_nodes.windows(2).all(|w| w[0] < w[1]),
        "surface_nodes must remain strictly ascending"
    );

    // Filtered modal Tab order must avoid building the full-tree TabBaseCache while matching it.
    let dlg_path = rt.core().tree.node(dlg).path.to_string();
    let ctx = TabFilterCtx {
        trap_modal_path: Some(dlg_path),
        layer_scope_path: None,
        clamp_scope_path: None,
        option_tab: false,
        ring: true,
    };
    let (scoped, builds) = count_tab_base_builds(|| rt.core().filtered_tab_order(&ctx));
    assert_eq!(builds, 0, "modal-scoped filtered_tab_order must not scan full tree");
    let full: Vec<usize> = rt
        .core()
        .tab_order()
        .into_iter()
        .filter(|&i| rt.core().modal_own_member(dlg, i))
        .collect();
    assert_eq!(scoped, full);
    assert_eq!(keys_of(&rt, &scoped), vec!["ok", "cancel"]);

    // Closing modal and resting clears modal_scope and drops cached Tab base cleanly.
    rt.update(|s, tx| {
        tx.instant();
        s.open = false;
    });
    rt.frame(0.0);
    assert_eq!(rt.core().active_modal(), None);
    assert!(rt.core().modal_member(slot_of(&rt, "bg-0")));
    rt.core_mut().rest();
}

#[test]
fn nested_hidden_exempt_and_portaled_modals_preserve_topmost_and_tab_parity() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
    #[derive(Default)]
    struct S {
        outer: bool,
        inner: bool,
        inner_hidden: bool,
        with_portal: bool,
        with_exempt_nested: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .key("root")
            .size(600.0, 400.0)
            .child(btn("bg-btn"));
        if s.outer {
            let mut dlg = col()
                .key("outer")
                .absolute(40.0, 40.0)
                .size(300.0, 220.0)
                .role("dialog")
                .label("Outer")
                .modal(true, |s: &mut S| s.outer = false)
                .child(btn("outer-a"));
            if s.with_exempt_nested {
                let exempt = col()
                    .key("outer-exempt")
                    .modal_exempt(true)
                    .child(btn("exempt-btn"))
                    .child(
                        col()
                            .key("inside-exempt")
                            .size(120.0, 60.0)
                            .role("dialog")
                            .label("Inside")
                            .modal(true, |s: &mut S| s.with_exempt_nested = false)
                            .modal_scope("outer")
                            .child(btn("nested-btn")),
                    );
                dlg = dlg.child(exempt);
            }
            if s.with_portal {
                let pop = col().key("pop").size(100.0, 40.0).child(btn("pop-btn"));
                dlg = dlg.child(btn("outer-anchor").portal(POPOVERS, pop));
            }
            dlg = dlg.child(btn("outer-b"));
            if s.inner {
                dlg = dlg.child(
                    col()
                        .key("inner")
                        .size(180.0, 100.0)
                        .role("dialog")
                        .label("Inner")
                        .hidden(s.inner_hidden)
                        .modal(true, |s: &mut S| s.inner = false)
                        .child(btn("inner-a"))
                        .child(btn("inner-b")),
                );
            }
            root = root.child(dlg);
        }
        root.child(
            el().key("overlay-host")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .overlay_target(POPOVERS),
        )
    }

    let mut rt = Runtime::new(
        S { outer: true, inner: true, ..S::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.frame(0.016);

    // Topmost inner modal traps focus and Tab cycles strictly within it.
    assert_eq!(rt.core().active_modal(), Some(slot_of(&rt, "inner")));
    assert!(elem(&rt, "outer-a").inert);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-a"));
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-b"));
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-a"));
    send_shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-b"));

    // Hiding the topmost inner modal promotes outer immediately.
    rt.update(|s, tx| {
        tx.instant();
        s.inner_hidden = true;
    });
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(rt.core().active_modal(), Some(slot_of(&rt, "outer")));
    assert!(!elem(&rt, "outer-a").inert);
    assert_eq!(focused_key(&rt).as_deref(), Some("outer-a"));
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outer-b"));
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outer-a"));

    // Unhiding then unmounting inner restores outer cleanly.
    rt.update(|s, tx| {
        tx.instant();
        s.inner_hidden = false;
    });
    rt.frame(0.016);
    assert_eq!(rt.core().active_modal(), Some(slot_of(&rt, "inner")));
    rt.update(|s, tx| {
        tx.instant();
        s.inner = false;
    });
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(rt.core().active_modal(), Some(slot_of(&rt, "outer")));

    // Portaled overlay owned by outer creates disjoint root spans visited in pre-order.
    rt.update(|s, tx| {
        tx.instant();
        s.with_portal = true;
    });
    rt.frame(0.016);
    let outer = slot_of(&rt, "outer");
    let ctx = TabFilterCtx {
        trap_modal_path: Some(rt.core().tree.node(outer).path.to_string()),
        layer_scope_path: None,
        clamp_scope_path: None,
        option_tab: false,
        ring: true,
    };
    let scoped = rt.core().filtered_tab_order(&ctx);
    let expected: Vec<usize> = rt
        .core()
        .tab_order()
        .into_iter()
        .filter(|&i| rt.core().modal_own_member(outer, i))
        .collect();
    assert_eq!(scoped, expected);
    assert_eq!(keys_of(&rt, &scoped), vec!["outer-a", "outer-anchor", "outer-b", "pop-btn"]);

    // Nested scoped modal inside an exempt wrapper inside outer preserves `descend` bridge roots.
    rt.update(|s, tx| {
        tx.instant();
        s.with_portal = false;
        s.with_exempt_nested = true;
    });
    rt.frame(0.016);
    let outer = slot_of(&rt, "outer");
    let outer_ctx = TabFilterCtx {
        trap_modal_path: Some(rt.core().tree.node(outer).path.to_string()),
        layer_scope_path: None,
        clamp_scope_path: None,
        option_tab: false,
        ring: true,
    };
    assert!(rt.core().is_active_modal(outer));
    assert!(!rt.core().modal_member(outer));
    let (outer_scoped, outer_builds) =
        count_tab_base_builds(|| rt.core().filtered_tab_order(&outer_ctx));
    assert_eq!(outer_builds, 0, "active outer modal behind scoped child must stay modal-scoped");
    let outer_expected: Vec<usize> = rt
        .core()
        .tab_order()
        .into_iter()
        .filter(|&i| rt.core().modal_own_member(outer, i))
        .collect();
    assert_eq!(outer_scoped, outer_expected);
    assert_eq!(keys_of(&rt, &outer_scoped), vec!["nested-btn"]);
    assert!(!elem(&rt, "exempt-btn").inert);
    rt.set_focus(None, false);
    assert_eq!(rt.core().modal_tab_scope(), Some(outer));
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("nested-btn"));
}

#[test]
fn tab_order_cache_groups_clamp_scope_ring_and_unsynced_fallback_parity() {
    #[derive(Default)]
    struct S {
        tick: usize,
        selected: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let _ = s.tick;
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        col()
            .key("root")
            .size(600.0, 400.0)
            .child(col().key("inert-sub").inert().size(100.0, 40.0).child(btn("inert-btn")))
            .child(col().key("disabled-sub").disabled(true).size(100.0, 40.0).child(btn("dis-btn")))
            .child(col().key("zero-op").opacity(0.0).size(100.0, 40.0).child(btn("op-btn")))
            .child(btn("t2").tab_index(2))
            .child(btn("t1").tab_index(1))
            .child(btn("neg").tab_index(-1))
            .child(btn("first"))
            .child(
                row()
                    .key("grp")
                    .role("radiogroup")
                    .focus_group()
                    .child(btn("g0").role("radio").focus_selected(s.selected == 0))
                    .child(
                        col()
                            .key("sub-clamp")
                            .size(160.0, 60.0)
                            .child(btn("g1").role("radio").focus_selected(s.selected == 1))
                            .child(btn("g-neg").role("radio").tab_index(-1)),
                    ),
            )
            .child(
                col()
                    .key("outer-btn")
                    .size(80.0, 24.0)
                    .focusable(true)
                    .role("button")
                    .child(btn("inner-ring-btn").focus_ring(2.0, 0.0, red)),
            )
            .child(btn("after").focus_ring(2.0, 0.0, red))
    }

    let mut rt = Runtime::new(S::default(), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    rt.core_mut().rest();
    let (o1, b1) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b1, 1);
    assert_eq!(
        keys_of(&rt, &o1),
        vec!["t1", "t2", "first", "g0", "outer-btn", "inner-ring-btn", "after"]
    );

    // Moving focus within a roving group keeps TabBaseCache warm while updating representative.
    let g1_path = rt.core().tree.node(slot_of(&rt, "g1")).path.to_string();
    rt.set_focus(Some(g1_path), true);
    let (o2, b2) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b2, 0);
    assert_eq!(
        keys_of(&rt, &o2),
        vec!["t1", "t2", "first", "g1", "outer-btn", "inner-ring-btn", "after"]
    );

    // Focusing a tab_index(-1) group member substitutes it as the group's Tab stop.
    let gneg_path = rt.core().tree.node(slot_of(&rt, "g-neg")).path.to_string();
    rt.set_focus(Some(gneg_path), true);
    let (o3, b3) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b3, 0);
    assert_eq!(
        keys_of(&rt, &o3),
        vec!["t1", "t2", "first", "g-neg", "outer-btn", "inner-ring-btn", "after"]
    );

    // Partial focus_group inside clamp_scope matches full `tab_order().retain(in_clamp)`.
    let clamp_ctx = TabFilterCtx {
        trap_modal_path: None,
        layer_scope_path: None,
        clamp_scope_path: Some(rt.core().tree.node(slot_of(&rt, "sub-clamp")).path.to_string()),
        option_tab: false,
        ring: true,
    };
    assert_eq!(keys_of(&rt, &rt.core().filtered_tab_order(&clamp_ctx)), vec!["g-neg"]);
    let g0_path = rt.core().tree.node(slot_of(&rt, "g0")).path.to_string();
    rt.set_focus(Some(g0_path), true);
    assert!(
        rt.core().filtered_tab_order(&clamp_ctx).is_empty(),
        "representative g0 outside clamp_scope must suppress g1"
    );

    // Roving arrow key stays inside `grp` via subtree scan.
    send(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("g1"));
    send(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("g0"));

    // default_ring_owner skips nested focusable child's own ring, respects self ring.
    let outer_path = rt.core().tree.node(slot_of(&rt, "outer-btn")).path.to_string();
    rt.set_focus(Some(outer_path), true);
    assert_eq!(rt.core().default_ring_owner(), Some(slot_of(&rt, "outer-btn")));
    let after_path = rt.core().tree.node(slot_of(&rt, "after")).path.to_string();
    rt.set_focus(Some(after_path), true);
    assert_eq!(rt.core().default_ring_owner(), None);

    // `rest()`, `set_modal_scope`, and commits each invalidate TabBaseCache cleanly.
    rt.core_mut().rest();
    let (_, b_rest) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b_rest, 1);

    let scope = ModalScope {
        layers: Vec::new(),
        members: vec![false; rt.core().tree.slot_cap()].into_boxed_slice(),
        outer_non_menu_blocked: None,
        outer_wheel_blocked: None,
        has_window_modal: false,
        exempt: None,
        exempt_surface_nodes: Vec::new(),
        nodes_gen: rt.core().tree.nodes_gen(),
    };
    rt.core_mut().kbd.set_modal_scope(Some(scope));
    let (empty_order, b_modal) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b_modal, 1);
    assert!(empty_order.is_empty());
    rt.core_mut().kbd.set_modal_scope(None);
    assert_eq!(
        keys_of(&rt, &rt.core().tab_order()),
        vec!["t1", "t2", "first", "g0", "outer-btn", "inner-ring-btn", "after"]
    );

    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    let (_, b_commit) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b_commit, 1);

}

#[test]
fn unsynced_topo_fallback_preserves_active_modal_portal_and_anchor_masks() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let portaled = col().key("portal-pop").size(100.0, 40.0).child(btn("portal-btn"));
        el().key("root")
            .size(600.0, 400.0)
            .child(btn("bg-btn"))
            .child(
                col()
                    .key("dlg")
                    .absolute(40.0, 40.0)
                    .size(220.0, 140.0)
                    .role("dialog")
                    .label("Dialog")
                    .modal(true, |_: &mut ()| {})
                    .child(btn("dlg-btn").portal(POPOVERS, portaled))
                    .child(el().key("dlg-anchor").size(16.0, 16.0)),
            )
            .child(
                col()
                    .key("anchor-pop")
                    .size(100.0, 40.0)
                    .above("dlg-anchor", 4.0)
                    .child(btn("anchor-btn")),
            )
            .child(
                el().key("overlay-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .overlay_target(POPOVERS),
            )
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let dlg = slot_of(&rt, "dlg");
    let (synced_active, synced_members, synced_own) = {
        let scope = rt.core().kbd.modal_scope.as_ref().expect("synced modal scope");
        (rt.core().active_modal(), scope.members.to_vec(), scope.layers[0].own.to_vec())
    };
    assert_eq!(synced_active, Some(dlg));
    assert!(synced_own[slot_of(&rt, "portal-btn")]);
    assert!(synced_own[slot_of(&rt, "anchor-btn")]);
    assert!(!synced_members[slot_of(&rt, "bg-btn")]);

    rt.core_mut().tree.nodes_replaced();
    assert!(!rt.core().tree.topo_is_synced());
    rt.core_mut().refresh_modal_index();
    let scope = rt.core().kbd.modal_scope.as_ref().expect("fallback modal scope");
    assert_eq!(rt.core().active_modal(), synced_active);
    assert_eq!(scope.members.as_ref(), synced_members.as_slice());
    assert_eq!(scope.layers[0].own.as_ref(), synced_own.as_slice());
}

#[test]
fn duplicate_path_portal_owner_uses_existential_fallback() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pop = col().key("dup-pop").size(100.0, 40.0).child(btn("dup-pop-btn"));
        el().key("root")
            .size(600.0, 400.0)
            .child(
                col()
                    .key("dup_a")
                    .absolute(20.0, 20.0)
                    .size(160.0, 80.0)
                    .role("dialog")
                    .label("DupModal")
                    .modal(true, |_: &mut ()| {})
                    .portal(POPOVERS, pop)
                    .child(btn("dup-modal-btn")),
            )
            .child(col().key("dup_b").absolute(220.0, 20.0).size(100.0, 40.0))
            .child(
                el().key("overlay-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .overlay_target(POPOVERS),
            )
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let first_dup = slot_of(&rt, "dup_a");
    let second_dup = slot_of(&rt, "dup_b");
    let pop = slot_of(&rt, "dup-pop");
    let pop_btn = slot_of(&rt, "dup-pop-btn");
    assert!(first_dup < second_dup);

    // Commit-time `key_diagnostics::repair()` renames duplicate sibling keys, so synthesize a
    // colliding `(id, path)` after commit and rebuild `node_index` (matching `fallback.rs`'s
    // `synced_tree` helper) while keeping `fresh_input_indices()` and `SlotTopo` synced.
    let (dup_id, dup_path) = {
        let n = rt.core().tree.node(first_dup);
        (n.id, n.path.clone())
    };
    {
        let tree = &mut rt.core_mut().tree;
        tree.node_mut(second_dup).id = dup_id;
        tree.node_mut(second_dup).path = dup_path.clone();
        let live_len = tree.live_len();
        tree.node_index.rebuild(live_len);
        let ids: Vec<(usize, _)> = tree.walk_nodes().map(|(i, n)| (i, n.id)).collect();
        for (i, id) in ids {
            tree.node_index.insert(id, i);
        }
        tree.node_index.mark_synced_unscanned(live_len);
        tree.path_ids.insert(dup_path.clone(), dup_id);
    }

    rt.core_mut().kbd.set_modal_scope(None);
    rt.core_mut().refresh_modal_index();
    assert!(rt.core().tree.fresh_input_indices().is_some());
    assert!(rt.core().tree.topo_is_synced());
    assert!(!rt.core().tree.node_index.is_synced_len(rt.core().tree.live_len()));
    assert_eq!(rt.core().tree.index_of_path(dup_path.as_str()), Some(second_dup));
    assert!(rt.core().modal_own_member(first_dup, pop));
    assert!(rt.core().modal_member(pop_btn));
    let owner = portal_owner_in(
        &rt.core().tree,
        pop,
        &|i| rt.core().subtree_exiting(i),
        &|i| rt.core().subtree_unmounted(i),
    );
    assert_eq!(owner, Some(first_dup));
}

#[test]
fn native_view_occupancy_partial_group_dedup_forced_ring_and_nan_opacity() {
    struct S {
        slot: NativeView,
        dup_last: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.force_focus_rings();
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let mut root = col()
            .key("root")
            .size(600.0, 400.0)
            .child(btn("plain"))
            .child(col().key("nan-wrap").size(80.0, 24.0).child(btn("nan-btn")))
            .child(
                row()
                    .key("grp")
                    .role("radiogroup")
                    .focus_group()
                    .child(
                        el().key("nv-a-first")
                            .size(40.0, 24.0)
                            .native_view(&s.slot)
                            .child(el().size(10.0, 10.0).focus_ring(2.0, 0.0, red)),
                    )
                    .child(col().key("nan-grp").size(80.0, 24.0).child(btn("nan-grp-btn").role("radio")))
                    .child(col().key("clamp").size(80.0, 24.0).child(btn("b").role("radio"))),
            );
        if s.dup_last {
            root = root.child(el().key("nv-a-last").size(40.0, 24.0).native_view(&s.slot));
        }
        root
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(S { slot: slot.clone(), dup_last: false }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // NaN opacity prunes both standalone and focus-group subtrees identically to `opacity > 0.0`.
    let nan_wrap = slot_of(&rt, "nan-wrap");
    let nan_grp = slot_of(&rt, "nan-grp");
    rt.core_mut().tree.node_mut(nan_wrap).vis.opacity = f32::NAN;
    rt.core_mut().tree.node_mut(nan_grp).vis.opacity = f32::NAN;
    rt.core_mut().tree.nodes_changed();
    rt.core_mut().tree.sync_topo();

    let plain = slot_of(&rt, "plain");
    let plain_path = rt.core().tree.node(plain).path.to_string();
    rt.set_focus(Some(plain_path), true);
    let clamp_ctx = TabFilterCtx {
        trap_modal_path: None,
        layer_scope_path: None,
        clamp_scope_path: Some(rt.core().tree.node(slot_of(&rt, "clamp")).path.to_string()),
        option_tab: false,
        ring: true,
    };

    // Toggling `set_occupied` without a commit updates `tab_order`, `filtered_tab_order`,
    // and forced `default_ring_owner` without rebuilding `TabBaseCache`.
    let (unocc, b0) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b0, 1);
    assert_eq!(keys_of(&rt, &unocc), vec!["plain", "b"]);
    assert_eq!(keys_of(&rt, &rt.core().filtered_tab_order(&clamp_ctx)), vec!["b"]);
    assert_eq!(rt.core().default_ring_owner(), Some(plain));

    slot.set_occupied(true);
    let (occ, b1) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b1, 0);
    assert_eq!(keys_of(&rt, &occ), vec!["plain", "nv-a-first"]);
    assert!(rt.core().filtered_tab_order(&clamp_ctx).is_empty());
    assert_eq!(rt.core().default_ring_owner(), None);

    slot.set_occupied(false);
    let (unocc2, b2) = count_tab_base_builds(|| rt.core().tab_order());
    assert_eq!(b2, 0);
    assert_eq!(keys_of(&rt, &unocc2), vec!["plain", "b"]);
    assert_eq!(rt.core().default_ring_owner(), Some(plain));

    // Duplicated native slot A later in the tree drops the earlier occurrence inside `grp`,
    // leaving clamped button `b` as `grp`'s representative.
    slot.set_occupied(true);
    rt.update(|s, tx| {
        tx.instant();
        s.dup_last = true;
    });
    rt.frame(0.0);
    let nan_wrap = slot_of(&rt, "nan-wrap");
    let nan_grp = slot_of(&rt, "nan-grp");
    rt.core_mut().tree.node_mut(nan_wrap).vis.opacity = f32::NAN;
    rt.core_mut().tree.node_mut(nan_grp).vis.opacity = f32::NAN;
    rt.core_mut().tree.nodes_changed();
    rt.core_mut().tree.sync_topo();
    let clamp_ctx = TabFilterCtx {
        trap_modal_path: None,
        layer_scope_path: None,
        clamp_scope_path: Some(rt.core().tree.node(slot_of(&rt, "clamp")).path.to_string()),
        option_tab: false,
        ring: true,
    };
    let full = rt.core().tab_order();
    assert_eq!(keys_of(&rt, &full), vec!["plain", "b", "nv-a-last"]);
    assert_eq!(keys_of(&rt, &rt.core().filtered_tab_order(&clamp_ctx)), vec!["b"]);
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..40 {
        rt.frame(0.016);
    }
}

#[test]
fn escape_and_click_target_later_sibling_modal_with_recycled_lower_slot() {
    #[derive(Default)]
    struct S {
        rows: usize,
        outer: bool,
        inner: bool,
        raised: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().size(800.0, 600.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| row().key(format!("row-{i}")).size(100.0, 16.0))),
        );
        if s.outer {
            let mut m = el()
                .key("outer")
                .absolute(0.0, 0.0)
                .size(400.0, 400.0)
                .role("dialog")
                .label("Outer")
                .modal(false, |st: &mut S| st.log.push("esc-outer"))
                .child(
                    el().key("outer-btn")
                        .absolute(60.0, 60.0)
                        .size(120.0, 40.0)
                        .role("button")
                        .label("Outer button")
                        .on_press(|st: &mut S| st.log.push("click-outer")),
                );
            if s.raised {
                m = m.raise();
            }
            root = root.child(m);
        }
        if s.inner {
            let mut m = el()
                .key("inner")
                .absolute(50.0, 50.0)
                .size(200.0, 200.0)
                .role("alertdialog")
                .label("Inner")
                .modal(false, |st: &mut S| st.log.push("esc-inner"))
                .child(
                    el().key("inner-btn")
                        .absolute(10.0, 10.0)
                        .size(120.0, 40.0)
                        .role("button")
                        .label("Inner button")
                        .on_press(|st: &mut S| st.log.push("click-inner")),
                );
            if s.raised {
                m = m.raise();
            }
            root = root.child(m);
        }
        if s.raised {
            // Keep a trailing non-raised sibling so `layer_paint_order` stays non-empty.
            root = root.child(el().key("tail").size(10.0, 10.0));
        }
        root
    }

    for raised in [false, true] {
        let mut rt = Runtime::new(
            S { rows: 20, raised, ..S::default() },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        settle_frames(&mut rt);
        rt.update(|s, _| s.outer = true);
        settle_frames(&mut rt);
        rt.update(|s, _| s.rows = 0);
        settle_frames(&mut rt);
        rt.update(|s, _| s.inner = true);
        settle_frames(&mut rt);

        let outer_slot = slot_of(&rt, "outer");
        let inner_slot = slot_of(&rt, "inner");
        assert!(
            inner_slot < outer_slot,
            "raised={raised}: expected inner ({inner_slot}) < outer ({outer_slot})"
        );
        if raised {
            assert!(!rt.core().paint.layer_paint_order().is_empty());
        }
        assert_eq!(rt.core().active_modal(), Some(inner_slot), "raised={raised}");

        rt.pointer_down(100.0, 80.0);
        rt.pointer_up(100.0, 80.0);
        settle_frames(&mut rt);
        assert_eq!(rt.state.log, ["click-inner"], "raised={raised}");

        send(&mut rt, Key::Escape);
        assert_eq!(rt.state.log, ["click-inner", "esc-inner"], "raised={raised}");
    }
}

#[test]
fn scoped_modals_order_hosts_by_preorder_with_recycled_lower_slot() {
    #[derive(Default)]
    struct S {
        rows: usize,
        outer_host: bool,
        inner_host: bool,
        sibling_host: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().size(800.0, 600.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(40.0, 12.0))),
        );
        if s.outer_host {
            let mut host = el().key("outer-host").size(300.0, 300.0).child(
                el().key("outer-m")
                    .size(100.0, 100.0)
                    .role("dialog")
                    .label("Outer")
                    .modal_trap()
                    .modal_scope("outer-host"),
            );
            if s.inner_host {
                host = host.child(
                    el().key("inner-host").size(100.0, 100.0).child(
                        el().key("inner-m")
                            .size(60.0, 60.0)
                            .role("dialog")
                            .label("Inner")
                            .modal_trap()
                            .modal_scope("inner-host"),
                    ),
                );
            }
            root = root.child(host);
        }
        if s.sibling_host {
            root = root.child(
                el().key("sibling-host").size(300.0, 300.0).child(
                    el().key("sibling-m")
                        .size(100.0, 100.0)
                        .role("dialog")
                        .label("Sibling")
                        .modal_trap()
                        .modal_scope("sibling-host"),
                ),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { rows: 20, ..S::default() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle_frames(&mut rt);
    rt.update(|s, _| s.outer_host = true);
    settle_frames(&mut rt);
    rt.update(|s, _| s.rows = 2);
    settle_frames(&mut rt);
    rt.update(|s, _| {
        s.inner_host = true;
        s.sibling_host = true;
    });
    settle_frames(&mut rt);

    let outer_host = slot_of(&rt, "outer-host");
    let inner_host = slot_of(&rt, "inner-host");
    let sibling_host = slot_of(&rt, "sibling-host");
    assert!(inner_host < outer_host, "expected inner-host ({inner_host}) < outer-host ({outer_host})");
    assert!(sibling_host < outer_host, "expected sibling-host ({sibling_host}) < outer-host ({outer_host})");

    // `outer-m` occludes nested `inner-host` (so `inner-m` is excluded), and `sibling-m` follows `outer-m`.
    assert_eq!(
        rt.core().active_modals(),
        vec![slot_of(&rt, "outer-m"), slot_of(&rt, "sibling-m")]
    );
}

#[test]
fn escape_surface_picks_later_sibling_with_recycled_lower_slot() {
    #[derive(Default)]
    struct S {
        rows: usize,
        first: bool,
        second: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().size(600.0, 400.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(40.0, 12.0))),
        );
        if s.first {
            root = root.child(
                el().key("first")
                    .size(100.0, 100.0)
                    .on_escape(|st: &mut S, _| st.log.push("first")),
            );
        }
        if s.second {
            root = root.child(
                el().key("second")
                    .size(100.0, 100.0)
                    .on_escape(|st: &mut S, _| st.log.push("second")),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { rows: 20, ..S::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle_frames(&mut rt);
    rt.update(|s, _| s.first = true);
    settle_frames(&mut rt);
    rt.update(|s, _| s.rows = 2);
    settle_frames(&mut rt);
    rt.update(|s, _| s.second = true);
    settle_frames(&mut rt);

    assert!(slot_of(&rt, "second") < slot_of(&rt, "first"));
    send(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["second"]);
}
