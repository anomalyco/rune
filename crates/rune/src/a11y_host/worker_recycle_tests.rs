//! Tests for `WorkerMailbox` single-slot `RecycledBatchBufs` recycling (`<= 512` cap) and
//! FIFO `A11yCommitBatch::Delta` + `geom_patches` ordering.

use super::*;

#[test]
fn worker_mailbox_recycles_batch_buffers_capped_at_512_and_preserves_geom_patch_fifo() {
    use rune_a11y::{
        A11yTree as CanonicalTree, BridgeChangeHandler, NoopChangeHandler, Rect, SharedA11yTree,
        TreeInfo,
    };
    use rune_runtime::a11y::batch::{BatchGeomPatch, MAX_RECYCLED_BATCH_CAP, RecycledBatchBufs};

    use crate::a11y::tree::TreeCommitTarget;

    struct Target {
        tree: SharedA11yTree,
        gate: Option<Arc<Gate>>,
        gated_once: bool,
        applied: Arc<(Mutex<usize>, Condvar)>,
    }

    struct Direct;
    impl TreeCommitTarget for Direct {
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

    impl WorkerTarget for Target {
        type ThreadGuard = ();
        fn enter_thread(&self) {}
        fn apply_urgent(&mut self, _op: UrgentA11yOp, _shutting_down: &AtomicBool) {}
        fn apply_batch(&mut self, queued: QueuedBatch, shutting_down: &AtomicBool) {
            let mut scratch = RecycledBatchBufs::default();
            self.apply_batch_recycling(queued, &mut scratch, shutting_down);
        }
        fn apply_batch_recycling(
            &mut self,
            queued: QueuedBatch,
            recycle: &mut RecycledBatchBufs,
            _shutting_down: &AtomicBool,
        ) {
            if !self.gated_once
                && let Some(g) = &self.gate
            {
                self.gated_once = true;
                g.pass();
            }
            let _ = queued
                .batch
                .commit_to_target_recycling(&mut self.tree, &mut Direct, None, Some(recycle));
            let (lock, cv) = &*self.applied;
            *lock.lock().unwrap() += 1;
            cv.notify_all();
        }
    }

    let tree = SharedA11yTree::empty();
    let gate = Arc::new(Gate::default());
    let applied = Arc::new((Mutex::new(0usize), Condvar::new()));
    let mut worker = A11yWorkerHandle::new();
    let tree_w = tree.clone();
    let gate_w = Arc::clone(&gate);
    let applied_w = Arc::clone(&applied);
    let mailbox = worker
        .ensure_spawned(
            move || Target {
                tree: tree_w,
                gate: Some(gate_w),
                gated_once: false,
                applied: applied_w,
            },
            Arc::new(|| {}),
        )
        .expect("spawn");

    // 1. Oversized spikes (> 512) are dropped; <= 512 capacities are retained.
    mailbox.return_recycled(RecycledBatchBufs {
        nodes: Vec::with_capacity(MAX_RECYCLED_BATCH_CAP + 1),
        geom_patches: Vec::with_capacity(MAX_RECYCLED_BATCH_CAP + 1),
    });
    assert!(mailbox.take_recycled().is_empty());

    let seeded_nodes = Vec::with_capacity(32);
    let seeded_patches = Vec::with_capacity(16);
    let nodes_ptr = seeded_nodes.as_ptr();
    let patches_ptr = seeded_patches.as_ptr();
    mailbox.return_recycled(RecycledBatchBufs {
        nodes: seeded_nodes,
        geom_patches: seeded_patches,
    });
    let taken = mailbox.take_recycled();
    assert_eq!(taken.nodes.as_ptr(), nodes_ptr);
    assert_eq!(taken.geom_patches.as_ptr(), patches_ptr);

    // 2. Seed tree with root -> (10, 11, 12, 13), then queue FIFO Deltas testing:
    //    - 10: geom_patch then full node upsert (full upsert wins)
    //    - 11: full node upsert then geom_patch (geom_patch wins)
    //    - 12: geom_patch then geom_patch (later geom_patch wins)
    //    - 13: geom_patch then removed_top_ids (removal wins)
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(10), NodeId(11), NodeId(12), NodeId(13)]);
    let mut init_nodes = taken.nodes;
    init_nodes.push(BatchNode::plain(NodeId(1), root, 1));
    for id in 10..=13u64 {
        init_nodes.push(BatchNode::plain(NodeId(id), Node::new(Role::Button), id));
    }
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::Full {
            info: TreeInfo::new(NodeId(1)),
            focus: NodeId(1),
            pass: 1,
            nodes: init_nodes,
            deferred_texts: Vec::new(),
            heap_bytes: None,
        },
        host_focus: None,
        motion: false,
    }));
    gate.wait_until_entered(1);

    let r1 = Rect::new(1.0, 2.0, 3.0, 4.0);
    let r2 = Rect::new(5.0, 6.0, 7.0, 8.0);
    let mut b11 = Node::new(Role::Button);
    b11.set_label("Eleven");
    b11.set_bounds(r1);
    let mut patches1 = taken.geom_patches;
    patches1.push(BatchGeomPatch { id: NodeId(10), print: 20, bounds: Some(r1), transform: None });
    patches1.push(BatchGeomPatch { id: NodeId(12), print: 22, bounds: Some(r1), transform: None });
    patches1.push(BatchGeomPatch { id: NodeId(13), print: 23, bounds: Some(r1), transform: None });
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::Delta {
            focus: NodeId(1),
            pass: 2,
            nodes: vec![BatchNode::plain(NodeId(11), b11, 21)],
            geom_patches: patches1,
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes: None,
            deferred_reconcile: None,
        },
        host_focus: None,
        motion: false,
    }));

    let mut b10 = Node::new(Role::Button);
    b10.set_label("Ten");
    b10.set_bounds(r2);
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::Delta {
            focus: NodeId(1),
            pass: 3,
            nodes: vec![BatchNode::plain(NodeId(10), b10, 30)],
            geom_patches: vec![
                BatchGeomPatch { id: NodeId(11), print: 31, bounds: Some(r2), transform: None },
                BatchGeomPatch { id: NodeId(12), print: 32, bounds: Some(r2), transform: None },
            ],
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: vec![NodeId(13)],
            shrink_if_oversized: false,
            heap_bytes: None,
            deferred_reconcile: None,
        },
        host_focus: None,
        motion: false,
    }));

    // 3. Pure `geom_patches`-only Delta (empty `nodes`) must still execute.
    let r3 = Rect::new(9.0, 10.0, 11.0, 12.0);
    assert!(worker.submit_batch(QueuedBatch {
        batch: A11yCommitBatch::Delta {
            focus: NodeId(1),
            pass: 4,
            nodes: Vec::new(),
            geom_patches: vec![BatchGeomPatch {
                id: NodeId(12),
                print: 42,
                bounds: Some(r3),
                transform: None,
            }],
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes: None,
            deferred_reconcile: None,
        },
        host_focus: None,
        motion: false,
    }));

    gate.release();
    wait_for_count(&applied, 4);
    while worker.is_busy() {
        std::thread::yield_now();
    }
    let guard = tree.read();
    assert_eq!(guard.entry(NodeId(10)).unwrap().node.label(), Some("Ten"));
    assert_eq!(guard.entry(NodeId(10)).unwrap().node.bounds(), Some(r2));
    assert_eq!(guard.entry(NodeId(11)).unwrap().node.label(), Some("Eleven"));
    assert_eq!(guard.entry(NodeId(11)).unwrap().node.bounds(), Some(r2));
    assert_eq!(guard.entry(NodeId(12)).unwrap().node.bounds(), Some(r3));
    assert!(guard.entry(NodeId(13)).is_none());
    assert_eq!(guard.tracked_node_heap_bytes(), guard.exact_node_heap_bytes());
    drop(guard);

    let returned = worker.take_recycled();
    assert_eq!(returned.nodes.as_ptr(), nodes_ptr);
    assert_eq!(returned.geom_patches.as_ptr(), patches_ptr);

    // 4. Full batch supersedes an earlier queued geom_patches-only Delta.
    let mut fresh_root = Node::new(Role::Window);
    fresh_root.set_children([NodeId(12)]);
    assert!(mailbox.push_batch(QueuedBatch {
        batch: A11yCommitBatch::Delta {
            focus: NodeId(1),
            pass: 5,
            nodes: Vec::new(),
            geom_patches: vec![BatchGeomPatch {
                id: NodeId(12),
                print: 52,
                bounds: Some(r1),
                transform: None,
            }],
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes: None,
            deferred_reconcile: None,
        },
        host_focus: None,
        motion: false,
    }));
    assert!(mailbox.push_batch(QueuedBatch {
        batch: A11yCommitBatch::Full {
            info: TreeInfo::new(NodeId(1)),
            focus: NodeId(1),
            pass: 6,
            nodes: vec![
                BatchNode::plain(NodeId(1), fresh_root, 60),
                BatchNode::plain(NodeId(12), Node::new(Role::Button), 62),
            ],
            deferred_texts: Vec::new(),
            heap_bytes: None,
        },
        host_focus: None,
        motion: false,
    }));
    while worker.is_busy() {
        std::thread::yield_now();
    }
    let guard = tree.read();
    assert_eq!(guard.entry(NodeId(12)).unwrap().node.bounds(), None);
    assert_eq!(guard.entry(NodeId(12)).unwrap().print, 62);
    drop(guard);
    assert!(worker.shutdown());
}