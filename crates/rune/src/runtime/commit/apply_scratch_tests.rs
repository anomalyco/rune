//! Unit tests for `RuntimeCore::sync_virtual_scroll_owners`: nested `.virtual_rows` inside an
//! inner scrollport preserves outer `VirtualScrollOwner::Single`, while two direct sibling or
//! un-scrolled nested `.virtual_rows` sharing the same viewport still produce `Invalid`.

use super::*;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, text};

const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
const ROW_BG: Color = Color {
    r: 0.15,
    g: 0.20,
    b: 0.28,
    a: 1.0,
};

fn settle<S>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
}

fn node_id_by_key<S>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
        .id
}

#[test]
fn nested_virtual_rows_inside_inner_scroller_preserves_outer_owner_and_sibling_lists_invalidate() {
    // 1. Nested `.virtual_rows` inside an inner `.scroll(...)` binds to its nearest enclosing
    //    `inner-scroll` without clobbering `outer-scroll`'s `VirtualScrollOwner::Single`.
    let mut rt_nested_scrollers = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let outer_list = col()
                .key("outer-list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    30,
                    64.0,
                    |_: &(), i| format!("o-{i}").into(),
                    |_: &(), i| {
                        if i == 0 {
                            let inner_list = col()
                                .key("inner-list")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    30,
                                    20.0,
                                    |_: &(), j| format!("in-{j}").into(),
                                    |_: &(), j| {
                                        el().size(160.0, 20.0)
                                            .fill(ROW_BG)
                                            .child(text(format!("inner {j}")))
                                    },
                                );
                            col().key("card-0").size(180.0, 64.0).child(
                                col()
                                    .key("inner-scroll")
                                    .size(180.0, 48.0)
                                    .scroll(ScrollSpec::default())
                                    .child(inner_list),
                            )
                        } else {
                            el().size(180.0, 64.0)
                                .fill(ROW_BG)
                                .child(text(format!("outer {i}")))
                        }
                    },
                );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("outer-scroll")
                    .size(220.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(outer_list),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_nested_scrollers);

    let outer_scroll_id = node_id_by_key(&rt_nested_scrollers, "outer-scroll");
    let outer_list_id = node_id_by_key(&rt_nested_scrollers, "outer-list");
    let inner_scroll_id = node_id_by_key(&rt_nested_scrollers, "inner-scroll");
    let inner_list_id = node_id_by_key(&rt_nested_scrollers, "inner-list");

    assert!(
        matches!(
            rt_nested_scrollers.core().commit.virtual_scroll_owner(outer_scroll_id),
            Some(VirtualScrollOwner::Single { list_id, .. }) if *list_id == outer_list_id
        ),
        "inner scroller's nested virtual_rows must not overwrite outer VirtualScrollOwner::Single, got {:?}",
        rt_nested_scrollers
            .core()
            .commit
            .virtual_scroll_owner(outer_scroll_id),
    );
    assert!(
        matches!(
            rt_nested_scrollers.core().commit.virtual_scroll_owner(inner_scroll_id),
            Some(VirtualScrollOwner::Single { list_id, .. }) if *list_id == inner_list_id
        ),
        "inner scroller must own its own VirtualScrollOwner::Single, got {:?}",
        rt_nested_scrollers
            .core()
            .commit
            .virtual_scroll_owner(inner_scroll_id),
    );

    // 2. Two direct sibling `.virtual_rows` sharing the SAME nearest scrollport produce `Invalid`.
    let mut rt_siblings = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let mk = |k: &'static str| {
                col()
                    .key(k)
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        20,
                        24.0,
                        |_: &(), i| format!("r-{i}").into(),
                        |_: &(), i| el().size(180.0, 24.0).child(text(format!("{i}"))),
                    )
            };
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("shared-scroll")
                    .size(220.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(mk("list-a"))
                    .child(mk("list-b")),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_siblings);

    let shared_scroll_id = node_id_by_key(&rt_siblings, "shared-scroll");
    assert_eq!(
        rt_siblings
            .core()
            .commit
            .virtual_scroll_owner(shared_scroll_id),
        Some(&VirtualScrollOwner::Invalid),
        "two direct sibling virtual_rows under the same scrollport must produce Invalid",
    );

    // 3. A nested `.virtual_rows` WITHOUT an intervening inner `.scroll(...)` still shares the
    //    outer scrollport and produces `Invalid`.
    let mut rt_unwrapped_nested = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let outer_list = col()
                .key("nested-outer")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    10,
                    60.0,
                    |_: &(), i| format!("no-{i}").into(),
                    |_: &(), i| {
                        if i == 0 {
                            col()
                                .key("nested-inner")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    10,
                                    20.0,
                                    |_: &(), j| format!("ni-{j}").into(),
                                    |_: &(), j| el().size(160.0, 20.0).child(text(format!("{j}"))),
                                )
                        } else {
                            el().size(180.0, 30.0).child(text(format!("{i}")))
                        }
                    },
                );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("no-inner-scroll")
                    .size(220.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(outer_list),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_unwrapped_nested);

    let no_inner_scroll_id = node_id_by_key(&rt_unwrapped_nested, "no-inner-scroll");
    assert_eq!(
        rt_unwrapped_nested
            .core()
            .commit
            .virtual_scroll_owner(no_inner_scroll_id),
        Some(&VirtualScrollOwner::Invalid),
        "nested virtual_rows without an inner scroller must still produce Invalid",
    );
}
