//! Regression tests verifying that rebuilding around an [`El::live_text_reflow`] label preserves
//! the commit's own ancestor `prop::FRAME` springs while genuine `LiveText::set_instant` calls
//! continue to snap the label's reflow chain in one frame.

use rune_motion::{NodeId, prop};

use crate::color::Color;
use crate::el::{col, el, row, text};
use crate::{Cx, El, Env, LiveText, Runtime, TextStyle};

const BAR_BG: Color = Color { r: 0.16, g: 0.19, b: 0.24, a: 1.0 };
const PILL_BG: Color = Color { r: 0.2, g: 0.24, b: 0.3, a: 1.0 };
const INK: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const BADGE: Color = Color { r: 0.35, g: 0.65, b: 0.95, a: 1.0 };
const DT: f64 = 1.0 / 60.0;

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
        .id
}

fn assert_rect_eq(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 1e-3,
            "{label} rect[{i}] mismatch: actual={actual:?}, expected={expected:?}"
        );
    }
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    let mut frames = 0;
    while frames < max_frames {
        frames += 1;
        if !rt.frame(DT) {
            break;
        }
    }
    frames
}

#[test]
fn rebuild_around_unchanged_live_text_reflow_preserves_ancestor_frame_springs() {
    struct S {
        status: LiveText,
        expanded: bool,
        reflow: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let lbl = text("Idle").key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
        let lbl = if s.reflow { lbl.live_text_reflow(&s.status) } else { lbl.live_text(&s.status) };
        let bar = row()
            .key("bar")
            .w(if s.expanded { 588.0 } else { 120.0 })
            .h(36.0)
            .px(10.0)
            .gap(8.0)
            .fill(BAR_BG)
            .child(lbl)
            .child(el().grow(1.0))
            .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
        col().w(800.0).h(120.0).child(bar)
    }

    let status_r = LiveText::new("Idle");
    let status_p = LiveText::new("Idle");
    let mut rt_reflow = Runtime::new(
        S { status: status_r.clone(), expanded: false, reflow: true },
        view,
        (800.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut rt_plain = Runtime::new(
        S { status: status_p.clone(), expanded: false, reflow: false },
        view,
        (800.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_reflow.set_system_reduced_motion(false);
    rt_plain.set_system_reduced_motion(false);
    rt_reflow.frame(0.0);
    rt_plain.frame(0.0);
    assert!((rect_of(&rt_reflow, "bar")[2] - 120.0).abs() < 1e-3);
    assert_rect_eq(rect_of(&rt_reflow, "bar"), rect_of(&rt_plain, "bar"), "initial bar");

    // Expanding the bar around an unchanged `live_text_reflow` label must animate smoothly,
    // matching plain `live_text` frame-for-frame for both the bar and its other child.
    rt_reflow.update(|s, tx| {
        s.expanded = true;
        tx.animated();
    });
    rt_plain.update(|s, tx| {
        s.expanded = true;
        tx.animated();
    });

    let mut frames = 0usize;
    for f in 0..180 {
        let anim_r = rt_reflow.frame(DT);
        let anim_p = rt_plain.frame(DT);
        assert_eq!(anim_r, anim_p, "expand frame {f}: animating flag must match plain live_text");
        let bar_r = rect_of(&rt_reflow, "bar");
        let bar_p = rect_of(&rt_plain, "bar");
        if f == 0 {
            assert!(anim_r, "expand frame 0 must animate");
            assert!(
                bar_r[2] > 120.0 + 1.0 && bar_r[2] < 588.0 - 1.0,
                "expand frame 0 width must be strictly between 120 and 588, got {}",
                bar_r[2]
            );
            let bar_id = node_id(&rt_reflow, "bar");
            assert!(
                rt_reflow.core().scene.store().is_animating(bar_id, prop::FRAME),
                "bar prop::FRAME spring must remain active on frame 0"
            );
        }
        assert_rect_eq(bar_r, bar_p, &format!("expand frame {f} bar"));
        assert_rect_eq(
            rect_of(&rt_reflow, "badge"),
            rect_of(&rt_plain, "badge"),
            &format!("expand frame {f} badge"),
        );
        frames += 1;
        if !anim_r {
            break;
        }
    }
    assert!(frames > 2, "bar expansion must take multiple frames, got {frames}");
    assert!((rect_of(&rt_reflow, "bar")[2] - 588.0).abs() < 0.5);

    // Even after a prior `set_instant` leaves the source in instant mode, a subsequent rebuild
    // shrinking the bar back must still animate smoothly without snapping.
    assert!(status_r.set_instant("Ready"));
    assert!(status_p.set_instant("Ready"));
    assert!(!rt_reflow.frame(DT));
    assert!(!rt_plain.frame(DT));

    rt_reflow.update(|s, tx| {
        s.expanded = false;
        tx.animated();
    });
    rt_plain.update(|s, tx| {
        s.expanded = false;
        tx.animated();
    });
    assert!(rt_reflow.frame(DT), "shrink frame 0 must animate");
    assert!(rt_plain.frame(DT));
    let shrink_bar_r = rect_of(&rt_reflow, "bar");
    assert!(
        shrink_bar_r[2] > 120.0 + 1.0 && shrink_bar_r[2] < 588.0 - 1.0,
        "shrink frame 0 width must be strictly between 120 and 588, got {}",
        shrink_bar_r[2]
    );
    assert!(rt_reflow.core().scene.store().is_animating(node_id(&rt_reflow, "bar"), prop::FRAME));
    assert_rect_eq(shrink_bar_r, rect_of(&rt_plain, "bar"), "shrink frame 0 bar");
    assert_rect_eq(rect_of(&rt_reflow, "badge"), rect_of(&rt_plain, "badge"), "shrink frame 0 badge");
}

#[test]
fn set_instant_after_rebuild_still_snaps_reflow_chain_and_sibling() {
    struct S {
        status: LiveText,
        expanded: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let lbl = text("Idle")
            .key("lbl")
            .font(TextStyle::new(13.0, 400.0))
            .color(INK)
            .live_text_reflow(&s.status);
        let pill = row().key("pill").px(8.0).fill(PILL_BG).child(lbl);
        let bar = row()
            .key("bar")
            .w(if s.expanded { 588.0 } else { 200.0 })
            .h(36.0)
            .px(10.0)
            .gap(8.0)
            .fill(BAR_BG)
            .child(pill)
            .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
        col().w(800.0).h(120.0).child(bar)
    }

    let status = LiveText::new("Idle");
    let mut rt = Runtime::new(
        S { status: status.clone(), expanded: false },
        view,
        (800.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.expanded = true;
        tx.animated();
    });
    assert!(rt.frame(DT), "bar rebuild must animate");
    assert!(rt.core().scene.store().is_animating(node_id(&rt, "bar"), prop::FRAME));
    assert!(settle(&mut rt, 180) > 1, "bar rebuild must take multiple frames to settle");

    let pill_w0 = rect_of(&rt, "pill")[2];
    let badge_x0 = rect_of(&rt, "badge")[0];
    let commits0 = rt.stats.commits;

    // `set_instant` after the rebuild still lands the reflow and sibling shift in one frame.
    assert!(status.set_instant("Agent inspecting"));
    assert!(!rt.frame(DT), "set_instant after rebuild must land in one frame");
    assert_eq!(rt.stats.commits, commits0);
    let pill_w1 = rect_of(&rt, "pill")[2];
    let badge_x1 = rect_of(&rt, "badge")[0];
    assert!(pill_w1 > pill_w0 + 20.0, "pill must grow: {pill_w0} -> {pill_w1}");
    assert!(
        ((badge_x1 - badge_x0) - (pill_w1 - pill_w0)).abs() < 0.5,
        "sibling must shift with pill in one frame: pill {pill_w0}->{pill_w1}, badge {badge_x0}->{badge_x1}"
    );

    // Mid-flight snap after rebuild: `set` starts a spring, `set_instant` of the same words snaps it.
    assert!(status.set("Idle"));
    assert!(rt.frame(DT), "set must start a spring");
    let mid_w = rect_of(&rt, "pill")[2];
    assert!(mid_w > pill_w0 + 1.0 && mid_w < pill_w1 - 1.0, "expected mid-flight width, got {mid_w}");
    assert!(status.set_instant("Idle"), "set_instant after set must wake to snap");
    assert!(!rt.frame(DT), "mid-flight set_instant must snap immediately");
    assert!((rect_of(&rt, "pill")[2] - pill_w0).abs() < 0.01);
    assert!((rect_of(&rt, "badge")[0] - badge_x0).abs() < 0.01);
}

#[test]
fn set_during_rebuild_springs_and_later_set_instant_same_text_snaps() {
    struct S {
        status: LiveText,
        tick: u32,
    }
    fn build(label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let bar = row()
            .key("bar")
            .px(10.0)
            .gap(8.0)
            .fill(BAR_BG)
            .child(lbl)
            .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
        row().w(800.0).h(120.0).child(bar)
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let _tick = s.tick;
        build("Idle", Some(&s.status))
    }
    fn ref_view(s: &String, _: &mut Cx<String>) -> El {
        build(s, None)
    }

    let mut ref_rt = Runtime::new("Agent inspecting".to_owned(), ref_view, (800.0, 120.0), Env::new(true, 1.0));
    ref_rt.frame(0.0);
    let want_bar_w = rect_of(&ref_rt, "bar")[2];
    let want_badge_x = rect_of(&ref_rt, "badge")[0];

    let status = LiveText::new("Idle");
    let mut rt = Runtime::new(S { status: status.clone(), tick: 0 }, view, (800.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let bar_w0 = rect_of(&rt, "bar")[2];
    assert!(want_bar_w > bar_w0 + 20.0, "expected growing bar width: {bar_w0} -> {want_bar_w}");

    // `LiveText::set` during an animated rebuild must spring smoothly rather than snap on attach.
    rt.update(|s, tx| {
        s.tick += 1;
        assert!(s.status.set("Agent inspecting"));
        tx.animated();
    });
    assert!(rt.frame(DT), "set during rebuild must animate");
    let bar_w1 = rect_of(&rt, "bar")[2];
    assert!(
        bar_w1 > bar_w0 + 1.0 && bar_w1 < want_bar_w - 1.0,
        "bar width on frame 0 must be strictly between {bar_w0} and {want_bar_w}, got {bar_w1}"
    );
    let bar_id = node_id(&rt, "bar");
    assert!(rt.core().scene.store().is_animating(bar_id, prop::FRAME));

    // A later `set_instant` with the same words must snap the label's chain immediately.
    assert!(status.set_instant("Agent inspecting"), "set_instant of same words after set must wake");
    assert!(!rt.frame(DT), "set_instant of same words must snap the label's chain in one frame");
    assert!(!rt.core().scene.store().is_animating(bar_id, prop::FRAME));
    assert!((rect_of(&rt, "bar")[2] - want_bar_w).abs() < 0.5);
    assert!((rect_of(&rt, "badge")[0] - want_badge_x).abs() < 0.5);
}
