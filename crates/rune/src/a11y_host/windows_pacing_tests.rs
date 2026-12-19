//! Windows UIA root WinEvent debouncing and `supports_text_ranges()` bounds-only update tests
//! (`anomalyco/opencode-rune#3653`).

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_a11y::{
    Affine, Node, NodeId, Rect, Role, TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate,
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
        let mut s = shared.state.borrow_mut();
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
    let count_init = shared.state.borrow().adapter.cached_platform_node_count();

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
        shared.state.borrow().adapter.cached_platform_node_count(),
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
    let count_after_sel = shared.state.borrow().adapter.cached_platform_node_count();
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
    let count_after_text = shared.state.borrow().adapter.cached_platform_node_count();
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
        shared.state.borrow().adapter.cached_platform_node_count() > count_after_text,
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
        let mut s = shared.state.borrow_mut();
        s.adapter.mark_tree_traversed_for_test();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now: t0, traversed: true });
    }

    // At +10 s with SPI_GETSCREENREADER=false and clients_listening=true: re-arms remaining <= 5 s.
    let t_10s = t0 + IDLE_DEACTIVATE_GRACE;
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_10s, |a| a.try_deactivate_idle_at(t_10s, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(!shared.state.borrow().adapter.is_dormant());
    let due = shared.state.borrow().idle_probe.deadline().expect("re-armed dormancy deadline");
    assert!(due > t_10s && due <= t0 + DORMANT_QUERY_SILENCE + Duration::from_millis(50));

    // At +15 s with SPI_GETSCREENREADER=true: NEVER enters Dormant (live push preserved).
    let t_15s = t0 + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_15s, |a| a.try_deactivate_idle_at(t_15s, IDLE_DEACTIVATE_GRACE, true), || true, &sample, drop,
    ));
    assert!(!shared.state.borrow().adapter.is_dormant());
    assert_eq!(shared.state.borrow().idle_probe.deadline(), None);

    // Re-arm and verify IN_UIA_RAISE guard does not renew query recency.
    {
        let mut s = shared.state.borrow_mut();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_15s, remaining: Duration::ZERO });
    }
    let elapsed_before = shared.state.borrow().adapter.last_uia_query_elapsed_at(t_15s);
    rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
        assert!(!shared.state.borrow().adapter.note_uia_query_for_test());
    });
    assert_eq!(shared.state.borrow().adapter.last_uia_query_elapsed_at(t_15s), elapsed_before);

    // At +15 s with SPI_GETSCREENREADER=false, clients_listening=true, AND held COM ref: enters Dormant.
    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_15s, |a| a.try_deactivate_idle_at(t_15s, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);
    {
        let s = shared.state.borrow();
        assert!(s.adapter.is_active() && s.adapter.is_dormant());
        assert_eq!(s.idle_probe, IdleProbe::Dormant);
        assert_eq!(s.idle_probe.deadline(), None);
        assert!(s.adapter.cached_platform_node_count() >= 1);
    }
    assert!(link.service(&mut rt, "App").is_none());
    assert!(rt.core().host.a11y_slot().is_none(), "Dormant must let RuntimeCore drop its A11yTree");

    // Re-entrant query and WM_GETOBJECT inside IN_UIA_RAISE must stay Dormant.
    rune_a11y::windows::Adapter::with_uia_raise_guard(|| {
        assert!(!shared.state.borrow().adapter.note_uia_query_for_test());
        drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_15s));
    });
    assert!(shared.state.borrow().adapter.is_dormant());
    assert_eq!(shared.state.borrow().idle_probe, IdleProbe::Dormant);
    assert!(link.service(&mut rt, "App").is_none());

    // External COM query wakes atomically once and requests a fresh full tree.
    assert!(shared.state.borrow().adapter.note_uia_query_for_test());
    assert!(!shared.state.borrow().adapter.is_dormant());
    assert!(!shared.state.borrow().adapter.note_uia_query_for_test());
    let refreshed = link.service(&mut rt, "App").expect("fresh full tree after dormant wake");
    assert!(refreshed.tree.is_some());
    assert!(rt.core().host.a11y_slot().is_some());
    update_with(&shared, hwnd, refreshed, &sample, &mut ignore);
    let t_woke = crate::time::now();
    assert!(!try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_woke, |a| a.try_deactivate_idle_at(t_woke, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert_eq!(shared.state.borrow().idle_probe.deadline(), Some(t_woke + DORMANT_QUERY_SILENCE));

    // Re-enter Dormant; WM_THEMECHANGED and WM_SETTINGCHANGE(false) keep Dormant, while
    // WM_SETTINGCHANGE(true) (SPI_GETSCREENREADER flipped on) wakes cleanly.
    let t_sleep2 = t_woke + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_sleep2, |a| a.try_deactivate_idle_at(t_sleep2, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(shared.state.borrow().adapter.is_dormant());
    assert!(link.service(&mut rt, "App").is_none());
    assert!(!handle_settings_change_with(&shared, WM_THEMECHANGED, t_sleep2, || true));
    assert!(!handle_settings_change_with(&shared, WM_SETTINGCHANGE, t_sleep2, || false));
    assert!(shared.state.borrow().adapter.is_dormant());
    assert!(handle_settings_change_with(&shared, WM_SETTINGCHANGE, t_sleep2, || true));
    assert!(!shared.state.borrow().adapter.is_dormant());
    assert_eq!(shared.state.borrow().idle_probe.deadline(), None);
    let sr_tree = link.service(&mut rt, "App").expect("fresh full tree after screen reader enabled");
    assert!(sr_tree.tree.is_some());

    // Re-enter Dormant and verify external WM_GETOBJECT wakes Dormant and re-arms IdleProbe.
    update_with(&shared, hwnd, sr_tree, &sample, &mut ignore);
    let t_sr = crate::time::now();
    let t_sleep3 = t_sr + DORMANT_QUERY_SILENCE + Duration::from_millis(50);
    {
        let mut s = shared.state.borrow_mut();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::RenewDormancy { now: t_sleep3, remaining: Duration::ZERO });
    }
    assert!(try_deactivate_idle_or_dormant_with(
        &shared, hwnd, t_sleep3, |a| a.try_deactivate_idle_at(t_sleep3, IDLE_DEACTIVATE_GRACE, true), || false, &sample, drop,
    ));
    assert!(shared.state.borrow().adapter.is_dormant());
    drop(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t_sleep3));
    assert!(!shared.state.borrow().adapter.is_dormant());
    assert_eq!(shared.state.borrow().idle_probe.deadline(), Some(t_sleep3 + IDLE_DEACTIVATE_GRACE));
    assert!(link.service(&mut rt, "App").is_some());

    // Source-level wiring check: Context::upgrade stamps query, QueuedEvents::raise_with guards raise.
    let ctx_rs = include_str!("../../../rune-a11y/src/windows/context.rs").replace("\r\n", "\n");
    let adp_rs = include_str!("../../../rune-a11y/src/windows/adapter.rs").replace("\r\n", "\n");
    assert!(ctx_rs.contains("strong.note_uia_query();"));
    assert!(adp_rs.contains("let _guard = UiaRaiseGuard::enter();"));
    drop(held);
}