use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Item(&'static str, u32);

fn part(module: &'static str, items: &'static [Item]) -> Part<Item> {
    Part { module, items }
}

#[test]
fn orders_by_module_then_own_order() {
    let parts = [
        part("app::b", &[Item("b1", 0), Item("b2", 0)]),
        part("app::a", &[Item("a1", 0)]),
    ];
    let names: Vec<_> = collect(&parts).iter().map(|i| i.0).collect();
    assert_eq!(names, ["a1", "b1", "b2"]);
}

#[test]
fn empty_slice_is_empty() {
    assert!(collect::<Item>(&[]).is_empty());
}

#[test]
fn merge_joins_by_name_and_keeps_footer_last() {
    let own = [Item("one", 1), Item("two", 2), Item("footer", 9)];
    let more = [Item("two", 20), Item("new", 5)];
    let out = merge(&own, &more, |i| i.0, |o, m| o.1 += m.1);
    assert_eq!(out, [Item("one", 1), Item("two", 22), Item("new", 5), Item("footer", 9)]);
}

#[test]
fn merge_into_empty_own() {
    let out = merge(&[], &[Item("x", 1)], |i| i.0, |_, _| {});
    assert_eq!(out, [Item("x", 1)]);
}

#[test]
fn merge_joins_matching_footer_item_without_duplicating() {
    let own = [Item("one", 1), Item("footer", 9)];
    let more = [Item("footer", 10), Item("new", 5), Item("footer", 20)];
    let out = merge(&own, &more, |i| i.0, |o, m| o.1 += m.1);
    assert_eq!(out, [Item("one", 1), Item("new", 5), Item("footer", 39)]);

    // When `own` already contains an earlier item with the same name as the footer,
    // `more` joins the first matching entry in `own` and leaves the footer intact.
    let dup_own = [Item("footer", 1), Item("mid", 2), Item("footer", 9)];
    let dup_more = [Item("footer", 10), Item("new", 3)];
    let dup_out = merge(&dup_own, &dup_more, |i| i.0, |o, m| o.1 += m.1);
    assert_eq!(
        dup_out,
        [Item("footer", 11), Item("mid", 2), Item("new", 3), Item("footer", 9)]
    );
}

#[test]
fn merge_into_single_item_own_joins_and_inserts_before_sole_footer() {
    let own = [Item("footer", 9)];
    let more = [Item("first", 1), Item("footer", 10), Item("second", 2)];
    let out = merge(&own, &more, |i| i.0, |o, m| o.1 += m.1);
    assert_eq!(out, [Item("first", 1), Item("second", 2), Item("footer", 19)]);

    let only_footer = merge(&own, &[Item("footer", 4)], |i| i.0, |o, m| o.1 += m.1);
    assert_eq!(only_footer, [Item("footer", 13)]);
}
