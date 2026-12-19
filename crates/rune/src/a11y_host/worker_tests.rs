//! Unit tests for the lazy `"rune-a11y"` worker handle (`A11yWorkerHandle`) and UI-thread
//! `sent_prints` / `sent_top_ids` mirror parity against canonical [`SharedA11yTree`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_a11y::{Node, NodeId, Role};
use rune_runtime::a11y::batch::{A11yCommitBatch, BatchNode, NO_DEFERRED_TEXT};

use crate::a11y_host::worker::{A11yWorkerHandle, QueuedBatch, UrgentA11yOp, WorkerTarget};

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    entered: Mutex<usize>,
    cv: Condvar,
}

impl Gate {
    fn wait_until_entered(&self, target: usize) {
        let mut g = self.entered.lock().unwrap();
        while *g < target {
            let (next, res) = self.cv.wait_timeout(g, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out(), "timed out waiting for worker to enter gate {target}");
            g = next;
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn pass(&self) {
        {
            let mut g = self.entered.lock().unwrap();
            *g += 1;
            self.cv.notify_all();
        }
        let mut open = self.open.lock().unwrap();
        while !*open {
            let (next, res) = self.cv.wait_timeout(open, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out(), "timed out waiting for test gate release");
            open = next;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    ThreadName(Option<String>),
    GuardDropped,
    UrgentFocus(u64),
    UrgentHostFocus(bool),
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

    fn apply_urgent(&mut self, op: UrgentA11yOp) {
        match op {
            UrgentA11yOp::FocusOnly { focus } => {
                self.log.lock().unwrap().push(Event::UrgentFocus(focus.0));
            }
            UrgentA11yOp::HostFocus(focused) => {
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

    fn apply_batch(&mut self, queued: QueuedBatch) {
        if !self.gated_once
            && let Some(gate) = self.gate_first_batch.as_ref()
        {
            self.gated_once = true;
            gate.pass();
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
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes: None,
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
    assert!(!worker.submit_urgent(UrgentA11yOp::HostFocus(true)));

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
            }
        },
        wake,
    );
    assert!(mb.is_some());
    assert!(worker.is_running());
    assert!(spawned.load(Ordering::Acquire));

    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus(true)));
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
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus(false)));
    assert!(worker.submit_urgent(UrgentA11yOp::HostFocus(true)));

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