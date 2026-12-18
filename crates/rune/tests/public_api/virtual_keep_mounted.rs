use std::borrow::Cow;
use std::ops::Range;

use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, text};

const ROW_H: f32 = 80.0;
const VIEW_H: f32 = 800.0;

fn count_mounted_rows<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("km-") && k[3..].bytes().all(|b| b.is_ascii_digit()))
        })
        .count()
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

#[test]
fn virtual_keep_mounted_up_to_mounts_all_rows_and_preserves_viewport_on_visible_rows() {
    struct S {
        count: usize,
        cap: usize,
        visible: Option<Range<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.count,
                ROW_H,
                |_: &S, i| Cow::Owned(format!("km-{i}")),
                |_: &S, i| el().w_full().h(ROW_H).child(text(format!("row {i}"))),
            )
            .virtual_row_heights(|_: &S, _| ROW_H)
            .virtual_rows_append_only()
            .virtual_overscan(0.0, 0.0)
            .virtual_keep_mounted_up_to(s.cap)
            .on_visible_rows(|s: &mut S, r| {
                s.visible = Some(r);
                false
            });
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
    }

    // cap == 0 (default): only the ~10 viewport rows mount.
    let mut rt_def = Runtime::new(
        S {
            count: 200,
            cap: 0,
            visible: None,
        },
        view,
        (600.0, VIEW_H),
        Env::new(true, 1.0),
    );
    settle(&mut rt_def);
    assert_eq!(count_mounted_rows(&rt_def), 10);
    assert_eq!(rt_def.state.visible, Some(0..10));

    // count == 200 <= cap == 200: all 200 rows mount while on_visible_rows stays 0..10.
    let mut rt = Runtime::new(
        S {
            count: 200,
            cap: 200,
            visible: None,
        },
        view,
        (600.0, VIEW_H),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 200);
    assert_eq!(rt.state.visible, Some(0..10));

    // Scrolling keeps all 200 rows mounted and updates on_visible_rows to the new viewport slice.
    rt.update(|_, tx| {
        tx.scroll_to_instant("vp", 0.0, 50.0 * ROW_H);
    });
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 200);
    assert_eq!(rt.state.visible, Some(50..60));

    // Growing past cap (201 > 200) via virtual_rows_append_only reverts to normal overscan.
    rt.update(|s, _| s.count = 201);
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 10);
    assert_eq!(rt.state.visible, Some(50..60));

    // Raising cap back to 201 remounts all 201 rows while keeping on_visible_rows at 50..60.
    rt.update(|s, _| s.cap = 201);
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 201);
    assert_eq!(rt.state.visible, Some(50..60));
}

#[test]
fn virtualize_keep_mounted_up_to_matches_cap_contract() {
    struct S {
        count: usize,
        visible: Option<Range<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtualize(ROW_H)
            .virtual_overscan(0.0, 0.0)
            .virtual_keep_mounted_up_to(25)
            .on_visible_rows(|s: &mut S, r| {
                s.visible = Some(r);
                false
            });
        for i in 0..s.count {
            list = list.child(el().key(format!("km-{i}")).w_full().h(ROW_H));
        }
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
    }

    let mut rt = Runtime::new(
        S {
            count: 25,
            visible: None,
        },
        view,
        (600.0, VIEW_H),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 25);
    assert_eq!(rt.state.visible, Some(0..10));

    rt.update(|s, _| s.count = 26);
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 10);
    assert_eq!(rt.state.visible, Some(0..10));
}

#[test]
fn virtual_keep_mounted_up_to_toggles_zero_to_cap_and_back() {
    struct S {
        cap: usize,
        visible: Option<Range<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                ROW_H,
                |_: &S, i| Cow::Owned(format!("km-{i}")),
                |_: &S, i| el().w_full().h(ROW_H).child(text(format!("row {i}"))),
            )
            .virtual_row_heights(|_: &S, _| ROW_H)
            .virtual_overscan(0.0, 0.0)
            .virtual_keep_mounted_up_to(s.cap)
            .on_visible_rows(|s: &mut S, r| {
                s.visible = Some(r);
                false
            });
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .h(VIEW_H)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
    }

    let mut rt = Runtime::new(
        S {
            cap: 0,
            visible: None,
        },
        view,
        (600.0, VIEW_H),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 10);
    assert_eq!(rt.state.visible, Some(0..10));

    rt.update(|_, tx| {
        tx.scroll_to_instant("vp", 0.0, 50.0 * ROW_H);
    });
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 10);
    assert_eq!(rt.state.visible, Some(50..60));

    // 0 -> 200 expands to all 200 mounted rows while keeping on_visible_rows strictly viewport-only.
    rt.update(|s, _| s.cap = 200);
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 200);
    assert_eq!(rt.state.visible, Some(50..60));

    // 200 -> 0 shrinks cleanly back to the normal 10-row overscan window.
    rt.update(|s, _| s.cap = 0);
    settle(&mut rt);
    assert_eq!(count_mounted_rows(&rt), 10);
    assert_eq!(rt.state.visible, Some(50..60));
}
