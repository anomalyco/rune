#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::el::{El, GrowthSpec, ScrollSpec, col, el, row};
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

    let stack_id = run.rt.tree.iter_nodes().find(|n| n.named("rows")).unwrap().id;
    assert!(
        !run.rt.motion.stacks[&stack_id].runs.is_empty(),
        "consecutive fold_glide rows must link into a GrowthRun"
    );

    let ids: [NodeId; 3] = std::array::from_fn(|k| {
        let name = format!("hunk-{k}");
        run.rt.tree.iter_nodes().find(|n| n.named(&name)).unwrap().id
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
                let idx = run.rt.tree.node_index.get(&ids[k]).expect("node not indexed");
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

    // Mount tool row immediately below (no dummy tail row below "tool") while flipping
    // commentary.streaming -> false.
    rt.update(|s, tx| {
        s.step = 2;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);
    let comm_id = rt.tree.iter_nodes().find(|n| n.named("commentary")).unwrap().id;
    let tool_id = rt.tree.iter_nodes().find(|n| n.named("tool")).unwrap().id;
    assert!(rt.motion.grows[&comm_id].h < 36.0, "commentary must still be mid-climb");
    assert!(
        rt.motion.grows[&comm_id].superseded(),
        "commentary above waiting zero-height tool row must mark superseded == true"
    );

    let mut saw_hold = false;
    for frame in 0..90 {
        rt.frame(1.0 / 120.0);
        let comm = &rt.motion.grows[&comm_id];
        let ch = comm.h;
        let th = rt.motion.grows[&tool_id].h;
        if ch + 1.0 < 48.0 {
            saw_hold = true;
            assert!(
                comm.superseded(),
                "frame {frame}: commentary must stay superseded while tool waits at h={th}"
            );
            assert!(
                th <= 1e-4,
                "frame {frame}: tool row opened (h={th}) while commentary above was still clipped at {ch}/48"
            );
        }
    }
    assert!(saw_hold, "must observe frames where commentary is finishing before tool opens");
    assert!(!rt.motion.grows[&comm_id].superseded());
    assert_eq!(rt.motion.grows[&comm_id].h, 48.0);
    assert_eq!(rt.motion.grows[&tool_id].h, 36.0);
}

/// When the actual last row in a stack finishes streaming with no waiting successor row below it,
/// `tracks.rs` keeps `superseded = false` so landing eases smoothly with zero velocity spike.
#[test]
fn last_streaming_row_lands_with_superseded_false_and_no_velocity_spike() {
    struct State {
        h: f32,
        streaming: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let edge = crate::growth::StreamEdge {
            mask_max: 24.0,
            shrink: 240.0,
            line_lag: false,
            trail: 18.0,
            accel: 1100.0,
            ..crate::growth::edge::FEATHER
        };
        let stack = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec { edge, ..GrowthSpec::default() })
            .child(el().key("prompt").w_full().h(42.0).fill(Color::WHITE))
            .child(el().key("commentary").w_full().h(s.h).fill(Color::WHITE).streaming(s.streaming));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(State { h: 48.0, streaming: true }, view, (360.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let comm_id = rt.tree.iter_nodes().find(|n| n.named("commentary")).unwrap().id;

    let mut prev_v = 0.0_f32;
    for wrap in 1..=6 {
        rt.update(|s, tx| {
            s.h = 48.0 + wrap as f32 * 22.4;
            tx.grow_visible_tail("rows");
        });
        for _ in 0..14 {
            let h0 = rt.motion.grows[&comm_id].h;
            rt.frame(1.0 / 120.0);
            prev_v = (rt.motion.grows[&comm_id].h - h0) * 120.0;
        }
    }

    let v_at_end = prev_v;
    rt.update(|s, _| s.streaming = false);
    let mut max_land_v = 0.0_f32;
    for _ in 0..120 {
        if !rt.motion.grows[&comm_id].moving() {
            break;
        }
        let h0 = rt.motion.grows[&comm_id].h;
        rt.frame(1.0 / 120.0);
        assert!(
            !rt.motion.grows[&comm_id].superseded(),
            "actual last row with no successor must never mark superseded == true"
        );
        let v = (rt.motion.grows[&comm_id].h - h0) * 120.0;
        max_land_v = max_land_v.max(v);
    }
    assert!(!rt.motion.grows[&comm_id].moving());
    assert!(
        max_land_v <= v_at_end + 12.0,
        "last-row end-of-stream must not spike velocity ({v_at_end} -> {max_land_v})"
    );
}

#[test]
fn growth_run_handles_unmounted_head_vanished_row_and_shutting_velocity_handoff() {
    use crate::growth::{FoldGlide, GrowTrack, substeps};
    use rune_motion::NodeId;

    let id = |n: u64| NodeId(n);
    let fold_kind = Some((FoldGlide { spring: Spring::new(0.26, 0.0), feather: Some(10.0) }, f32::INFINITY));

    // 1. Unmounted `first` row in a waiting `GrowthRun` must not deadlock on an unrelated paced row.
    let (paced_id, r0, r1) = (id(10), id(20), id(21));
    let mut grows = HashMap::default();
    let mut paced = GrowTrack::settled(10.0);
    paced.set_kind(true, false, None);
    paced.retarget(80.0);
    paced.set_kind(false, false, None);
    grows.insert(paced_id, paced);
    for r in [r0, r1] {
        let mut g = GrowTrack::settled(0.0);
        g.set_kind(false, false, fold_kind);
        g.retarget(30.0);
        grows.insert(r, g);
    }
    let mut stack = Stack::default();
    stack.order = vec![r1, paced_id]; // `r0` (`first`) is absent; `paced_id` is below `r1`
    stack.runs.push(GrowthRun::link(&[r0, r1], &grows).unwrap());
    let (_, grown) = tracks::MotionState::step_growth_runs(
        &mut stack,
        &mut grows,
        substeps(1.0 / 60.0),
        GrowthSpec::default(),
    );
    assert!(grown > 0.0, "unmounted head row must not deadlock GrowthRun at h == 0");

    // 2. Opening `GrowthRun` breaks when a middle row vanishes from `grows` and `order`.
    let (a0, a1, a2) = (id(30), id(31), id(32));
    let mut open_grows = HashMap::default();
    for r in [a0, a1, a2] {
        let mut g = GrowTrack::settled(0.0);
        g.set_kind(false, false, fold_kind);
        g.retarget(30.0);
        open_grows.insert(r, g);
    }
    let mut open_run = GrowthRun::link(&[a0, a1, a2], &open_grows).unwrap();
    open_run.step(substeps(0.08), GrowthSpec::default().spring, &GrowthSpec::default().edge, &mut open_grows);
    open_grows.remove(&a1);
    assert!(
        !open_run.commit(&[a0, a2], &mut open_grows),
        "opening GrowthRun with vanished middle row must break"
    );

    // 3. Shutting `GrowthRun` broken mid-collapse hands off negative velocity only to mid-flight rows
    //    (`0 < h < extent` and `h != target`), never to rows sitting at `h == extent == target`.
    let (s0, s1) = (id(40), id(41));
    let mut shut_grows = HashMap::default();
    for r in [s0, s1] {
        let mut g = GrowTrack::settled(30.0);
        g.set_kind(false, false, fold_kind);
        g.retarget(0.0);
        shut_grows.insert(r, g);
    }
    let mut shut_run = GrowthRun::link(&[s0, s1], &shut_grows).unwrap();
    shut_run.step(substeps(0.05), GrowthSpec::default().spring, &GrowthSpec::default().edge, &mut shut_grows);
    shut_grows.get_mut(&s0).unwrap().retarget(30.0);
    let s1_h = shut_grows[&s1].h;
    assert!(s1_h > 0.5 && s1_h < 29.5, "expected s1 mid-collapse, got {s1_h}");
    assert!(!shut_run.commit(&[s0, s1], &mut shut_grows));
    assert!(
        shut_grows[&s1].v < -1.0,
        "mid-collapse shutting row must inherit negative run velocity, got {}",
        shut_grows[&s1].v
    );
    assert_eq!(
        shut_grows[&s0].v,
        0.0,
        "row already at its reopened target=extent must not receive negative shutting velocity"
    );
}

#[test]
fn streaming_withheld_line_uses_soft_feather_while_moving_and_clears_at_0hz_rest() {
    use crate::text;

    struct StreamRow {
        body: String,
    }
    fn view(s: &StreamRow, _: &mut Cx<StreamRow>) -> El {
        col()
            .w(240.0)
            .growth(GrowthSpec::default())
            .child(
                col()
                    .key("msg")
                    .w_full()
                    .streaming(true)
                    .child(text(&s.body).key("t").w_full().wrap().reveal(2.5)),
            )
    }

    let mut rt = Runtime::new(
        StreamRow { body: "first line of streaming text".into() },
        view,
        (240.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let msg_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("msg")).unwrap();
    let msg_id = rt.tree.node(msg_idx).id;

    let next_dt = |rt: &Runtime<StreamRow>| -> f64 {
        if rt.animating {
            1.0 / 120.0
        } else if let Some(due) = rt.wake_deadline() {
            (due - rt.clock).max(1.0 / 120.0)
        } else {
            1.0 / 120.0
        }
    };

    // 1. Climb onto a fresh short trailing line (`"\nhi"`) and catch up to a true 0-Hz streaming
    // pause (`!rt.animating && rt.wake_deadline().is_none()`): `stream_height_lag` still withholds
    // >5 pt, and once both growth and reveal settle, `row_mask` must return to `0.0`.
    rt.update(|s, _| s.body.push_str(" wraps onto line two\nhi"));
    let mut frames = 0;
    while frames < 360 && (frames == 0 || rt.animating || rt.wake_deadline().is_some()) {
        let dt = next_dt(&rt);
        rt.frame(dt);
        frames += 1;
        let idx = rt.tree.node_index.get(&msg_id).expect("node not indexed");
        let withheld = rt.node_local(idx).h - rt.motion.grows[&msg_id].target;
        assert!(withheld > 1.0, "expected stream_height_lag withheld > 1 pt, got {withheld}");
    }
    assert!(
        !rt.animating && rt.wake_deadline().is_none(),
        "streaming row settled to 0 Hz with no pending wake during pause"
    );
    let settled_idx = rt.tree.node_index.get(&msg_id).expect("node not indexed");
    let settled_withheld = rt.node_local(settled_idx).h - rt.motion.grows[&msg_id].target;
    assert!(settled_withheld > 5.0, "partial trailing line still withholds {settled_withheld} pt");
    assert_eq!(
        rt.paint.row_mask[settled_idx],
        GrowthSpec::default().edge.floor,
        "resting 0-Hz streaming pause must return row_mask to spec.edge.floor (0.0), not stay stuck"
    );
    let h_caught_up = rt.motion.grows[&msg_id].h;
    assert!(
        rt.paint.edge_top.get(&msg_id).copied().unwrap_or(0.0) >= h_caught_up - 0.5,
        "caught-up streaming row must preserve edge_top at {h_caught_up}, got {:?}",
        rt.paint.edge_top.get(&msg_id)
    );

    // 2. Append a few words on that same withheld trailing line: `GrowTrack` finishes its ~4 pt
    // climb quickly (`g.mask == 0.0`) while `.reveal(2.5)` continues fading on its reveal wake
    // cadence (`reveal_k > 0`), keeping the softened withheld feather active without moving
    // `edge_top` upward, then returning cleanly to `0.0` at 0-Hz rest.
    rt.update(|s, _| s.body.push_str(" three words"));
    let mut peak_mask = 0.0_f32;
    let mut saw_withheld_only_feather = false;
    let mut guard = 0;
    while guard < 360 && (guard == 0 || rt.animating || rt.wake_deadline().is_some()) {
        let dt = next_dt(&rt);
        rt.frame(dt);
        guard += 1;
        let idx = rt.tree.node_index.get(&msg_id).expect("node not indexed");
        let g = &rt.motion.grows[&msg_id];
        let withheld = rt.node_local(idx).h - g.target;
        assert!(withheld > 1.0, "expected trailing line to stay partially withheld, got {withheld}");
        let mask = rt.paint.row_mask[idx];
        peak_mask = peak_mask.max(mask);
        if !g.moving() && g.mask <= 0.01 && rt.motion.has_fading_reveals(&rt.scene) && mask > 1.0 {
            saw_withheld_only_feather = true;
        }
        assert!(
            g.h - mask >= h_caught_up - 0.5,
            "feather top {} retreated above previously caught-up height {h_caught_up}",
            g.h - mask
        );
    }
    assert!(
        !rt.animating && rt.wake_deadline().is_none(),
        "streaming row settled back to 0 Hz after second burst"
    );
    assert!(
        peak_mask > GrowthSpec::default().edge.floor + 1.0,
        "expected softened streaming/withheld feather > floor, got {peak_mask}"
    );
    assert!(
        saw_withheld_only_feather,
        "expected withheld_floor feather boost while word reveal is still fading after GrowTrack settles"
    );
    let end_idx = rt.tree.node_index.get(&msg_id).expect("node not indexed");
    assert_eq!(
        rt.paint.row_mask[end_idx],
        GrowthSpec::default().edge.floor,
        "after settling to 0 Hz again, resting row_mask returns cleanly to 0.0"
    );
}

#[test]
fn runtime_zero_hz_pause_decays_streaming_grow_track_identically_to_stepped_frames() {
    #[derive(Clone)]
    struct StreamBox {
        h: f32,
    }
    fn view(s: &StreamBox, _: &mut Cx<StreamBox>) -> El {
        col()
            .w(240.0)
            .growth(GrowthSpec::default())
            .child(el().key("row").w_full().h(s.h).streaming(true))
    }

    let pump_stream = |rt: &mut Runtime<StreamBox>| -> rune_motion::NodeId {
        rt.frame(0.0);
        let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("row")).unwrap().id;
        for step_idx in 0..72 {
            if step_idx % 6 == 0 {
                rt.update(|s, _| s.h += 18.0);
            }
            rt.frame(1.0 / 120.0);
        }
        let mut guard = 0;
        while rt.animating && guard < 240 {
            rt.frame(1.0 / 120.0);
            guard += 1;
        }
        assert!(!rt.animating, "row must catch up and sleep at 0 Hz");
        id
    };

    let mut stepped = Runtime::new(StreamBox { h: 24.0 }, view, (240.0, 600.0), Env::new(true, 1.0));
    let mut sleeping = Runtime::new(StreamBox { h: 24.0 }, view, (240.0, 600.0), Env::new(true, 1.0));
    let mut direct = Runtime::new(StreamBox { h: 24.0 }, view, (240.0, 600.0), Env::new(true, 1.0));
    let id_step = pump_stream(&mut stepped);
    let id_sleep = pump_stream(&mut sleeping);
    let id_direct = pump_stream(&mut direct);

    let pre_pause_rate = sleeping.motion.grows[&id_sleep].arrival_rates().1;
    assert!(pre_pause_rate > 30.0, "expected active arrival rate before pause, got {pre_pause_rate}");

    // 1. Stepped reference: 72 idle frames at 120 Hz (0.60 s), then new chunk + 1 frame.
    for _ in 0..72 {
        assert!(!stepped.frame(1.0 / 120.0));
    }
    let decayed_before_chunk = stepped.motion.grows[&id_step].arrival_rates().1;
    assert!(
        decayed_before_chunk < pre_pause_rate * 0.45,
        "stepped rest must decay arrival rate ({pre_pause_rate} -> {decayed_before_chunk})"
    );
    stepped.update(|s, _| s.h += 20.0);
    stepped.frame(1.0 / 120.0);

    // 2. 0-Hz window sleep via FrameClock (`advance_by`): zero intermediate frames across 0.60 s!
    sleeping.update(|s, _| s.h += 20.0);
    crate::frame::clock::advance_by(&mut sleeping, 72.0 / 120.0 + 1.0 / 120.0);

    let g_step = &stepped.motion.grows[&id_step];
    let g_sleep = &sleeping.motion.grows[&id_sleep];
    let (raw_step, rate_step) = g_step.arrival_rates();
    let (raw_sleep, rate_sleep) = g_sleep.arrival_rates();
    assert!(
        (rate_sleep - rate_step).abs() < 1e-3 && (raw_sleep - raw_step).abs() < 1e-3,
        "0-Hz sleep must decay rate identically to 120 Hz frames: sleep=({raw_sleep}, {rate_sleep}) vs stepped=({raw_step}, {rate_step})",
    );
    assert!(
        (g_sleep.h - g_step.h).abs() < 1e-3 && (g_sleep.v - g_step.v).abs() < 1e-2,
        "post-pause climb trajectory must match stepped frames: sleep=({}, {}) vs stepped=({}, {})",
        g_sleep.h,
        g_sleep.v,
        g_step.h,
        g_step.v,
    );

    // 3. Direct headless `rt.frame(0.60)` with pending update after 0-Hz pause also decays rate.
    direct.update(|s, _| s.h += 20.0);
    direct.frame(0.60);
    let rate_direct = direct.motion.grows[&id_direct].arrival_rates().1;
    assert!(
        rate_direct < pre_pause_rate * 0.65,
        "direct rt.frame(0.60) after 0-Hz pause must decay stale rate ({pre_pause_rate} -> {rate_direct})",
    );
}

/// When a newly mounted zero-height row is held behind an unfinished superseded streaming row
/// above it, downward height adjustments on rows below the held row (such as a live tail shrinking
/// its bottom rhythm for the incoming row) also hold until the held row releases, preventing the
/// stack from contracting early and reversing scroll downward.
#[test]
fn tail_shrink_holds_below_row_held_behind_superseded_streaming_row() {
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
        stack = stack.child(
            el()
                .key("tail")
                .w_full()
                .h(if s.step >= 2 { 39.0 } else { 45.0 })
                .fill(Color::WHITE)
                .fold_glide(Spring::new(0.34, 0.0)),
        );
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(State { step: 0 }, view, (360.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.step = 1;
        tx.grow_visible_tail("rows");
    });
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    rt.update(|s, tx| {
        s.step = 2;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);
    let comm_id = rt.tree.iter_nodes().find(|n| n.named("commentary")).unwrap().id;
    let tool_id = rt.tree.iter_nodes().find(|n| n.named("tool")).unwrap().id;
    let tail_id = rt.tree.iter_nodes().find(|n| n.named("tail")).unwrap().id;
    assert!(rt.motion.grows[&comm_id].h < 36.0, "commentary must still be mid-climb");
    assert_eq!(rt.motion.grows[&tail_id].h, 45.0, "tail starts at 45 pt before shrink");
    assert_eq!(rt.motion.grows[&tail_id].target, 39.0, "tail retargeted to 39 pt");

    let mut saw_hold = false;
    let mut prev_total =
        rt.motion.grows[&comm_id].h + rt.motion.grows[&tool_id].h + rt.motion.grows[&tail_id].h;
    for frame in 0..180 {
        rt.frame(1.0 / 120.0);
        let ch = rt.motion.grows[&comm_id].h;
        let th = rt.motion.grows[&tool_id].h;
        let tail_h = rt.motion.grows[&tail_id].h;
        let total = ch + th + tail_h;
        if ch + 1.0 < 48.0 {
            saw_hold = true;
            assert!(
                th <= 1e-4,
                "frame {frame}: tool row opened (h={th}) while commentary above was still at {ch}/48"
            );
            assert!(
                (tail_h - 45.0).abs() <= 1e-4,
                "frame {frame}: tail shrank early to {tail_h} while tool above was held at h={th} (commentary={ch}/48)"
            );
            assert!(
                total >= prev_total - 1e-4,
                "frame {frame}: total height reversed downward during paced hold ({prev_total} -> {total})"
            );
        }
        prev_total = total;
    }
    assert!(saw_hold, "must observe frames where tool and tail hold behind paced commentary");
    assert_eq!(rt.motion.grows[&comm_id].h, 48.0);
    assert_eq!(rt.motion.grows[&tool_id].h, 36.0);
    assert_eq!(rt.motion.grows[&tail_id].h, 39.0);
}

/// When a width-hold-deferred downward retarget on a row below a held zero-height row releases
/// while the superseded streaming row above is still revealing, the released shrink must also
/// hold instead of stepping downward in the release frame.
#[test]
fn deferred_tail_shrink_holds_below_row_held_behind_superseded_streaming_row() {
    struct State {
        step: u8,
        side_w: f32,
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
                    .h(300.0)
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
        stack = stack.child(
            el()
                .key("tail")
                .w_full()
                .h(if s.step >= 3 { 39.0 } else { 45.0 })
                .fill(Color::WHITE)
                .fold_glide(Spring::new(0.34, 0.0)),
        );
        row()
            .w_full()
            .h_full()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("side").w(s.side_w).h_full())
    }

    let mut rt = Runtime::new(
        State { step: 0, side_w: 120.0 },
        view,
        (480.0, 320.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.step = 1;
        tx.grow_visible_tail("rows");
    });
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    rt.update(|s, tx| {
        s.step = 2;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);

    // Widen the stack and shrink the tail at once so `39.0` lands in `pending_heights`.
    rt.update(|s, _| {
        s.step = 3;
        s.side_w = 0.0;
    });
    rt.frame(0.0);

    let rows_id = rt.tree.iter_nodes().find(|n| n.named("rows")).unwrap().id;
    let comm_id = rt.tree.iter_nodes().find(|n| n.named("commentary")).unwrap().id;
    let tool_id = rt.tree.iter_nodes().find(|n| n.named("tool")).unwrap().id;
    let tail_id = rt.tree.iter_nodes().find(|n| n.named("tail")).unwrap().id;
    assert_eq!(
        rt.motion.stacks[&rows_id].pending_heights.get(&tail_id).copied(),
        Some(39.0),
        "tail shrink must start deferred in pending_heights",
    );
    assert_eq!(rt.motion.grows[&tail_id].target, 45.0);
    assert_eq!(rt.motion.grows[&tail_id].h, 45.0);

    let mut saw_released_pending_still_held = false;
    for frame in 0..360 {
        rt.frame(1.0 / 120.0);
        let ch = rt.motion.grows[&comm_id].h;
        let th = rt.motion.grows[&tool_id].h;
        let tail_h = rt.motion.grows[&tail_id].h;
        if ch + 1.0 < 300.0 {
            if !rt.motion.stacks[&rows_id].pending_heights.contains_key(&tail_id) {
                saw_released_pending_still_held = true;
                assert_eq!(rt.motion.grows[&tail_id].target, 39.0);
            }
            assert!(
                th <= 1e-4,
                "frame {frame}: tool row opened (h={th}) while commentary above was at {ch}/300",
            );
            assert!(
                (tail_h - 45.0).abs() <= 1e-4,
                "frame {frame}: deferred tail shrink slipped through to {tail_h} while tool above was held (commentary={ch}/300)",
            );
        }
    }
    assert!(
        saw_released_pending_still_held,
        "must observe width_hold release pending tail shrink while commentary is still revealing",
    );
    assert_eq!(rt.motion.grows[&comm_id].h, 300.0);
    assert_eq!(rt.motion.grows[&tool_id].h, 36.0);
    assert_eq!(rt.motion.grows[&tail_id].h, 39.0);
}

/// When consecutive newly mounted `fold_glide` rows link into a `GrowthRun` and hold behind an
/// unfinished superseded streaming row above them, a shrinking tail below the held grouped fold
/// must also hold until the grouped fold begins opening, preventing an early stack contraction.
#[test]
fn tail_shrink_holds_below_grouped_fold_held_behind_superseded_streaming_row() {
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
            for k in 0..2 {
                stack = stack.child(
                    el()
                        .key(format!("hunk-{k}"))
                        .w_full()
                        .h(30.0)
                        .fill(Color::WHITE)
                        .fold_glide(Spring::new(0.22, 0.0))
                        .fold_feather(10.0),
                );
            }
        }
        stack = stack.child(
            el()
                .key("tail")
                .w_full()
                .h(if s.step >= 2 { 39.0 } else { 45.0 })
                .fill(Color::WHITE)
                .fold_glide(Spring::new(0.34, 0.0)),
        );
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(State { step: 0 }, view, (360.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.step = 1;
        tx.grow_visible_tail("rows");
    });
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    rt.update(|s, tx| {
        s.step = 2;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);

    let rows_id = rt.tree.iter_nodes().find(|n| n.named("rows")).unwrap().id;
    assert!(
        !rt.motion.stacks[&rows_id].runs.is_empty(),
        "consecutive fold_glide rows must link into a GrowthRun",
    );
    let comm_id = rt.tree.iter_nodes().find(|n| n.named("commentary")).unwrap().id;
    let hunk0_id = rt.tree.iter_nodes().find(|n| n.named("hunk-0")).unwrap().id;
    let hunk1_id = rt.tree.iter_nodes().find(|n| n.named("hunk-1")).unwrap().id;
    let tail_id = rt.tree.iter_nodes().find(|n| n.named("tail")).unwrap().id;
    assert!(rt.motion.grows[&comm_id].h < 36.0, "commentary must still be mid-climb");
    assert_eq!(rt.motion.grows[&tail_id].h, 45.0, "tail starts at 45 pt before shrink");
    assert_eq!(rt.motion.grows[&tail_id].target, 39.0, "tail retargeted to 39 pt");

    let mut saw_hold = false;
    let mut prev_total = rt.motion.grows[&comm_id].h
        + rt.motion.grows[&hunk0_id].h
        + rt.motion.grows[&hunk1_id].h
        + rt.motion.grows[&tail_id].h;
    for frame in 0..240 {
        rt.frame(1.0 / 120.0);
        let ch = rt.motion.grows[&comm_id].h;
        let h0 = rt.motion.grows[&hunk0_id].h;
        let h1 = rt.motion.grows[&hunk1_id].h;
        let tail_h = rt.motion.grows[&tail_id].h;
        let total = ch + h0 + h1 + tail_h;
        if ch + 1.0 < 48.0 {
            saw_hold = true;
            assert!(
                h0 <= 1e-4 && h1 <= 1e-4,
                "frame {frame}: grouped fold opened (h0={h0}, h1={h1}) while commentary above was at {ch}/48",
            );
        }
        if h0 <= 1e-4 {
            assert!(
                (tail_h - 45.0).abs() <= 1e-4,
                "frame {frame}: tail shrank early to {tail_h} while grouped fold above was held (h0={h0}, commentary={ch}/48)",
            );
            assert!(
                total >= prev_total - 1e-4,
                "frame {frame}: total height reversed downward during grouped-fold hold ({prev_total} -> {total})",
            );
        }
        prev_total = total;
    }
    assert!(saw_hold, "must observe frames where grouped fold and tail hold behind paced commentary");
    assert_eq!(rt.motion.grows[&comm_id].h, 48.0);
    assert_eq!(rt.motion.grows[&hunk0_id].h, 30.0);
    assert_eq!(rt.motion.grows[&hunk1_id].h, 30.0);
    assert_eq!(rt.motion.grows[&tail_id].h, 39.0);
}
