//! Unit tests for the lazy `"rune-a11y"` worker handle (`A11yWorkerHandle`) and UI-thread
//! `sent_prints` / `sent_top_ids` mirror parity against canonical [`SharedA11yTree`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_a11y::{Node, NodeId, Role};
use rune_runtime::a11y::batch::{A11yCommitBatch, BatchNode, NO_DEFERRED_TEXT};

use crate::a11y_host::worker::{
    A11yWorkerHandle, MAX_URGENT_OPS, QueuedBatch, UrgentA11yOp, WorkerTarget,
};

#[derive(Default)]
struct GateState {
    entered: usize,
    open: bool,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    cv: Condvar,
}

impl Gate {
    fn wait_until_entered(&self, target: usize) {
        let mut state = self.state.lock().unwrap();
        while state.entered < target {
            let (next, res) = self.cv.wait_timeout(state, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out(), "timed out waiting for worker to enter gate {target}");
            state = next;
        }
    }

    fn release(&self) {
        self.state.lock().unwrap().open = true;
        self.cv.notify_all();
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.entered += 1;
        self.cv.notify_all();
        while !state.open {
            let (next, res) = self.cv.wait_timeout(state, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out(), "timed out waiting for test gate release");
            state = next;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    ThreadName(Option<String>),
    GuardDropped,
    UrgentFocus(u64),
    UrgentHostFocus(bool),
    BatchHostFocus(bool),
    BatchFocus(u64),
    BatchDelta(usize),
}

struct Guard {
    log: Arc<Mutex<Vec<Event>>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.log.lock().unwrap().push(Event::GuardDropped);
    }
}

struct RecordingTarget {
    log: Arc<Mutex<Vec<Event>>>,
    gate_first_batch: Option<Arc<Gate>>,
    gated_once: bool,
    applied: Arc<(Mutex<usize>, Condvar)>,
    host_focused: Option<Arc<AtomicBool>>,
    saw_shutting_down: Option<Arc<AtomicBool>>,
}

impl RecordingTarget {
    fn mark_applied(&self) {
        let (lock, cv) = &*self.applied;
        let mut n = lock.lock().unwrap();
        *n += 1;
        cv.notify_all();
    }
}

impl WorkerTarget for RecordingTarget {
    type ThreadGuard = Guard;

    fn enter_thread(&self) -> Self::ThreadGuard {
        let name = std::thread::current().name().map(str::to_owned);
        self.log.lock().unwrap().push(Event::ThreadName(name));
        Guard {
            log: Arc::clone(&self.log),
        }
    }

    fn apply_urgent(&mut self, op: UrgentA11yOp, shutting_down: &AtomicBool) {
        if let Some(flag) = &self.saw_shutting_down
            && shutting_down.load(Ordering::Acquire)
        {
            flag.store(true, Ordering::Release);
        }
        match op {
            UrgentA11yOp::FocusOnly { focus } => {
                self.log.lock().unwrap().push(Event::UrgentFocus(focus.0));
            }
            UrgentA11yOp::HostFocus { focused, .. } => {
                if let Some(slot) = &self.host_focused {
                    slot.store(focused, Ordering::Release);
                }
                self.log.lock().unwrap().push(Event::UrgentHostFocus(focused));
            }
            UrgentA11yOp::AnnounceOnly { focus, .. } => {
                self.log.lock().unwrap().push(Event::UrgentFocus(focus.0));
            }
            #[cfg(target_os = "windows")]
            UrgentA11yOp::FlushWinEvents { .. } | UrgentA11yOp::NotifyStructure { .. } => {}
            #[cfg(target_os = "linux")]
            UrgentA11yOp::Bounds { .. } => {}
        }
        self.mark_applied();
    }

    fn apply_batch(&mut self, queued: QueuedBatch, shutting_down: &AtomicBool) {
        if !self.gated_once
            && let Some(gate) = self.gate_first_batch.as_ref()
        {
            self.gated_once = true;
            gate.pass();
        }
        if let Some(flag) = &self.saw_shutting_down
            && shutting_down.load(Ordering::Acquire)
        {
            flag.store(true, Ordering::Release);
        }
        if let Some((focused, _)) = queued.host_focus {
            if let Some(slot) = &self.host_focused {
                slot.store(focused, Ordering::Release);
            }
            self.log.lock().unwrap().push(Event::BatchHostFocus(focused));
        }
        match queued.batch {
            A11yCommitBatch::FocusOnly { focus } => {
                self.log.lock().unwrap().push(Event::BatchFocus(focus.0));
            }
            A11yCommitBatch::Delta { nodes, .. } => {
                self.log.lock().unwrap().push(Event::BatchDelta(nodes.len()));
            }
            A11yCommitBatch::Full { focus, .. } => {
                self.log.lock().unwrap().push(Event::BatchFocus(focus.0));
            }
            _ => {}
        }
        self.mark_applied();
    }
}

fn wait_for_count(pair: &(Mutex<usize>, Condvar), expected: usize) {
    let (lock, cv) = pair;
    let mut n = lock.lock().unwrap();
    while *n < expected {
        let (next, res) = cv.wait_timeout(n, Duration::from_secs(5)).unwrap();
        assert!(!res.timed_out(), "timed out waiting for {expected} worker ops (got {})", *next);
        n = next;
    }
}

fn delta_batch(node_count: usize) -> QueuedBatch {
    let nodes = (0..node_count)
        .map(|k| BatchNode {
            id: NodeId((k as u64) + 100),
            node: Node::new(Role::Button),
            print: k as u64,
            reused_subs: false,
            inherit_text_selection: false,
            defer_if_bounds_only: false,
            deferred_idx: NO_DEFERRED_TEXT,
        })
        .collect();
    QueuedBatch {
        batch: A11yCommitBatch::Delta {
            focus: NodeId(1),
            pass: 1,
            nodes,
            geom_patches: Vec::new(),
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes: None,
            deferred_reconcile: None,
        },
        host_focus: None,
        motion: false,
    }
}

#[test]
fn worker_spawns_lazily_names_thread_and_drops_guard_on_shutdown() {
    let mut worker = A11yWorkerHandle::new();
    assert!(!worker.is_running());
    assert!(!worker.is_busy());
    assert!(worker.try_begin(false));
    assert!(!worker.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));

    let spawned = Arc::new(AtomicBool::new(false));
    let spawned_flag = Arc::clone(&spawned);
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let wake = Arc::new(|| {});
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    let mb = worker.ensure_spawned(
        move || {
            spawned_flag.store(true, Ordering::Release);
            RecordingTarget {
                log: log_c,
                gate_first_batch: None,
                gated_once: false,
                applied: applied_c,
                host_focused: None,
                saw_shutting_down: None,
            }
        },
        wake,
    );
    assert!(mb.is_some());
    assert!(worker.is_running());
    assert!(spawned.load(Ordering::Acquire));

    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));
    wait_for_count(&applied, 1);
    drop(worker);

    let events = log.lock().unwrap().clone();
    assert_eq!(events.first(), Some(&Event::ThreadName(Some("rune-a11y".into()))));
    assert!(events.contains(&Event::UrgentHostFocus(true)));
    assert_eq!(events.last(), Some(&Event::GuardDropped));
}

#[test]
fn worker_busy_skips_non_urgent_and_wakes_on_idle_while_urgent_preempts_batches() {
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = Arc::clone(&wakes);
    let mut worker = A11yWorkerHandle::new();
    let gate_c = Arc::clone(&gate);
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    worker
        .ensure_spawned(
            move || RecordingTarget {
                log: log_c,
                gate_first_batch: Some(gate_c),
                gated_once: false,
                applied: applied_c,
                host_focused: None,
                saw_shutting_down: None,
            },
            Arc::new(move || {
                wakes_c.fetch_add(1, Ordering::AcqRel);
            }),
        )
        .expect("spawn rune-a11y worker");

    assert!(worker.submit_batch(delta_batch(1)));
    gate.wait_until_entered(1);
    assert!(worker.is_busy());
    // Non-urgent turn skips extraction while busy and arms an idle wakeup.
    assert!(!worker.try_begin(false));
    // Urgent turn is never skipped while busy.
    assert!(worker.try_begin(true));

    // Queue a second delta and then an urgent HostFocus; HostFocus must preempt Delta(2).
    assert!(worker.submit_batch(delta_batch(2)));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: false, seq: 1 }));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 2 }));

    gate.release();
    wait_for_count(&applied, 3);
    // Spin briefly for the worker to observe empty queues and fire `wake_on_idle`.
    let deadline = crate::time::now() + Duration::from_secs(2);
    while wakes.load(Ordering::Acquire) == 0 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(wakes.load(Ordering::Acquire) >= 1, "worker must wake UI after skipping while busy");
    assert!(worker.try_begin(false));

    let events = log.lock().unwrap().clone();
    let urgent_pos = events
        .iter()
        .position(|e| *e == Event::UrgentHostFocus(true))
        .expect("coalesced HostFocus(true)");
    let delta2_pos = events
        .iter()
        .position(|e| *e == Event::BatchDelta(2))
        .expect("queued Delta(2)");
    assert!(
        !events.contains(&Event::UrgentHostFocus(false)),
        "stale HostFocus(false) must coalesce into HostFocus(true)"
    );
    assert!(urgent_pos < delta2_pos, "urgent op must drain ahead of queued tree delta");
    worker.shutdown();
    assert!(!worker.is_running());
}

#[cfg(feature = "text-edit")]
#[test]
fn sent_prints_matches_shared_tree_across_deferred_text_reuse_and_unmount() {
    use crate::a11y::AccessibilityLink;
    use crate::a11y::a11y_ext::SemanticViewA11yExt;
    use crate::{Cx, El, Env, Runtime, TextEdit, col, row, text, text_input};

    struct S {
        label: &'static str,
        body: &'static str,
        show_extra: bool,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .size(320.0, 240.0)
            .child(row().key("doc").label(s.label).child(text(s.body).selectable(true)))
            .child(text_input(&s.edit, crate::tok::type_::BODY).key("inp").w(200.0).on_edit(|s: &mut S| &mut s.edit));
        if s.show_extra {
            root = root.child(text("Extra selectable line").key("extra").selectable(true));
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            label: "v1",
            body: "Alpha\nBeta\nGamma",
            show_extra: true,
            edit: TextEdit::new("hello"),
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_system_screen_reader(true);
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.service(&mut rt, "Window").is_some());

    let assert_parity = |rt: &Runtime<S>, step: &str| {
        let view = rt.core().semantic_view();
        let tree = view.a11y().expect("active tree");
        let shared = tree.shared.read();
        assert_eq!(tree.sent_prints.len(), shared.node_count(), "{step}: node count");
        assert_eq!(
            tree.sent_top_ids.len(),
            shared.count_nodes_matching(rune_runtime::a11y::batch::is_top_sent_id),
            "{step}: top_ids count"
        );
        for (&id, &print) in &tree.sent_prints {
            assert_eq!(shared.entry(id).map(|e| e.print), Some(print), "{step}: {id:?}");
        }
    };
    assert_parity(&rt, "initial full");

    // 1. Non-text attribute change triggers `reused_subs` without locking `SharedA11yTree`.
    rt.update(|s, _| s.label = "v2");
    rt.frame(0.0);
    assert!(link.service(&mut rt, "Window").is_some());
    assert_parity(&rt, "reused_subs label update");

    // 2. Shrink line count + edit text field + unmount extra selectable text.
    rt.update(|s, _| {
        s.body = "Only one";
        s.show_extra = false;
        s.edit.insert(" world");
    });
    rt.frame(0.0);
    assert!(link.service(&mut rt, "Window").is_some());
    assert_parity(&rt, "shrink + edit + unmount");
}
#[test]
fn worker_ignores_stale_batch_host_focus_after_newer_urgent_host_focus() {
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let host_focused = Arc::new(AtomicBool::new(false));
    let mut worker = A11yWorkerHandle::new();
    let gate_c = Arc::clone(&gate);
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    let focused_c = Arc::clone(&host_focused);
    worker
        .ensure_spawned(
            move || RecordingTarget {
                log: log_c,
                gate_first_batch: Some(gate_c),
                gated_once: false,
                applied: applied_c,
                host_focused: Some(focused_c),
                saw_shutting_down: None,
            },
            Arc::new(|| {}),
        )
        .expect("spawn rune-a11y worker");

    // Hold the worker busy inside the first batch.
    assert!(worker.submit_batch(delta_batch(1)));
    gate.wait_until_entered(1);

    // Queue an older batch carrying focus=true (seq=1), then a newer urgent HostFocus(false, seq=2).
    let mut stale = delta_batch(2);
    stale.host_focus = Some((true, 1));
    assert!(worker.submit_batch(stale));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus {
        focused: false,
        seq: 2,
    }));

    gate.release();
    wait_for_count(&applied, 3);
    assert!(
        !host_focused.load(Ordering::Acquire),
        "stale batch host_focus(true, seq=1) must not overwrite newer urgent HostFocus(false, seq=2)"
    );
    let events = log.lock().unwrap().clone();
    assert!(!events.contains(&Event::BatchHostFocus(true)));
    assert!(worker.shutdown());
}

#[test]
fn worker_shutdown_joins_when_responsive_and_detaches_without_deadlock_on_timeout() {
    // 1. Responsive worker joins cleanly and runs ThreadGuard::drop.
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let mut responsive = A11yWorkerHandle::new();
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    responsive
        .ensure_spawned(
            move || RecordingTarget {
                log: log_c,
                gate_first_batch: None,
                gated_once: false,
                applied: applied_c,
                host_focused: None,
                saw_shutting_down: None,
            },
            Arc::new(|| {}),
        )
        .expect("spawn responsive worker");
    assert!(responsive.submit_urgent(UrgentA11yOp::HostFocus {
        focused: true,
        seq: 1,
    }));
    wait_for_count(&applied, 1);
    assert!(responsive.shutdown_with_timeout(Duration::from_millis(250)));
    assert_eq!(log.lock().unwrap().last(), Some(&Event::GuardDropped));

    // 2. Blocked worker detaches cleanly after shutdown_with_timeout without deadlocking.
    let gate = Arc::new(Gate::default());
    let saw_shutdown = Arc::new(AtomicBool::new(false));
    let applied2 = Arc::new((Mutex::new(0usize), Condvar::new()));
    let mut blocked = A11yWorkerHandle::new();
    let gate_c = Arc::clone(&gate);
    let saw_c = Arc::clone(&saw_shutdown);
    let applied2_c = Arc::clone(&applied2);
    blocked
        .ensure_spawned(
            move || RecordingTarget {
                log: Arc::new(Mutex::new(Vec::new())),
                gate_first_batch: Some(gate_c),
                gated_once: false,
                applied: applied2_c,
                host_focused: None,
                saw_shutting_down: Some(saw_c),
            },
            Arc::new(|| {}),
        )
        .expect("spawn blocked worker");
    assert!(blocked.submit_batch(delta_batch(1)));
    gate.wait_until_entered(1);
    let started = crate::time::now();
    assert!(!blocked.shutdown_with_timeout(Duration::from_millis(40)));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!blocked.is_running());
    gate.release();
    wait_for_count(&applied2, 1);
    assert!(
        saw_shutdown.load(Ordering::Acquire),
        "worker must observe shutting_down == true after bounded shutdown"
    );

    // 3. Drop also completes within a bounded deadline when the worker is parked.
    let gate2 = Arc::new(Gate::default());
    let applied3 = Arc::new((Mutex::new(0usize), Condvar::new()));
    let mut drop_blocked = A11yWorkerHandle::new();
    let gate2_c = Arc::clone(&gate2);
    let applied3_c = Arc::clone(&applied3);
    drop_blocked
        .ensure_spawned(
            move || RecordingTarget {
                log: Arc::new(Mutex::new(Vec::new())),
                gate_first_batch: Some(gate2_c),
                gated_once: false,
                applied: applied3_c,
                host_focused: None,
                saw_shutting_down: None,
            },
            Arc::new(|| {}),
        )
        .expect("spawn drop-blocked worker");
    assert!(drop_blocked.submit_batch(delta_batch(1)));
    gate2.wait_until_entered(1);
    let drop_started = crate::time::now();
    drop(drop_blocked);
    assert!(drop_started.elapsed() < Duration::from_secs(2));
    gate2.release();
    wait_for_count(&applied3, 1);
}

#[test]
fn deferred_bounds_commit_reconciles_sent_prints_so_return_to_prior_fingerprint_emits() {
    use rune_a11y::{
        A11yTree as CanonicalTree, BridgeChangeHandler, NoopChangeHandler, Rect, SharedA11yTree,
    };

    use crate::a11y::AccessibilityLink;
    use crate::a11y::a11y_ext::SemanticViewA11yExt;
    use crate::a11y::tree::{ROOT, TreeCommitTarget};
    use crate::{Cx, Env, Runtime, col, el};

    struct WorkerOnlyTarget;
    impl TreeCommitTarget for WorkerOnlyTarget {
        fn commit_full(
            &mut self,
            shared: &mut SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut CanonicalTree),
            _apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
        ) {
            apply_reset(&mut shared.write());
        }

        fn commit_delta(
            &mut self,
            shared: &mut SharedA11yTree,
            apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
        ) {
            apply(&mut shared.write(), &mut NoopChangeHandler);
        }
    }

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(200.0, 100.0)
                .child(el().key("card").label("Initial").size(100.0, 40.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(!link.receive_core(rt.core_mut(), "Window"));

    let mut target = WorkerOnlyTarget;
    let mut worker_tree = SharedA11yTree::empty();
    let init = link.prepare_batch(rt.core_mut()).expect("initial full batch");
    let _ = init.batch.commit_to_target(&mut worker_tree, &mut target, None);
    assert!(link.prepare_batch(rt.core_mut()).is_none());

    let (card_id, reconcile) = {
        let view = rt.core().semantic_view();
        let tree = view.a11y().expect("active tree");
        let card_id = tree
            .sent_prints
            .keys()
            .copied()
            .find(|&id| {
                worker_tree
                    .read()
                    .entry(id)
                    .is_some_and(|e| e.node.label() == Some("Initial"))
            })
            .expect("card node in sent_prints");
        (card_id, Arc::clone(&tree.deferred_reconcile))
    };

    // Simulate an async worker committing a `defer_if_bounds_only` node whose bounds collapsed,
    // leaving the UI thread's `sent_prints` at the prior fingerprint until reconciled.
    let mut collapsed = Node::new(Role::GenericContainer);
    collapsed.set_label("Initial");
    collapsed.set_bounds(Rect {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    });
    let deferred = A11yCommitBatch::Delta {
        focus: ROOT,
        pass: 2,
        nodes: vec![BatchNode {
            id: card_id,
            node: collapsed,
            print: 0xDEAD_BEEF,
            reused_subs: false,
            inherit_text_selection: false,
            defer_if_bounds_only: true,
            deferred_idx: NO_DEFERRED_TEXT,
        }],
        geom_patches: Vec::new(),
        deferred_texts: Vec::new(),
        kept_boxes: Vec::new(),
        removed_top_ids: Vec::new(),
        shrink_if_oversized: false,
        heap_bytes: None,
        deferred_reconcile: Some(Arc::clone(&reconcile)),
    };
    let outcome = deferred.commit_to_target(&mut worker_tree, &mut target, None);
    assert_eq!(outcome.committed_deferred_ids, vec![(card_id, 0xDEAD_BEEF)]);
    assert!(!reconcile.is_empty());

    // The UI tree is still at the prior fingerprint ("Initial"): next prepare_batch must drain
    // the reconcile mailbox and emit the corrective update instead of suppressing it.
    let corrective = link
        .prepare_batch(rt.core_mut())
        .expect("corrective update must be emitted after returning to prior fingerprint");
    assert!(reconcile.is_empty());
    let has_card = match &corrective.batch {
        A11yCommitBatch::Delta { nodes, .. } => nodes.iter().any(|b| b.id == card_id),
        _ => false,
    };
    assert!(has_card, "corrective delta must include reconciled card node");
}

#[test]
fn overlay_sync_behind_busy_worker_stays_bounded_and_focus_only_enters_urgent() {
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = Arc::clone(&wakes);
    let mut worker = A11yWorkerHandle::new();
    let gate_c = Arc::clone(&gate);
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    worker
        .ensure_spawned(
            move || RecordingTarget {
                log: log_c,
                gate_first_batch: Some(gate_c),
                gated_once: false,
                applied: applied_c,
                host_focused: None,
                saw_shutting_down: None,
            },
            Arc::new(move || {
                wakes_c.fetch_add(1, Ordering::AcqRel);
            }),
        )
        .expect("spawn worker");

    assert!(worker.submit_batch(delta_batch(1)));
    gate.wait_until_entered(1);

    // Standalone FocusOnly with host_focus: None enters the bounded urgent queue.
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::FocusOnly { focus: NodeId(77) },
        host_focus: None,
        motion: false,
    }));
    assert_eq!(worker.queued_urgent_len(), 1);
    assert_eq!(worker.queued_batch_len(), 0);

    // Standalone AnnounceOnly with host_focus: None also enters the bounded urgent queue.
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::AnnounceOnly {
            focus: NodeId(77),
            pass: 3,
            print: 42,
            announcer: Node::new(Role::Status),
        },
        host_focus: None,
        motion: false,
    }));
    assert_eq!(worker.queued_urgent_len(), 2);
    assert_eq!(worker.queued_batch_len(), 0);

    // Simulate 200 overlay sync turns (both non-urgent and urgent) behind a busy worker.
    let mut admitted = 0usize;
    for i in 0..200 {
        let urgent = i % 2 == 1;
        if worker.try_begin(urgent) {
            admitted += 1;
            assert!(worker.submit_batch(delta_batch(i + 2)));
        }
        assert!(
            worker.queued_batch_len() <= 1,
            "overlay queued batches must stay bounded at <= 1 (got {})",
            worker.queued_batch_len()
        );
    }
    assert_eq!(admitted, 1, "at most one pending batch should be admitted behind a busy worker");

    gate.release();
    wait_for_count(&applied, 4);
    let deadline = crate::time::now() + Duration::from_secs(2);
    while wakes.load(Ordering::Acquire) == 0 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(wakes.load(Ordering::Acquire) >= 1, "busy overlay skip must wake once idle");
    assert!(worker.shutdown());
}

#[test]
fn worker_preserves_host_focus_across_urgent_queue_overflow() {
    let gate = Arc::new(Gate::default());
    let log = Arc::new(Mutex::new(Vec::new()));
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let host_focused = Arc::new(AtomicBool::new(true));
    let mut worker = A11yWorkerHandle::new();
    let gate_c = Arc::clone(&gate);
    let log_c = Arc::clone(&log);
    let applied_c = Arc::clone(&applied);
    let focused_c = Arc::clone(&host_focused);
    worker
        .ensure_spawned(
            move || RecordingTarget {
                log: log_c,
                gate_first_batch: Some(gate_c),
                gated_once: false,
                applied: applied_c,
                host_focused: Some(focused_c),
                saw_shutting_down: None,
            },
            Arc::new(|| {}),
        )
        .expect("spawn worker");

    assert!(worker.submit_batch(delta_batch(1)));
    gate.wait_until_entered(1);

    // Keep highest seq in the dedicated slot and ensure stale seq does not overwrite it.
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 1 }));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: false, seq: 3 }));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus { focused: true, seq: 2 }));

    let overflow = MAX_URGENT_OPS + 16;
    for i in 0..overflow {
        assert!(worker.submit_urgent(UrgentA11yOp::AnnounceOnly {
            focus: NodeId(1000 + i as u64),
            pass: i as u32,
            print: i as u64,
            announcer: Node::new(Role::Status),
        }));
    }
    assert!(worker.submit_batch(delta_batch(2)));
    assert_eq!(worker.queued_urgent_len(), MAX_URGENT_OPS + 1);

    gate.release();
    wait_for_count(&applied, MAX_URGENT_OPS + 3);

    assert!(!host_focused.load(Ordering::Acquire), "HostFocus(false) must survive overflow");
    let events = log.lock().unwrap().clone();
    let focus_pos = events
        .iter()
        .position(|e| *e == Event::UrgentHostFocus(false))
        .expect("HostFocus(false) preserved");
    assert!(!events.contains(&Event::UrgentHostFocus(true)));
    let first_urgent_pos = events
        .iter()
        .position(|e| matches!(e, Event::UrgentFocus(_)))
        .expect("surviving urgent op");
    let delta2_pos = events
        .iter()
        .position(|e| *e == Event::BatchDelta(2))
        .expect("queued delta");
    assert!(focus_pos < first_urgent_pos, "pending_host_focus must drain ahead of urgent ops");
    assert!(first_urgent_pos < delta2_pos, "urgent ops must drain ahead of queued batches");
    assert!(!events.contains(&Event::UrgentFocus(1000)), "oldest urgent op should be evicted");
    assert!(events.contains(&Event::UrgentFocus(1000 + (overflow - 1) as u64)));
    assert!(worker.shutdown());
}

#[path = "worker_recycle_tests.rs"]
mod recycle_tests;
