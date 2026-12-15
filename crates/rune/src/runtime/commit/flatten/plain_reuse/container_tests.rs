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