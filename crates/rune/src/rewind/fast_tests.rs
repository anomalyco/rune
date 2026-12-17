//! Unit tests for `Rewind` fast-path unblocking (`Tape::record_unchanged`, `RecState`,
//! `idle_paint`, `loop_step` opacity/cycle/slide guards), `REWIND_GAUGE`, and `trim_unused`.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::time::Duration;

use super::tape::{REWIND_GAUGE, RecEvent, RecState, Tape, quantize};
use super::*;
use crate::el::PassiveShapeMode;
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::{
    Color, Cx, Cycle, El, Env, Live, LiveShape, Pixels, Runtime, Shape, Spring, Tween,
    canvas_live, col, el, row,
};

const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

fn continuous_cycle() -> Cycle {
    Cycle { period: 1.0, phase: 0.0, stops: CYCLE_STOPS, still: 0.6, fps: Cycle::DISPLAY_RATE }
}

#[test]
fn rec_state_transitions_and_tape_record_unchanged_match_full_recording() {
    // 1. Explicit `RecState` state-machine transitions.
    let vp_a = (400.0f32, 300.0f32);
    let vp_b = (420.0f32, 300.0f32);
    let bits_a = (vp_a.0.to_bits(), vp_a.1.to_bits());
    let mut rec = RecState::NeedsSync;
    assert!(!rec.is_paused());
    rec.step(RecEvent::EndFullFrame { writer_id: 1, viewport_bits: bits_a });
    assert_eq!(rec, RecState::Synced { writer_id: 1, viewport_bits: bits_a });
    rec.step(RecEvent::MarkNeedsSync);
    assert_eq!(rec, RecState::NeedsSync);
    rec.step(RecEvent::Freeze);
    assert_eq!(rec, RecState::Paused);
    // MarkNeedsSync and EndFullFrame while paused must never silently unpause.
    rec.step(RecEvent::MarkNeedsSync);
    assert_eq!(rec, RecState::Paused);
    rec.step(RecEvent::EndFullFrame { writer_id: 2, viewport_bits: bits_a });
    assert_eq!(rec, RecState::Paused);
    rec.step(RecEvent::Resume);
    assert_eq!(rec, RecState::NeedsSync);

    // 2. `Tape::record_unchanged` bit-for-bit parity vs full `begin`/`sample_tagged`/`end_for`.
    let q1 = quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    let q2 = quantize([200.0, 80.0, 40.0, 40.0], 0.75);
    let q1_moved = quantize([10.0, 64.0, 100.0, 24.0], 0.5);
    let q3 = quantize([40.0, 120.0, 60.0, 16.0], 1.0);

    let mut fast = Tape::new(1.0, 1 << 20);
    let mut full = Tape::new(1.0, 1 << 20);

    // Frame 0 must run a full sample pass before `record_unchanged` is allowed.
    assert!(!fast.can_record_unchanged(1, vp_a));
    assert!(!fast.record_unchanged(1, 0.0, vp_a));
    assert_eq!(fast.frames.len(), 0);

    // Frame 0: initial snapshot on both tapes.
    for t in [&mut fast, &mut full] {
        t.begin(0.0, vp_a);
        t.sample_tagged(1, q1, false, Some("title"), || unreachable!());
        t.sample_tagged(2, q2, false, None, || "badge".to_owned());
        t.end_for(1);
    }
    assert!(fast.can_record_unchanged(1, vp_a));
    assert!(!fast.can_record_unchanged(2, vp_a), "different writer_id must resync");
    assert!(!fast.can_record_unchanged(1, vp_b), "changed viewport must resync");
    assert!(!fast.record_unchanged(2, 1.0 / 60.0, vp_a));
    assert!(!fast.record_unchanged(1, 1.0 / 60.0, vp_b));

    // Frames 1..=90 (> 1.0 s window, exercising eviction into `base` on unchanged frames).
    for step in 1..=90u32 {
        let now = f64::from(step) / 60.0;
        assert!(fast.record_unchanged(1, now, vp_a));

        full.begin(now, vp_a);
        full.sample_tagged(1, q1, false, Some("title"), || unreachable!());
        full.sample_tagged(2, q2, false, None, || "badge".to_owned());
        full.end_for(1);
    }

    // Frame 91: node 1 moves + fades, node 2 disappears, node 3 appears.
    let t_move = 91.0 / 60.0;
    for t in [&mut fast, &mut full] {
        t.begin(t_move, vp_a);
        t.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
        t.sample_tagged(3, q3, false, Some("toast"), || unreachable!());
        t.end_for(1);
    }

    // Frames 92..=105: more unchanged frames after the transition.
    for step in 92..=105u32 {
        let now = f64::from(step) / 60.0;
        assert!(fast.record_unchanged(1, now, vp_a));

        full.begin(now, vp_a);
        full.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
        full.sample_tagged(3, q3, false, Some("toast"), || unreachable!());
        full.end_for(1);
    }

    assert_eq!(fast.evicted_frames, full.evicted_frames);
    let clip_fast = Clip::from_tape(&fast);
    let clip_full = Clip::from_tape(&full);
    assert_eq!(clip_fast.len(), clip_full.len());
    assert_eq!(clip_fast.raw_times(), clip_full.raw_times());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_full.frame(k), "frame {k} elements differ");
        assert_eq!(clip_fast.changes(k), clip_full.changes(k), "frame {k} changes differ");
        assert_eq!(clip_fast.frame_words(k), clip_full.frame_words(k), "frame {k} words differ");
        assert_eq!(clip_fast.activity(k), clip_full.activity(k), "frame {k} activity differs");
    }

    // Paused tape ignores unchanged frames; resuming forces one resync pass.
    let len_before = fast.frames.len();
    fast.step_rec(RecEvent::Freeze);
    assert!(fast.can_record_unchanged(1, vp_a));
    assert!(fast.record_unchanged(1, 2.0, vp_a));
    assert_eq!(fast.frames.len(), len_before);
    fast.step_rec(RecEvent::Resume);
    assert!(!fast.can_record_unchanged(1, vp_a));
    assert!(!fast.record_unchanged(1, 2.05, vp_a));
    assert!(!fast.record_slot_deltas(1, 2.05, vp_a, &[(1, q1_moved, false)]));

    // 3. `Tape::record_slot_deltas` refuses unsynced/unknown nodes atomically and matches full
    //    `begin`/`sample_tagged`/`end_for` bit-for-bit on synced partial updates.
    let (mut dfast, mut dfull) = (Tape::new(1.0, 1 << 20), Tape::new(1.0, 1 << 20));
    assert!(!dfast.record_slot_deltas(1, 0.0, vp_a, &[]));
    for t in [&mut dfast, &mut dfull] {
        t.begin(0.0, vp_a);
        t.sample_tagged(1, q1, false, Some("title"), || unreachable!());
        t.sample_tagged(2, q2, false, None, || "badge".to_owned());
        t.end_for(1);
    }
    let bytes_before = dfast.ring.len();
    assert!(!dfast.record_slot_deltas(1, 0.02, vp_a, &[(1, q1_moved, false), (999, q3, false)]));
    assert_eq!(dfast.ring.len(), bytes_before, "rejected delta must not partially mutate tape");
    assert!(dfast.record_slot_deltas(1, 0.02, vp_a, &[(1, q1_moved, false)]));
    dfull.begin(0.02, vp_a);
    dfull.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
    dfull.sample_tagged(2, q2, false, None, || "badge".to_owned());
    dfull.end_for(1);
    // Transitioning an already-interned node to `secure = true` scrubs and zeroizes its name.
    assert!(dfast.record_slot_deltas(1, 0.04, vp_a, &[(2, q2, true)]));
    dfull.begin(0.04, vp_a);
    dfull.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
    dfull.sample_tagged(2, q2, true, None, || unreachable!());
    dfull.end_for(1);
    let (dc_fast, dc_full) = (Clip::from_tape(&dfast), Clip::from_tape(&dfull));
    assert_eq!(dc_fast.len(), dc_full.len());
    assert!(dc_fast.frame(dc_fast.len() - 1).iter().all(|(id, _)| dc_fast.name(*id) != "badge"));
    for k in 0..dc_fast.len() {
        assert_eq!(dc_fast.frame(k), dc_full.frame(k));
        assert_eq!(dc_fast.changes(k), dc_full.changes(k));
        assert_eq!(dc_fast.frame_words(k), dc_full.frame_words(k));
    }
}

#[test]
fn idle_paint_skips_full_build_with_rewind_attached_and_matches_full_clip() {
    struct IdleState {
        y: f32,
        rewind: Rewind,
    }
    fn idle_view(s: &IdleState, _: &mut Cx<IdleState>) -> El {
        el().size(320.0, 200.0)
            .child(el().key("title").absolute(12.0, s.y).size(100.0, 20.0).fill(Color::WHITE))
            .child(el().trace_name("badge").absolute(180.0, 40.0).size(32.0, 32.0).fill(Color::WHITE))
    }

    let make = || {
        let mut rt = Runtime::new(
            IdleState { y: 0.0, rewind: Rewind::new() },
            idle_view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(1.0 / 60.0);
        rt
    };

    let (mut fast, mut full) = (make(), make());
    assert_eq!(fast.state.rewind.frames(), 1, "frame 0 populates rewind snapshot");
    let paints_after_f0 = fast.core().paint_count();

    for _ in 0..10 {
        let anim = RuntimeCore::with_passive_shape_mode_in(
            &mut fast,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(1.0 / 60.0),
        );
        assert!(!anim);
        full.frame(1.0 / 60.0);
    }
    assert_eq!(
        fast.core().paint_count(),
        paints_after_f0,
        "idle_paint must skip full paint on quiet frames with Rewind attached"
    );
    assert_eq!(fast.state.rewind.frames(), 11);
    assert_eq!(full.state.rewind.frames(), 11);

    for r in [&mut fast, &mut full] {
        r.update(|s, tx| {
            s.y = 48.0;
            tx.instant();
        });
        r.frame(1.0 / 60.0);
    }
    let paints_after_move = fast.core().paint_count();
    for _ in 0..5 {
        RuntimeCore::with_passive_shape_mode_in(
            &mut fast,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(1.0 / 60.0),
        );
        full.frame(1.0 / 60.0);
    }
    assert_eq!(fast.core().paint_count(), paints_after_move);

    // Pausing, mutating while paused, and resuming must resync on the first quiet frame.
    drop(fast.state.rewind.freeze());
    drop(full.state.rewind.freeze());
    for r in [&mut fast, &mut full] {
        r.update(|s, tx| {
            s.y = 84.0;
            tx.instant();
        });
        r.frame(1.0 / 60.0);
    }
    fast.state.rewind.resume();
    full.state.rewind.resume();
    let paints_before_resume = fast.core().paint_count();
    RuntimeCore::with_passive_shape_mode_in(
        &mut fast,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(1.0 / 60.0),
    );
    full.frame(1.0 / 60.0);
    assert_eq!(
        fast.core().paint_count(),
        paints_before_resume + 1,
        "first frame after resume must resync Rewind via full paint"
    );

    let clip_fast = fast.state.rewind.freeze();
    let clip_full = full.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_full.len());
    assert_eq!(clip_fast.raw_times(), clip_full.raw_times());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_full.frame(k), "idle frame {k} differs");
        assert_eq!(clip_fast.changes(k), clip_full.changes(k), "idle changes {k} differ");
    }
}

#[test]
fn shared_rewind_across_two_windows_resyncs_on_writer_switch_and_viewport_change() {
    struct WinState {
        tag: &'static str,
        x: f32,
        rewind: Rewind,
    }
    fn win_view(s: &WinState, _: &mut Cx<WinState>) -> El {
        el().size(320.0, 200.0)
            .child(el().key(s.tag).absolute(s.x, 20.0).size(80.0, 20.0).fill(Color::WHITE))
    }

    let shared = Rewind::new();
    let mut win_a = Runtime::new(
        WinState { tag: "win-a", x: 10.0, rewind: shared.clone() },
        win_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    let mut win_b = Runtime::new(
        WinState { tag: "win-b", x: 120.0, rewind: shared.clone() },
        win_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    for w in [&mut win_a, &mut win_b] {
        w.frame(0.0);
        w.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    }

    // Window A records frame 0 and caches `idle_stamp`.
    win_a.frame(1.0 / 60.0);
    let a_paints0 = win_a.core().paint_count();
    RuntimeCore::with_passive_shape_mode_in(&mut win_a, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(win_a.core().paint_count(), a_paints0, "same writer skips build");

    // Window B draws and becomes the active writer on the shared tape.
    win_b.frame(1.0 / 60.0);
    let b_paints0 = win_b.core().paint_count();
    RuntimeCore::with_passive_shape_mode_in(&mut win_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(win_b.core().paint_count(), b_paints0, "Window B skips while it is the active writer");

    // Switching back to Window A MUST NOT skip build: `writer_id` changed to B.
    RuntimeCore::with_passive_shape_mode_in(&mut win_a, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(
        win_a.core().paint_count(),
        a_paints0 + 1,
        "alternating to Window A on shared Rewind must force full resync"
    );
    let clip = shared.snapshot_clip();
    let last_frame = clip.frame(clip.len() - 1);
    assert!(
        last_frame.iter().any(|(id, _)| clip.name(*id) == "win-a"),
        "resynced frame must contain win-a"
    );

    // Viewport resize invalidates `RecState::Synced { viewport_bits }` and forces full resync.
    let a_paints_before_vp = win_a.core().paint_count();
    win_a.set_viewport((360.0, 220.0), 1.0);
    RuntimeCore::with_passive_shape_mode_in(&mut win_a, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(win_a.core().paint_count(), a_paints_before_vp + 1);
    assert_eq!(shared.snapshot_clip().viewport(), (360.0, 220.0));
}

#[test]
fn set_rewind_detach_reattach_and_swap_forces_resync_without_unpausing() {
    struct SwapState {
        y: f32,
        r1: Rewind,
        r2: Rewind,
    }
    fn swap_view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
        el().size(300.0, 200.0)
            .child(el().key("card").absolute(10.0, s.y).size(80.0, 20.0).fill(Color::WHITE))
    }

    let mut rt = Runtime::new(
        SwapState { y: 0.0, r1: Rewind::new(), r2: Rewind::new() },
        swap_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.r1)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.r1.frames(), 1);

    // Detach r1, mutate UI while detached, then re-attach r1 without mutating UI.
    rt.update(|s, tx| {
        tx.record_rewind(None);
        s.y = 40.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.r1.frames(), 1);

    rt.update(|s, tx| tx.record_rewind(Some(&s.r1)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.r1.frames(), 2);
    let c1 = rt.state.r1.snapshot_clip();
    let card_shot = c1.frame(c1.len() - 1).into_iter().find(|(id, _)| c1.name(*id) == "card").unwrap().1;
    assert_eq!(card_shot.rect[1], 40.0, "re-attached recorder must resync updated position");

    // Swapping to an already-paused recorder must keep it paused until explicitly resumed.
    drop(rt.state.r2.freeze());
    assert!(rt.state.r2.is_paused());
    rt.update(|s, tx| tx.record_rewind(Some(&s.r2)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.r2.is_paused(), "set_rewind must never unpause a frozen Rewind");
    assert_eq!(rt.state.r2.frames(), 0);

    rt.state.r2.resume();
    let paints_before = rt.core().paint_count();
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(rt.core().paint_count(), paints_before + 1, "resumed swapped Rewind must resync");
    assert_eq!(rt.state.r2.frames(), 1);
    let c2 = rt.state.r2.snapshot_clip();
    let card_r2 = c2.frame(0).into_iter().find(|(id, _)| c2.name(*id) == "card").unwrap().1;
    assert_eq!(card_r2.rect[1], 40.0);
}

#[test]
fn idle_paint_pixels_in_place_and_active_shape_splice_record_rewind_unchanged() {
    // 1. In-place same-size `Pixels::set` skips full paint and records unchanged Rewind frame.
    struct PxState {
        stream: Pixels,
        rewind: Rewind,
    }
    fn px_view(s: &PxState, _: &mut Cx<PxState>) -> El {
        el().size(200.0, 120.0)
            .child(el().key("label").absolute(10.0, 10.0).size(80.0, 20.0).fill(Color::WHITE))
            .child(el().key("stream").absolute(20.0, 40.0).size(32.0, 32.0).pixels(&s.stream))
    }
    let red = [255u8, 0, 0, 255].repeat(16 * 16);
    let green = [0u8, 255, 0, 255].repeat(16 * 16);
    let stream = Pixels::from_rgba(16, 16, red);
    let mut px_rt = Runtime::new(
        PxState { stream: stream.clone(), rewind: Rewind::new() },
        px_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    px_rt.set_live_visible(true);
    px_rt.frame(0.0);
    px_rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    px_rt.frame(1.0 / 60.0);
    assert_eq!(px_rt.state.rewind.frames(), 1);
    let px_paints0 = px_rt.core().paint_count();

    stream.set(16, 16, green);
    assert!(!px_rt.frame(1.0 / 60.0));
    assert_eq!(px_rt.core().paint_count(), px_paints0, "pixels_in_place must skip full paint with Rewind");
    assert_eq!(px_rt.core().idle_skip_counts().1, 1, "expected 1 pixels_build_skips hit");
    assert_eq!(px_rt.state.rewind.frames(), 2, "pixels_in_place must record unchanged Rewind frame");
    let px_clip = px_rt.state.rewind.freeze();
    assert_eq!(px_clip.frame(0), px_clip.frame(1));
    assert!(px_clip.changes(1).is_empty());

    // 2. Fixed-length `LiveShape` active splice skips full build and records unchanged Rewind frame.
    struct ShapeState {
        ls: LiveShape,
        rewind: Rewind,
    }
    fn shape_view(s: &ShapeState, _: &mut Cx<ShapeState>) -> El {
        col().size(200.0, 120.0).gap(8.0)
            .child(el().key("hdr").size(120.0, 20.0).fill(Color::WHITE))
            .child(canvas_live(&s.ls).key("spark").size(120.0, 24.0))
    }
    let bar_a = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
    let bar_b = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
    let ls = LiveShape::new(
        Shape::new().rect([2.0, 2.0, 20.0, 18.0], bar_a).rect([28.0, 2.0, 20.0, 18.0], bar_a),
    );
    let mut sh_rt = Runtime::new(
        ShapeState { ls: ls.clone(), rewind: Rewind::new() },
        shape_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    sh_rt.frame(0.0);
    sh_rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    sh_rt.frame(1.0 / 60.0);
    assert_eq!(sh_rt.state.rewind.frames(), 1);

    assert!(ls.set(
        Shape::new().rect([4.0, 2.0, 24.0, 18.0], bar_b).rect([34.0, 2.0, 24.0, 18.0], bar_b),
    ));
    assert!(!sh_rt.frame(1.0 / 60.0));
    assert_eq!(sh_rt.core().idle_skip_counts().2, 1, "expected 1 active_shape_splices hit with Rewind");
    assert_eq!(sh_rt.state.rewind.frames(), 2, "active_shape_only must record unchanged Rewind frame");
    let sh_clip = sh_rt.state.rewind.freeze();
    assert_eq!(sh_clip.frame(0), sh_clip.frame(1));
    assert!(sh_clip.changes(1).is_empty());
}

#[test]
fn loop_step_opacity_slots_unblocked_with_rewind_and_match_fresh_clip() {
    const DT: f64 = 1.0 / 60.0;

    // 1. Unkeyed `Live::smooth` opacity spring (`AnimSource::TRACKS`) takes `loop_step` with Rewind
    //    attached and matches ordinary paint instances and `Clip` frame-for-frame.
    struct SpringState {
        op: Live<f32>,
        rewind: Rewind,
    }
    fn spring_view(s: &SpringState, _: &mut Cx<SpringState>) -> El {
        col().size(240.0, 120.0).gap(8.0)
            .child(el().key("header").size(120.0, 20.0).fill(Color::WHITE))
            .child(el().trace_name("status").size(40.0, 20.0).fill(Color::WHITE))
            .child(el().size(16.0, 16.0).fill(Color::WHITE).live_opacity(s.op.smooth(Spring::SMOOTH)))
    }
    let make_spring = || {
        let mut rt = Runtime::new(
            SpringState { op: Live::new(0.8f32), rewind: Rewind::new() },
            spring_view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.state.op.set(0.2);
        rt.frame(0.0);
        rt
    };
    let (mut fast, mut ref_rt) = (make_spring(), make_spring());
    fast.core_mut().wall_start = Some(crate::time::now());
    let paints_before = fast.core().paint_count();
    let mut fast_steps = 0usize;
    for step in 0..18 {
        if fast.core_mut().loop_step(DT).is_ok() {
            fast_steps += 1;
        } else {
            fast.frame(DT);
        }
        ref_rt.frame(DT);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&ref_rt.core().instances),
            "spring step {step}: instances diverged"
        );
    }
    assert!(fast_steps >= 10, "expected unkeyed spring opacity track on loop_step, got {fast_steps}");
    assert_eq!(
        fast.core().paint_count(),
        paints_before + (18 - fast_steps) as u64,
        "loop_step frames must skip full paint"
    );
    let clip_fast = fast.state.rewind.freeze();
    let clip_ref = ref_rt.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_ref.len());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_ref.frame(k), "spring rewind frame {k} differs");
        assert_eq!(clip_fast.changes(k), clip_ref.changes(k), "spring rewind changes {k} differ");
    }

    // 2. Unkeyed `Tween::linear` opacity (`AnimSource::LIVE`): virtual-clock `loop_step_checked`
    //    verifies bit-exactness across intermediate values, and real `loop_step` uses monotonic
    //    `wall_start` (no `Instant` subtraction) to record unchanged Rewind frames.
    struct TweenState {
        dot: Tween<f32>,
        rewind: Rewind,
    }
    fn tween_view(s: &TweenState, _: &mut Cx<TweenState>) -> El {
        col().size(240.0, 120.0).gap(8.0)
            .child(el().key("header").size(120.0, 20.0).fill(Color::WHITE))
            .child(el().size(12.0, 12.0).fill(Color::WHITE).live_opacity(&s.dot))
    }
    let mut checked = Runtime::new(
        TweenState {
            dot: Tween::linear(0.2f32, 0.9f32, Duration::from_millis(400)),
            rewind: Rewind::new(),
        },
        tween_view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    checked.set_system_reduced_motion(false);
    checked.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    checked.frame(0.0);
    let mut checked_hits = 0usize;
    for step in 0..30 {
        let res = checked.core_mut().loop_step_checked(DT);
        checked.frame(DT);
        if res == Err("checked against an ordinary frame") {
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "tween step {step}");
            checked_hits += 1;
        }
    }
    assert!(checked_hits >= 15, "expected >=15 bit-exact Tween::linear checked steps, got {checked_hits}");

    let mut tw_rt = Runtime::new(
        TweenState {
            dot: Tween::linear(0.2f32, 0.9f32, Duration::from_secs(10)),
            rewind: Rewind::new(),
        },
        tween_view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    tw_rt.set_system_reduced_motion(false);
    tw_rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    tw_rt.frame(0.0);
    assert_eq!(tw_rt.state.rewind.frames(), 1);
    tw_rt.core_mut().wall_start = Some(crate::time::now());
    let tw_paints = tw_rt.core().paint_count();
    for _ in 0..10 {
        assert!(tw_rt.core_mut().loop_step(DT).is_ok(), "unkeyed Tween::linear must stay on loop_step");
    }
    assert_eq!(tw_rt.core().paint_count(), tw_paints);
    assert_eq!(tw_rt.state.rewind.frames(), 11);

    // 3. Keyed opacity track runs inside `loop_step` using O(slots) incremental `Rewind` delta
    //    recording and matches a fresh full-frame `Clip` bit-for-bit.
    struct KeyedState {
        op: f32,
        rewind: Rewind,
    }
    fn keyed_view(s: &KeyedState, _: &mut Cx<KeyedState>) -> El {
        col().size(240.0, 120.0).child(
            el().key("fading-panel").size(100.0, 24.0).opacity(s.op).fill(Color::WHITE),
        )
    }
    let make_keyed = || {
        let mut rt = Runtime::new(
            KeyedState { op: 0.25, rewind: Rewind::new() },
            keyed_view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.record_rewind(Some(&s.rewind));
            s.op = 0.9;
            tx.motion_curve(rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR));
        });
        rt.frame(DT);
        rt
    };
    let (mut keyed, mut keyed_ref) = (make_keyed(), make_keyed());
    keyed.core_mut().wall_start = Some(crate::time::now());
    let k_paints0 = keyed.core().paint_count();
    let mut k_fast = 0usize;
    for step in 0..10 {
        if keyed.core_mut().loop_step(DT).is_ok() {
            k_fast += 1;
        } else {
            keyed.frame(DT);
        }
        keyed_ref.core_mut().set_loop_check_clock(keyed.core().clock);
        keyed_ref.frame(DT);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&keyed.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&keyed_ref.core().instances),
            "keyed opacity step {step}: instances diverged"
        );
    }
    assert!(k_fast >= 8, "keyed opacity track must run on loop_step, got {k_fast}");
    assert_eq!(keyed.core().paint_count(), k_paints0 + (10 - k_fast) as u64);
    let keyed_clip = keyed.state.rewind.freeze();
    let keyed_ref_clip = keyed_ref.state.rewind.freeze();
    assert_eq!(keyed_clip.len(), keyed_ref_clip.len());
    for k in 0..keyed_clip.len() {
        assert_eq!(keyed_clip.frame(k), keyed_ref_clip.frame(k), "keyed opacity frame {k} differs");
        assert_eq!(keyed_clip.changes(k), keyed_ref_clip.changes(k), "keyed opacity changes {k} differ");
        assert_eq!(keyed_clip.frame_words(k), keyed_ref_clip.frame_words(k), "keyed opacity words {k} differ");
    }
    let ch1 = keyed_clip.changes(1);
    assert_eq!(ch1.len(), 1);
    assert_eq!(ch1[0].name, "fading-panel");
    assert!(ch1[0].after.unwrap().opacity > ch1[0].before.unwrap().opacity);
}

#[test]
fn loop_step_rewind_guard_covers_keyed_cycle_unkeyed_cycle_and_slides() {
    const DT: f64 = 1.0 / 60.0;

    // 1. Unkeyed `El::cycle` requires sync first, then takes `loop_step` and records unchanged frames.
    struct CycleState {
        keyed_dot: bool,
        rewind: Rewind,
    }
    fn cycle_view(s: &CycleState, _: &mut Cx<CycleState>) -> El {
        let mut dot = el().size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(continuous_cycle());
        if s.keyed_dot {
            dot = dot.key("pulsing-dot");
        }
        col().size(200.0, 100.0).gap(8.0)
            .child(el().key("title").size(100.0, 20.0).fill(Color::WHITE))
            .child(dot)
    }

    let mut unkeyed = Runtime::new(
        CycleState { keyed_dot: false, rewind: Rewind::new() },
        cycle_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    unkeyed.set_system_reduced_motion(false);
    unkeyed.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    unkeyed.frame(0.0);
    unkeyed.core_mut().wall_start = Some(crate::time::now());

    // Unsynced Rewind (e.g. after `mark_needs_resync`) refuses with `"rewind: needs sync"`.
    unkeyed.state.rewind.mark_needs_resync();
    assert_eq!(unkeyed.core_mut().loop_step(DT), Err("rewind: needs sync"));

    // After one full frame syncs the tape, unkeyed `El::cycle` runs on `loop_step` and records frames.
    unkeyed.frame(DT);
    let paints0 = unkeyed.core().paint_count();
    let frames0 = unkeyed.state.rewind.frames();
    for _ in 0..6 {
        assert!(unkeyed.core_mut().loop_step(DT).is_ok(), "unkeyed cycle must run on loop_step");
    }
    assert_eq!(unkeyed.core().paint_count(), paints0);
    assert_eq!(unkeyed.state.rewind.frames(), frames0 + 6);

    // 2. Keyed `El::cycle` succeeds on `loop_step` with O(slots) incremental `Rewind` delta
    //    recording and matches full `frame()` bit-for-bit.
    let make_keyed_cycle = || {
        let mut rt = Runtime::new(
            CycleState { keyed_dot: true, rewind: Rewind::new() },
            cycle_view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(0.0);
        rt
    };
    // Virtual-clock checked parity across mid-cycle stops (zero Instant subtraction; wasm32-safe).
    let mut kc_checked = make_keyed_cycle();
    for step in 1..=6 {
        assert_eq!(kc_checked.core_mut().loop_step_checked(0.08), Err("checked against an ordinary frame"), "kc checked {step}");
        kc_checked.frame(0.08);
        assert_eq!(kc_checked.core_mut().loop_checked(), Some((0, 0.0)), "kc checked {step}");
    }
    let (mut keyed, mut keyed_ref) = (make_keyed_cycle(), make_keyed_cycle());
    keyed.core_mut().wall_start = Some(crate::time::now());
    let k_paints0 = keyed.core().paint_count();
    for step in 1..=6u32 {
        assert!(keyed.core_mut().loop_step(DT).is_ok(), "keyed cycle step {step} must run on loop_step");
        keyed_ref.core_mut().set_loop_check_clock(keyed.core().clock);
        keyed_ref.frame(DT);
    }
    assert_eq!(keyed.core().paint_count(), k_paints0, "keyed cycle loop_step must skip full paint");
    let kc_fast = keyed.state.rewind.freeze();
    let kc_ref = keyed_ref.state.rewind.freeze();
    assert_eq!(kc_fast.len(), kc_ref.len());
    for k in 0..kc_fast.len() {
        assert_eq!(kc_fast.frame(k), kc_ref.frame(k), "keyed cycle rewind frame {k} differs");
        assert_eq!(kc_fast.changes(k), kc_ref.changes(k), "keyed cycle rewind changes {k} differ");
        assert_eq!(kc_fast.frame_words(k), kc_ref.frame_words(k), "keyed cycle rewind words {k} differ");
    }

    // 3. `SlideKind::Counter` (`TextShimmer`) and `SlideKind::Marquee` succeed on `loop_step`
    //    with `Rewind` attached and produce bit-identical quantized `Rewind` clips vs full `frame()`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        struct ShimmerState {
            rewind: Rewind,
        }
        fn shimmer_view(_: &ShimmerState, _: &mut Cx<ShimmerState>) -> El {
            let band = rune_motion::LoopSpec::slide(1.2, [0.0, 0.0], [1.0, 0.0]);
            let counter = rune_motion::LoopSpec::slide(1.2, [0.0, 0.0], [-1.0, 0.0]);
            el().key("root").size(240.0, 80.0).child(
                el().key("shimmer-win")
                    .absolute(10.0, 10.0)
                    .size(80.0, 24.0)
                    .clip_fade(12.0, 0.0, 12.0, 0.0)
                    .looping(band)
                    .child(
                        el().key("shimmer-counter")
                            .size(80.0, 24.0)
                            .looping(counter)
                            .child(el().key("shimmer-bar").size(80.0, 24.0).fill(Color::WHITE)),
                    ),
            )
        }
        let make_shimmer = || {
            let mut rt = Runtime::new(
                ShimmerState { rewind: Rewind::new() },
                shimmer_view,
                (240.0, 80.0),
                Env::new(true, 1.0),
            );
            rt.set_system_reduced_motion(false);
            rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
            rt.frame(0.0);
            rt
        };
        let (mut sh_fast, mut sh_ref) = (make_shimmer(), make_shimmer());
        sh_fast.core_mut().wall_start = Some(crate::time::now());
        let sh_paints0 = sh_fast.core().paint_count();
        for step in 1..=8 {
            assert!(sh_fast.core_mut().loop_step(DT).is_ok(), "shimmer step {step} must take loop_step");
            sh_ref.core_mut().set_loop_check_clock(sh_fast.core().clock);
            sh_ref.frame(DT);
        }
        assert_eq!(sh_fast.core().paint_count(), sh_paints0, "shimmer loop_step must skip full paint");
        let sh_clip_fast = sh_fast.state.rewind.freeze();
        let sh_clip_ref = sh_ref.state.rewind.freeze();
        assert_eq!(sh_clip_fast.len(), sh_clip_ref.len());
        let mut saw_win_delta = false;
        for k in 0..sh_clip_fast.len() {
            assert_eq!(sh_clip_fast.frame(k), sh_clip_ref.frame(k), "shimmer frame {k} differs");
            assert_eq!(sh_clip_fast.changes(k), sh_clip_ref.changes(k), "shimmer changes {k} differ");
            assert_eq!(sh_clip_fast.frame_words(k), sh_clip_ref.frame_words(k), "shimmer words {k} differ");
            if k > 0 && sh_clip_fast.changes(k).iter().any(|c| c.name == "shimmer-win") {
                saw_win_delta = true;
            }
        }
        assert!(saw_win_delta, "shimmer-win movement must be recorded in Rewind deltas");

        struct SlideState {
            rewind: Rewind,
        }
        fn slide_view(_: &SlideState, _: &mut Cx<SlideState>) -> El {
            let spec = rune_motion::LoopSpec::slide(10.0, [0.0, 0.0], [-0.5, 0.0])
                .easing(rune_motion::Easing::LINEAR);
            let strip = row()
                .key("strip")
                .w(400.0)
                .h(24.0)
                .gap(16.0)
                .looping(spec)
                .child(el().key("item-a").size(12.0, 12.0).fill(Color::WHITE))
                .child(el().key("item-b").size(12.0, 12.0).fill(Color::WHITE));
            el().size(480.0, 48.0).child(
                el().key("vp").absolute(40.0, 12.0).size(220.0, 24.0).clip_x().child(strip),
            )
        }
        let make_marquee = || {
            let mut rt = Runtime::new(
                SlideState { rewind: Rewind::new() },
                slide_view,
                (480.0, 48.0),
                Env::new(true, 1.0),
            );
            rt.set_system_reduced_motion(false);
            rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
            rt.frame(0.0);
            rt
        };
        let (mut mq_fast, mut mq_ref) = (make_marquee(), make_marquee());
        mq_fast.core_mut().wall_start = Some(crate::time::now());
        let mq_paints0 = mq_fast.core().paint_count();
        for step in 1..=8 {
            assert!(mq_fast.core_mut().loop_step(DT).is_ok(), "marquee step {step} must take loop_step");
            mq_ref.core_mut().set_loop_check_clock(mq_fast.core().clock);
            mq_ref.frame(DT);
        }
        assert_eq!(mq_fast.core().paint_count(), mq_paints0, "marquee loop_step must skip full paint");
        let mq_clip_fast = mq_fast.state.rewind.freeze();
        let mq_clip_ref = mq_ref.state.rewind.freeze();
        assert_eq!(mq_clip_fast.len(), mq_clip_ref.len());
        for k in 0..mq_clip_fast.len() {
            assert_eq!(mq_clip_fast.frame(k), mq_clip_ref.frame(k), "marquee frame {k} differs");
            assert_eq!(mq_clip_fast.changes(k), mq_clip_ref.changes(k), "marquee changes {k} differ");
            assert_eq!(mq_clip_fast.frame_words(k), mq_clip_ref.frame_words(k), "marquee words {k} differ");
        }
        // While Rewind is paused, marquee still runs on loop_step and keeps paint.drawn fresh.
        let strip_idx = mq_fast.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("strip")).unwrap();
        let drawn_before = mq_fast.core().paint.drawn[strip_idx][0];
        assert!(mq_fast.core_mut().loop_step(DT).is_ok(), "paused Rewind marquee stays on loop_step");
        assert!(mq_fast.core().paint.drawn[strip_idx][0] < drawn_before, "paint.drawn must stay fresh while paused");
    }
}

#[test]
fn rewind_gauge_tracks_heap_bytes_shrinks_on_trim_unused_and_compacts_on_rest() {
    assert_eq!(REWIND_GAUGE.name(), "rune.runtime.rewind");
    assert_eq!(REWIND_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let empty = Rewind::new();
    assert_eq!(empty.heap_bytes(), 0);
    assert_eq!(empty.gauge_bytes(), 0);
    drop(empty);

    struct BurstState {
        phase: u32,
        offset: f32,
        rewind: Rewind,
    }
    fn burst_view(s: &BurstState, _: &mut Cx<BurstState>) -> El {
        let mut root = col().size(400.0, 400.0);
        if s.phase == 0 {
            for i in 0..200u32 {
                root = root.child(
                    el().key(format!("ephemeral-row-with-long-key-name-{i}"))
                        .size(20.0 + s.offset, 2.0)
                        .fill(Color::WHITE),
                );
            }
        } else {
            root = root.child(el().key("steady").size(40.0, 20.0).fill(Color::WHITE));
        }
        root
    }

    let mut rt = Runtime::new(
        BurstState { phase: 0, offset: 0.0, rewind: Rewind::new().seconds(0.25) },
        burst_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    // Generate a burst of delta frames so the tape allocates ring chunks and per-frame buffers.
    for step in 1..=12u32 {
        rt.update(|s, tx| {
            s.offset = step as f32;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

    // Switch to 1 steady element and advance past the 0.25 s window so the ring drains to empty
    // while retaining peak scratch capacities and all 201 interned names.
    rt.update(|s, tx| {
        s.phase = 1;
        tx.instant();
    });
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    let peak_heap = rt.state.rewind.heap_bytes();
    let names_before_trim = rt.state.rewind.lock().names.len();
    assert!(peak_heap > 0, "populated Rewind tape must report positive heap bytes");
    assert!(names_before_trim >= 201);
    if procwatch::gauges_enabled() {
        assert_eq!(rt.state.rewind.gauge_bytes(), peak_heap);
        assert!(REWIND_GAUGE.get() >= peak_heap as i64);
        assert!(
            procwatch::gauges()
                .iter()
                .any(|&(name, bytes)| name == "rune.runtime.rewind" && bytes >= peak_heap as i64)
        );
    }

    // Active `trim_unused()` shrinks slack capacities while skipping compaction below the dead-ID threshold.
    #[cfg(not(target_arch = "wasm32"))]
    rt.core_mut().trim_unused();
    #[cfg(target_arch = "wasm32")]
    rt.state.rewind.trim_unused();

    let trimmed_heap = rt.state.rewind.heap_bytes();
    assert!(
        trimmed_heap < peak_heap,
        "trim_unused must shrink slack buffer capacities ({trimmed_heap} < {peak_heap})"
    );
    assert_eq!(
        rt.state.rewind.lock().names.len(),
        names_before_trim,
        "active trim_unused must skip compact() below the dead-ID threshold"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(rt.state.rewind.gauge_bytes(), trimmed_heap);
        assert!(REWIND_GAUGE.get() >= trimmed_heap as i64);
    }

    // Idle `rest()` compacts forgotten dead elements ONCE and shrinks capacities to fit.
    #[cfg(not(target_arch = "wasm32"))]
    {
        rt.core_mut().rest();
        let rested_heap = rt.state.rewind.heap_bytes();
        assert!(
            rested_heap < trimmed_heap,
            "rest() must compact forgotten elements and shrink further ({rested_heap} < {trimmed_heap})"
        );
        assert_eq!(rt.state.rewind.lock().names.len(), 1);
        if procwatch::gauges_enabled() {
            assert_eq!(rt.state.rewind.gauge_bytes(), rested_heap);
            assert!(REWIND_GAUGE.get() >= rested_heap as i64);
        }
    }

    // Standalone tape lease accuracy (including hashbrown bucket estimate) and Drop cleanup.
    let detached = Rewind::new();
    {
        let mut t = detached.lock();
        t.begin(0.0, (100.0, 100.0));
        for i in 0..64u64 {
            t.sample_tagged(
                i + 1,
                quantize([i as f32, 0.0, 10.0, 10.0], 1.0),
                false,
                None,
                || format!("drop-lease-check-element-{i}"),
            );
        }
        t.end_for(1);
    }
    let detached_bytes = detached.heap_bytes();
    assert!(detached_bytes > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(detached.gauge_bytes(), detached_bytes);
        assert!(REWIND_GAUGE.get() >= detached_bytes as i64);
    }
    drop(detached);
    drop(rt);
}