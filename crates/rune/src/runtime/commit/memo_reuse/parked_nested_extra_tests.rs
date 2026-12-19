//! Additional regressions for parked nested `virtual_rows` (`reveal_selected`, discarded
//! non-committing `content_height()` probes mutating shared `Deferred`, and `RowSource` drop).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::rc::Rc;

use super::tests::assert_same_tree;
use crate::{
    Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, Tracked, VirtualFill, col, region,
    region_with, row, text,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

#[test]
fn nested_virtual_list_reveal_selected_fails_closed() {
    struct St {
        use_region: bool,
        tab: usize,
        selected: Tracked<usize>,
    }
    fn view(s: &St, _: &mut Cx<St>) -> El {
        let sel = format!("b{}", *s.selected);
        let body = if s.tab == 0 {
            let pane = move || {
                col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col()
                        .key("tl")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_fill(VirtualFill::Eager)
                        .virtual_rows(
                            2,
                            20.0,
                            |_: &St, i| Cow::Owned(format!("m{i}")),
                            move |_: &St, i| {
                                if i == 1 {
                                    let sel_c = sel.clone();
                                    region_with("msg", sel_c.clone(), move || {
                                        col()
                                            .key("vblocks")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .reveal_selected(true)
                                            .virtual_selected_row(Some(sel_c.as_str()))
                                            .virtual_fill(VirtualFill::Eager)
                                            .virtual_rows(
                                                60,
                                                20.0,
                                                |_: &St, j| Cow::Owned(format!("b{j}")),
                                                |_: &St, j| row().w_full().h(20.0).child(text(format!("B{j}")).font(TextStyle::new(12.0, 400.0)).key("t")),
                                            )
                                            .virtual_rows_version(1)
                                    })
                                } else {
                                    row().w_full().h(20.0).child(text("M0").key("t"))
                                }
                            },
                        )
                        .virtual_row_estimates(|_: &St, i| if i == 1 { 1200.0 } else { 20.0 })
                        .virtual_rows_version(1),
                )
            };
            if s.use_region { region("rtab", pane) } else { pane().key("rtab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let mut rt_m = Runtime::new(St { use_region: true, tab: 0, selected: Tracked::new(40) }, view, (420.0, 240.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(St { use_region: false, tab: 0, selected: Tracked::new(40) }, view, (420.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); s.tab = 1; });
        settle(rt);
    }
    let s0 = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); s.tab = 0; });
        settle(rt);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), s0, "nested reveal_selected must fail closed");
    assert_same_tree(&rt_m, &rt_f, "nested-reveal-selected");
}

#[test]
fn nested_virtual_list_discarded_probe_mutating_deferred_fails_closed() {
    struct St {
        use_region: bool,
        tab: usize,
        bottom_note: Tracked<u32>,
    }
    fn view(s: &St, _: &mut Cx<St>) -> El {
        let body = if s.tab == 0 {
            let pane = || {
                col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: true }).child(
                    col()
                        .key("tl")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_fill(VirtualFill::Eager)
                        .virtual_rows(
                            2,
                            20.0,
                            |_: &St, i| Cow::Owned(format!("m{i}")),
                            |_: &St, i| {
                                if i == 1 {
                                    region_with("msg", 1u32, || {
                                        col()
                                            .key("vblocks")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_fill(VirtualFill::Eager)
                                            .virtual_overscan(0.25, 0.25)
                                            .virtual_rows(
                                                60,
                                                20.0,
                                                |_: &St, j| Cow::Owned(format!("b{j}")),
                                                |st: &St, j| {
                                                    let n = if j == 59 { *st.bottom_note } else { 0 };
                                                    row().w_full().h(20.0).child(text(format!("B{j}-{n}")).font(TextStyle::new(12.0, 400.0)).key("t"))
                                                },
                                            )
                                            .virtual_rows_version(1)
                                    })
                                } else {
                                    row().w_full().h(20.0).child(text("M0").key("t"))
                                }
                            },
                        )
                        .virtual_row_estimates(|_: &St, i| if i == 1 { 1200.0 } else { 20.0 })
                        .virtual_rows_version(1),
                )
            };
            if s.use_region { region("ptab", pane) } else { pane().key("ptab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let mut rt_m = Runtime::new(St { use_region: true, tab: 0, bottom_note: Tracked::new(1) }, view, (420.0, 240.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(St { use_region: false, tab: 0, bottom_note: Tracked::new(1) }, view, (420.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);

    // Park tab 0 while row 59 (which reads `bottom_note`) is mounted.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); s.tab = 1; });
        settle(rt);
    }
    // Mutate `tab = 0` without committing and run a non-committing `content_height()` probe, then
    // simulate a discarded measurement clearing `Deferred` rows via `retain(|_| false)`.
    rt_m.state.tab = 0;
    let _ = rt_m.content_height();
    rt_m.state.tab = 1;

    // Now edit `bottom_note` while parked and return: even if `Deferred` dropped row 59's read,
    // `deps_gen` changed so warm splice must fail closed and rebuild with `bottom_note = 77`.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); *s.bottom_note = 77; });
        settle(rt);
    }
    let s0 = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); s.tab = 0; });
        settle(rt);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), s0);
    assert_same_tree(&rt_m, &rt_f, "discarded-probe-deferred-gen");
}

#[test]
fn nested_virtual_list_clear_memo_drops_retained_row_source() {
    struct St {
        tab: usize,
        token: Option<Rc<()>>,
    }
    fn view(s: &St, _: &mut Cx<St>) -> El {
        let body = if s.tab == 0 {
            let tok = s.token.clone();
            region("dtab", move || {
                let tok = tok.clone();
                col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: true }).child(
                    col()
                        .key("tl")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_fill(VirtualFill::Eager)
                        .virtual_rows(
                            2,
                            20.0,
                            |_: &St, i| Cow::Owned(format!("m{i}")),
                            move |_: &St, i| {
                                if i == 1 {
                                    let tok = tok.clone();
                                    region_with("msg", 1u32, move || {
                                        let tok = tok.clone();
                                        col()
                                            .key("vblocks")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_fill(VirtualFill::Eager)
                                            .virtual_rows(
                                                10,
                                                20.0,
                                                |_: &St, j| Cow::Owned(format!("b{j}")),
                                                move |_: &St, j| {
                                                    let _ = &tok;
                                                    row().w_full().h(20.0).child(text(format!("B{j}")).key("t"))
                                                },
                                            )
                                            .virtual_rows_version(1)
                                    })
                                } else {
                                    row().w_full().h(20.0).child(text("M0").key("t"))
                                }
                            },
                        )
                        .virtual_rows_version(1),
                )
            })
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let tok = Rc::new(());
    let weak = Rc::downgrade(&tok);
    let mut rt = Runtime::new(St { tab: 0, token: Some(tok) }, view, (420.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|s, tx| { tx.instant(); s.tab = 1; s.token = None; });
    settle(&mut rt);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    rt.commit.clear_memo();
    assert_eq!(weak.strong_count(), 0, "clearing parked subtrees + memo cache must drop nested RowSource closure");
}
