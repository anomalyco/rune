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
    assert!(v.set_sticky_headers(Some(Rc::from([0, 40, 41, 200]))));
    assert!(!v.set_sticky_headers(Some(Rc::from([0, 40, 41, 200]))));

    assert!(v.is_sticky_header(0));
    assert!(v.is_sticky_header(40));
    assert!(!v.is_sticky_header(1));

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
    assert_eq!(v.pinned_header, None);
    assert!(v.is_mounted(0));
    assert!(!v.is_mounted(25));

    // Range starting inside section 0 pins header 0.
    v.place(15..35);
    assert_eq!(v.pinned_header, Some(0));
    assert!(v.is_mounted(0));
    assert!(!v.is_mounted(14));
    assert_eq!(v.mounted_indices().next(), Some(0));

    // Range starting exactly on header 40 needs no pinned header above it.
    v.place(40..60);
    assert_eq!(v.pinned_header, None);

    // Range starting inside section 41 pins header 41.
    v.place(50..80);
    assert_eq!(v.pinned_header, Some(41));
    assert!(v.is_mounted(41));
    assert!(!v.is_mounted(40));
    assert!(!v.is_mounted(0));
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
