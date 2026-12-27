//! Unit tests for quiet-frame focused-caret veto fix (hard blink) and quiet loop + pulsing caret
//! + fixed-arity `El::shape_with_rev` co-splicing.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::el::PassiveShapeMode;
use crate::rewind::Rewind;
use crate::runtime::AnimSource;
use crate::{
    CaretStyle, Color, Cx, Cycle, Easing, El, Env, ManualClock, Runtime, ScrollSpec, TextEdit,
    TextStyle, col, el, text_input,
};

const DT: f64 = 1.0 / 60.0;
const CARET_COLOR: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };
const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.25), (0.5, 1.0), (1.0, 0.25)];

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        actual.instances.len(),
        expected.instances.len(),
        "{label}: instance count mismatch"
    );
    for (i, (a, b)) in actual.instances.iter().zip(&expected.instances).enumerate() {
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "{label}: instance {i} differed"
        );
    }
}

#[test]
fn focused_hard_blink_caret_allows_quiet_loop_patch_until_blink_due() {
    struct HardBlinkScene {
        edit: TextEdit,
    }

    fn view(s: &HardBlinkScene, _: &mut Cx<HardBlinkScene>) -> El {
        col()
            .size(240.0, 120.0)
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(200.0, 36.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut HardBlinkScene| &mut s.edit),
            )
    }

    let make = || {
        let mut edit = TextEdit::new("draft");
        edit.focused = true;
        let mut rt = Runtime::new(
            HardBlinkScene { edit },
            view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.window_focus(true);
        rt.frame(0.0);
        rt
    };

    let mut fast = make();
    let mut reference = make();
    let (_, blink_due) = fast
        .core()
        .edit
        .caret_blink
        .due()
        .expect("focused hard-blink composer must arm caret_blink.due()");
    assert!(blink_due > fast.core().clock + 0.1);

    let build0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;

    // 1. Quiet frames while `self.clock < blink_due` (Visible phase) patch in place without vetoing.
    for step in 1..=5u64 {
        if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: focused composer must not veto quiet loop patch before blink_due"
        );
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + step);
        assert_bit_identical(&fast, &reference, &format!("hard blink visible step {step}"));
        assert_eq!(
            fast.core().edit.caret_blink.due().map(|(_, d)| d),
            Some(blink_due),
            "caret_blink.due() must remain armed across quiet loop patches"
        );
    }

    // 2. Reaching the first blink deadline (`Visible -> Hidden`) in one exact step patches the
    //    caret in place without a full build and arms the next blink deadline without marking `cycles.mixed`.
    let dt_to_toggle = (blink_due - fast.core().clock).max(0.0);
    if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(fast.frame(dt_to_toggle));
    assert!(reference.frame(dt_to_toggle));
    assert!(!fast.core().edit.caret_blink.is_visible());
    assert_eq!(
        fast.core().tree.build_gen,
        build0,
        "blink toggle frame must patch hard caret in place without full build"
    );
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + 6);
    assert_bit_identical(&fast, &reference, "hard blink toggle visible->hidden");
    let (_, blink_due_2) = fast
        .core()
        .edit
        .caret_blink
        .due()
        .expect("Hidden phase must arm next blink_due");
    assert!(blink_due_2 > fast.core().clock + 0.1);

    // 3. Consecutive quiet frames during the Hidden phase also patch in place without vetoing.
    let build1 = fast.core().tree.build_gen;
    let patches1 = fast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 1..=5u64 {
        if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build1,
            "hidden step {step}: quiet loop patch must stay active across Hidden phase"
        );
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches1 + step);
        assert_bit_identical(&fast, &reference, &format!("hard blink hidden step {step}"));
    }

    // 4. Reaching the second blink deadline (`Hidden -> Visible`) in one exact step flips the caret back on in place.
    let dt_to_toggle_2 = (blink_due_2 - fast.core().clock).max(0.0);
    if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(fast.frame(dt_to_toggle_2));
    assert!(reference.frame(dt_to_toggle_2));
    assert!(fast.core().edit.caret_blink.is_visible());
    assert_eq!(
        fast.core().tree.build_gen,
        build1,
        "hidden->visible hard caret toggle must patch in place without full build"
    );
    assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches1 + 6);
    assert_bit_identical(&fast, &reference, "hard blink toggle hidden->visible");
}

#[test]
fn quiet_co_splice_patches_loop_pulsing_caret_and_fixed_arity_shape_bit_identically() {
    struct CoSpliceScene {
        edit: TextEdit,
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
    }

    fn view(s: &CoSpliceScene, _: &mut Cx<CoSpliceScene>) -> El {
        let rev_c = Rc::clone(&s.rev);
        let extra_c = Rc::clone(&s.extra_bar);
        col()
            .size(260.0, 140.0)
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(200.0, 36.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .caret_style(
                        CaretStyle::new()
                            .width(2.0)
                            .radius(1.0)
                            .pulse(Duration::from_secs(1)),
                    )
                    .on_edit(|s: &mut CoSpliceScene| &mut s.edit),
            )
            .child(el().key("chart").size(200.0, 40.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, mut sh| {
                    let r = rev_c.get() as f32;
                    sh = sh
                        .rect([0.0, 4.0, 16.0 + r * 4.0, h - 8.0], BAR_A)
                        .rect([48.0, 8.0, 12.0 + r * 3.0, h - 12.0], BAR_B);
                    if extra_c.get() {
                        sh = sh.rect([96.0, 6.0, 10.0, h - 10.0], BAR_A);
                    }
                    sh
                },
            ))
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let extra_bar = Rc::new(Cell::new(false));
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let mut rt = Runtime::new(
            CoSpliceScene {
                edit,
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra_bar),
            },
            view,
            (260.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.window_focus(true);
        rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Live;
        rt.frame(0.0);
        (rt, rev, extra_bar)
    };

    let (mut fast, rev_f, extra_f) = make();
    let (mut reference, rev_r, extra_r) = make();
    assert_ne!(
        fast.core().motion.anim_sources() & AnimSource::CARET_PULSE,
        0
    );
    assert_ne!(fast.core().motion.anim_sources() & AnimSource::LOOP, 0);

    let build0 = fast.core().tree.build_gen;
    let patches0 = fast.core().paint.fast.or_init().quiet_loop_patches;

    // 1. Consecutive quiet frames bumping the fixed-arity passive shape alongside the continuous
    //    cycle and pulsing caret must co-splice all three in place without running full `build()`.
    for step in 1..=6u64 {
        rev_f.set(step);
        rev_r.set(step);
        if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: loop + pulsing caret + fixed-arity shape must co-splice without rebuild"
        );
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, patches0 + step);
        assert_ne!(
            fast.core().motion.anim_sources() & AnimSource::CARET_PULSE,
            0
        );
        assert_ne!(fast.core().motion.anim_sources() & AnimSource::LOOP, 0);
        assert_bit_identical(&fast, &reference, &format!("co-splice step {step}"));
    }

    // 2. Changing shape arity (+1 rect) fails closed cleanly to a full rebuild and matches bit-for-bit.
    extra_f.set(true);
    extra_r.set(true);
    rev_f.set(7);
    rev_r.set(7);
    if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(fast.frame(DT));
    assert!(reference.frame(DT));
    assert!(
        fast.core().tree.build_gen > build0,
        "arity change must fall back cleanly to full build"
    );
    assert_bit_identical(&fast, &reference, "arity-change fallback");
    assert!(
        fast.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Rect))
            .count()
            >= 4
    );
}

#[test]
fn hard_caret_blink_steps_visible_hidden_visible_resting_in_place_with_exact_damage() {
    struct HardOnlyScene {
        edit: TextEdit,
    }

    fn view(s: &HardOnlyScene, _: &mut Cx<HardOnlyScene>) -> El {
        col()
            .size(240.0, 120.0)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(200.0, 36.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut HardOnlyScene| &mut s.edit),
            )
            .child(
                el().key("trailing")
                    .size(40.0, 16.0)
                    .fill(BAR_A),
            )
    }

    let find_caret = |rt: &Runtime<HardOnlyScene>| -> usize {
        let want = crate::runtime::paint::blend::premul(
            CARET_COLOR,
            1.0,
            rt.core().paint.srgb_blend(),
        );
        rt.instances
            .iter()
            .position(|q| {
                q.kind() == Some(crate::render::Kind::Rect)
                    && (0..4).all(|k| (q.fill[k] - want[k]).abs() < 1e-3)
            })
            .expect("visible hard-blink caret rect")
    };

    let make = |with_wall_clock: bool| {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let mut rt = Runtime::new(
            HardOnlyScene { edit },
            view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_system_caret_blink(Some((0.5, 0.5)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        if with_wall_clock {
            rt.core_mut().wall_start = Some(crate::time::now());
            let mut clock = crate::ManualClock::new(60.0);
            clock.seek(1.0);
            rt.core_mut().frame.set_test_clock(clock);
        }
        assert!(!rt.frame(0.0), "hard blink uses discrete wakes, not continuous animation");
        rt
    };

    // 1. Direct `loop_step` path across Visible -> Hidden -> Visible -> Hidden -> Resting.
    let mut fast = make(true);
    let mut ordinary = make(true);
    let caret_at = find_caret(&fast);
    let base_fill = fast.instances[caret_at].fill;
    let base_rect = fast.instances[caret_at].rect;
    let len0 = fast.instances.len();
    let build0 = fast.core().tree.build_gen;
    assert!(caret_at + 1 < len0, "trailing sibling instance must sit after caret");

    let step_and_verify = |fast: &mut Runtime<HardOnlyScene>,
                           ordinary: &mut Runtime<HardOnlyScene>,
                           now: f64,
                           dt: f64,
                           want_fill: [f32; 4],
                           label: &str| {
        fast.core_mut().frame.test_clock_mut().unwrap().seek(now);
        let patched = fast
            .core_mut()
            .loop_step(dt)
            .unwrap_or_else(|e| panic!("{label}: loop_step failed: {e}"));
        assert_eq!(patched, vec![caret_at as u32], "{label}: must patch only caret slot");
        assert_eq!(fast.instances.len(), len0, "{label}: instances.len() must stay constant");
        assert_eq!(fast.core().tree.build_gen, build0, "{label}: must skip full build");
        assert_eq!(fast.instances[caret_at].fill, want_fill, "{label}: caret fill mismatch");
        assert_eq!(fast.instances[caret_at].rect, base_rect, "{label}: caret rect must stay stable");

        // Verify scissor damage bounds cover the caret even when fill == [0.0; 4] on Hidden.
        let dmg = rune_render_core::damaged::cull::patched_bounds(&fast.instances, caret_at, 240, 120);
        assert!(dmg[2] > dmg[0] && dmg[3] > dmg[1], "{label}: empty damage rect {dmg:?}");
        assert!(
            (dmg[0] as f32) <= base_rect[0] + 0.5
                && (dmg[1] as f32) <= base_rect[1] + 0.5
                && (dmg[2] as f32) >= base_rect[0] + base_rect[2] - 0.5
                && (dmg[3] as f32) >= base_rect[1] + base_rect[3] - 0.5,
            "{label}: damage rect {dmg:?} must cover caret {base_rect:?}"
        );

        ordinary.core_mut().frame.test_clock_mut().unwrap().seek(now);
        if let Some(fast) = ordinary.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        ordinary.frame(dt);
        assert_bit_identical(fast, ordinary, label);
    };

    step_and_verify(&mut fast, &mut ordinary, 1.5, 0.5, [0.0; 4], "loop_step Visible->Hidden");
    assert!((fast.core().edit.caret_blink.due().expect("Hidden arms next wake").1 - 2.0).abs() < 1e-6);

    step_and_verify(&mut fast, &mut ordinary, 2.0, 0.5, base_fill, "loop_step Hidden->Visible");
    assert!((fast.core().edit.caret_blink.due().expect("Visible arms next wake").1 - 2.5).abs() < 1e-6);

    let idle = crate::runtime::selection::blink::IDLE_TIMEOUT_SECS;
    step_and_verify(&mut fast, &mut ordinary, 1.0 + idle - 0.5, idle - 1.5, [0.0; 4], "loop_step pre-rest Hidden");
    assert!((fast.core().edit.caret_blink.due().expect("caps wake at idle timeout").1 - (1.0 + idle)).abs() < 1e-6);

    step_and_verify(&mut fast, &mut ordinary, 1.0 + idle, 0.5, base_fill, "loop_step Hidden->Resting");
    assert_eq!(fast.core().edit.caret_blink.due(), None, "Resting clears blink due");
    assert_eq!(fast.wake_deadline(), None, "Resting schedules zero future wakes");

    // 2. `try_patch_quiet_loops` via `Runtime::frame(dt)` across Visible -> Hidden -> Visible -> Resting.
    let mut quiet = make(false);
    let mut ref_rt = make(false);
    let q_caret = find_caret(&quiet);
    let q_base_fill = quiet.instances[q_caret].fill;
    let q_len0 = quiet.instances.len();
    let q_build0 = quiet.core().tree.build_gen;

    for (dt, want_fill, expect_wake, label) in [
        (0.5, [0.0; 4], Some(1.0), "quiet Visible->Hidden"),
        (0.5, q_base_fill, Some(1.5), "quiet Hidden->Visible"),
        (idle - 1.5, [0.0; 4], Some(idle), "quiet pre-rest Hidden"),
        (0.5, q_base_fill, None, "quiet Hidden->Resting"),
    ] {
        if let Some(fast) = ref_rt.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        assert!(!quiet.frame(dt));
        assert!(!ref_rt.frame(dt));
        assert_eq!(quiet.core().tree.build_gen, q_build0, "{label}: must skip full build");
        assert_eq!(quiet.instances.len(), q_len0, "{label}: constant instances.len()");
        assert_eq!(quiet.instances[q_caret].fill, want_fill, "{label}: fill parity");
        match expect_wake {
            Some(due) => assert!((quiet.wake_deadline().expect(label) - due).abs() < 1e-6),
            None => assert_eq!(quiet.wake_deadline(), None, "{label}: zero wakes on Resting"),
        }
        assert_bit_identical(&quiet, &ref_rt, label);
    }

    // 3. `loop_step_checked` verifies bit-exact parity against ordinary build.
    let mut checked = make(false);
    for (dt, label) in [(0.5, "checked Visible->Hidden"), (0.5, "checked Hidden->Visible")] {
        assert_eq!(
            checked.core_mut().loop_step_checked(dt),
            Err("checked against an ordinary frame"),
            "{label}"
        );
        if let Some(fast) = checked.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        checked.frame(dt);
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "{label}");
    }
}

#[test]
fn scroll_and_offset_fast_paths_unblock_paused_and_exact_active_rewind() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn attach_clock<S: 'static>(rt: &mut Runtime<S>, hz: f64, start_s: f64) {
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.core_mut().wall_start = Some(crate::time::now());
        let mut clock = ManualClock::new(hz);
        clock.seek(start_s);
        rt.core_mut().frame.set_test_clock(clock);
    }
    fn assert_rewind_eq(actual: &Rewind, expected: &Rewind, label: &str) {
        let ca = actual.freeze();
        let cb = expected.freeze();
        assert_eq!(ca.len(), cb.len(), "{label}: rewind frame count mismatch");
        for k in 0..ca.len() {
            assert_eq!(ca.frame(k), cb.frame(k), "{label}: rewind frame {k} differed");
            assert_eq!(ca.changes(k), cb.changes(k), "{label}: rewind changes {k} differed");
        }
    }

    // 1. Scroll with keyed visible children: active Rewind runs exact at 1.0x with tape parity,
    //    unkeyed children run at 1.25x, keyed 1.25x fails closed while recording, unblocks when
    //    paused, and forces a sync frame on resume.
    const SCROLL_DT: f64 = 1.0 / 128.0;
    struct ScrollRewindState {
        keyed_children: bool,
        rewind: Rewind,
    }
    fn scroll_view(s: &ScrollRewindState, _: &mut Cx<ScrollRewindState>) -> El {
        let card = |k: &'static str, c: Color| {
            let e = el().size(260.0, 36.0).fill(c);
            if s.keyed_children { e.key(k) } else { e }
        };
        let list = col()
            .w_full()
            .pt(80.0)
            .gap(12.0)
            .child(card("c1", BAR_A))
            .child(card("c2", BAR_B))
            .child(el().size(10.0, 480.0));
        col().size(360.0, 380.0).child(
            col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let make_scroll = |scale: f32, keyed_children: bool| {
        let mut rt = Runtime::new(
            ScrollRewindState { keyed_children, rewind: Rewind::new() },
            scroll_view,
            (360.0, 380.0),
            Env::new(true, scale),
        );
        attach_clock(&mut rt, 128.0, 1.0);
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.record_rewind(Some(&s.rewind));
            tx.scroll_to("vp", 0.0, 180.0);
        });
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + SCROLL_DT);
        rt.frame(SCROLL_DT);
        rt
    };

    for (scale, keyed, label) in [
        (1.0, true, "scroll-1x-keyed"),
        (1.25, false, "scroll-1.25x-unkeyed"),
    ] {
        let (mut fast, mut ref_rt) = (make_scroll(scale, keyed), make_scroll(scale, keyed));
        assert_eq!(fast.core().paint.keep.or_init().cycles.scrolls.len(), 1, "{label}");
        let mut now = 1.0 + SCROLL_DT;
        let mut hits = 0usize;
        for step in 0..30usize {
            now += SCROLL_DT;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            ref_rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            if fast.core_mut().loop_step(SCROLL_DT).is_ok() {
                hits += 1;
            } else {
                fast.frame(SCROLL_DT);
            }
            if let Some(f) = ref_rt.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
            ref_rt.frame(SCROLL_DT);
            assert_bit_identical(&fast, &ref_rt, &format!("{label} step={step}"));
        }
        assert!(hits >= 3, "{label}: expected >= 3 scroll loop_step hits, got {hits}");
        assert_rewind_eq(&fast.state.rewind, &ref_rt.state.rewind, label);
    }

    let mut frac = make_scroll(1.25, true);
    assert_eq!(frac.core().paint.keep.or_init().cycles.scrolls.len(), 1);
    let mut now = 1.0 + 2.0 * SCROLL_DT;
    frac.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
    assert_eq!(
        frac.core_mut().loop_step(SCROLL_DT),
        Err("motion: a scroll"),
        "non-pow2 keyed scroll must fail closed while Rewind is actively recording"
    );
    drop(frac.state.rewind.freeze());
    let frozen_frames = frac.state.rewind.frames();
    let mut paused_hits = 0usize;
    for _ in 0..4usize {
        if frac.core_mut().loop_step(SCROLL_DT).is_ok() {
            paused_hits += 1;
            now += SCROLL_DT;
            frac.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        } else {
            break;
        }
    }
    assert!(paused_hits >= 3, "paused Rewind must unblock fractional keyed scroll, got {paused_hits}");
    assert_eq!(frac.state.rewind.frames(), frozen_frames, "paused Rewind must stay frozen");
    frac.state.rewind.resume();
    assert_eq!(
        frac.core_mut().loop_step(SCROLL_DT),
        Err("rewind: needs sync"),
        "resuming Rewind must force a sync frame before the next loop_step"
    );
    frac.frame(SCROLL_DT);
    assert_eq!(frac.state.rewind.frames(), frozen_frames + 1);

    // 2. Rigid `OffsetTrackSlot` at 1.25x with keyed mover: patches in place under active Rewind
    //    (both quiet `frame()` and `loop_step()`) with tape parity, and stays unblocked paused.
    struct OffsetRewindState {
        x: f32,
        rewind: Rewind,
    }
    fn offset_view(s: &OffsetRewindState, _: &mut Cx<OffsetRewindState>) -> El {
        el().w_full().h_full().fill(CARET_COLOR).child(
            el().key("clip")
                .absolute(40.0, 64.0)
                .size(160.0, 80.0)
                .clip_soft(0.0)
                .child(
                    el().key("mover")
                        .absolute(16.0, 16.0)
                        .size(40.0, 24.0)
                        .fill(SEL_COLOR)
                        .hit()
                        .motion_snaps()
                        .offset(s.x, 0.0),
                ),
        )
    }
    let make_offset = || {
        let mut rt = Runtime::new(
            OffsetRewindState { x: 0.0, rewind: Rewind::new() },
            offset_view,
            (260.0, 160.0),
            Env::new(true, 1.25),
        );
        attach_clock(&mut rt, 60.0, 1.0);
        rt.frame(0.0);
        rt.pointer_move(4.0, 4.0);
        rt.update(|s, tx| {
            tx.record_rewind(Some(&s.rewind));
            s.x = 40.0;
            tx.motion_curve(rune_motion::Curve::tween(0.4, Easing::LINEAR));
        });
        rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(1.0 + DT);
        rt.frame(DT);
        rt
    };
    let (mut ofast, mut oref) = (make_offset(), make_offset());
    assert_eq!(ofast.core().paint.keep.or_init().cycles.offsets.len(), 1);
    let mut onow = 1.0 + DT;
    let q0 = ofast.core().paint.fast.or_init().quiet_loop_patches;
    for step in 0..5usize {
        onow += DT;
        ofast.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
        oref.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
        if let Some(f) = oref.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
        ofast.frame(DT);
        oref.frame(DT);
        assert_bit_identical(&ofast, &oref, &format!("offset quiet step={step}"));
    }
    assert!(ofast.core().paint.fast.or_init().quiet_loop_patches > q0);
    let mut ohits = 0usize;
    for step in 0..8usize {
        onow += DT;
        ofast.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
        oref.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
        if ofast.core_mut().loop_step(DT).is_ok() {
            ohits += 1;
        } else {
            ofast.frame(DT);
        }
        if let Some(f) = oref.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
        oref.frame(DT);
        assert_bit_identical(&ofast, &oref, &format!("offset loop_step step={step}"));
    }
    assert!(ohits >= 3, "expected >= 3 active-Rewind offset loop_step hits, got {ohits}");
    assert_rewind_eq(&ofast.state.rewind, &oref.state.rewind, "offset-1.25x");

    let ofrozen = ofast.state.rewind.frames();
    let mut opaused_hits = 0usize;
    for _ in 0..4usize {
        onow += DT;
        ofast.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
        if ofast.core_mut().loop_step(DT).is_ok() {
            opaused_hits += 1;
        } else {
            ofast.frame(DT);
        }
    }
    assert!(opaused_hits >= 1, "paused Rewind must keep offset loop_step unblocked");
    assert_eq!(ofast.state.rewind.frames(), ofrozen);
    ofast.state.rewind.resume();
    onow += DT;
    ofast.core_mut().frame.test_clock_mut().expect("manual clock").seek(onow);
    assert_eq!(ofast.core_mut().loop_step(DT), Err("rewind: needs sync"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn counter_slide_in_stationary_scroll_spatial_scope_patches_and_falls_back_on_scroll() {
    use crate::{LoopSpec, text};

    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(true);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let band = LoopSpec::slide(1.0, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
        let counter = LoopSpec::slide(1.0, [0.0, 0.0], [-120.0 / 240.0, 0.0]).easing(Easing::LINEAR);
        col().size(320.0, 200.0).child(
            col().key("vp").size(320.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                el().size(320.0, 600.0).child(
                    el().absolute(20.0, 100.0)
                        .size(60.0, 24.0)
                        .clip_fade(14.0, 0.0, 14.0, 0.0)
                        .looping(band)
                        .child(
                            el().absolute(0.0, 0.0)
                                .size(240.0, 24.0)
                                .looping(counter)
                                .child(
                                    text("Thinking through the plan...")
                                        .font(TextStyle::new(13.0, 400.0))
                                        .color(Color::WHITE)
                                        .w(240.0)
                                        .nowrap(),
                                ),
                        ),
                ),
            ),
        )
    }
    let make = |scroll_y: f32, live: bool| -> (Runtime<()>, f64) {
        let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        let mut now = 1.0;
        if live {
            rt.core_mut().wall_start = Some(crate::time::now());
            let mut clock = ManualClock::new(60.0);
            clock.seek(now);
            rt.core_mut().frame.set_test_clock(clock);
        }
        rt.frame(0.0);
        if scroll_y > 0.0 {
            rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, scroll_y));
            rt.frame(0.0);
        }
        for _ in 0..12 {
            now += DT;
            if live { rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now); }
            rt.frame(DT);
        }
        if let Some(f) = rt.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
        now += DT;
        if live { rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(now); }
        rt.frame(DT);
        (rt, now)
    };

    for scroll_y in [0.0f32, 60.0] {
        let (mut checked, _) = make(scroll_y, false);
        let (mut fast, mut now) = make(scroll_y, true);
        let (sid, vp_id) = {
            let core = fast.core();
            assert!(core.paint.spatial.is_active(), "scroll_y={scroll_y}: expected active spatial tree");
            let slides = &core.paint.keep.or_init().cycles.slides;
            assert_eq!(slides.len(), 1, "scroll_y={scroll_y}: expected 1 recorded counter slide");
            let sid = core.paint.spatial.cur_sid_of(slides[0].window);
            assert_ne!(sid, 0, "scroll_y={scroll_y}: counter slide must sit in non-zero spatial scope");
            let slice = &fast.instances[slides[0].instances.clone()];
            assert!(slice.iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)));
            assert!(slice.iter().all(|q| q.spatial_id() == sid));
            (sid, core.paint.spatial.entries[usize::from(sid)].node_id)
        };
        assert!((fast.core().scroll.scrolls[&vp_id].offset - f64::from(scroll_y)).abs() < 1e-6);

        let paints0 = fast.core().paint_count();
        for step in 1..=6usize {
            assert_eq!(
                checked.core_mut().loop_step_checked(DT),
                Err("checked against an ordinary frame"),
                "scroll_y={scroll_y} step={step}: loop_step_checked must accept"
            );
            checked.frame(DT);
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "scroll_y={scroll_y} step={step}");

            now += DT;
            fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
            let patched = fast.core_mut().loop_step(DT).unwrap_or_else(|why| {
                panic!("scroll_y={scroll_y} step={step}: loop_step refused: {why}")
            });
            assert!(!patched.is_empty(), "scroll_y={scroll_y} step={step}: expected patched slots");
            assert_eq!(fast.core().paint_count(), paints0);
            if scroll_y > 0.0 {
                let hints = fast.core().paint.spatial.damage_hints.as_ref().expect("damage hints");
                assert_eq!(hints.full_reason, None, "step={step}: expected partial spatial damage");
                assert!(!hints.dirty_rects().is_empty(), "step={step}: expected non-empty dirty rects");
                assert!(
                    hints.dirty_rects().iter().all(|r| r[1] >= 20 && r[3] <= 80),
                    "step={step}: expected window-space dirty rects shifted by -{scroll_y}, got {:?}",
                    hints.dirty_rects()
                );
            }
        }

        let (mut qfast, mut qnow) = make(scroll_y, true);
        let (mut qref, _) = make(scroll_y, true);
        let (q0, b0) = (qfast.core().paint.fast.or_init().quiet_loop_patches, qfast.core().tree.build_gen);
        for step in 1..=3usize {
            qnow += DT;
            qfast.core_mut().frame.test_clock_mut().expect("manual clock").seek(qnow);
            qref.core_mut().frame.test_clock_mut().expect("manual clock").seek(qnow);
            if let Some(f) = qref.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
            assert!(qfast.frame(DT));
            assert!(qref.frame(DT));
            assert_eq!(qfast.core().tree.build_gen, b0, "scroll_y={scroll_y} quiet step={step}");
            assert_bit_identical(&qfast, &qref, &format!("spatial counter quiet scroll_y={scroll_y} step={step}"));
        }
        assert!(qfast.core().paint.fast.or_init().quiet_loop_patches > q0);

        // Unpainted offset drift rejects `slots_hold` even without `stale()`.
        let (mut drift, mut dnow) = make(scroll_y, true);
        let drift_id = drift.core().paint.spatial.entries[usize::from(sid)].node_id;
        drift.core_mut().scroll.scrolls.get_mut(&drift_id).expect("scroll").offset = f64::from(scroll_y) + 4.0;
        dnow += DT;
        drift.core_mut().frame.test_clock_mut().expect("manual clock").seek(dnow);
        assert_eq!(drift.core_mut().loop_step(DT), Err("a slot moved"));

        // Wheel delta immediately rejects `loop_step` and falls back to a full `build()`.
        fast.wheel(160.0, 80.0, -40.0);
        now += DT;
        fast.core_mut().frame.test_clock_mut().expect("manual clock").seek(now);
        assert!(fast.core_mut().loop_step(DT).is_err(), "scroll_y={scroll_y}: wheel must reject loop_step");
        let (p_before, b_before) = (fast.core().paint_count(), fast.core().tree.build_gen);
        fast.frame(DT);
        assert!(fast.core().paint_count() > p_before && fast.core().tree.build_gen > b_before);
    }

    // Pinned (`stick_bottom: true`) viewport settled at `max == 60.0`: stationary ticks patch in
    // place, while mutating only raw `st.offset` (`60.0 -> 56.0`) while still pinned fails closed.
    fn pinned_view(_: &(), _: &mut Cx<()>) -> El {
        let band = LoopSpec::slide(1.0, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
        let counter = LoopSpec::slide(1.0, [0.0, 0.0], [-120.0 / 240.0, 0.0]).easing(Easing::LINEAR);
        col().size(320.0, 200.0).child(
            col().key("vp").size(320.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(
                el().size(320.0, 260.0).child(
                    el().absolute(20.0, 140.0).size(60.0, 24.0).clip_fade(14.0, 0.0, 14.0, 0.0).looping(band).child(
                        el().absolute(0.0, 0.0).size(240.0, 24.0).looping(counter).child(
                            text("Thinking through the plan...").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE).w(240.0).nowrap(),
                        ),
                    ),
                ),
            ),
        )
    }
    let mut pinned = Runtime::new((), pinned_view, (320.0, 200.0), Env::new(true, 1.0));
    pinned.set_system_reduced_motion(false);
    pinned.set_live_visible(true);
    let mut pnow = 1.0;
    pinned.core_mut().wall_start = Some(crate::time::now());
    let mut pclock = ManualClock::new(60.0);
    pclock.seek(pnow);
    pinned.core_mut().frame.set_test_clock(pclock);
    pinned.frame(0.0);
    for _ in 0..12 {
        pnow += DT;
        pinned.core_mut().frame.test_clock_mut().expect("manual clock").seek(pnow);
        pinned.frame(DT);
    }
    if let Some(f) = pinned.core_mut().paint.fast.get_mut() { f.idle_stamp = None; }
    pnow += DT;
    pinned.core_mut().frame.test_clock_mut().expect("manual clock").seek(pnow);
    pinned.frame(DT);
    let pvp_id = {
        let core = pinned.core();
        assert!(core.paint.spatial.is_active());
        let slides = &core.paint.keep.or_init().cycles.slides;
        assert_eq!(slides.len(), 1);
        let sid = core.paint.spatial.cur_sid_of(slides[0].window);
        assert_ne!(sid, 0);
        core.paint.spatial.entries[usize::from(sid)].node_id
    };
    assert!(pinned.core().scroll.scrolls[&pvp_id].pinned());
    assert!((pinned.core().scroll.scrolls[&pvp_id].offset - 60.0).abs() < 1e-6);
    pnow += DT;
    pinned.core_mut().frame.test_clock_mut().expect("manual clock").seek(pnow);
    assert!(!pinned.core_mut().loop_step(DT).expect("unchanged pinned counter slide must patch").is_empty());
    pinned.core_mut().scroll.scrolls.get_mut(&pvp_id).expect("scroll").offset = 56.0;
    assert!(pinned.core().scroll.scrolls[&pvp_id].pinned());
    pnow += DT;
    pinned.core_mut().frame.test_clock_mut().expect("manual clock").seek(pnow);
    assert_eq!(pinned.core_mut().loop_step(DT), Err("a slot moved"));
}
