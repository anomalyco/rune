use rune::ScrollBars;

use super::*;
use super::tests::{HOVER_RUNS, at, frames, hover_view, info, opacity, rect, top, view};

#[test]
fn a_still_view_stops_asking_for_frames() {
    let mut rt = rune::Runtime::new(20usize, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    rt.wheel(100.0, 50.0, -40.0);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    rt.invalidate();
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let wants: Vec<_> = (0..5).map(|_| (rt.frame(1.0 / 60.0), rt.live_pending())).collect();
    assert_eq!(wants, vec![(false, false); 5]);
}

#[test]
fn new_content_moves_the_thumb_at_once() {
    let mut rt = rune::Runtime::new(20usize, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|rows, tx| {
        *rows = 40;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    let moving: Vec<_> = rt.elements().into_iter().filter(|e| e.moving).map(|e| e.path).collect();
    assert!(moving.is_empty(), "{moving:?}");
    assert_eq!(rect(&rt, "thumb")[3], 24.0f32.max(96.0 * 100.0 / 800.0));
}

#[test]
fn the_thumb_glides_to_a_new_length_without_a_view_run() {
    let mut rt = rune::Runtime::new(10usize, hover_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.check_live_only(false);
    frames(&mut rt, 30);
    assert_eq!(rect(&rt, "thumb")[3], 48.0, "half the content shown, half the track");
    rt.update(|rows, _| *rows = 20);
    frames(&mut rt, 3);
    let runs = HOVER_RUNS.get();
    let (drawn, slot) = (rect(&rt, "thumb"), rect(&rt, "thumb-slot"));
    assert!(24.0 < drawn[3] && drawn[3] < 48.0, "on its way: {drawn:?}");
    assert_eq!(drawn[3], slot[3], "the thumb fills its slot as both glide");
    assert!(info(&rt, "thumb").moving);
    frames(&mut rt, 60);
    assert_eq!(rect(&rt, "thumb")[3], 24.0, "then rests at its new length");
    assert_eq!(HOVER_RUNS.get(), runs, "the glide never runs the view");

    rt.update(|rows, _| *rows = 10);
    frames(&mut rt, 3);
    rt.wheel(100.0, 50.0, -40.0);
    rt.frame(1.0 / 60.0);
    let drawn = rect(&rt, "thumb");
    assert!((drawn[1] - thumb_at(&rt)).abs() < 0.01 && drawn[3] == 48.0, "a hand scroll lands the glide at once: {drawn:?}");
    frames(&mut rt, 60);
    rt.wheel(100.0, 50.0, -10.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        let (drawn, shown) = (rect(&rt, "thumb")[1], thumb_at(&rt));
        assert!((drawn - shown).abs() < 0.01, "with no glide running the thumb keeps up with the scroll: {drawn} vs {shown}");
    }
}

#[test]
fn a_hidden_overlay_thumb_lands_its_new_length_at_once() {
    let mut rt = rune::Runtime::new(10usize, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    frames(&mut rt, 30);
    assert_eq!(opacity(&rt, "scroll-bar"), 0.0, "an overlay bar at rest is hidden");
    rt.update(|rows, _| *rows = 20);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rect(&rt, "thumb")[3], 24.0, "no glide runs while nobody can see it");
    assert!(!info(&rt, "thumb").moving && !info(&rt, "thumb-slot").moving);
}

fn thumb_at<S>(rt: &rune::Runtime<S>) -> f32 {
    2.0 + thumb(at(-top(rt), 100.0, 100.0), 96.0).0
}

#[test]
fn a_new_bar_lands_at_once() {
    fn shown(rows: &usize, cx: &mut rune::Cx<usize>) -> El {
        if *rows == 0 { col().size(200.0, 100.0) } else { view(rows, cx) }
    }
    let mut rt = rune::Runtime::new(0usize, shown, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|rows, tx| {
        *rows = 40;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    let moving: Vec<_> = rt.elements().into_iter().filter(|e| e.moving).map(|e| e.path).collect();
    assert!(moving.is_empty(), "{moving:?}");
    assert_eq!(rect(&rt, "thumb")[3], 24.0);
}

#[test]
fn following_the_end_and_gliding_to_it_dont_show_an_overlay_bar() {
    fn feed(rows: &usize, _: &mut rune::Cx<usize>) -> El {
        let k = Kit::neutral(true);
        col().size(200.0, 100.0).child(
            col()
                .key("feed")
                .w_full()
                .h(100.0)
                .scroll(rune::ScrollSpec { stick_bottom: true })
                .child(col().children((0..*rows).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
                .scroll_bar(&k),
        )
    }
    let mut rt = rune::Runtime::new(20usize, feed, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..30 {
        rt.update(|rows, _| *rows += 1);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
            assert_eq!(opacity(&rt, "thumb"), 0.0, "following the end as rows arrive isn't a scroll");
        }
    }
    rt.wheel(100.0, 50.0, 400.0);
    for _ in 0..150 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(opacity(&rt, "thumb"), 0.0, "rested after the wheel");
    rt.update(|_, tx| tx.scroll_to_bottom("feed"));
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        assert_eq!(opacity(&rt, "thumb"), 0.0, "a glide to the end isn't a hand scroll");
    }
    rt.update(|_, tx| tx.scroll_page("feed", -1));
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(opacity(&rt, "thumb") > 0.95, "paging is");
}

#[test]
fn scroll_bar_motion_gate() {
    use rune::motion_gate::{self, Run};

    motion_gate::gate_rows(vec![
        (
            "scroll-bar/when-scrolling-pulse-and-preference-switch".into(),
            Box::new(|| {
                let mut r = Run::new(rune::Runtime::new(24usize, view, (200.0, 100.0), rune::Env::new(true, 1.0)), 120.0);
                r.idle(0.3);
                for _ in 0..12 {
                    r.act("wheel", |rt| rt.wheel(100.0, 50.0, -12.0));
                    r.step();
                }
                r.play(1.6);
                r.act("always", |rt| rt.set_system_scroll_bars(ScrollBars::Always));
                r.play(0.6);
                r.act("when-scrolling", |rt| rt.set_system_scroll_bars(ScrollBars::WhenScrolling));
                r.play(1.2);
                r.rec
            }),
        ),
        (
            "scroll-bar/hover-widen-and-edge-reveal".into(),
            Box::new(|| {
                let mut r = Run::new(rune::Runtime::new(24usize, view, (200.0, 100.0), rune::Env::new(true, 1.0)), 120.0);
                r.idle(0.3);
                r.act("near-edge", |rt| rt.pointer_move(184.0, 50.0));
                r.play(0.5);
                r.act("over-bar", |rt| rt.pointer_move(195.0, 10.0));
                r.play(0.4);
                r.act("off-bar", |rt| rt.pointer_move(170.0, 10.0));
                r.play(0.4);
                r.act("away", |rt| rt.pointer_move(100.0, 50.0));
                r.play(1.6);
                r.act("always", |rt| rt.set_system_scroll_bars(ScrollBars::Always));
                r.play(0.4);
                r.act("over-always", |rt| rt.pointer_move(195.0, 10.0));
                r.play(0.4);
                r.act("away-always", |rt| rt.pointer_move(100.0, 50.0));
                r.play(0.4);
                r.rec
            }),
        ),
        (
            "scroll-bar/length-glide".into(),
            Box::new(|| {
                let mut rt = rune::Runtime::new(10usize, view, (200.0, 100.0), rune::Env::new(true, 1.0));
                rt.set_system_scroll_bars(ScrollBars::Always);
                let mut r = Run::new(rt, 120.0);
                r.idle(0.3);
                r.act("grow", |rt| rt.update(|rows, _| *rows = 20));
                r.play(0.6);
                r.act("shrink", |rt| rt.update(|rows, _| *rows = 12));
                r.play(0.6);
                r.rec
            }),
        ),
        (
            "scroll-bar/two-axis-xy".into(),
            Box::new(|| {
                fn xy(_: &(), _: &mut rune::Cx<()>) -> El {
                    let k = Kit::neutral(true);
                    col().size(200.0, 120.0).child(
                        col()
                            .key("scroll")
                            .w_full()
                            .h(120.0)
                            .scroll_xy()
                            .child(el().key("canvas").size(800.0, 600.0))
                            .scroll_bars_xy(&k),
                    )
                }
                let mut r = Run::new(rune::Runtime::new((), xy, (200.0, 120.0), rune::Env::new(true, 1.0)), 120.0);
                r.idle(0.3);
                for _ in 0..8 {
                    r.act("wheel-y", |rt| rt.wheel(100.0, 60.0, -12.0));
                    r.step();
                }
                r.play(1.6);
                for _ in 0..8 {
                    r.act("wheel-x", |rt| rt.wheel_xy(100.0, 60.0, -12.0, 0.0));
                    r.step();
                }
                r.play(1.6);
                r.act("near-right", |rt| rt.pointer_move(192.0, 50.0));
                r.play(0.4);
                r.act("near-bottom", |rt| rt.pointer_move(100.0, 114.0));
                r.play(1.6);
                r.act("away", |rt| rt.pointer_move(100.0, 50.0));
                r.play(1.6);
                r.act("always", |rt| rt.set_system_scroll_bars(ScrollBars::Always));
                r.play(0.6);
                r.act("when-scrolling", |rt| rt.set_system_scroll_bars(ScrollBars::WhenScrolling));
                r.play(1.2);
                r.rec
            }),
        ),
    ], &[]);
}

thread_local! {
    static PANE_RUNS: Cell<usize> = const { Cell::new(0) };
}

/// A 200-point pane whose viewport takes what a composer below it leaves.
fn composer_pane(composer: &f32, _: &mut rune::Cx<f32>) -> El {
    PANE_RUNS.set(PANE_RUNS.get() + 1);
    let k = Kit::neutral(true);
    col()
        .size(200.0, 200.0)
        .child(
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().children((0..40).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
                .scroll_bar(&k),
        )
        .child(el().key("composer").w_full().h(*composer))
}

#[test]
fn the_bar_follows_the_viewport_while_its_height_animates() {
    let mut rt = rune::Runtime::new(40.0f32, composer_pane, (200.0, 200.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    frames(&mut rt, 30);
    rt.wheel(100.0, 50.0, -10_000.0);
    frames(&mut rt, 60);
    rt.update(|h, _| *h = 95.0);
    let (mut runs, mut between) = (0, 0);
    for i in 0..60 {
        rt.frame(1.0 / 60.0);
        if i == 0 {
            runs = PANE_RUNS.get();
        }
        let (vp, track, thumb) = (rect(&rt, "scroll"), rect(&rt, "scroll-bar"), rect(&rt, "thumb"));
        let bottom = vp[1] + vp[3];
        assert!((track[1] + track[3] - (bottom - INSET)).abs() < 0.05, "the track ends {INSET} above the viewport's drawn bottom: {track:?} in {vp:?}");
        assert!(thumb[1] + thumb[3] <= bottom - INSET + 0.05, "the thumb stays on it: {thumb:?} in {vp:?}");
        between += usize::from(105.0 < vp[3] && vp[3] < 160.0);
    }
    assert!(between > 5, "the viewport's height animated over several frames ({between})");
    frames(&mut rt, 120);
    assert_eq!(rect(&rt, "scroll-bar")[3], 105.0 - 2.0 * INSET);
    assert_eq!(PANE_RUNS.get(), runs, "following it never runs the view");
}

/// Opacity of the default bar and the native bar, frame by frame through a scroll,
/// an edge reveal and a hover, as FNV-1a over the f32 bits and each frame's request for another.
/// `GOLDEN` was taken on Rune `dev` `14b59a3434`, before ScrollView's fade became a CSS tween: the
/// bars that keep their springs (and the native bar's instant change) draw the same bits.
#[test]
fn bars_that_keep_their_springs_draw_the_same_frames() {
    fn styled(which: &u8, _: &mut rune::Cx<u8>) -> El {
        let k = Kit::neutral(true);
        let style = match which {
            0 => ScrollBarStyle::from_kit(&k),
            _ => ScrollBarStyle::native(k.c.border_base, k.c.border_strong),
        };
        col().size(200.0, 100.0).child(
            col()
                .key("scroll")
                .w_full()
                .h(100.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().children((0..24).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
                .scroll_bar_styled(style),
        )
    }
    let record = |which: u8| {
        let mut rt = rune::Runtime::new(which, styled, (200.0, 100.0), rune::Env::new(true, 1.0));
        rt.set_live_waker(std::sync::Arc::new(|| {}));
        fn eat(h: &mut u64, v: u32) {
            for b in v.to_le_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let play = |rt: &mut rune::Runtime<u8>, secs: f64, h: &mut u64| {
            for _ in 0..(secs * 120.0).round() as usize {
                let wants = rt.frame(1.0 / 120.0) || rt.live_pending();
                eat(h, u32::from(wants));
                eat(h, opacity(rt, "scroll-bar").to_bits());
                eat(h, opacity(rt, "thumb").to_bits());
            }
        };
        play(&mut rt, 0.3, &mut h);
        for _ in 0..6 {
            rt.wheel(100.0, 50.0, -12.0);
            play(&mut rt, 1.0 / 120.0, &mut h);
        }
        play(&mut rt, 1.6, &mut h);
        rt.pointer_move(184.0, 50.0);
        play(&mut rt, 0.5, &mut h);
        rt.pointer_move(100.0, 50.0);
        play(&mut rt, 0.5, &mut h);
        rt.pointer_leave();
        play(&mut rt, 1.6, &mut h);
        h
    };
    let got = [record(0), record(1)];
    eprintln!("GOLDEN = [{:#018x}, {:#018x}]", got[0], got[1]);
    // Kit bar hash updated after #10405 preserved in-flight enter tweens on LatchOp::Pulse.
    const GOLDEN: [u64; 2] = [0x4817_1762_c4d2_9c99, 0xad34_6550_61e3_55a5];
    assert_eq!(got, GOLDEN, "kit bar, native bar");
}

#[test]
fn scroll_bar_in_growth_row_keeps_thumb_in_track_across_commits() {
    fn row_view(_deltas: &usize, _: &mut rune::Cx<usize>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth(rune::GrowthSpec::default())
            .virtual_rows::<usize>(
                12,
                160.0,
                |_, idx| std::borrow::Cow::Owned(format!("row-{idx}")),
                |deltas, idx| {
                    if idx == 0 {
                        let k = Kit::neutral(true);
                        let style = ScrollBarStyle::scroll_view(&k).hover_target();
                        let inner = col()
                            .key("inner-scroll")
                            .w_full()
                            .h(120.0)
                            .scroll(rune::ScrollSpec { stick_bottom: false })
                            .child(col().children((0..30).map(|i| el().key(format!("item{i}")).w_full().h(24.0))))
                            .scroll_bar_styled(style);
                        col()
                            .key("row-0")
                            .w_full()
                            .child(rune::text(format!("delta {}", "x ".repeat(*deltas + 1))))
                            .child(inner)
                            .scroll_bar_hover("inner-scroll")
                    } else {
                        el().key(format!("row-{idx}")).w_full().h(160.0)
                    }
                },
            );
        col().size(240.0, 240.0).child(
            col()
                .key("outer-scroll")
                .w_full()
                .h_full()
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(stack),
        )
    }
    let mut rt = rune::Runtime::new(0usize, row_view, (240.0, 240.0), rune::Env::new(true, 1.0));
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    frames(&mut rt, 60);

    // Reveal the bar by hovering the target and scroll the inner viewport down so the thumb sits
    // well below the top of its track.
    let inner_r = rect(&rt, "inner-scroll");
    rt.pointer_move(inner_r[0] + 40.0, inner_r[1] + 40.0);
    for _ in 0..8 {
        rt.wheel(inner_r[0] + 40.0, inner_r[1] + 40.0, -60.0);
        rt.frame(1.0 / 60.0);
    }
    frames(&mut rt, 60);
    let track0 = rect(&rt, "scroll-bar");
    let slot0 = rect(&rt, "thumb-slot");
    let rel0 = slot0[1] - track0[1];
    assert!(opacity(&rt, "scroll-bar") > 0.5, "bar must be visible");
    assert!(rel0 > 20.0, "thumb must sit down the track before the commit: {rel0}");

    // Streaming text commits inside the virtual growth row must not throw the thumb out of its track.
    for step in 1..=5 {
        rt.update(|d, _| *d = step * 8);
        for f in 0..6 {
            rt.frame(1.0 / 60.0);
            let track = rect(&rt, "scroll-bar");
            let slot = rect(&rt, "thumb-slot");
            let rel = slot[1] - track[1];
            assert!(
                (rel - rel0).abs() < 0.5 && slot[1] >= track[1] - 0.5 && slot[1] + slot[3] <= track[1] + track[3] + 0.5,
                "step {step} frame {f}: thumb-slot jumped out of track (rel={rel}, expected={rel0}, slot={slot:?}, track={track:?})"
            );
        }
    }

    // Scrolling the outer virtual list (which commits newly mounted virtual rows) must also keep
    // the thumb anchored in its track.
    rt.wheel(10.0, 220.0, -30.0);
    for f in 0..12 {
        rt.frame(1.0 / 60.0);
        let track = rect(&rt, "scroll-bar");
        let slot = rect(&rt, "thumb-slot");
        let rel = slot[1] - track[1];
        assert!(
            (rel - rel0).abs() < 0.5 && slot[1] >= track[1] - 0.5 && slot[1] + slot[3] <= track[1] + track[3] + 0.5,
            "outer scroll frame {f}: thumb-slot jumped out of track (rel={rel}, expected={rel0}, slot={slot:?}, track={track:?})"
        );
    }
}

#[test]
fn motion_gate_thumb_and_viewport_phase_pass_for_native_clear_border_and_xy_scrollbars() {
    use rune::motion_gate::{Run, ViewportWitness, check_json};
    use rune::{Cx, Env, Runtime, ScrollSpec, WheelEvent};

    fn native_1d_view(rows: &usize, _: &mut Cx<usize>) -> El {
        let style = ScrollBarStyle::native(
            Color::srgba_u8(255, 255, 255, 140),
            Color::srgba_u8(255, 255, 255, 220),
        )
        .inside()
        .always_visible();
        let mut list = col().w_full();
        for idx in 0..*rows {
            list = list.child(el().key(format!("r-{idx}")).w_full().h(36.0));
        }
        col()
            .key("vp")
            .w(240.0)
            .h(180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
            .scroll_bar_styled(style)
    }

    for scale in [1.0_f32, 2.0] {
        let rt = Runtime::new(24usize, native_1d_view, (240.0, 180.0), Env::new(true, scale));
        let mut run = Run::new(rt, 120.0);
        run.idle(0.2);
        run.step();
        run.watch_viewport(ViewportWitness::new("vp"));
        run.act("wheel", |rt| {
            rt.wheel_event(WheelEvent::new(0.0, -48.0).notch(true).at(120.0, 90.0));
        });
        run.step_n(20);
        run.act("scroll-to", |rt| {
            rt.update(|_, tx| tx.scroll_to("vp", 0.0, 260.0));
        });
        run.play(0.4);
        run.drain(0);

        assert_eq!(run.rec.scroll_tracks[0][0].thumb_spec, Some((32.0, 0.0, 2.0)));
        let findings = run.finish();
        let phase_errs: Vec<_> = findings
            .iter()
            .filter(|f| matches!(f.kind, "thumb-phase" | "viewport-phase" | "wake-after-drain"))
            .collect();
        assert!(
            phase_errs.is_empty(),
            "scale={scale}: ScrollBarStyle::native() must never false-positive thumb-phase or viewport-phase: {phase_errs:?}"
        );
        let replayed = check_json(&run.rec.to_json()).expect("replay ScrollBarStyle::native JSON");
        assert_eq!(findings.len(), replayed.len());
    }

    // 2-axis `scroll_bars_xy`: pulsing the horizontal bar while the vertical bar stays hidden
    // must never probe `"scroll-bar-x"`'s horizontal `"thumb"` as the vertical thumb.
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("canvas")
            .size(220.0, 160.0)
            .scroll_xy()
            .child(el().size(900.0, 900.0))
            .scroll_bars_xy(&k)
    }

    let rt_xy = Runtime::new((), xy_view, (220.0, 160.0), Env::new(true, 2.0));
    let mut run_xy = Run::new(rt_xy, 120.0);
    run_xy.idle(0.2);
    run_xy.step();
    run_xy.watch_viewport(ViewportWitness::new("canvas"));
    run_xy.act("wheel-x", |rt| {
        rt.wheel_event(WheelEvent::new(-60.0, 0.0).precise(true).at(110.0, 80.0));
    });
    run_xy.step_n(12);
    assert!(
        run_xy.rec.scroll_tracks.iter().flatten().all(|s| s.painted_thumb.is_none()),
        "horizontal-only scroll pulse must not probe horizontal thumb as vertical painted_thumb"
    );
    let xy_errs: Vec<_> = run_xy
        .finish()
        .into_iter()
        .filter(|f| matches!(f.kind, "thumb-phase" | "viewport-phase"))
        .collect();
    assert!(xy_errs.is_empty(), "2-axis horizontal pulse must not trigger thumb-phase: {xy_errs:?}");
}

#[test]
fn native_xy_thumb_uses_the_vertical_styles_clear_border_minimum_and_scale() {
    use rune::motion_gate::{Run, ViewportWitness};

    fn view(_: &(), _: &mut rune::Cx<()>) -> El {
        let style = ScrollBarStyle::native(Color::WHITE, Color::WHITE).inside().always_visible();
        col()
            .key("canvas")
            .size(220.0, 160.0)
            .scroll_xy()
            .child(el().size(900.0, 2000.0))
            .scroll_bars_xy_styled(style.min_thumb(40.0).device_pixels(2.0), style.horizontal())
    }

    let rt = rune::Runtime::new((), view, (220.0, 160.0), rune::Env::new(true, 2.0));
    let mut run = Run::new(rt, 120.0);
    run.idle(0.2);
    run.watch_viewport(ViewportWitness::new("canvas"));
    run.step();
    run.act("scroll", |rt| rt.update(|_, tx| tx.scroll_to("canvas", 0.0, 420.0)));
    run.step_n(4);
    let sample = &run.rec.scroll_tracks[0][0];
    assert_eq!(sample.thumb_spec, Some((40.0, 2.0, 2.0)));
    assert!(sample.painted_thumb.is_some());
    let findings = run.finish();
    assert!(!findings.iter().any(|f| f.kind == "thumb-phase"), "{findings:?}");
}

#[test]
fn growing_during_a_return_does_not_kick_the_thumb_backwards() {
    fn view(content: &f32, _: &mut rune::Cx<f32>) -> El {
        let style = ScrollBarStyle::scroll_view(&Kit::neutral(true)).track_offset(48.0, 0.0);
        col().size(468.0, 531.0).child(
            col().key("feed").size(468.0, 531.0)
                .scroll(rune::ScrollSpec { stick_bottom: true })
                .child(el().h(*content).w_full())
                .scroll_bar_styled(style),
        )
    }
    let mut rt = rune::Runtime::new(951.0f32, view, (468.0, 531.0), rune::Env::new(true, 2.0));
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    frames(&mut rt, 30);
    rt.update(|_, tx| {
        tx.animated();
        tx.release_stick_bottom("feed");
        tx.scroll_to_with_hand("feed", 0.0, 300.0, rune::Spring::new(0.46, 0.0));
    });
    // The hand glide has stopped but its 800 ms visibility hold is still in effect.
    for _ in 0..162 { rt.frame(1.0 / 120.0); }
    let mut last = rect(&rt, "thumb");
    assert!(opacity(&rt, "thumb") > 0.9, "the scroll indicator should still be visible");
    rt.update(|content, tx| {
        *content += 41.0;
        tx.animated();
        tx.motion(rune::Spring::new(0.36, 0.0));
        tx.scroll_to_glide("feed", 0.0, f32::MAX, rune::ScrollGlide::new()
            .spring(rune::Spring::new(0.225, 0.0)).pre_jump(false));
    });
    for k in 0..125 {
        if k == 18 {
            // A second new row while the viewport still has momentum.
            rt.update(|content, tx| {
                *content += 41.0;
                tx.animated();
                tx.scroll_to_glide("feed", 0.0, f32::MAX, rune::ScrollGlide::new()
                    .spring(rune::Spring::new(0.225, 0.0)).pre_jump(false));
            });
        }
        if k == 6 {
            // A later measurement revises the estimate downwards.
            rt.update(|content, tx| { *content -= 5.0; tx.animated(); });
        }
        let before = rt.scroll_offset_f64("feed").unwrap().1;
        rt.frame(1.0 / 120.0);
        let thumb = rect(&rt, "thumb");
        let after = rt.scroll_offset_f64("feed").unwrap().1;
        let end = rt.scroll_max_f64("feed").unwrap().1;
        if end - before > 0.1 {
            let t = ((after - before) / (end - before)).clamp(0.0, 1.0) as f32;
            let expected = last[1] + last[3] + (523.0 - last[1] - last[3]) * t;
            assert!((thumb[1] + thumb[3] - expected).abs() < 0.55, "frame {k}: {thumb:?} vs {expected}");
        }
        assert!(thumb[1] >= last[1] - 0.01, "frame {k}: {last:?} -> {thumb:?}");
        last = thumb;
    }
    assert!((last[1] + last[3] - 523.0).abs() < 0.5, "didn't reach end: {last:?}");
}

fn interrupt_length_glide() -> rune::Runtime<usize> {
    let mut rt = rune::Runtime::new(10usize, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 30);
    rt.update(|_, tx| { tx.instant(); tx.scroll_to("scroll", 0.0, 60.0); });
    frames(&mut rt, 40);
    rt.update(|rows, _| *rows = 20);
    frames(&mut rt, 2);
    let before = rect(&rt, "thumb");
    assert!(before[3] > 30.0 && before[3] < 48.0, "{before:?}");
    rt.update(|_, tx| {
        tx.animated();
        tx.scroll_to_glide("scroll", 0.0, f32::MAX, rune::ScrollGlide::new().pre_jump(false));
    });
    rt.frame(1.0 / 120.0);
    let after = rect(&rt, "thumb");
    assert!(after[1] >= before[1] - 0.1 && after[3] >= before[3] - 2.0, "{before:?} -> {after:?}");
    rt
}

#[test]
fn a_return_takes_over_a_length_glide_from_the_drawn_thumb() {
    let mut rt = interrupt_length_glide();
    frames(&mut rt, 120);
    let end = rect(&rt, "thumb");
    assert_eq!(end[3], 24.0);
    assert!((end[1] + end[3] - 98.0).abs() < 0.1, "{end:?}");
}

#[test]
fn pressing_the_moving_end_of_a_returning_thumb_does_not_page() {
    let mut rt = interrupt_length_glide();
    let [x, y, w, h] = rect(&rt, "thumb");
    let before = rt.scroll_offset_f64("scroll").unwrap().1;
    let bottom = y + h;
    let (x, y) = (x + w * 0.5, bottom - 3.0);
    // The last part of the visible thumb still reaches past the proportional
    // thumb for the longer document. Press there and drag a single point.
    assert!(y > 55.0, "expected an extended thumb, got {y}");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    frames(&mut rt, 3);
    let down = rt.scroll_offset_f64("scroll").unwrap().1;
    assert!((down - before).abs() < 0.1, "thumb press paged: {before} -> {down}");
    rt.pointer_move(x, y + 1.0);
    rt.frame(1.0 / 120.0);
    let moved = rt.scroll_offset_f64("scroll").unwrap().1;
    assert!((2.0..7.0).contains(&(moved - down)), "thumb drag lost its grip: {down} -> {moved}");
    let held = rect(&rt, "thumb");
    assert!((held[1] + held[3] - bottom - 1.0).abs() < 0.1, "lost the edge at {bottom}: {held:?}");
    rt.pointer_up(x, y + 1.0);
    frames(&mut rt, 60);
    let end = rect(&rt, "thumb");
    assert_eq!(end[3], 24.0);
    let max = rt.scroll_max_f64("scroll").unwrap().1;
    assert!((rt.scroll_offset_f64("scroll").unwrap().1 - moved).abs() < 0.1);
    let expected = 2.0 + (96.0 - end[3]) * (moved / max) as f32;
    assert!((end[1] - expected).abs() < 0.1, "didn't settle: {end:?} vs {expected}");
}

#[test]
fn a_return_takes_over_a_slow_length_glide_after_half_a_second() {
    let mut rt = rune::Runtime::new(10usize, |rows, cx| {
        cx.time_scale(0.0625);
        view(rows, cx)
    }, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 3);
    rt.update(|rows, _| *rows = 20);
    frames(&mut rt, 36);
    let before = rect(&rt, "thumb");
    assert!((30.0..48.0).contains(&before[3]), "{before:?}");
    rt.update(|_, tx| {
        tx.animated();
        tx.scroll_to_glide("scroll", 0.0, f32::MAX, rune::ScrollGlide::new().pre_jump(false));
    });
    rt.frame(1.0 / 120.0);
    let after = rect(&rt, "thumb");
    assert!((after[3] - before[3]).abs() < 1.0, "{before:?} -> {after:?}");
}
