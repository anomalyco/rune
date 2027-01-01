//! Unit tests verifying `PopupHost` exposes mapped popup runtimes to accessibility adapters,
//! forwards focus and bounds, executes incoming accessibility actions, schedules deferred sync
//! deadlines, and detaches adapters strictly before native surface destruction (#13726).

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_a11y::{Action, NodeId, Role, TreeId, TreeUpdate};

use crate::a11y::{AccessibilityLink, ActionRequest};
use crate::popup::host::a11y::MockPopupA11y;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::{Cx, El, Env, Runtime, Tx, Waker, el, text};

use super::*;

#[derive(Default)]
struct A11yLog {
    attached: Vec<PopupId>,
    dropped_before_destroy: Vec<(PopupId, bool)>,
    focus: Vec<(PopupId, bool)>,
    bounds: Vec<(PopupId, [f64; 4])>,
    updates: Vec<(PopupId, TreeUpdate)>,
    pending_actions: Vec<(PopupId, ActionRequest)>,
    deadline: Option<Instant>,
    activate_on_attach: bool,
}

struct RecordingA11y {
    id: PopupId,
    link: AccessibilityLink,
    log: Rc<RefCell<A11yLog>>,
    backend_shared: Rc<RefCell<MockShared>>,
}

impl MockPopupA11y for RecordingA11y {
    fn focus(&mut self, focused: bool) {
        self.log.borrow_mut().focus.push((self.id, focused));
    }

    fn bounds(&mut self, _outer: [f64; 4], inner: [f64; 4]) {
        self.log.borrow_mut().bounds.push((self.id, inner));
    }

    fn receive_core(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
        let actions: Vec<ActionRequest> = {
            let mut log = self.log.borrow_mut();
            let mut out = Vec::new();
            let mut i = 0;
            while i < log.pending_actions.len() {
                if log.pending_actions[i].0 == self.id {
                    out.push(log.pending_actions.remove(i).1);
                } else {
                    i += 1;
                }
            }
            out
        };
        for req in actions {
            self.link.queue_action(req);
        }
        self.link.receive_core(rt, name)
    }

    fn sync_core(&mut self, rt: &mut RuntimeCore) {
        if let Some(update) = self.link.update(rt) {
            self.log.borrow_mut().updates.push((self.id, update));
        }
    }

    fn sync_deadline(&self) -> Option<Instant> {
        self.log.borrow().deadline
    }
}

impl Drop for RecordingA11y {
    fn drop(&mut self) {
        let already_destroyed = self
            .backend_shared
            .borrow()
            .ops
            .iter()
            .any(|op| matches!(op, MockOp::Destroy(did) if *did == self.id));
        self.log
            .borrow_mut()
            .dropped_before_destroy
            .push((self.id, !already_destroyed));
    }
}

fn install_recording_a11y(
    host: &mut PopupHost,
    shared: &Rc<RefCell<MockShared>>,
    activate_on_attach: bool,
) -> Rc<RefCell<A11yLog>> {
    let log = Rc::new(RefCell::new(A11yLog {
        activate_on_attach,
        ..A11yLog::default()
    }));
    let log_cb = Rc::clone(&log);
    let shared_cb = Rc::clone(shared);
    host.set_a11y_factory_for_test(move |id: PopupId, wake: Waker| {
        let activate = {
            let mut l = log_cb.borrow_mut();
            l.attached.push(id);
            l.activate_on_attach
        };
        let link = AccessibilityLink::with_wake(wake);
        if activate {
            link.activate();
        }
        Some(Box::new(RecordingA11y {
            id,
            link,
            log: Rc::clone(&log_cb),
            backend_shared: Rc::clone(&shared_cb),
        }))
    });
    log
}

fn find_node(
    updates: &[(PopupId, TreeUpdate)],
    id: PopupId,
    role: Role,
    label: &str,
) -> Option<NodeId> {
    updates
        .iter()
        .rev()
        .filter(|(pid, _)| *pid == id)
        .find_map(|(_, update)| {
            update.nodes.iter().find_map(|(nid, node)| {
                if node.role() != role {
                    return None;
                }
                let direct = node.label() == Some(label);
                let from_child_label = node.children().iter().any(|cid| {
                    update.nodes.iter().any(|(other_id, child)| {
                        other_id == cid
                            && child.role() == Role::Label
                            && child.value() == Some(label)
                    })
                });
                (direct || from_child_label).then_some(*nid)
            })
        })
}

fn has_role(updates: &[(PopupId, TreeUpdate)], id: PopupId, role: Role) -> bool {
    updates
        .iter()
        .filter(|(pid, _)| *pid == id)
        .any(|(_, update)| update.nodes.iter().any(|(_, node)| node.role() == role))
}

#[test]
fn popup_a11y_exposes_menu_forwards_focus_runs_action_and_detaches_before_destroy() {
    struct State {
        cuts: Rc<Cell<u32>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .role("menu")
            .child(
                el().key("Cut")
                    .role("menuitem")
                    .absolute(10.0, 10.0)
                    .size(120.0, 30.0)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.cuts.set(s.cuts.get() + 1);
                        tx.close_window();
                    })
                    .child(text("Cut")),
            )
    }

    let (mut host, shared) = host_with_mock();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    host.set_clipboard_waker_for_test(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    let log = install_recording_a11y(&mut host, &shared, true);

    let cuts = Rc::new(Cell::new(0));
    let cuts_init = Rc::clone(&cuts);
    let rect = PopupAnchorRect::new(20.0, 70.0, 200.0, 100.0);
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0)));
    let id = host
        .open_stateful(&spec, move |_| State { cuts: cuts_init }, view)
        .into_handle()
        .expect("native popup")
        .id();

    // Not attached until the popup commits its first mapped frame.
    let _ = host.poll_events();
    assert!(log.borrow().attached.is_empty());

    map_popup(&mut host, &shared, id, rect, 1);
    assert_eq!(log.borrow().attached, vec![id]);
    assert!(wakes.load(Ordering::SeqCst) >= 1, "activation must wake parent host");
    assert_eq!(log.borrow().focus, vec![(id, false)]);
    assert_eq!(log.borrow().bounds, vec![(id, [20.0, 70.0, 200.0, 100.0])]);
    assert!(has_role(&log.borrow().updates, id, Role::Menu));
    let cut_node = find_node(&log.borrow().updates, id, Role::MenuItem, "Cut")
        .expect("menuitem 'Cut' must be published in popup accessibility tree");

    // Focus transitions are forwarded and deduplicated across idle polls.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus { id, focused: true });
    let _ = host.poll_events();
    let _ = host.poll_events();
    assert_eq!(log.borrow().focus, vec![(id, false), (id, true)]);
    assert_eq!(log.borrow().attached.len(), 1, "adapter attaches only once");

    // Triggering an accessibility Click action invokes the menuitem's on_press and closes cleanly.
    log.borrow_mut().pending_actions.push((
        id,
        ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: cut_node,
            data: None,
        },
    ));
    let notes = host.poll_events();
    assert_eq!(cuts.get(), 1, "a11y Click must run popup menuitem handler");
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, PopupNotification::Dismissed { id: did, .. } if *did == id)),
        "tx.close_window inside a11y action must dismiss the popup"
    );
    assert_eq!(
        log.borrow().dropped_before_destroy,
        vec![(id, true)],
        "a11y adapter must drop strictly before backend destroy"
    );
}

#[test]
fn popup_a11y_scales_nested_bounds_reattaches_on_runtime_replace_and_schedules_deadline() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    host.set_scale_factor(2.0);
    let log = install_recording_a11y(&mut host, &shared, true);

    let parent_rect = PopupAnchorRect::new(10.0, 20.0, 100.0, 80.0);
    let parent_spec = PopupSpec::new(PopupPlacement::at_point(10.0, 20.0, (100.0, 80.0)));
    let parent_id = host
        .open_stateful(&parent_spec, |_| (), |_, _| el().role("menu"))
        .into_handle()
        .expect("parent popup")
        .id();
    map_popup(&mut host, &shared, parent_id, parent_rect, 1);

    let child_rect = PopupAnchorRect::new(50.0, 15.0, 60.0, 40.0);
    let child_spec = PopupSpec::new(PopupPlacement::at_point(50.0, 15.0, (60.0, 40.0)))
        .parent(PopupParent::Popup(parent_id));
    let child_id = host
        .open_with(&child_spec, |_, _| el().role("menu"))
        .into_handle()
        .expect("child popup")
        .id();
    map_popup(&mut host, &shared, child_id, child_rect, 2);

    assert_eq!(
        log.borrow().bounds,
        vec![
            (parent_id, [20.0, 40.0, 200.0, 160.0]),
            (child_id, [120.0, 70.0, 120.0, 80.0]),
        ]
    );

    // Deferred a11y sync deadline folds into schedule_retry_wake.
    log.borrow_mut().deadline = Some(clock.get() + Duration::from_millis(50));
    let mut parent_rt = Runtime::new((), |_, _| el(), (100.0, 100.0), Env::new(true, 1.0));
    parent_rt.frame(0.0);
    let mut scheduled = None;
    parent_rt.update(|_, tx| {
        scheduled = host.schedule_retry_wake(tx);
    });
    let due = scheduled.expect("a11y sync deadline should schedule a wake");
    assert!((due - 0.05).abs() < 1e-3, "unexpected wake deadline: {due}");

    // Replacing a stateful popup's runtime via set_content drops the old adapter and attaches a
    // fresh one for the new runtime.
    assert!(host.set_content(parent_id, el().role("dialog").child(text("Replaced"))));
    let _ = host.poll_events();
    assert_eq!(
        log.borrow()
            .attached
            .iter()
            .filter(|&&pid| pid == parent_id)
            .count(),
        2
    );
    assert!(has_role(&log.borrow().updates, parent_id, Role::Dialog));
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[test]
fn macos_popup_view_class_registers_public_nsaccessibility_methods() {
    use rune_objc::{BOOL, from_objc_bool, msg_send, sel};

    let cls = crate::popup::macos::panel::classes::popup_view_class();
    for selector in [
        sel!(isAccessibilityElement),
        sel!(accessibilityChildren),
        sel!(accessibilityFocusedUIElement),
        sel!(accessibilityHitTest:),
    ] {
        // SAFETY: `cls` is a registered Objective-C `NSView` subclass; `instancesRespondToSelector:`
        // is a read-only `NSObject` class query.
        let ok: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: selector] };
        assert!(from_objc_bool(ok), "RunePopupView must respond to {selector:?}");
    }
}

#[test]
fn shared_popup_a11y_tracks_logical_focus_without_grab_and_parent_activation() {
    use crate::{App, AppSpec};
    use super::super::PopupGrabPolicy;

    struct State {
        host: PopupHost,
        popup: Option<PopupId>,
        second: Option<PopupId>,
    }

    fn btn(key: &'static str, x: f32, y: f32, on_press: fn(&mut State, &mut Tx)) -> El {
        el().key(key)
            .role("button")
            .label(key)
            .absolute(x, y)
            .size(90.0, 28.0)
            .focusable(true)
            .child(text(key))
            .on_press(on_press)
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("in-popup")
                    .role("button")
                    .label("in-popup")
                    .absolute(10.0, 10.0)
                    .size(80.0, 24.0)
                    .focusable(true),
            )
            .child(btn("to-parent", 10.0, 40.0, |_, tx| tx.focus("win-btn", true)))
            .child(btn("to-second", 10.0, 72.0, |_, tx| tx.focus("in-second", true)))
    }

    fn second_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("in-second")
                .role("button")
                .label("in-second")
                .absolute(10.0, 10.0)
                .size(80.0, 24.0)
                .focusable(true),
        )
    }

    fn window_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(btn("open", 10.0, 10.0, |s, _| {
                let spec = PopupSpec::new(PopupPlacement::at_point(140.0, 10.0, (120.0, 110.0)))
                    .grab(PopupGrabPolicy::None)
                    .dismiss_on_outside_click(false);
                if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
                    s.popup = Some(h.id());
                }
            }))
            .child(btn("open-second", 10.0, 44.0, |s, _| {
                let spec = PopupSpec::new(PopupPlacement::at_point(270.0, 10.0, (120.0, 60.0)))
                    .grab(PopupGrabPolicy::None)
                    .dismiss_on_outside_click(false);
                if let PopupOutcome::Native(h) = s.host.open_shared(&spec, second_view) {
                    s.second = Some(h.id());
                }
            }))
            .child(btn("focus-popup", 10.0, 78.0, |_, tx| tx.focus("in-popup", true)))
            .child(btn("win-btn", 10.0, 112.0, |_, _| {}))
    }

    let app = App::new(AppSpec::new(
        "shared-a11y",
        (420.0, 200.0),
        || State { host: PopupHost::default(), popup: None, second: None },
        window_view,
    ))
    .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((420.0, 200.0), Env::default());
    let dummy_shared = Rc::new(RefCell::new(MockShared::default()));
    let log = install_recording_a11y(&mut rt.state.host, &dummy_shared, true);

    rt.window_focus(true);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    rt.click("open");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let id = rt.state.popup.expect("shared popup");
    assert_eq!(log.borrow().focus, vec![(id, false)]);
    assert!(!rt.core().shared_popup_owns_focus());

    // Moving logical focus into the ungrabbed shared popup marks its a11y adapter focused and
    // publishes `in-popup` as the popup tree's focused node.
    rt.click("focus-popup");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(log.borrow().focus, vec![(id, false), (id, true)]);
    assert!(rt.core().shared_popup_owns_focus());
    let in_popup_id = find_node(&log.borrow().updates, id, Role::Button, "in-popup")
        .expect("in-popup button in popup a11y tree");
    let latest_focus = log
        .borrow()
        .updates
        .iter()
        .rev()
        .find(|(pid, _)| *pid == id)
        .map(|(_, u)| u.focus);
    assert_eq!(latest_focus, Some(in_popup_id));

    // Deactivating the parent window clears the ungrabbed popup's a11y focus; refocusing restores it.
    rt.window_focus(false);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(log.borrow().focus.last().copied(), Some((id, false)));
    rt.window_focus(true);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(log.borrow().focus.last().copied(), Some((id, true)));

    // Moving logical focus to a sibling shared popup moves a11y focus from the first to the second.
    rt.click("open-second");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let second = rt.state.second.expect("second popup");
    rt.state.host.simulate_click_key(id, "to-second").expect("click to-second");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let last_for = |pid: PopupId| {
        log.borrow()
            .focus
            .iter()
            .rev()
            .find(|(p, _)| *p == pid)
            .map(|(_, f)| *f)
    };
    assert_eq!(last_for(id), Some(false));
    assert_eq!(last_for(second), Some(true));
    assert!(rt.core().shared_popup_owns_focus());

    // Returning focus to the parent window clears popup a11y focus and releases parent suppression.
    rt.state.host.simulate_click_key(id, "to-parent").expect("click to-parent");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(last_for(id), Some(false));
    assert_eq!(last_for(second), Some(false));
    assert!(!rt.core().shared_popup_owns_focus());
}

#[test]
fn shared_modal_popup_a11y_focus_tracks_single_owner() {
    use crate::{App, AppSpec};
    use super::super::PopupGrabPolicy;

    #[derive(Default)]
    struct State {
        host: PopupHost,
        first: Option<PopupId>,
        second: Option<PopupId>,
    }

    fn btn(key: &'static str, y: f32) -> El {
        el().key(key)
            .role("button")
            .label(key)
            .absolute(10.0, y)
            .size(80.0, 24.0)
            .focusable(true)
            .child(text(key))
    }

    fn first_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("modal-panel")
            .w_full()
            .h_full()
            .modal(false, |_: &mut State| {})
            .child(btn("a", 8.0))
            .child(btn("b", 40.0))
    }

    fn second_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(btn("c", 8.0))
    }

    fn window_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(btn("win-btn", 10.0))
    }

    let app = App::new(AppSpec::new("shared-modal-a11y", (420.0, 200.0), State::default, window_view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((420.0, 200.0), Env::default());
    let dummy_shared = Rc::new(RefCell::new(MockShared::default()));
    let log = install_recording_a11y(&mut rt.state.host, &dummy_shared, true);

    rt.window_focus(true);
    rt.update(|s, _| {
        let spec = |x| {
            PopupSpec::new(PopupPlacement::at_point(x, 10.0, (120.0, 80.0)))
                .grab(PopupGrabPolicy::None)
                .dismiss_on_outside_click(false)
        };
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec(120.0), first_view) {
            s.first = Some(h.id());
        }
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec(260.0), second_view) {
            s.second = Some(h.id());
        }
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    let first = rt.state.first.expect("first popup");
    let second = rt.state.second.expect("second popup");
    let last_host_focus = |pid: PopupId| {
        log.borrow().focus.iter().rev().find(|(p, _)| *p == pid).map(|(_, f)| *f)
    };
    let last_tree_focus = |pid: PopupId| {
        log.borrow().updates.iter().rev().find(|(p, _)| *p == pid).map(|(_, u)| u.focus)
    };

    let a_id = find_node(&log.borrow().updates, first, Role::Button, "a").expect("button a");
    let b_id = find_node(&log.borrow().updates, first, Role::Button, "b").expect("button b");
    let c_id = find_node(&log.borrow().updates, second, Role::Button, "c").expect("button c");
    assert_eq!(last_host_focus(first), Some(true));
    assert_eq!(last_host_focus(second), Some(false));
    assert_eq!(last_tree_focus(first), Some(a_id));

    // Moving focus to `second` moves both adapter host focus and tree focus off `first`'s modal.
    rt.state.host.simulate_click_key(second, "c").expect("click c");
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(last_host_focus(first), Some(false));
    assert_eq!(last_host_focus(second), Some(true));
    assert_eq!(last_tree_focus(second), Some(c_id));
    assert_ne!(last_tree_focus(first), Some(a_id));
    assert_ne!(last_tree_focus(first), Some(b_id));
    assert!(rt.core().shared_popup_owns_focus());

    // Moving focus back to the parent window clears both popups' a11y host focus.
    rt.click("win-btn");
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(last_host_focus(first), Some(false));
    assert_eq!(last_host_focus(second), Some(false));
    assert!(!rt.core().shared_popup_owns_focus());
}
