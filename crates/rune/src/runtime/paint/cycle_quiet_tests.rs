//! Unit tests for quiet-frame focused-caret veto fix (hard blink) and quiet loop + pulsing caret
//! + fixed-arity `El::shape_with_rev` co-splicing.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::el::PassiveShapeMode;
use crate::render::KIND_RECT;
use crate::runtime::AnimSource;
use crate::{
    CaretStyle, Color, Cx, Cycle, El, Env, Runtime, TextEdit, TextStyle, col, el, text_input,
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
    let patches0 = fast.core().paint.fast.quiet_loop_patches;

    // 1. Quiet frames while `self.clock < blink_due` (Visible phase) patch in place without vetoing.
    for step in 1..=5u64 {
        reference.core_mut().paint.fast.idle_stamp = None;
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: focused composer must not veto quiet loop patch before blink_due"
        );
        assert_eq!(fast.core().paint.fast.quiet_loop_patches, patches0 + step);
        assert_bit_identical(&fast, &reference, &format!("hard blink visible step {step}"));
        assert_eq!(
            fast.core().edit.caret_blink.due().map(|(_, d)| d),
            Some(blink_due),
            "caret_blink.due() must remain armed across quiet loop patches"
        );
    }

    // 2. Crossing the first blink deadline (`Visible -> Hidden`) triggers an ordinary rebuild and
    //    arms the next blink deadline without marking `cycles.mixed`.
    let dt_to_toggle = (blink_due - fast.core().clock) + 0.01;
    reference.core_mut().paint.fast.idle_stamp = None;
    assert!(fast.frame(dt_to_toggle));
    assert!(reference.frame(dt_to_toggle));
    assert!(
        fast.core().tree.build_gen > build0,
        "blink toggle frame must run ordinary build to flip caret visibility"
    );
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
    let patches1 = fast.core().paint.fast.quiet_loop_patches;
    for step in 1..=5u64 {
        reference.core_mut().paint.fast.idle_stamp = None;
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build1,
            "hidden step {step}: quiet loop patch must stay active across Hidden phase"
        );
        assert_eq!(fast.core().paint.fast.quiet_loop_patches, patches1 + step);
        assert_bit_identical(&fast, &reference, &format!("hard blink hidden step {step}"));
    }

    // 4. Crossing the second blink deadline (`Hidden -> Visible`) flips the caret back on cleanly.
    let dt_to_toggle_2 = (blink_due_2 - fast.core().clock) + 0.01;
    reference.core_mut().paint.fast.idle_stamp = None;
    assert!(fast.frame(dt_to_toggle_2));
    assert!(reference.frame(dt_to_toggle_2));
    assert!(fast.core().tree.build_gen > build1);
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
    let patches0 = fast.core().paint.fast.quiet_loop_patches;

    // 1. Consecutive quiet frames bumping the fixed-arity passive shape alongside the continuous
    //    cycle and pulsing caret must co-splice all three in place without running full `build()`.
    for step in 1..=6u64 {
        rev_f.set(step);
        rev_r.set(step);
        reference.core_mut().paint.fast.idle_stamp = None;
        assert!(fast.frame(DT));
        assert!(reference.frame(DT));
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: loop + pulsing caret + fixed-arity shape must co-splice without rebuild"
        );
        assert_eq!(fast.core().paint.fast.quiet_loop_patches, patches0 + step);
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
    reference.core_mut().paint.fast.idle_stamp = None;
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
            .filter(|q| q.params[1] == KIND_RECT)
            .count()
            >= 4
    );
}