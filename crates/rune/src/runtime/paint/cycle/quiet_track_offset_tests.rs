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
use crate::{Color, Cx, Easing, El, Env, ManualClock, Runtime, Tween, col, el, row};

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