//! Regression tests ensuring post-commit scroll motion (final settling ticks, instant scroll
//! requests, `PoseOnly` wheel ease, tracked `on_scroll_offset`, post-commit shrink clamps, and
//! timer substeps sharing an outer frame) commits crossed `window_layout_with` thresholds without
//! lag, stranding, spurious enter/exit transitions, or unbounded re-commits.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use crate::runtime::CommitWhy;
use crate::{
    Color, Cx, El, Env, Runtime, ScrollPos, ScrollSpec, Spring, Tracked, Transition, Tx, col, el,
    row,
};

const BAND_STEP: f32 = 186.0;
const DT: f64 = 1.0 / 60.0;

const BAND_0_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BAND_1_COLOR: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const BAND_2_COLOR: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const NEUTRAL_COLOR: Color = Color { r: 0.85, g: 0.85, b: 0.85, a: 1.0 };

fn badge_color(band: usize) -> Color {
    match band {
        0 => BAND_0_COLOR,
        1 => BAND_1_COLOR,
        _ => BAND_2_COLOR,
    }
}

fn has_rect_fill<S: 'static>(rt: &Runtime<S>, color: Color) -> bool {
    let want = crate::runtime::paint::blend::premul(color, 1.0, rt.core().paint.srgb_blend);
    rt.instances.iter().any(|i| {
        i.kind() == Some(crate::render::Kind::Rect)
            && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02)
    })
}

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..8 {
        rt.frame(DT);
    }
}

struct BandState {
    band: Cell<usize>,
    prev_band: Cell<Option<usize>>,
    swaps: Cell<usize>,
    views: Cell<usize>,
    clicks: usize,
    horizontal: bool,
    tracked_y: Option<Rc<RefCell<Tracked<f32>>>>,
}

impl BandState {
    fn new(horizontal: bool) -> Self {
        Self {
            band: Cell::new(0),
            prev_band: Cell::new(None),
            swaps: Cell::new(0),
            views: Cell::new(0),
            clicks: 0,
            horizontal,
            tracked_y: None,
        }
    }
}

fn band_view(s: &BandState, cx: &mut Cx<BandState>) -> El {
    s.views.set(s.views.get() + 1);
    if let Some(ty) = &s.tracked_y {
        let _ = **ty.borrow();
    }
    let band = if s.horizontal {
        cx.window_layout_with("content", |r| ((-r[0]).max(0.0) / BAND_STEP).floor() as usize)
    } else {
        cx.window_layout_with("content", |r| ((-r[1]).max(0.0) / BAND_STEP).floor() as usize)
    }
    .unwrap_or(0);
    if let Some(prev) = s.prev_band.replace(Some(band))
        && prev != band
    {
        s.swaps.set(s.swaps.get() + 1);
    }
    s.band.set(band);

    let mut scroller = if s.horizontal {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .items_start()
            .scroll_x()
            .child(el().key("content").size(800.0, 200.0))
    } else {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("content").w_full().h(800.0))
    };
    if let Some(ty) = &s.tracked_y {
        let ty = Rc::clone(ty);
        scroller = scroller.on_scroll_offset(move |pos: ScrollPos| {
            Tracked::set(&mut *ty.borrow_mut(), pos.offset[1]);
        });
    }

    let badge = el()
        .key(format!("band-{band}"))
        .size(100.0, 20.0)
        .fill(badge_color(band))
        .transition(Transition::opacity())
        .enter_in_instant();

    let btn = el()
        .key("btn")
        .size(100.0, 40.0)
        .fill(NEUTRAL_COLOR)
        .on_press(|st: &mut BandState| st.clicks += 1);

    row()
        .key("root")
        .size(300.0, 200.0)
        .child(scroller)
        .child(col().size(100.0, 200.0).child(btn).child(badge))
}

fn run_final_tick_band_cross(motion_needs_cause: bool, horizontal: bool) {
    let mut rt =
        Runtime::new(BandState::new(horizontal), band_view, (300.0, 200.0), Env::new(true, 1.0));
    if motion_needs_cause {
        rt.core_mut().enable_motion_needs_cause();
    }
    rt.core_mut().frame.enable_trace_channels(true);
    rt.frame(0.0);
    settle(&mut rt);

    // Position 6 pt below the 186 pt band boundary and settle in band 0.
    rt.update_if(move |_, tx| {
        if horizontal {
            tx.scroll_to_instant("scroll", 180.0, 0.0);
        } else {
            tx.scroll_to_instant("scroll", 0.0, 180.0);
        }
        false
    });
    settle(&mut rt);
    assert_eq!(rt.state.band.get(), 0);
    assert_eq!(rt.state.swaps.get(), 0);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_1_COLOR));
    assert!(!rt.core().animating);

    // Critically damped glide from 180.0 to 186.0 stays strictly below 186.0 until the final
    // settling tick snaps the remaining < 0.1 pt displacement and ends `scroll_anim`.
    rt.update_if(move |_, tx| {
        tx.animated();
        if horizontal {
            tx.scroll_to_with("scroll", BAND_STEP, 0.0, Spring::new(0.18, 0.0));
        } else {
            tx.scroll_to_with("scroll", 0.0, BAND_STEP, Spring::new(0.18, 0.0));
        }
        false
    });

    let mut active_ticks = 0usize;
    let (last_kind, last_why) = loop {
        let _ = rt.core_mut().take_commit_kind();
        let _ = rt.core_mut().take_commit_why();
        let animating = rt.frame(DT);
        let kind = rt.core_mut().take_commit_kind();
        let why = rt.core_mut().take_commit_why();
        if animating {
            active_ticks += 1;
            assert!(active_ticks < 60, "smooth glide did not settle");
            assert_eq!(rt.state.band.get(), 0, "still below band boundary on tick {active_ticks}");
            assert_eq!(rt.state.swaps.get(), 0);
        } else {
            break (kind, why);
        }
    };
    assert!(active_ticks >= 2, "glide must span multiple frames (got {active_ticks})");
    assert!(!rt.core().animating);
    assert_eq!(rt.state.band.get(), 1, "new band must commit on the final settling tick");
    assert_eq!(rt.state.swaps.get(), 1);
    assert!(has_key(&rt, "band-1") && !has_key(&rt, "band-0"));
    assert!(
        has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR),
        "painted instances must show band-1 fill immediately without band-0",
    );
    assert!(!rt.core_mut().layout_reads_moved(), "crossed layout read must not stay stranded");
    assert_eq!(last_kind, Some("unprompted"), "post-motion band swap must be unprompted");
    assert_ne!(last_why & CommitWhy::READ, 0, "commit why must record CommitWhy::READ");
    assert!(!rt.core().scene.store().running(), "band swap must not start enter/layout tracks");
    assert!(rt.core().scene.exiting().is_empty(), "band swap must not start exit animations");

    // An unrelated user click on the very next frame must not see a pending band swap.
    let _ = rt.core_mut().take_commit_why();
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_up(250.0, 20.0);
    rt.frame(DT);
    let click_why = rt.core_mut().take_commit_why();
    assert_eq!(rt.state.clicks, 1);
    assert_ne!(click_why & CommitWhy::INPUT, 0);
    assert_eq!(click_why & CommitWhy::READ, 0, "subsequent input must not trigger a stale swap");
    assert_eq!(rt.state.band.get(), 1);
    assert_eq!(rt.state.swaps.get(), 1);
}

#[test]
fn smooth_scroll_crossing_band_on_final_tick_commits_immediately_unprompted() {
    run_final_tick_band_cross(true, false);
}

#[test]
fn smooth_scroll_crossing_band_commits_unprompted_without_motion_needs_cause_and_horizontally() {
    run_final_tick_band_cross(false, false);
    run_final_tick_band_cross(true, true);
}

#[test]
fn smooth_scroll_within_band_triggers_no_extra_commits() {
    let mut rt =
        Runtime::new(BandState::new(false), band_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.frame(0.0);
    settle(&mut rt);

    let commits0 = rt.stats.commits;
    let views0 = rt.state.views.get();
    rt.update_if(|_, tx| {
        tx.animated();
        tx.scroll_to_with("scroll", 0.0, 120.0, Spring::new(0.18, 0.0));
        false
    });
    let mut ticks = 0usize;
    while rt.frame(DT) {
        ticks += 1;
        assert!(ticks < 60, "intra-band glide did not settle");
    }
    assert!(ticks >= 2);
    assert_eq!(rt.state.band.get(), 0);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_1_COLOR));
    assert_eq!(rt.stats.commits, commits0, "staying within one band must commit nothing extra");
    assert_eq!(rt.state.views.get(), views0, "staying within one band must not re-run view");
    assert!(!rt.frame(DT) && !rt.core().animating);
    assert_eq!(rt.stats.commits, commits0);
}

#[test]
fn instant_scroll_request_crossing_band_commits_on_same_frame() {
    let mut rt =
        Runtime::new(BandState::new(false), band_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.core_mut().frame.enable_trace_channels(true);
    rt.frame(0.0);
    settle(&mut rt);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_1_COLOR));

    let _ = rt.core_mut().take_commit_kind();
    rt.update_if(|_, tx| {
        tx.scroll_to_y("scroll", 200.0);
        false
    });
    let animating = rt.frame(DT);
    assert!(!animating && !rt.core().animating);
    assert_eq!(rt.state.band.get(), 1, "instant jump must commit on the same frame");
    assert_eq!(rt.state.swaps.get(), 1);
    assert!(has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());
    assert_eq!(rt.core_mut().take_commit_kind(), Some("unprompted"));
    assert!(!rt.core().scene.store().running());
    assert!(rt.core().scene.exiting().is_empty());
}

#[test]
fn instant_scroll_to_bottom_crossing_band_commits_on_same_frame() {
    let mut rt =
        Runtime::new(BandState::new(false), band_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.core_mut().frame.enable_trace_channels(true);
    rt.frame(0.0);
    settle(&mut rt);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_2_COLOR));

    let _ = rt.core_mut().take_commit_kind();
    rt.update_if(|_, tx| {
        tx.scroll_to_bottom_instant("scroll");
        false
    });
    let animating = rt.frame(DT);
    assert!(!animating && !rt.core().animating);
    assert_eq!(rt.state.band.get(), 3, "scroll_to_bottom_instant must commit band 3 same frame");
    assert!(has_rect_fill(&rt, BAND_2_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());
    assert_eq!(rt.core_mut().take_commit_kind(), Some("unprompted"));
    assert!(!rt.core().scene.store().running());
    assert!(rt.core().scene.exiting().is_empty());
}

#[test]
fn tracked_on_scroll_offset_does_not_animate_enter_in_instant_band_swap() {
    let mut state = BandState::new(false);
    let tracked = Rc::new(RefCell::new(Tracked::new(0.0_f32)));
    state.tracked_y = Some(Rc::clone(&tracked));
    let mut rt = Runtime::new(state, band_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.core_mut().enable_view_reads();
    rt.frame(0.0);
    settle(&mut rt);

    rt.update_if(|_, tx| {
        tx.scroll_to_y("scroll", 200.0);
        false
    });
    let animating = rt.frame(DT);
    assert!(!animating && !rt.core().animating);
    assert_eq!(rt.state.band.get(), 1);
    assert!((**tracked.borrow() - 200.0).abs() < 0.5);
    assert!(has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));
    assert!(
        !rt.core().scene.store().running(),
        "tracked on_scroll_offset must not run enter_in_instant on the swapped band badge",
    );
    assert!(rt.core().scene.exiting().is_empty());
    assert!(!rt.core_mut().layout_reads_moved());
}

#[test]
fn post_recommit_shrink_clamp_crossing_second_band_schedules_followup_frame() {
    const STEP: f32 = 100.0;
    struct ShrinkState {
        band: Cell<usize>,
        views: Cell<usize>,
    }
    fn shrink_view(s: &ShrinkState, cx: &mut Cx<ShrinkState>) -> El {
        s.views.set(s.views.get() + 1);
        let band = cx
            .window_layout_with("content", |r| ((-r[1]).max(0.0) / STEP).floor() as usize)
            .unwrap_or(0);
        s.band.set(band);
        // Entering band 2 (>= 200 pt) shrinks max scroll from 800 pt to 50 pt (band 0).
        let content_h = if band >= 2 { 250.0 } else { 1000.0 };
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("scroll")
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("content").w_full().h(content_h)),
            )
            .child(el().key(format!("band-{band}")).size(100.0, 20.0).fill(badge_color(band)))
    }

    let mut rt = Runtime::new(
        ShrinkState { band: Cell::new(0), views: Cell::new(0) },
        shrink_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().enable_motion_needs_cause();
    rt.frame(0.0);
    settle(&mut rt);

    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 194.0);
        false
    });
    settle(&mut rt);
    assert_eq!(rt.state.band.get(), 1);
    assert!(has_rect_fill(&rt, BAND_1_COLOR));

    rt.update_if(|_, tx| {
        tx.animated();
        tx.scroll_to_with("scroll", 0.0, 200.0, Spring::new(0.18, 0.0));
        false
    });
    let mut crossed_animating = None;
    for _ in 0..60 {
        let commits_before = rt.stats.commits;
        let animating = rt.frame(DT);
        if rt.state.band.get() == 2 {
            assert_eq!(
                rt.stats.commits - commits_before,
                1,
                "post-motion re-commit must remain bounded to 1 on the shrink-clamp frame",
            );
            crossed_animating = Some(animating);
            break;
        }
        assert!(animating, "glide stopped before reaching band 2");
    }
    assert_eq!(
        crossed_animating,
        Some(true),
        "post-commit shrink clamp crossing back to band 0 must request a follow-up frame",
    );
    assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 50.0).abs() < 0.5);

    let animating_next = rt.frame(DT);
    assert!(!animating_next && !rt.core().animating);
    assert_eq!(rt.state.band.get(), 0, "follow-up frame must commit clamped band 0");
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_2_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());
}

#[test]
fn timer_substeps_sharing_outer_frame_recommit_at_most_once() {
    struct SubState {
        polls: usize,
        band: Cell<usize>,
    }
    fn poll(s: &mut SubState, _now: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        if s.polls == 1 {
            tx.wake_after(Duration::from_millis(40));
        }
        false
    }
    fn view(s: &SubState, cx: &mut Cx<SubState>) -> El {
        let band = cx
            .window_layout_with("content", |r| ((-r[1]).max(0.0) / 20.0).floor() as usize)
            .unwrap_or(0);
        s.band.set(band);
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("content").w_full().h(1000.0))
    }

    let mut rt = Runtime::new(
        SubState { polls: 0, band: Cell::new(0) },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    // Frame 0 runs poll #1 and schedules the 40 ms timer wake so the next 80 ms coarse frame
    // executes two `frame_step` substeps (at 40 ms and 80 ms) sharing one outer frame ID.
    rt.frame(0.0);
    assert_eq!(rt.state.polls, 1);

    rt.update_if(|_, tx| {
        tx.animated();
        tx.scroll_to_with("scroll", 0.0, 200.0, Spring::new(0.25, 0.0));
        false
    });
    let commits0 = rt.stats.commits;
    let animating = rt.frame(0.08);
    let fid = rt.core().frame.last_outer_frame_id();
    assert_eq!(rt.state.polls, 3, "coarse frame must execute two timer substeps after frame 0");
    assert_eq!(rt.core().commit.layout_seen.scroll_read_recommitted_frame, Some(fid));
    assert_eq!(
        rt.stats.commits - commits0,
        1,
        "two frame_step substeps sharing one outer frame must recommit at most once",
    );
    assert_eq!(rt.state.band.get(), 2, "only the first substep's band swap commits this outer frame");
    assert!(animating);

    // Subsequent outer frames pick up the remaining band swaps and settle cleanly at band 10.
    for _ in 0..60 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert_eq!(rt.state.band.get(), 10);
    assert!(!rt.core_mut().layout_reads_moved());
}

#[test]
fn pathological_layout_read_is_bounded_to_one_post_motion_recommit_per_frame() {
    struct Noisy {
        proj: Rc<Cell<u64>>,
    }
    fn noisy_view(s: &Noisy, cx: &mut Cx<Noisy>) -> El {
        let proj = Rc::clone(&s.proj);
        let _ = cx.window_layout_with("content", move |_| {
            let n = proj.get();
            proj.set(n + 1);
            n
        });
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("content").w_full().h(800.0))
    }

    let mut rt = Runtime::new(
        Noisy { proj: Rc::new(Cell::new(0)) },
        noisy_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    rt.update_if(|_, tx| {
        tx.animated();
        tx.scroll_to_with("scroll", 0.0, 200.0, Spring::new(0.18, 0.0));
        false
    });
    let mut saw_recommit = false;
    let mut ticks = 0usize;
    loop {
        let before = rt.stats.commits;
        let animating = rt.frame(DT);
        let delta = rt.stats.commits - before;
        let fid = rt.core().frame.last_outer_frame_id();
        assert!(delta <= 2, "tick {ticks}: at most 1 pre-motion + 1 post-motion commit, got {delta}");
        saw_recommit |= rt.core().commit.layout_seen.scroll_read_recommitted_frame == Some(fid);
        if !animating {
            break;
        }
        ticks += 1;
        assert!(ticks < 60, "glide with pathological reader did not settle");
    }
    assert!(saw_recommit, "expected post-motion outer-frame guard to activate during scroll");

    let mut quiet_streak = 0usize;
    for _ in 0..32 {
        let before = rt.stats.commits;
        rt.frame(DT);
        if rt.stats.commits == before {
            quiet_streak += 1;
            if quiet_streak >= 3 {
                break;
            }
        } else {
            quiet_streak = 0;
        }
    }
    assert!(quiet_streak >= 3, "pathological reader kept committing after scroll stopped");
    assert!(!rt.core().layout_feedback_open());
    let fid = rt.core().frame.last_outer_frame_id();
    assert_ne!(rt.core().commit.layout_seen.scroll_read_recommitted_frame, Some(fid));
}

#[cfg(feature = "retained-paint")]
#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn pose_only_wheel_ease_crossing_band_rejects_and_commits_on_full_frame() {
    use crate::WheelEvent;
    use crate::present::{
        PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
    };

    const BG: Color = Color { r: 0.07, g: 0.09, b: 0.12, a: 1.0 };
    const CARD: Color = Color { r: 0.20, g: 0.25, b: 0.32, a: 1.0 };

    struct PoseBand {
        band: Cell<usize>,
    }
    fn pose_view(s: &PoseBand, cx: &mut Cx<PoseBand>) -> El {
        let band = cx
            .window_layout_with("content", |r| ((-r[1]).max(0.0) / BAND_STEP).floor() as usize)
            .unwrap_or(0);
        s.band.set(band);
        let spec = RetainedLayerSpec::new(RetainedLayerId(41)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 800.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("scroll")
                    .absolute(0.0, 0.0)
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("content").w_full().h(800.0).fill(CARD))
                    .retained_layer(spec),
            )
            .child(
                el().key(format!("band-{band}"))
                    .absolute(210.0, 10.0)
                    .size(70.0, 20.0)
                    .fill(badge_color(band))
                    .transition(Transition::opacity())
                    .enter_in_instant(),
            )
    }

    let mut rt =
        Runtime::new(PoseBand { band: Cell::new(0) }, pose_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.frame(0.0);
    settle(&mut rt);

    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 160.0);
        false
    });
    settle(&mut rt);
    assert_eq!(rt.state.band.get(), 0);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_1_COLOR));

    let _ = rt.present_arm_pose_headless([300, 200]).expect("initial PoseOnly arm must succeed");

    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 80.0).precise(false).notch(true));
    assert!(rt.core().retained_present_animating());

    let mut rejected = None;
    for _ in 0..90 {
        if !rt.core().retained_present_animating() {
            break;
        }
        match rt.present_step_pose_headless([300, 200]) {
            Ok(_) => {
                assert_eq!(rt.state.band.get(), 0);
                assert!(rt.scroll_offset_f64("scroll").expect("offset").1 < f64::from(BAND_STEP));
            }
            Err(reason) => {
                rejected = Some(reason);
                break;
            }
        }
    }
    assert_eq!(
        rejected,
        Some(PoseRejectReason::OutsidePaintedCoverage),
        "PoseOnly must reject when WheelEase crosses a window_layout_with band boundary",
    );
    assert!(rt.scroll_offset_f64("scroll").expect("offset").1 < f64::from(BAND_STEP));
    assert!(
        !rt.core_mut().layout_reads_moved(),
        "rolled-back PoseOnly rejection must leave layout_seen unmutated for full fallback",
    );

    // Fallback full frames finish the WheelEase and commit + paint band 1 unprompted.
    for _ in 0..90 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert_eq!(rt.state.band.get(), 1);
    assert!(has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());
    assert!(!rt.core().scene.store().running());
    assert!(rt.core().scene.exiting().is_empty());
}

#[test]
fn synchronized_horizontal_scroll_offsets_do_not_hash_collide() {
    use rune_motion::NodeId;

    // 1. Direct regression for the exact XOR/mix collision (IDs 2 and 4 both moving 184 -> 186),
    //    plus verifying `layout_seen` releases its offset buffer when empty.
    fn empty_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
    }
    let mut empty_rt = Runtime::new((), empty_view, (100.0, 100.0), Env::new(true, 1.0));
    empty_rt.frame(0.0);
    assert!(!empty_rt.core().commit.layout_seen.has_scroll_offsets);
    assert_eq!(empty_rt.core().commit.layout_seen.last_scroll_offsets.capacity(), 0);

    // 2. Real dual horizontal scrollports both moving 184 -> 186 simultaneously.
    struct DualH {
        band: Cell<usize>,
        read_layout: bool,
    }
    fn dual_view(s: &DualH, cx: &mut Cx<DualH>) -> El {
        let band = if s.read_layout {
            cx.window_layout_with("c1", |r| ((-r[0]).max(0.0) / BAND_STEP).floor() as usize)
                .unwrap_or(0)
        } else {
            0
        };
        s.band.set(band);
        let mk = |sk: &'static str, ck: &'static str| {
            col()
                .key(sk)
                .size(200.0, 80.0)
                .items_start()
                .scroll_x()
                .child(el().key(ck).size(800.0, 80.0))
        };
        col()
            .key("root")
            .size(300.0, 200.0)
            .child(mk("h1", "c1"))
            .child(mk("h2", "c2"))
            .child(el().key(format!("band-{band}")).size(100.0, 20.0).fill(badge_color(band)))
    }
    let mut rt = Runtime::new(
        DualH { band: Cell::new(0), read_layout: true },
        dual_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    // Direct exact-ID (2, 4) collision check on the snapshot helper.
    {
        let core = rt.core_mut();
        let saved = std::mem::take(&mut core.scroll.scrolls);
        let mut s2 = crate::runtime::ScrollState::default();
        let mut s4 = crate::runtime::ScrollState::default();
        s2.x.offset = 184.0;
        s4.x.offset = 184.0;
        core.scroll.scrolls.insert(NodeId(2), s2);
        core.scroll.scrolls.insert(NodeId(4), s4);
        core.record_scroll_offsets();
        assert!(!core.scroll_offset_changed_for_reads());
        core.scroll.scrolls.get_mut(&NodeId(2)).unwrap().x.offset = 186.0;
        core.scroll.scrolls.get_mut(&NodeId(4)).unwrap().x.offset = 186.0;
        assert!(
            core.scroll_offset_changed_for_reads(),
            "exact snapshot must detect synchronized IDs 2 and 4 moving 184 -> 186 without collision",
        );
        core.scroll.scrolls = saved;
        core.record_scroll_offsets();
    }

    rt.update_if(|_, tx| {
        tx.scroll_to_x("h1", 184.0);
        tx.scroll_to_x("h2", 184.0);
        false
    });
    settle(&mut rt);
    assert_eq!(rt.state.band.get(), 0);
    assert!(has_rect_fill(&rt, BAND_0_COLOR));

    rt.update_if(|_, tx| {
        tx.scroll_to_x("h1", 186.0);
        tx.scroll_to_x("h2", 186.0);
        false
    });
    let animating = rt.frame(DT);
    assert!(!animating);
    assert_eq!(rt.state.band.get(), 1, "synchronized 184 -> 186 horizontal jump must commit same frame");
    assert!(has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());

    // Dropping all layout reads clears and frees the snapshot buffer.
    rt.update(|s, tx| {
        s.read_layout = false;
        tx.instant();
    });
    rt.frame(DT);
    assert!(rt.core().commit.layout_seen.is_empty());
    assert!(!rt.core().commit.layout_seen.has_scroll_offsets);
    assert_eq!(rt.core().commit.layout_seen.last_scroll_offsets.capacity(), 0);
}

fn run_shrink_clamp_with_click(stages: u8) {
    const STEP: f32 = 100.0;
    struct S { band: Cell<usize>, triggered: Cell<bool>, clicks: usize, stages: u8 }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let band = cx
            .window_layout_with("content", |r| ((-r[1]).max(0.0) / STEP).floor() as usize)
            .unwrap_or(0);
        s.band.set(band);
        // 1: 2->0. 2: 3->1->0. 5: 5->4->3->2->1->0 (exhausts MAX_CLAMP_FLUSH = 3 on frame K+1).
        let trigger = match s.stages { 1 => 2, 2 => 3, _ => 5 };
        if band >= trigger { s.triggered.set(true); }
        let content_h = if !s.triggered.get() {
            1000.0
        } else {
            match (s.stages, band) {
                (1, b) if b >= 2 => 250.0,
                (2, b) if b >= 3 => 350.0,
                (2, 1) => 250.0,
                (5, b) if b >= 1 => 150.0 + (b.min(5) as f32) * STEP,
                _ => 1000.0,
            }
        };
        let btn = el().key("btn").size(100.0, 40.0).fill(NEUTRAL_COLOR).on_press(|st: &mut S| st.clicks += 1);
        let badge = el()
            .key(format!("band-{band}"))
            .size(100.0, 20.0)
            .fill(badge_color(band))
            .transition(Transition::opacity())
            .enter_in_instant();
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(col().key("scroll").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(el().key("content").w_full().h(content_h)))
            .child(col().size(100.0, 200.0).child(btn).child(badge))
    }

    let (start, target, init_band, trigger_band) = match stages {
        1 => (194.0, 200.0, 1, 2),
        2 => (294.0, 300.0, 2, 3),
        _ => (494.0, 500.0, 4, 5),
    };
    let mut rt = Runtime::new(S { band: Cell::new(0), triggered: Cell::new(false), clicks: 0, stages }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt.update_if(move |_, tx| { tx.scroll_to_instant("scroll", 0.0, start); false });
    settle(&mut rt);
    assert_eq!(rt.state.band.get(), init_band);

    rt.update_if(move |_, tx| { tx.animated(); tx.scroll_to_with("scroll", 0.0, target, Spring::new(0.18, 0.0)); false });
    for _ in 0..60 {
        let animating = rt.frame(DT);
        if rt.state.band.get() == trigger_band {
            assert!(animating && rt.core().commit.layout_seen.pending_unprompted_scroll_read);
            break;
        }
    }
    assert_eq!(rt.state.band.get(), trigger_band);

    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_up(250.0, 20.0);
    let anim_k1 = rt.frame(DT);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.core().scene.store().running(), "click frame must not animate enter_in_instant");
    assert!(rt.core().scene.exiting().is_empty());
    if stages == 5 {
        // Flush ran 3 stages (4, 3, 2); click frame committed band 1 unprompted and deferred band 0.
        assert!(anim_k1 && rt.state.band.get() == 1 && rt.core().commit.layout_seen.pending_unprompted_scroll_read);
        assert!(!rt.frame(DT) && !rt.core().animating);
        assert!(!rt.core().scene.store().running() && rt.core().scene.exiting().is_empty());
    } else {
        assert!(!anim_k1 && !rt.core().animating);
    }
    assert_eq!(rt.state.band.get(), 0);
    assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 50.0).abs() < 0.5);
    assert!(!rt.core().commit.layout_seen.pending_unprompted_scroll_read);
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_2_COLOR));
    assert!(!rt.core_mut().layout_reads_moved());
}

#[test]
fn deferred_shrink_clamp_followup_with_coincident_click_commits_unprompted() {
    run_shrink_clamp_with_click(1);
}

#[test]
fn cascading_shrink_clamp_followup_with_coincident_click_commits_unprompted() {
    run_shrink_clamp_with_click(2);
}

#[test]
fn exhausting_shrink_clamp_flush_with_coincident_click_stays_unprompted() {
    run_shrink_clamp_with_click(5);
}

#[cfg(feature = "retained-paint")]
#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn pose_only_direct_wheel_reject_commits_unprompted_without_cause_and_with_click() {
    use crate::{GesturePhase, WheelEvent};
    use crate::present::{
        PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
    };

    const BG: Color = Color { r: 0.07, g: 0.09, b: 0.12, a: 1.0 };
    const CARD: Color = Color { r: 0.20, g: 0.25, b: 0.32, a: 1.0 };

    struct DirectPose {
        band: Cell<usize>,
        clicks: usize,
    }
    fn view(s: &DirectPose, cx: &mut Cx<DirectPose>) -> El {
        let band = cx
            .window_layout_with("content", |r| ((-r[1]).max(0.0) / BAND_STEP).floor() as usize)
            .unwrap_or(0);
        s.band.set(band);
        let spec = RetainedLayerSpec::new(RetainedLayerId(42)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 800.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("scroll")
                    .absolute(0.0, 0.0)
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("content").w_full().h(800.0).fill(CARD))
                    .retained_layer(spec),
            )
            .child(
                el().key(format!("band-{band}"))
                    .absolute(210.0, 10.0)
                    .size(70.0, 20.0)
                    .fill(badge_color(band))
                    .transition(Transition::opacity())
                    .enter_in_instant(),
            )
            .child(
                el().key("btn")
                    .absolute(210.0, 50.0)
                    .size(70.0, 30.0)
                    .fill(NEUTRAL_COLOR)
                    .on_press(|st: &mut DirectPose| st.clicks += 1),
            )
    }

    // Intentionally leave `motion_needs_cause == false`.
    let mut rt = Runtime::new(
        DirectPose { band: Cell::new(0), clicks: 0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().frame.enable_trace_channels(true);
    rt.frame(0.0);
    settle(&mut rt);

    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 180.0);
        false
    });
    settle(&mut rt);
    let _ = rt.present_arm_pose_headless([300, 200]).expect("arm at 180");

    // 1. Direct precise wheel crossing 180 -> 190 rejected by PoseOnly (no wheel_step rollback).
    rt.wheel_event(
        WheelEvent::new(0.0, -10.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    assert_eq!(
        rt.present_step_pose_headless([300, 200]).err(),
        Some(PoseRejectReason::OutsidePaintedCoverage),
    );
    assert!(rt.core().commit.layout_seen.pending_unprompted_scroll_read);
    let _ = rt.core_mut().take_commit_kind();
    let animating = rt.frame(DT);
    assert!(!animating);
    assert_eq!(rt.state.band.get(), 1);
    assert_eq!(rt.core_mut().take_commit_kind(), Some("unprompted"));
    assert!(!rt.core().scene.store().running(), "must snap unprompted even without motion_needs_cause");
    assert!(rt.core().scene.exiting().is_empty());
    assert!(has_rect_fill(&rt, BAND_1_COLOR) && !has_rect_fill(&rt, BAND_0_COLOR));

    // 2. Re-arm at 190, reject 190 -> 180 with a coincident click on the fallback frame.
    settle(&mut rt);
    let _ = rt.present_arm_pose_headless([300, 200]).expect("re-arm at 190");
    rt.wheel_event(
        WheelEvent::new(0.0, 10.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    assert_eq!(
        rt.present_step_pose_headless([300, 200]).err(),
        Some(PoseRejectReason::OutsidePaintedCoverage),
    );
    assert!(rt.core().commit.layout_seen.pending_unprompted_scroll_read);
    rt.pointer_move(245.0, 65.0);
    rt.pointer_down(245.0, 65.0);
    rt.pointer_up(245.0, 65.0);
    let animating = rt.frame(DT);
    assert!(!animating);
    assert_eq!(rt.state.band.get(), 0);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.core().commit.layout_seen.pending_unprompted_scroll_read);
    assert!(!rt.core().scene.store().running(), "coincident click must not animate deferred band swap");
    assert!(rt.core().scene.exiting().is_empty());
    assert!(has_rect_fill(&rt, BAND_0_COLOR) && !has_rect_fill(&rt, BAND_1_COLOR));
}