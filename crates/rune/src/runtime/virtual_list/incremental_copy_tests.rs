//! Regression tests for pull-based incremental selection copy across unhydrated `virtual_rows`
//! prefixes (`#10261`).

use std::borrow::Cow;

use crate::{
    Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, SelectionCopyBudget, SelectionCopyInvalidated,
    SelectionCopyStep, TextStyle, col, text,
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

    // 3. Job started after an already-pending `update` still completes when nothing else mutates.
    let mut rt_same_dirty = new_unversioned();
    drag_header_to_footer(&mut rt_same_dirty);
    rt_same_dirty.update(|rows, _| rows.swap(99, 100));
    let mut job_dirty = rt_same_dirty
        .begin_selection_copy()
        .expect("already-dirty job");
    assert_pending(
        rt_same_dirty.step_selection_copy(&mut job_dirty, SelectionCopyBudget::rows(100)),
        100,
        COUNT,
    );
    let SelectionCopyStep::Complete(dirty_copy) =
        rt_same_dirty.step_selection_copy(&mut job_dirty, SelectionCopyBudget::rows(1000))
    else {
        panic!("expected Complete when no update ran after begin_selection_copy");
    };
    assert_eq!(dirty_copy.text().matches("item-099").count(), 1);
    assert_eq!(dirty_copy.text().matches("item-100").count(), 1);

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

    // 5. Direct `hydrate_virtual_prefix_to` while dirty bumps `keys_gen` even before commit.
    let mut rt_direct = new_unversioned();
    let direct_gen = rt_direct.core().commit.virtuals[LIST_PATH].keys_gen();
    rt_direct.update(|rows, _| rows.swap(99, 100));
    {
        let (core, app) = rt_direct.split_mut();
        core.hydrate_virtual_prefix_to(&app, LIST_PATH, COUNT);
    }
    assert_ne!(
        rt_direct.core().commit.virtuals[LIST_PATH].keys_gen(),
        direct_gen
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
