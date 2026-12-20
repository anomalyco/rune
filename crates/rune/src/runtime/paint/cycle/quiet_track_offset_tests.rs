//! Regression tests for:
//! 1. `OffsetTrackSlot` in `loop_step` at `1.25x` DPI under a stationary `Direct` retained layer
//!    with a distant pointer (and fail-closed fallback when the pointer is inside swept bounds).
//! 2. Quiet ordinary `frame()` calls patching active `OpacityTrackSlot` (`Track`) and
//!    `OffsetTrackSlot` (`LiveTween`) in place via `try_skip_quiet_loop_build` while preserving
//!    `idle_stamp` across `loop_step` and failing closed on uncovered tracks or `on_visible`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::time::Duration;

use crate::present::{RetainedLayerId, RetainedLayerSpec};
use crate::rewind::Rewind;
use crate::{Beat, Color, Cx, Easing, El, Env, Live, LoopSpec, ManualClock, Runtime, Sequence, Spring, Tween, col, el, row};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color { r: 0.10, g: 0.12, b: 0.16, a: 1.0 };
const CARD: Color = Color { r: 0.18, g: 0.22, b: 0.30, a: 1.0 };
const ACCENT: Color = Color { r: 0.25, g: 0.65, b: 0.95, a: 1.0 };

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(actual.instances.len(), expected.instances.len(), "{label}: instance count mismatch");
    for (i, (a, b)) in actual.instances.iter().zip(&expected.instances).enumerate() {
        assert_eq!(bytemuck::bytes_of(a), bytemuck::bytes_of(b), "{label}: instance {i} differed");
    }
}

fn attach_manual_clock<S: 'static>(rt: &mut Runtime<S>, start_s: f64) {
    rt.set_system_reduced_motion(false);
    rt.set_live_visible(true);
    rt.core_mut().wall_start = Some(crate::time::now());
    let mut clock = ManualClock::new(60.0);
    clock.seek(start_s);
    rt.core_mut().frame.set_test_clock(clock);
}

#[test]
fn offset_track_slot_patches_at_125x_with_stationary_direct_retained_layer_and_distant_pointer() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        // Place the retained layer before the moving sibling so splicing shifts `sl.inst` and `check_inst`.
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("ret")
                    .absolute(16.0, 16.0)
                    .size(120.0, 32.0)
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9801)))
                    .child(el().size(40.0, 16.0).fill(CARD)),
            )
            .child(
                el().key("clip")
                    .absolute(40.0, 64.0)
                    .size(160.0, 80.0)
                    .clip_soft(0.0)
                    .child(
                        el().key("mover")
                            .absolute(16.0, 16.0)
                            .size(40.0, 24.0)
                            .fill(ACCENT)
                            .hit()
                            .motion_snaps()
                            .offset(*x, 0.0),
                    ),
            )
    }

    let make = || {
        let mut rt = Runtime::new(0.0f32, view, (260.0, 160.0), Env::new(true, 1.25));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt.pointer_move(4.0, 4.0);
        rt.update(|x, tx| {
            *x = 40.0;
            tx.motion_curve(rune_motion::Curve::tween(0.4, Easing::LINEAR));
        });
        rt.frame(DT);
        rt
    };

    // 1. Checked virtual-clock steps compare `loop_step` predictions against full `build()`.
    let mut checked = make();
    assert!(checked.core().has_active_retained_layers());
    assert!(!checked.core().paint.keep.or_init().cycles.retained_conflict);
    assert_eq!(checked.core().paint.keep.or_init().cycles.offsets.len(), 1);
    assert!(checked.core().paint.fast.or_init().idle_stamp.is_some());
    let mut checked_hits = 0usize;
    for step in 0..20 {
        let res = checked.core_mut().loop_step_checked(DT);
        checked.frame(DT);
        if res == Err("checked against an ordinary frame") {
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "1.25x step={step}");
            checked_hits += 1;
        }
    }
    assert!(checked_hits >= 8, "expected >= 8 bit-exact 1.25x checked steps, got {checked_hits}");

    // 2. Live `loop_step` with distant pointer keeps `idle_stamp` alive and matches full `build()`.
    let (mut fast, mut ref_rt) = (make(), make());
    let mut now = fast.clock;
    attach_manual_clock(&mut fast, now);
    attach_manual_clock(&mut ref_rt, now);
    let mut fast_hits = 0usize;
    for step in 0..10 {
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
        if fast.core_mut().loop_step(DT).is_ok() {
            fast_hits += 1;
            assert!(
                fast.core().paint.fast.or_init().idle_stamp.is_some(),
                "idle_stamp must survive active offset loop_step (step={step})"
            );
        } else {
            fast.frame(DT);
        }
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(DT);
        assert_bit_identical(&fast, &ref_rt, &format!("live 1.25x offset step={step}"));
        assert_eq!(fast.hit.overlay_hits, ref_rt.hit.overlay_hits, "overlay_hits step={step}");
    }
    assert!(fast_hits >= 5, "expected >= 5 live 1.25x offset loop_step hits, got {fast_hits}");

    // 3. Moving the pointer inside the swept mover bounds forces fallback to full `build()`.
    // `tx.motion_curve` maps `prop::OFFSET` to `Spring::new(0.4, 0.0)` via `MotionSource::spring`,
    // which is already past 78% (~87 pt left edge) after 11 frames, so aim at the live hit center.
    assert_eq!(fast.hit.overlay_hits.len(), 1, "expected single mover overlay hit rect");
    let r = fast.hit.overlay_hits[0];
    fast.pointer_move((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5);
    now += DT;
    fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    fast.frame(DT);
    now += DT;
    fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    assert_eq!(
        fast.core_mut().loop_step(DT),
        Err("motion: a track"),
        "pointer inside shifted offset bounds must fail closed"
    );
}

#[test]
fn quiet_poll_patches_opacity_and_offset_tracks_in_place_and_fails_closed_when_uncovered() {
    // Part A: Active `OpacityTrackSlot` (`Track`) patched on quiet `frame()` calls and across `loop_step`.
    fn opacity_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 120.0).fill(BG).child(
            row()
                .key("panel")
                .size(160.0, 48.0)
                .opacity(*op)
                .fill(ACCENT)
                .child(el().size(24.0, 24.0).fill(CARD))
                .child(el().size(24.0, 24.0).fill(Color::WHITE)),
        )
    }
    let make_op = || {
        let mut rt = Runtime::new(0.2f32, opacity_view, (240.0, 120.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt.update(|op, tx| {
            *op = 0.8;
            tx.motion_curve(rune_motion::Curve::tween(0.3, Easing::LINEAR));
        });
        rt.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(1.0 + DT);
        rt.frame(DT);
        rt
    };
    let (mut op_fast, mut op_ref) = (make_op(), make_op());
    assert!(!op_fast.core().paint.keep.or_init().cycles.track_slots.is_empty());
    assert!(op_fast.core().paint.fast.or_init().idle_stamp.is_some());
    let mut now = 1.0 + DT;
    let builds0 = op_fast.core().tree.build_gen;
    let patches0 = op_fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=6u64 {
        now += DT;
        op_fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
        op_ref.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
        op_ref.core_mut().clear_idle_stamp_for_test();
        assert!(op_fast.frame(DT), "opacity track still animating at step={step}");
        assert!(op_ref.frame(DT));
        assert_bit_identical(&op_fast, &op_ref, &format!("quiet opacity step={step}"));
    }
    assert_eq!(op_fast.core().tree.build_gen, builds0, "quiet opacity frames must skip build()");
    assert_eq!(op_fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 6);

    // One active `loop_step` keeps `idle_stamp` alive so the very next quiet `frame()` skips `build()`.
    now += DT;
    op_fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    op_ref.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    assert!(op_fast.core_mut().loop_step(DT).is_ok());
    assert!(op_fast.core().paint.fast.or_init().idle_stamp.is_some());
    op_ref.core_mut().clear_idle_stamp_for_test();
    assert!(op_ref.frame(DT));
    assert_bit_identical(&op_fast, &op_ref, "after opacity loop_step");

    now += DT;
    op_fast.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    op_ref.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(now);
    op_ref.core_mut().clear_idle_stamp_for_test();
    assert!(op_fast.frame(DT));
    assert!(op_ref.frame(DT));
    assert_eq!(op_fast.core().tree.build_gen, builds0, "quiet poll after loop_step must skip build()");
    assert_eq!(op_fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 7);
    assert_bit_identical(&op_fast, &op_ref, "quiet opacity poll after loop_step");

    // Part B: Active `OffsetTrackSlot` (`LiveTween`) patched on quiet `frame()` calls at `1.25x`.
    fn live_off_view(tw: &Tween<[f32; 2]>, _: &mut Cx<Tween<[f32; 2]>>) -> El {
        el().size(220.0, 120.0)
            .clip_soft(0.0)
            .fill(BG)
            .child(el().absolute(20.0, 20.0).size(40.0, 24.0).fill(ACCENT).hit().live_offset(tw))
    }
    let mk_live = || {
        Runtime::new(
            Tween::linear([0.0, 0.0], [40.0, 0.0], Duration::from_millis(400)),
            live_off_view,
            (220.0, 120.0),
            Env::new(true, 1.25),
        )
    };
    let (mut lf, mut lr) = (mk_live(), mk_live());
    attach_manual_clock(&mut lf, 0.0);
    lr.set_system_reduced_motion(false);
    lf.frame(0.0);
    lr.core_mut().set_loop_check_clock(lf.clock);
    lr.core_mut().clear_idle_stamp_for_test();
    lr.frame(0.0);
    lf.pointer_move(4.0, 4.0);
    lr.pointer_move(4.0, 4.0);
    lf.core_mut().frame.test_clock_mut().expect("manual test clock attached").step();
    lf.frame(DT);
    lr.core_mut().set_loop_check_clock(lf.clock);
    lr.core_mut().clear_idle_stamp_for_test();
    lr.frame(DT);
    assert_eq!(lf.core().paint.keep.or_init().cycles.offsets.len(), 1);
    let lb0 = lf.core().tree.build_gen;
    let lp0 = lf.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=6u64 {
        lf.core_mut().frame.test_clock_mut().expect("manual test clock attached").step();
        lf.frame(DT);
        lr.core_mut().set_loop_check_clock(lf.clock);
        lr.core_mut().clear_idle_stamp_for_test();
        lr.frame(DT);
        assert_bit_identical(&lf, &lr, &format!("quiet live offset step={step}"));
        assert_eq!(lf.hit.overlay_hits, lr.hit.overlay_hits);
        assert_eq!(lf.paint.drawn, lr.paint.drawn);
    }
    assert_eq!(lf.core().tree.build_gen, lb0, "quiet live offset frames must skip build()");
    assert_eq!(lf.core().paint.fast.or_init().quiet_loop_patches, lp0 + 6);

    // Part C: Uncovered active track (`Property::Scale`) fails closed to `Rebuild`.
    fn scale_view(sc: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 120.0).fill(BG).child(el().key("s").size(40.0, 40.0).scale(*sc).fill(ACCENT))
    }
    let mut sc_rt = Runtime::new(1.0f32, scale_view, (200.0, 120.0), Env::new(true, 1.0));
    sc_rt.set_system_reduced_motion(false);
    sc_rt.set_live_visible(true);
    sc_rt.frame(0.0);
    sc_rt.update(|sc, tx| {
        *sc = 1.5;
        tx.motion_curve(rune_motion::Curve::tween(0.3, Easing::LINEAR));
    });
    sc_rt.frame(DT);
    assert!(sc_rt.core().paint.fast.or_init().idle_stamp.is_none());
    let sb0 = sc_rt.core().tree.build_gen;
    let sp0 = sc_rt.core().paint.fast.or_init().quiet_loop_patches;
    sc_rt.frame(DT);
    assert_eq!(sc_rt.core().tree.build_gen, sb0 + 1, "uncovered scale track must rebuild");
    assert_eq!(sc_rt.core().paint.fast.or_init().quiet_loop_patches, sp0);

    // Part D: Opacity track overlapping `on_visible` fails closed to `Rebuild`.
    fn vis_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 100.0).fill(BG).child(
            el().key("v")
                .size(60.0, 20.0)
                .opacity(*op)
                .fill(ACCENT)
                .on_visible(|_: &mut f32, _, _| {}),
        )
    }
    let mut vis_rt = Runtime::new(0.3f32, vis_view, (200.0, 100.0), Env::new(true, 1.0));
    vis_rt.set_system_reduced_motion(false);
    vis_rt.set_live_visible(true);
    vis_rt.frame(0.0);
    vis_rt.update(|op, tx| {
        *op = 0.9;
        tx.motion_curve(rune_motion::Curve::tween(0.3, Easing::LINEAR));
    });
    vis_rt.frame(DT);
    let vb0 = vis_rt.core().tree.build_gen;
    let vp0 = vis_rt.core().paint.fast.or_init().quiet_loop_patches;
    vis_rt.frame(DT);
    assert_eq!(vis_rt.core().tree.build_gen, vb0 + 1, "on_visible opacity track must rebuild");
    assert_eq!(vis_rt.core().paint.fast.or_init().quiet_loop_patches, vp0);

    // Part E: Moving opacity track alongside a delayed offset track (`waiting_until() == None`
    // because opacity is moving) must fail closed to `Rebuild` via per-track `is_moving()`.
    #[derive(Clone, Copy)]
    struct Mixed { op: f32, x: f32 }
    fn mixed_view(s: &Mixed, _: &mut Cx<Mixed>) -> El {
        let delayed = rune_motion::Anim {
            delay: 0.2,
            ..rune_motion::Anim::from(rune_motion::Curve::tween(0.4, Easing::LINEAR))
        };
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                row()
                    .key("op")
                    .size(120.0, 32.0)
                    .opacity(s.op)
                    .fill(ACCENT)
                    .opacity_motion(rune_motion::Curve::tween(0.4, Easing::LINEAR))
                    .child(el().size(16.0, 16.0).fill(CARD))
                    .child(el().size(16.0, 16.0).fill(Color::WHITE)),
            )
            .child(
                el().absolute(0.0, 48.0)
                    .size(180.0, 80.0)
                    .clip_soft(0.0)
                    .child(
                        el().key("off")
                            .absolute(16.0, 16.0)
                            .size(40.0, 24.0)
                            .fill(CARD)
                            .motion_snaps()
                            .offset(s.x, 0.0)
                            .offset_motion(delayed),
                    ),
            )
    }
    let mut mix = Runtime::new(Mixed { op: 0.2, x: 0.0 }, mixed_view, (220.0, 140.0), Env::new(true, 1.0));
    attach_manual_clock(&mut mix, 1.0);
    mix.frame(0.0);
    mix.update(|s, _| { s.op = 0.8; s.x = 40.0; });
    mix.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(1.0 + DT);
    mix.frame(DT);
    {
        let op_id = mix.tree.nodes.iter().find(|n| n.named("op")).expect("op node").id;
        let off_id = mix.tree.nodes.iter().find(|n| n.named("off")).expect("off node").id;
        let store = mix.scene.store();
        assert!(store.running() && store.waiting_until().is_none(), "moving opacity hides delay from waiting_until");
        assert!(store.is_moving(op_id, rune_motion::prop::OPACITY), "opacity track must be moving");
        assert!(
            store.is_animating(off_id, rune_motion::prop::OFFSET)
                && !store.is_moving(off_id, rune_motion::prop::OFFSET),
            "offset track must still be delayed (not moving)"
        );
        assert!(!mix.core().paint.keep.or_init().cycles.track_slots.is_empty());
        assert!(!mix.core().paint.keep.or_init().cycles.offsets.is_empty());
        assert!(!mix.core().quiet_loop_slots_eligible(), "delayed offset track must disqualify quiet patching");
        assert!(mix.core().paint.fast.or_init().idle_stamp.is_none());
    }
    let mb0 = mix.core().tree.build_gen;
    let mp0 = mix.core().paint.fast.or_init().quiet_loop_patches;
    mix.core_mut().frame.test_clock_mut().expect("manual test clock attached").seek(1.0 + 2.0 * DT);
    mix.frame(DT);
    assert_eq!(mix.core().tree.build_gen, mb0 + 1, "moving opacity + delayed offset must rebuild");
    assert_eq!(mix.core().paint.fast.or_init().quiet_loop_patches, mp0);
}

const GRID_PERIOD: f64 = 1.15;

const fn test_grid2_ring(period: f64) -> [[Beat; 5]; 4] {
    const PROFILE: [f32; 4] = [0.96, 0.20, 0.20, 0.20];
    let step = period / 4.0;
    let mut out = [[Beat::new(0.0); 5]; 4];
    let mut k = 0;
    while k < 4 {
        let mut j = 0;
        while j < 5 {
            let lag = (j + 4 - k) % 4;
            let t = if j == 4 { period } else { j as f64 * step };
            out[k][j] = Beat::new(t).opacity(PROFILE[lag]);
            j += 1;
        }
        k += 1;
    }
    out
}

const GRID2_RING_30: [[Beat; 5]; 4] = test_grid2_ring(GRID_PERIOD);
const GRID2_RING_32: [[Beat; 5]; 4] = test_grid2_ring(1.0);
const SCALE_SEQ: &[Beat] = &[
    Beat::new(0.0).opacity(0.4).scale(1.0),
    Beat::new(0.4).opacity(0.9).scale(1.25),
    Beat::new(0.8).opacity(0.4).scale(1.0),
];
const PING_SEQ: &[Beat] = &[
    Beat::new(0.0).translate(0.0, 0.0).opacity(0.94),
    Beat::new(0.5).translate(3.75, 3.75).opacity(0.40),
    Beat::new(1.0).translate(0.0, 0.0).opacity(0.94),
];
const ONESHOT_SEQ: &[Beat] = &[
    Beat::new(0.0).opacity(0.3),
    Beat::new(0.5).opacity(0.9),
];

#[test]
fn repeating_opacity_sequence_matches_full_build_in_loop_step_and_quiet_frames() {
    fn micro_grid_view(ring: &'static [[Beat; 5]; 4], fps: f32, layer_id: u64) -> El {
        const POS: [(f32, f32); 4] = [(0.0, 0.0), (3.75, 0.0), (3.75, 3.75), (0.0, 3.75)];
        let mut g = el().key("micro-grid").size(6.25, 6.25).pixel_snap(false);
        for (k, (x, y)) in POS.into_iter().enumerate() {
            let spec = LoopSpec::sequence(Sequence::new(&ring[k]).repeating().fps(fps));
            g = g.child(
                el().key(format!("g{k}"))
                    .absolute(x, y)
                    .unmirrored()
                    .size(2.5, 2.5)
                    .radius(0.6)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .looping(spec),
            );
        }
        el().w_full().h_full().fill(BG).child(
            el().key("ret")
                .absolute(16.0, 16.0)
                .size(28.0, 28.0)
                .fill(CARD)
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(layer_id)))
                .child(el().absolute(10.0, 10.0).size(6.25, 6.25).child(g)),
        )
    }

    // 1. Checked virtual-clock 30 Hz steps match OpenCode's `micro_grid` bit-for-bit.
    fn view30(_: &(), _: &mut Cx<()>) -> El { micro_grid_view(&GRID2_RING_30, 30.0, 9802) }
    let dt30 = 1.0 / 30.0;
    let mut checked = Runtime::new((), view30, (120.0, 80.0), Env::new(true, 1.25));
    checked.set_system_reduced_motion(false);
    checked.set_live_visible(true);
    checked.frame(0.0);
    assert!(checked.core().has_active_retained_layers());
    assert!(!checked.core().paint.keep.or_init().cycles.retained_conflict);
    assert_eq!(checked.core().paint.keep.or_init().cycles.sequences.len(), 4);
    assert_eq!(checked.core().paint.keep.or_init().cycles.drawn_loops.len(), 4);
    assert!(checked.core().paint.fast.or_init().idle_stamp.is_some());
    assert!(
        !checked.core_mut().paint_cycle_tick(),
        "wall-clock web paint_cycle_tick must not step animation-clock sequences"
    );
    let mut checked_hits = 0usize;
    for step in 0..12 {
        let res = checked.core_mut().loop_step_checked(dt30);
        checked.frame(dt30);
        if res == Err("checked against an ordinary frame") {
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "seq step={step}");
            checked_hits += 1;
        }
    }
    assert_eq!(checked_hits, 12, "every 30 Hz micro_grid tick must qualify for loop_step");

    // 2. Live `loop_step` and quiet ordinary `frame()` skip `build()` with bit-exact parity.
    fn view32(_: &(), _: &mut Cx<()>) -> El { micro_grid_view(&GRID2_RING_32, 32.0, 9803) }
    let dt32 = 1.0 / 32.0;
    let dt64 = 1.0 / 64.0;
    let make = || {
        let mut rt = Runtime::new((), view32, (120.0, 80.0), Env::new(true, 1.25));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt
    };
    let (mut fast, mut ref_rt) = (make(), make());
    let mut now = 1.0;
    let builds0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=6u64 {
        now += dt32;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        let patched = fast
            .core_mut()
            .loop_step(dt32)
            .unwrap_or_else(|why| panic!("live seq loop_step failed at step={step}: {why}"));
        assert!(!patched.is_empty(), "micro_grid tick must patch changed dot rects (step={step})");
        assert!(fast.core().paint.fast.or_init().idle_stamp.is_some());
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(dt32);
        assert_bit_identical(&fast, &ref_rt, &format!("live seq loop_step={step}"));
    }
    for step in 1..=4u64 {
        now += dt64;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().clear_idle_stamp_for_test();
        fast.frame(dt64);
        ref_rt.frame(dt64);
        assert_bit_identical(&fast, &ref_rt, &format!("quiet seq frame={step}"));
    }
    assert_eq!(fast.core().tree.build_gen, builds0, "quiet sequence frames must skip build()");
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 4);
}

#[test]
fn quiet_and_loop_step_patch_active_p_fill_track_bit_identically() {
    const FROM: Color = Color { r: 0.20, g: 0.30, b: 0.80, a: 1.0 };
    const TO: Color = Color { r: 0.90, g: 0.40, b: 0.20, a: 1.0 };

    fn fill_view(c: &Color, _: &mut Cx<Color>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("ret")
                    .absolute(8.0, 8.0)
                    .size(80.0, 24.0)
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9804)))
                    .child(el().size(24.0, 12.0).fill(CARD)),
            )
            .child(el().key("swatch").absolute(20.0, 48.0).size(48.0, 24.0).fill(*c))
    }

    let make = || {
        let mut rt = Runtime::new(FROM, fill_view, (160.0, 100.0), Env::new(true, 1.25));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt.update(|c, tx| {
            *c = TO;
            tx.color_motion(Spring::new(0.8, 0.0));
        });
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
        rt.frame(DT);
        rt
    };
    let (mut fast, mut ref_rt) = (make(), make());
    assert!(fast.core().has_active_retained_layers());
    assert_eq!(fast.core().paint.keep.or_init().cycles.fill_slots.len(), 1);
    assert!(fast.core().paint.fast.or_init().idle_stamp.is_some());

    let mut now = 1.0 + DT;
    let builds0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=5u64 {
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(fast.frame(DT), "fill track still animating at step={step}");
        assert!(ref_rt.frame(DT));
        assert_bit_identical(&fast, &ref_rt, &format!("quiet P_FILL step={step}"));
    }
    assert_eq!(fast.core().tree.build_gen, builds0, "quiet P_FILL frames must skip build()");
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 5);

    let steps0 = fast.core().paint.fast.or_init().loop_steps;
    for step in 1..=3u64 {
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        let patched = fast
            .core_mut()
            .loop_step(DT)
            .unwrap_or_else(|why| panic!("P_FILL loop_step failed at step={step}: {why}"));
        assert_eq!(patched.len(), 1, "P_FILL loop_step must patch only the swatch rect");
        assert!(fast.core().paint.fast.or_init().idle_stamp.is_some());
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(ref_rt.frame(DT));
        assert_bit_identical(&fast, &ref_rt, &format!("loop_step P_FILL step={step}"));
    }
    assert_eq!(fast.core().paint.fast.or_init().loop_steps, steps0 + 3);

    // Non-plain (bordered) P_FILL leaf declines recording and rebuilds on quiet frames.
    fn bordered_view(c: &Color, _: &mut Cx<Color>) -> El {
        el().size(120.0, 80.0).fill(BG).child(
            el().key("b").absolute(12.0, 12.0).size(40.0, 24.0).fill(*c).border(1.0, Color::WHITE),
        )
    }
    let mut brt = Runtime::new(FROM, bordered_view, (120.0, 80.0), Env::new(true, 1.0));
    attach_manual_clock(&mut brt, 1.0);
    brt.frame(0.0);
    brt.update(|c, tx| {
        *c = TO;
        tx.color_motion(Spring::new(0.8, 0.0));
    });
    brt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
    brt.frame(DT);
    assert!(brt.core().paint.keep.or_init().cycles.fill_slots.is_empty());
    assert!(brt.core().paint.fast.or_init().idle_stamp.is_none());
    let bb0 = brt.core().tree.build_gen;
    brt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + 2.0 * DT);
    brt.frame(DT);
    assert_eq!(brt.core().tree.build_gen, bb0 + 1, "bordered P_FILL leaf must rebuild");
}

#[test]
fn unsupported_sequences_fail_closed_to_full_build() {
    fn seq_rt(spec: LoopSpec) -> Runtime<LoopSpec> {
        fn view(spec: &LoopSpec, _: &mut Cx<LoopSpec>) -> El {
            el().size(100.0, 80.0).fill(BG).child(
                el().key("dot")
                    .absolute(16.0, 16.0)
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .looping(*spec),
            )
        }
        let mut rt = Runtime::new(spec, view, (100.0, 80.0), Env::new(true, 1.0));
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt
    }

    // 1. Scaling repeating sequence fails closed once `pose.scale != 1.0`.
    let mut sc = seq_rt(LoopSpec::sequence(Sequence::new(SCALE_SEQ).repeating()));
    sc.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
    assert_eq!(sc.core_mut().loop_step(DT), Err("a sequence that scales"));
    let sb0 = sc.core().tree.build_gen;
    let sp0 = sc.core().paint.fast.or_init().quiet_loop_patches;
    sc.frame(DT);
    assert_eq!(sc.core().tree.build_gen, sb0 + 1, "scaling sequence must rebuild");
    assert_eq!(sc.core().paint.fast.or_init().quiet_loop_patches, sp0);
    assert!(sc.core().paint.keep.or_init().cycles.sequences.is_empty());

    // 2. Translating repeating sequence (`corner_ping` shape) declines recording and rebuilds.
    let mut mv = seq_rt(LoopSpec::sequence(Sequence::new(PING_SEQ).repeating()));
    assert!(mv.core().paint.keep.or_init().cycles.sequences.is_empty());
    mv.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
    assert_eq!(mv.core_mut().loop_step(DT), Err("a sequence that moves"));
    let mb0 = mv.core().tree.build_gen;
    mv.frame(DT);
    assert_eq!(mv.core().tree.build_gen, mb0 + 1, "moving sequence must rebuild");

    // 3. Finite (one-shot) opacity-only sequence steps while active, then fails closed and
    //    rebuilds once it expires at `t >= 0.5`.
    let mut fin = seq_rt(LoopSpec::sequence(Sequence::new(ONESHOT_SEQ)));
    assert_eq!(fin.core().paint.keep.or_init().cycles.sequences.len(), 1);
    let step = 0.0625;
    for k in 1..=7u32 {
        fin.core_mut()
            .frame
            .test_clock_mut()
            .expect("manual clock")
            .seek(1.0 + f64::from(k) * step);
        assert!(fin.core_mut().loop_step(step).is_ok(), "finite sequence steps while active (k={k})");
    }
    fin.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.5);
    assert_eq!(fin.core_mut().loop_step(step), Err("a sequence stopped"));
    let fb0 = fin.core().tree.build_gen;
    assert!(!fin.frame(step), "expired finite sequence must stop animating");
    assert_eq!(fin.core().tree.build_gen, fb0 + 1, "expired finite sequence must rebuild");
    assert!(fin.core().paint.keep.or_init().cycles.sequences.is_empty());
}

fn assert_rewind_parity(actual: &Rewind, expected: &Rewind, label: &str) {
    let clip_a = actual.freeze();
    let clip_b = expected.freeze();
    assert_eq!(clip_a.len(), clip_b.len(), "{label}: rewind frame count mismatch");
    for k in 0..clip_a.len() {
        assert_eq!(clip_a.frame(k), clip_b.frame(k), "{label}: rewind frame {k} differed");
        assert_eq!(clip_a.changes(k), clip_b.changes(k), "{label}: rewind changes {k} differed");
    }
}

#[test]
fn p_fill_and_direct_live_fill_patch_in_place_under_rewind_with_tape_parity() {
    const FROM: Color = Color { r: 0.20, g: 0.30, b: 0.80, a: 1.0 };
    const TO: Color = Color { r: 0.90, g: 0.40, b: 0.20, a: 1.0 };

    // 1. Active `P_FILL` spring patches in place on quiet `frame()` and `loop_step()` with Rewind.
    struct FillRewindState {
        color: Color,
        rewind: Rewind,
    }
    fn fill_view(s: &FillRewindState, _: &mut Cx<FillRewindState>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("ret")
                    .absolute(8.0, 8.0)
                    .size(80.0, 24.0)
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9805)))
                    .child(el().size(24.0, 12.0).fill(CARD)),
            )
            .child(el().key("swatch").absolute(20.0, 48.0).size(48.0, 24.0).fill(s.color))
    }
    let make_fill = || {
        let mut rt = Runtime::new(
            FillRewindState { color: FROM, rewind: Rewind::new() },
            fill_view,
            (160.0, 100.0),
            Env::new(true, 1.25),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.record_rewind(Some(&s.rewind));
            s.color = TO;
            tx.color_motion(Spring::new(0.8, 0.0));
        });
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
        rt.frame(DT);
        rt
    };
    let (mut fast, mut ref_rt) = (make_fill(), make_fill());
    assert_eq!(fast.core().paint.keep.or_init().cycles.fill_slots.len(), 1);
    assert!(fast.core().paint.fast.or_init().idle_stamp.is_some());
    assert_eq!(fast.state.rewind.frames(), 1);

    let mut now = 1.0 + DT;
    let builds0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=4u64 {
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(fast.frame(DT), "fill track still animating at step={step}");
        assert!(ref_rt.frame(DT));
        assert_bit_identical(&fast, &ref_rt, &format!("rewind quiet P_FILL step={step}"));
    }
    assert_eq!(fast.core().tree.build_gen, builds0, "quiet P_FILL with Rewind must skip build()");
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 4);

    let steps0 = fast.core().paint.fast.or_init().loop_steps;
    for step in 1..=3u64 {
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        let patched = fast
            .core_mut()
            .loop_step(DT)
            .unwrap_or_else(|why| panic!("P_FILL loop_step with Rewind failed at step={step}: {why}"));
        assert_eq!(patched.len(), 1, "P_FILL loop_step must patch only the swatch rect");
        ref_rt.core_mut().clear_idle_stamp_for_test();
        assert!(ref_rt.frame(DT));
        assert_bit_identical(&fast, &ref_rt, &format!("rewind loop_step P_FILL step={step}"));
    }
    assert_eq!(fast.core().paint.fast.or_init().loop_steps, steps0 + 3);
    assert_eq!(fast.state.rewind.frames(), 8);
    assert_rewind_parity(&fast.state.rewind, &ref_rt.state.rewind, "P_FILL");

    // 2. Direct unsmoothed `El::live_fill` patches in place with Rewind and appends unchanged frames.
    struct DirectFillState {
        live: Live<Color>,
        rewind: Rewind,
    }
    fn direct_view(s: &DirectFillState, _: &mut Cx<DirectFillState>) -> El {
        col().key("root")
            .w_full()
            .h_full()
            .fill(BG)
            .child(el().key("label").size(40.0, 12.0).fill(CARD))
            .child(el().key("lamp").size(32.0, 32.0).live_fill(&s.live))
    }
    let make_direct = || {
        let mut rt = Runtime::new(
            DirectFillState { live: Live::new(FROM), rewind: Rewind::new() },
            direct_view,
            (160.0, 100.0),
            Env::new(true, 1.25),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
        rt.frame(DT);
        rt
    };
    let (mut lrt, mut rrt) = (make_direct(), make_direct());
    assert!(lrt.core().paint.fast.or_init().idle_stamp.is_some());
    assert_eq!(lrt.state.rewind.frames(), 1);
    let mut dnow = 1.0 + DT;
    let lb0 = lrt.core().tree.build_gen;
    let dp0 = lrt.core().paint.keep.or_init().direct_live_fill_patches;
    for (step, next) in [TO, ACCENT].into_iter().enumerate() {
        dnow += DT;
        lrt.core_mut().frame.test_clock_mut().expect("manual clock").seek(dnow);
        rrt.core_mut().frame.test_clock_mut().expect("manual clock").seek(dnow);
        lrt.state.live.set(next);
        rrt.state.live.set(next);
        rrt.core_mut().clear_idle_stamp_for_test();
        assert!(!lrt.frame(DT), "direct live_fill stays settled (step={step})");
        assert!(!rrt.frame(DT));
        assert_bit_identical(&lrt, &rrt, &format!("rewind direct_live_fill step={step}"));
    }
    assert_eq!(lrt.core().tree.build_gen, lb0, "direct_live_fill with Rewind must skip build()");
    assert_eq!(lrt.core().paint.keep.or_init().direct_live_fill_patches, dp0 + 2);
    assert_eq!(lrt.state.rewind.frames(), 3);
    assert_rewind_parity(&lrt.state.rewind, &rrt.state.rewind, "direct_live_fill");
}

#[test]
fn keyed_sequence_under_dimmed_parent_is_rewind_exact_and_matches_full_build() {
    let dt32 = 1.0 / 32.0;
    let dt64 = 1.0 / 64.0;
    struct SeqRewindState {
        own_op: f32,
        include_layer: bool,
        rewind: Rewind,
    }
    fn seq_view(s: &SeqRewindState, _: &mut Cx<SeqRewindState>) -> El {
        let spec = LoopSpec::sequence(Sequence::new(&GRID2_RING_32[0]).repeating().fps(32.0));
        let mut parent = el()
            .key("dim-parent")
            .opacity(0.5)
            .size(80.0, 48.0)
            .child(el().absolute(0.0, 0.0).size(4.0, 4.0).fill(CARD))
            .child(
                el().key("dim-seq-leaf")
                    .absolute(8.0, 8.0)
                    .size(12.0, 12.0)
                    .opacity(s.own_op)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .looping(spec),
            );
        if s.include_layer {
            parent = parent.child(
                el().key("dim-seq-layer")
                    .absolute(28.0, 8.0)
                    .size(20.0, 20.0)
                    .a11y_hidden()
                    .looping(spec)
                    .child(el().absolute(0.0, 0.0).size(6.0, 6.0).fill(Color::WHITE))
                    .child(el().absolute(8.0, 0.0).size(6.0, 6.0).fill(ACCENT)),
            );
        }
        el().size(120.0, 80.0).fill(BG).child(parent)
    }
    let make = |own_op: f32, include_layer: bool| {
        let mut rt = Runtime::new(
            SeqRewindState { own_op, include_layer, rewind: Rewind::new() },
            seq_view,
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        attach_manual_clock(&mut rt, 1.0);
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + dt32);
        rt.frame(dt32);
        rt
    };

    // 1. Both keyed leaf and keyed isolated-layer `Sequence` with `base_own == 1.0` stay exact
    //    under a dimmed (`pinh_opacity == 0.5`) ancestor and match full `build()` bit-for-bit.
    let (mut fast, mut ref_rt) = (make(1.0, true), make(1.0, true));
    let cycles = &fast.core().paint.keep.or_init().cycles;
    assert_eq!(cycles.sequences.len(), 2);
    assert!(!cycles.has_inexact_rewind_cycle, "base_own == 1.0 sequence must stay rewind-exact");
    let mut now = 1.0 + dt32;
    let builds0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=4u64 {
        now += dt32;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        fast.core_mut()
            .loop_step(dt32)
            .unwrap_or_else(|why| panic!("dimmed sequence loop_step failed at step={step}: {why}"));
        ref_rt.core_mut().clear_idle_stamp_for_test();
        ref_rt.frame(dt32);
        assert_bit_identical(&fast, &ref_rt, &format!("dimmed seq loop_step={step}"));
    }
    for step in 1..=3u64 {
        now += dt64;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        ref_rt.core_mut().clear_idle_stamp_for_test();
        fast.frame(dt64);
        ref_rt.frame(dt64);
        assert_bit_identical(&fast, &ref_rt, &format!("dimmed seq quiet frame={step}"));
    }
    assert_eq!(fast.core().tree.build_gen, builds0, "dimmed keyed sequence must skip build()");
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 3);
    assert_rewind_parity(&fast.state.rewind, &ref_rt.state.rewind, "dimmed keyed sequence");

    // 2. Non-unit `base_own` on a keyed `Sequence` remains inexact and fails closed under Rewind.
    let mut inexact = make(0.7, false);
    assert_eq!(inexact.core().paint.keep.or_init().cycles.sequences.len(), 1);
    assert!(inexact.core().paint.keep.or_init().cycles.has_inexact_rewind_cycle);
    inexact.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + 2.0 * dt32);
    assert_eq!(inexact.core_mut().loop_step(dt32), Err("rewind: keyed cycle"));
}

#[test]
fn fill_record_slots_recycles_capacity_and_zero_allocs_non_leaf_tracks() {
    use crate::tooling::test_alloc::allocs;
    const FROM: Color = Color { r: 0.20, g: 0.30, b: 0.80, a: 1.0 };
    const TO: Color = Color { r: 0.90, g: 0.40, b: 0.20, a: 1.0 };

    // 1. Plain-leaf `P_FILL` reuses `fill_slots` capacity in place with zero allocations.
    fn leaf_view(c: &Color, _: &mut Cx<Color>) -> El {
        el().size(120.0, 80.0)
            .fill(BG)
            .child(el().key("swatch").absolute(12.0, 12.0).size(40.0, 24.0).fill(*c))
    }
    let mut rt = Runtime::new(FROM, leaf_view, (120.0, 80.0), Env::new(true, 1.0));
    attach_manual_clock(&mut rt, 1.0);
    rt.frame(0.0);
    rt.update(|c, tx| {
        *c = TO;
        tx.color_motion(Spring::new(0.8, 0.0));
    });
    rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
    rt.frame(DT);
    let (cap0, ptr0) = {
        let fs = &rt.core().paint.keep.or_init().cycles.fill_slots;
        assert_eq!(fs.len(), 1);
        (fs.capacity(), fs.as_ptr())
    };
    rt.core_mut().paint.keep.or_insert().cycles.fill_slots.clear();
    let a0 = allocs();
    rt.core_mut().record_offset_slots([0.0, 0.0, 120.0, 80.0]);
    let delta = allocs() - a0;
    let fs = &rt.core().paint.keep.or_init().cycles.fill_slots;
    assert_eq!(delta, 0, "re-recording an existing P_FILL slot must allocate 0 times");
    assert_eq!(fs.len(), 1);
    assert_eq!(fs.capacity(), cap0, "fill_slots capacity must be recycled");
    assert_eq!(fs.as_ptr(), ptr0, "fill_slots backing buffer must be reused");

    // 2. Non-leaf `P_FILL` allocates 0 capacity on frame 1 and preserves any pre-existing buffer.
    fn parent_view(c: &Color, _: &mut Cx<Color>) -> El {
        el().size(120.0, 80.0).fill(BG).child(
            el().key("card")
                .absolute(12.0, 12.0)
                .size(48.0, 32.0)
                .fill(*c)
                .child(el().size(12.0, 12.0).fill(CARD)),
        )
    }
    let mut nrt = Runtime::new(FROM, parent_view, (120.0, 80.0), Env::new(true, 1.0));
    attach_manual_clock(&mut nrt, 1.0);
    nrt.frame(0.0);
    nrt.update(|c, tx| {
        *c = TO;
        tx.color_motion(Spring::new(0.8, 0.0));
    });
    nrt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
    nrt.frame(DT);
    assert!(nrt.core().scene.store().active_len() > 0, "non-leaf P_FILL track must be active");
    {
        let fs = &nrt.core().paint.keep.or_init().cycles.fill_slots;
        assert!(fs.is_empty());
        assert_eq!(fs.capacity(), 0, "non-leaf P_FILL must not pre-allocate fill_slots");
    }
    let na0 = allocs();
    nrt.core_mut().record_offset_slots([0.0, 0.0, 120.0, 80.0]);
    assert_eq!(allocs() - na0, 0, "non-leaf P_FILL record_slots must allocate 0 times");
    assert_eq!(nrt.core().paint.keep.or_init().cycles.fill_slots.capacity(), 0);

    let (rcap, rptr) = {
        let fs = &mut nrt.core_mut().paint.keep.or_insert().cycles.fill_slots;
        fs.reserve(4);
        (fs.capacity(), fs.as_ptr())
    };
    let ra0 = allocs();
    nrt.core_mut().record_offset_slots([0.0, 0.0, 120.0, 80.0]);
    assert_eq!(allocs() - ra0, 0);
    let nfs = &nrt.core().paint.keep.or_init().cycles.fill_slots;
    assert!(nfs.is_empty());
    assert_eq!(nfs.capacity(), rcap, "empty record_slots must still return recycled capacity");
    assert_eq!(nfs.as_ptr(), rptr);
}
