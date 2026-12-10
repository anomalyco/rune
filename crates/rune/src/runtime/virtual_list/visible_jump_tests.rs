//! Regression tests for `on_visible_rows` stability across programmatic jumps, short-tail
//! clamping, and overscan row growth above a revealed row (#5805).

use std::borrow::Cow;
use std::ops::Range;

use super::*;
use crate::{GrowthSpec, ScrollSpec, col, el};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    assert!(
        (0..240).any(|_| !rt.frame(1.0 / 60.0)),
        "virtual list runtime must settle within 240 frames"
    );
}

#[test]
fn scroll_into_view_and_scroll_key_to_short_tail_never_report_past_clamped_top() {
    struct State {
        reports: Vec<Range<usize>>,
    }

    // 100 rows estimated at 40 pt each, actually laying out at 20 pt each in a 420 pt viewport.
    // Tail rows 85..100 estimate as 600 pt (> 420 pt) before mounting, but actually measure
    // 300 pt (< 420 pt), so max_offset clamps the visible top to row 79 (79..100).
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scroll")
            .size(300.0, 420.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        100,
                        40.0,
                        |_: &State, i| Cow::Owned(format!("r{i}")),
                        |_: &State, _| el().w_full().h(20.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut State, r| {
                        s.reports.push(r);
                        false
                    }),
            )
    }

    for use_key_to in [false, true] {
        let mut rt = Runtime::new(
            State { reports: Vec::new() },
            view,
            (300.0, 420.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        assert_eq!(rt.state.reports, [0..21]);

        rt.update(|_, tx| {
            if use_key_to {
                tx.scroll_key_to("r85", 0.0);
            } else {
                tx.scroll_into_view("r99");
                tx.scroll_into_view("r85");
            }
        });
        settle(&mut rt);

        assert_eq!(
            rt.state.reports.last(),
            Some(&(79..100)),
            "use_key_to={use_key_to}: final visible range clamps to 79..100, got {:?}",
            rt.state.reports
        );
        assert!(
            rt.state.reports.iter().all(|r| r.start <= 79),
            "use_key_to={use_key_to}: on_visible_rows must never report past clamped top 79: {:?}",
            rt.state.reports
        );
    }
}

#[test]
fn scroll_into_view_anchors_against_taller_overscan_rows_during_visible_rows_rebuild() {
    // 6 sections x 21 rows (1 header of 44 pt + 20 lines of 20 pt = 444 pt > 420 pt viewport),
    // with uniform 20 pt row estimate. Jumping to section 5 (row 105) triggers an on_visible_rows
    // follow-up rebuild that mounts section 4's taller header (row 84, +24 pt) while the Reveal
    // request is still active. Anchor compensation must keep row 105 flush at y = 0 without
    // drifting down to row 103 (section 4).
    const SECTIONS: usize = 6;
    const PER_SECTION: usize = 21;
    const TOTAL: usize = SECTIONS * PER_SECTION;

    struct State {
        reports: Vec<Range<usize>>,
        sections: Vec<usize>,
        last_section: Option<usize>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scroll")
            .size(400.0, 420.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        TOTAL,
                        20.0,
                        |_: &State, i| Cow::Owned(format!("r{i}")),
                        |_: &State, i| {
                            let h = if i % PER_SECTION == 0 { 44.0 } else { 20.0 };
                            el().w_full().h(h)
                        },
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut State, r| {
                        let sec = r.start / PER_SECTION;
                        s.reports.push(r);
                        if s.last_section != Some(sec) {
                            s.last_section = Some(sec);
                            s.sections.push(sec);
                            true
                        } else {
                            false
                        }
                    }),
            )
    }

    let mut rt = Runtime::new(
        State { reports: Vec::new(), sections: Vec::new(), last_section: None },
        view,
        (400.0, 420.0),
        Env::new(true, 2.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.sections, [0]);

    let target = (SECTIONS - 1) * PER_SECTION;
    rt.update(move |_, tx| {
        tx.scroll_into_view(format!("r{}", TOTAL - 1));
        tx.scroll_into_view(format!("r{target}"));
    });
    settle(&mut rt);

    let header = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r105") && !e.exiting)
        .expect("section 5 header mounted");
    assert!(
        header.rect[1].abs() < 0.5,
        "section 5 header must remain flush at viewport top, got y={}",
        header.rect[1]
    );
    assert_eq!(
        rt.state.sections,
        [0, 5],
        "on_visible_rows must not bounce [0, 5, 4]; reports={:?}",
        rt.state.reports
    );
    assert_eq!(rt.state.reports, [0..20, 105..125]);
}

#[test]
fn uncovered_viewport_defers_visible_rows_until_remount_measures_it() {
    struct State {
        reports: Vec<Range<usize>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        200,
                        20.0,
                        |_: &State, i| Cow::Owned(format!("r{i}")),
                        |_: &State, _| el().w_full().h(20.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut State, r| {
                        s.reports.push(r);
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        State { reports: Vec::new() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.reports, [0..10]);

    // Move scroll offset past the mounted overscan before the next remount runs.
    let scroll_id = rt.node("scroll").expect("scroll node").id;
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 3000.0;
    assert!(!rt.core_mut().report_visible_rows(), "uncovered indexed viewport defers report");
    assert_eq!(rt.state.reports, [0..10]);

    // Next frame remounts and measures rows 150..160 and delivers the settled range immediately.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reports, [0..10, 150..160]);
}

#[test]
fn uncovered_jump_cancels_queued_stale_visible_rows_report() {
    struct State {
        reports: Vec<Range<usize>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        200,
                        20.0,
                        |_: &State, i| Cow::Owned(format!("r{i}")),
                        |_: &State, _| el().w_full().h(20.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut State, r| {
                        s.reports.push(r);
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        State { reports: Vec::new() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.reports, [0..10]);

    // Queue a covered intermediate range A (2..12), matching momentum queueing a visible-rows
    // report at the end of a frame before the next frame dispatches the action queue.
    let scroll_id = rt.node("scroll").expect("scroll node").id;
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 40.0;
    assert!(rt.core_mut().report_visible_rows(), "covered range A queues VisibleRows");
    assert!(
        rt.core()
            .frame
            .queue
            .iter()
            .any(|a| matches!(a, Action::VisibleRows(_, Range { start: 2, end: 12 }))),
        "range A (2..12) must be queued pending dispatch"
    );

    // Before the next frame dispatches, a wheel jump moves past the mounted rows to range B
    // (150..160). Frame start must cancel stale A so only settled B fires.
    rt.wheel(150.0, 100.0, -2960.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.reports,
        [0..10, 150..160],
        "stale queued range A (2..12) must be cancelled so only settled B (150..160) fires"
    );

    // Verify cancelling an undelivered queued report does not leave reported_visible stuck on
    // the cancelled range if scroll returns to that range before remounting.
    settle(&mut rt);
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 3040.0;
    assert!(rt.core_mut().report_visible_rows(), "covered range 152..162 queues VisibleRows");
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 0.0;
    assert!(!rt.core_mut().report_visible_rows(), "uncovered jump cancels queued 152..162");
    assert!(
        !rt.core().frame.queue.iter().any(|a| matches!(a, Action::VisibleRows(..))),
        "uncovered jump must drop stale queued VisibleRows"
    );
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 3040.0;
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.reports,
        [0..10, 150..160, 152..162],
        "returning to cancelled range must still report it"
    );
}
