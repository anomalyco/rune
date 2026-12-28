//! Main-thread AppKit test harness and tests for macOS [`Adapter`] lifecycle transitions,
//! deferred context retirement guards, and defensive `tree: None` handling.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::Mutex;

use rune_objc::autoreleasepool;

use super::super::context::with_destroy_hook;
use super::*;

const CHILD_ENV: &str = "RUNE_A11Y_APPKIT_CHILD";

pub(crate) type MainThreadTest = (&'static str, fn());

static BODIES: Mutex<Vec<MainThreadTest>> = Mutex::new(Vec::new());

fn matches_test_name(registered: &str, name: &str) -> bool {
    registered == name
        || registered.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::")) == Some(name)
}

fn body_for(name: &str) -> Option<fn()> {
    BODIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(registered, _)| matches_test_name(registered, name))
        .map(|(_, body)| *body)
}

pub(crate) fn register(bodies: &'static [MainThreadTest]) {
    BODIES.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(bodies);
    run_child();
}

fn run_child() {
    let Some(name) = rune_core::env::var_os(CHILD_ENV) else { return };
    let name = name.to_string_lossy();
    if !NSThread::is_main_thread() {
        return;
    }
    let Some(body) = body_for(&name) else { return };
    let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        autoreleasepool(body);
    }))
    .is_ok();
    std::process::exit(if passed { 0 } else { 1 });
}

pub(crate) fn on_main() {
    let name = std::thread::current()
        .name()
        .map(str::to_owned)
        .expect("a main-thread test must run on a named test thread");
    if NSThread::is_main_thread() {
        let body = body_for(&name)
            .unwrap_or_else(|| panic!("{name}: no main-thread body registered"));
        autoreleasepool(body);
        return;
    }
    assert!(
        rune_core::env::var_os(CHILD_ENV).is_none(),
        "{name}: still off the main thread in child re-run"
    );
    let exe = std::env::current_exe().expect("current test binary path");
    let status = std::process::Command::new(exe)
        .args(["--exact", &name, "--test-threads=1", "--nocapture"])
        .env(CHILD_ENV, &name)
        .status()
        .expect("re-run test binary on real main thread");
    assert!(status.success(), "{name}: main-thread run failed ({status})");
}

macro_rules! register_main_thread_tests {
    ($($test:ident => $body:ident),+ $(,)?) => {
        const MAIN_THREAD_TESTS: &[$crate::macos::adapter::tests::MainThreadTest] = &[
            $((concat!(module_path!(), "::", stringify!($test)), $body as fn())),+
        ];

        #[allow(unsafe_code)]
        extern "C" fn register_main_thread_bodies() {
            $crate::macos::adapter::tests::register(MAIN_THREAD_TESTS);
        }

        // SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld on
        // the process's real main thread before `main`.
        #[allow(unsafe_code)]
        #[used]
        #[unsafe(link_section = "__DATA,__mod_init_func")]
        static REGISTER_MAIN_THREAD_BODIES: extern "C" fn() = register_main_thread_bodies;
    };
}
pub(crate) use register_main_thread_tests;

struct DeferActivation;
impl ActivationHandler for DeferActivation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        None
    }
}

struct NoopActions;
impl ActionHandler for NoopActions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn active_two_button_update() -> TreeUpdate {
    let mut root = Node::new(Role::GenericContainer);
    root.set_children(vec![NodeId(1), NodeId(2)]);
    TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(2), Node::new(Role::Button)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    }
}

#[test]
fn internal_notification_guard_nests_and_suppresses_ax_query_timestamp() {
    let slot = AtomicU64::new(0);
    assert!(!in_internal_notification());
    assert_eq!(last_ax_query_elapsed(&slot), None);

    {
        let _outer = InternalNotificationGuard::enter();
        assert!(in_internal_notification());
        {
            let _inner = InternalNotificationGuard::enter();
            assert!(in_internal_notification());
            note_ax_query(&slot);
            assert_eq!(slot.load(Ordering::Acquire), 0);
        }
        assert!(in_internal_notification());
        note_ax_query(&slot);
        assert_eq!(slot.load(Ordering::Acquire), 0);
    }

    assert!(!in_internal_notification());
    note_ax_query(&slot);
    assert_ne!(slot.load(Ordering::Acquire), 0);
    assert!(last_ax_query_elapsed(&slot).is_some());
}

#[test]
fn placeholder_promotion_defers_placeholder_context_teardown() {
    let last_ax_query_ms = Arc::new(AtomicU64::new(0));
    let placeholder_ctx = Adapter::make_placeholder_context(
        Weak::default(),
        Arc::clone(&last_ax_query_ms),
    );
    let placeholder_weak = Rc::downgrade(&placeholder_ctx);
    let mut adapter = Adapter {
        state: State::Placeholder {
            placeholder_context: placeholder_ctx,
            is_view_focused: false,
            action_handler: Rc::new(ActionHandlerWrapper::new(PlaceholderActionHandler)),
        },
        is_view_focused: false,
        last_ax_query_ms,
    };

    let mut shared = SharedA11yTree::empty();
    let events = adapter
        .commit_shared_full(
            &mut shared,
            &mut |tree| {
                *tree = A11yTree::new(
                    TreeUpdate {
                        nodes: vec![(NodeId(1), Node::new(Role::Window))],
                        tree: Some(TreeInfo::new(NodeId(1))),
                        tree_id: TreeId::ROOT,
                        focus: NodeId(1),
                        kind: UpdateKind::Full,
                    },
                    false,
                );
            },
            &mut |_, _| {},
        )
        .expect("Placeholder -> Active promotion must always return deferred QueuedEvents");

    assert!(events.has_retired(), "QueuedEvents must carry the retired placeholder context");
    assert!(
        placeholder_weak.upgrade().is_some(),
        "placeholder Context must NOT be dropped inside commit_shared_full before RefCell borrow ends",
    );

    Adapter::raise_events(events);
    assert!(
        placeholder_weak.upgrade().is_none(),
        "placeholder Context must be dropped when raise_events finishes",
    );
}

fn run_placeholder_promotion(focus_before_promote: bool) {
    let adapter = Rc::new(RefCell::new(Adapter::new_for_test(false, NoopActions)));
    assert!(adapter.borrow_mut().activate_placeholder());

    if focus_before_promote {
        let focus_ev = adapter.borrow_mut().update_view_focus_state(true);
        assert!(focus_ev.is_none());
    }

    // Seed a placeholder `PlatformNode` without recording an external AX query timestamp.
    {
        let _guard = InternalNotificationGuard::enter();
        let query = adapter
            .borrow_mut()
            .begin_ax_query(&mut DeferActivation)
            .expect("placeholder query");
        assert_eq!(query.view_children().count(), 1);
    }
    assert!(adapter.borrow().last_ax_query_elapsed().is_none());
    assert!(!in_internal_notification());

    // Defensive `tree: None` delta while in `Placeholder` must not panic or retire it.
    let no_tree_drops = Rc::new(Cell::new(0usize));
    let no_tree_c = Rc::clone(&no_tree_drops);
    let no_tree = with_destroy_hook(
        move || no_tree_c.set(no_tree_c.get() + 1),
        || {
            adapter.borrow_mut().update_if_active(|| TreeUpdate {
                nodes: vec![],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Incremental,
            })
        },
    );
    assert!(no_tree.is_none());
    assert_eq!(no_tree_drops.get(), 0);
    assert!(adapter.borrow().is_active());

    let obs = Rc::new(Cell::new((0usize, false, false, 0usize)));
    let (adapter_hook, obs_c) = (Rc::clone(&adapter), Rc::clone(&obs));
    with_destroy_hook(
        move || {
            let unborrowed = adapter_hook.try_borrow_mut().is_ok();
            let child_count = if unborrowed {
                adapter_hook
                    .borrow_mut()
                    .begin_ax_query(&mut DeferActivation)
                    .map_or(0, |query| query.view_children().count())
            } else {
                0
            };
            obs_c.set((
                obs_c.get().0 + 1,
                in_internal_notification(),
                unborrowed,
                child_count,
            ));
        },
        || {
            let promoted = {
                let mut guard = adapter.borrow_mut();
                let events = guard
                    .update_if_active(active_two_button_update)
                    .expect("Placeholder -> Active must return deferred QueuedEvents");
                assert!(events.has_retired());
                assert_eq!(
                    obs.get().0,
                    0,
                    "placeholder Context must not drop while adapter borrow is held",
                );
                events
            };
            if focus_before_promote {
                Adapter::raise_events(promoted);
            } else {
                drop(promoted);
            }
        },
    );
    assert_eq!(obs.get(), (1, true, true, 2));
    assert!(adapter.borrow().last_ax_query_elapsed().is_none());
    assert!(!in_internal_notification());

    // Verify deactivation also drops the active context under `InternalNotificationGuard`.
    let deact_obs = Rc::new(Cell::new((0usize, true)));
    let deact_c = Rc::clone(&deact_obs);
    let was_active = with_destroy_hook(
        move || {
            let (count, all_guarded) = deact_c.get();
            deact_c.set((count + 1, all_guarded && in_internal_notification()));
        },
        || adapter.borrow_mut().deactivate(),
    );
    assert!(was_active);
    assert_eq!(deact_obs.get(), (2, true));
    assert!(!in_internal_notification());
}

#[test]
fn placeholder_promotion_focused_retires_outside_borrow_and_under_guard() {
    on_main();
}

fn placeholder_promotion_focused_on_main() {
    run_placeholder_promotion(true);
}

#[test]
fn placeholder_promotion_unfocused_and_deactivate_retire_under_guard() {
    on_main();
}

fn placeholder_promotion_unfocused_on_main() {
    run_placeholder_promotion(false);
}

#[test]
fn platform_nodes_shrinks_with_2x_hysteresis_after_removals() {
    on_main();
}

fn platform_nodes_shrinks_with_2x_hysteresis_after_removals_on_main() {
    let mut root = Node::new(Role::Window);
    let child_ids: Vec<NodeId> = (1..=256).map(NodeId).collect();
    root.set_children(child_ids.clone());
    let mut nodes = Vec::with_capacity(257);
    nodes.push((NodeId(0), root));
    for &id in &child_ids {
        nodes.push((id, Node::new(Role::Label)));
    }
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
    );
    let context =
        Context::new(Weak::default(), tree, Rc::new(ActionHandlerWrapper::new(NoopActions)));
    for &id in &child_ids {
        drop(context.get_or_create_platform_node(id));
    }
    let peak_cap = context.platform_nodes_capacity();
    assert!(peak_cap >= 256, "expected peak capacity >= 256, got {peak_cap}");

    for &id in &child_ids[..250] {
        assert!(context.remove_platform_node(id).is_some());
    }
    let shrunk_cap = context.platform_nodes_capacity();
    assert!(
        shrunk_cap < peak_cap && shrunk_cap >= 64,
        "expected shrunk capacity in [64, {peak_cap}), got {shrunk_cap}",
    );
    assert!(context.remove_platform_node(NodeId(9_999)).is_none());
    assert_eq!(context.platform_nodes_capacity(), shrunk_cap);

    // Borrow ends before the caller drops the returned handle, and capacity stays stable.
    let retained = context
        .remove_platform_node(child_ids[250])
        .expect("remaining cached node must be removed");
    assert_eq!(context.platform_nodes_capacity(), shrunk_cap);
    drop(retained);
}

#[test]
fn hit_test_node_returns_none_for_empty_window_root_and_outside_points() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(crate::Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::TextInput);
    field.set_bounds(crate::Rect::new(10.0, 10.0, 200.0, 40.0));

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), field)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let root_ref = tree.root();
    assert_eq!(hit_test_node(root_ref, Point::new(50.0, 25.0)), Some(NodeId(1)));
    assert_eq!(hit_test_node(root_ref, Point::new(300.0, 200.0)), None);
    assert_eq!(hit_test_node(root_ref, Point::new(-5000.0, -5000.0)), None);
    assert_eq!(hit_test_node(root_ref, Point::new(f64::NAN, 25.0)), None);

    // A non-Window root (e.g. Role::Dialog) still resolves when hit directly, while out-of-bounds returns None.
    let mut dialog = Node::new(Role::Dialog);
    dialog.set_bounds(crate::Rect::new(0.0, 0.0, 200.0, 100.0));
    let dialog_tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), dialog)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
    );
    assert_eq!(hit_test_node(dialog_tree.root(), Point::new(50.0, 50.0)), Some(NodeId(0)));
    assert_eq!(hit_test_node(dialog_tree.root(), Point::new(-5000.0, -5000.0)), None);
}

register_main_thread_tests! {
    placeholder_promotion_focused_retires_outside_borrow_and_under_guard => placeholder_promotion_focused_on_main,
    placeholder_promotion_unfocused_and_deactivate_retire_under_guard => placeholder_promotion_unfocused_on_main,
    platform_nodes_shrinks_with_2x_hysteresis_after_removals => platform_nodes_shrinks_with_2x_hysteresis_after_removals_on_main,
}
