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
            .nodes
            .iter()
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
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let h = if s.open { 2500.0 } else { 28.0 };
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
            streaming: true,
        },
        view,
        (300.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
    }
    let thought_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("thought"))
        .unwrap()
        .id;
    assert!(rt.core().motion.grows[&thought_id].paced());

    rt.update(|s, _| {
        s.open = false;
        s.streaming = false;
    });
    let mut frames = 0usize;
    while frames < 240 {
        rt.frame(1.0 / 120.0);
        frames += 1;
        if !rt.core().motion.grows[&thought_id].moving() {
            break;
        }
    }
    let secs = frames as f32 / 120.0;
    assert!(
        secs < 0.55,
        "streaming fold collapse took {secs:.3} s (expected < 0.55 s on 0.20 s fold spring)",
    );
    let g = &rt.core().motion.grows[&thought_id];
    assert!(
        !g.moving() && !g.paced() && (g.h - 28.0).abs() <= 0.5,
        "got {g:?}"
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
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("hdr"))
        .unwrap();

    // Splice `sidebar` before `scroll` so `scroll` shifts by +2 indices and `tree.built` clears.
    rt.update_retained(|s, _| {
        s.extra_nodes = true;
        s.badge.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    rt.core_mut().commit.set_state_unchanged(true);
    rt.commit(&Tx::default());
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(!rt.core().tree.built);
    assert_eq!(rt.core().tree.built_ids.len(), rt.core().paint.drawn.len());
    assert_eq!(rt.core().tree.built_ids.len(), rt.core().scroll.stuck.len());
    assert_eq!(
        rt.core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("hdr"))
            .unwrap(),
        hdr_idx0 + 2,
    );

    // Capturing explicit `keep_on_screen` and collapsing `turn` before the next paint must preserve
    // the sticky `Hold` and cut hidden height via `built_ids` rather than the shifted node index.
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
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("turn"))
        .unwrap()
        .id;
    let g = &rt.core().motion.grows[&turn_id];
    assert!(
        g.shutting_fold() && g.lift() > 400.0,
        "expected fold_hidden_above cut via built_ids: {g:?}"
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
