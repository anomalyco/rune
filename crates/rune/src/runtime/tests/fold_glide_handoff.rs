//! Regression tests for staged `fold_glide` -> `streaming` handoff, streaming-fold collapse,
//! and explicit `Tx::keep_on_screen` / `fold_hidden_above` preservation across same-frame
//! `RetainedRegion` splices.

use rune_motion::Spring;

use crate::el::{GrowthSpec, ScrollSpec, col, el, row};
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx, El, RetainedRegion, Tx};

#[test]
fn tall_fold_flipping_streaming_mid_open_at_pinned_end_never_blanks_viewport() {
    struct State {
        before_h: f32,
        open: bool,
        streaming: bool,
        body_h: f32,
        settled: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut group = col().key("group").w_full().child(
            el().key("hdr")
                .w_full()
                .h(28.0)
                .fill(Color::WHITE)
                .sticky_top(0.0),
        );
        if s.open {
            group = group.child(el().key("body").w_full().h(s.body_h).fill(Color::BLACK));
        }
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .children([
                el().key("before").w_full().h(s.before_h).fill(Color::WHITE),
                col()
                    .key("thought")
                    .w_full()
                    .fold_glide(Spring::new(0.20, 0.0))
                    .streaming(s.streaming)
                    .on_growth_settled(|st: &mut State| st.settled += 1)
                    .child(group),
                el().key("after").w_full().h(40.0).fill(Color::WHITE),
            ]);
        col()
            .key("scroll")
            .size(300.0, 600.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(stack)
    }

    for before_h in [620.0_f32, 160.0] {
        let mut rt = Runtime::new(
            State {
                before_h,
                open: false,
                streaming: false,
                body_h: 2472.0,
                settled: 0,
            },
            view,
            (300.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..4 {
            rt.frame(1.0 / 120.0);
        }
        rt.update(|s, _| s.open = true);
        let thought_id = rt
            .core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some("thought"))
            .unwrap()
            .id;
        let mut flipped = false;
        let mut grew = false;
        for f in 0..360 {
            rt.frame(1.0 / 120.0);
            if f == 24 {
                assert!(
                    rt.core().motion.grows[&thought_id].staged(),
                    "before_h={before_h}: expected active RideTo at frame 24",
                );
                rt.update(|s, _| s.streaming = true);
                flipped = true;
            } else if f == 36 && before_h == 160.0 && rt.core().motion.grows[&thought_id].staged() {
                rt.update(|s, _| s.body_h = 2496.0);
                grew = true;
            }
            let els = rt.elements();
            let hdr = els
                .iter()
                .find(|e| e.key.as_deref() == Some("hdr"))
                .unwrap();
            let body = els
                .iter()
                .find(|e| e.key.as_deref() == Some("body"))
                .unwrap();
            let after = els
                .iter()
                .find(|e| e.key.as_deref() == Some("after"))
                .unwrap();
            let body_bottom = body.rect[1] + body.rect[3];
            assert!(
                body_bottom >= after.rect[1] - 1.0,
                "before_h={before_h} frame={f}: body lifted above viewport bottom ({body_bottom} < {})",
                after.rect[1],
            );
            let slot_h = after.rect[1] - (hdr.rect[1] + hdr.rect[3]);
            if slot_h > 10.0 {
                assert!(
                    body.visible[3] > 0.5
                        && body.visible[1] + body.visible[3] >= after.rect[1] - 1.5,
                    "before_h={before_h} frame={f}: blank viewport gap (visible={:?}, after_y={})",
                    body.visible,
                    after.rect[1],
                );
            }
        }
        assert!(flipped);
        assert!(
            !rt.animating,
            "before_h={before_h}: expected fold open to settle within 3 s"
        );
        let g = &rt.core().motion.grows[&thought_id];
        let want_h = if grew { 2524.0 } else { 2500.0 };
        assert!(
            !g.staged() && g.paced(),
            "before_h={before_h}: expected settled Pace::Climbing: {g:?}"
        );
        assert!(
            (g.h - want_h).abs() <= 0.5 && g.lift() == 0.0,
            "before_h={before_h}: got {g:?}"
        );
        assert_eq!(
            rt.state.settled, 1,
            "before_h={before_h}: on_growth_settled must fire once"
        );
    }
}

#[test]
fn streaming_fold_collapse_settles_on_fold_spring_promptly() {
    struct State {
        open: bool,
        streaming: bool,
        body_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let h = if s.open { s.body_h } else { 28.0 };
        let thought = el()
            .key("thought")
            .w_full()
            .h(h)
            .fill(Color::BLACK)
            .fold_glide(Spring::new(0.20, 0.0))
            .streaming(s.streaming);
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .children([
                el().key("before").w_full().h(120.0),
                thought,
                el().key("after").w_full().h(40.0),
            ]);
        col()
            .key("scroll")
            .size(300.0, 900.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(stack)
    }

    let mut rt = Runtime::new(
        State {
            open: true,
            streaming: false,
            body_h: 2400.0,
        },
        view,
        (300.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..2 {
        rt.frame(1.0 / 120.0);
    }
    let thought_id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("thought"))
        .unwrap()
        .id;

    // Enable streaming and grow in a subsequent commit (the initial frame snaps via `restarted`,
    // which leaves `pace` at `Rest`) so `thought` is actively climbing under `Pace::Climbing`.
    rt.update(|s, _| {
        s.streaming = true;
        s.body_h = 2500.0;
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let climbing = &rt.core().motion.grows[&thought_id];
    assert!(
        climbing.paced() && climbing.moving(),
        "expected active Pace::Climbing before collapse: {climbing:?}",
    );

    rt.update(|s, _| {
        s.open = false;
        s.streaming = false;
    });
    let mut frames = 0usize;
    let mut near_secs = None;
    while frames < 240 {
        rt.frame(1.0 / 120.0);
        frames += 1;
        let g = &rt.core().motion.grows[&thought_id];
        if frames == 1 {
            assert!(
                !g.paced(),
                "collapse must clear Pace::Climbing on frame 1: {g:?}"
            );
        }
        if near_secs.is_none() && g.h <= 28.5 {
            near_secs = Some(frames as f32 / 120.0);
        }
        if !g.moving() {
            break;
        }
    }
    let near = near_secs.expect("collapse reached within 0.5 pt of target");
    let secs = frames as f32 / 120.0;
    // `Spring::new(0.20, 0.0)` over ~2,400 pt reaches 0.5 pt in ~0.35 s and full `SETTLE` in
    // ~0.43 s (versus > 3.5 s under `brake_rewrap`'s 690 pt/s cap).
    assert!(
        near < 0.40 && secs < 0.50,
        "streaming fold collapse took near={near:.3} s, settle={secs:.3} s",
    );
    let g = &rt.core().motion.grows[&thought_id];
    assert!(
        !g.moving() && !g.paced() && (g.h - 28.0).abs() <= 0.5,
        "got {g:?}",
    );
}

#[test]
fn sticky_fold_collapse_after_retained_splice_preserves_keep_on_screen() {
    struct State {
        extra_nodes: bool,
        open: bool,
        badge: RetainedRegion,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sidebar = s
            .badge
            .view("sidebar", |st: &State, _| {
                let mut wrap = col()
                    .key("side-wrap")
                    .size(80.0, 40.0)
                    .child(el().key("b0").size(80.0, 10.0));
                if st.extra_nodes {
                    wrap = wrap
                        .child(el().key("b1").size(80.0, 10.0))
                        .child(el().key("b2").size(80.0, 10.0));
                }
                wrap
            })
            .size(80.0, 40.0);
        let mut group = col().key("group").w_full().child(
            el().key("hdr")
                .w_full()
                .h(28.0)
                .fill(Color::WHITE)
                .sticky_top(0.0),
        );
        if s.open {
            group = group.child(
                col()
                    .key("steps")
                    .w_full()
                    .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))),
            );
        }
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .children([
                el().key("before").w_full().h(600.0),
                col()
                    .key("turn")
                    .w_full()
                    .fold_glide(Spring::new(0.20, 0.0))
                    .child(group),
                el().key("after").w_full().h(40.0),
            ]);
        let scroll = col()
            .key("scroll")
            .size(320.0, 260.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(stack);
        row()
            .key("root")
            .size(400.0, 260.0)
            .child(sidebar)
            .child(scroll)
    }

    let mut rt = Runtime::new(
        State {
            extra_nodes: false,
            open: true,
            badge: RetainedRegion::new(),
        },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let scroll_id = rt.core().tree.id_of_path("root/scroll").unwrap();
    let max = rt.core().scroll.scrolls[&scroll_id].max as f32;
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, max));
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let hdr = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("hdr"))
        .unwrap();
    assert!(
        hdr.stuck > 400.0,
        "expected hdr stuck at viewport top: {hdr:?}"
    );
    let hdr_idx0 = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("hdr"))
        .unwrap();

    // Splice `sidebar` before `scroll` so `tree.built` clears; under stable `SlotId`s `hdr`
    // retains its slot (`hdr_idx0`) instead of shifting by +2.
    rt.update_retained(|s, _| {
        s.extra_nodes = true;
        s.badge.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    rt.core_mut().commit.set_state_unchanged(true);
    rt.commit(&Tx::default());
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(!rt.core().tree.built);
    assert!(!rt.core().tree.built_compacted());
    assert_eq!(rt.core().tree.built_slot_cap(), rt.core().paint.drawn.len());
    assert_eq!(rt.core().tree.built_slot_cap(), rt.core().scroll.stuck.len());
    assert_eq!(
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some("hdr"))
            .unwrap(),
        hdr_idx0,
    );

    // Capturing explicit `keep_on_screen` and collapsing `turn` before the next paint must preserve
    // the sticky `Hold` and cut hidden height via `built_slot_of_id` rather than the shifted node index.
    let mut close_tx = Tx::default();
    close_tx.keep_on_screen("hdr");
    rt.core_mut().capture_keeps(&mut close_tx);
    let kept = rt
        .core()
        .scroll
        .requests
        .keeps()
        .find(|k| k.explicit)
        .expect("explicit keep preserved");
    let hold = kept
        .hold
        .as_ref()
        .expect("sticky Hold preserved across retained splice");
    assert!(
        hold.inset.abs() < 0.5,
        "expected inset near 0, got {}",
        hold.inset
    );

    rt.state.open = false;
    rt.core_mut().commit.dirty = true;
    rt.core_mut().commit.set_state_unchanged(false);
    rt.commit(&close_tx);
    let turn_id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("turn"))
        .unwrap()
        .id;
    let g = &rt.core().motion.grows[&turn_id];
    assert!(
        g.shutting_fold() && g.lift() > 400.0,
        "expected fold_hidden_above_tree cut via built_slot_of_id: {g:?}"
    );

    for _ in 0..180 {
        rt.frame(1.0 / 120.0);
    }
    assert!(
        !rt.animating,
        "collapsed fold must settle cleanly after retained splice"
    );
    let turn = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("turn"))
        .unwrap();
    assert!(
        (turn.rect[3] - 28.0).abs() <= 0.5,
        "expected collapsed turn height 28, got {}",
        turn.rect[3]
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosingKind {
    Streaming,
    Plain,
    Whole,
    Fold,
}

#[derive(Clone, Copy)]
struct ClosingThoughtState {
    before_h: f32,
    thought_h: f32,
    show_thought: bool,
    show_group: bool,
    kind: ClosingKind,
    streaming_active: bool,
    virtualized: bool,
}

fn closing_thought_view(s: &ClosingThoughtState, _: &mut Cx<ClosingThoughtState>) -> El {
    let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
    if s.virtualized {
        stack = stack.virtualize(40.0);
    }
    stack = stack.child(el().key("before").w_full().h(s.before_h).fill(Color::WHITE));
    if s.show_thought {
        let mut th = col()
            .key("thought")
            .w_full()
            .child(el().key("thought-body").w_full().h(s.thought_h).fill(Color::BLACK));
        th = match s.kind {
            ClosingKind::Streaming => th.streaming(s.streaming_active),
            ClosingKind::Plain => th,
            ClosingKind::Whole => th.arrives_whole(),
            ClosingKind::Fold => th.fold_glide(Spring::new(0.20, 0.0)),
        };
        stack = stack.child(th);
    }
    if s.show_group {
        stack = stack.child(
            el().key("group")
                .w_full()
                .h(28.0)
                .fold_glide(Spring::new(0.32, 0.0))
                .fill(Color::WHITE),
        );
    }
    stack = stack.child(el().key("working").w_full().h(40.0).fill(Color::WHITE));
    col()
        .key("scroll")
        .size(400.0, 800.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(stack)
}

#[test]
fn unmounted_tall_thought_at_pinned_end_collapses_on_spring_without_blank_void() {
    let cases = [100.0_f32, 600.0, 3_000.0, 15_000.0, 50_000.0];
    for &dh in &cases {
        for &fps in &[60.0_f64, 120.0, 165.0] {
            for &scale in &[1.0_f32, 1.25, 2.0] {
                let mut rt = Runtime::new(
                    ClosingThoughtState {
                        before_h: 2_000.0,
                        thought_h: dh,
                        show_thought: true,
                        show_group: false,
                        kind: ClosingKind::Streaming,
                        streaming_active: false,
                        virtualized: true,
                    },
                    closing_thought_view,
                    (400.0, 800.0),
                    Env::new(true, scale),
                );
                rt.frame(0.0);
                rt.frame(1.0 / fps);
                // Activate streaming pace on a subsequent commit, matching a live thinking row.
                rt.update(|s, _| {
                    s.streaming_active = true;
                    s.thought_h = dh + 20.0;
                });
                rt.frame(1.0 / fps);
                let thought_id = rt
                    .core()
                    .tree
                    .iter_nodes()
                    .find(|n| n.key.as_deref() == Some("thought"))
                    .unwrap()
                    .id;
                assert!(rt.core().motion.grows[&thought_id].paced());
                let pre_els = rt.elements();
                let working_y0 = pre_els
                    .iter()
                    .find(|e| e.key.as_deref() == Some("working"))
                    .unwrap()
                    .rect[1];
                let before_bot0 = pre_els
                    .iter()
                    .find(|e| e.key.as_deref() == Some("before"))
                    .map(|e| e.rect[1] + e.rect[3]);

                // Tool arrives and absorbs the live thinking row (uninked live tail: no 0.15 s hold).
                rt.core_mut().motion.motion_needs_cause = true;
                rt.update(|s, tx| {
                    s.show_thought = false;
                    tx.grow_visible_tail("stack");
                });
                rt.frame(0.0);

                let mut prev_h = rt.core().motion.grows.get(&thought_id).map_or(0.0, |g| g.h);
                assert!(
                    prev_h <= 761.0,
                    "dh={dh} fps={fps} scale={scale}: offscreen height not cut: h={prev_h}",
                );
                let mut frames = 0usize;
                let mut near_ms = None;
                let mut blank_frames = 0usize;
                let mut peak_v = 0.0_f32;
                let mut max_drift_px = 0.0_f32;
                let max_frames = (fps * 1.5) as usize;
                while frames < max_frames {
                    rt.frame(1.0 / fps);
                    frames += 1;
                    let (h, v) = rt
                        .core()
                        .motion
                        .grows
                        .get(&thought_id)
                        .map_or((0.0, 0.0), |g| (g.h, g.v));
                    assert!(
                        h <= prev_h + 1e-4 && h >= 0.0,
                        "dh={dh} fps={fps} scale={scale} f={frames}: non-monotone {prev_h} -> {h}",
                    );
                    if h > 760.5 {
                        blank_frames += 1;
                    }
                    peak_v = peak_v.max(v.abs());
                    if near_ms.is_none() && h <= 0.5 {
                        near_ms = Some(frames as f64 * 1000.0 / fps);
                    }
                    let els = rt.elements();
                    let wy = els
                        .iter()
                        .find(|e| e.key.as_deref() == Some("working"))
                        .unwrap()
                        .rect[1];
                    max_drift_px = max_drift_px.max((wy - working_y0).abs() * scale);
                    if frames == 1 && dh <= 600.0 && let Some(b0) = before_bot0 {
                        let b1 = els
                            .iter()
                            .find(|e| e.key.as_deref() == Some("before"))
                            .map(|e| e.rect[1] + e.rect[3])
                            .unwrap();
                        assert!(
                            (b1 - b0).abs() < 40.0,
                            "dh={dh} fps={fps} scale={scale}: visible row above teleported {b0} -> {b1}",
                        );
                    }
                    prev_h = h;
                    if !rt.core().motion.grows.contains_key(&thought_id) {
                        break;
                    }
                }
                let settle_ms = frames as f64 * 1000.0 / fps;
                assert!(
                    !rt.core().motion.grows.contains_key(&thought_id) && settle_ms < 850.0,
                    "dh={dh} fps={fps} scale={scale}: did not settle quickly ({settle_ms:.1} ms, h={prev_h})",
                );
                assert_eq!(blank_frames, 0, "dh={dh} fps={fps} scale={scale}: blank_frames={blank_frames}");
                // `scroll/drawn.rs` quantizes the drawn scroll offset to 1/64 device px (0.015625 px).
                assert!(
                    max_drift_px <= 1.0 / 64.0 + 1e-3,
                    "dh={dh} fps={fps} scale={scale}: working drifted by {max_drift_px:.4} px",
                );
                assert_eq!(rt.scroll_pinned("scroll"), Some(true));
                let (_, off) = rt.scroll_offset_f64("scroll").unwrap();
                let (_, max) = rt.scroll_max_f64("scroll").unwrap();
                assert!((max - off).abs() <= 1e-6, "dh={dh} fps={fps} scale={scale}: off={off} max={max}");
                if fps == 120.0 {
                    println!(
                        "AFTER_STREAM dh={dh:.0} scale={scale} near_ms={:.0} settle_ms={settle_ms:.0} frames={frames} blank={blank_frames} peak_v={peak_v:.0} drift_px={max_drift_px:.4}",
                        near_ms.unwrap_or(settle_ms),
                    );
                }
            }
        }
    }
}

#[test]
fn unmounted_tall_row_variants_inked_hold_reversal_short_and_reduced_motion() {
    // Sibling kinds (plain carrying-tail, arrives_whole commentary, fold_glide) + inked 0.15 s hold
    // with a newly arriving 28 pt tool group row.
    for kind in [ClosingKind::Streaming, ClosingKind::Plain, ClosingKind::Whole, ClosingKind::Fold] {
        let mut rt = Runtime::new(
            ClosingThoughtState {
                before_h: 2_000.0,
                thought_h: 15_000.0,
                show_thought: true,
                show_group: false,
                kind,
                streaming_active: kind == ClosingKind::Streaming,
                virtualized: true,
            },
            closing_thought_view,
            (400.0, 800.0),
            Env::new(true, 1.25),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        let thought_id = rt
            .core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some("thought"))
            .unwrap()
            .id;
        let working_y0 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("working"))
            .unwrap()
            .rect[1];
        rt.core_mut().motion.motion_needs_cause = true;
        rt.update(|s, tx| {
            s.show_thought = false;
            s.show_group = true;
            tx.grow_visible_tail_with_ink("stack");
        });

        let mut frames = 0usize;
        let mut prev_h = rt.core().motion.grows.get(&thought_id).map_or(0.0, |g| g.h);
        let mut max_drift_px = 0.0_f32;
        while frames < 180 {
            rt.frame(1.0 / 120.0);
            frames += 1;
            let h = rt.core().motion.grows.get(&thought_id).map_or(0.0, |g| g.h);
            assert!(h <= prev_h + 1e-4 && h >= 0.0, "kind={kind:?}: {prev_h} -> {h}");
            if kind != ClosingKind::Fold && frames <= 10 {
                // During the 0.15 s fade hold, the lifted exiting row keeps its cut height.
                assert!((h - 760.0).abs() <= 1.0, "kind={kind:?} f={frames}: h={h}");
            }
            let wy = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("working"))
                .unwrap()
                .rect[1];
            max_drift_px = max_drift_px.max((wy - working_y0).abs() * 1.25);
            prev_h = h;
            if !rt.core().motion.grows.contains_key(&thought_id) {
                break;
            }
        }
        let settle_ms = frames as f32 * 1000.0 / 120.0;
        let limit_ms = if kind == ClosingKind::Fold { 550.0 } else { 1_000.0 };
        assert!(
            !rt.core().motion.grows.contains_key(&thought_id) && settle_ms < limit_ms,
            "kind={kind:?}: took {settle_ms:.1} ms",
        );
        assert!(
            max_drift_px <= 1.0 / 64.0 + 1e-3,
            "kind={kind:?}: working drifted {max_drift_px:.4} px",
        );
        println!("AFTER_VARIANT kind={kind:?} settle_ms={settle_ms:.0} frames={frames} drift_px={max_drift_px:.4}");
    }

    // Short content above (crosses zero overflow) settles cleanly at offset 0.
    let mut short = Runtime::new(
        ClosingThoughtState {
            before_h: 200.0,
            thought_h: 15_000.0,
            show_thought: true,
            show_group: false,
            kind: ClosingKind::Fold,
            streaming_active: false,
            virtualized: false,
        },
        closing_thought_view,
        (400.0, 800.0),
        Env::new(true, 1.0),
    );
    short.frame(0.0);
    short.frame(1.0 / 120.0);
    short.update(|s, _| s.show_thought = false);
    for _ in 0..120 {
        short.frame(1.0 / 120.0);
    }
    assert_eq!(short.scroll_offset_f64("scroll").unwrap().1, 0.0);
    assert_eq!(short.scroll_max_f64("scroll").unwrap().1, 0.0);

    // Mid-flight resurrection (re-inserting a closing fold row) recovers cleanly to full height.
    let mut rev = Runtime::new(
        ClosingThoughtState {
            before_h: 2_000.0,
            thought_h: 600.0,
            show_thought: true,
            show_group: false,
            kind: ClosingKind::Fold,
            streaming_active: false,
            virtualized: false,
        },
        closing_thought_view,
        (400.0, 800.0),
        Env::new(true, 1.0),
    );
    rev.frame(0.0);
    rev.frame(1.0 / 120.0);
    rev.update(|s, _| s.show_thought = false);
    for _ in 0..8 {
        rev.frame(1.0 / 120.0);
    }
    rev.update(|s, _| s.show_thought = true);
    for _ in 0..120 {
        rev.frame(1.0 / 120.0);
    }
    let th = rev.elements().into_iter().find(|e| e.key.as_deref() == Some("thought")).unwrap();
    assert!((th.rect[3] - 600.0).abs() <= 0.5, "got {}", th.rect[3]);

    // Reduced motion removes a 15,000 pt row immediately with no closing track.
    let mut rm = Runtime::new(
        ClosingThoughtState {
            before_h: 2_000.0,
            thought_h: 15_000.0,
            show_thought: true,
            show_group: false,
            kind: ClosingKind::Streaming,
            streaming_active: true,
            virtualized: true,
        },
        closing_thought_view,
        (400.0, 800.0),
        Env::new(true, 1.0),
    );
    rm.set_system_reduced_motion(true);
    rm.core_mut().motion.motion_needs_cause = true;
    rm.frame(0.0);
    let rm_id = rm.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("thought")).unwrap().id;
    rm.update(|s, tx| {
        s.show_thought = false;
        tx.grow_visible_tail_with_ink("stack");
    });
    rm.frame(0.0);
    assert!(!rm.core().motion.grows.contains_key(&rm_id));
}
