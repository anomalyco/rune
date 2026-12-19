//! Headless `Runtime` unit tests for [`Tx::forward_wheel_to`] and [`Tx::release_wheel_owner`].
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;
use crate::{Env, GesturePhase, ScrollPos, ScrollSource, ScrollSpec, WheelEvent, col, el, row};

const DT: f64 = 1.0 / 60.0;

fn offset_y<S>(rt: &Runtime<S>, path: &str) -> f64 {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path == path)
        .unwrap_or_else(|| panic!("missing scroll node {path}"))
        .id;
    rt.scroll.scrolls[&id].offset
}

fn offset_x<S>(rt: &Runtime<S>, path: &str) -> f64 {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.path == path)
        .unwrap_or_else(|| panic!("missing scroll node {path}"))
        .id;
    rt.scroll.scrolls[&id].x.offset
}

fn settle_frames<S>(rt: &mut Runtime<S>, max: usize) {
    for _ in 0..max {
        if !rt.frame(DT) {
            break;
        }
    }
}

#[derive(Default)]
struct ForwardState {
    forward: bool,
    target: &'static str,
    return_true: bool,
    live_only: bool,
    transcript_height: f32,
    show_transcript: bool,
    rail_calls: usize,
    outer_calls: usize,
    builds: Rc<Cell<usize>>,
    sources: Rc<RefCell<Vec<ScrollSource>>>,
}

impl ForwardState {
    fn new(transcript_height: f32) -> Self {
        Self {
            forward: true,
            target: "area/transcript",
            return_true: false,
            live_only: false,
            transcript_height,
            show_transcript: true,
            rail_calls: 0,
            outer_calls: 0,
            builds: Rc::new(Cell::new(0)),
            sources: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

fn forward_view(s: &ForwardState, _: &mut crate::Cx<ForwardState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let sources = s.sources.clone();
    let mut area = row().key("area").size(300.0, 200.0).child(
        col()
            .key("rail_list")
            .size(60.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().key("rail")
                    .w_full()
                    .h(1000.0)
                    .on_wheel(|st: &mut ForwardState, _, tx| {
                        st.rail_calls += 1;
                        if st.forward {
                            tx.forward_wheel_to(st.target);
                            if st.live_only {
                                tx.live_only();
                            }
                            return st.return_true;
                        }
                        true
                    }),
            ),
    );
    if s.show_transcript {
        area = area.child(
            col()
                .key("transcript")
                .size(240.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |pos: ScrollPos| {
                    sources.borrow_mut().push(pos.source);
                })
                .child(el().w_full().h(s.transcript_height)),
        );
    }
    el().key("root")
        .w_full()
        .h_full()
        .on_wheel(|st: &mut ForwardState, _, _| {
            st.outer_calls += 1;
            false
        })
        .child(
            col()
                .key("page")
                .size(300.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().key("body").w_full().h(1000.0).child(area)),
        )
}

#[test]
fn forward_wheel_to_scrolls_sibling_viewport_with_notch_glide_and_chaining() {
    // 1. Notched unphased mouse wheel glides smoothly on `transcript` without rebuilding view.
    let mut rt = Runtime::new(ForwardState::new(1000.0), forward_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    let builds_before = rt.state.builds.get();
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(30.0, 100.0).notch(true));
    assert!(rt.frame(DT), "first frame after forwarded whole notch starts glide");
    let first = offset_y(&rt, "root/page/body/area/transcript");
    assert!(first > 0.0 && first < 60.0, "default Chromium curve moves on frame 0: {first}");
    let animating = rt.frame(DT);
    assert!(animating, "forwarded whole notch must ease when wheel_glide is enabled");
    let mid = offset_y(&rt, "root/page/body/area/transcript");
    assert!(mid > first && mid < 60.0, "expected mid-glide offset in ({first}, 60), got {mid}");
    assert_eq!(rt.state.builds.get(), builds_before, "returning false skips view rebuild");
    assert_eq!(rt.state.outer_calls, 0, "forwarding must not bubble to outer on_wheel");
    settle_frames(&mut rt, 120);
    assert!((offset_y(&rt, "root/page/body/area/transcript") - 60.0).abs() < 1e-2);
    assert_eq!(offset_y(&rt, "root/page"), 0.0);
    assert_eq!(offset_y(&rt, "root/page/body/area/rail_list"), 0.0);

    // 2. When the forwarded viewport fits (no room), native scroll chaining rolls up to `page`.
    let mut short = Runtime::new(ForwardState::new(100.0), forward_view, (300.0, 200.0), Env::default());
    short.set_wheel_glide(false);
    short.frame(0.0);
    short.wheel_event(WheelEvent::new(0.0, -45.0).at(30.0, 100.0));
    short.frame(0.0);
    assert_eq!(offset_y(&short, "root/page/body/area/transcript"), 0.0);
    assert_eq!(offset_y(&short, "root/page"), 45.0, "should chain up from forwarded viewport");

    // 3. Follow-up unphased delta within WHEEL_IDLE skips `rail` even after moving past RUN_SLOP,
    //    and a new gesture after WHEEL_IDLE returns to `rail` (unchanged default consumption).
    let mut run = Runtime::new(ForwardState::new(1000.0), forward_view, (300.0, 200.0), Env::default());
    run.set_wheel_glide(false);
    run.frame(0.0);
    run.wheel_event(WheelEvent::new(0.0, -30.0).at(30.0, 40.0));
    run.frame(0.03);
    assert_eq!(run.state.rail_calls, 1);
    assert_eq!(offset_y(&run, "root/page/body/area/transcript"), 30.0);
    run.wheel_event(WheelEvent::new(0.0, -25.0).at(30.0, 140.0)); // > RUN_SLOP (10 pt), < WHEEL_IDLE (0.1 s)
    run.frame(0.0);
    assert_eq!(run.state.rail_calls, 1, "forwarded gesture owns subsequent delta");
    assert_eq!(offset_y(&run, "root/page/body/area/transcript"), 55.0);
    assert_eq!(offset_y(&run, "root/page/body/area/rail_list"), 0.0);

    run.frame(0.15); // > WHEEL_IDLE: starts a fresh gesture
    run.state.forward = false;
    run.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 140.0));
    run.frame(0.0);
    assert_eq!(run.state.rail_calls, 2, "new gesture reaches on_wheel again");
    assert_eq!(offset_y(&run, "root/page/body/area/transcript"), 55.0, "default true consumes");
}

#[test]
fn forward_wheel_to_nearest_scope_missing_key_noop_and_commit_semantics() {
    // 1. Two sibling panes keying their viewport identically (`area/list`): nearest scope wins.
    fn panes(_: &(), _: &mut crate::Cx<()>) -> El {
        let pane = |key: &str| {
            col().key(key.to_owned()).size(150.0, 200.0).child(
                row()
                    .key("area")
                    .w_full()
                    .h_full()
                    .child(
                        el().key("rail")
                            .size(30.0, 200.0)
                            .on_wheel_any(|_, tx| {
                                tx.forward_wheel_to("area/list");
                                false
                            }),
                    )
                    .child(
                        col()
                            .key("list")
                            .size(120.0, 200.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(el().w_full().h(1000.0)),
                    ),
            )
        };
        row().key("root").w_full().h_full().child(pane("left")).child(pane("right"))
    }
    let mut rt = Runtime::new((), panes, (300.0, 200.0), Env::default());
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt.wheel_event(WheelEvent::new(0.0, -35.0).at(165.0, 100.0));
    rt.frame(0.0);
    assert_eq!(offset_y(&rt, "root/right/area/list"), 35.0);
    assert_eq!(offset_y(&rt, "root/left/area/list"), 0.0);

    // 2. Missing target key is a quiet no-op: no scroll, no outer bubble, and no stuck WheelOwner.
    let mut missing = Runtime::new(ForwardState::new(1000.0), forward_view, (300.0, 200.0), Env::default());
    missing.set_wheel_glide(false);
    missing.state.target = "does-not-exist";
    missing.frame(0.0);
    missing.wheel_event(WheelEvent::new(0.0, -40.0).at(30.0, 100.0));
    missing.frame(0.02);
    assert_eq!(missing.state.rail_calls, 1);
    assert_eq!(missing.state.outer_calls, 0);
    assert_eq!(offset_y(&missing, "root/page/body/area/rail_list"), 0.0);
    assert_eq!(offset_y(&missing, "root/page/body/area/transcript"), 0.0);
    assert_eq!(offset_y(&missing, "root/page"), 0.0);
    // Next delta in same gesture still reaches `rail` rather than bypassing into `rail_list`.
    missing.state.target = "area/transcript";
    missing.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 100.0));
    missing.frame(0.0);
    assert_eq!(missing.state.rail_calls, 2);
    assert_eq!(offset_y(&missing, "root/page/body/area/transcript"), 20.0);

    // 3. Returning `true` commits state while still forwarding; `live_only` skips view rebuild.
    missing.frame(0.15);
    let builds_before = missing.state.builds.get();
    missing.state.return_true = true;
    missing.state.live_only = false;
    missing.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0));
    missing.frame(0.0);
    assert_eq!(offset_y(&missing, "root/page/body/area/transcript"), 30.0);
    assert_eq!(missing.state.builds.get(), builds_before + 1, "returning true commits view");

    missing.check_live_only(false);
    missing.frame(0.15);
    let builds_before_live = missing.state.builds.get();
    missing.state.live_only = true;
    missing.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0));
    missing.frame(0.0);
    assert_eq!(offset_y(&missing, "root/page/body/area/transcript"), 40.0);
    assert_eq!(missing.state.builds.get(), builds_before_live, "live_only skips view rebuild");
}

#[test]
fn forward_wheel_to_phased_trackpad_zero_began_os_momentum_and_unmount() {
    // 1. Forwarding on a zero-delta `Began` transfers `Moved`, `Ended`, and OS momentum.
    let mut rt = Runtime::new(ForwardState::new(1000.0), forward_view, (300.0, 200.0), Env::default());
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    assert_eq!(rt.state.rail_calls, 1);

    rt.wheel_event(WheelEvent::new(0.0, -25.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -15.0).at(260.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    assert_eq!(rt.state.rail_calls, 1, "Moved deltas must bypass rail after forward on Began(0,0)");
    assert_eq!(offset_y(&rt, "root/page/body/area/transcript"), 40.0);

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(260.0, 150.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(0.02); // <= MOMENTUM_GAP (0.05 s)
    rt.state.sources.borrow_mut().clear();
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(260.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, -12.0).at(260.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    assert_eq!(rt.state.rail_calls, 1, "momentum continues directly on forwarded viewport");
    assert_eq!(offset_y(&rt, "root/page/body/area/transcript"), 52.0);
    assert_eq!(rt.state.sources.borrow().last().copied(), Some(ScrollSource::Momentum));

    // 2. Mid-stream handoff: rail claims `Began`, forwards on `Moved`, then momentum follows.
    let mut mid = Runtime::new(ForwardState::new(1000.0), forward_view, (300.0, 200.0), Env::default());
    mid.set_trackpad_momentum(false);
    mid.state.forward = false;
    mid.frame(0.0);
    mid.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    mid.frame(DT);
    assert_eq!(mid.state.rail_calls, 1);
    assert_eq!(offset_y(&mid, "root/page/body/area/transcript"), 0.0);

    mid.state.forward = true;
    mid.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    mid.frame(DT);
    assert_eq!(mid.state.rail_calls, 2);
    assert_eq!(offset_y(&mid, "root/page/body/area/transcript"), 20.0);

    mid.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    mid.frame(DT);
    assert_eq!(mid.state.rail_calls, 2);
    assert_eq!(offset_y(&mid, "root/page/body/area/transcript"), 30.0);

    // 3. Target unmounts mid-gesture: follow-up deltas stop safely without scrolling `rail_list`.
    mid.update(|s, _| s.show_transcript = false);
    mid.frame(DT);
    mid.wheel_event(WheelEvent::new(0.0, -15.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    mid.frame(DT);
    assert_eq!(offset_y(&mid, "root/page/body/area/rail_list"), 0.0);
}

#[test]
fn forward_wheel_to_synthesized_trackpad_momentum_and_horizontal_axis() {
    let mut rt = Runtime::new(ForwardState::new(2000.0), forward_view, (300.0, 200.0), Env::default());
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    let at_lift = offset_y(&rt, "root/page/body/area/transcript");
    assert!(at_lift >= 59.0, "expected >= 59 pt at lift, got {at_lift}");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(30.0, 100.0).phase(GesturePhase::Ended).precise(true));
    for _ in 0..10 {
        rt.frame(DT);
    }
    let after_coast = offset_y(&rt, "root/page/body/area/transcript");
    assert!(after_coast > at_lift + 5.0, "expected synthesized coast past {at_lift}, got {after_coast}");
    assert_eq!(rt.state.rail_calls, 1);

    // Horizontal sibling `scroll_x` viewport.
    fn horiz(_: &(), _: &mut crate::Cx<()>) -> El {
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(el().key("rail").size(40.0, 200.0).on_wheel_any(|_, tx| {
                tx.forward_wheel_to("strip");
                false
            }))
            .child(col().key("strip").size(260.0, 200.0).scroll_x().child(el().size(900.0, 200.0)))
    }
    let mut hx = Runtime::new((), horiz, (300.0, 200.0), Env::default());
    hx.set_wheel_glide(false);
    hx.frame(0.0);
    hx.wheel_event(WheelEvent::new(-40.0, 0.0).at(20.0, 100.0));
    hx.frame(0.0);
    assert_eq!(offset_x(&hx, "root/strip"), 40.0);
}

#[test]
fn forward_wheel_to_edge_reversal_and_prior_vertical_run_switch() {
    // 1. At bottom edge with no scrollable ancestor, reversing mid-gesture still scrolls `transcript`.
    fn edge_view(_: &(), _: &mut crate::Cx<()>) -> El {
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("rail_list")
                    .size(60.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("rail").w_full().h(1000.0).on_wheel_any(|_, tx| {
                        tx.forward_wheel_to("transcript");
                        false
                    })),
            )
            .child(
                col()
                    .key("transcript")
                    .size(240.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(500.0)),
            )
    }
    let mut rt = Runtime::new((), edge_view, (300.0, 200.0), Env::default());
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_y("rail_list", 100.0);
        tx.scroll_to_y("transcript", 300.0);
    });
    rt.frame(0.0);
    assert_eq!(offset_y(&rt, "root/transcript"), 300.0);
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 20.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    assert_eq!(offset_y(&rt, "root/transcript"), 280.0, "reversal must scroll forwarded viewport");
    assert_eq!(offset_y(&rt, "root/rail_list"), 100.0, "must not leak onto viewport under cursor");

    // 2. Switching from a prior vertical run on `rail_list` (within RUN_IDLE and RUN_SLOP)
    //    and interrupting an active programmatic glide on `transcript`.
    #[derive(Default)]
    struct Switch { forward: bool }
    fn switch_view(_: &Switch, _: &mut crate::Cx<Switch>) -> El {
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("rail_list")
                    .size(60.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("rail").w_full().h(1000.0).on_wheel(|s: &mut Switch, _, tx| {
                        if s.forward {
                            tx.forward_wheel_to("transcript");
                        }
                        false
                    })),
            )
            .child(
                col()
                    .key("transcript")
                    .size(240.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1000.0)),
            )
    }
    let mut sw = Runtime::new(Switch::default(), switch_view, (300.0, 200.0), Env::default());
    sw.set_wheel_glide(false);
    sw.frame(0.0);
    sw.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0));
    sw.frame(0.0);
    assert_eq!(offset_y(&sw, "root/rail_list"), 10.0);

    sw.update(|s, tx| {
        s.forward = true;
        tx.scroll_to("transcript", 0.0, 500.0);
    });
    sw.frame(0.12); // > WHEEL_IDLE (0.1), < RUN_IDLE (0.5), mid-glide, same (x, y) within RUN_SLOP
    let before = offset_y(&sw, "root/transcript");
    sw.wheel_event(WheelEvent::new(0.0, -25.0).at(30.0, 100.0));
    let still_gliding = sw.frame(DT);
    assert!(!still_gliding, "direct forwarded delta must interrupt programmatic glide");
    assert!((offset_y(&sw, "root/transcript") - (before + 25.0)).abs() < 1e-2);
    assert_eq!(offset_y(&sw, "root/rail_list"), 10.0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutsideMode {
    PlainFalse,
    Release,
    ReleaseCommit,
    ReleaseThenForward,
    ForwardThenRelease,
}

struct ReleaseState {
    mode: OutsideMode,
    show_popover: bool,
    popover_live_only: bool,
    pass_below_hud: bool,
    rail_calls: usize,
    outer_calls: usize,
    popover_calls: usize,
    builds: Rc<Cell<usize>>,
}

impl ReleaseState {
    fn new(mode: OutsideMode) -> Self {
        Self {
            mode,
            show_popover: false,
            popover_live_only: false,
            pass_below_hud: false,
            rail_calls: 0,
            outer_calls: 0,
            popover_calls: 0,
            builds: Rc::new(Cell::new(0)),
        }
    }
}

fn release_view(s: &ReleaseState, _: &mut crate::Cx<ReleaseState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let mut root = el()
        .key("root")
        .size(300.0, 200.0)
        .on_wheel(|st: &mut ReleaseState, _, _| {
            st.outer_calls += 1;
            false
        })
        .child(
            row()
                .key("panes")
                .w_full()
                .h_full()
                .child(
                    col()
                        .key("rail_list")
                        .size(60.0, 200.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().key("rail").w_full().h(1000.0).on_wheel(
                            |st: &mut ReleaseState, ev, tx| {
                                st.rail_calls += 1;
                                if ev.x >= 0.0 && ev.x < 60.0 {
                                    return true;
                                }
                                match st.mode {
                                    OutsideMode::PlainFalse => false,
                                    OutsideMode::Release => {
                                        tx.release_wheel_owner();
                                        false
                                    }
                                    OutsideMode::ReleaseCommit => {
                                        tx.release_wheel_owner();
                                        true
                                    }
                                    OutsideMode::ReleaseThenForward => {
                                        tx.release_wheel_owner();
                                        tx.forward_wheel_to("transcript");
                                        false
                                    }
                                    OutsideMode::ForwardThenRelease => {
                                        tx.forward_wheel_to("transcript");
                                        tx.release_wheel_owner();
                                        false
                                    }
                                }
                            },
                        )),
                )
                .child(
                    col()
                        .key("transcript")
                        .size(240.0, 200.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().w_full().h(1000.0)),
                ),
        );
    if s.show_popover {
        root = root.child(
            el().key("popover")
                .absolute(100.0, 20.0)
                .size(160.0, 160.0)
                .raise()
                .on_wheel(|st: &mut ReleaseState, _, tx| {
                    st.popover_calls += 1;
                    if st.popover_live_only {
                        tx.live_only();
                    }
                    true
                }),
        );
    }
    if s.pass_below_hud {
        root = root.child(
            el().key("hud")
                .absolute(100.0, 20.0)
                .size(160.0, 160.0)
                .raise()
                .hit()
                .wheel_passes_below(),
        );
    }
    root
}

#[test]
fn release_wheel_owner_redispatches_to_sibling_viewport_overlay_and_momentum() {
    // 1. Control: plain `false` bubbles only to ancestors (`outer`), skipping sibling `popover`.
    let mut plain = Runtime::new(ReleaseState::new(OutsideMode::PlainFalse), release_view, (300.0, 200.0), Env::default());
    plain.set_trackpad_momentum(false);
    plain.state.show_popover = true;
    plain.frame(0.0);
    plain.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    plain.frame(DT);
    plain.wheel_event(WheelEvent::new(0.0, -20.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    plain.frame(DT);
    assert_eq!(plain.state.outer_calls, 1, "plain false bubbles to ancestor");
    assert_eq!(plain.state.popover_calls, 0, "plain false must not re-hit-test sibling overlay");

    // 2. `release_wheel_owner` re-hit-tests covering `popover`, hands off ownership + momentum.
    let mut pop = Runtime::new(ReleaseState::new(OutsideMode::Release), release_view, (300.0, 200.0), Env::default());
    pop.set_trackpad_momentum(false);
    pop.state.show_popover = true;
    pop.frame(0.0);
    pop.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    pop.frame(DT);
    pop.wheel_event(WheelEvent::new(0.0, -20.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    pop.frame(DT);
    assert_eq!(pop.state.rail_calls, 2);
    assert_eq!(pop.state.popover_calls, 1, "release dispatches to covering overlay under pointer");
    pop.wheel_event(WheelEvent::new(0.0, -15.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    pop.frame(DT);
    pop.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Ended).precise(true));
    pop.frame(0.02);
    pop.wheel_event(WheelEvent::new(0.0, -8.0).at(150.0, 100.0).phase(GesturePhase::Began).precise(true));
    pop.frame(DT);
    assert_eq!(pop.state.rail_calls, 2, "rail stays released across Moved/Ended/momentum");
    assert_eq!(pop.state.popover_calls, 4);

    // 3. Releasing over sibling `transcript` through a `wheel_passes_below` HUD scrolls + coasts.
    let mut sib = Runtime::new(ReleaseState::new(OutsideMode::Release), release_view, (300.0, 200.0), Env::default());
    sib.set_trackpad_momentum(false);
    sib.state.pass_below_hud = true;
    sib.frame(0.0);
    sib.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    sib.frame(DT);
    sib.wheel_event(WheelEvent::new(0.0, -20.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    sib.frame(DT);
    sib.wheel_event(WheelEvent::new(0.0, -15.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    sib.frame(DT);
    sib.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Ended).precise(true));
    sib.frame(0.02);
    sib.wheel_event(WheelEvent::new(0.0, -10.0).at(150.0, 100.0).phase(GesturePhase::Began).precise(true));
    sib.frame(DT);
    assert_eq!(sib.state.rail_calls, 2);
    assert_eq!(offset_y(&sib, "root/panes/transcript"), 45.0);

    // 4. Commit preservation: releasing handler returning `true` is not masked by target `live_only`.
    let mut commit = Runtime::new(ReleaseState::new(OutsideMode::ReleaseCommit), release_view, (300.0, 200.0), Env::default());
    commit.check_live_only(false);
    commit.set_trackpad_momentum(false);
    commit.state.show_popover = true;
    commit.state.popover_live_only = true;
    commit.frame(0.0);
    commit.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    commit.frame(DT);
    let builds_before = commit.state.builds.get();
    commit.wheel_event(WheelEvent::new(0.0, -20.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    commit.frame(DT);
    assert_eq!(commit.state.popover_calls, 1);
    assert_eq!(commit.state.builds.get(), builds_before + 1, "rail's full commit must not be dropped");

    // 5. Last-call-wins precedence between `release_wheel_owner` and `forward_wheel_to`.
    let mut rtf = Runtime::new(ReleaseState::new(OutsideMode::ReleaseThenForward), release_view, (300.0, 200.0), Env::default());
    rtf.set_trackpad_momentum(false);
    rtf.state.show_popover = true;
    rtf.frame(0.0);
    rtf.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    rtf.frame(DT);
    rtf.wheel_event(WheelEvent::new(0.0, -22.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rtf.frame(DT);
    assert_eq!(rtf.state.popover_calls, 0, "later forward_wheel_to wins over release");
    assert_eq!(offset_y(&rtf, "root/panes/transcript"), 22.0);

    let mut ftr = Runtime::new(ReleaseState::new(OutsideMode::ForwardThenRelease), release_view, (300.0, 200.0), Env::default());
    ftr.set_trackpad_momentum(false);
    ftr.state.show_popover = true;
    ftr.frame(0.0);
    ftr.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    ftr.frame(DT);
    ftr.wheel_event(WheelEvent::new(0.0, -22.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    ftr.frame(DT);
    assert_eq!(ftr.state.popover_calls, 1, "later release_wheel_owner wins over forward");
    assert_eq!(offset_y(&ftr, "root/panes/transcript"), 0.0);
}

#[test]
fn release_wheel_owner_skips_visited_same_frame_modal_and_touch_wheel() {
    // 1. Releasing while pointer is still over the releasing element must not double-invoke it.
    #[derive(Default)]
    struct SelfRel { rail: usize, outer: usize }
    fn self_rel_view(_: &SelfRel, _: &mut crate::Cx<SelfRel>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .on_wheel(|s: &mut SelfRel, _, _| {
                s.outer += 1;
                false
            })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("rail").w_full().h(800.0).on_wheel(|s: &mut SelfRel, _, tx| {
                        s.rail += 1;
                        tx.release_wheel_owner();
                        false
                    })),
            )
    }
    let mut sr = Runtime::new(SelfRel::default(), self_rel_view, (200.0, 200.0), Env::default());
    sr.set_wheel_glide(false);
    sr.frame(0.0);
    sr.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0));
    sr.frame(0.0);
    assert_eq!(sr.state.rail, 1, "releasing handler must not be re-entered on the same event");
    assert_eq!(sr.state.outer, 1);
    assert_eq!(offset_y(&sr, "root/list"), 30.0);

    // 2. Same-frame queued batch: Began claimed on rail, Moved outside releases onto transcript.
    let mut batch = Runtime::new(ReleaseState::new(OutsideMode::Release), release_view, (300.0, 200.0), Env::default());
    batch.set_trackpad_momentum(false);
    batch.frame(0.0);
    batch.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true));
    batch.wheel_event(WheelEvent::new(0.0, -25.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    batch.frame(DT);
    assert_eq!(offset_y(&batch, "root/panes/transcript"), 25.0);

    // 3. Active modal isolation: releasing from inside a modal while pointer is outside blocks leak.
    #[derive(Default)]
    struct ModState { outside: usize }
    fn modal_view(_: &ModState, _: &mut crate::Cx<ModState>) -> El {
        el().key("root")
            .size(300.0, 200.0)
            .on_wheel(|s: &mut ModState, _, _| {
                s.outside += 1;
                true
            })
            .child(
                col()
                    .key("outside_list")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1000.0)),
            )
            .child(
                el().key("sheet")
                    .absolute(10.0, 10.0)
                    .size(80.0, 80.0)
                    .modal(true, |_: &mut ModState| {})
                    .on_wheel(|_: &mut ModState, ev, tx| {
                        if ev.x >= 0.0 && ev.x < 80.0 {
                            true
                        } else {
                            tx.release_wheel_owner();
                            false
                        }
                    }),
            )
    }
    let mut md = Runtime::new(ModState::default(), modal_view, (300.0, 200.0), Env::default());
    md.set_trackpad_momentum(false);
    md.frame(0.0);
    md.wheel_event(WheelEvent::new(0.0, -10.0).at(30.0, 30.0).phase(GesturePhase::Began).precise(true));
    md.frame(DT);
    md.wheel_event(WheelEvent::new(0.0, -30.0).at(220.0, 100.0).phase(GesturePhase::Moved).precise(true));
    md.frame(DT);
    assert_eq!(md.state.outside, 0, "modal must block released wheel outside its subtree");
    assert_eq!(offset_y(&md, "root/outside_list"), 0.0);

    // 4. Handler-only touchscreen pan (`touch == true`): forward never scrolls; release unlocks.
    #[derive(Default)]
    struct TouchState { calls: usize, release_on_move: bool }
    fn touch_view(_: &TouchState, _: &mut crate::Cx<TouchState>) -> El {
        row()
            .key("root")
            .size(300.0, 200.0)
            .child(el().key("rail").size(60.0, 200.0).on_wheel(|s: &mut TouchState, ev, tx| {
                s.calls += 1;
                if ev.phase == GesturePhase::Moved && s.release_on_move {
                    tx.release_wheel_owner();
                    return true;
                }
                tx.forward_wheel_to("transcript");
                true
            }))
            .child(
                col()
                    .key("transcript")
                    .size(240.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1000.0)),
            )
    }
    let mut tw = Runtime::new(TouchState { calls: 0, release_on_move: true }, touch_view, (300.0, 200.0), Env::default());
    tw.frame(0.0);
    tw.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 100.0).phase(GesturePhase::Began).precise(true).touch(true));
    tw.frame(DT);
    assert_eq!(offset_y(&tw, "root/transcript"), 0.0, "touch wheel must never scroll viewports");
    tw.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true).touch(true));
    tw.frame(DT);
    tw.wheel_event(WheelEvent::new(0.0, -20.0).at(30.0, 100.0).phase(GesturePhase::Moved).precise(true).touch(true));
    tw.frame(DT);
    assert_eq!(tw.state.calls, 2, "release_wheel_owner drops touch-wheel owner lock");
    assert_eq!(offset_y(&tw, "root/transcript"), 0.0);
}

#[test]
fn wheel_and_touch_wheel_fold_and_retract_retained_only() {
    use crate::{RetainedRegion, text};

    // 1. Non-touch wheel handoff via `release_wheel_owner`: `WheelCommit` meets `retained_only`
    //    across all handlers that changed state and ignores declined handlers.
    struct WheelState {
        region: RetainedRegion,
        builds: Rc<Cell<usize>>,
        count: u32,
        rail_calls: usize,
        popover_calls: usize,
        rail_retained: bool,
        rail_live: bool,
        rail_take: bool,
        pop_retained: bool,
    }
    fn wheel_view(s: &WheelState, _: &mut crate::Cx<WheelState>) -> El {
        s.builds.set(s.builds.get() + 1);
        el().key("root")
            .size(300.0, 240.0)
            .child(el().key("rail").size(60.0, 200.0).on_wheel(|st: &mut WheelState, ev, tx| {
                st.rail_calls += 1;
                if ev.x < 60.0 {
                    return true;
                }
                st.count += 1;
                tx.release_wheel_owner();
                if st.rail_live {
                    tx.live_only();
                }
                if st.rail_retained {
                    tx.retained_only(st.region.token());
                }
                st.rail_take
            }))
            .child(
                el().key("popover")
                    .absolute(100.0, 20.0)
                    .size(160.0, 160.0)
                    .raise()
                    .on_wheel(|st: &mut WheelState, _, tx| {
                        st.popover_calls += 1;
                        st.count += 1;
                        if st.pop_retained {
                            tx.retained_only(st.region.token());
                        }
                        true
                    }),
            )
            .child(
                s.region
                    .view("r", |st: &WheelState, _| {
                        text(format!("c={}", st.count)).size(80.0, 20.0)
                    })
                    .absolute(0.0, 210.0)
                    .size(80.0, 20.0),
            )
    }

    for (rail_ret, rail_live, rail_take, pop_ret, want_rebuild) in [
        (false, false, true, true, true),
        (true, false, true, false, true),
        (true, false, true, true, false),
        (true, false, false, false, true),
        (true, true, true, true, true),
    ] {
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            WheelState {
                region: RetainedRegion::new(),
                builds: Rc::clone(&builds),
                count: 0,
                rail_calls: 0,
                popover_calls: 0,
                rail_retained: rail_ret,
                rail_live,
                rail_take,
                pop_retained: pop_ret,
            },
            wheel_view,
            (300.0, 240.0),
            Env::default(),
        );
        rt.set_trackpad_momentum(false);
        rt.check_live_only(false);
        rt.frame(0.0);
        rt.wheel_event(
            WheelEvent::new(0.0, -10.0)
                .at(30.0, 100.0)
                .phase(GesturePhase::Began)
                .precise(true),
        );
        rt.frame(DT);
        let builds0 = builds.get();
        let splices0 = rt.retained_stats().splices;
        rt.wheel_event(
            WheelEvent::new(0.0, -20.0)
                .at(150.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        rt.frame(DT);
        assert_eq!((rt.state.rail_calls, rt.state.popover_calls), (2, 1));
        assert_eq!(
            builds.get() > builds0,
            want_rebuild,
            "wheel case ({rail_ret}, {rail_live}, {rail_take}, {pop_ret})"
        );
        if !want_rebuild {
            assert_eq!(rt.retained_stats().splices, splices0 + 1);
        }
    }

    // 2. Touch-wheel (`touch == true`): declined or released inner handler retracts `retained_only`.
    struct TouchWheelState {
        region: RetainedRegion,
        builds: Rc<Cell<usize>>,
        inner_calls: usize,
        outer_calls: usize,
        release_inner: bool,
    }
    fn touch_wheel_view(s: &TouchWheelState, _: &mut crate::Cx<TouchWheelState>) -> El {
        s.builds.set(s.builds.get() + 1);
        col()
            .size(120.0, 140.0)
            .child(
                el().key("outer")
                    .size(100.0, 100.0)
                    .on_wheel(|st: &mut TouchWheelState, _, _| {
                        st.outer_calls += 1;
                        true
                    })
                    .child(el().key("inner").size(100.0, 100.0).on_wheel(
                        |st: &mut TouchWheelState, _, tx| {
                            st.inner_calls += 1;
                            tx.retained_only(st.region.token());
                            if st.release_inner {
                                tx.release_wheel_owner();
                                true
                            } else {
                                false
                            }
                        },
                    )),
            )
            .child(
                s.region
                    .view("r", |_: &TouchWheelState, _| text("r").size(80.0, 20.0))
                    .size(80.0, 20.0),
            )
    }

    for release_inner in [false, true] {
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            TouchWheelState {
                region: RetainedRegion::new(),
                builds: Rc::clone(&builds),
                inner_calls: 0,
                outer_calls: 0,
                release_inner,
            },
            touch_wheel_view,
            (120.0, 140.0),
            Env::default(),
        );
        rt.frame(0.0);
        let builds0 = builds.get();
        rt.wheel_event(
            WheelEvent::new(0.0, -20.0)
                .at(30.0, 50.0)
                .phase(GesturePhase::Began)
                .precise(true)
                .touch(true),
        );
        rt.frame(DT);
        assert_eq!((rt.state.inner_calls, rt.state.outer_calls), (1, 1));
        assert_eq!(
            builds.get(),
            builds0 + 1,
            "touch-wheel (release={release_inner}) must not leak retained_only to outer handler"
        );
    }
}

#[test]
fn forward_wheel_event_to_applies_transformed_deltas_and_snaps_pixels() {
    assert_eq!((WheelEvent::new(1.3, -2.7).snap_deltas(2.0).dx, WheelEvent::new(1.3, -2.7).snap_deltas(2.0).dy), (1.5, -2.5));
    assert_eq!(WheelEvent::new(1.3, -2.7).snap_deltas(0.0).dx, 1.3);
    fn view(_: &usize, _: &mut crate::Cx<usize>) -> El {
        row().size(200.0, 100.0)
            .child(el().key("proxy").size(50.0, 100.0).on_wheel(|n: &mut usize, mut ev, tx| {
                *n += 1;
                ev.dy = ev.ticks.map_or(ev.dy * 2.0, |t| t * -40.0);
                ev.precise = true;
                tx.forward_wheel_event_to("vp", ev.snap_deltas(2.0));
                false
            }))
            .child(col().key("vp").size(150.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(el().size(150.0, 600.0)))
    }
    let mut rt = Runtime::new(0usize, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.wheel_event(WheelEvent::new(0.0, -5.0).at(25.0, 50.0).ticks(Some(1.0)));
    rt.frame(DT);
    let y0 = rt.scroll_offset_f64("vp").map_or(0.0, |o| o.1);
    assert!(y0 >= 39.0, "expected forwarded 40pt scroll delta, got {y0}");
    // Consecutive phased deltas must all pass through the handler's snapping/scale policy.
    rt.state = 0;
    for (phase, dy) in [(GesturePhase::Began, -1.3), (GesturePhase::Moved, -2.7), (GesturePhase::Moved, -3.3), (GesturePhase::Ended, 0.0)] {
        rt.wheel_event(WheelEvent::new(0.0, dy).at(25.0, 50.0).phase(phase).precise(true));
        rt.frame(DT);
    }
    let y1 = rt.scroll_offset_f64("vp").map_or(0.0, |o| o.1);
    assert_eq!(rt.state, 4, "every delta of the forwarded gesture must invoke on_wheel");
    // (-2.6 -> -2.5), (-5.4 -> -5.5), (-6.6 -> -6.5) => total +14.5.
    assert!((y1 - y0 - 14.5).abs() < 0.05, "expected +14.5 snapped scroll, got {}", y1 - y0);
}
