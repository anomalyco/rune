//! Tab into a scrolled view: the run of stops Tab reaches, and every scrolled view around them.

use super::*;
use crate::{Mods, col, el};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send<S: 'static>(rt: &mut Runtime<S>, key: Key, shift: bool) {
    rt.key(KeyEvent { key, mods: Mods { shift, ..Mods::default() } });
    rt.frame(0.0);
}

struct Ordered;

/// The view's first stop comes first in the order (`tab_index(1)`), its other after a stop
/// outside it (`tab_index(2)`).
fn ordered_view(_: &Ordered, cx: &mut Cx<Ordered>) -> El {
    cx.tab_into_view();
    col().size(300.0, 200.0)
        .child(col().key("view").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().key("in_first").tab_index(1).focusable(true).w_full().h(40.0))
            .child(el().key("in_default").focusable(true).w_full().h(40.0)))
        .child(el().key("outside").tab_index(2).focusable(true).size(80.0, 20.0))
}

#[test]
fn tab_into_a_view_never_jumps_back_to_a_stop_of_it_earlier_in_the_order() {
    let mut rt = Runtime::new(Ordered, ordered_view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut seen = Vec::new();
    for _ in 0..3 {
        send(&mut rt, Key::Tab, false);
        seen.push(focused_key(&rt).unwrap_or_default());
    }
    assert_eq!(seen, ["in_first", "outside", "in_default"], "Tab reaches every stop");
    rt.update(|_, tx| tx.focus("outside", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("in_first"), "and so does Shift+Tab");
}

struct Nested;

/// A list scrolled inside a page that can't scroll: rows above the list are inside the page.
fn nested_view(_: &Nested, cx: &mut Cx<Nested>) -> El {
    cx.tab_into_view();
    nested_layout()
}

fn nested_layout() -> El {
    col().size(300.0, 460.0)
        .child(el().key("before").focusable(true).size(80.0, 20.0))
        .child(col().key("page").w_full().h(400.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(150.0))
            .child(col().key("list").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
                .children((0..10).map(|i| el().key(format!("row{i}")).focusable(true).w_full().h(40.0)))))
        .child(el().key("after").focusable(true).size(80.0, 20.0))
}

#[test]
fn tab_into_a_nested_scrolled_view_starts_at_a_stop_the_inner_view_shows() {
    let mut rt = Runtime::new(Nested, nested_view, (300.0, 460.0), Env::new(false, 1.0));
    rt.frame(0.0);
    // Rows 3 and 4 in the list, 5 half.
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row3"), "not row0, inside the page but above the list");
    rt.update(|_, tx| tx.focus("after", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, true);
    assert_eq!(focused_key(&rt).as_deref(), Some("row5"), "not row9, inside the page but below the list");
}

fn plain_view(_: &Nested, _: &mut Cx<Nested>) -> El {
    nested_layout()
}

/// Without `Cx::tab_into_view`, Tab follows the order alone: into the list at its first row,
/// however far above what the list shows.
#[test]
fn by_default_tab_into_a_scrolled_view_takes_its_first_stop() {
    let mut rt = Runtime::new(Nested, plain_view, (300.0, 460.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_key_to("row3", 0.0));
    for _ in 0..3 { rt.frame(0.0); }
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    send(&mut rt, Key::Tab, false);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
}
