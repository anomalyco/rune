use super::*;
use crate::{col, el};

#[test]
fn stuck_cover_sees_painted_header_after_holds_drop_and_header_loses_sticky() {
    #[derive(Clone)]
    struct State {
        header_sticky: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut hdr = el().key("hdr").w_full().h(36.0);
        if s.header_sticky {
            hdr = hdr.sticky_top(0.0);
        }
        // A second sticky node at the bottom keeps `tree.has_sticky == true` even after `hdr`
        // drops `.sticky_top()` in a commit before the next paint runs.
        let mut list = col().w_full().child(hdr);
        for i in 0..12 {
            list = list.child(el().key(format!("row-{i}")).w_full().h(40.0));
        }
        list = list.child(el().key("footer").w_full().h(20.0).sticky_bottom(0.0));
        col()
            .key("vp")
            .size(200.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let mut rt = Runtime::new(State { header_sticky: true }, view, (200.0, 160.0), Env::default());
    rt.frame(0.0);

    // Scroll down so `hdr` is painted stuck at the top (`scroll.stuck[hdr][1] > 0.0`).
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt.frame(1.0 / 60.0);

    let vp_id = rt.node("vp").unwrap().id;
    let vp_path = rt.node("vp").unwrap().path.clone();
    let hdr_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("hdr")).unwrap();
    assert!(rt.core().scroll.stuck[hdr_idx][1] > 0.0, "hdr must have positive painted stuck_y");
    let cover_before = rt.core().stuck_cover(&vp_path, None, "row-1").unwrap();
    assert!((cover_before - 36.0).abs() < 0.5, "expected 36pt stuck cover, got {cover_before}");

    // Drop holds and remove `sticky_top` from `hdr`, then immediately reveal `row-1` (`y = 76..116`).
    // During `frame`, `commit` drops `hdr`'s sticky flag, `apply_scroll_requests` calls
    // `drop_scroll_holds()`, and `reveal_row` calls `stuck_cover_for` before the next paint runs.
    // `StickyIndex::painted` must still include `hdr` so `stuck_cover_for` clears the 36pt cover
    // (scrolling to `76 - 36 = 40`, not `76`) and matches the full-tree scan debug_assert.
    rt.core_mut().drop_scroll_holds();
    let cover_after_drop = rt.core().stuck_cover(&vp_path, None, "row-1").unwrap();
    assert!((cover_after_drop - 36.0).abs() < 0.5, "cover must survive drop_scroll_holds");

    rt.update(|s, tx| {
        s.header_sticky = false;
        tx.instant();
        tx.scroll_into_view("row-1");
    });
    rt.frame(1.0 / 60.0);
    let off_after = rt.scroll.scrolls[&vp_id].offset;
    assert!(
        (off_after - 40.0).abs() < 1.0,
        "reveal must clear the 36pt painted stuck header even after hdr lost sticky (offset={off_after})"
    );
}

#[test]
fn sticky_index_shrink_to_fit_reclaims_peak_capacity() {
    let mut ix = StickyIndex::default();
    ix.indices = (0..128).collect();
    ix.painted = (0..128).collect();
    ix.indices.clear();
    ix.painted.clear();
    ix.shrink_to_fit();
    assert!(ix.indices.capacity() <= 16);
    assert!(ix.painted.capacity() <= 16);
}

#[test]
fn sticky_index_stays_sorted_while_older_sticky_exits() {
    fn view(second: &bool, _: &mut Cx<bool>) -> El {
        let hdr = if *second {
            el().key("hdr-b").w_full().h(32.0).sticky_top(0.0)
        } else {
            el().key("hdr-a").w_full().h(32.0).sticky_top(0.0)
        };
        let mut list = col().w_full().child(hdr);
        for i in 0..8 {
            list = list.child(el().key(format!("row-{i}")).w_full().h(40.0));
        }
        col()
            .key("vp")
            .size(200.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let mut rt = Runtime::new(false, view, (200.0, 160.0), Env::default());
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);

    let core = rt.core();
    let hdr_a = core.tree.find_slot(|n| n.key.as_deref() == Some("hdr-a")).unwrap();
    let hdr_b = core.tree.find_present_slot(|n| n.key.as_deref() == Some("hdr-b")).unwrap();
    assert!(hdr_a < hdr_b, "exiting hdr-a ({hdr_a}) should precede incoming hdr-b ({hdr_b})");
    let indices = core
        .scroll
        .sticky_nodes
        .indices_for(core.tree.nodes_gen(), &core.tree)
        .expect("sticky index must be fresh");
    assert_eq!(indices, &[hdr_a, hdr_b]);

    let mut seen = Vec::new();
    core.for_each_sticky_candidate(Some(hdr_a), |j| seen.push(j));
    assert!(seen.contains(&hdr_b), "candidate scan past {hdr_a} missed {hdr_b}: {seen:?}");
}