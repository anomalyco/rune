//! Regression tests for `IdlePaintStamp` synchronization across `loop_step` / `paint_cycle_tick`,
//! stationary compositor layers (`layer_masks`, `layer_drop_shadows`, `backdrop_filters`,
//! non-clock `element_shaders`), `Slide` + `shape_with_rev` co-splicing with `Rewind` attached,
//! and quiet-frame `FrameStage::Commit` attribution with mounted `virtual_rows`.

use crate::runtime::paint::PaintSlotExt as _;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use crate::frame::stage::{
    FrameStage, FrameStageEvent, StageBoundary, StageGuard, new_host_observability,
};
use crate::render::Instance;
use crate::rewind::Rewind;
use crate::runtime::types::AnimSource;
use crate::text::Icon;
use crate::{
    App, AppSpec, BackdropBlur, CaretStyle, Color, Cx, El, ElementShader, Env, GrowthSpec, Live,
    ManualClock, MotionBlur, Pixels, Runtime, ScrollSpec, ShaderSpec, TextEdit, TextStyle, Tx, col,
    el, icon, row, text, text_input,
};

const DT_60: f64 = 1.0 / 60.0;
const CARET_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };
const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const PASS_WGSL: &str = r#"
@fragment
fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(u_src, u_sampler, uv);
}
"#;

static ANIM_PULSE: Icon = Icon {
    name: "idle-paint-stamp-anim-pulse",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="butt"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></path>"#,
};

static EXTERNAL_ICON: Icon = Icon {
    name: "idle-paint-stamp-external-static",
    view: 16.0,
    body: r#"<path d="M2 2H14V14H2Z" fill="currentColor"/>"#,
};

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(
        actual.core().paint.drawn,
        expected.core().paint.drawn,
        "{label}: drawn rects differ",
    );
}

#[test]
fn loop_step_icon_and_caret_pulse_sync_idle_stamp_so_next_poll_wake_skips_build() {
    struct State {
        edit: TextEdit,
        rev: Rc<Cell<u64>>,
        polls: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 36.0)
            .caret(CARET_COLOR, SEL_COLOR)
            .caret_blink(true)
            .caret_style(
                CaretStyle::new()
                    .width(2.0)
                    .radius(1.0)
                    .pulse(Duration::from_secs(1)),
            )
            .on_edit(|s: &mut State| &mut s.edit);
        let phase = Rc::clone(&s.rev);
        let spark = el()
            .key("spark")
            .size(120.0, 20.0)
            .shape_with_rev(Rc::clone(&s.rev), move |[_, h], _, sh| {
                let p = phase.get() as f32;
                let color = if phase.get() % 2 == 0 { BAR_A } else { BAR_B };
                sh.rect([2.0, 2.0, 20.0 + p * 6.0, h - 4.0], color)
                    .rect([60.0, 2.0, 20.0 + p * 4.0, h - 4.0], color)
            });
        col()
            .key("root")
            .size(240.0, 120.0)
            .fill(Color::BLACK)
            .child(icon(&ANIM_PULSE, 24.0).key("spinner").color(Color::WHITE))
            .child(field)
            .child(spark)
    }

    fn noop_poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        tx.wake_after(Duration::from_millis(100));
        false
    }

    let make = || {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            State { edit, rev: Rc::clone(&rev), polls: 0 },
            view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_live_visible(true);
        rt.set_system_reduced_motion(false);
        rt.window_focus(true);
        rt.core_mut().wall_start = Some(crate::time::now());
        let mut clock = ManualClock::new(60.0);
        clock.seek(1.0);
        rt.core_mut().frame.set_test_clock(clock);
        rt.poll = Some(noop_poll);
        (rt, rev)
    };

    let (mut fast, rev_fast) = make();
    let (mut expected, rev_exp) = make();

    assert!(fast.frame(0.0));
    assert!(expected.frame(0.0));
    assert_eq!(fast.state.polls, 1);
    assert!(
        fast.core().paint.fast.or_init().idle_stamp.is_some(),
        "initial frame with animated icon + pulsing caret + shape_with_rev must arm idle_stamp",
    );
    assert_ne!(
        fast.core().motion.anim_sources() & AnimSource::CARET_PULSE,
        0,
        "pulsing caret source must be active",
    );
    assert_bit_identical(&fast, &expected, "initial build");

    let build0 = fast.core().tree.build_gen;
    let caret_stamp0 = fast.core().compute_caret_blink_stamp();

    // Advance 5 display ticks through `loop_step`, bumping `shape_with_rev` on step 2 so
    // `sample_icon_slots`, `apply_caret_pulse`, and `apply_loop_shape_splices` all execute.
    for step in 1..=5u32 {
        let now = 1.0 + f64::from(step) * DT_60;
        if step == 2 {
            rev_fast.set(1);
            rev_exp.set(1);
        }
        fast.core_mut().frame.test_clock_mut().unwrap().seek(now);
        let patched = fast
            .core_mut()
            .loop_step(DT_60)
            .expect("animated icon + pulsing caret + shape_with_rev must step inside loop_step");
        assert!(!patched.is_empty(), "step {step}: loop_step must patch instances");
        assert!(
            fast.core().paint.fast.or_init().idle_stamp.is_some(),
            "step {step}: loop_step must keep idle_stamp armed",
        );

        expected.core_mut().frame.test_clock_mut().unwrap().seek(now);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        expected.frame(DT_60);
        assert_bit_identical(&fast, &expected, &format!("loop_step {step}"));
    }
    assert_ne!(
        fast.core().compute_caret_blink_stamp(),
        caret_stamp0,
        "apply_caret_pulse must advance caret_blink_stamp during loop_step",
    );
    assert_eq!(fast.core().tree.build_gen, build0);
    assert_eq!(fast.state.polls, 1, "loop_step must not run poll before deadline");

    // Step 6 crosses the 100 ms background poll wake: `noop_poll` runs and returns `false`,
    // and the synced `IdlePaintStamp` must hit `try_skip_quiet_loop_build` with zero `build()`.
    let wake_now = 1.101;
    fast.core_mut().frame.test_clock_mut().unwrap().seek(wake_now);
    let anim_fast = fast.frame(DT_60);
    expected.core_mut().frame.test_clock_mut().unwrap().seek(wake_now);
    if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    let anim_exp = expected.frame(DT_60);
    assert!(anim_fast && anim_exp);
    assert_eq!(fast.state.polls, 2, "background poll wake must fire");
    assert_eq!(
        fast.core().tree.build_gen,
        build0,
        "post-loop_step poll wake must skip full build()",
    );
    assert_eq!(
        fast.core().paint.fast.or_init().quiet_loop_patches,
        1,
        "post-loop_step poll wake must hit quiet in-place loop patch",
    );
    assert_bit_identical(&fast, &expected, "post-loop_step poll wake");

    // External atlas rasterization outside `loop_step` must NOT be masked by
    // `sync_idle_stamp_after_loop_step` and must fail closed to a full `build()`.
    let raster_before = fast.core().text.atlas.rasterized();
    assert!(fast.core_mut().text.icon_quad(&EXTERNAL_ICON, 16, [0.0, 0.0]).is_some());
    assert!(fast.core().text.atlas.rasterized() > raster_before);
    fast.core_mut().frame.test_clock_mut().unwrap().seek(wake_now + DT_60);
    let _ = fast
        .core_mut()
        .loop_step(DT_60)
        .expect("loop_step still succeeds after unrelated external raster");
    fast.core_mut().frame.test_clock_mut().unwrap().seek(wake_now + 2.0 * DT_60);
    fast.frame(DT_60);
    assert!(
        fast.core().tree.build_gen > build0,
        "external atlas rasterization before loop_step must still fail closed to full build()",
    );
}

#[test]
fn static_compositor_layers_allow_idle_skip_while_dynamic_shaders_and_motion_blur_fail_closed() {
    #[derive(Clone, Copy)]
    enum Mode {
        StaticAll,
        ClockShader,
        LiveShader,
        TextureShader,
        MotionBlur,
    }

    struct Scene {
        mode: Mode,
        live_u: Live<f32>,
        tex: Pixels,
    }

    fn view(scene: &Scene, _: &mut Cx<Scene>) -> El {
        let mut root = col()
            .key("root")
            .size(280.0, 220.0)
            .gap(6.0)
            .fill(Color::BLACK)
            .child(
                el().key("masked")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE)
                    .mask_fade_y(0.2, 0.2),
            )
            .child(
                el().key("shadowed")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE)
                    .drop_shadow(0.0, 6.0, 12.0, Color::BLACK.alpha(0.5)),
            )
            .child(
                el().key("glass")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE.alpha(0.2))
                    .backdrop_blur(BackdropBlur::new(10.0).saturate(1.6)),
            );
        let shader = match scene.mode {
            Mode::ClockShader => ElementShader::new(ShaderSpec::new(PASS_WGSL)).with_clock(),
            Mode::LiveShader => ElementShader::new(ShaderSpec::new(PASS_WGSL)).live_f32(&scene.live_u),
            Mode::TextureShader => ElementShader::new(ShaderSpec::new(PASS_WGSL)).texture(&scene.tex),
            Mode::StaticAll | Mode::MotionBlur => ElementShader::new(ShaderSpec::new(PASS_WGSL)),
        };
        root = root.child(
            el().key("shaded")
                .size(120.0, 32.0)
                .fill(Color::WHITE)
                .shader(shader),
        );
        if matches!(scene.mode, Mode::MotionBlur) {
            root = root.child(
                el().key("blurred")
                    .size(120.0, 24.0)
                    .fill(Color::WHITE)
                    .motion_blur(MotionBlur::shutter(16.0, 0.0)),
            );
        }
        root
    }

    let make = |mode: Mode| {
        Runtime::new(
            Scene { mode, live_u: Live::new(0.25), tex: Pixels::new() },
            view,
            (280.0, 220.0),
            Env::new(true, 1.0),
        )
    };

    // 1. All four stationary compositor layer types allow `idle_stamp` recording & idle skip.
    let mut rt = make(Mode::StaticAll);
    let mut reference = make(Mode::StaticAll);
    assert!(!rt.frame(0.0));
    assert!(!reference.frame(0.0));
    assert!(!rt.core().layer_masks().is_empty(), "expected static layer mask");
    assert!(!rt.core().layer_drop_shadows().is_empty(), "expected static drop shadow");
    assert!(!rt.core().backdrop_filters().is_empty(), "expected static backdrop filter");
    assert!(!rt.core().element_shaders().is_empty(), "expected static non-clock shader");
    assert!(!rt.core().paint.shader_clocks_active());
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_some(),
        "stationary compositor layers must allow idle_stamp recording",
    );

    let build0 = rt.core().tree.build_gen;
    let paint0 = rt.core().paint_count();
    assert!(!rt.frame(DT_60));
    if let Some(fast) = reference.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    assert!(!reference.frame(DT_60));
    assert_eq!(rt.core().tree.build_gen, build0, "static layers must skip full build()");
    assert_eq!(rt.core().paint_count(), paint0);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);
    assert_bit_identical(&rt, &reference, "static compositor layers idle skip");
    assert_eq!(rt.core().layer_masks(), reference.core().layer_masks());
    assert_eq!(rt.core().layer_drop_shadows(), reference.core().layer_drop_shadows());
    assert_eq!(rt.core().backdrop_filters(), reference.core().backdrop_filters());
    assert_eq!(rt.core().element_shaders().len(), reference.core().element_shaders().len());
    assert_eq!(
        rt.core().element_shaders()[0].layer_instance,
        reference.core().element_shaders()[0].layer_instance,
    );
    assert_eq!(
        rt.core().element_shaders()[0].element_rect,
        reference.core().element_shaders()[0].element_rect,
    );
    assert_eq!(
        rt.core().element_shaders()[0].spec.content_hash(),
        reference.core().element_shaders()[0].spec.content_hash(),
    );

    // 2. Clocked and texture-backed shaders fail closed; live-uniform shaders skip while settled
    //    and rebuild as soon as a `Live` uniform changes.
    let mut clocked = make(Mode::ClockShader);
    assert!(clocked.frame(0.0));
    assert!(clocked.core().paint.shader_clocks_active());
    assert!(
        clocked.core().paint.fast.or_init().idle_stamp.is_none(),
        "clocked shader must never arm idle_stamp",
    );
    let clock_build0 = clocked.core().tree.build_gen;
    assert!(clocked.frame(DT_60));
    assert_eq!(clocked.core().paint.fast.or_init().idle_build_skips, 0);
    assert!(clocked.core().tree.build_gen > clock_build0);

    let mut tex_sh = make(Mode::TextureShader);
    assert!(!tex_sh.frame(0.0));
    assert!(
        tex_sh.core().paint.fast.or_init().idle_stamp.is_none(),
        "texture-backed shader must fail closed and never arm idle_stamp",
    );
    let tex_build0 = tex_sh.core().tree.build_gen;
    assert!(!tex_sh.frame(DT_60));
    assert_eq!(tex_sh.core().paint.fast.or_init().idle_build_skips, 0, "texture-backed shader");
    assert!(tex_sh.core().tree.build_gen > tex_build0, "texture-backed shader");

    let mut live_sh = make(Mode::LiveShader);
    assert!(!live_sh.frame(0.0));
    assert!(live_sh.core().paint.fast.or_init().idle_stamp.is_some(), "settled live shader arms idle_stamp");
    let live_build0 = live_sh.core().tree.build_gen;
    let hash0 = live_sh.core().element_shaders()[0].state_hash;
    assert!(!live_sh.frame(DT_60));
    assert_eq!(live_sh.core().tree.build_gen, live_build0, "settled live shader skips build()");
    assert_eq!(live_sh.core().paint.fast.or_init().idle_build_skips, 1);
    assert!(live_sh.state.live_u.set(0.75));
    assert!(!live_sh.core().idle_paint_eligible(), "changed live uniform must invalidate idle skip");
    assert!(!live_sh.frame(DT_60));
    assert!(live_sh.core().tree.build_gen > live_build0, "changed live uniform must rebuild");
    assert_eq!(live_sh.core().element_shaders()[0].params[0][0], 0.75);
    assert_ne!(live_sh.core().element_shaders()[0].state_hash, hash0);
    let live_build1 = live_sh.core().tree.build_gen;
    assert!(!live_sh.frame(DT_60));
    assert_eq!(live_sh.core().tree.build_gen, live_build1, "re-settled live shader skips build()");

    // 3. Active `layer_motion_blurs` must fail closed (no idle_stamp, no idle skip).
    let mut mb = make(Mode::MotionBlur);
    assert!(!mb.frame(0.0));
    assert!(!mb.core().layer_motion_blurs().is_empty());
    assert!(
        mb.core().paint.fast.or_init().idle_stamp.is_none(),
        "layer_motion_blurs must fail closed and never arm idle_stamp",
    );
    let mb_build0 = mb.core().tree.build_gen;
    assert!(!mb.frame(DT_60));
    assert_eq!(mb.core().paint.fast.or_init().idle_build_skips, 0);
    assert!(mb.core().tree.build_gen > mb_build0);
}

#[test]
fn quiet_loop_cosplices_dirty_shape_with_rev_and_slide_loop_with_rewind_attached() {
    struct State {
        rev: Rc<Cell<u64>>,
        rewind: Rewind,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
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
                text("Working")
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
        let label = row()
            .key("label-row")
            .child(
                text("Working")
                    .key("label")
                    .font(font)
                    .color(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 }),
            )
            .child(sheen);
        let phase = Rc::clone(&s.rev);
        let meter = el()
            .key("meter")
            .size(120.0, 20.0)
            .shape_with_rev(Rc::clone(&s.rev), move |[_, h], _, sh| {
                let p = phase.get() as f32;
                let col_a = if phase.get() % 2 == 0 { BAR_A } else { BAR_B };
                sh.rect([2.0, 2.0, 12.0 + p * 4.0, h - 4.0], col_a)
                    .rect([64.0, 2.0, 10.0 + p * 3.0, h - 4.0], Color::WHITE)
            });
        col()
            .key("root")
            .size(220.0, 100.0)
            .gap(8.0)
            .fill(Color::BLACK)
            .child(label)
            .child(meter)
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            State { rev: Rc::clone(&rev), rewind: Rewind::new() },
            view,
            (220.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.set_live_visible(true);
        rt.set_system_reduced_motion(false);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        (rt, rev)
    };

    let (mut fast, rev_fast) = make();
    let (mut expected, rev_exp) = make();

    assert!(fast.frame(0.0));
    assert!(expected.frame(0.0));
    assert_eq!(fast.core().motion.anim_sources(), AnimSource::LOOP);
    assert!(
        fast.core().paint.fast.or_init().idle_stamp.is_some(),
        "active Slide loop must arm idle_stamp right on initial build",
    );
    assert_bit_identical(&fast, &expected, "initial slide+shape+rewind build");

    let build0 = fast.core().tree.build_gen;
    for step in 1..=6u64 {
        rev_fast.set(step);
        rev_exp.set(step);
        if let Some(fast) = expected.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
        let anim_fast = fast.frame(DT_60);
        let anim_exp = expected.frame(DT_60);
        assert!(anim_fast && anim_exp, "step {step}: slide loop stays animating");
        assert_eq!(
            fast.core().tree.build_gen,
            build0,
            "step {step}: dirty shape_with_rev + Slide loop with Rewind must skip full build()",
        );
        assert_eq!(fast.core().paint.fast.or_init().quiet_loop_patches, step);
        assert!(!fast.core().has_dirty_versioned_shape());
        assert_bit_identical(&fast, &expected, &format!("slide+shape+rewind step {step}"));
    }

    let clip_fast = fast.state.rewind.freeze();
    let clip_ref = expected.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_ref.len());
    assert_eq!(clip_fast.len(), 7);
    assert!(
        !clip_fast.changes(1).is_empty(),
        "keyed Slide loop must record real Rewind slot deltas on co-spliced frames",
    );
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_ref.frame(k), "rewind frame {k}");
        assert_eq!(clip_fast.changes(k), clip_ref.changes(k), "rewind changes {k}");
    }
}

#[test]
fn quiet_frame_with_virtual_rows_does_not_emit_spurious_commit_stage() {
    let events = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let sink = Rc::clone(&events);
    let mut app = App::new(AppSpec::new("vr-stage-test", (220.0, 120.0), || (), |_, _| el()))
        .on_frame_stage(move |e| sink.borrow_mut().push(e.clone()));
    let obs = new_host_observability(app.observability.take(), Some("main"));

    fn vr_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(220.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows::<()>(
                        40,
                        20.0,
                        |_, i| Cow::Owned(format!("row-{i}")),
                        |_, i| el().key(format!("r-{i}")).size(200.0, 20.0).fill(Color::WHITE),
                    ),
            )
    }

    let mut rt = Runtime::new((), vr_view, (220.0, 120.0), Env::new(true, 1.0));

    // Frame 0 commits and mounts the virtual list -> emits FrameStage::Commit.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(0));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(0.0);
    }
    assert!(
        events
            .borrow()
            .iter()
            .any(|e| e.stage() == FrameStage::Commit && e.boundary() == StageBoundary::Begin),
        "initial virtual_rows commit must emit FrameStage::Commit",
    );
    assert!(!rt.core().commit.virtuals.is_empty());

    // Drain any initial deferred overscan hydration before checking a settled quiet frame.
    while rt.frame(DT_60) {}

    // Next settled frame is quiet with no commit or mount -> must NOT charge FrameStage::Commit.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(1));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(DT_60);
    }
    let quiet = events.borrow().clone();
    assert!(
        !quiet.iter().any(|e| e.stage() == FrameStage::Commit),
        "quiet frame with mounted virtual_rows must not emit spurious FrameStage::Commit: {quiet:?}",
    );
}

#[test]
fn live_range_value_skips_idle_paint_while_delivering_a11y_updates() {
    use crate::{AccessibilityLink, LiveText};

    struct State {
        progress: Live<f32>,
        caption: LiveText,
        tint: Live<Color>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let bar = el()
            .key("bar")
            .size(96.0, 24.0)
            .role("progressbar")
            .label("Copying")
            .range_value(0.0, 0.0, 1.0)
            .live_range_value(&s.progress)
            .live_fill(&s.tint);
        let caption = text("0%")
            .key("caption")
            .size(80.0, 18.0)
            .font(TextStyle::new(12.0, 400.0))
            .color(Color::WHITE)
            .live_text(&s.caption);
        col()
            .key("root")
            .size(560.0, 640.0)
            .child(bar)
            .child(caption)
            .children((0..40usize).map(|i| {
                el().size(40.0 + ((i * 71) % 470) as f32, 1.0)
                    .key(format!("row-{i}"))
                    .fill(if i % 4 == 0 {
                        Color::BLACK
                    } else {
                        Color::WHITE
                    })
            }))
    }

    let range_in = |update: &rune_a11y::TreeUpdate| -> Option<f64> {
        update
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some("bar"))
            .and_then(|(_, n)| n.numeric_value())
    };
    let value_in = |update: &rune_a11y::TreeUpdate, key: &str| -> Option<String> {
        update
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .and_then(|(_, n)| n.value())
            .map(str::to_owned)
    };

    const DT_120: f64 = 1.0 / 120.0;
    let mut rt = Runtime::new(
        State {
            progress: Live::new(0.0_f32),
            caption: LiveText::new("0%"),
            tint: Live::new(Color::BLACK),
        },
        view,
        (560.0, 640.0),
        Env::new(true, 1.25),
    );
    rt.set_live_visible(true);
    rt.set_system_reduced_motion(true);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..8 {
        if !rt.frame(DT_120) {
            break;
        }
    }
    assert!(rt.core().rests());

    // 1. Accessibility inactive: range-only updates skip paint and leave commits flat.
    let commits0 = rt.stats.commits;
    let paints0 = rt.core().paint_count();
    let build0 = rt.core().tree.build_gen;
    let skips0 = rt.core().idle_skip_counts().0;
    let paint_text_gen0 = rt.core().frame.live_paint_text_gen;
    let a11y_text_gen0 = rt.core().frame.live_text_gen;

    rt.state.progress.set(0.25);
    assert!(!rt.frame(DT_120));
    assert!(rt.core().rests());
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().paint_count(), paints0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);
    assert_eq!(rt.frame_cache_counts().paint_misses, 0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!(rt.core().frame.live_paint_text_gen, paint_text_gen0);
    assert_eq!(rt.core().frame.live_text_gen, a11y_text_gen0.wrapping_add(1));

    // Headless stepping also treats a range-only update as visually quiet while latching the value.
    rt.state.progress.set(0.375);
    assert!(!rt.step_headless(DT_120));
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 2);
    assert_eq!(rt.core().frame.live_paint_text_gen, paint_text_gen0);

    // Late activation sees the latest latched value (0.375), not the stale initial 0.0.
    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link
        .service(&mut rt, "Window")
        .expect("initial tree after late activation");
    assert_eq!(range_in(&initial), Some(0.375));
    assert!(!rt.core().a11y_urgent());
    assert!(link.service(&mut rt, "Window").is_none());

    // 2. Accessibility active: range-only updates still skip paint and emit the new number.
    let skips1 = rt.core().idle_skip_counts().0;
    let a11y_text_gen1 = rt.core().frame.live_text_gen;
    rt.state.progress.set(0.75);
    assert!(!rt.frame(DT_120));
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().paint_count(), paints0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().idle_skip_counts().0, skips1 + 1);
    assert_eq!(rt.frame_cache_counts().paint_misses, 0);
    assert_eq!(rt.core().frame.live_paint_text_gen, paint_text_gen0);
    assert_eq!(rt.core().frame.live_text_gen, a11y_text_gen1.wrapping_add(1));
    assert!(rt.core().a11y_urgent());
    let delta = link
        .service(&mut rt, "Window")
        .expect("delta for live_range_value");
    assert_eq!(range_in(&delta), Some(0.75));
    assert!(!rt.core().a11y_urgent());

    // 3. When a host treats the surface as unchanged, the unchanged turn still syncs a11y.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        use crate::window::host::events::A11yTurnState;
        use crate::window::surface::Presented;

        let cfg = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
            width: 700,
            height: 800,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        // Simulate the renderer having uploaded the initial frame's glyph/image atlas pages.
        {
            let core = rt.core_mut();
            let _ = core.text.atlas.take_fills();
            core.text.atlas.dirty = None;
            for p in &mut core.text.atlas.pages {
                p.dirty = None;
            }
            for p in &mut core.images.pages {
                p.dirty = None;
            }
        }
        let mut presented = None;
        Presented::record_core(&mut presented, rt.core(), &cfg, false);
        let skips_u = rt.core().idle_skip_counts().0;
        rt.state.progress.set(0.5);
        assert!(!rt.frame(DT_120));
        assert_eq!(rt.core().idle_skip_counts().0, skips_u + 1);
        assert!(
            presented
                .as_ref()
                .unwrap()
                .unchanged_core(rt.core(), &cfg, false, None),
            "range-only update must leave the presented surface unchanged",
        );
        let mut turn = A11yTurnState::default();
        turn.note_unchanged();
        assert!(
            turn.should_run(None, crate::time::now(), false, rt.core().a11y_urgent()),
            "unchanged host turn must still run a11y sync after live_range_value",
        );
        let delta = link
            .service(&mut rt, "Window")
            .expect("delta delivered on unchanged host turn");
        assert_eq!(range_in(&delta), Some(0.5));
        assert!(!turn.should_run(None, crate::time::now(), false, rt.core().a11y_urgent()));
    }

    // 4. Simultaneous live_range_value + live_text change still repaints and delivers both.
    let before_text = bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec();
    let paints_before_text = rt.core().paint_count();
    let skips_before_text = rt.core().idle_skip_counts().0;
    rt.state.progress.set(0.875);
    rt.state.caption.set("87.5%");
    let _ = rt.frame(DT_120);
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().idle_skip_counts().0, skips_before_text);
    assert!(rt.core().paint_count() > paints_before_text);
    assert_ne!(
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
        before_text.as_slice(),
    );
    assert_eq!(
        rt.core().frame.live_paint_text_gen,
        paint_text_gen0.wrapping_add(1),
    );
    let text_delta = link
        .service(&mut rt, "Window")
        .expect("delta for combined live_range_value + live_text");
    assert_eq!(range_in(&text_delta), Some(0.875));
    assert_eq!(value_in(&text_delta, "caption").as_deref(), Some("87.5%"));

    // 5. Simultaneous live_range_value + live_fill change still updates visual output and a11y.
    let before_tint = bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec();
    let skips_before_tint = rt.core().idle_skip_counts().0;
    let paint_text_gen1 = rt.core().frame.live_paint_text_gen;
    rt.state.progress.set(1.0);
    rt.state.tint.set(Color::WHITE);
    let _ = rt.frame(DT_120);
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().idle_skip_counts().0, skips_before_tint);
    assert_eq!(rt.core().frame.live_paint_text_gen, paint_text_gen1);
    assert_ne!(
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
        before_tint.as_slice(),
    );
    let tint_delta = link
        .service(&mut rt, "Window")
        .expect("delta for combined live_range_value + live_fill");
    assert_eq!(range_in(&tint_delta), Some(1.0));
}

#[test]
fn static_element_shaders_with_sparse_dead_and_recycled_slots_idle_skip() {
    use crate::runtime::paint::keep::PaintRec;
    use rune_motion::NodeId;

    let spec = ShaderSpec::new(PASS_WGSL);

    // 1. Repro sequence from #11803: mount a shaded subtree with children, unmount it to leave
    // dead slots, then remount 2 and 3 shader elements. Seed a dead slot in `keep.recs` with a
    // stale frame T-2 range covering a shader's `layer_instance` (as non-`test-helpers` builds
    // leave behind after `keep_swap`). Neither `<= 2` nor `> 2` draws may panic on a dead slot,
    // and both must stay idle-skip eligible.
    static SHADER: std::sync::LazyLock<ShaderSpec> =
        std::sync::LazyLock::new(|| ShaderSpec::new(PASS_WGSL));

    struct ChurnState {
        shaded: usize,
        children: usize,
    }
    fn churn_view(s: &ChurnState, _: &mut Cx<ChurnState>) -> El {
        let bar = |i| {
            el().key(format!("bar{i}"))
                .size(40.0, 10.0)
                .child(el().size(30.0, 5.0).fill(Color::srgb(0xff8800)))
        };
        let shaded = |i| {
            el().key(format!("shaded{i}"))
                .size(60.0, 60.0)
                .shader(ElementShader::new(&*SHADER))
                .child(el().key("face").children((0..s.children).map(bar)))
        };
        col()
            .child(el().key("before"))
            .children((0..s.shaded).map(shaded))
            .child(el().key("after"))
    }

    for (init_children, target_shaded) in [(2usize, 2usize), (4usize, 3usize)] {
        let mut rt = App::new(AppSpec::new(
            "repro-11803",
            (400.0, 400.0),
            || ChurnState { shaded: 1, children: 2 },
            churn_view,
        ))
        .headless_runtime((400.0, 400.0), Env::new(true, 1.0));
        for (shaded, children) in [(1, init_children), (0, 0), (target_shaded, 0)] {
            rt.state.shaded = shaded;
            rt.state.children = children;
            rt.invalidate();
            for _ in 0..3 {
                let _ = rt.frame(DT_60);
            }
        }
        let draws = rt.core().element_shaders().to_vec();
        assert_eq!(draws.len(), target_shaded, "target_shaded={target_shaded}");
        let last_layer = draws.last().unwrap().layer_instance;
        // Find a dead slot after the last live slot (or any dead slot) and seed a stale T-2 record.
        let cap = rt.core().tree.slot_cap();
        let live = rt.core().tree.live_len();
        let dead = (0..cap)
            .rev()
            .find(|&s| !rt.core().tree.is_alive(s))
            .unwrap_or_else(|| panic!("churn sequence must leave a dead slot (target_shaded={target_shaded}, cap={cap}, live={live})"));
        {
            let keep = rt.core_mut().paint.keep.or_insert();
            keep.recs[dead] = PaintRec {
                id: NodeId(999_999),
                inst_start: last_layer,
                inst_len: 2,
                ..PaintRec::default()
            };
        }
        assert!(
            rt.core().idle_paint_eligible(),
            "stale dead-slot PaintRec must not panic or block idle skip (target_shaded={target_shaded})",
        );
    }

    // 2. Live shader child at a recycled slot lower than its enclosing parent (`child < parent`):
    // `outer`'s instance span encloses `inner`'s shader layer, so reverse slot-index scanning
    // would hit `outer` first and misclassify `inner` (including treating a dynamic `Live` child
    // shader with the same `ShaderSpec` as static). Reverse live pre-order must pick `inner`.
    struct RecycledState {
        stage: u8,
        dynamic_child: bool,
        live_u: Live<f32>,
        spec: ShaderSpec,
    }
    fn recycled_view(s: &RecycledState, _: &mut Cx<RecycledState>) -> El {
        let mut root = col().key("root").size(200.0, 200.0);
        if s.stage == 0 {
            // Allocate low slots that will be freed in stage 1 (without triggering 3x compaction).
            for i in 0..4 {
                root = root.child(el().key(format!("pad{i}")).size(10.0, 10.0));
            }
        }
        root = root
            .child(el().key("keep0").size(10.0, 10.0))
            .child(el().key("keep1").size(10.0, 10.0));
        let mut outer = el()
            .key("outer")
            .size(80.0, 80.0)
            .shader(ElementShader::new(&s.spec));
        if s.stage >= 2 {
            let inner_shader = if s.dynamic_child {
                ElementShader::new(&s.spec).live_f32(&s.live_u)
            } else {
                ElementShader::new(&s.spec)
            };
            outer = outer.child(
                el().key("inner")
                    .size(60.0, 60.0)
                    .fill(Color::WHITE)
                    .shader(inner_shader),
            );
        }
        root.child(outer)
    }

    for dynamic_child in [false, true] {
        let mut rt = Runtime::new(
            RecycledState { stage: 0, dynamic_child, live_u: Live::new(0.5), spec: spec.clone() },
            recycled_view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        for stage in [0u8, 1, 2] {
            rt.update(|s, tx| {
                s.stage = stage;
                tx.instant();
            });
            let _ = rt.frame(DT_60);
        }
        let outer_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("outer")).unwrap();
        let inner_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("inner")).unwrap();
        assert!(
            inner_slot < outer_slot,
            "expected inner ({inner_slot}) to reuse a slot below outer ({outer_slot})",
        );
        let draws = rt.core().element_shaders();
        assert_eq!(draws.len(), 2);
        assert!(
            rt.core().idle_paint_eligible(),
            "dynamic_child={dynamic_child}: settled shader at recycled lower slot must be eligible",
        );
        let build0 = rt.core().tree.build_gen;
        if dynamic_child {
            assert!(rt.state.live_u.set(0.9));
            assert!(
                !rt.core().idle_paint_eligible(),
                "changed live shader at recycled lower slot must control idle eligibility",
            );
            assert!(!rt.frame(DT_60));
            assert!(rt.core().tree.build_gen > build0);
            assert!(rt.core().element_shaders().iter().any(|d| d.param_count == 1 && d.params[0][0] == 0.9));
        } else {
            assert!(!rt.frame(DT_60));
            assert_eq!(
                rt.core().tree.build_gen, build0,
                "static shader at recycled lower slot must still take idle skip",
            );
        }
    }
}
