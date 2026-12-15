use crate::el::pool;
use crate::{Cx, El, Env, Runtime, col, row, text};

#[test]
fn plain_container_batches_reused_sibling_recycling_into_one_pool_borrow() {
    struct S {
        tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let dirty_label = format!("dirty-cell-payload-tick-{:04}", s.tick);
        col().key("root").size(400.0, 200.0).child(
            row().key("grid-row").w_full().h(28.0).children((0..32).map(|c| {
                if c == 17 {
                    row()
                        .key(format!("c{c}"))
                        .w(12.0)
                        .h(24.0)
                        .child(text(dirty_label.as_str()))
                } else {
                    row()
                        .key(format!("c{c}"))
                        .w(12.0)
                        .h(24.0)
                        .child(text("steady-cell-payload-beyond-inline-22b"))
                }
            })),
        )
    }

    pool::clear_pool();
    let mut rt = Runtime::new(S { tick: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    pool::reset_pool_park_borrows();
    super::super::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);

    assert_eq!(super::super::plain_slot_reuse_hits(), 31);
    assert!(
        pool::pool_park_borrows() <= 6,
        "expected batched container recycle instead of 31 per-sibling borrows, got {}",
        pool::pool_park_borrows()
    );
}
#[test]
fn keyed_plain_reuse_resyncs_cursor_after_head_churn_and_swap() {
    use crate::runtime::commit::flatten::plain_reuse::{
        plain_slot_reuse_hits, reset_plain_slot_reuse_hits,
    };

    #[derive(Clone)]
    struct Item {
        key: String,
        label: String,
    }
    struct S {
        items: Vec<Item>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().children(s.items.iter().map(|it| {
            row()
                .key(it.key.as_str())
                .w_full()
                .h(24.0)
                .child(text(it.label.as_str()))
                .child(text("tag"))
        }))
    }

    let items: Vec<Item> = (0..32)
        .map(|i| Item {
            key: format!("c-{i}"),
            label: format!("row-{i}"),
        })
        .collect();
    let mut rt = Runtime::new(S { items }, view, (400.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.items.remove(3);
        s.items.insert(
            1,
            Item {
                key: "c-new".into(),
                label: "inserted".into(),
            },
        );
        s.items.swap(0, 5);
        s.items[2].label = "mutated".into();
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // Of 32 rows, only 1 is inserted and 1 is mutated (1 unchanged child); the remaining 30
    // unchanged rows (including swapped head rows and all 26 trailing rows) must hit plain_reuse.
    let hits = plain_slot_reuse_hits();
    assert!(
        hits >= 29,
        "expected cursor resync to plain-reuse unchanged head/trailing rows, got {hits} hits"
    );

    // Verify exact layout parity against a fresh runtime with the same final state.
    let fresh_items = rt.state.items.clone();
    let mut fresh = Runtime::new(S { items: fresh_items }, view, (400.0, 800.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    assert_eq!(rt.core().tree.nodes.len(), fresh.core().tree.nodes.len());
    for (a, b) in rt.core().tree.nodes.iter().zip(fresh.core().tree.nodes.iter()) {
        assert_eq!(a.path, b.path);
        assert_eq!(a.local, b.local, "local mismatch at {}", a.path);
        assert_eq!(a.target, b.target, "target mismatch at {}", a.path);
    }
}
#[test]
fn unchanged_deferred_offscreen_text_preserves_plain_reuse_proof() {
    use super::super::{plain_slot_reuse_hits, reset_plain_slot_reuse_hits};

    const ROWS: usize = 96;
    struct S {
        hdr_tick: u32,
        row_tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(crate::ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    let lbl = if i == 0 {
                        format!("hdr-{}", s.hdr_tick)
                    } else {
                        format!("row-{i:03}")
                    };
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(lbl))
                        .child(text(format!("rev-{}", s.row_tick)))
                }))),
        )
    }

    let mut rt = Runtime::new(
        S {
            hdr_tick: 0,
            row_tick: 0,
        },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Commit 1: mutate offscreen row text so `defer_shape_at_scale` skips shape_key hashing.
    rt.update(|s, tx| {
        s.row_tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // Commit 2: rebuild with offscreen rows UNCHANGED (only header row 0 mutates). All offscreen
    // deferred rows with un-keyed shapes must still hit `plain_reuse` cleanly.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.hdr_tick = 1;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);

    #[cfg(not(feature = "baseline-taffy"))]
    assert!(
        plain_slot_reuse_hits() >= 90,
        "unchanged deferred rows must hit plain_reuse even with deferred shape_key (got {} hits)",
        plain_slot_reuse_hits()
    );
}