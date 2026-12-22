//! Regression and parity tests for indexed `ModalScope` closure, per-modal pre-order root spans,
//! `TabBaseCache` reuse/invalidation, focus-group subtree traversal, and `default_ring_owner`.

use super::query::{count_modal_mask_visits, count_tab_base_builds};
use super::*;
use crate::{
    Color, Cx, El, Env, KeyEvent, Mods, OverlayTarget, Runtime, col, el, row,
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
    let outer_scoped = rt.core().filtered_tab_order(&outer_ctx);
    let outer_expected: Vec<usize> = rt
        .core()
        .tab_order()
        .into_iter()
        .filter(|&i| rt.core().modal_own_member(outer, i))
        .collect();
    assert_eq!(outer_scoped, outer_expected);
    assert_eq!(keys_of(&rt, &outer_scoped), vec!["nested-btn"]);
    assert!(!elem(&rt, "exempt-btn").inert);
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

    rt.core_mut().kbd.set_modal_scope(Some(ModalScope {
        layers: Vec::new(),
        members: vec![false; rt.core().tree.slot_cap()].into_boxed_slice(),
        outer_non_menu_blocked: None,
        has_window_modal: false,
        exempt: None,
        exempt_surface_nodes: Vec::new(),
        nodes_gen: rt.core().tree.nodes_gen(),
    }));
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

    // Unsynced topology fallback (`nodes_replaced` without `sync_topo`) still works.
    rt.core_mut().tree.nodes_replaced();
    rt.core_mut().refresh_modal_index();
    assert_eq!(rt.core().active_modal(), None);
}
