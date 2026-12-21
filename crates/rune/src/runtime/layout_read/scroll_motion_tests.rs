//! Regression tests ensuring post-commit scroll motion (including final settling ticks and
//! instant `finish_scroll_requests` jumps) re-commits crossed `window_layout_with` thresholds
//! on the same frame as an unprompted commit, stays zero-commit inside a band, and cannot loop.

use std::cell::Cell;
use std::rc::Rc;

use crate::runtime::CommitWhy;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, Spring, Transition, col, el, row};

const BAND_STEP: f32 = 186.0;
const DT: f64 = 1.0 / 60.0;

struct BandState {
    band: Cell<usize>,
    prev_band: Cell<Option<usize>>,
    swaps: Cell<usize>,
    views: Cell<usize>,
    clicks: usize,
    horizontal: bool,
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
        }
    }
}

fn band_view(s: &BandState, cx: &mut Cx<BandState>) -> El {
    s.views.set(s.views.get() + 1);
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

    let scroller = if s.horizontal {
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

    let badge = el()
        .key(format!("band-{band}"))
        .size(100.0, 20.0)
        .fill(Color::WHITE)
        .transition(Transition::opacity())
        .enter_in_instant();

    let btn = el()
        .key("btn")
        .size(100.0, 40.0)
        .fill(Color::WHITE)
        .on_press(|st: &mut BandState| st.clicks += 1);

    row()
        .key("root")
        .size(300.0, 200.0)
        .child(scroller)
        .child(col().size(100.0, 200.0).child(btn).child(badge))
}

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..8 {
        rt.frame(DT);
    }
}

fn run_final_tick_band_cross(motion_needs_cause: bool, horizontal: bool) {
    let mut rt = Runtime::new(BandState::new(horizontal), band_view, (300.0, 200.0), Env::new(true, 1.0));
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
            assert_eq!(rt.state.band.get(), 0, "must still be below band boundary on tick {active_ticks}");
            assert_eq!(rt.state.swaps.get(), 0);
        } else {
            break (kind, why);
        }
    };
    assert!(active_ticks >= 2, "glide must span multiple frames before settling (got {active_ticks})");
    assert!(!rt.core().animating);
    assert_eq!(rt.state.band.get(), 1, "new band must commit on the final settling tick");
    assert_eq!(rt.state.swaps.get(), 1);
    assert!(has_key(&rt, "band-1") && !has_key(&rt, "band-0"));
    assert!(!rt.core_mut().layout_reads_moved(), "crossed layout read must not stay stranded");
    assert_eq!(last_kind, Some("unprompted"), "post-motion band swap must be unprompted");
    assert_ne!(last_why & CommitWhy::READ, 0, "commit why must record CommitWhy::READ");
    assert!(!rt.core().scene.store().running(), "band swap must not start enter/layout tracks");
    assert!(rt.core().scene.exiting().is_empty(), "band swap must not start exit presence animations");

    // An unrelated user click on the very next frame must not see a pending band swap.
    let _ = rt.core_mut().take_commit_why();
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_up(250.0, 20.0);
    rt.frame(DT);
    let click_why = rt.core_mut().take_commit_why();
    assert_eq!(rt.state.clicks, 1);
    assert_ne!(click_why & CommitWhy::INPUT, 0);
    assert_eq!(click_why & CommitWhy::READ, 0, "subsequent input must not trigger a stale band swap");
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
    let mut rt = Runtime::new(BandState::new(false), band_view, (300.0, 200.0), Env::new(true, 1.0));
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
    assert_eq!(rt.stats.commits, commits0, "staying within one band must commit nothing extra");
    assert_eq!(rt.state.views.get(), views0, "staying within one band must not re-run view");
    assert!(!rt.frame(DT) && !rt.core().animating);
    assert_eq!(rt.stats.commits, commits0);
}

#[test]
fn instant_scroll_request_crossing_band_commits_on_same_frame() {
    let mut rt = Runtime::new(BandState::new(false), band_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt.core_mut().frame.enable_trace_channels(true);
    rt.frame(0.0);
    settle(&mut rt);

    let _ = rt.core_mut().take_commit_kind();
    rt.update_if(|_, tx| {
        tx.scroll_to_y("scroll", 200.0);
        false
    });
    let animating = rt.frame(DT);
    assert!(!animating && !rt.core().animating);
    assert_eq!(rt.state.band.get(), 1, "instant jump from finish_scroll_requests must commit same frame");
    assert_eq!(rt.state.swaps.get(), 1);
    assert!(!rt.core_mut().layout_reads_moved());
    assert_eq!(rt.core_mut().take_commit_kind(), Some("unprompted"));
    assert!(!rt.core().scene.store().running());
    assert!(rt.core().scene.exiting().is_empty());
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

    let mut rt = Runtime::new(Noisy { proj: Rc::new(Cell::new(0)) }, noisy_view, (300.0, 200.0), Env::new(true, 1.0));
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
        assert!(delta <= 2, "tick {ticks}: at most 1 pre-motion + 1 post-motion commit, got {delta}");
        saw_recommit |= rt.core().commit.layout_seen.scroll_read_recommitted;
        if !animating {
            break;
        }
        ticks += 1;
        assert!(ticks < 60, "glide with pathological reader did not settle");
    }
    assert!(saw_recommit, "expected post-motion re-commit guard to activate during scroll");

    // Once scrolling stops, feedback stops within the echo budget and no further commits run.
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
    assert!(!rt.core().commit.layout_seen.scroll_read_recommitted);
}
