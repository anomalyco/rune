use std::borrow::Cow;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, row};

const ROW_H: f32 = 20.0;
const VIEW_H: f32 = 200.0;

struct S {
    selected: Option<usize>,
    named: bool,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let mut list = col().key("rows").w_full().growth(GrowthSpec::default()).reveal_selected(true).virtual_rows(
        500,
        ROW_H,
        |_: &S, i| Cow::Owned(format!("r{i}")),
        |s: &S, i| row().w_full().h(ROW_H).focus_selected(s.selected == Some(i)),
    );
    if s.named {
        let key = s.selected.map(|i| format!("r{i}"));
        list = list.virtual_selected_row(key.as_deref());
    }
    col().w_full().h_full().child(col().key("list").w_full().h(VIEW_H).scroll(ScrollSpec { stick_bottom: false }).child(list))
}

fn settle(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() { break; }
    }
}

/// Row `key`'s rect, when it is built.
fn rect(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn shown(rt: &Runtime<S>, key: &str) -> bool {
    rect(rt, key).is_some_and(|r| r[1] >= -0.5 && r[1] + r[3] <= VIEW_H + 0.5)
}

#[test]
fn a_named_selected_row_scrolls_into_view_when_it_changes() {
    let mut rt = Runtime::new(S { selected: Some(0), named: true }, view, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(shown(&rt, "r0"));
    assert!(rect(&rt, "r300").is_none(), "a row far below isn't built");
    rt.update(|s, _| s.selected = Some(300));
    settle(&mut rt);
    assert!(shown(&rt, "r300"), "{:?}", rect(&rt, "r300"));
    rt.update(|s, _| s.selected = Some(2));
    settle(&mut rt);
    assert!(shown(&rt, "r2"), "{:?}", rect(&rt, "r2"));
}

#[test]
fn an_unchanged_selection_leaves_the_scroll_to_the_reader() {
    let mut rt = Runtime::new(S { selected: Some(1), named: true }, view, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_into_view("r200"));
    settle(&mut rt);
    assert!(shown(&rt, "r200"));
    assert!(!shown(&rt, "r1"));
    rt.update(|s, _| s.named = true);
    settle(&mut rt);
    assert!(shown(&rt, "r200"), "the same selected row doesn't pull the list back");
}

#[test]
fn without_a_named_row_reveal_selected_still_does_nothing() {
    let mut rt = Runtime::new(S { selected: Some(0), named: false }, view, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|s, _| s.selected = Some(300));
    settle(&mut rt);
    assert!(rect(&rt, "r300").is_none());
}
