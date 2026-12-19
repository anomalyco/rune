//! Unit tests for `CaretPulseSlot` (`AnimSource::CARET_PULSE`), same-length in-place
//! `VersionedShapeSlot` splicing inside `RuntimeCore::loop_step`, `paint_at_scale` isolation,
//! semi-transparent keyed-cycle fallback, and HiDPI / `pixel_snap(false)` slide `Rewind` parity.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::el::PassiveShapeMode;
use crate::render::Instance;
use crate::rewind::Rewind;
use crate::runtime::selection::blink::{IDLE_TIMEOUT_SECS, PULSE_MIN_ALPHA, pulse_alpha};
use crate::runtime::{AnimSource, RuntimeCore};
use crate::{
    CaretStyle, Color, Cx, Cycle, El, Env, Runtime, TextEdit, TextStyle, col, el, icon, text_input,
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
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

static TEST_SPINNER: crate::Icon = crate::Icon {
    name: "caret-shape-test-spinner",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn caret_index<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances
        .iter()
        .position(|q| {
            q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.0 && q.rect[2] > 0.0 && q.rect[2] <= 6.0
        })
        .expect("expected visible caret rect instance")
}

#[test]
fn caret_pulse_runs_on_loop_step_bit_exact_and_isolates_paint_at_scale() {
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

    // 1. Virtual-clock `loop_step_checked`: bit-for-bit parity across a full pulse cycle.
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

    // 2. Real `loop_step` (monotonic wall_start; wasm32-safe) + `paint_at_scale` isolation.
    let (mut fast, mut ordinary) = (make(false), make(false));
    fast.core_mut().wall_start = Some(crate::time::now());
    let caret_at = caret_index(&fast);
    let paints0 = fast.core().paint_count();
    assert!(
        fast.paint_at_scale(2.0).is_ok(),
        "paint_at_scale must succeed"
    );
    assert!(
        fast.core().paint.keep.or_init().cycles.caret_pulse.is_some(),
        "paint_at_scale must never clear or overwrite live CaretPulseSlot"
    );
    for step in 1..=6u32 {
        let patched = fast
            .core_mut()
            .loop_step(DT)
            .expect("pulsing caret must run inside loop_step");
        assert_eq!(
            patched,
            vec![caret_at as u32],
            "step {step}: must patch only caret rect"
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
        Err("motion: a pulsing caret (idle)"),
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
    assert!(sel_rt.core_mut().loop_step(DT).is_err());
}

#[test]
fn versioned_shape_same_length_splices_in_loop_step_and_hold_decline_is_atomic() {
    const DT: f64 = 1.0 / 60.0;
    struct ShapeLoopState {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
        builds: Rc<Cell<usize>>,
        rewind: Rewind,
    }
    fn view(s: &ShapeLoopState, _: &mut Cx<ShapeLoopState>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra_bar = Rc::clone(&s.extra_bar);
        let builds = Rc::clone(&s.builds);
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
                    builds.set(builds.get() + 1);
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
        let builds = Rc::new(Cell::new(0usize));
        let mut rt = Runtime::new(
            ShapeLoopState {
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra_bar),
                builds: Rc::clone(&builds),
                rewind: Rewind::new(),
            },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(0.0);
        (rt, rev, extra_bar, builds)
    };

    // 1. Virtual-clock `loop_step_checked` parity on a same-length passive rev bump.
    let (mut checked, rev_c, _, _) = make();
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

    // 2. Real `loop_step`: splices in place, preserves `paint_count` so `arm_loop_inline` stays
    //    matched with `held_paint` (missed-drawable safety is preserved by keeping spliced shape
    //    ranges in subsequent `patched` lists until the next full paint), skips full `build()`
    //    (`build_gen` unchanged), and matches ordinary paint byte-for-byte.
    let (mut fast, rev_f, extra_f, builds_f) = make();
    let (mut ordinary, rev_o, _, _) = make();
    fast.core_mut().wall_start = Some(crate::time::now());
    let paints0 = fast.core().paint_count();
    let build_gen0 = fast.core().tree.build_gen;

    rev_f.set(1);
    rev_o.set(1);
    let patched = fast
        .core_mut()
        .loop_step(DT)
        .expect("same-length El::shape_with_rev bump must splice inside loop_step");
    assert_eq!(
        fast.core().tree.build_gen,
        build_gen0,
        "shape splice must skip full build"
    );
    assert_eq!(
        fast.core().paint_count(),
        paints0,
        "shape splice must preserve paint_id so arm_loop_inline keeps matching held_paint"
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
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect))
        .map(|q| q.rect[2])
        .collect();
    assert!(widths.contains(&18.0) && widths.contains(&20.0));
    assert!(
        fast.core()
            .instances
            .iter()
            .any(|q| q.kind() == Some(crate::render::Kind::Glyph))
    );

    // A subsequent clean spinner tick keeps `paint_count` unchanged AND still includes the
    // previously spliced shape indices in `patched` so a missed drawable on the splice frame
    // still uploads them on the next tick.
    let next_patched = fast
        .core_mut()
        .loop_step(DT)
        .expect("clean spinner tick after shape splice");
    assert_eq!(fast.core().paint_count(), paints0);
    assert_eq!(
        next_patched, patched,
        "sticky spliced shape range must stay in patched until next full paint"
    );

    // 3. Length-changing rev bump declines atomically without evicting `ShapeBuilder`'s rev-1 cache.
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
    let builds_after_decline = builds_f.get();
    RuntimeCore::with_passive_shape_mode_in(
        &mut fast,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(DT);
        },
    );
    assert_eq!(
        builds_f.get(),
        builds_after_decline,
        "Hold pass after declined splice must still hit rev-1 ShapeBuilder cache"
    );
    fast.frame(DT);
    let post_build_patched = fast
        .core_mut()
        .loop_step(DT)
        .expect("loop_step resumes after full paint");
    assert_eq!(
        post_build_patched.len(),
        1,
        "full paint must clear sticky spliced shape ranges so clean ticks patch only the spinner"
    );
}

#[test]
fn quiet_zero_shift_shape_splice_with_active_loop_avoids_double_build_and_keeps_loop_step() {
    const DT: f64 = 1.0 / 60.0;
    struct QuietLoopState {
        rev: Rc<Cell<u64>>,
    }
    fn view(s: &QuietLoopState, _: &mut Cx<QuietLoopState>) -> El {
        let rev_c = Rc::clone(&s.rev);
        col()
            .size(200.0, 100.0)
            .child(
                icon(&TEST_SPINNER, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(el().key("chart").size(160.0, 40.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, sh| {
                    let r = rev_c.get() as f32;
                    sh.rect([0.0, 4.0, 12.0 + r * 6.0, h - 8.0], BAR_A)
                        .rect([40.0, 8.0, 10.0 + r * 4.0, h - 12.0], BAR_B)
                },
            ))
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            QuietLoopState {
                rev: Rc::clone(&rev),
            },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        (rt, rev)
    };

    let (mut rt, rev) = make();
    let (mut reference, rev_ref) = make();
    rt.core_mut().wall_start = Some(crate::time::now());

    // Simulate a fallback quiet draw in Hold mode with an active spinner + dirty fixed-arity chart.
    rev.set(1);
    rev_ref.set(1);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(0.1);
        },
    );
    let build_gen_after_hold = rt.core().tree.build_gen;
    assert!(rt.core().has_dirty_versioned_shape());

    // Quiet promotion must splice in place without running a second full `self.build()`,
    // matching a fresh Live pass byte-for-byte while preserving `CyclePaint` slots for `loop_step`.
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        rt.core().last_repaint_spliced(),
        "zero-shift dirty passive shape beside active loop must splice in place"
    );
    assert_eq!(
        rt.core().tree.build_gen,
        build_gen_after_hold,
        "quiet promotion must not run a second full build"
    );

    reference.core_mut().set_loop_check_clock(rt.core().clock);
    reference.frame(0.1);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&reference.core().instances),
        "quiet spliced instances must match full Live paint bit-for-bit"
    );
    assert!(
        rt.core_mut().loop_step(DT).is_ok(),
        "CyclePaint loop slots must stay intact for loop_step immediately after quiet splice"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_loop_inline_recovers_after_missed_drawable_shape_splice() {
    use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};

    const DT: f64 = 1.0 / 60.0;
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };

    struct ArmShapeState {
        rev: Rc<Cell<u64>>,
    }
    fn view(s: &ArmShapeState, _: &mut Cx<ArmShapeState>) -> El {
        let rev_c = Rc::clone(&s.rev);
        col()
            .size(128.0, 64.0)
            .fill(Color {
                r: 0.08,
                g: 0.1,
                b: 0.14,
                a: 1.0,
            })
            .child(
                icon(&TEST_SPINNER, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(el().key("chart").size(120.0, 36.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, sh| {
                    let r = rev_c.get() as f32;
                    sh.rect([4.0, 4.0, 20.0 + r * 14.0, h - 8.0], BAR_A)
                        .rect([60.0, 8.0, 14.0 + r * 8.0, h - 12.0], BAR_B)
                },
            ))
    }

    let size = (128u32, 64u32);
    // Warm GPU pipelines before starting `wall_start` so shader compilation cannot trip `MAX_GAP`.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh_renderers = [
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
    ]
    .into_iter();
    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        ArmShapeState {
            rev: Rc::clone(&rev),
        },
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.core_mut().wall_start = Some(crate::time::now());
    rt.frame(0.0);

    let mut render_whole = |rev_val: u64, steps: &[(f64, f64)], expected: &[Instance]| -> Vec<u8> {
        let mut ref_rt = Runtime::new(
            ArmShapeState {
                rev: Rc::new(Cell::new(rev_val)),
            },
            view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );
        ref_rt.set_system_reduced_motion(false);
        ref_rt.frame(0.0);
        for &(clk, t) in steps {
            ref_rt.core_mut().set_loop_check_clock(clk);
            ref_rt.core_mut().paint.keep.or_insert().cycles.check_t = Some(t);
            ref_rt.frame(DT);
        }
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(expected),
            bytemuck::cast_slice::<Instance, u8>(&ref_rt.core().instances),
            "loop_step instances must match independent reference runtime bit-for-bit"
        );
        let mut fresh = fresh_renderers
            .next()
            .unwrap_or_else(|| Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST;
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("shape-splice-whole"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage,
            view_formats: &[],
        });
        let tv = tex.create_view(&Default::default());
        let rb =
            rune_staging::Readback::new(&gpu.device, "shape-splice-whole-rb", size.0, size.1, 4);
        let clear = ref_rt.clear_color();
        fresh.set_fade_stops(ref_rt.fade_stops());
        fresh.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut ref_rt.text.atlas,
            &ref_rt.instances,
            size,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        fresh.draw_timed(&mut enc, &tv, clear, None);
        rb.copy_from(&mut enc, &tex);
        fresh.submit(&gpu.queue, enc);
        rb.read(&gpu.device)
    };
    let draw = |renderer: &mut Renderer,
                rt: &mut Runtime<ArmShapeState>,
                looped: Option<&Vec<u32>>|
     -> (Vec<u8>, Result<KeptDraw, &'static str>) {
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST;
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("shape-splice-loop"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage,
            view_formats: &[],
        });
        let tv = tex.create_view(&Default::default());
        let rb =
            rune_staging::Readback::new(&gpu.device, "shape-splice-loop-rb", size.0, size.1, 4);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.next_instances(rt.core().paint_count(), looped.cloned(), &rt.instances);
        let mut is_armed = false;
        if let Some(p) = looped {
            let armed = renderer.core.arm_loop_inline(
                &gpu.device,
                &gpu.queue,
                rt.core().paint_count(),
                &rt.instances,
                p,
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
            assert!(
                armed.is_ok(),
                "arm_loop_inline must stay matched to held_paint: {armed:?}"
            );
            is_armed = true;
        }
        renderer.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            size,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        if !(is_armed && renderer.draw_armed(&mut enc, &tv)) {
            renderer.draw_timed(&mut enc, &tv, clear, None);
        }
        let drawn = renderer.damage_drawn();
        rb.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        (rb.read(&gpu.device), drawn)
    };

    // Frame 1: ordinary draw seeds `held_paint` and `held_instances` with rev-0 bars.
    let (_, d1) = draw(&mut renderer, &mut rt, None);
    assert!(d1.is_err());

    // Frames 2-4: prime the retained damage target through direct -> catch-up -> Partial so the
    // missed-drawable recovery below exercises the retained `KeptDraw::Partial` path.
    let mut steps = Vec::new();
    for step in 1..=3 {
        let p = rt.core_mut().loop_step(DT).expect("prime loop_step");
        steps.push((rt.core().clock, rt.core().t));
        let (_, d) = draw(&mut renderer, &mut rt, Some(&p));
        if step <= 2 {
            assert_eq!(d, Ok(KeptDraw::Whole));
        } else {
            assert_eq!(d, Ok(KeptDraw::Partial));
        }
    }

    // Frame 5 (missed drawable): splice rev-1 bars in `loop_step`, then drop the drawable.
    rev.set(1);
    let _missed = rt
        .core_mut()
        .loop_step(DT)
        .expect("rev-1 shape splice in loop_step");
    steps.push((rt.core().clock, rt.core().t));

    // Frame 6: clean spinner tick (no new rev bump) still carries sticky spliced shape range, so
    // `arm_loop_inline` stays matched to `held_paint` and recovers on retained `KeptDraw::Partial`.
    let p6 = rt
        .core_mut()
        .loop_step(DT)
        .expect("clean spinner tick after missed splice");
    steps.push((rt.core().clock, rt.core().t));
    let (px6, d6) = draw(&mut renderer, &mut rt, Some(&p6));
    assert_eq!(
        d6,
        Ok(KeptDraw::Partial),
        "missed-drawable recovery must stay on retained KeptDraw::Partial"
    );
    assert_eq!(
        px6,
        render_whole(1, &steps, &rt.core().instances),
        "missed-drawable rev-1 splice must recover pixel-identically"
    );

    // Frame 7: live rev-2 splice draws directly on retained `KeptDraw::Partial`.
    rev.set(2);
    let p7 = rt
        .core_mut()
        .loop_step(DT)
        .expect("live rev-2 shape splice in loop_step");
    steps.push((rt.core().clock, rt.core().t));
    let (px7, d7) = draw(&mut renderer, &mut rt, Some(&p7));
    assert_eq!(
        d7,
        Ok(KeptDraw::Partial),
        "live rev-2 shape splice must stay on retained KeptDraw::Partial"
    );
    assert_eq!(
        px7,
        render_whole(2, &steps, &rt.core().instances),
        "live rev-2 shape splice must match fresh render pixel-identically"
    );
}

#[test]
fn keyed_cycle_under_semitransparent_ancestor_falls_back_under_active_rewind() {
    const DT: f64 = 1.0 / 60.0;
    struct DimState {
        parent_op: f32,
        rewind: Rewind,
    }
    fn view(s: &DimState, _: &mut Cx<DimState>) -> El {
        let curve = Cycle {
            period: 1.0,
            phase: 0.0,
            stops: CYCLE_STOPS,
            still: 0.6,
            fps: Cycle::DISPLAY_RATE,
        };
        el().size(120.0, 60.0).opacity(s.parent_op).child(
            el().key("dim-dot")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .cycle(curve),
        )
    }

    let mut dim = Runtime::new(
        DimState {
            parent_op: 0.5,
            rewind: Rewind::new(),
        },
        view,
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    dim.set_system_reduced_motion(false);
    dim.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    dim.frame(0.0);
    dim.core_mut().wall_start = Some(crate::time::now());
    assert_eq!(
        dim.core_mut().loop_step(DT),
        Err("rewind: keyed cycle"),
        "semi-transparent ancestor on keyed cycle must fall back under active Rewind"
    );
    // Once Rewind is paused, the same cycle runs on loop_step cleanly.
    drop(dim.state.rewind.freeze());
    assert!(dim.core_mut().loop_step(DT).is_ok());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hidpi_large_x_and_no_pixel_snap_slides_match_full_rewind_bit_for_bit() {
    use crate::row;
    const DT: f64 = 1.0 / 60.0;

    struct ShimmerSt {
        no_snap: bool,
        rewind: Rewind,
    }
    fn shimmer_view(s: &ShimmerSt, _: &mut Cx<ShimmerSt>) -> El {
        let band = rune_motion::LoopSpec::slide(1.2, [0.0, 0.0], [1.0, 0.0]);
        let counter = rune_motion::LoopSpec::slide(1.2, [0.0, 0.0], [-1.0, 0.0]);
        let mut win = el()
            .key("shimmer-win")
            .absolute(513.3, 12.25)
            .size(80.0, 24.0)
            .clip_fade(12.0, 0.0, 12.0, 0.0)
            .looping(band)
            .child(
                el().key("shimmer-counter")
                    .size(80.0, 24.0)
                    .looping(counter)
                    .child(el().key("shimmer-bar").size(80.0, 24.0).fill(Color::WHITE)),
            );
        if s.no_snap {
            win = win.pixel_snap(false);
        }
        el().key("root").size(800.0, 80.0).child(win)
    }

    for (scale, no_snap) in [(1.25f32, false), (1.5, false), (2.0, false), (1.5, true)] {
        let make = || {
            let mut rt = Runtime::new(
                ShimmerSt {
                    no_snap,
                    rewind: Rewind::new(),
                },
                shimmer_view,
                (800.0, 80.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ordinary) = (make(), make());
        fast.core_mut().wall_start = Some(crate::time::now());
        let paints0 = fast.core().paint_count();
        for step in 1..=8 {
            assert!(
                fast.core_mut().loop_step(DT).is_ok(),
                "scale={scale} no_snap={no_snap} step={step}: shimmer must take loop_step"
            );
            ordinary.core_mut().set_loop_check_clock(fast.core().clock);
            ordinary.frame(DT);
        }
        assert_eq!(fast.core().paint_count(), paints0);
        let cf = fast.state.rewind.freeze();
        let co = ordinary.state.rewind.freeze();
        assert_eq!(cf.len(), co.len());
        for k in 0..cf.len() {
            assert_eq!(
                cf.frame(k),
                co.frame(k),
                "scale={scale} no_snap={no_snap} frame {k}"
            );
            assert_eq!(
                cf.changes(k),
                co.changes(k),
                "scale={scale} no_snap={no_snap} changes {k}"
            );
            assert_eq!(
                cf.frame_words(k),
                co.frame_words(k),
                "scale={scale} no_snap={no_snap} words {k}"
            );
        }
    }

    struct MarqueeSt {
        rewind: Rewind,
    }
    fn marquee_view(_: &MarqueeSt, _: &mut Cx<MarqueeSt>) -> El {
        let spec = rune_motion::LoopSpec::slide(10.0, [0.0, 0.0], [-0.5, 0.0])
            .easing(rune_motion::Easing::LINEAR);
        let strip = row()
            .key("strip")
            .w(400.0)
            .h(24.0)
            .gap(16.0)
            .looping(spec)
            .child(el().key("item-a").size(12.0, 12.0).fill(Color::WHITE))
            .child(
                el().key("hidden-item")
                    .size(12.0, 12.0)
                    .hidden(true)
                    .fill(Color::WHITE),
            )
            .child(el().key("item-b").size(12.0, 12.0).fill(Color::WHITE));
        el().size(900.0, 60.0).child(
            el().key("vp")
                .absolute(513.3, 12.0)
                .size(260.0, 24.0)
                .clip_x()
                .child(strip),
        )
    }

    for scale in [1.25f32, 1.5, 2.0] {
        let make = || {
            let mut rt = Runtime::new(
                MarqueeSt {
                    rewind: Rewind::new(),
                },
                marquee_view,
                (900.0, 60.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut ordinary) = (make(), make());
        fast.core_mut().wall_start = Some(crate::time::now());
        let paints0 = fast.core().paint_count();
        for step in 1..=8 {
            assert!(
                fast.core_mut().loop_step(DT).is_ok(),
                "scale={scale} step={step}: marquee must take loop_step"
            );
            ordinary.core_mut().set_loop_check_clock(fast.core().clock);
            ordinary.frame(DT);
        }
        assert_eq!(fast.core().paint_count(), paints0);
        let hidden_idx = fast
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("hidden-item"))
            .unwrap();
        assert_eq!(
            fast.core().paint.drawn[hidden_idx],
            [0.0; 4],
            "hidden marquee node drawn must stay zero"
        );
        let cf = fast.state.rewind.freeze();
        let co = ordinary.state.rewind.freeze();
        assert_eq!(cf.len(), co.len());
        for k in 0..cf.len() {
            assert_eq!(cf.frame(k), co.frame(k), "marquee scale={scale} frame {k}");
            assert_eq!(
                cf.changes(k),
                co.changes(k),
                "marquee scale={scale} changes {k}"
            );
            assert_eq!(
                cf.frame_words(k),
                co.frame_words(k),
                "marquee scale={scale} words {k}"
            );
        }
    }
}
