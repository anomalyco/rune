//! Unit tests for `VirtualList` sticky header bookkeeping and `memo` invalidation.
use std::rc::Rc;

use super::*;
use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, text};

#[test]
fn virtual_list_pinned_header_and_section_bounds() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_gap(4.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_height("r0", 30.0);
    v.set_height("r40", 30.0);
    v.set_height("r41", 30.0);
    assert!(v.set_sticky_headers(Some(Rc::from([(0, 0), (40, 0), (41, 0), (200, 0)]))));
    assert!(!v.set_sticky_headers(Some(Rc::from([(0, 0), (40, 0), (41, 0), (200, 0)]))));

    assert!(v.is_sticky_header(0));
    assert!(v.is_sticky_header(40));
    assert!(!v.is_sticky_header(1));
    assert_eq!(v.sticky_header_depth(0), Some(0));
    assert_eq!(v.sticky_header_depth(1), None);

    // Section 0 spans rows 0..40; section_end(0) == row_end(40).
    assert_eq!(v.section_end(0), Some(v.row_end(40)));
    // Empty section at 40 (next header at 41): section_end(40) == row_end(41) == prefix(40) + 30.
    assert_eq!(v.section_end(40), Some(v.prefix(40) + 30.0));
    // Final valid section at 41 (index 200 is out-of-bounds and ignored): runs to end of list.
    assert_eq!(v.section_end(41), Some(v.row_end(100)));
    assert_eq!(v.section_end(1), None);
    assert_eq!(v.section_end(200), None);

    // Range starting at 0 needs no out-of-window pinned header.
    v.place(0..20);
    assert!(v.pinned_headers.is_empty());
    assert!(v.is_mounted(0));
    assert!(!v.is_mounted(25));

    // Range starting inside section 0 pins header 0.
    v.place(15..35);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);
    assert!(v.is_mounted(0));
    assert!(!v.is_mounted(14));
    assert_eq!(v.mounted_indices().next(), Some(0));

    // Range starting exactly on header 40 needs no pinned header above it.
    v.place(40..60);
    assert!(v.pinned_headers.is_empty());

    // Range starting inside section 41 pins header 41.
    v.place(50..80);
    assert_eq!(v.pinned_headers.as_slice(), &[41]);
    assert!(v.is_mounted(41));
    assert!(!v.is_mounted(40));
    assert!(!v.is_mounted(0));
}

#[test]
fn multi_depth_section_bounds_pinned_chain_and_zero_alloc_inline() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136, "Node must remain strictly 136 bytes");
    }

    // Builder normalization: unsorted input, duplicate rows keep shallowest depth, empty clears.
    let e_levels = col().virtual_sticky_header_levels([(20, 2), (0, 0), (10, 2), (10, 1), (5, 1)]);
    assert_eq!(
        e_levels.cold.virtual_sticky_headers.as_deref(),
        Some(&[(0, 0), (5, 1), (10, 1), (20, 2)][..])
    );
    let e_cleared = e_levels.virtual_sticky_header_levels([]);
    assert_eq!(e_cleared.cold.virtual_sticky_headers, None);

    // Shorthand `El::virtual_sticky_headers` remains depth 0.
    let e_flat = col().virtual_sticky_headers([40, 0, 40, 10]);
    assert_eq!(
        e_flat.cold.virtual_sticky_headers.as_deref(),
        Some(&[(0, 0), (10, 0), (40, 0)][..])
    );

    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_gap(4.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    let levels: Rc<[(usize, u8)]> = Rc::from([
        (0, 0),
        (5, 1),
        (10, 2),
        (20, 2),
        (30, 1),
        (35, 2),
        (50, 0),
        (55, 1),
    ]);
    assert!(v.set_sticky_headers(Some(levels)));

    // Depth-0 section 0 spans all child depths until next depth-0 header at 50.
    assert_eq!(v.section_end(0), Some(v.row_end(50)));
    // Depth-1 section 5 spans depth-2 children 10 & 20 until sibling depth-1 at 30.
    assert_eq!(v.section_end(5), Some(v.row_end(30)));
    // Depth-2 section 10 ends at sibling depth-2 header 20.
    assert_eq!(v.section_end(10), Some(v.row_end(20)));
    // Depth-2 section 20 ends at parent sibling depth-1 header 30.
    assert_eq!(v.section_end(20), Some(v.row_end(30)));
    // Depth-1 section 30 and its depth-2 child 35 both end at depth-0 sibling 50.
    assert_eq!(v.section_end(30), Some(v.row_end(50)));
    assert_eq!(v.section_end(35), Some(v.row_end(50)));
    // Final sections run to end of list.
    assert_eq!(v.section_end(50), Some(v.row_end(100)));
    assert_eq!(v.section_end(55), Some(v.row_end(100)));

    // Active ancestor chains for in-range headers.
    assert_eq!(v.sticky_ancestors(0).as_slice(), &[]);
    assert_eq!(v.sticky_ancestors(5).as_slice(), &[0]);
    assert_eq!(v.sticky_ancestors(10).as_slice(), &[0, 5]);
    assert_eq!(v.sticky_ancestors(20).as_slice(), &[0, 5]);
    assert_eq!(v.sticky_ancestors(30).as_slice(), &[0]);
    assert_eq!(v.sticky_ancestors(35).as_slice(), &[0, 30]);
    assert_eq!(v.sticky_ancestors(50).as_slice(), &[]);
    assert_eq!(v.sticky_ancestors(55).as_slice(), &[50]);

    // Pinned header chains across every transition (including range.start landing on headers).
    v.place(0..15);
    assert_eq!(v.pinned_headers.as_slice(), &[]);

    v.place(3..15);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);

    // Landing on depth-1 header 5 still pins enclosing depth-0 ancestor 0.
    v.place(5..15);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);
    assert_eq!(v.pinned_headers.heap_bytes(), 0);

    // Zero heap allocation for 0, 1, and 2 pinned levels (including Mounted::of & mounted_indices).
    v.place(8..15);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 5]);
    assert_eq!(v.pinned_headers.heap_bytes(), 0);
    let allocs0 = crate::tooling::test_alloc::allocs();
    let computed = v.compute_pinned_headers();
    let cloned = computed.clone();
    let mounted_snap = Mounted::of(&v);
    let count: usize = v.mounted_indices().count();
    assert_eq!(
        crate::tooling::test_alloc::allocs() - allocs0,
        0,
        "0-2 pinned header levels must allocate zero heap bytes"
    );
    assert_eq!(cloned.as_slice(), &[0, 5]);
    assert_eq!(count, 2 + 7);
    drop(mounted_snap);

    // Landing on depth-2 header 10 pins [0, 5] while 10 is in range.
    v.place(10..25);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 5]);

    // Inside depth-2 section 10 pins all 3 levels [0, 5, 10], spilling cleanly to Box<[usize]>.
    v.place(15..25);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 5, 10]);
    assert_eq!(v.pinned_headers.heap_bytes(), 3 * std::mem::size_of::<usize>());
    assert_eq!(v.mounted_indices().take(4).collect::<Vec<_>>(), vec![0, 5, 10, 15]);

    // Depth-2 sibling 20 replaces 10 while keeping [0, 5].
    v.place(20..35);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 5]);
    v.place(25..35);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 5, 20]);

    // Depth-1 sibling 30 clears both old depth-1 (5) and depth-2 (20), keeping [0].
    v.place(30..45);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);
    v.place(32..45);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 30]);
    v.place(40..60);
    assert_eq!(v.pinned_headers.as_slice(), &[0, 30, 35]);

    // Depth-0 sibling 50 clears the entire child stack.
    v.place(50..70);
    assert!(v.pinned_headers.is_empty());
    v.place(60..80);
    assert_eq!(v.pinned_headers.as_slice(), &[50, 55]);

    // Intervening non-sticky full-width grid row breaks all enclosing multi-depth sections.
    let full_rows: Rc<[GridFullRow]> = Rc::from([
        GridFullRow { item: 0, height: Some(30.0) },
        GridFullRow { item: 5, height: Some(24.0) },
        GridFullRow { item: 12, height: Some(24.0) }, // non-sticky section break!
        GridFullRow { item: 20, height: Some(30.0) },
    ]);
    let mut g = VirtualList::default();
    g.set_estimate(64.0);
    g.set_keys((0..30).map(|i| format!("g{i}")).collect(), 0, None);
    assert!(g.set_grid_layout(4, Some(full_rows)));
    assert!(g.set_sticky_headers(Some(Rc::from([(0, 0), (5, 1), (20, 0)]))));
    // Header 0 (depth 0) is NOT ended by sticky child 5 (depth 1), but IS ended by non-sticky break 12.
    assert_eq!(g.section_end(0), Some(g.row_end(g.row_of_item(12))));
    assert_eq!(g.section_end(5), Some(g.row_end(g.row_of_item(12))));
    assert_eq!(g.section_end(20), Some(g.row_end(g.row_count())));
    // Inside section 5 before break 12: pins [0, 5].
    g.place(g.row_of_item(8)..g.row_count());
    assert_eq!(g.pinned_headers.as_slice(), &[0, 5]);
    // At or past non-sticky break 12 (before 20): no pinned headers.
    g.place(g.row_of_item(12)..g.row_count());
    assert!(g.pinned_headers.is_empty());
    g.place(g.row_of_item(15)..g.row_count());
    assert!(g.pinned_headers.is_empty());

    // Updating grid_full_rows AFTER set_sticky_headers also rebuilds precomputed breaks & parents.
    let mut g2 = VirtualList::default();
    g2.set_estimate(64.0);
    g2.set_keys((0..30).map(|i| format!("h{i}")).collect(), 0, None);
    assert!(g2.set_sticky_headers(Some(Rc::from([(0, 0), (5, 1), (14, 2), (20, 0)]))));
    let full_rows_2: Rc<[GridFullRow]> = Rc::from([
        GridFullRow { item: 0, height: Some(30.0) },
        GridFullRow { item: 5, height: Some(24.0) },
        GridFullRow { item: 10, height: Some(24.0) }, // non-sticky break between 5 and 14
        GridFullRow { item: 14, height: Some(20.0) },
        GridFullRow { item: 20, height: Some(30.0) },
    ]);
    assert!(g2.set_grid_layout(4, Some(full_rows_2)));
    assert_eq!(g2.section_end(0), Some(g2.row_end(g2.row_of_item(10))));
    assert_eq!(g2.section_end(5), Some(g2.row_end(g2.row_of_item(10))));
    assert_eq!(g2.section_end(14), Some(g2.row_end(g2.row_of_item(20))));
    // Header 14 starts after break 10, so it has no active ancestors across the break.
    assert!(g2.sticky_ancestors(14).is_empty());
    g2.place(g2.row_of_item(16)..g2.row_count());
    assert_eq!(g2.pinned_headers.as_slice(), &[14]);
}

#[test]
fn memo_reuse_detects_virtual_sticky_headers_changes() {
    struct State {
        headers: Vec<usize>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = memo("list", 0u8, || {
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    100,
                    20.0,
                    |_: &State, i| format!("r{i}").into(),
                    |_: &State, i| el().w_full().h(20.0).child(text(format!("Row {i}"))),
                )
                .virtual_overscan(0.25, 0.1)
        })
        .virtual_sticky_headers(s.headers.iter().copied());
        col().w_full().h_full().child(
            col().key("scroll").w(200.0).h(120.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut rt = Runtime::new(State { headers: Vec::new() }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 600.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(rt.elements().into_iter().all(|e| e.key.as_deref() != Some("r0")), "r0 unmounted without sticky headers");

    // Turning on virtual_sticky_headers on the memo root must immediately mount & pin r0.
    rt.update(|s, _| s.headers = vec![0, 50]);
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let r0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).expect("r0 pinned immediately");
    assert_eq!(r0.rect[1], 0.0);
}
