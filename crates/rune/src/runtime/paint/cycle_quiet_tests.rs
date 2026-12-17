//! Unit tests for quiet-frame focused-caret veto fix (hard blink) and quiet loop + pulsing caret
//! + fixed-arity `El::shape_with_rev` co-splicing.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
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
            .filter(|q| q.params[1] == KIND_RECT)
            .count()
            >= 4
    );
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_direct_slide_mirrors_in_place_and_non_direct_fails_closed() {
    use crate::present::{RetainedLayerId, RetainedLayerSpec};

    struct SlideRetainedScene {
        opacity: f32,
        translate_x: f32,
        layer_id: u64,
    }

    fn view(s: &SlideRetainedScene, _: &mut Cx<SlideRetainedScene>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        let w = 30.0f32;
        let spec = |a: f32, b: f32| {
            rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0])
                .easing(rune_motion::Easing::LINEAR)
        };
        let lit = el()
            .key("lit")
            .absolute(0.0, 0.0)
            .w(w)
            .h_full()
            .looping(spec(1.0, -52.0 / w))
            .child(
                crate::text("Working")
                    .font(font)
                    .color(Color::WHITE)
                    .absolute(0.0, 0.0),
            );
        let sheen = el()
            .key("sheen")
            .absolute(0.0, 0.0)
            .w(w)
            .h_full()
            .clip_fade(w / 2.0, 0.0, w / 2.0, 0.0)
            .looping(spec(-1.0, 52.0 / w))
            .child(lit);
        let label = crate::row()
            .key("label-row")
            .child(
                crate::text("Working")
                    .key("label")
                    .font(font)
                    .color(Color {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.4,
                    }),
            )
            .child(sheen);
        let mut ret_spec = RetainedLayerSpec::new(RetainedLayerId(s.layer_id));
        if (s.opacity - 1.0).abs() > 1e-4 {
            ret_spec = ret_spec.with_opacity(s.opacity);
        }
        if s.translate_x != 0.0 {
            ret_spec = ret_spec.with_translation(rune_motion::Vec2::new(s.translate_x, 0.0));
        }
        el().w_full().h_full().fill(Color::BLACK).child(
            el().key("ret")
                .absolute(20.0, 20.0)
                .size(180.0, 40.0)
                .retained_layer(ret_spec)
                .child(label),
        )
    }

    // 1. Stationary Direct retained capture unblocks `loop_step` for its `Slide` window,
    //    stays bit-identical to ordinary frames, and mirrors updated clip/fade into retained content.
    let mut checked = Runtime::new(
        SlideRetainedScene {
            opacity: 1.0,
            translate_x: 0.0,
            layer_id: 9101,
        },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    assert!(checked.frame(0.0));
    assert!(checked.core().has_active_retained_layers());
    assert!(
        !checked.core().paint.keep.or_init().cycles.retained_conflict,
        "stationary Direct retained Slide must not set retained_conflict"
    );
    assert!(!checked.core().paint.keep.or_init().cycles.slides.is_empty());

    let step_dt = 1.0 / 30.0;
    for step in 1..=4 {
        let err = checked
            .core_mut()
            .loop_step_checked(step_dt)
            .expect_err("checked mode defers to ordinary frame");
        assert_eq!(err, "checked against an ordinary frame", "step {step}");
        checked.frame(step_dt);
        let (differ, worst) = checked
            .core_mut()
            .loop_checked()
            .expect("loop_checked result");
        assert_eq!(
            differ, 0,
            "step {step}: retained Direct Slide loop_step diverged (worst={worst})"
        );
    }

    let mut live = Runtime::new(
        SlideRetainedScene {
            opacity: 1.0,
            translate_x: 0.0,
            layer_id: 9102,
        },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    live.wall_start = Some(crate::time::now());
    assert!(live.frame(0.0));
    let slide_range = live.core().paint.keep.or_init().cycles.slides[0].instances.clone();
    assert!(!slide_range.is_empty());
    let before_hash = live
        .core()
        .paint
        .present
        .as_deref()
        .expect("bridge present")
        .contents[0]
        .content_hash;
    live.wall_start = Some(crate::time::now() - Duration::from_secs_f64(0.15));
    let patched = live
        .core_mut()
        .loop_step(step_dt)
        .expect("stationary Direct retained Slide must succeed in loop_step");
    assert!(
        !patched.is_empty(),
        "loop_step must patch the retained Slide instances"
    );
    let bridge = live
        .core()
        .paint
        .present
        .as_deref()
        .expect("bridge still present");
    let content = &bridge.contents[0];
    assert_ne!(
        content.content_hash, before_hash,
        "mirrored Slide clip/fade updates must advance retained content_hash"
    );
    let comp_start = bridge.composited_offset_for_capture(content.z_slot, 0);
    for comp_idx in slide_range {
        let local = comp_idx - comp_start;
        assert_eq!(
            bytemuck::bytes_of(&content.instances[local]),
            bytemuck::bytes_of(&live.instances[comp_idx]),
            "mirrored retained instance {local} must match patched composited clip/fade"
        );
    }

    // 1b. Static recomposition (`SetTranslation`) without changing the splice fingerprint must
    //     immediately revalidate and fail closed in `loop_step` before mutating instances.
    let _ = live.present_send_property(crate::present::PropertyUpdate::SetTranslation {
        id: RetainedLayerId(9102),
        target: rune_motion::Vec2::new(10.0, 0.0),
        spring: None,
    });
    assert!(
        !live.core().has_busy_retained_layers(),
        "static SetTranslation jump leaves presenter non-busy"
    );
    assert!(
        live.core_mut().loop_step(step_dt).is_err(),
        "recomposed translated retained Slide must fail closed in loop_step"
    );

    // 2. Non-Direct (IsolatedGroup opacity < 1.0) and translated Direct captures fail closed.
    for (label, opacity, translate_x, layer_id) in [
        ("isolated", 0.6, 0.0, 9103),
        ("translated", 1.0, 12.0, 9104),
    ] {
        let mut rt = Runtime::new(
            SlideRetainedScene {
                opacity,
                translate_x,
                layer_id,
            },
            view,
            (260.0, 100.0),
            Env::new(true, 1.0),
        );
        assert!(rt.frame(0.0));
        assert!(rt.core().has_active_retained_layers());
        assert!(
            rt.core().paint.keep.or_init().cycles.retained_conflict,
            "{label}: non-stationary or non-Direct retained Slide must fail closed"
        );
        assert_eq!(
            rt.core_mut().loop_step_checked(step_dt).unwrap_err(),
            "retained present",
            "{label}: loop_step must decline"
        );
    }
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
                q.params[1] == KIND_RECT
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

    step_and_verify(&mut fast, &mut ordinary, 60.5, 58.5, [0.0; 4], "loop_step pre-rest Hidden");
    assert!((fast.core().edit.caret_blink.due().expect("caps wake at idle timeout").1 - 61.0).abs() < 1e-6);

    step_and_verify(&mut fast, &mut ordinary, 61.0, 0.5, base_fill, "loop_step Hidden->Resting");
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
        (58.5, [0.0; 4], Some(60.0), "quiet pre-rest Hidden"),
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
