//! Regression tests for bounds- and cycle-safe `keymap_focus_chain` and stale focus/modal
//! index handling when the UI tree shrinks before or during key dispatch (`#5264`).

use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Keymap, Mods, col, el};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods { ctrl: true, ..Mods::default() },
    }
}

fn esc() -> KeyEvent {
    KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    }
}

#[test]
fn closing_modal_overlay_that_shrinks_tree_does_not_panic_in_keymap_focus_chain() {
    #[derive(Default)]
    struct S {
        drawer_open: bool,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let mut canvas = el().key("canvas").size(200.0, 80.0);
        if cx.is_action_available("workspace.ping") {
            canvas = canvas.role("region");
        }
        let mut root = col()
            .size(300.0, 200.0)
            .key_context("Workspace")
            .on_action_id("workspace.ping", |s: &mut S, _| {
                s.fired.push("workspace.ping");
                true
            })
            .child(canvas);
        if s.drawer_open {
            // Add extra sibling nodes before the modal so its committed node index exceeds
            // the shrunk tree's `nodes.len()` once the drawer closes.
            for idx in 0..24 {
                root = root.child(el().key(format!("spacer-{idx}")).size(10.0, 4.0));
            }
            root = root.child(
                col()
                    .key("drawer")
                    .size(160.0, 120.0)
                    .key_context("Drawer")
                    .modal(true, |s: &mut S| s.drawer_open = false)
                    .on_action_id("drawer.close", |s: &mut S, _| {
                        s.drawer_open = false;
                        s.fired.push("drawer.close");
                        true
                    })
                    .child(el().key("drawer-btn").size(80.0, 30.0).focusable(true).autofocus()),
            );
        }
        root
    }

    let km = Keymap::new()
        .bind_when("ctrl+p", "Workspace", "workspace.ping")
        .bind_when("ctrl+w", "Drawer", "drawer.close");
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    let base_len = rt.core().tree.live_len();

    rt.update(|s, _| s.drawer_open = true);
    rt.frame(0.0);
    let modal_idx = rt.core().active_modal().expect("drawer modal should be active");
    assert!(
        modal_idx >= base_len,
        "modal index {modal_idx} should exceed base tree len {base_len}"
    );
    assert!(rt.active_key_context().has_tag("Drawer"));

    // Closing the drawer via keymap shrinks the tree below `modal_idx` while clearing focus.
    rt.key(ctrl('w'));
    rt.frame(0.0);
    assert!(!rt.state.drawer_open);
    assert_eq!(rt.state.fired, vec!["drawer.close"]);
    assert!(rt.core().active_modal().is_none());
    assert!(rt.core().tree.live_len() <= modal_idx);

    // Subsequent key dispatch runs cleanly against the shrunk workspace tree.
    rt.key(ctrl('p'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["drawer.close", "workspace.ping"]);
    assert!(rt.active_key_context().has_tag("Workspace"));
}

#[test]
fn closing_modal_with_on_focus_change_and_shrinking_tree_does_not_panic() {
    #[derive(Default)]
    struct S {
        open: bool,
        focus_log: Vec<bool>,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .size(300.0, 200.0)
            .key_context("Workspace")
            .on_action_id("workspace.ping", |s: &mut S, _| {
                s.fired.push("ping");
                true
            })
            .child(el().key("canvas").size(200.0, 80.0));
        if s.open {
            for idx in 0..24 {
                root = root.child(el().key(format!("row-{idx}")).size(10.0, 4.0));
            }
            root = root.child(
                col()
                    .key("menu")
                    .size(160.0, 120.0)
                    .key_context("Menu")
                    .modal(true, |s: &mut S| s.open = false)
                    .child(
                        el().key("menu-item")
                            .size(80.0, 30.0)
                            .focusable(true)
                            .autofocus()
                            .on_focus_change(|s: &mut S, focused, _| s.focus_log.push(focused)),
                    ),
            );
        }
        root
    }

    let km = Keymap::new().bind_when("ctrl+p", "Workspace", "workspace.ping");
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    assert_eq!(rt.state.focus_log, vec![true]);

    // Dismissing the modal via Escape triggers `notify_focus_change` during `sync_requested_focus`
    // while the tree is already shrunk.
    rt.key(esc());
    rt.frame(0.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.focus_log, vec![true, false]);

    rt.key(ctrl('p'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["ping"]);
}

#[test]
fn keymap_focus_chain_handles_stale_oob_modal_and_layer_scope_after_tree_shrinks() {
    #[derive(Default)]
    struct S {
        fired: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .size(300.0, 200.0)
            .key_context("Root")
            .on_action_id("root.fire", |s: &mut S, _| {
                s.fired += 1;
                true
            });
        for idx in 0..16 {
            root = root.child(el().key(format!("pad-{idx}")).size(10.0, 4.0));
        }
        root.child(
            col()
                .key("overlay")
                .size(120.0, 80.0)
                .key_context("Overlay")
                .modal(true, |_: &mut S| {}),
        )
    }

    let km = Keymap::new().bind_when("ctrl+p", "Root", "root.fire");
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    let stale_modal = rt.core().active_modal().expect("modal should be active");
    assert!(stale_modal > 2);

    // Shrink `tree.nodes` without refreshing `modal_scope` so `keymap_focus_chain` and key
    // dispatch must ignore the stale out-of-bounds modal and layer indices without panicking.
    rt.core_mut().tree.nodes.truncate(2);
    rt.core_mut().tree.root_origins.truncate(2);
    rt.core_mut().tree.nodes_replaced();

    assert_eq!(rt.core().active_modal(), None);
    assert!(!rt.core().allowed(stale_modal));
    assert!(!rt.core().subtree_exiting(stale_modal));
    assert!(!rt.core().node_disabled(stale_modal));

    let chain = rt.core().keymap_focus_chain(None);
    assert!(chain.iter().all(|&j| j < rt.core().tree.live_len()));
    let scoped = rt.core().keymap_focus_chain(Some(stale_modal));
    assert!(scoped.iter().all(|&j| j < rt.core().tree.live_len()));
    let scope = rt.core().current_keymap_scope(Some(stale_modal));
    assert_eq!(scope.layer_path, None);

    // Direct key and action dispatch must not panic against the shrunk tree.
    let outcome = {
        let (core, mut app) = rt.split_mut();
        let mut tx = core.transaction(&app);
        core.route_key(&mut app, &ctrl('p'), false, &mut tx)
    };
    assert!(!outcome.consumed());
    assert!(!rt.dispatch_action("root.fire"));
    assert_eq!(rt.state.fired, 0);
}

#[test]
fn keymap_focus_chain_stops_cleanly_on_oob_or_cyclic_parent_links() {
    #[derive(Default)]
    struct S;

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Root")
            .on_action_id("root.cmd", |_: &mut S, _| true)
            .child(
                col()
                    .key("branch")
                    .size(100.0, 60.0)
                    .child(el().key("leaf").size(60.0, 30.0).focusable(true)),
            )
    }

    let km = Keymap::new().bind_when("ctrl+p", "Root", "root.cmd");
    let mut rt = Runtime::new(S, view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("leaf", true));
    rt.frame(0.0);

    let len = rt.core().tree.live_len();
    let leaf = rt.core().focused_index().expect("leaf should be focused");
    let branch = rt.core().tree.node(leaf).parent().expect("leaf should have parent");

    // 1. Out-of-bounds parent link must terminate without panicking.
    rt.core_mut().tree.node_mut(leaf).set_parent(Some(len + 10));
    let oob_chain = rt.core().keymap_focus_chain(None);
    assert_eq!(oob_chain, vec![leaf]);
    assert!(!rt.core().node_disabled(leaf));
    assert!(!rt.core().subtree_exiting(leaf));
    assert!(!rt.is_action_available("root.cmd"));

    // 2. Cyclic parent links must terminate without looping or duplicating nodes.
    rt.core_mut().tree.node_mut(leaf).set_parent(Some(branch));
    rt.core_mut().tree.node_mut(branch).set_parent(Some(leaf));
    let cyclic_chain = rt.core().keymap_focus_chain(None);
    assert_eq!(cyclic_chain, vec![leaf, branch]);
    assert!(!rt.core().node_disabled(leaf));
    assert!(!rt.core().subtree_exiting(leaf));
}
