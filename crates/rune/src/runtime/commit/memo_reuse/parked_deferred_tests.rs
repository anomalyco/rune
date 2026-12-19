//! Parity and fail-closed tests for parking and warm-splicing `virtual_rows` lists whose
//! `OverscanFill` is still deferred (including `#10207`'s `100 ms` idle overscan tail fill).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use super::tests::assert_same_tree;
use crate::runtime::AnimSource;
use crate::runtime::virtual_list::fill::State as FillState;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, col, el, region, row, text};

const ROW_COUNT: usize = 80;
const ROW_H: f32 = 20.0;
const VIEWPORT: (f32, f32) = (420.0, 240.0);

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn snapshot_ids<S: 'static>(rt: &Runtime<S>, needle: &str) -> HashMap<String, u64> {
    rt.tree
        .nodes
        .iter()
        .filter(|n| n.path.as_str().contains(needle))
        .map(|n| (n.path.as_str().to_owned(), n.id.0))
        .collect()
}

struct TabState {
    use_region: bool,
    tab: usize,
    builds: Rc<Cell<usize>>,
}

fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
    let body = if s.tab == 0 {
        let build_pane = || {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            ROW_COUNT,
                            ROW_H,
                            |_: &TabState, i| Cow::Owned(format!("r-{i}")),
                            |st: &TabState, i| {
                                st.builds.set(st.builds.get() + 1);
                                row().w_full().h(ROW_H).child(
                                    text(format!("Row {i}"))
                                        .font(TextStyle::new(12.0, 400.0))
                                        .key("lbl"),
                                )
                            },
                        ),
                )
        };
        if s.use_region {
            region("vtab-0", build_pane)
        } else {
            build_pane().key("vtab-0")
        }
    } else {
        col()
            .key("other-tab")
            .w_full()
            .h_full()
            .child(text("Other").key("o"))
    };
    col().key("root").w_full().h_full().child(body)
}

#[test]
fn deferred_idle_tail_parks_stays_quiet_splices_and_finishes_fill() {
    let builds_m = Rc::new(Cell::new(0usize));
    let mut rt_m = Runtime::new(
        TabState {
            use_region: true,
            tab: 0,
            builds: Rc::clone(&builds_m),
        },
        tab_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        TabState {
            use_region: false,
            tab: 0,
            builds: Rc::new(Cell::new(0)),
        },
        tab_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );

    // Advance until the immediate 0.5 vp idle band is mounted and the 100 ms idle tail wait arms,
    // without waiting for the tail deadline to expire.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.frame(0.0);
        for _ in 0..8 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    }
    let list_path = "root/vtab-0/rows";
    let mid_range = rt_m.commit.virtuals[list_path].range.clone();
    assert!(
        rt_m.commit.virtuals[list_path].has_deferred_overscan_fill(),
        "list must still hold deferred overscan tail during 100 ms idle wait"
    );
    assert!(
        matches!(
            rt_m.commit.virtual_fill.state(),
            FillState::IdleWaiting { .. }
        ),
        "expected IdleWaiting before tail fill, got {:?}",
        rt_m.commit.virtual_fill.state()
    );
    assert!(rt_m.wake_deadline().is_some());
    let ids0 = snapshot_ids(&rt_m, "vtab-0");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);

    // Switch Tab 0 -> Tab 1 before the 100 ms idle tail finishes: Tab 0 must park immediately.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
    }
    let anim_park = rt_m.frame(1.0 / 60.0);
    rt_f.frame(1.0 / 60.0);
    assert!(
        !anim_park,
        "unmounting deferred tab must stop requesting fill frames"
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        1,
        "deferred virtual tab must park"
    );
    assert_eq!(rt_m.commit.virtual_fill.state(), FillState::Idle);
    assert!(rt_m.commit.virtual_fill.wake.is_none());
    assert_eq!(rt_m.motion.anim_sources & AnimSource::VIRTUAL_FILL, 0);

    // Stay on Tab 1 well past 100 ms: parked Tab 0 must not trigger commits or re-arm wakes.
    let commits_parked = rt_m.commit.commits;
    for _ in 0..16 {
        assert!(
            !rt_m.frame(1.0 / 60.0),
            "parked deferred tab must stay quiet"
        );
        rt_f.frame(1.0 / 60.0);
    }
    assert_eq!(rt_m.commit.commits, commits_parked);
    assert_eq!(rt_m.commit.virtual_fill.state(), FillState::Idle);
    assert_eq!(rt_m.wake_deadline(), None);
    assert_eq!(rt_m.motion.anim_sources & AnimSource::VIRTUAL_FILL, 0);
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);

    // Switch back Tab 1 -> Tab 0: warm splice reuses all mounted rows with 0 rebuilds and re-arms
    // the idle tail wait.
    builds_m.set(0);
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before + 1
    );
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);
    assert_eq!(
        builds_m.get(),
        0,
        "warm splice must skip rebuilding already-mounted rows"
    );
    assert_eq!(rt_m.commit.virtuals[list_path].range, mid_range);
    assert!(rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());
    assert!(matches!(
        rt_m.commit.virtual_fill.state(),
        FillState::IdleWaiting { .. }
    ));
    assert!(rt_m.wake_deadline().is_some());
    assert_eq!(snapshot_ids(&rt_m, "vtab-0"), ids0);

    // Repeat departure and return before 100 ms elapses reuses the live Arc<ParkedFlatCore>.
    let reuses_before = rt_m.commit.memo_reuse.parked.core_reuse_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert_eq!(
        rt_m.commit.memo_reuse.parked.core_reuse_count(),
        reuses_before + 1
    );
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before + 2
    );
    assert_eq!(builds_m.get(), 0);

    // Wait past 100 ms: only the deferred overscan tail rows are built, matching a fresh runtime.
    settle(&mut rt_m);
    settle(&mut rt_f);
    let settled_range = rt_m.commit.virtuals[list_path].range.clone();
    assert!(!rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());
    assert!(settled_range.len() > mid_range.len());
    assert_eq!(
        builds_m.get(),
        settled_range.len() - mid_range.len(),
        "only deferred overscan tail rows should be built after warm splice"
    );
    assert_eq!(rt_m.commit.virtual_fill.state(), FillState::Idle);
    assert_same_tree(&rt_m, &rt_f, "deferred-idle-tail-settled");
}

#[test]
fn deferred_frame0_parks_before_idle_band_and_completes_fill_on_return() {
    let builds_m = Rc::new(Cell::new(0usize));
    let mut rt_m = Runtime::new(
        TabState {
            use_region: true,
            tab: 0,
            builds: Rc::clone(&builds_m),
        },
        tab_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        TabState {
            use_region: false,
            tab: 0,
            builds: Rc::new(Cell::new(0)),
        },
        tab_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );

    // Single frame only: visible rows + tight guard, before the 0.5 vp idle band finishes.
    assert!(rt_m.frame(0.0));
    rt_f.frame(0.0);
    let list_path = "root/vtab-0/rows";
    let f0_range = rt_m.commit.virtuals[list_path].range.clone();
    assert!(rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());
    assert!(matches!(
        rt_m.commit.virtual_fill.state(),
        FillState::Filling { .. }
    ));

    // Leave Tab 0 immediately: parks cleanly and retires the active fill with zero armed wakes.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
    }
    assert!(!rt_m.frame(1.0 / 60.0));
    rt_f.frame(1.0 / 60.0);
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert_eq!(rt_m.commit.virtual_fill.state(), FillState::Idle);
    assert_eq!(rt_m.wake_deadline(), None);
    assert_eq!(rt_m.motion.anim_sources & AnimSource::VIRTUAL_FILL, 0);

    // Return immediately: splices Frame-0 rows with 0 rebuilds, resumes Filling, and settles.
    builds_m.set(0);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
    }
    assert!(rt_m.frame(1.0 / 60.0));
    rt_f.frame(1.0 / 60.0);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 1);
    assert_eq!(builds_m.get(), 0);
    assert_eq!(rt_m.commit.virtuals[list_path].range, f0_range);
    assert!(rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());
    assert!(matches!(
        rt_m.commit.virtual_fill.state(),
        FillState::Filling { .. }
    ));

    settle(&mut rt_m);
    settle(&mut rt_f);
    let settled_range = rt_m.commit.virtuals[list_path].range.clone();
    assert!(!rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());
    assert!(settled_range.len() > f0_range.len());
    assert_eq!(builds_m.get(), settled_range.len() - f0_range.len());
    assert_same_tree(&rt_m, &rt_f, "deferred-frame0-settled");
}

#[test]
fn deferred_parked_fails_closed_when_scroll_offset_uncovers_viewport() {
    const TOTAL_ROWS: usize = 120;
    const TOTAL_H: f32 = TOTAL_ROWS as f32 * ROW_H;

    fn shared_scroll_view(s: &TabState, _: &mut Cx<TabState>) -> El {
        let body = if s.tab == 0 {
            let build_list = || {
                col().w_full().min_h(TOTAL_H).child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            TOTAL_ROWS,
                            ROW_H,
                            |_: &TabState, i| Cow::Owned(format!("r-{i}")),
                            |st: &TabState, i| {
                                st.builds.set(st.builds.get() + 1);
                                row().w_full().h(ROW_H).child(
                                    text(format!("Row {i}"))
                                        .font(TextStyle::new(12.0, 400.0))
                                        .key("lbl"),
                                )
                            },
                        ),
                )
            };
            if s.use_region {
                region("vtab-0", build_list)
            } else {
                build_list().key("vtab-0")
            }
        } else {
            el().key("other").w_full().h(TOTAL_H).min_h(TOTAL_H)
        };
        col().key("root").w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(body),
        )
    }

    // Check both an offset whose full overscan still encloses the parked partial range while
    // leaving the viewport uncovered (`100.0`) and a fully disjoint offset (`1000.0`).
    for target_y in [100.0_f32, 1000.0_f32] {
        let builds_m = Rc::new(Cell::new(0usize));
        let mut rt_m = Runtime::new(
            TabState {
                use_region: true,
                tab: 0,
                builds: Rc::clone(&builds_m),
            },
            shared_scroll_view,
            VIEWPORT,
            Env::new(true, 1.0),
        );
        let mut rt_f = Runtime::new(
            TabState {
                use_region: false,
                tab: 0,
                builds: Rc::new(Cell::new(0)),
            },
            shared_scroll_view,
            VIEWPORT,
            Env::new(true, 1.0),
        );
        let list_path = "root/scroll/vtab-0/rows";
        rt_m.frame(0.0);
        rt_f.frame(0.0);
        assert!(rt_m.commit.virtuals[list_path].has_deferred_overscan_fill());

        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = 1;
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);

        // Move the persistent scrollport while Tab 0 is parked, then return with no scroll request
        // in the return transaction so `probe_parked_list` checks coverage at `target_y`.
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|_, tx| {
                tx.instant();
                tx.scroll_to_instant("scroll", 0.0, target_y);
            });
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(
            rt_m.scroll_offset_f64("scroll"),
            Some((0.0, f64::from(target_y)))
        );

        builds_m.set(0);
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = 0;
            });
            rt.frame(1.0 / 60.0);
            settle(rt);
        }
        assert_eq!(
            rt_m.commit.memo_reuse.parked.splice_count(),
            0,
            "uncovered offset {target_y} must fail closed without splicing"
        );
        assert!(
            builds_m.get() > 0,
            "fail-closed return at {target_y} must rebuild rows"
        );
        assert!(!rt_m.commit.virtuals[list_path].viewport_uncovered(f64::from(target_y), false));
        assert_same_tree(&rt_m, &rt_f, &format!("deferred-uncovered-{target_y}"));
    }
}
