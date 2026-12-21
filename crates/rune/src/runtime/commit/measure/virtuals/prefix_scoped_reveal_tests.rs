//! Regression tests for scoped short-key reveals retaining demand-driven virtual prefix bootstrap.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::Cell;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

const COUNT: usize = 4_096;
const VIEW_H: f32 = 240.0; // 10 visible rows at ROW_H.
const ROW_H: f32 = 24.0;
const DT: f64 = 1.0 / 120.0;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(DT) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn open_versioned_list() -> Runtime<Cell<usize>> {
    fn view(_: &Cell<usize>, _: &mut Cx<Cell<usize>>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |calls: &Cell<usize>, i| {
                    calls.set(calls.get() + 1);
                    Cow::Owned(format!("r{i}"))
                },
                |_: &Cell<usize>, _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        col()
            .key("vp")
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new(Cell::new(0), view, (300.0, VIEW_H), Env::new(true, 1.0));
    settle(&mut rt);
    let v = &rt.core().commit.virtuals["vp/rows"];
    assert!(v.has_unhydrated_prefix() && v.keys.len() < 64);
    assert!(rt.state.replace(0) < 64);
    rt
}

fn versioned_vp_r() -> El {
    let rows = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            COUNT,
            ROW_H,
            |_: &(), i| Cow::Owned(format!("r{i}")),
            |_: &(), _| el().w_full().h(ROW_H),
        )
        .virtual_rows_version(1u64);
    col()
        .key("vp")
        .size(300.0, VIEW_H)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(rows)
}

#[test]
fn prefix_scoped_reveal_mounted_short_key_reads_zero_keys() {
    for center in [false, true] {
        let mut positions = Vec::with_capacity(2);
        for target in ["vp/rows/r2", "r2"] {
            let mut rt = open_versioned_list();
            let before = rt.find("r2").expect("r2 mounted");
            rt.update(|_, tx| {
                if center {
                    tx.scroll_center_in("vp", target);
                } else {
                    tx.scroll_into_view_in("vp", target);
                }
                tx.instant();
            });
            rt.frame(DT);
            assert_eq!(
                rt.state.get(),
                0,
                "center={center} target={target} must read zero keys",
            );
            assert!(rt.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
            let after = rt.find("r2");
            assert_eq!(after, Some(before));
            positions.push(after);
        }
        assert_eq!(positions[0], positions[1], "center={center} full vs short mismatch");
    }
}

#[test]
fn prefix_scoped_reveal_mounted_overscan_row_stays_bounded() {
    let mut rt = open_versioned_list();
    let range = rt.core().commit.virtuals["vp/rows"].range.clone();
    let overscan_idx = range.end - 1;
    assert!(
        overscan_idx >= 10,
        "expected a mounted overscan row past the 10 visible rows, got {range:?}",
    );
    let target = format!("r{overscan_idx}");
    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", target.clone());
        tx.instant();
    });
    rt.frame(DT);
    assert!(
        rt.state.get() < 64,
        "overscan reveal must keep key reads bounded, got {}",
        rt.state.get(),
    );
    assert!(rt.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
    assert!(rt.scroll_offset_f64("vp").expect("vp scroll").1 > 0.0);
    let (_, y) = rt.find(&target).expect("overscan target mounted");
    assert!(y >= 0.0 && y <= VIEW_H, "{target} must be visible, got y={y}");
}

#[test]
fn prefix_scoped_reveal_unmounted_short_key_hydrates_and_scrolls() {
    let mut rt = open_versioned_list();
    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", "r3000");
        tx.instant();
    });
    rt.frame(DT);
    let v = &rt.core().commit.virtuals["vp/rows"];
    assert!(!v.has_unhydrated_prefix());
    assert_eq!(v.keys.len(), COUNT);
    assert!(v.range.contains(&3_000), "expected row 3000 mounted, got {:?}", v.range);
    assert!(rt.scroll_offset_f64("vp").expect("vp scroll").1 > 0.0);
    let (_, y) = rt.find("r3000").expect("r3000 mounted");
    assert!(y >= 0.0 && y <= VIEW_H, "r3000 must be visible, got y={y}");
}

#[test]
fn prefix_scoped_reveal_wrong_scope_hydrates_target_scope_only() {
    #[derive(Default)]
    struct Dual {
        vp_keys: Cell<usize>,
        other_keys: Cell<usize>,
    }

    fn view(_: &Dual, _: &mut Cx<Dual>) -> El {
        let vp_rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |s: &Dual, i| {
                    s.vp_keys.set(s.vp_keys.get() + 1);
                    Cow::Owned(format!("r{i}"))
                },
                |_: &Dual, _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        let other_rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |s: &Dual, i| {
                    s.other_keys.set(s.other_keys.get() + 1);
                    if i == 3_000 {
                        Cow::Borrowed("r2")
                    } else {
                        Cow::Owned(format!("o{i}"))
                    }
                },
                |_: &Dual, _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        col()
            .key("root")
            .size(300.0, VIEW_H * 2.0)
            .child(
                col()
                    .key("vp")
                    .size(300.0, VIEW_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(vp_rows),
            )
            .child(
                col()
                    .key("other")
                    .size(300.0, VIEW_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(other_rows),
            )
    }

    let mut rt = Runtime::new(Dual::default(), view, (300.0, VIEW_H * 2.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.core().commit.virtuals["root/vp/rows"].has_unhydrated_prefix());
    assert!(rt.core().commit.virtuals["root/other/rows"].has_unhydrated_prefix());
    rt.state.vp_keys.set(0);
    rt.state.other_keys.set(0);

    rt.update(|_, tx| {
        tx.scroll_into_view_in("other", "r2");
        tx.instant();
    });
    rt.frame(DT);

    assert!(rt.core().commit.virtuals["root/vp/rows"].has_unhydrated_prefix());
    assert_eq!(rt.state.vp_keys.get(), 0, "unrelated scope must read zero keys");
    let other = &rt.core().commit.virtuals["root/other/rows"];
    assert!(!other.has_unhydrated_prefix());
    assert!(other.range.contains(&3_000), "expected other row 3000 mounted, got {:?}", other.range);
    assert!(rt.state.other_keys.get() > 0);
}

#[test]
fn prefix_scoped_reveal_duplicate_scope_fails_closed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let other_rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("x{i}")),
                |_: &(), _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        let vp_b = col()
            .key("vp")
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(other_rows);
        col()
            .key("root")
            .size(300.0, VIEW_H * 2.0)
            .child(col().key("a").child(versioned_vp_r()))
            .child(col().key("b").child(vp_b))
    }

    let mut rt = Runtime::new((), view, (300.0, VIEW_H * 2.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.core().commit.virtuals["root/a/vp/rows"].has_unhydrated_prefix());
    assert!(rt.core().commit.virtuals["root/b/vp/rows"].has_unhydrated_prefix());

    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", "r2");
        tx.instant();
    });
    rt.frame(DT);

    assert!(!rt.core().commit.virtuals["root/a/vp/rows"].has_unhydrated_prefix());
    assert!(!rt.core().commit.virtuals["root/b/vp/rows"].has_unhydrated_prefix());
}

#[test]
fn prefix_scoped_reveal_duplicate_target_in_scope_fails_closed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("r{i}")),
                |_: &(), _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        col()
            .key("vp")
            .size(300.0, VIEW_H + ROW_H)
            .child(el().key("r2").w_full().h(ROW_H))
            .child(
                col()
                    .key("scroll")
                    .size(300.0, VIEW_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(rows),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, VIEW_H + ROW_H), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.core().commit.virtuals["vp/scroll/rows"].has_unhydrated_prefix());

    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", "r2");
        tx.instant();
    });
    rt.frame(DT);

    assert!(!rt.core().commit.virtuals["vp/scroll/rows"].has_unhydrated_prefix());
}

#[test]
fn prefix_scoped_reveal_slash_selector_fails_closed() {
    let mut rt = open_versioned_list();
    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", "rows/r2");
        tx.instant();
    });
    rt.frame(DT);
    assert!(!rt.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());

    fn open_slash(list_key: &'static str, early_key: &'static str) -> Runtime<(&'static str, &'static str)> {
        let mut rt = Runtime::new(
            (list_key, early_key),
            |s: &(&'static str, &'static str), _: &mut Cx<(&'static str, &'static str)>| {
                col()
                    .key("vp")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key(s.0)
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                500,
                                40.0,
                                |s: &(&'static str, &'static str), i| match i {
                                    7 => Cow::Borrowed(s.1),
                                    400 => Cow::Borrowed("a/b"),
                                    _ => Cow::Owned(format!("k{i}")),
                                },
                                |_: &(&'static str, &'static str), _| el().w_full().h(40.0),
                            )
                            .virtual_rows_version(1u64),
                    )
            },
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(true);
        rt.frame(0.0);
        rt
    }

    // With no mounted node matching `"a/b"`, failing closed hydrates and reveals literal row 400.
    let mut rt_rows = open_slash("rows", "a");
    assert!(rt_rows.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
    rt_rows.update(|_, tx| {
        tx.scroll_into_view_in("vp", "a/b");
        tx.instant();
    });
    rt_rows.frame(DT);
    let vr = &rt_rows.core().commit.virtuals["vp/rows"];
    assert!(!vr.has_unhydrated_prefix());
    assert_eq!(vr.keys.len(), 500);
    assert!(vr.range.contains(&400), "expected literal a/b row 400 mounted, got {:?}", vr.range);

    // Under a dirty commit, `vp/a` both fails closed (hydrating all 500 keys) and mounts overscan
    // row 7 (`vp/a/b`) before `finish_scroll_requests`, so `live_named` matches mounted `vp/a/b`
    // via `strip_suffix("a/b")` rather than falling through to `resolve_virtual_row` row 400.
    let mut rt_a = open_slash("a", "b");
    assert!(rt_a.core().commit.virtuals["vp/a"].has_unhydrated_prefix());
    rt_a.update(|_, tx| {
        tx.scroll_into_view_in("vp", "a/b");
        tx.instant();
    });
    rt_a.frame(DT);
    let va = &rt_a.core().commit.virtuals["vp/a"];
    assert!(!va.has_unhydrated_prefix());
    assert_eq!(va.keys.len(), 500);
    assert!(
        va.range.contains(&7) && !va.range.contains(&400),
        "expected mounted vp/a/b row 7 to win live_named, got {:?}",
        va.range,
    );
}

#[test]
fn prefix_scoped_reveal_highlight_and_unscoped_fail_closed() {
    let mut rt_hl = open_versioned_list();
    rt_hl.update(|_, tx| {
        tx.scroll_center_highlight_in_instant("vp", "r2", "hl");
        tx.instant();
    });
    rt_hl.frame(DT);
    assert!(!rt_hl.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());

    let mut rt_unscoped = open_versioned_list();
    rt_unscoped.update(|_, tx| {
        tx.scroll_into_view("r2");
        tx.instant();
    });
    rt_unscoped.frame(DT);
    assert!(!rt_unscoped.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
}

#[test]
fn prefix_scoped_reveal_removed_target_same_commit_hydrates_and_reveals() {
    struct RemoveApp {
        show_pinned: bool,
    }

    fn view(s: &RemoveApp, _: &mut Cx<RemoveApp>) -> El {
        let mut root = col().key("vp").size(300.0, VIEW_H + ROW_H);
        if s.show_pinned {
            root = root.child(el().key("r2").w_full().h(ROW_H));
        }
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &RemoveApp, i| {
                    if i == 3_000 {
                        Cow::Borrowed("r2")
                    } else {
                        Cow::Owned(format!("k{i}"))
                    }
                },
                |_: &RemoveApp, _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        root.child(
            col()
                .key("scroll")
                .size(300.0, VIEW_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(rows),
        )
    }

    let mut rt = Runtime::new(
        RemoveApp { show_pinned: true },
        view,
        (300.0, VIEW_H + ROW_H),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.core().commit.virtuals["vp/scroll/rows"].has_unhydrated_prefix());
    assert!(rt.find("r2").is_some());

    rt.update(|s, tx| {
        s.show_pinned = false;
        tx.scroll_into_view_in("vp", "r2");
        tx.instant();
    });
    rt.frame(DT);

    let v = &rt.core().commit.virtuals["vp/scroll/rows"];
    assert!(!v.has_unhydrated_prefix());
    assert!(v.range.contains(&3_000), "expected off-prefix r2 row 3000 mounted, got {:?}", v.range);
    assert!(rt.scroll_offset_f64("scroll").expect("scroll offset").1 > 0.0);
    let (_, y) = rt.find("r2").expect("off-prefix r2 revealed in same frame");
    assert!(y >= 0.0 && y <= VIEW_H, "revealed r2 must be visible, got y={y}");
}

#[test]
fn prefix_scoped_reveal_mixed_axis_hydrates_shadowing_vertical_list() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let vrows = col()
            .key("vrows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| {
                    if i == 3_000 {
                        Cow::Borrowed("r2")
                    } else {
                        Cow::Owned(format!("v{i}"))
                    }
                },
                |_: &(), _| el().w_full().h(ROW_H),
            )
            .virtual_rows_version(1u64);
        let hcols = row()
            .key("hcols")
            .h_full()
            .virtual_cols(
                64,
                100.0,
                |_: &(), i| {
                    if i == 40 {
                        Cow::Borrowed("r2")
                    } else {
                        Cow::Owned(format!("h{i}"))
                    }
                },
                |_: &(), _| el().size(100.0, 48.0),
            )
            .virtual_rows_version(1u64);
        col()
            .key("vp")
            .size(300.0, ROW_H + VIEW_H + 48.0)
            .child(el().key("r2").w_full().h(ROW_H))
            .child(
                col()
                    .key("vscroll")
                    .size(300.0, VIEW_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(vrows),
            )
            .child(row().key("hscroll").size(300.0, 48.0).scroll_x().child(hcols))
    }

    let mut rt = Runtime::new(
        (),
        view,
        (300.0, ROW_H + VIEW_H + 48.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.core().commit.virtuals["vp/vscroll/vrows"].has_unhydrated_prefix());
    let h_before = &rt.core().commit.virtuals["vp/hscroll/hcols"];
    assert!(h_before.horizontal);
    assert!(!h_before.has_unhydrated_prefix());
    assert!(
        !h_before.range.contains(&40),
        "expected horizontal r2 offscreen, got {:?}",
        h_before.range,
    );
    assert!(rt.scroll_max_f64("hscroll").expect("hscroll max").0 > 0.0);

    rt.update(|_, tx| {
        tx.scroll_into_view_in("vp", "r2");
        tx.instant();
    });
    rt.frame(DT);

    assert!(
        !rt.core().commit.virtuals["vp/vscroll/vrows"].has_unhydrated_prefix(),
        "earlier vertical list must hydrate so it still shadows the later horizontal list",
    );
    assert_eq!(
        rt.scroll_offset_f64("hscroll").expect("hscroll offset").0,
        0.0,
        "unrelated horizontal list must not scroll",
    );
}
