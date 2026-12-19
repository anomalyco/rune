//! Regression tests for reusing `remount_spine` and `remount_old_to_new` scratch buffers
//! across scroll remounts and shrinking them on `rest()`.

use std::borrow::Cow;

use crate::el::{GrowthSpec, col, row, text};
use crate::runtime::Runtime;
use crate::{Cx, El, Env, ScrollSpec};

#[test]
fn scroll_remount_reuses_spine_and_old_to_new_scratch_and_rest_shrinks_them() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                1_000,
                28.0,
                |_: &(), i| Cow::Owned(format!("r{i}")),
                |_: &(), i| row().w_full().h(28.0).child(text(format!("Row {i}")).key("lbl")),
            );
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new((), view, (320.0, 224.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {}

    // Warm up scratch capacity past both upper and lower OVERSCAN buffers so mounted row count stabilizes.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 600.0);
    });
    rt.frame(1.0 / 60.0);
    for _ in 0..8 {
        rt.wheel(160.0, 112.0, -84.0);
        rt.frame(1.0 / 120.0);
    }
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {}
    let spine_buf0 = (
        rt.commit.memo_reuse.remount_spine.as_ptr(),
        rt.commit.memo_reuse.remount_spine.capacity(),
    );
    let map_buf0 = (
        rt.commit.memo_reuse.remount_old_to_new.as_ptr(),
        rt.commit.memo_reuse.remount_old_to_new.capacity(),
    );
    assert!(spine_buf0.1 >= rt.tree.nodes.len());
    assert!(map_buf0.1 >= rt.tree.nodes.len());
    assert!(rt.commit.memo_reuse.remount_spine.is_empty());
    assert!(rt.commit.memo_reuse.remount_old_to_new.is_empty());

    let remounts_before = rt.stats.remounts;
    for _ in 0..12 {
        rt.wheel(160.0, 112.0, -56.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(
            (
                rt.commit.memo_reuse.remount_spine.as_ptr(),
                rt.commit.memo_reuse.remount_spine.capacity(),
            ),
            spine_buf0,
            "remount_spine must reuse its heap buffer without reallocating across scroll frames"
        );
        assert_eq!(
            (
                rt.commit.memo_reuse.remount_old_to_new.as_ptr(),
                rt.commit.memo_reuse.remount_old_to_new.capacity(),
            ),
            map_buf0,
            "remount_old_to_new must reuse its heap buffer without reallocating across scroll frames"
        );
    }
    assert!(rt.stats.remounts > remounts_before);

    // Rest shrinks oversized scratch buffers back to their resting floor.
    rt.commit.memo_reuse.remount_spine.reserve(4096);
    rt.commit.memo_reuse.remount_old_to_new.reserve(4096);
    assert!(rt.commit.memo_reuse.remount_spine.capacity() >= 4096);
    assert!(rt.commit.memo_reuse.remount_old_to_new.capacity() >= 4096);
    rt.core_mut().rest();
    assert!(rt.commit.memo_reuse.remount_spine.capacity() <= 64);
    assert!(rt.commit.memo_reuse.remount_old_to_new.capacity() <= 64);
}
#[test]
fn remount_growth_reserves_spine_and_old_to_new_for_post_emit_node_count() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                1_000,
                28.0,
                |_: &(), i| Cow::Owned(format!("r{i}")),
                |_: &(), i| row().w_full().h(28.0).child(text(format!("Row {i}")).key("lbl")),
            );
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new((), view, (320.0, 224.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {}

    // Jump from y=0 (lower overscan only) into the middle (both upper and lower overscan), growing
    // post-emit `nodes.len()` past `old_len` in a single remount.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 600.0);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.commit.memo_reuse.remount_spine.capacity() >= rt.tree.nodes.len(),
        "remount_spine capacity ({}) must cover post-emit nodes.len() ({})",
        rt.commit.memo_reuse.remount_spine.capacity(),
        rt.tree.nodes.len()
    );
    assert!(
        rt.commit.memo_reuse.remount_old_to_new.capacity() >= rt.tree.nodes.len(),
        "remount_old_to_new capacity ({}) must cover post-emit nodes.len() ({})",
        rt.commit.memo_reuse.remount_old_to_new.capacity(),
        rt.tree.nodes.len()
    );
    assert!(rt.commit.memo_reuse.remount_spine.is_empty());
    assert!(rt.commit.memo_reuse.remount_old_to_new.is_empty());
}
