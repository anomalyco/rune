//! Regression tests for pull-based incremental selection copy across unhydrated `virtual_rows`
//! prefixes (`#10261`).

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::{
    Cx, El, Env, GrowthSpec, RetainedRegion, Runtime, ScrollSpec, SelectionCopyBudget,
    SelectionCopyInvalidated, SelectionCopyStep, TextStyle, VirtualSelectionEndpoint, col, text,
};

const COUNT: usize = 400;
const LIST_PATH: &str = "grp/vp/list";
const FRAME_DT: f64 = 1.0 / 120.0;

fn row_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn unversioned_view(rows: &Vec<usize>, _: &mut Cx<Vec<usize>>) -> El {
    let style = row_style();
    col()
        .key("grp")
        .size(300.0, 160.0)
        .selection_group(true)
        .child(text("HDR").key("hdr").font(style).h(20.0).selectable(true))
        .child(
            col()
                .key("vp")
                .size(300.0, 100.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            rows.len(),
                            20.0,
                            |s: &Vec<usize>, i| Cow::Owned(format!("r-{}", s[i])),
                            move |s: &Vec<usize>, i| {
                                text(format!("item-{:03}", s[i]))
                                    .key(format!("t-{}", s[i]))
                                    .font(style)
                                    .h(20.0)
                                    .selectable(true)
                            },
                        ),
                ),
        )
        .child(text("FTR").key("ftr").font(style).h(20.0).selectable(true))
}

struct VersionedState {
    rows: Vec<usize>,
    version: u64,
    tick: u32,
}

fn versioned_view(s: &VersionedState, _: &mut Cx<VersionedState>) -> El {
    let _ = s.tick;
    let style = row_style();
    col()
        .key("grp")
        .size(300.0, 160.0)
        .selection_group(true)
        .child(text("HDR").key("hdr").font(style).h(20.0).selectable(true))
        .child(
            col()
                .key("vp")
                .size(300.0, 100.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows_version(s.version)
                        .virtual_rows(
                            s.rows.len(),
                            20.0,
                            |s: &VersionedState, i| Cow::Owned(format!("r-{}", s.rows[i])),
                            move |s: &VersionedState, i| {
                                text(format!("item-{:03}", s.rows[i]))
                                    .key(format!("t-{}", s.rows[i]))
                                    .font(style)
                                    .h(20.0)
                                    .selectable(true)
                            },
                        ),
                ),
        )
        .child(text("FTR").key("ftr").font(style).h(20.0).selectable(true))
}

struct DualState {
    a: Vec<usize>,
    b: Vec<usize>,
}

fn dual_view(s: &DualState, _: &mut Cx<DualState>) -> El {
    let style = row_style();
    col()
        .key("grp")
        .size(300.0, 200.0)
        .selection_group(true)
        .child(text("HDR").key("hdr").font(style).h(20.0).selectable(true))
        .child(
            col()
                .key("vp_a")
                .size(300.0, 60.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list_a")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            s.a.len(),
                            20.0,
                            |s: &DualState, i| Cow::Owned(format!("a-{}", s.a[i])),
                            move |s: &DualState, i| {
                                text(format!("a-item-{:03}", s.a[i]))
                                    .key(format!("at-{}", s.a[i]))
                                    .font(style)
                                    .h(20.0)
                                    .selectable(true)
                            },
                        ),
                ),
        )
        .child(
            col()
                .key("vp_b")
                .size(300.0, 60.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("list_b")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            s.b.len(),
                            20.0,
                            |s: &DualState, i| Cow::Owned(format!("b-{}", s.b[i])),
                            move |s: &DualState, i| {
                                text(format!("b-item-{:03}", s.b[i]))
                                    .key(format!("bt-{}", s.b[i]))
                                    .font(style)
                                    .h(20.0)
                                    .selectable(true)
                            },
                        ),
                ),
        )
        .child(text("FTR").key("ftr").font(style).h(20.0).selectable(true))
}

fn drag_header_to_footer<S: 'static>(rt: &mut Runtime<S>) {
    let (_, hy) = rt.find("hdr").expect("hdr rect");
    let (fx, fy) = rt.find("ftr").expect("ftr rect");
    rt.pointer_move(2.0, hy);
    rt.pointer_down(2.0, hy);
    rt.pointer_move(fx, fy);
    rt.pointer_up(fx, fy);
}

fn new_unversioned() -> Runtime<Vec<usize>> {
    let mut rt = Runtime::new(
        (0..COUNT).collect(),
        unversioned_view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let v = &rt.core().commit.virtuals[LIST_PATH];
    assert!(v.has_unhydrated_prefix());
    assert!(v.keys.len() < COUNT);
    rt
}

fn assert_pending(step: SelectionCopyStep, processed: usize, total: usize) {
    match step {
        SelectionCopyStep::Pending(p) => {
            assert_eq!((p.rows_processed, p.total_rows), (processed, total));
        }
        other => panic!("expected Pending({processed}/{total}), got {other:?}"),
    }
}

#[test]
fn unhydrated_incremental_copy_invalidates_after_swap_and_truncate_on_frame() {
    let mut rt = new_unversioned();
    let gen_before = rt.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt);
    assert!(rt.core().commit.virtuals[LIST_PATH].has_unhydrated_prefix());

    let mut job = rt.begin_selection_copy().expect("copy job");
    assert_pending(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );

    rt.update(|rows, _| rows.swap(99, 100));
    rt.frame(FRAME_DT);

    let v = &rt.core().commit.virtuals[LIST_PATH];
    assert!(!v.has_unhydrated_prefix());
    assert_eq!(v.keys.len(), COUNT);
    assert_ne!(
        v.keys_gen(),
        gen_before,
        "dirty pre-commit hydration must not hide a reorder behind an unchanged keys_gen"
    );
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // Shrinking the list before the next frame must defer hydration until commit so the retained
    // RowSource does not index past the truncated backing Vec.
    let mut rt_shrink = new_unversioned();
    drag_header_to_footer(&mut rt_shrink);
    let mut shrink_job = rt_shrink.begin_selection_copy().expect("shrink job");
    assert_pending(
        rt_shrink.step_selection_copy(&mut shrink_job, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_shrink.update(|rows, _| rows.truncate(50));
    rt_shrink.frame(FRAME_DT);
    assert_eq!(
        rt_shrink.step_selection_copy(&mut shrink_job, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
}

#[test]
fn unhydrated_incremental_copy_completes_across_clean_frame_and_scroll() {
    let mut rt = new_unversioned();
    let gen_before = rt.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt);

    let mut job = rt.begin_selection_copy().expect("copy job");
    assert_pending(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt.frame(FRAME_DT);
    assert_eq!(rt.core().commit.virtuals[LIST_PATH].keys_gen(), gen_before);
    assert!(!rt.core().commit.virtuals[LIST_PATH].has_unhydrated_prefix());

    let SelectionCopyStep::Complete(copy) =
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(1000))
    else {
        panic!("expected Complete after clean frame");
    };
    assert_eq!(copy.text(), rt.selected_text().expect("selected text"));
    assert_eq!(copy.text().matches("item-099").count(), 1);
    assert_eq!(copy.text().matches("item-100").count(), 1);

    // Scrolling lazily without mutating app state keeps the unhydrated job valid.
    let mut rt_scroll = new_unversioned();
    let scroll_gen = rt_scroll.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt_scroll);
    let mut scroll_job = rt_scroll.begin_selection_copy().expect("scroll job");
    assert_pending(
        rt_scroll.step_selection_copy(&mut scroll_job, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_scroll.update_if(|_, tx| {
        tx.scroll_to_instant_f64("vp", 0.0, 200.0);
        false
    });
    rt_scroll.frame(FRAME_DT);
    assert_eq!(
        rt_scroll.core().commit.virtuals[LIST_PATH].keys_gen(),
        scroll_gen
    );
    let SelectionCopyStep::Complete(scrolled) =
        rt_scroll.step_selection_copy(&mut scroll_job, SelectionCopyBudget::rows(1000))
    else {
        panic!("expected Complete after scroll commit");
    };
    assert_eq!(
        scrolled.text(),
        rt_scroll.selected_text().expect("selected text")
    );
}

#[test]
fn unhydrated_incremental_copy_versioned_list_respects_version() {
    let make = || {
        let mut rt = Runtime::new(
            VersionedState {
                rows: (0..COUNT).collect(),
                version: 1,
                tick: 0,
            },
            versioned_view,
            (300.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.core().commit.virtuals[LIST_PATH].has_unhydrated_prefix());
        rt
    };

    // Unrelated dirty update + subsequent idle scroll with unchanged version keeps the job valid.
    let mut rt_same = make();
    let gen_before = rt_same.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt_same);
    let mut job_same = rt_same.begin_selection_copy().expect("same-version job");
    assert_pending(
        rt_same.step_selection_copy(&mut job_same, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_same.update(|s, _| s.tick += 1);
    rt_same.frame(FRAME_DT);
    assert_eq!(
        rt_same.core().commit.virtuals[LIST_PATH].keys_gen(),
        gen_before
    );
    assert!(!rt_same.core().commit.virtuals[LIST_PATH].has_unhydrated_prefix());
    assert_pending(
        rt_same.step_selection_copy(&mut job_same, SelectionCopyBudget::rows(50)),
        150,
        COUNT,
    );
    rt_same.update_if(|_, tx| {
        tx.scroll_to_instant_f64("vp", 0.0, 200.0);
        false
    });
    rt_same.frame(FRAME_DT);
    let SelectionCopyStep::Complete(copy) =
        rt_same.step_selection_copy(&mut job_same, SelectionCopyBudget::rows(1000))
    else {
        panic!("expected Complete when virtual_rows_version is unchanged");
    };
    assert_eq!(copy.text(), rt_same.selected_text().expect("selected text"));

    // Bumping virtual_rows_version invalidates the job after the frame commits.
    let mut rt_bump = make();
    let bump_gen = rt_bump.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt_bump);
    let mut job_bump = rt_bump.begin_selection_copy().expect("bumped-version job");
    assert_pending(
        rt_bump.step_selection_copy(&mut job_bump, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_bump.update(|s, _| {
        s.rows.swap(99, 100);
        s.version += 1;
    });
    rt_bump.frame(FRAME_DT);
    assert_ne!(
        rt_bump.core().commit.virtuals[LIST_PATH].keys_gen(),
        bump_gen
    );
    assert_eq!(
        rt_bump.step_selection_copy(&mut job_bump, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
}

#[test]
fn unhydrated_incremental_copy_invalidates_on_uncommitted_update_and_poll() {
    // 1. Swap via `update` without calling `frame()` before resuming.
    let mut rt_pre = new_unversioned();
    drag_header_to_footer(&mut rt_pre);
    let mut job_pre = rt_pre.begin_selection_copy().expect("pre-frame job");
    assert_pending(
        rt_pre.step_selection_copy(&mut job_pre, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_pre.update(|rows, _| rows.swap(99, 100));
    assert_eq!(
        rt_pre.step_selection_copy(&mut job_pre, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 2. Clean scroll commit followed by an uncommitted `update` before resuming.
    let mut rt_after = new_unversioned();
    drag_header_to_footer(&mut rt_after);
    let mut job_after = rt_after.begin_selection_copy().expect("after-scroll job");
    assert_pending(
        rt_after.step_selection_copy(&mut job_after, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_after.update_if(|_, tx| {
        tx.scroll_to_instant_f64("vp", 0.0, 200.0);
        false
    });
    rt_after.frame(FRAME_DT);
    rt_after.update(|rows, _| rows.swap(99, 100));
    assert_eq!(
        rt_after.step_selection_copy(&mut job_after, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 3. Jobs started while an uncommitted `update` is pending invalidate instead of reading a
    //    stale committed span against a swapped or truncated `RowSource`.
    let mut rt_same_dirty = new_unversioned();
    drag_header_to_footer(&mut rt_same_dirty);
    rt_same_dirty.update(|rows, _| rows.swap(0, 100));
    let mut job_dirty = rt_same_dirty
        .begin_selection_copy()
        .expect("already-dirty swap job");
    assert_eq!(
        rt_same_dirty.step_selection_copy(&mut job_dirty, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
    let mut rt_trunc_dirty = new_unversioned();
    drag_header_to_footer(&mut rt_trunc_dirty);
    rt_trunc_dirty.update(|rows, _| rows.truncate(50));
    let mut job_trunc = rt_trunc_dirty
        .begin_selection_copy()
        .expect("already-dirty truncate job");
    assert_eq!(
        rt_trunc_dirty.step_selection_copy(&mut job_trunc, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 4. Swap performed inside `poll()` (sets `ran` without `commit.dirty`) before commit.
    let mut rt_poll = new_unversioned();
    let poll_gen = rt_poll.core().commit.virtuals[LIST_PATH].keys_gen();
    drag_header_to_footer(&mut rt_poll);
    let mut job_poll = rt_poll.begin_selection_copy().expect("poll job");
    assert_pending(
        rt_poll.step_selection_copy(&mut job_poll, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    assert!(!rt_poll.core().commit.dirty);
    rt_poll.poll = Some(|rows, _, _| {
        rows.swap(99, 100);
        true
    });
    rt_poll.frame(FRAME_DT);
    assert_ne!(
        rt_poll.core().commit.virtuals[LIST_PATH].keys_gen(),
        poll_gen
    );
    assert_eq!(
        rt_poll.step_selection_copy(&mut job_poll, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 5. Direct hydration returns early while uncommitted state is pending (no OOB on truncate).
    let mut rt_direct = new_unversioned();
    let len_before = rt_direct.core().commit.virtuals[LIST_PATH].keys.len();
    rt_direct.update(|rows, _| rows.truncate(50));
    {
        let (core, app) = rt_direct.split_mut();
        core.hydrate_virtual_prefix_to(&app, LIST_PATH, COUNT);
        core.hydrate_all_virtual_prefixes(&app);
    }
    let vd = &rt_direct.core().commit.virtuals[LIST_PATH];
    assert!(vd.has_unhydrated_prefix());
    assert_eq!(vd.keys.len(), len_before);
    assert!(!rt_direct.set_virtual_selection(
        VirtualSelectionEndpoint::new(LIST_PATH, "r-1", "", 0),
        VirtualSelectionEndpoint::new(LIST_PATH, "r-350", "", 0),
    ));
    rt_direct.frame(FRAME_DT);
    assert_eq!(rt_direct.core().commit.virtuals[LIST_PATH].keys.len(), 50);

    // 6. Direct `rt.state` mutation paired with `rt.invalidate()` invalidates before frame().
    let mut rt_inv = new_unversioned();
    drag_header_to_footer(&mut rt_inv);
    let mut job_inv = rt_inv.begin_selection_copy().expect("invalidate job");
    assert_pending(
        rt_inv.step_selection_copy(&mut job_inv, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_inv.state.swap(99, 100);
    rt_inv.invalidate();
    assert_eq!(
        rt_inv.step_selection_copy(&mut job_inv, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 7. Standalone hidden/timer poll mutation invalidates before frame().
    let mut rt_hid = new_unversioned();
    drag_header_to_footer(&mut rt_hid);
    let mut job_hid = rt_hid.begin_selection_copy().expect("hidden poll job");
    assert_pending(
        rt_hid.step_selection_copy(&mut job_hid, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_hid.poll = Some(|rows, _, _| {
        rows.swap(99, 100);
        true
    });
    assert!(rt_hid.poll_hidden());
    assert_eq!(
        rt_hid.step_selection_copy(&mut job_hid, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
}

#[test]
fn unhydrated_multi_list_incremental_copy_invalidates_on_swap() {
    let make = || {
        let mut rt = Runtime::new(
            DualState {
                a: (0..COUNT).collect(),
                b: (0..COUNT).collect(),
            },
            dual_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.core().commit.virtuals["grp/vp_a/list_a"].has_unhydrated_prefix());
        assert!(rt.core().commit.virtuals["grp/vp_b/list_b"].has_unhydrated_prefix());
        rt
    };

    // Swap in second unhydrated segment + frame -> VirtualKeysChanged.
    let mut rt_swap = make();
    drag_header_to_footer(&mut rt_swap);
    let mut job_swap = rt_swap.begin_selection_copy().expect("multi swap job");
    assert_pending(
        rt_swap.step_selection_copy(&mut job_swap, SelectionCopyBudget::rows(100)),
        100,
        COUNT * 2,
    );
    rt_swap.update(|s, _| s.b.swap(99, 100));
    rt_swap.frame(FRAME_DT);
    assert_eq!(
        rt_swap.step_selection_copy(&mut job_swap, SelectionCopyBudget::rows(2000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // Swap in first unhydrated segment without frame -> VirtualKeysChanged.
    let mut rt_pre = make();
    drag_header_to_footer(&mut rt_pre);
    let mut job_pre = rt_pre.begin_selection_copy().expect("multi pre-frame job");
    assert_pending(
        rt_pre.step_selection_copy(&mut job_pre, SelectionCopyBudget::rows(100)),
        100,
        COUNT * 2,
    );
    rt_pre.update(|s, _| s.a.swap(99, 100));
    assert_eq!(
        rt_pre.step_selection_copy(&mut job_pre, SelectionCopyBudget::rows(2000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // Clean frame across both unhydrated segments completes matching `selected_text()`.
    let mut rt_ok = make();
    drag_header_to_footer(&mut rt_ok);
    let mut job_ok = rt_ok.begin_selection_copy().expect("multi clean job");
    assert_pending(
        rt_ok.step_selection_copy(&mut job_ok, SelectionCopyBudget::rows(100)),
        100,
        COUNT * 2,
    );
    rt_ok.frame(FRAME_DT);
    let SelectionCopyStep::Complete(copy) =
        rt_ok.step_selection_copy(&mut job_ok, SelectionCopyBudget::rows(2000))
    else {
        panic!("expected Complete for clean multi-list copy");
    };
    assert_eq!(copy.text(), rt_ok.selected_text().expect("selected text"));
}

#[test]
fn retained_update_preserves_retained_commit_and_invalidates_uncommitted_copy() {
    struct RetainedState {
        count: u32,
        rows: Vec<usize>,
        region: RetainedRegion,
        root_views: Rc<Cell<usize>>,
    }

    fn retained_view(s: &RetainedState, _: &mut Cx<RetainedState>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        let style = row_style();
        let badge = s
            .region
            .view("badge", |s: &RetainedState, _| {
                text(format!("c={}", s.count))
                    .key("lbl")
                    .font(row_style())
                    .h(20.0)
            })
            .size(300.0, 20.0);
        col().size(300.0, 180.0).child(badge).child(
            col()
                .key("grp")
                .size(300.0, 160.0)
                .selection_group(true)
                .child(text("HDR").key("hdr").font(style).h(20.0).selectable(true))
                .child(
                    col()
                        .key("vp")
                        .size(300.0, 100.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            col()
                                .key("list")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    s.rows.len(),
                                    20.0,
                                    |s: &RetainedState, i| Cow::Owned(format!("r-{}", s.rows[i])),
                                    move |s: &RetainedState, i| {
                                        text(format!("item-{:03}", s.rows[i]))
                                            .key(format!("t-{}", s.rows[i]))
                                            .font(style)
                                            .h(20.0)
                                            .selectable(true)
                                    },
                                ),
                        ),
                )
                .child(text("FTR").key("ftr").font(style).h(20.0).selectable(true)),
        )
    }

    let make = || {
        let views = Rc::new(Cell::new(0usize));
        let mut rt = Runtime::new(
            RetainedState {
                count: 0,
                rows: (0..COUNT).collect(),
                region: RetainedRegion::new(),
                root_views: Rc::clone(&views),
            },
            retained_view,
            (300.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(views.get(), 1);
        (rt, views)
    };

    // 1. `update_retained` must keep `CommitKind::Retained` reachable (no root rebuild) once the
    //    sibling `virtual_rows` list has finished its Frame-0 overscan fill.
    let (mut rt_ret, views) = make();
    for _ in 0..16 {
        if !rt_ret.frame(0.02) && rt_ret.wake_deadline().is_none() {
            break;
        }
    }
    let views_before = views.get();
    rt_ret.update_retained(|s, tx| {
        s.count = 1;
        tx.instant();
        s.region.invalidate();
    });
    assert!(!rt_ret.core().commit.state_dirty);
    assert!(rt_ret.core().commit.row_source_untrusted);
    rt_ret.frame(FRAME_DT);
    assert_eq!(
        views.get(),
        views_before,
        "root view must not re-run for update_retained"
    );
    assert_eq!(rt_ret.retained_stats().splices, 1);
    assert_eq!(rt_ret.retained_stats().fallbacks, 0);
    assert!(!rt_ret.core().commit.row_source_untrusted);

    // 2. An uncommitted `update_retained` still invalidates `step_selection_copy` before frame().
    let (mut rt_copy, _) = make();
    drag_header_to_footer(&mut rt_copy);
    let mut job = rt_copy.begin_selection_copy().expect("retained copy job");
    assert_pending(
        rt_copy.step_selection_copy(&mut job, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    rt_copy.update_retained(|s, tx| {
        s.count = 2;
        tx.instant();
        s.region.invalidate();
    });
    assert_eq!(
        rt_copy.step_selection_copy(&mut job, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
}

#[test]
fn host_virtual_incremental_copy_invalidates_on_uncommitted_mutation() {
    let ep_0 = VirtualSelectionEndpoint::new(LIST_PATH, "r-0", "", 0);
    let ep_1 = VirtualSelectionEndpoint::new(LIST_PATH, "r-1", "", 0);
    let ep_1_mid = VirtualSelectionEndpoint::new(LIST_PATH, "r-1", "", 4);
    let ep_350 = VirtualSelectionEndpoint::new(LIST_PATH, "r-350", "", 8);

    // 1. Mid-copy swap without frame() -> VirtualKeysChanged.
    let mut rt_swap = new_unversioned();
    assert!(rt_swap.set_virtual_selection(ep_1.clone(), ep_350.clone()));
    let mut job_swap = rt_swap.begin_selection_copy().expect("host swap job");
    assert_pending(
        rt_swap.step_selection_copy(&mut job_swap, SelectionCopyBudget::rows(100)),
        100,
        350,
    );
    rt_swap.update(|rows, _| rows.swap(99, 100));
    assert_eq!(
        rt_swap.step_selection_copy(&mut job_swap, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 2. Truncate before begin_selection_copy() -> VirtualKeysChanged without OOB read.
    let mut rt_trunc = new_unversioned();
    assert!(rt_trunc.set_virtual_selection(ep_1.clone(), ep_350.clone()));
    rt_trunc.update(|rows, _| rows.truncate(10));
    let mut job_trunc = rt_trunc.begin_selection_copy().expect("host trunc job");
    assert_eq!(
        rt_trunc.step_selection_copy(&mut job_trunc, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 3. Selection-only dirty from an earlier `set_virtual_selection` does not block hydration.
    let mut rt_ok = new_unversioned();
    assert!(rt_ok.set_virtual_selection(ep_0, ep_1_mid));
    assert!(rt_ok.core().commit.dirty);
    assert!(!rt_ok.core().commit.row_source_untrusted);
    assert!(rt_ok.set_virtual_selection(ep_1, ep_350));
    let mut job_ok = rt_ok.begin_selection_copy().expect("host ok job");
    assert!(matches!(
        rt_ok.step_selection_copy(&mut job_ok, SelectionCopyBudget::rows(1000)),
        SelectionCopyStep::Complete(_)
    ));
}
