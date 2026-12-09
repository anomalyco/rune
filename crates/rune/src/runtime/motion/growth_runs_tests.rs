#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, GrowthSpec, ScrollSpec, col, el};
use crate::motion_gate::Run;
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx, Spring};

/// Consecutive `fold_glide` rows mounted together on a `0-dt` timer `poll` form one `GrowthRun`.
/// Neither the first row starting from `h == 0.0` after the `0-dt` draw nor subsequent rows
/// crossing from `h == 0.0` at each seam may drop the hunk's bottom feather for a frame.
#[test]
fn growth_run_keeps_feather_mask_on_zero_dt_mount_and_across_row_seams() {
    fn view(mounted: &bool, _: &mut Cx<bool>) -> El {
        let mut stack = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("head").w_full().h(40.0).fill(Color::WHITE));
        if *mounted {
            for k in 0..3 {
                stack = stack.child(
                    el()
                        .key(format!("hunk-{k}"))
                        .w_full()
                        .h(30.0)
                        .fill(Color::WHITE)
                        .fold_glide(Spring::new(0.26, 0.0))
                        .fold_feather(10.0),
                );
            }
        }
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(false, view, (240.0, 220.0), Env::new(true, 2.0));
    rt.poll = Some(|mounted, t, tx| {
        if t < 0.10 {
            if t == 0.0 {
                tx.wake_after(std::time::Duration::from_millis(100));
            }
            return false;
        }
        if *mounted {
            return false;
        }
        *mounted = true;
        tx.grow_visible_tail("rows");
        true
    });

    let mut run = Run::new(rt, 120.0);
    while !run.rt.state {
        assert!(run.rt.t < 0.25, "poll did not fire");
        run.step();
    }

    let stack_id = run.rt.tree.nodes.iter().find(|n| n.named("rows")).unwrap().id;
    assert!(
        !run.rt.motion.stacks[&stack_id].runs.is_empty(),
        "consecutive fold_glide rows must link into a GrowthRun"
    );

    let ids: [NodeId; 3] = std::array::from_fn(|k| {
        let name = format!("hunk-{k}");
        run.rt.tree.nodes.iter().find(|n| n.named(&name)).unwrap().id
    });

    let mut prev_h = [0.0_f32; 3];
    let mut seam_crossed = [false; 3];
    for step in 0..90 {
        run.rt.frame(1.0 / 120.0);
        let hs: [f32; 3] = std::array::from_fn(|k| run.rt.motion.grows[&ids[k]].h);
        let masks: [f32; 3] = std::array::from_fn(|k| run.rt.motion.grows[&ids[k]].mask);
        let total: f32 = hs.iter().sum();

        for k in 0..3 {
            if prev_h[k] <= 1e-4 && hs[k] > 1e-4 && hs[k] < 29.9 {
                seam_crossed[k] = true;
                let idx = run.rt.tree.node_index[&ids[k]];
                let feather = run.rt.core().growth_feather(idx);
                assert!(
                    masks[k] > 0.5 && feather > 1.0,
                    "step {step} row hunk-{k} starting from zero height must keep its feather (mask={}, feather={feather}, hs={hs:?})",
                    masks[k],
                );
            }
        }
        if (0.5..88.0).contains(&total) && hs.iter().any(|&h| h > 1e-4 && h < 29.999) {
            let active_mask = masks.into_iter().fold(0.0_f32, f32::max);
            assert!(
                active_mask > 0.1,
                "step {step} total={total}: active GrowthRun edge lost its feather ({masks:?}, hs={hs:?})"
            );
        }
        prev_h = hs;
    }
    assert_eq!(seam_crossed, [true, true, true], "all 3 hunk rows must cross from h == 0 under a feather");
}

/// When a streaming commentary row is superseded mid-climb by a newly mounted tool row below it,
/// the tool row holds at zero height until the commentary row finishes revealing its lower edge
/// so a fully opaque tool row never appears underneath half-clipped commentary text.
#[test]
fn successor_fold_row_waits_for_superseded_streaming_row_before_opening() {
    #[derive(Default)]
    struct State {
        step: u8,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("prompt").w_full().h(42.0).fill(Color::WHITE));
        if s.step >= 1 {
            stack = stack.child(
                el()
                    .key("commentary")
                    .w_full()
                    .h(48.0)
                    .fill(Color::WHITE)
                    .streaming(s.step == 1),
            );
        }
        if s.step >= 2 {
            stack = stack.child(
                el()
                    .key("tool")
                    .w_full()
                    .h(36.0)
                    .fill(Color::WHITE)
                    .fold_glide(Spring::new(0.22, 0.0))
                    .fold_feather(10.0),
            );
        }
        stack = stack.child(el().key("tail").w_full().h(36.0).fill(Color::WHITE));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(State { step: 0 }, view, (360.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Mount streaming commentary row and advance only 2 frames (still mid-climb, h << 48).
    rt.update(|s, tx| {
        s.step = 1;
        tx.grow_visible_tail("rows");
    });
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    // Mount tool row immediately below while flipping commentary.streaming -> false.
    rt.update(|s, tx| {
        s.step = 2;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);
    let comm_id = rt.tree.nodes.iter().find(|n| n.named("commentary")).unwrap().id;
    let tool_id = rt.tree.nodes.iter().find(|n| n.named("tool")).unwrap().id;
    assert!(rt.motion.grows[&comm_id].h < 36.0, "commentary must still be mid-climb");

    let mut saw_hold = false;
    for frame in 0..90 {
        rt.frame(1.0 / 120.0);
        let ch = rt.motion.grows[&comm_id].h;
        let th = rt.motion.grows[&tool_id].h;
        if ch + 1.0 < 48.0 {
            saw_hold = true;
            assert!(
                th <= 1e-4,
                "frame {frame}: tool row opened (h={th}) while commentary above was still clipped at {ch}/48"
            );
        }
    }
    assert!(saw_hold, "must observe frames where commentary is finishing before tool opens");
    assert_eq!(rt.motion.grows[&comm_id].h, 48.0);
    assert_eq!(rt.motion.grows[&tool_id].h, 36.0);
}