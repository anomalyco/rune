//! Windows UIA root WinEvent debouncing and `supports_text_ranges()` bounds-only update tests
//! (`anomalyco/opencode-rune#3653`).

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_a11y::{
    Action, ActionRequest, Affine, Node, NodeId, Rect, Role, TextPosition, TextSelection, TreeId,
    TreeInfo, TreeUpdate,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER, OBJID_CLIENT, WM_SETTINGCHANGE,
    WM_THEMECHANGED,
};

use super::{
    DORMANT_QUERY_SILENCE, IDLE_DEACTIVATE_GRACE, IdleProbe, IdleProbeEvent, NativeFocus,
    ROOT_WINEVENT_INTERVAL, RootWinEventState, SharedState, handle_settings_change_with,
    handle_wm_getobject_with, notify_events, step_idle_probe, try_deactivate_idle_or_dormant_with,
    update_with,
};
use crate::a11y::{AccessibilityLink, Actions, Activation};
use crate::machine::Effects;

fn make_shared(hwnd: isize, native: NativeFocus) -> (SharedState, AccessibilityLink) {
    let link = AccessibilityLink::with_wake(Arc::new(|| {}));
    let shared = SharedState::new(
        hwnd,
        native,
        Activation(link.shared.clone()),
        Actions(link.shared.clone()),
    );
    (shared, link)
}

#[test]
fn root_winevents_debounce_at_rest_and_arm_flush_deadline() {
    let state = Cell::new(RootWinEventState::default());
    let mut fired = Vec::new();
    let changes = |structure, moved| crate::a11y::tree::Changes { structure, moved };
    let t0 = crate::time::now();

    // First root WinEvents at rest fire immediately.
    notify_events(changes(true, true), false, t0, &state, |e| fired.push(e));
    assert_eq!(fired, vec![EVENT_OBJECT_REORDER, EVENT_OBJECT_LOCATIONCHANGE]);
    assert_eq!(state.get().flush_due, None);
    fired.clear();

    // Burst changes inside ROOT_WINEVENT_INTERVAL (250 ms) are debounced and arm `flush_due`.
    let t_burst = t0 + Duration::from_millis(50);
    notify_events(changes(true, false), false, t_burst, &state, |e| fired.push(e));
    notify_events(changes(false, true), false, t_burst + Duration::from_millis(20), &state, |e| {
        fired.push(e)
    });
    assert!(fired.is_empty(), "root WinEvents inside 250 ms debounce window must wait");
    assert_eq!(state.get().flush_due, Some(t0 + ROOT_WINEVENT_INTERVAL));

    // Resuming motion while a rest-debounce deadline is armed clears `flush_due` without dropping
    // latched pending flags, preventing any overdue deadline spin mid-motion.
    notify_events(changes(false, false), true, t_burst + Duration::from_millis(40), &state, |e| {
        fired.push(e)
    });
    assert!(fired.is_empty());
    assert_eq!(state.get().flush_due, None);
    assert!(state.get().pending_reorder && state.get().pending_moved);

    // Once motion settles and the debounce window elapses, one coalesced flush emits both events.
    let t_due = t0 + ROOT_WINEVENT_INTERVAL;
    notify_events(changes(false, false), false, t_due, &state, |e| fired.push(e));
    assert_eq!(fired, vec![EVENT_OBJECT_REORDER, EVENT_OBJECT_LOCATIONCHANGE]);
    assert_eq!(state.get().flush_due, None);
}

#[test]
fn bounds_only_update_skips_platform_node_for_unchanged_text_ranges_and_notifies_on_changes() {
    let hwnd: isize = 0x5062;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let (shared, _link) = make_shared(hwnd, sample(hwnd));

    let make_run = |text: &str, rect: Rect| {
        let mut run = Node::new(Role::TextRun);
        run.set_value(text);
        run.set_bounds(rect);
        let len = text.len();
        run.set_character_lengths(vec![1u8; len]);
        run.set_character_positions((0..len).map(|i| i as f32 * 8.0).collect::<Vec<_>>());
        run.set_character_widths(vec![8.0; len]);
        run
    };
    let make_label = |child_ids: Vec<NodeId>, rect: Rect, transform: Option<Affine>, sel: Option<TextSelection>| {
        let mut lbl = Node::new(Role::Label);
        lbl.set_children(child_ids);
        lbl.set_bounds(rect);
        if let Some(t) = transform {
            lbl.set_transform(t);
        }
        if let Some(s) = sel {
            lbl.set_text_selection(s);
        }
        lbl
    };

    // Activate via WM_GETOBJECT -> Placeholder, then deliver initial tree with 3 text labels.
    let res = {
        let mut s = shared.state.lock().unwrap();
        let s = &mut *s;
        s.adapter
            .handle_wm_getobject(0, OBJID_CLIENT as isize, &mut s.activation)
    };
    assert!(res.is_some());
    drop(res);

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(2), NodeId(4), NodeId(6)]);
    let sel_init = TextSelection {
        anchor: TextPosition { node: NodeId(3), character_index: 0 },
        focus: TextPosition { node: NodeId(3), character_index: 2 },
    };
    let full = TreeUpdate {
        nodes: vec![
            (NodeId(1), root),
            (NodeId(2), make_label(vec![NodeId(3)], Rect::new(0.0, 0.0, 80.0, 20.0), None, Some(sel_init))),
            (NodeId(3), make_run("Hello", Rect::new(0.0, 0.0, 40.0, 20.0))),
            (NodeId(4), make_label(vec![NodeId(5)], Rect::new(0.0, 30.0, 80.0, 20.0), None, None)),
            (NodeId(5), make_run("World", Rect::new(0.0, 30.0, 40.0, 20.0))),
            (NodeId(6), make_label(vec![NodeId(7)], Rect::new(0.0, 60.0, 80.0, 20.0), None, None)),
            (NodeId(7), make_run("Alpha", Rect::new(0.0, 60.0, 40.0, 20.0))),
        ],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Full,
    };
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    let count_init = shared.state.lock().unwrap().adapter.cached_platform_node_count();

    // 1. Bounds/transform-only move on `supports_text_ranges()` labels + runs must skip PlatformNode creation.
    let moved = TreeUpdate {
        nodes: vec![
            (
                NodeId(2),
                make_label(
                    vec![NodeId(3)],
                    Rect::new(24.0, 12.0, 104.0, 32.0),
                    Some(Affine::translate((4.0, 6.0))),
                    Some(sel_init),
                ),
            ),
            (NodeId(3), make_run("Hello", Rect::new(24.0, 12.0, 64.0, 32.0))),
            (NodeId(4), make_label(vec![NodeId(5)], Rect::new(24.0, 42.0, 104.0, 62.0), None, None)),
            (NodeId(5), make_run("World", Rect::new(24.0, 42.0, 64.0, 62.0))),
            (NodeId(6), make_label(vec![NodeId(7)], Rect::new(24.0, 72.0, 104.0, 92.0), None, None)),
            (NodeId(7), make_run("Alpha", Rect::new(24.0, 72.0, 64.0, 92.0))),
        ],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, moved, &sample, &mut ignore);
    assert_eq!(
        shared.state.lock().unwrap().adapter.cached_platform_node_count(),
        count_init,
        "moved unchanged supports_text_ranges() nodes must skip COM PlatformNode creation",
    );

    // 2. Changing `text_selection` on NodeId(2) must take the full path and materialize PlatformNode.
    let sel_next = TextSelection {
        anchor: TextPosition { node: NodeId(3), character_index: 0 },
        focus: TextPosition { node: NodeId(3), character_index: 5 },
    };
    let sel_delta = TreeUpdate {
        nodes: vec![(
            NodeId(2),
            make_label(
                vec![NodeId(3)],
                Rect::new(24.0, 12.0, 104.0, 32.0),
                Some(Affine::translate((4.0, 6.0))),
                Some(sel_next),
            ),
        )],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, sel_delta, &sample, &mut ignore);
    let count_after_sel = shared.state.lock().unwrap().adapter.cached_platform_node_count();
    assert!(
        count_after_sel > count_init,
        "text_selection change must still materialize PlatformNode",
    );

    // 3. Changing text value on NodeId(5) alongside NodeId(4) must take the full path.
    let text_delta = TreeUpdate {
        nodes: vec![
            (NodeId(4), make_label(vec![NodeId(5)], Rect::new(24.0, 42.0, 104.0, 62.0), None, None)),
            (NodeId(5), make_run("Worlds", Rect::new(24.0, 42.0, 72.0, 62.0))),
        ],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, text_delta, &sample, &mut ignore);
    let count_after_text = shared.state.lock().unwrap().adapter.cached_platform_node_count();
    assert!(
        count_after_text > count_after_sel,
        "TextRun value change must still materialize parent PlatformNode",
    );

    // 4. Changing children on NodeId(6) must take the full path.
    let kids_delta = TreeUpdate {
        nodes: vec![
            (NodeId(6), make_label(vec![NodeId(7), NodeId(8)], Rect::new(24.0, 72.0, 104.0, 92.0), None, None)),
            (NodeId(8), make_run("Beta", Rect::new(64.0, 72.0, 96.0, 92.0))),
        ],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, kids_delta, &sample, &mut ignore);
    assert!(
        shared.state.lock().unwrap().adapter.cached_platform_node_count() > count_after_text,
        "children change on supports_text_ranges() node must still materialize PlatformNode",
    );

    // 5. Direct ChangeFlags::BOUNDS_OR_TRANSFORM check in owned rune-a11y::windows.
    let changes_rs =
        include_str!("../../../rune-a11y/src/windows/changes.rs").replace("\r\n", "\n");
    assert!(
        changes_rs.contains("ChangeFlags::BOUNDS_OR_TRANSFORM")
            && changes_rs.contains("dirty_text_ancestors"),
        "crates/rune-a11y/src/windows/changes.rs must use ChangeFlags::BOUNDS_OR_TRANSFORM + dirty_text_ancestors",
    );
}

#[test]
fn idle_probe_dormancy_transitions_disarm_timer_and_rearm_on_wake() {
    let t0 = crate::time::now();
    let mut probe = IdleProbe::Inactive;
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::GetObject { now: t0, traversed: true }), Effects::none());
    let t1 = t0 + IDLE_DEACTIVATE_GRACE;
    let rem = Duration::from_secs(5);
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::RenewDormancy { now: t1, remaining: rem }), Effects::none());
    assert_eq!(probe.deadline(), Some(t1 + rem));
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::EnteredDormant), Effects::none());
    assert_eq!(probe, IdleProbe::Dormant);
    assert_eq!(probe.deadline(), None);
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: t1 + Duration::from_secs(60) }), Effects::none());
    let t2 = t1 + Duration::from_secs(20);
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::WokeFromDormant { now: t2 }), Effects::none());
    assert_eq!(probe.deadline(), Some(t2 + DORMANT_QUERY_SILENCE));
}

#[test]
fn windows_dormancy_enters_after_15s_silence_and_wakes_on_query_getobject_or_settings() {
    let hwnd: isize = 0x5063;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut link = AccessibilityLink::with_wake(Arc::new(move || { wakes_cb.fetch_add(1, Ordering::SeqCst); }));
    let shared = SharedState::new(hwnd, sample(hwnd), Activation(link.shared.clone()), Actions(link.shared.clone()));
    let mut rt = crate::Runtime::new(
        (),
        |_, _| crate::col().size(200.0, 80.0).child(crate::text("Hello")),
        (200.0, 80.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Activate, deliver initial tree, mark traversed, and hold an external COM provider ref.
    let held = handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, crate::time::now());
    assert!(held.is_some());
    let full = link.service(&mut rt, "App").expect("initial tree");
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, crate::time::now()));
    let t0 = crate::time::now();
    {
        let mut s = shared.state.lock().unwrap();
        s.adapter.mark_tree_traversed_for_test();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now: t0, traversed: true });
    }

    // At +10 s with SPI_GETSCREENREADER=false and clients_listening=true: re-arms remaining <= 5 s.
    let t_10s = t0 + IDLE_DEACTIVATE_GRACE;
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_10s, |a| a.try_deactivate_idle_at(t_10s, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    let due = shared.state.lock().unwrap().idle_probe.deadline().expect("re-armed dormancy deadline");
    assert!(due > t_10s && due <= t0 + DORMANT_QUERY_SILENCE + Duration::from_millis(50));

    // At +15 s with SPI_GETSCREENREADER=true: NEVER enters Dormant (live push preserved).
    let t_15s = t0 + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_15s, |a| a.try_deactivate_idle_at(t_15s, IDLE_DEACTIVATE_GRACE, true), || true, &sample, drop,
    ));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), None);

    // Re-arm and verify IN_UIA_RAISE guard does not renew query recency.
    {
        let mut s = shared.state.lock().unwrap();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_15s, remaining: Duration::ZERO });
    }
    let elapsed_before = shared.state.lock().unwrap().adapter.last_uia_query_elapsed_at(t_15s);
    rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
        assert!(!shared.state.lock().unwrap().adapter.note_uia_query_for_test());
    });
    assert_eq!(shared.state.lock().unwrap().adapter.last_uia_query_elapsed_at(t_15s), elapsed_before);

    // At +15 s with SPI_GETSCREENREADER=false, clients_listening=true, AND held COM ref: enters Dormant.
    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_15s, |a| a.try_deactivate_idle_at(t_15s, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);
    {
        let s = shared.state.lock().unwrap();
        assert!(s.adapter.is_active() && s.adapter.is_dormant());
        assert_eq!(s.idle_probe, IdleProbe::Dormant);
        assert_eq!(s.idle_probe.deadline(), None);
        assert!(s.adapter.cached_platform_node_count() >= 1);
    }
    assert!(link.service(&mut rt, "App").is_none());
    assert!(rt.core().host.a11y_slot().is_none(), "Dormant must let RuntimeCore drop its A11yTree");

    // Re-entrant query and WM_GETOBJECT inside IN_UIA_RAISE must stay Dormant.
    rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
        assert!(!shared.state.lock().unwrap().adapter.note_uia_query_for_test());
        drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_15s));
    });
    assert!(shared.state.lock().unwrap().adapter.is_dormant());
    assert_eq!(shared.state.lock().unwrap().idle_probe, IdleProbe::Dormant);
    assert!(link.service(&mut rt, "App").is_none());

    // External COM query wakes atomically once and requests a fresh full tree.
    assert!(shared.state.lock().unwrap().adapter.note_uia_query_for_test());
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    assert!(!shared.state.lock().unwrap().adapter.note_uia_query_for_test());
    let refreshed = link.service(&mut rt, "App").expect("fresh full tree after dormant wake");
    assert!(refreshed.tree.is_some());
    assert!(rt.core().host.a11y_slot().is_some());
    update_with(&shared, hwnd, refreshed, &sample, &mut ignore);
    let t_woke = crate::time::now();
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_woke, |a| a.try_deactivate_idle_at(t_woke, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), Some(t_woke + DORMANT_QUERY_SILENCE));

    // Re-enter Dormant; WM_THEMECHANGED and WM_SETTINGCHANGE(false) keep Dormant, while
    // WM_SETTINGCHANGE(true) (SPI_GETSCREENREADER flipped on) wakes cleanly.
    let t_sleep2 = t_woke + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_sleep2, |a| a.try_deactivate_idle_at(t_sleep2, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(shared.state.lock().unwrap().adapter.is_dormant());
    assert!(link.service(&mut rt, "App").is_none());
    assert!(!handle_settings_change_with(&shared, WM_THEMECHANGED, t_sleep2, || true));
    assert!(!handle_settings_change_with(&shared, WM_SETTINGCHANGE, t_sleep2, || false));
    assert!(shared.state.lock().unwrap().adapter.is_dormant());
    assert!(handle_settings_change_with(&shared, WM_SETTINGCHANGE, t_sleep2, || true));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), None);
    let sr_tree = link.service(&mut rt, "App").expect("fresh full tree after screen reader enabled");
    assert!(sr_tree.tree.is_some());

    // Re-enter Dormant and verify external WM_GETOBJECT wakes Dormant and re-arms IdleProbe.
    update_with(&shared, hwnd, sr_tree, &sample, &mut ignore);
    let t_sr = crate::time::now();
    let t_sleep3 = t_sr + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    {
        let mut s = shared.state.lock().unwrap();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_sleep3, remaining: Duration::ZERO });
    }
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_sleep3, |a| a.try_deactivate_idle_at(t_sleep3, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(shared.state.lock().unwrap().adapter.is_dormant());
    drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_sleep3));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), Some(t_sleep3 + IDLE_DEACTIVATE_GRACE));
    assert!(link.service(&mut rt, "App").is_some());

    // Source-level wiring check: Context::upgrade stamps query, QueuedEvents::raise_with guards
    // raise, and ProviderOptions / GetEmbeddedFragmentRoots / ITextRangeProvider::Clone invoke it.
    let ctx_rs = include_str!("../../../rune-a11y/src/windows/context.rs").replace("\r\n", "\n");
    let adp_rs = include_str!("../../../rune-a11y/src/windows/adapter.rs").replace("\r\n", "\n");
    let node_rs = include_str!("../../../rune-a11y/src/windows/node.rs").replace("\r\n", "\n");
    let text_rs = include_str!("../../../rune-a11y/src/windows/text.rs").replace("\r\n", "\n");
    assert!(ctx_rs.contains("strong.note_uia_query();"));
    assert!(adp_rs.contains("let _guard = UiaRaiseGuard::enter();"));
    assert!(adp_rs.contains("if !in_uia_raise() && !context.is_dormant()"));
    assert!(node_rs.contains("(*base_from_slot::<PlatformNodeCom, 0>(this)).inner.upgrade_context().ok();"));
    assert!(node_rs.contains("(*base_from_slot::<PlatformNodeCom, 1>(this)).inner.upgrade_context().ok();"));
    assert!(text_rs.contains("me.upgrade_context().ok();"));
    drop(held);
}

#[test]
fn dormant_wake_action_revalidates_and_dispatches_after_fresh_snapshot() {
    struct State {
        clicks: Arc<AtomicUsize>,
        show_btn: bool,
    }
    struct SilentCommit<'a>(&'a SharedState);
    impl crate::a11y::tree::TreeCommitTarget for SilentCommit<'_> {
        fn commit_full(
            &mut self,
            shared_tree: &mut rune_a11y::SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
            apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
        ) {
            drop(self.0.state.lock().unwrap().adapter.commit_shared_full(shared_tree, apply_reset, apply_diff));
        }
        fn commit_delta(
            &mut self,
            shared_tree: &mut rune_a11y::SharedA11yTree,
            apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
        ) {
            drop(self.0.state.lock().unwrap().adapter.commit_shared_delta(shared_tree, apply));
        }
    }

    let hwnd: isize = 0x5064;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut link = AccessibilityLink::with_wake(Arc::new(move || { wakes_cb.fetch_add(1, Ordering::SeqCst); }));
    let shared = SharedState::new(hwnd, sample(hwnd), Activation(link.shared.clone()), Actions(link.shared.clone()));
    let clicks = Arc::new(AtomicUsize::new(0));
    let mut rt = crate::Runtime::new(
        State { clicks: Arc::clone(&clicks), show_btn: true },
        |s, _| {
            let mut root = crate::col().size(200.0, 80.0);
            if s.show_btn {
                root = root.child(
                    crate::row().key("go").role("button").focusable(true).size(80.0, 24.0)
                        .on_press(|s: &mut State| { s.clicks.fetch_add(1, Ordering::SeqCst); })
                        .child(crate::text("Go")),
                );
            }
            root
        },
        (200.0, 80.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let held = handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, crate::time::now());
    assert!(held.is_some());
    let full = link.service(&mut rt, "App").expect("initial tree");
    let btn_id = full.nodes.iter().find(|(_, n)| n.role() == Role::Button).expect("button node").0;
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    shared.state.lock().unwrap().adapter.mark_tree_traversed_for_test();

    // Re-entrant WM_GETOBJECT while Active inside IN_UIA_RAISE must not re-arm IdleProbe.
    let t_active = crate::time::now();
    {
        let mut s = shared.state.lock().unwrap();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now: t_active, traversed: true });
    }
    rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
        drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_active + Duration::from_secs(9)));
    });
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), Some(t_active + IDLE_DEACTIVATE_GRACE));

    let enter_dormant = |shared: &SharedState, link: &mut AccessibilityLink, rt: &mut crate::Runtime<State>| {
        let t_sleep = crate::time::now() + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
        {
            let mut s = shared.state.lock().unwrap();
            let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_sleep, remaining: Duration::ZERO });
        }
        assert!(try_deactivate_idle_or_dormant_with(
            shared, hwnd, t_sleep, |a| a.try_deactivate_idle_at(t_sleep, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
        ));
        assert!(link.service(rt, "App").is_none());
        assert!(rt.core().host.a11y_slot().is_none());
        assert!(link.published_revision().is_none());
        t_sleep
    };
    let click = ActionRequest { action: Action::Click, target_tree: TreeId::ROOT, target_node: btn_id, data: None };

    // 1. Action invoked directly while Dormant wakes and executes after fresh full snapshot.
    let t_sleep = enter_dormant(&shared, &mut link, &mut rt);
    {
        let _busy = shared.state.lock().unwrap();
        let wakes_before = wakes.load(Ordering::SeqCst);
        assert!(!handle_settings_change_with(&shared, WM_SETTINGCHANGE, t_sleep, || true));
        assert!(shared.screen_reader_recheck.load(Ordering::Acquire));
        assert!(wakes.load(Ordering::SeqCst) > wakes_before, "WM_SETTINGCHANGE borrow failure must wake host");
        shared.screen_reader_recheck.store(false, Ordering::Release);
    }
    assert!(shared.state.lock().unwrap().adapter.submit_action_for_test(click.clone()));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    let refreshed = link.service(&mut rt, "App").expect("fresh full tree after wake");
    assert!(refreshed.tree.is_some());
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
    update_with(&shared, hwnd, refreshed, &sample, &mut ignore);
    assert!(link.receive_core(rt.core_mut(), "App"), "post-wake action must pass revision fence");
    rt.frame(0.0);
    assert_eq!(clicks.load(Ordering::SeqCst), 1);

    // 2. Query wakes first, then action arrives before commit_shared_full publishes.
    enter_dormant(&shared, &mut link, &mut rt);
    assert!(shared.state.lock().unwrap().adapter.note_uia_query_for_test());
    assert!(shared.state.lock().unwrap().adapter.submit_action_for_test(click.clone()));
    assert!(!link.receive_core(rt.core_mut(), "App"));
    let mut target = SilentCommit(&shared);
    assert!(link.sync_in_place(rt.core_mut(), &mut target));
    assert!(link.receive_core(rt.core_mut(), "App"), "pre-snapshot action must dispatch after commit_shared_full");
    rt.frame(0.0);
    assert_eq!(clicks.load(Ordering::SeqCst), 2);

    // 3. Unmounted button while Dormant drops the buffered action on revalidation.
    enter_dormant(&shared, &mut link, &mut rt);
    rt.update(|s, _| s.show_btn = false);
    rt.frame(0.0);
    assert!(shared.state.lock().unwrap().adapter.submit_action_for_test(click));
    let refreshed = link.service(&mut rt, "App").expect("fresh tree without button");
    update_with(&shared, hwnd, refreshed, &sample, &mut ignore);
    assert!(!link.receive_core(rt.core_mut(), "App"));
    assert_eq!(clicks.load(Ordering::SeqCst), 2);
    drop(held);
}

#[test]
fn windows_lazy_text_pattern_wake_expands_static_runs_and_resets_on_dormant() {
    use rune_win32::Win32::UI::Accessibility::UIA_TextPatternId;

    struct State {
        edit: crate::TextEdit,
    }

    let hwnd: isize = 0x5065;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut link = AccessibilityLink::with_wake(Arc::new(move || { wakes_cb.fetch_add(1, Ordering::SeqCst); }));
    let shared = SharedState::new(hwnd, sample(hwnd), Activation(link.shared.clone()), Actions(link.shared.clone()));
    let mut edit = crate::TextEdit::new("Draft");
    edit.focused = true;
    edit.set_caret(3);
    let mut rt = crate::Runtime::new(
        State { edit },
        |s, _| {
            crate::col()
                .key("root")
                .size(600.0, 300.0)
                .child(crate::text("Hello selectable").key("static").selectable(true).size(300.0, 30.0))
                .child(crate::text("Plain").key("plain").size(300.0, 30.0))
                .child(
                    crate::text_input(&s.edit, crate::tok::type_::BODY)
                        .key("input")
                        .label("Prompt")
                        .w(300.0)
                        .on_edit(|s: &mut State| &mut s.edit),
                )
        },
        (600.0, 300.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("input", true));
    let sync_expand = |rt: &mut crate::Runtime<State>| {
        let expand = rt.system_screen_reader() || shared.is_text_pattern_requested();
        rt.set_a11y_expand_static_text_runs(expand);
    };
    sync_expand(&mut rt);
    assert!(!rt.a11y_expand_static_text_runs());

    let held = handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, crate::time::now());
    assert!(held.is_some());
    assert!(!shared.is_text_pattern_requested(), "WM_GETOBJECT alone must not wake static TextRuns");
    let full = link.service(&mut rt, "App").expect("initial collapsed tree");
    let (static_id, static_node) = full.nodes.iter().find(|(_, n)| n.author_id() == Some("static")).expect("static");
    let (plain_id, plain_node) = full.nodes.iter().find(|(_, n)| n.author_id() == Some("plain")).expect("plain");
    let (input_id, input_node) = full.nodes.iter().find(|(_, n)| n.author_id() == Some("input")).expect("input");
    let (static_id, plain_id, input_id) = (*static_id, *plain_id, *input_id);
    assert!(static_node.is_text_runs_suppressed() && static_node.children().is_empty());
    assert!(!plain_node.is_text_runs_suppressed() && !input_node.is_text_runs_suppressed());
    assert!(!input_node.children().is_empty());
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);

    // Non-selectable label and editable input do not trigger expansion.
    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(!shared.state.lock().unwrap().adapter.query_pattern_for_test(plain_id, UIA_TextPatternId));
    assert!(shared.state.lock().unwrap().adapter.query_pattern_for_test(input_id, UIA_TextPatternId));
    assert!(!shared.is_text_pattern_requested());
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before);

    // Querying TextPattern on the suppressed selectable label wakes once without full rebuild.
    assert!(!shared.state.lock().unwrap().adapter.query_pattern_for_test(static_id, UIA_TextPatternId));
    assert!(shared.is_text_pattern_requested());
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 1);
    sync_expand(&mut rt);
    assert!(rt.a11y_expand_static_text_runs() && rt.core().a11y_urgent());
    let delta = link.service(&mut rt, "App").expect("incremental TextRun expansion");
    assert!(delta.tree.is_none());
    assert!(delta.nodes.iter().any(|(_, n)| n.role() == Role::TextRun));
    let (_, expanded_static) = delta.nodes.iter().find(|(id, _)| *id == static_id).expect("updated static");
    assert!(!expanded_static.is_text_runs_suppressed() && !expanded_static.children().is_empty());
    update_with(&shared, hwnd, delta, &sample, &mut ignore);
    assert!(shared.state.lock().unwrap().adapter.query_pattern_for_test(static_id, UIA_TextPatternId));
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 1);

    // Dormancy resets the latch so a subsequent bare WM_GETOBJECT stays collapsed.
    let t_sleep = crate::time::now() + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    {
        let mut s = shared.state.lock().unwrap();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_sleep, remaining: Duration::ZERO });
    }
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_sleep, |a| a.try_deactivate_idle_at(t_sleep, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(!shared.is_text_pattern_requested());
    assert!(link.service(&mut rt, "App").is_none());

    drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_sleep));
    assert!(!shared.state.lock().unwrap().adapter.is_dormant());
    assert!(!shared.is_text_pattern_requested());
    sync_expand(&mut rt);
    assert!(!rt.a11y_expand_static_text_runs());
    let woke_tree = link.service(&mut rt, "App").expect("fresh full tree after bare WM_GETOBJECT");
    assert!(woke_tree.tree.is_some());
    let (_, static_after) = woke_tree.nodes.iter().find(|(_, n)| n.author_id() == Some("static")).expect("static");
    assert!(static_after.is_text_runs_suppressed() && static_after.children().is_empty());
    drop(held);
}