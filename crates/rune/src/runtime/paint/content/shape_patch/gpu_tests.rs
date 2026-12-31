//! Headless GPU readback tests for zero-shift `VersionedShapeSlot` splicing inside open layers
//! under `last_build_tree_order` (`arm_loop_inline` and web `paint_cycle_tick` / `arm_cycle`).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::render::{Gpu, Instance, KeptDraw, OFFSCREEN_FORMAT, Renderer};
use crate::{Color, Cx, Cycle, El, Env, Runtime, col, el, icon};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
const SIBLING: Color = Color {
    r: 0.16,
    g: 0.20,
    b: 0.28,
    a: 1.0,
};
const BAR_A: Color = Color {
    r: 0.20,
    g: 0.75,
    b: 0.45,
    a: 1.0,
};
const BAR_B: Color = Color {
    r: 0.90,
    g: 0.35,
    b: 0.20,
    a: 1.0,
};
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

static TEST_SPINNER: crate::Icon = crate::Icon {
    name: "shape-patch-gpu-test-spinner",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn make_offscreen_target(
    device: &rune_gpu::Device,
    label: &'static str,
    size: (u32, u32),
) -> (rune_gpu::Texture, rune_gpu::TextureView, rune_staging::Readback) {
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::COPY_DST;
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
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
    let rb = rune_staging::Readback::new(device, label, size.0, size.1, 4);
    (tex, tv, rb)
}

#[test]
fn arm_loop_inline_partial_draw_with_open_layer_and_tree_order_shape_splice() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };

    struct GpuState {
        rev: Rc<Cell<u64>>,
    }

    fn view(s: &GpuState, _: &mut Cx<GpuState>) -> El {
        let rev_c = Rc::clone(&s.rev);
        col()
            .key("root")
            .size(128.0, 80.0)
            .fill(BG)
            .child(
                el().key("badge")
                    .paint_order(1)
                    .absolute(96.0, 4.0)
                    .size(24.0, 12.0)
                    .fill(SIBLING),
            )
            .child(
                icon(&TEST_SPINNER, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(
                col()
                    .key("panel")
                    .size(120.0, 40.0)
                    .fill(SIBLING)
                    .opacity(0.65)
                    .child(el().key("chart").size(120.0, 32.0).shape_with_rev(
                        Rc::clone(&s.rev),
                        move |[_w, h], _, sh| {
                            let r = rev_c.get() as f32;
                            sh.rect([4.0, 4.0, 18.0 + r * 14.0, h - 8.0], BAR_A)
                                .rect([60.0, 8.0, 14.0 + r * 8.0, h - 12.0], BAR_B)
                        },
                    )),
            )
            .child(
                el().key("toast")
                    .absolute(96.0, 62.0)
                    .size(24.0, 12.0)
                    .fill(BAR_B)
                    .raise(),
            )
    }

    let size = (128u32, 80u32);
    // Warm GPU pipelines before starting `wall_start` so shader compilation cannot trip `MAX_GAP`.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh_renderers = [
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
    ]
    .into_iter();
    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        GpuState {
            rev: Rc::clone(&rev),
        },
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.core_mut().wall_start = Some(crate::time::now());
    rt.frame(0.0);
    assert!(rt.core().paint.fast.or_init().last_build_tree_order);
    assert!(rt.core().tree.has_raise);
    assert!(
        rt.core()
            .instances
            .iter()
            .any(|q| q.kind() == Some(crate::render::Kind::Layer))
    );

    let mut render_whole = |rev_val: u64, steps: &[(f64, f64)], expected: &[Instance]| -> Vec<u8> {
        let mut ref_rt = Runtime::new(
            GpuState {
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
        );
        let mut fresh = fresh_renderers
            .next()
            .unwrap_or_else(|| Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
        let (tex, tv, rb) = make_offscreen_target(&gpu.device, "shape-splice-layer-whole", size);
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
                rt: &mut Runtime<GpuState>,
                looped: Option<&Vec<u32>>|
     -> (Vec<u8>, Result<KeptDraw, &'static str>) {
        let (tex, tv, rb) = make_offscreen_target(&gpu.device, "shape-splice-layer-loop", size);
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
                "arm_loop_inline must stay matched with open layer + tree_order: {armed:?}"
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

    let (_, d1) = draw(&mut renderer, &mut rt, None);
    assert!(d1.is_err());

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

    // Missed drawable on rev 1 followed by clean recovery tick on retained Partial.
    rev.set(1);
    let _missed = rt
        .core_mut()
        .loop_step(DT)
        .expect("rev-1 open-layer splice in loop_step");
    steps.push((rt.core().clock, rt.core().t));

    let p6 = rt
        .core_mut()
        .loop_step(DT)
        .expect("clean recovery tick after missed open-layer splice");
    steps.push((rt.core().clock, rt.core().t));
    let (px6, d6) = draw(&mut renderer, &mut rt, Some(&p6));
    assert_eq!(d6, Ok(KeptDraw::Partial));
    assert_eq!(
        px6,
        render_whole(1, &steps, &rt.core().instances),
        "missed-drawable open-layer rev-1 splice must recover pixel-identically"
    );

    // Live rev-2 splice inside the open layer draws directly on retained Partial.
    rev.set(2);
    let p7 = rt
        .core_mut()
        .loop_step(DT)
        .expect("live rev-2 open-layer splice in loop_step");
    steps.push((rt.core().clock, rt.core().t));
    let (px7, d7) = draw(&mut renderer, &mut rt, Some(&p7));
    assert_eq!(d7, Ok(KeptDraw::Partial));
    assert_eq!(
        px7,
        render_whole(2, &steps, &rt.core().instances),
        "live rev-2 open-layer splice must match fresh render pixel-identically"
    );
}

#[test]
fn arm_cycle_recomputes_cull_after_paint_cycle_tick_shape_expands_over_dot() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };

    struct CycleGpuState {
        rev: Rc<Cell<u64>>,
    }

    fn view(s: &CycleGpuState, _: &mut Cx<CycleGpuState>) -> El {
        let rev = Rc::clone(&s.rev);
        col()
            .key("root")
            .size(128.0, 64.0)
            .fill(BG)
            .child(
                el().key("dot")
                    .absolute(8.0, 20.0)
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.6,
                        fps: 15.0,
                    }),
            )
            // Placed at x=48..112 (disjoint from dot at x=8..24 on rev 0); rev 1 expands its bar
            // leftward to window x=4..64 so it overlaps the cycling dot on subsequent ticks.
            .child(
                col()
                    .key("panel")
                    .absolute(48.0, 16.0)
                    .size(64.0, 32.0)
                    .fill(SIBLING)
                    .opacity(0.65)
                    .child(el().key("chart").size(64.0, 24.0).shape_with_rev(
                        Rc::clone(&s.rev),
                        move |[_w, h], _, sh| {
                            if rev.get() == 0 {
                                sh.rect([4.0, 2.0, 16.0, h - 4.0], BAR_A)
                                    .rect([28.0, 2.0, 16.0, h - 4.0], BAR_B)
                            } else {
                                sh.rect([-44.0, 2.0, 60.0, h - 4.0], BAR_A)
                                    .rect([28.0, 2.0, 20.0, h - 4.0], BAR_B)
                            }
                        },
                    )),
            )
    }

    let size = (128u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        CycleGpuState {
            rev: Rc::clone(&rev),
        },
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);

    let arm_tick = |r: &mut Runtime<CycleGpuState>| {
        let due = r.wake_deadline().expect("stepped cycle wake");
        r.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due + 0.01));
    };

    let render_whole = |rev_val: u64, clk: f64, expected: &[Instance]| -> Vec<u8> {
        let mut ref_rt = Runtime::new(
            CycleGpuState {
                rev: Rc::new(Cell::new(rev_val)),
            },
            view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );
        ref_rt.set_system_reduced_motion(false);
        ref_rt.frame(0.0);
        ref_rt.core_mut().set_loop_check_clock(clk);
        ref_rt.frame(DT);
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(expected),
            bytemuck::cast_slice::<Instance, u8>(&ref_rt.core().instances),
        );
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let (tex, tv, rb) = make_offscreen_target(&gpu.device, "arm-cycle-whole", size);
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
    let draw_step = |renderer: &mut Renderer,
                     rt: &mut Runtime<CycleGpuState>,
                     use_cycle: bool|
     -> (Vec<u8>, Result<KeptDraw, &'static str>) {
        let (tex, tv, rb) = make_offscreen_target(&gpu.device, "arm-cycle-step", size);
        let clear = rt.clear_color();
        let (paint, slots) = rt.core().cycle_paint();
        renderer.set_fade_stops(rt.fade_stops());
        let armed = if use_cycle {
            assert!(
                renderer
                    .core
                    .held_instances(paint, rt.instances.len())
                    .is_some(),
                "held_instances must match paint before arm_cycle"
            );
            renderer
                .arm_cycle(
                    &gpu.device,
                    &gpu.queue,
                    paint,
                    &rt.instances,
                    &slots,
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    true,
                )
                .expect("arm_cycle");
            renderer.next_instances(paint, Some(slots), &rt.instances);
            true
        } else {
            renderer.arm_damage_culled(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[0, 0, size.0, size.1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
            renderer.next_instances(paint, None, &rt.instances);
            true
        };
        renderer.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            size,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        if !(armed && renderer.draw_armed(&mut enc, &tv)) {
            renderer.draw_timed(&mut enc, &tv, clear, None);
        }
        let drawn = renderer.damage_drawn();
        rb.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        (rb.read(&gpu.device), drawn)
    };

    // Frame 0: seed `held_paint = paint0`, then prime 3 pure dot ticks so `arm_cycle` caches
    // `(paint0, size)` culling runs without `panel` and retained damage reaches `Partial`.
    let (paint0, _) = rt.core().cycle_paint();
    {
        let (tex, tv, rb) = make_offscreen_target(&gpu.device, "arm-cycle-init", size);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.next_instances(paint0, None, &rt.instances);
        renderer.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            size,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw_timed(&mut enc, &tv, clear, None);
        rb.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        let _ = rb.read(&gpu.device);
    }
    for step in 1..=3 {
        arm_tick(&mut rt);
        assert!(rt.core_mut().paint_cycle_tick());
        assert!(!rt.core().cycle_shape_spliced());
        let (_, d) = draw_step(&mut renderer, &mut rt, true);
        if step <= 2 {
            assert_eq!(d, Ok(KeptDraw::Whole));
        } else {
            assert_eq!(d, Ok(KeptDraw::Partial));
        }
    }

    // Tick 4: rev 1 expands bar over dot -> bumps `paint` to `paint0 + 1`, fails `held_instances`
    // before upload, and goes through `Damage::plan` (`use_cycle = false`).
    rev.set(1);
    arm_tick(&mut rt);
    assert!(rt.core_mut().paint_cycle_tick());
    assert!(rt.core().cycle_shape_spliced());
    let (paint1, _) = rt.core().cycle_paint();
    assert_eq!(paint1, paint0 + 1);
    assert!(
        renderer
            .core
            .held_instances(paint1, rt.instances.len())
            .is_none()
    );
    let (px4, d4) = draw_step(&mut renderer, &mut rt, false);
    assert_eq!(d4, Ok(KeptDraw::Partial));
    assert_eq!(px4, render_whole(1, rt.core().clock, &rt.core().instances));

    // Tick 5: pure dot tick -> `arm_cycle(paint1)` MUST miss `(paint0, size)`, rebuild cull
    // including the newly overlapping open-layer bar, and render pixel-identically!
    arm_tick(&mut rt);
    assert!(rt.core_mut().paint_cycle_tick());
    assert!(!rt.core().cycle_shape_spliced());
    assert_eq!(rt.core().cycle_paint().0, paint1);
    let (px5, d5) = draw_step(&mut renderer, &mut rt, true);
    assert_eq!(d5, Ok(KeptDraw::Partial));
    assert_eq!(
        px5,
        render_whole(1, rt.core().clock, &rt.core().instances),
        "post-splice arm_cycle must not reuse stale pre-splice cull cache"
    );
}

#[test]
fn active_splice_under_turned_ancestor_gpu_pixel_parity() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };

    struct TurnedState {
        rev: crate::LiveRev,
        step: Rc<Cell<(usize, usize)>>,
    }

    fn view(s: &TurnedState, _: &mut Cx<TurnedState>) -> El {
        let step = Rc::clone(&s.step);
        let tint = Color { r: 0.25, g: 0.63, b: 1.0, a: 0.6 };
        let bar = crate::canvas_with_live(&s.rev, move |[w, h], _, mut sh| {
            let (phase, count) = step.get();
            for k in 0..count {
                let x = ((phase as f32 * 9.0 + k as f32 * (w / 4.0)) % (w + 20.0)) - 10.0;
                let y = -4.0 + k as f32 * 3.0;
                sh = sh.rounded_rect([x, y, 24.0, h], 5.0, tint);
            }
            sh
        })
        .key("live")
        .size(110.0, 28.0);
        col()
            .key("root")
            .size(200.0, 140.0)
            .fill(BG)
            .child(el().key("pad").size(200.0, 24.0))
            .child(
                col()
                    .key("turned")
                    .size(150.0, 72.0)
                    .fill(SIBLING)
                    .rotate(0.3)
                    .child(bar)
                    .child(el().key("sib").size(60.0, 16.0).fill(BAR_A)),
            )
    }

    let logical = (200.0f32, 140.0f32);
    for scale in [1.0f32, 2.0] {
        let px_size = ((logical.0 * scale) as u32, (logical.1 * scale) as u32);
        let mut fast_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

        let rev = crate::LiveRev::new();
        let step = Rc::new(Cell::new((0usize, 3usize)));
        let mut rt = Runtime::new(
            TurnedState { rev: rev.clone(), step: Rc::clone(&step) },
            view,
            logical,
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let b0 = rt.core().tree.build_gen;

        let render_rt = |renderer: &mut Renderer, rt: &mut Runtime<TurnedState>, with_prefix: bool| -> Vec<u8> {
            let (tex, tv, rb) = make_offscreen_target(&gpu.device, "turned-live-splice", px_size);
            let clear = rt.clear_color();
            renderer.set_fade_stops(rt.fade_stops());
            if with_prefix {
                let paint = rt.core().paint_count();
                let proof = rt.core().upload_prefix_proof(false);
                let len = rt.instances.len();
                renderer.next_instances_with_prefix(paint, None, proof, &rt.instances);
                rt.core_mut().note_upload_prefix_submitted(paint, proof, len);
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, px_size);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw_timed(&mut enc, &tv, clear, None);
            rb.copy_from(&mut enc, &tex);
            renderer.submit(&gpu.queue, enc);
            rb.read(&gpu.device)
        };

        let _ = render_rt(&mut fast_renderer, &mut rt, true);
        for (idx, next) in [(1, 3), (2, 6), (3, 4), (4, 5), (5, 2)].into_iter().enumerate() {
            step.set(next);
            rev.bump();
            rt.frame(DT);
            assert_eq!(rt.core().tree.build_gen, b0, "scale={scale} step={next:?}: must splice");
            assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, (idx + 1) as u64);
            let got = render_rt(&mut fast_renderer, &mut rt, true);

            let mut fresh = Runtime::new(
                TurnedState { rev: crate::LiveRev::new(), step: Rc::new(Cell::new(next)) },
                view,
                logical,
                Env::new(true, scale),
            );
            fresh.frame(0.0);
            let want = render_rt(&mut ref_renderer, &mut fresh, false);
            assert_eq!(got, want, "scale={scale} step={next:?}: spliced GPU pixels must match full rebuild");
        }
    }
}
