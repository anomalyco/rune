//! Deterministic unit tests for [`Provided`], [`Cx::provide`], [`Cx::provided`], [`provided`],
//! ABA-safe [`memo`] / [`memo::region`] invalidation, panic unwinding, and deferred virtual list
//! (`virtual_rows`, `virtual_cols`, `virtual_grid`, `virtual_rows_erased`) scope propagation.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::{
    Cx, El, Env, GrowthSpec, Provided, Runtime, ScrollSpec, Tx, col, el, memo,
    provided, row, text,
};

#[test]
fn el_and_tx_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn provided_handle_ids_are_monotonic_and_never_reused_after_drop() {
    let a = Provided::new(42u32);
    let a_clone = a.clone();
    assert_eq!(a.id(), a_clone.id());
    assert!(a.ptr_eq(&a_clone));
    assert_eq!(*a, 42);
    assert_eq!(*a.as_ref(), 42);
    assert!(format!("{a:?}").contains("Provided"));

    let first_id = a.id();
    drop(a_clone);
    drop(a);

    // Even if the allocator reuses the exact same memory address, ids strictly increase.
    let mut prev = first_id;
    for _ in 0..64 {
        let next = Provided::new(42u32);
        assert!(next.id() > prev);
        prev = next.id();
        drop(next);
    }
}

#[test]
fn zero_overhead_when_no_scope_is_active() {
    assert!(provided::<u32>().is_none());
    assert!(super::capture_provided().is_none());

    let mut rt = Runtime::new(
        (),
        |_: &(), cx: &mut Cx<()>| {
            assert!(cx.provided::<u32>().is_none());
            assert!(provided::<u32>().is_none());
            assert!(super::capture_provided().is_none());
            let list = col().key("rows").virtual_rows(
                1,
                20.0,
                |_: &(), i| i.to_string().into(),
                |_: &(), _| el().h(20.0),
            );
            assert!(list.cold.virtual_rows.as_ref().unwrap().provided.is_none());
            el()
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
}

#[test]
fn nested_shadowing_multiple_types_and_restore_on_return() {
    #[derive(Debug, PartialEq)]
    struct Tag {
        name: &'static str,
    }

    struct App {
        outer_num: Provided<u32>,
        inner_num: Provided<u32>,
        tag: Provided<Tag>,
        log: Rc<RefCell<Vec<(Option<u32>, Option<&'static str>)>>>,
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let app = App {
        outer_num: Provided::new(1),
        inner_num: Provided::new(2),
        tag: Provided::new(Tag { name: "alpha" }),
        log: log.clone(),
    };

    let mut rt = Runtime::new(
        app,
        |s: &App, cx: &mut Cx<App>| {
            let snap = |cx: &Cx<App>| {
                let n = cx.provided::<u32>().map(|p| *p);
                let t = cx.provided::<Tag>().map(|p| p.name);
                // Free `provided()` matches `cx.provided()` inside `view`.
                assert_eq!(provided::<u32>().map(|p| *p), n);
                assert_eq!(provided::<Tag>().map(|p| p.name), t);
                s.log.borrow_mut().push((n, t));
            };
            snap(cx);
            cx.provide(&s.outer_num, |cx| {
                snap(cx);
                cx.provide(&s.tag, |cx| {
                    snap(cx);
                    cx.provide(&s.inner_num, |cx| {
                        snap(cx);
                    });
                    snap(cx);
                });
                snap(cx);
            });
            snap(cx);
            el()
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(
        *log.borrow(),
        vec![
            (None, None),
            (Some(1), None),
            (Some(1), Some("alpha")),
            (Some(2), Some("alpha")),
            (Some(1), Some("alpha")),
            (Some(1), None),
            (None, None),
        ]
    );
    assert!(provided::<u32>().is_none());
}

#[test]
fn panic_inside_provide_restores_cx_tls_and_memo_scope() {
    struct App {
        outer: Provided<u32>,
        inner: Provided<u32>,
        should_panic: bool,
        after_builds: Rc<Cell<usize>>,
    }

    let after_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App {
            outer: Provided::new(10),
            inner: Provided::new(20),
            should_panic: true,
            after_builds: after_builds.clone(),
        },
        |s: &App, cx: &mut Cx<App>| {
            cx.provide(&s.outer, |cx| {
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cx.provide(&s.inner, |cx| {
                        assert_eq!(cx.provided::<u32>().map(|p| *p), Some(20));
                        assert_eq!(provided::<u32>().map(|p| *p), Some(20));
                        if s.should_panic {
                            panic!("inner scope boom");
                        }
                    });
                }));
                assert_eq!(caught.is_err(), s.should_panic);
                // Both `Cx::provided` and free `provided` are restored to `outer`.
                assert_eq!(cx.provided::<u32>().map(|p| *p), Some(10));
                assert_eq!(provided::<u32>().map(|p| *p), Some(10));
                let counter = s.after_builds.clone();
                memo("after", 0, move || {
                    counter.set(counter.get() + 1);
                    el()
                })
            })
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(after_builds.get(), 1);
    assert!(provided::<u32>().is_none());

    // Without panic on the next frame, `memo("after")` still hits because the memo scope salt was
    // properly restored after the caught panic on frame 0.
    rt.update(|s, _| s.should_panic = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(after_builds.get(), 1);
    assert!(provided::<u32>().is_none());
}

#[test]
fn retype_inherits_provided_scope_and_absorb_preserves_outer() {
    struct Sub;
    struct App {
        outer: Provided<u32>,
        sub_val: Provided<u32>,
    }

    let mut rt = Runtime::new(
        App { outer: Provided::new(7), sub_val: Provided::new(99) },
        |s: &App, cx: &mut Cx<App>| {
            let escaped = cx.provide(&s.outer, |cx| {
                let mut sub: Cx<Sub> = cx.retype();
                assert_eq!(sub.provided::<u32>().map(|p| *p), Some(7));
                sub.provide(&s.sub_val, |sub| {
                    assert_eq!(sub.provided::<u32>().map(|p| *p), Some(99));
                    assert_eq!(provided::<u32>().map(|p| *p), Some(99));
                });
                assert_eq!(sub.provided::<u32>().map(|p| *p), Some(7));
                assert_eq!(provided::<u32>().map(|p| *p), Some(7));
                let saved: Cx<Sub> = sub.retype();
                cx.absorb(sub);
                assert_eq!(cx.provided::<u32>().map(|p| *p), Some(7));
                saved
            });
            assert!(cx.provided::<u32>().is_none());
            // A retained retyped Cx keeps the snapshot it was cloned from.
            assert_eq!(escaped.provided::<u32>().map(|p| *p), Some(7));
            el()
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
}

#[test]
fn memo_hits_when_unchanged_and_rebuilds_on_change_aba_and_presence_toggle() {
    struct App {
        active: Option<Provided<u32>>,
        scoped_builds: Rc<Cell<usize>>,
        outside_builds: Rc<Cell<usize>>,
        seen: Rc<RefCell<Vec<Option<u32>>>>,
    }

    let a = Provided::new(1);
    let b = Provided::new(2);
    let scoped_builds = Rc::new(Cell::new(0));
    let outside_builds = Rc::new(Cell::new(0));
    let seen = Rc::new(RefCell::new(Vec::new()));

    let mut rt = Runtime::new(
        App {
            active: Some(a.clone()),
            scoped_builds: scoped_builds.clone(),
            outside_builds: outside_builds.clone(),
            seen: seen.clone(),
        },
        |s: &App, cx: &mut Cx<App>| {
            let out_c = s.outside_builds.clone();
            let outside = memo("outside", 0, move || {
                out_c.set(out_c.get() + 1);
                el()
            });
            let build_scoped = |cx: &Cx<App>| {
                let val = cx.provided::<u32>().map(|p| *p);
                let sc_c = s.scoped_builds.clone();
                let seen_r = s.seen.clone();
                memo("scoped", 0, move || {
                    sc_c.set(sc_c.get() + 1);
                    seen_r.borrow_mut().push(val);
                    el()
                })
            };
            let inside = match &s.active {
                Some(p) => cx.provide(p, |cx| build_scoped(cx)),
                None => build_scoped(cx),
            };
            el().child(outside).child(inside)
        },
        (100.0, 100.0),
        Env::default(),
    );

    // Frame 0: A (build 1)
    rt.frame(0.0);
    assert_eq!(scoped_builds.get(), 1);
    assert_eq!(outside_builds.get(), 1);

    // Frame 1: same A (hit!)
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(scoped_builds.get(), 1);
    assert_eq!(outside_builds.get(), 1);

    // Frame 2: B (miss -> build 2)
    rt.update(|s, _| s.active = Some(b.clone()));
    rt.frame(2.0 / 60.0);
    assert_eq!(scoped_builds.get(), 2);
    assert_eq!(outside_builds.get(), 1, "unprovided sibling must not rebuild");

    // Frame 3: back to original live A (ABA! must miss -> build 3)
    rt.update(|s, _| s.active = Some(a.clone()));
    rt.frame(3.0 / 60.0);
    assert_eq!(scoped_builds.get(), 3);

    // Frame 4: same A again (hit!)
    rt.invalidate();
    rt.frame(4.0 / 60.0);
    assert_eq!(scoped_builds.get(), 3);

    // Frame 5: drop A and provide fresh equal value 1 (pointer-reuse ABA -> build 4)
    drop(a);
    rt.update(|s, _| {
        s.active = None;
        s.active = Some(Provided::new(1));
    });
    rt.frame(5.0 / 60.0);
    assert_eq!(scoped_builds.get(), 4);

    // Frame 6: remove scope Some -> None (miss -> build 5)
    rt.update(|s, _| s.active = None);
    rt.frame(6.0 / 60.0);
    assert_eq!(scoped_builds.get(), 5);

    // Frame 7: None -> None (hit!)
    rt.invalidate();
    rt.frame(7.0 / 60.0);
    assert_eq!(scoped_builds.get(), 5);

    // Frame 8: None -> Some(b) (miss -> build 6)
    rt.update(|s, _| s.active = Some(b.clone()));
    rt.frame(8.0 / 60.0);
    assert_eq!(scoped_builds.get(), 6);
    assert_eq!(outside_builds.get(), 1);
    assert_eq!(
        *seen.borrow(),
        vec![Some(1), Some(2), Some(1), Some(1), None, Some(2)]
    );
}

#[test]
fn region_and_cached_invalidate_when_provided_changes() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    struct App {
        val: Provided<&'static str>,
        cached_builds: Rc<Cell<usize>>,
    }

    let cached_builds = Rc::new(Cell::new(0));
    let a = Provided::new("first");
    let b = Provided::new("second");

    let mut rt = Runtime::new(
        App { val: a.clone(), cached_builds: cached_builds.clone() },
        |s: &App, cx: &mut Cx<App>| {
            cx.provide(&s.val, |cx| {
                let label = *cx.provided::<&'static str>().unwrap();
                let reg = memo::region("provided_reg", move || text(label));
                let cc = s.cached_builds.clone();
                let pure = memo::cached(memo::digest("static"), move || {
                    cc.set(cc.get() + 1);
                    text(label)
                });
                col().child(reg).child(pure)
            })
        },
        (120.0, 80.0),
        Env::default(),
    );

    // Frame 0: both `region` and `cached` miss and build.
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo_counts(), (0, 2));
    assert_eq!(cached_builds.get(), 1);

    // Frame 1: both hit (note: debug builds re-run `region`'s closure purely to verify equality,
    // without incrementing cache misses or emitting stale-region warnings).
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo_counts(), (2, 2));
    assert_eq!(cached_builds.get(), 1);
    assert!(
        !memo::region_warnings().iter().any(|w| w.contains("\"provided_reg\"")),
        "unexpected region warnings: {:?}",
        memo::region_warnings()
    );

    // Frame 2 (A -> B): both miss and rebuild.
    rt.update(|s, _| s.val = b.clone());
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().commit.memo_counts(), (2, 4));
    assert_eq!(cached_builds.get(), 2);

    // Frame 3 (B -> A, ABA): both miss and rebuild.
    rt.update(|s, _| s.val = a.clone());
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.core().commit.memo_counts(), (2, 6));
    assert_eq!(cached_builds.get(), 3);
}

#[test]
fn replacing_provided_frees_old_value_without_memo_or_virtual_rows_retaining_it() {
    struct App {
        val: Provided<Rc<String>>,
    }

    let payload = Rc::new("ephemeral".to_owned());
    let weak: Weak<String> = Rc::downgrade(&payload);
    let mut rt = Runtime::new(
        App { val: Provided::new(payload) },
        |s: &App, cx: &mut Cx<App>| {
            cx.provide(&s.val, |_cx| {
                let m = memo("card", 0, || {
                    let s = provided::<Rc<String>>().unwrap();
                    text(s.as_str())
                });
                let list = col()
                    .key("scroll")
                    .size(120.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                2,
                                20.0,
                                |_: &App, i| i.to_string().into(),
                                |_: &App, i| {
                                    let label = provided::<Rc<String>>().unwrap();
                                    memo(format!("vr-{i}"), 0, || text(label.as_str()).h(20.0))
                                },
                            ),
                    );
                col().child(m).child(list)
            })
        },
        (120.0, 120.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert!(weak.upgrade().is_some());

    rt.update(|s, _| s.val = Provided::new(Rc::new("replacement".to_owned())));
    rt.frame(1.0 / 60.0);
    assert!(
        weak.upgrade().is_none(),
        "memo cache and virtual_rows must drop references to replaced Provided values"
    );
}

#[test]
fn sibling_virtual_rows_capture_independent_scopes_and_rebuild_on_swap_and_aba() {
    struct App {
        left: Provided<&'static str>,
        right: Provided<&'static str>,
        left_builds: Rc<Cell<usize>>,
        right_builds: Rc<Cell<usize>>,
        left_seen: Rc<RefCell<Vec<&'static str>>>,
        right_seen: Rc<RefCell<Vec<&'static str>>>,
    }

    let left_t = Provided::new("L");
    let right_t = Provided::new("R");
    let alt_t = Provided::new("ALT");
    let left_builds = Rc::new(Cell::new(0));
    let right_builds = Rc::new(Cell::new(0));
    let left_seen = Rc::new(RefCell::new(Vec::new()));
    let right_seen = Rc::new(RefCell::new(Vec::new()));

    let mut rt = Runtime::new(
        App {
            left: left_t.clone(),
            right: right_t.clone(),
            left_builds: left_builds.clone(),
            right_builds: right_builds.clone(),
            left_seen: left_seen.clone(),
            right_seen: right_seen.clone(),
        },
        |s: &App, cx: &mut Cx<App>| {
            let pane = |cx: &mut Cx<App>,
                        key: &'static str,
                        theme: &Provided<&'static str>,
                        builds: Rc<Cell<usize>>,
                        seen: Rc<RefCell<Vec<&'static str>>>| {
                cx.provide(theme, |_cx| {
                    col()
                        .key(format!("scroll-{key}"))
                        .size(100.0, 60.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .key(format!("rows-{key}"))
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    2,
                                    20.0,
                                    |_: &App, i| i.to_string().into(),
                                    move |_: &App, i| {
                                        let label = *provided::<&'static str>().expect("row scope");
                                        let b = builds.clone();
                                        let sn = seen.clone();
                                        memo(format!("{key}-row-{i}"), 0, move || {
                                            b.set(b.get() + 1);
                                            sn.borrow_mut().push(label);
                                            text(label).h(20.0)
                                        })
                                    },
                                )
                                .virtual_rows_version(0u32),
                        )
                })
            };
            row()
                .child(pane(cx, "l", &s.left, s.left_builds.clone(), s.left_seen.clone()))
                .child(pane(cx, "r", &s.right, s.right_builds.clone(), s.right_seen.clone()))
        },
        (200.0, 60.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!((left_builds.get(), right_builds.get()), (2, 2));
    assert_eq!(*left_seen.borrow(), vec!["L", "L"]);
    assert_eq!(*right_seen.borrow(), vec!["R", "R"]);

    // Unchanged commit hits all row memos.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!((left_builds.get(), right_builds.get()), (2, 2));

    // Changing only `left` rebuilds ONLY `left`'s row memos.
    rt.update(|s, _| s.left = alt_t.clone());
    rt.frame(2.0 / 60.0);
    assert_eq!((left_builds.get(), right_builds.get()), (4, 2));

    // ABA on `left`: back to `left_t` rebuilds `left` only.
    rt.update(|s, _| s.left = left_t.clone());
    rt.frame(3.0 / 60.0);
    assert_eq!((left_builds.get(), right_builds.get()), (6, 2));

    // Swapping `left` and `right` (non-commutative!) rebuilds BOTH lists.
    left_seen.borrow_mut().clear();
    right_seen.borrow_mut().clear();
    rt.update(|s, _| std::mem::swap(&mut s.left, &mut s.right));
    rt.frame(4.0 / 60.0);
    assert_eq!((left_builds.get(), right_builds.get()), (8, 4));
    assert_eq!(*left_seen.borrow(), vec!["R", "R"]);
    assert_eq!(*right_seen.borrow(), vec!["L", "L"]);
}

#[test]
fn virtual_rows_scroll_remount_keeps_captured_scope_and_hits_memo_afterward() {
    struct App {
        theme: Provided<&'static str>,
        built_rows: Rc<RefCell<Vec<(usize, &'static str)>>>,
    }

    let built_rows = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { theme: Provided::new("sidebar"), built_rows: built_rows.clone() },
        |s: &App, cx: &mut Cx<App>| {
            cx.provide(&s.theme, |_cx| {
                let log = s.built_rows.clone();
                col()
                    .key("scroll")
                    .size(120.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                40,
                                20.0,
                                |_: &App, i| format!("r{i}").into(),
                                move |_: &App, i| {
                                    let tag = *provided::<&'static str>()
                                        .expect("remount row must see ancestor scope");
                                    let log = log.clone();
                                    memo(format!("r{i}"), 0, move || {
                                        log.borrow_mut().push((i, tag));
                                        text(format!("{tag}-{i}")).h(20.0)
                                    })
                                },
                            ),
                    )
            })
        },
        (120.0, 60.0),
        Env::default(),
    );

    rt.frame(0.0);
    for step in 1..6 {
        rt.frame(step as f64 / 60.0);
    }
    assert!(!built_rows.borrow().is_empty());
    assert!(built_rows.borrow().iter().all(|&(_, tag)| tag == "sidebar"));

    // Scroll far down (triggers scroll-only remount path without re-running `view`).
    rt.wheel(60.0, 30.0, -400.0);
    for step in 6..12 {
        rt.frame(step as f64 / 60.0);
    }
    assert!(
        built_rows.borrow().iter().any(|&(i, tag)| i >= 15 && tag == "sidebar"),
        "expected newly mounted scrolled rows to read 'sidebar', got {:?}",
        built_rows.borrow()
    );

    // A subsequent full view rebuild with the same Provided reuses the memos built during remount.
    let count_after_scroll = built_rows.borrow().len();
    rt.invalidate();
    rt.frame(12.0 / 60.0);
    assert_eq!(built_rows.borrow().len(), count_after_scroll);
}

#[test]
fn virtual_cols_virtual_grid_and_erased_rows_read_and_invalidate_on_scope() {
    struct App {
        val: Provided<u32>,
        col_builds: Rc<Cell<usize>>,
        grid_builds: Rc<Cell<usize>>,
        erased_builds: Rc<Cell<usize>>,
    }

    let a = Provided::new(1);
    let b = Provided::new(2);
    let col_builds = Rc::new(Cell::new(0));
    let grid_builds = Rc::new(Cell::new(0));
    let erased_builds = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        App {
            val: a.clone(),
            col_builds: col_builds.clone(),
            grid_builds: grid_builds.clone(),
            erased_builds: erased_builds.clone(),
        },
        |s: &App, cx: &mut Cx<App>| {
            cx.provide(&s.val, |_cx| {
                let cb = s.col_builds.clone();
                let cols = col()
                    .key("hscroll")
                    .size(120.0, 40.0)
                    .scroll_x()
                    .child(
                        row()
                            .key("vcols")
                            .h(40.0)
                            .growth(GrowthSpec::default())
                            .virtual_cols(
                                2,
                                40.0,
                                |_: &App, i| format!("c{i}").into(),
                                move |_: &App, i| {
                                    let v = *provided::<u32>().expect("vcols scope");
                                    let cb = cb.clone();
                                    memo(format!("vc-{i}"), 0, move || {
                                        cb.set(cb.get() + 1);
                                        text(format!("{v}")).size(40.0, 40.0)
                                    })
                                },
                            ),
                    );

                let gb = s.grid_builds.clone();
                let grid = col()
                    .key("gscroll")
                    .size(120.0, 80.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("vgrid")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_grid(
                                2,
                                (50.0, 30.0),
                                |_: &App, i| format!("g{i}").into(),
                                move |_: &App, i| {
                                    let v = *provided::<u32>().expect("vgrid scope");
                                    let gb = gb.clone();
                                    memo(format!("vg-{i}"), 0, move || {
                                        gb.set(gb.get() + 1);
                                        text(format!("{v}")).size(50.0, 30.0)
                                    })
                                },
                            ),
                    );

                let eb = s.erased_builds.clone();
                let erased = col()
                    .key("escroll")
                    .size(120.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("verased")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows_erased(
                                2,
                                20.0,
                                |_, i| format!("e{i}").into(),
                                move |_, i| {
                                    let v = *provided::<u32>().expect("erased scope");
                                    let eb = eb.clone();
                                    memo(format!("ve-{i}"), 0, move || {
                                        eb.set(eb.get() + 1);
                                        text(format!("{v}")).h(20.0)
                                    })
                                },
                            ),
                    );

                col().child(cols).child(grid).child(erased)
            })
        },
        (120.0, 200.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!((col_builds.get(), grid_builds.get(), erased_builds.get()), (2, 2, 2));

    // Same Provided -> all hit.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!((col_builds.get(), grid_builds.get(), erased_builds.get()), (2, 2, 2));

    // A -> B -> all rebuild.
    rt.update(|s, _| s.val = b.clone());
    rt.frame(2.0 / 60.0);
    assert_eq!((col_builds.get(), grid_builds.get(), erased_builds.get()), (4, 4, 4));

    // B -> A (ABA) -> all rebuild.
    rt.update(|s, _| s.val = a.clone());
    rt.frame(3.0 / 60.0);
    assert_eq!((col_builds.get(), grid_builds.get(), erased_builds.get()), (6, 6, 6));
}