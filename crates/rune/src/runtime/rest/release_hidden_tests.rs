use super::super::*;
use crate::{col, text};

struct ChurnState {
    from: usize,
    count: usize,
}

fn churn_view(s: &ChurnState, _: &mut Cx<ChurnState>) -> El {
    col()
        .key("root")
        .w_full()
        .h_full()
        .children((s.from..s.from + s.count).map(|i| {
            col()
                .key(format!("row:{i}"))
                .h(20.0)
                .child(text(format!("Row {i}")))
        }))
}

#[test]
fn release_hidden_after_view_churn_rebuilds_without_slot_collision() {
    let mut rt = Runtime::new(
        ChurnState { from: 0, count: 40 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for round in 1..=5 {
        rt.update(|s, tx| {
            s.from = round * 7;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

    rt.core_mut().release_hidden();
    assert_eq!(rt.commit.layout.live_count(), 0, "layout store cleared on release_hidden");
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0, "layout store capacity freed");
    assert!(!rt.tree.hidden_boxes.is_empty(), "hidden_boxes captured before layout drop");
    assert!(!rt.tree.built);
    assert!(rt.commit.dirty);

    // Committing while hidden (as `hidden_timer_frame` does) must match existing tree slots.
    rt.hidden_timer_frame();
    assert!(rt.tree.hidden_boxes.is_empty(), "hidden_boxes cleared after commit");
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());

    // A subsequent state update and reopen frame must render every row cleanly.
    rt.update(|s, tx| {
        s.from = 42;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let mut fresh = Runtime::new(
        ChurnState { from: 42, count: 40 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);

    let collect_rows = |r: &Runtime<ChurnState>| -> Vec<(String, [f32; 4])> {
        let mut rows: Vec<_> = r
            .tree
            .iter_present_slot_nodes()
            .filter_map(|(s, n)| {
                let k = n.key.as_deref()?;
                k.starts_with("row:").then(|| {
                    let loc = r.node_local(s);
                    (k.to_owned(), [loc.x, loc.y, loc.w, loc.h])
                })
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    };

    let after_rows = collect_rows(&rt);
    let fresh_rows = collect_rows(&fresh);
    assert_eq!(after_rows.len(), 40);
    assert_eq!(after_rows, fresh_rows, "reopened rows must match a fresh runtime");
    assert!(!rt.instances.is_empty());
}

#[test]
fn release_hidden_then_shrink_view_retires_unvisited_nodes_cleanly() {
    let mut rt = Runtime::new(
        ChurnState { from: 0, count: 40 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for round in 1..=3 {
        rt.update(|s, tx| {
            s.from = round * 7;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

    rt.core_mut().release_hidden();
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0);

    // Drop 30 rows on the very first commit after `release_hidden`.
    rt.update(|s, tx| {
        s.from = 25;
        s.count = 10;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let mut fresh = Runtime::new(
        ChurnState { from: 25, count: 10 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);

    assert_eq!(rt.tree.present_count(), fresh.tree.present_count());
    assert_eq!(rt.tree.live_len(), fresh.tree.live_len());
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());
}

#[test]
fn release_hidden_on_unchanged_preorder_tree_then_shrink_retires_removed_nodes() {
    let mut rt = Runtime::new(
        ChurnState { from: 0, count: 20 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Release while slots are still dense preorder 0..N, then remove trailing rows on reopen.
    rt.core_mut().release_hidden();
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0);

    rt.update(|s, tx| {
        s.count = 5;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let mut fresh = Runtime::new(
        ChurnState { from: 0, count: 5 },
        churn_view,
        (600.0, 500.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);

    assert_eq!(rt.tree.present_count(), fresh.tree.present_count());
    assert_eq!(rt.tree.live_len(), fresh.tree.live_len());
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());
}

#[test]
fn release_hidden_with_exiting_slots_and_discard_measured_rollback() {
    struct ExitState {
        ids: Vec<usize>,
    }
    fn exit_view(s: &ExitState, _: &mut Cx<ExitState>) -> El {
        col().key("root").w_full().h_full().children(s.ids.iter().map(|&i| {
            col()
                .key(format!("item:{i}"))
                .h(20.0)
                .exit_delay(0.5)
                .child(text(format!("Item {i}")))
        }))
    }

    let mut rt = Runtime::new(
        ExitState { ids: (0..12).collect() },
        exit_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    // Drop the top 4 items with an exit delay and add 4 new items so `tree` holds both
    // exiting slots and non-preorder present slots.
    rt.update(|s, tx| {
        s.ids = (4..16).collect();
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_exiting(), "expected exiting slots before release_hidden");
    let exiting_before = rt.tree.exiting_count();

    rt.core_mut().release_hidden();
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0);
    assert_eq!(rt.commit.layout.live_count(), 0);
    assert_eq!(rt.tree.exiting_count(), exiting_before);

    // A discarded measure pass must roll `tree` back and leave `commit.layout` empty again.
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    rt.core_mut().discard_measured(measured);
    assert_eq!(
        rt.commit.layout.storage_stats().slot_capacity,
        0,
        "discard_measured after release_hidden must keep layout store empty"
    );
    assert_eq!(rt.commit.layout.live_count(), 0);
    assert_eq!(rt.tree.exiting_count(), exiting_before);

    // Revive one exiting item and shift the rest on reopen.
    rt.update(|s, tx| {
        s.ids = vec![1, 6, 7, 8, 20, 21];
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());
    assert!(rt.tree.find_present_slot(|n| n.key.as_deref() == Some("item:1")).is_some());
    assert!(rt.tree.find_present_slot(|n| n.key.as_deref() == Some("item:21")).is_some());
}
