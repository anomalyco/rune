//! Stack-safety tests proving `O(1)` OS call-stack usage on deeply nested trees.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn run_on_small_stack(name: &str, f: impl FnOnce() + Send + 'static) {
    let handle = thread::Builder::new()
        .name(name.into())
        .stack_size(512 * 1024)
        .spawn(f)
        .expect("spawn 512 KiB worker");
    handle.join().expect("worker did not overflow 512 KiB stack");
}

#[test]
fn ten_thousand_deep_flex_tree_on_512k_stack() {
    run_on_small_stack("flex-10k", || {
        const DEPTH: usize = 10_000;
        let caller_tid = thread::current().id();
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);

        let mut st = LayoutStore::with_capacity(DEPTH + 2);
        st.begin_commit();
        let m = st.begin_children();
        let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_size(Size::new(length(10.0), length(5.0)));
        let (mut cur, _) = st.sync_node(0, 0, leaf_s, Some(1), false, m, false);
        for d in 1..=DEPTH {
            let m = st.begin_children();
            st.push_child(cur);
            let mut s = LayoutStyle::rune_base(if d % 2 == 0 { FlexDirection::Row } else { FlexDirection::Column });
            if d == DEPTH {
                s.set_padding_all(2.0);
            }
            cur = st.sync_node(d as u64, d as u32, s, None, false, m, false).0;
        }
        st.finish_flatten();

        // `!Send` `Rc<Cell<usize>>` closure must run on the exact same UI thread!
        st.compute_layout(cur, Size::MAX_CONTENT, move |inp, ctx, s| {
            assert_eq!(thread::current().id(), caller_tid);
            if ctx.is_some() {
                calls_ref.set(calls_ref.get() + 1);
            }
            compute_leaf_layout(inp, s, |_, _| Size::new(10.0, 5.0))
        });

        let rl = st.box_layout(cur);
        assert_eq!(rl.w, 14.0);
        assert_eq!(rl.h, 9.0);
        assert!(calls.get() >= 1);
    });
}

#[cfg(all(feature = "css-grid", feature = "block-layout"))]
#[test]
fn deep_nested_grid_and_block_and_absolute_and_hidden_on_512k_stack() {
    run_on_small_stack("mixed-deep", || {
        const DEPTH: usize = 2_000;
        let mut st = LayoutStore::with_capacity(DEPTH + 2);
        st.begin_commit();
        let m = st.begin_children();
        let mut leaf = LayoutStyle::rune_base(FlexDirection::Row);
        leaf.set_size(Size::new(length(20.0), length(10.0)));
        let (mut cur, _) = st.sync_node(0, 0, leaf, None, false, m, false);
        for d in 1..=DEPTH {
            let m = st.begin_children();
            st.push_child(cur);
            let mut s = LayoutStyle::rune_base(FlexDirection::Column);
            match d % 3 {
                0 => s.set_grid_column_tracks(&[GridTrack::auto()]),
                1 => s.set_display(Display::Block),
                _ => {
                    s.set_size(Size::new(length(20.0), length(10.0)));
                }
            }
            cur = st.sync_node(d as u64, d as u32, s, None, false, m, false).0;
        }
        st.finish_flatten();
        st.compute_layout(cur, Size::MAX_CONTENT, |inp, _, s| compute_leaf_layout(inp, s, |_, _| Size::ZERO));
        let rl = st.box_layout(cur);
        assert_eq!(rl.w, 20.0);
        assert_eq!(rl.h, 10.0);

        // Hide the entire 2,000-deep tree and verify iterative clear_hidden_subtree does not overflow.
        let mut hidden_root = st.style(cur).clone();
        hidden_root.set_hidden(true);
        st.set_style_and_mark_ancestors(cur, hidden_root, []);
        st.compute_layout(cur, Size::MAX_CONTENT, |inp, _, s| compute_leaf_layout(inp, s, |_, _| Size::ZERO));
        assert_eq!(st.box_layout(cur).w, 0.0);
    });

    // Deep nested absolute chain (2,000 deep).
    run_on_small_stack("abs-deep", || {
        const DEPTH: usize = 2_000;
        let mut st = LayoutStore::with_capacity(DEPTH + 2);
        st.begin_commit();
        let m = st.begin_children();
        let mut cur_s = LayoutStyle::rune_base(FlexDirection::Row);
        cur_s.set_size(Size::new(length(10.0), length(10.0)));
        cur_s.set_absolute_inset(Rect { left: length(1.0), right: auto(), top: length(1.0), bottom: auto() });
        let (mut cur, _) = st.sync_node(0, 0, cur_s, None, false, m, false);
        for d in 1..=DEPTH {
            let m = st.begin_children();
            st.push_child(cur);
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_size(Size::new(length(50.0), length(50.0)));
            if d < DEPTH {
                s.set_absolute_inset(Rect { left: length(0.0), right: auto(), top: length(0.0), bottom: auto() });
            }
            cur = st.sync_node(d as u64, d as u32, s, None, false, m, false).0;
        }
        st.finish_flatten();
        st.compute_layout(cur, Size::MAX_CONTENT, |inp, _, s| compute_leaf_layout(inp, s, |_, _| Size::ZERO));
        assert_eq!(st.box_layout(cur).w, 50.0);
    });
}