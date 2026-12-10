//! Unit tests for `CaretPulseSlot` (`AnimSource::CARET_PULSE`) and same-length in-place
//! `VersionedShapeSlot` splicing inside `RuntimeCore::loop_step`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::render::{Instance, KIND_GLYPH, KIND_RECT};
use crate::rewind::Rewind;
use crate::runtime::AnimSource;
use crate::runtime::selection::blink::{IDLE_TIMEOUT_SECS, PULSE_MIN_ALPHA, pulse_alpha};
use crate::{
    CaretStyle, Color, Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, icon, text_input,
};

const CARET_COLOR: Color = Color {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const SEL_COLOR: Color = Color {
    r: 0.2,
    g: 0.4,
    b: 0.9,
    a: 0.3,
};
const BAR_A: Color = Color {
    r: 0.2,
    g: 0.75,
    b: 0.45,
    a: 1.0,
};
const BAR_B: Color = Color {
    r: 0.9,
    g: 0.35,
    b: 0.2,
    a: 1.0,
};

static TEST_SPINNER: crate::Icon = crate::Icon {
    name: "caret-shape-test-spinner",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn caret_index<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances
        .iter()
        .position(|q| {
            q.params[1] == KIND_RECT && q.fill[3] > 0.0 && q.rect[2] > 0.0 && q.rect[2] <= 6.0
        })
        .expect("expected visible caret rect instance")
}

#[test]
fn caret_pulse_runs_on_loop_step_bit_exact_and_falls_back_on_guards() {
    const DT: f64 = 1.0 / 60.0;
    struct PulseState {
        edit: TextEdit,
        cached: bool,
        rewind: Rewind,
    }
    fn view(s: &PulseState, _: &mut Cx<PulseState>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 40.0)
            .caret(CARET_COLOR, SEL_COLOR)
            .caret_blink(true)
            .caret_style(
                CaretStyle::new()
                    .width(2.0)
                    .radius(1.0)
                    .pulse(Duration::from_secs(1)),
            )
            .on_edit(|s: &mut PulseState| &mut s.edit);
        if s.cached {
            field = col().key("cached").size(200.0, 40.0).cache().child(field);
        }
        col().size(220.0, 60.0).child(field)
    }

    let make = |cached: bool| {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let mut rt = Runtime::new(
            PulseState {
                edit,
                cached,
                rewind: Rewind::new(),
            },
            view,
            (220.0, 60.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.window_focus(true);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(0.0);
        rt
    };

    // 1. Virtual-clock `loop_step_checked`: bit-for-bit parity with ordinary paint across a full pulse cycle.
    let mut checked = make(false);
    assert_ne!(
        checked.core().motion.anim_sources() & AnimSource::CARET_PULSE,
        0
    );
    for step in 1..=10 {
        let res = checked.core_mut().loop_step_checked(0.08);
        assert_eq!(
            res,
            Err("checked against an ordinary frame"),
            "pulse checked step {step}"
        );
        checked.frame(0.08);
        assert_eq!(
            checked.core_mut().loop_checked(),
            Some((0, 0.0)),
            "pulse checked step {step}: caret alpha must match ordinary paint bit-for-bit"
        );
    }

    // 2. Real `loop_step`: patches ONLY the caret `KIND_RECT`, skips full paint, and matches reference bytes & Rewind.
    let (mut fast, mut ordinary) = (make(false), make(false));
    let caret_at = caret_index(&fast);
    let paints0 = fast.core().paint_count();
    for step in 1..=6u32 {
        let wall_t = f64::from(step) * 0.08;
        fast.core_mut().wall_start = Some(
            crate::time::now()
                .checked_sub(Duration::from_secs_f64(wall_t))
                .unwrap_or_else(crate::time::now),
        );
        let patched = fast
            .core_mut()
            .loop_step(DT)
            .expect("pulsing caret must run inside loop_step");
        assert_eq!(
            patched,
            vec![caret_at as u32],
            "step {step}: must patch only the caret rect"
        );
        ordinary.core_mut().set_loop_check_clock(fast.core().clock);
        ordinary.frame(DT);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&ordinary.core().instances),
            "step {step}: loop_step caret instances must match ordinary paint bit-for-bit"
        );
        let expected_a = pulse_alpha(fast.core().clock, 1.0);
        assert!((fast.core().instances[caret_at].fill[3] - expected_a).abs() < 1e-5);
        assert!(expected_a >= PULSE_MIN_ALPHA);
    }
    assert_eq!(
        fast.core().paint_count(),
        paints0,
        "pulsing caret loop_step must skip full paint"
    );
    let clip_fast = fast.state.rewind.freeze();
    let clip_ref = ordinary.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_ref.len());
    for k in 0..clip_fast.len() {
        assert_eq!(
            clip_fast.frame(k),
            clip_ref.frame(k),
            "caret rewind frame {k}"
        );
        assert_eq!(
            clip_fast.changes(k),
            clip_ref.changes(k),
            "caret rewind changes {k}"
        );
    }

    // 3. Reaching `IDLE_TIMEOUT_SECS` falls back cleanly so ordinary paint transitions to `Resting`.
    let mut idle_rt = make(false);
    idle_rt.core_mut().clock = IDLE_TIMEOUT_SECS - 0.005;
    assert_eq!(
        idle_rt.core_mut().loop_step_checked(DT),
        Err("motion: a pulsing caret"),
        "idle timeout transition must fall back to ordinary frame"
    );

    // 4. Cached input (`El::cache`) must refuse `loop_step` so the cache texture re-renders.
    let mut cached_rt = make(true);
    cached_rt.core_mut().wall_start = Some(crate::time::now());
    assert_eq!(
        cached_rt.core_mut().loop_step(DT),
        Err("motion: a pulsing caret"),
        "cached pulsing caret must fall back to ordinary paint"
    );

    // 5. Active range selection must refuse `loop_step` cleanly.
    let mut sel_rt = make(false);
    sel_rt.update(|s, _| {
        s.edit.anchor = 0;
        s.edit.focus = 3;
    });
    sel_rt.frame(DT);
    sel_rt.core_mut().wall_start = Some(crate::time::now());
    assert!(
        sel_rt.core_mut().loop_step(DT).is_err(),
        "range selection hides caret and must not pulse on loop_step"
    );
}

#[test]
fn versioned_shape_same_length_splices_in_loop_step_and_length_change_falls_back() {
    const DT: f64 = 1.0 / 60.0;
    struct ShapeLoopState {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
        rewind: Rewind,
    }
    fn view(s: &ShapeLoopState, _: &mut Cx<ShapeLoopState>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra_bar = Rc::clone(&s.extra_bar);
        col()
            .key("root")
            .size(200.0, 100.0)
            .padding(8.0)
            .gap(8.0)
            .child(
                icon(&TEST_SPINNER, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(el().key("bars").size(120.0, 24.0).shape_with_rev(
                Rc::clone(&rev),
                move |[_w, h], _, sh| {
                    let r = rev.get() as f32;
                    let sh = sh
                        .rect([0.0, 0.0, 12.0 + r * 6.0, h], BAR_A)
                        .rect([50.0, 0.0, 16.0 + r * 4.0, h], BAR_B);
                    if extra_bar.get() {
                        sh.rect([100.0, 0.0, 8.0, h], BAR_A)
                    } else {
                        sh
                    }
                },
            ))
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let extra_bar = Rc::new(Cell::new(false));
        let mut rt = Runtime::new(
            ShapeLoopState {
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra_bar),
                rewind: Rewind::new(),
            },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(0.0);
        (rt, rev, extra_bar)
    };

    // 1. Virtual-clock `loop_step_checked` parity on a same-length passive rev bump.
    let (mut checked, rev_c, _) = make();
    rev_c.set(1);
    assert_eq!(
        checked.core_mut().loop_step_checked(DT),
        Err("checked against an ordinary frame"),
        "same-length shape rev bump must take loop_step_checked"
    );
    checked.frame(DT);
    assert_eq!(
        checked.core_mut().loop_checked(),
        Some((0, 0.0)),
        "spliced shape instances must match ordinary paint bit-for-bit"
    );

    // 2. Real `loop_step`: splices both bars in place alongside the spinner without full paint.
    let (mut fast, rev_f, extra_f) = make();
    let (mut ordinary, rev_o, _) = make();
    fast.core_mut().wall_start = Some(crate::time::now());
    let paints0 = fast.core().paint_count();

    rev_f.set(1);
    rev_o.set(1);
    let patched = fast
        .core_mut()
        .loop_step(DT)
        .expect("same-length El::shape_with_rev bump must splice inside loop_step");
    assert_eq!(
        fast.core().paint_count(),
        paints0,
        "in-place shape splice must skip full paint"
    );
    assert!(
        !fast.core().has_dirty_versioned_shape(),
        "spliced rev must be marked painted"
    );
    assert_eq!(
        patched.len(),
        3,
        "must patch 1 spinner glyph + 2 spliced bar rects"
    );

    ordinary.core_mut().set_loop_check_clock(fast.core().clock);
    ordinary.frame(DT);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&ordinary.core().instances),
        "spliced loop_step instances must match ordinary paint bit-for-bit"
    );
    let widths: Vec<f32> = fast
        .core()
        .instances
        .iter()
        .filter(|q| q.params[1] == KIND_RECT)
        .map(|q| q.rect[2])
        .collect();
    assert!(
        widths.contains(&18.0) && widths.contains(&20.0),
        "bars updated to rev 1: {widths:?}"
    );
    assert!(
        fast.core()
            .instances
            .iter()
            .any(|q| q.params[1] == KIND_GLYPH)
    );

    // 3. Length-changing rev bump (2 rects -> 3 rects) declines cleanly without partial mutation.
    let instances_before = fast.core().instances.clone();
    extra_f.set(true);
    rev_f.set(2);
    assert_eq!(
        fast.core_mut().loop_step(DT),
        Err("versioned shape changed"),
        "instance-count change must fall back to ordinary paint"
    );
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&instances_before),
        "declined shape splice must not partially mutate instances"
    );
    fast.frame(DT);
    assert!(
        fast.core_mut().loop_step(DT).is_ok(),
        "loop_step resumes after full paint"
    );
}
