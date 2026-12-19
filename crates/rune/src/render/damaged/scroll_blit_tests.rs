//! End-to-end GPU pixel-parity tests (`assert_eq!(got, want)` byte-for-byte vs whole-frame
//! `draw()`) for GPU `ScrollBlit` (`dy != 0` vertical scroll, `dx != 0` horizontal pane slide
//! with resizing rounded panel, preserving `CopyRing` interaction + idle `ScrollBack` retirement)
//! and opaque-rect symmetric-difference partial damage on `Offscreen` targets.

use bytemuck::Zeroable;

use super::*;
use crate::text::Atlas;
use crate::window::damage::{Damage, GlyphAtlas, Plan};

fn offscreen_copy_dst(gpu: &Gpu, size: (u32, u32), label: &str) -> Offscreen {
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    Offscreen::from_texture(texture).with_readback(&gpu.device)
}

fn rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    fill: [f32; 4],
    clip: [f32; 4],
) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn bordered_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    clip: [f32; 4],
) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii,
        fill,
        border,
        params: [1.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn render_whole(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut Atlas,
    target: &Offscreen,
    instances: &[Instance],
    clear: [f32; 4],
) -> Vec<u8> {
    let size = (target.width, target.height);
    renderer.set_fade_stops([0.0; 2]);
    renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn build_vertical_gpu_scene(scroll_y: f32, size: (u32, u32)) -> Vec<Instance> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let vp_clip = [0.0, 24.0, w, h - 20.0];
    let mut out = Vec::new();
    // Static header bar, viewport background, and static footer bar.
    out.push(rect(0.0, 0.0, w, 24.0, [0.0; 4], [0.11, 0.13, 0.17, 1.0], NO_CLIP));
    out.push(rect(8.0, 6.0, 40.0, 12.0, [4.0; 4], [0.85, 0.45, 0.25, 1.0], NO_CLIP));
    out.push(rect(0.0, 24.0, w, h - 44.0, [0.0; 4], [0.07, 0.08, 0.10, 1.0], NO_CLIP));

    // 24 distinct rows (16 px pitch) scrolling inside `[24..h-20]`.
    for row in 0..24usize {
        let y = 24.0 + row as f32 * 16.0 - scroll_y;
        if y + 16.0 <= 24.0 || y >= h - 20.0 {
            continue;
        }
        let r = 0.14 + ((row * 37) % 100) as f32 * 0.005;
        let g = 0.18 + ((row * 53) % 100) as f32 * 0.005;
        let b = 0.24 + ((row * 71) % 100) as f32 * 0.005;
        out.push(bordered_rect(
            8.0,
            y + 1.0,
            w - 24.0,
            14.0,
            [3.0; 4],
            [r, g, b, 1.0],
            [0.35, 0.40, 0.50, 1.0],
            vp_clip,
        ));
        for col in 0..4usize {
            out.push(rect(
                16.0 + col as f32 * 64.0 + (row % 3) as f32 * 4.0,
                y + 4.0,
                28.0,
                8.0,
                [2.0; 4],
                [(b * 1.1).min(1.0), r, (g * 0.9).min(1.0), 1.0],
                vp_clip,
            ));
        }
    }
    // Stationary bottom status bar.
    out.push(rect(0.0, h - 20.0, w, 20.0, [0.0; 4], [0.10, 0.11, 0.14, 1.0], NO_CLIP));
    out.push(rect(w - 48.0, h - 14.0, 36.0, 8.0, [2.0; 4], [0.3, 0.75, 0.5, 1.0], NO_CLIP));
    out
}

#[test]
fn gpu_scroll_blit_vertical_scroll_matches_whole_render_byte_for_byte() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320u32, 240u32);
    let clear = [0.07, 0.08, 0.10, 1.0];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut fresh_atlas = Atlas::new();
    let target = offscreen_copy_dst(&gpu, size, "gpu-scroll-vert-inc");
    let fresh_target = offscreen_copy_dst(&gpu, size, "gpu-scroll-vert-fresh");
    let mut damage = Damage::default();
    let ga = GlyphAtlas::of(&atlas);

    // Scroll up 5 steps (`dy = -16`), then scroll down 2 steps (`dy = +16`).
    let offsets = [0.0f32, 16.0, 32.0, 48.0, 64.0, 80.0, 64.0, 48.0];
    let mut live_scroll_blits = 0usize;

    for (step, &scroll_y) in offsets.iter().enumerate() {
        let instances = build_vertical_gpu_scene(scroll_y, size);
        renderer.next_instances(step as u64 + 1, None, &instances);
        let plan = damage.plan_with(
            renderer.last_instances(),
            &instances,
            size,
            clear,
            1,
            ga,
            [0.0; 2],
            true,
            false,
        );
        renderer.set_fade_stops([0.0; 2]);
        let mut armed_scroll = None;
        match plan {
            Plan::ScrollBlit { blit, draw, .. } => {
                assert!(
                    renderer.arm_damage_scroll_culled(
                        &gpu.device,
                        &gpu.queue,
                        &instances,
                        blit,
                        &draw,
                        clear,
                        size,
                        OFFSCREEN_FORMAT,
                        true,
                    ),
                    "step {step}: expected arm_damage_scroll_culled to succeed",
                );
                armed_scroll = Some(blit);
            }
            Plan::Part { draw, .. } => {
                renderer.arm_damage_culled(
                    &gpu.device,
                    &gpu.queue,
                    &instances,
                    &draw,
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    true,
                );
            }
            Plan::All(_) => {
                assert_eq!(step, 0, "only initial frame should plan All");
            }
        }
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, clear);
        let ran_blit = lock(&renderer.damage).last_scroll_blit.get();
        let drawn = renderer.damage_drawn();
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = target.read(&gpu.device);

        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(
            got, want,
            "step {step} (scroll_y={scroll_y}, drawn={drawn:?}, blit={ran_blit:?}) must match whole render byte-for-byte",
        );

        if step >= 3 {
            let expected_dy = if step <= 5 { -16 } else { 16 };
            assert_eq!(drawn, Ok(KeptDraw::Partial), "step {step} must draw Partial");
            let blit = ran_blit.expect("step >= 3 must execute GPU ScrollBlit");
            assert_eq!(Some(blit), armed_scroll);
            assert_eq!(blit.delta(), (0, expected_dy));
            live_scroll_blits += 1;
        }
    }
    assert_eq!(live_scroll_blits, 5);
}

#[test]
fn gpu_scroll_blit_horizontal_pane_slide_with_resizing_panel_matches_whole_render_byte_for_byte() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (400u32, 240u32);
    let clear = [0.05, 0.06, 0.08, 1.0];

    let build = |sidebar_w: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        out.push(rect(0.0, 0.0, 400.0, 240.0, [0.0; 4], clear, NO_CLIP));
        out.push(rect(0.0, 16.0, sidebar_w, 208.0, [0.0; 4], [0.09, 0.10, 0.13, 1.0], NO_CLIP));
        let panel_w = 392.0 - sidebar_w;
        out.push(rect(
            sidebar_w,
            16.0,
            panel_w,
            208.0,
            [10.0; 4],
            [0.14, 0.15, 0.19, 1.0],
            NO_CLIP,
        ));
        let content_clip = [sidebar_w, 16.0, 392.0, 224.0];
        // 9 rows × 3 cols spanning ~66% of the viewport so normal diff trips MOST and exercises
        // horizontal `Plan::ScrollBlit` on every spring step.
        for row in 0..9usize {
            let y = 20.0 + row as f32 * 22.0;
            for col in 0..3usize {
                let x = sidebar_w + 8.0 + col as f32 * 94.0;
                let r = 0.22 + ((row * 17 + col * 29) % 70) as f32 * 0.01;
                let g = 0.30 + ((row * 23 + col * 11) % 60) as f32 * 0.01;
                let b = 0.40 + ((row * 13 + col * 31) % 50) as f32 * 0.01;
                out.push(rect(x, y, 86.0, 16.0, [4.0; 4], [r, g, b, 1.0], content_clip));
            }
        }
        out
    };

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut fresh_atlas = Atlas::new();
    let target = offscreen_copy_dst(&gpu, size, "gpu-scroll-horiz-inc");
    let fresh_target = offscreen_copy_dst(&gpu, size, "gpu-scroll-horiz-fresh");
    let mut damage = Damage::default();
    let ga = GlyphAtlas::of(&atlas);

    let widths = [96.0f32, 84.0, 72.0, 60.0, 48.0, 36.0];
    for (step, &sw) in widths.iter().enumerate() {
        let instances = build(sw);
        renderer.next_instances(step as u64 + 1, None, &instances);
        let plan = damage.plan_with(
            renderer.last_instances(),
            &instances,
            size,
            clear,
            1,
            ga,
            [0.0; 2],
            true,
            false,
        );
        renderer.set_fade_stops([0.0; 2]);
        match plan {
            Plan::ScrollBlit { blit, draw, .. } => {
                assert!(renderer.arm_damage_scroll_culled(
                    &gpu.device,
                    &gpu.queue,
                    &instances,
                    blit,
                    &draw,
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    true,
                ));
            }
            Plan::Part { draw, .. } => {
                renderer.arm_damage_culled(
                    &gpu.device,
                    &gpu.queue,
                    &instances,
                    &draw,
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    true,
                );
            }
            Plan::All(_) => assert_eq!(step, 0),
        }
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, clear);
        let ran_blit = lock(&renderer.damage).last_scroll_blit.get();
        let drawn = renderer.damage_drawn();
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = target.read(&gpu.device);

        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(
            got, want,
            "horizontal slide step {step} (sw={sw}, drawn={drawn:?}, blit={ran_blit:?}) must match whole render byte-for-byte",
        );
        if step >= 3 {
            assert_eq!(drawn, Ok(KeptDraw::Partial));
            let blit = ran_blit.expect("step >= 3 must execute horizontal GPU ScrollBlit");
            assert_eq!(blit.delta(), (-12, 0));
        }
    }
}

#[test]
fn gpu_scroll_blit_with_preserving_copy_ring_and_idle_scroll_back_retirement() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320u32, 240u32);
    let clear = [0.06, 0.07, 0.09, 1.0];

    // Narrow 128×208 scrolling column (~35% of viewport) with > MANY (1,066) shifted items plus a
    // tiny corner indicator so normal diff escalates (`middle_union` > MOST) into `Plan::ScrollBlit`,
    // while `CopyRing` keeps `[blit, strips, indicator]` (~31% < 60%) on `CopyPlan::SubRects`.
    let build = |scroll_y: f32, badge_on: bool, tick: u32| -> Vec<Instance> {
        let vp_clip = [16.0, 16.0, 144.0, 224.0];
        let mut out = Vec::new();
        out.push(rect(0.0, 0.0, 320.0, 240.0, [0.0; 4], clear, NO_CLIP));
        out.push(rect(16.0, 16.0, 128.0, 208.0, [0.0; 4], [0.10, 0.11, 0.14, 1.0], NO_CLIP));
        for row in 0..24usize {
            let y = 16.0 + row as f32 * 16.0 - scroll_y;
            if y + 16.0 <= 16.0 || y >= 224.0 {
                continue;
            }
            let r_ch = 0.12 + row as f32 * 0.035;
            out.push(rect(24.0, y + 2.0, 54.0, 12.0, [2.0; 4], [r_ch, 0.4, 0.65, 1.0], vp_clip));
            out.push(rect(82.0, y + 2.0, 54.0, 12.0, [2.0; 4], [r_ch, 0.5, 0.55, 1.0], vp_clip));
            for col in 0..20usize {
                for sub in 0..4usize {
                    out.push(Instance {
                        rect: [26.0 + col as f32 * 5.0, y + 2.0 + sub as f32 * 3.0, 4.0, 3.0],
                        fill: [r_ch, 0.2 + col as f32 * 0.03, 0.3 + sub as f32 * 0.15, 1.0],
                        params: [1.0, KIND_INSET, 0.0, 1.0],
                        clip: vp_clip,
                        ..Instance::zeroed()
                    });
                }
            }
        }
        // Stationary right-hand pane with toggling status dot + tiny bottom-right tick indicator.
        out.push(rect(170.0, 20.0, 134.0, 200.0, [6.0; 4], [0.12, 0.13, 0.16, 1.0], NO_CLIP));
        let dot_color = if badge_on { [0.9, 0.3, 0.25, 1.0] } else { [0.25, 0.75, 0.4, 1.0] };
        out.push(rect(280.0, 32.0, 12.0, 12.0, [6.0; 4], dot_color, NO_CLIP));
        let tick_c = 0.2 + (tick % 8) as f32 * 0.08;
        out.push(rect(296.0, 216.0, 8.0, 8.0, [0.0; 4], [tick_c, 0.3, 0.6, 1.0], NO_CLIP));
        out
    };

    let ring_targets = [
        offscreen_copy_dst(&gpu, size, "ring-scroll-bb0"),
        offscreen_copy_dst(&gpu, size, "ring-scroll-bb1"),
        offscreen_copy_dst(&gpu, size, "ring-scroll-bb2"),
    ];
    let fresh_target = offscreen_copy_dst(&gpu, size, "ring-scroll-fresh");
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut fresh_atlas = Atlas::new();
    let mut damage = Damage::default();
    let ga = GlyphAtlas::of(&atlas);
    let copy_target = CopyRingTarget::Preserving { generation: 1, buffer_count: 3 };
    let one_tex_bytes = u64::from(size.0) * u64::from(size.1) * 4;

    let mut frame_idx = 0usize;
    let mut saw_subrect_scroll = false;
    // 7 scroll frames across 3 rotating backbuffers: seeds ring, then runs ScrollBlit + SubRects copy.
    for step in 0..7usize {
        let instances = build(step as f32 * 16.0, false, step as u32);
        renderer.next_instances(frame_idx as u64 + 1, None, &instances);
        let plan = damage.plan_with(renderer.last_instances(), &instances, size, clear, 1, ga, [0.0; 2], true, false);
        renderer.set_fade_stops([0.0; 2]);
        renderer.set_damage_copy_target(copy_target);
        match plan {
            Plan::ScrollBlit { blit, draw, .. } => {
                assert!(renderer.arm_damage_scroll_culled(
                    &gpu.device, &gpu.queue, &instances, blit, &draw, clear, size, OFFSCREEN_FORMAT, true,
                ));
            }
            Plan::Part { draw, .. } => {
                panic!("step {step}: expected Plan::ScrollBlit (> MANY narrow column), got Plan::Part({draw:?})");
            }
            Plan::All(_) => {
                assert_eq!(step, 0, "only frame 0 should plan All");
            }
        }
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let bb = frame_idx % 3;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &ring_targets[bb].view, clear);
        let ran_blit = lock(&renderer.damage).last_scroll_blit.get();
        let copy_plan = lock(&renderer.damage).last_copy_plan.get();
        let drawn = renderer.damage_drawn();
        ring_targets[bb].copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = ring_targets[bb].read(&gpu.device);
        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(got, want, "ring scroll step {step} (bb={bb}, copy={copy_plan:?}) mismatch");
        if ran_blit.is_some() && matches!(copy_plan, Some(CopyPlan::SubRects(_))) {
            assert_eq!(drawn, Ok(KeptDraw::Partial));
            saw_subrect_scroll = true;
        }
        frame_idx += 1;
    }
    assert!(saw_subrect_scroll, "narrow-column scroll on 3-buffer ring must use CopyPlan::SubRects");
    assert_eq!(
        renderer.retained_damage_residency(),
        Some((one_tex_bytes * 2, true)),
        "active scroll burst must report both kept and scroll_back textures",
    );
    assert_eq!(
        renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy),
        GpuResourceBytes { bytes: one_tex_bytes * 2, count: 2 },
        "active scroll burst must report 2 DamageCopy GPU texture allocations",
    );

    // After SCROLL_BACK_IDLE_FRAMES non-scroll partial frames, ScrollBack must auto-retire to 1× VRAM.
    let settled_scroll = 6.0 * 16.0;
    for idle in 0..SCROLL_BACK_IDLE_FRAMES {
        let instances = build(settled_scroll, idle % 2 == 1, 6);
        renderer.next_instances(frame_idx as u64 + 1, None, &instances);
        let Plan::Part { draw, .. } =
            damage.plan_with(renderer.last_instances(), &instances, size, clear, 1, ga, [0.0; 2], true, false)
        else {
            panic!("post-scroll badge blink must stay Plan::Part");
        };
        renderer.set_fade_stops([0.0; 2]);
        renderer.set_damage_copy_target(copy_target);
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, &draw, clear, size, OFFSCREEN_FORMAT, true);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let bb = frame_idx % 3;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &ring_targets[bb].view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
        ring_targets[bb].copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = ring_targets[bb].read(&gpu.device);
        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(got, want, "post-scroll idle frame {idle} mismatch");
        frame_idx += 1;
    }
    assert_eq!(
        renderer.retained_damage_residency(),
        Some((one_tex_bytes, true)),
        "ScrollBack must retire after SCROLL_BACK_IDLE_FRAMES non-scroll partial frames",
    );
    assert_eq!(
        renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy),
        GpuResourceBytes { bytes: one_tex_bytes, count: 1 },
        "retired ScrollBack must drop DamageCopy GPU texture allocation count back to 1",
    );
}

#[test]
fn gpu_opaque_rect_symmetric_diff_matches_whole_render_byte_for_byte() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (400u32, 240u32);
    let clear = [0.06, 0.07, 0.09, 1.0];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut fresh_atlas = Atlas::new();
    let target = offscreen_copy_dst(&gpu, size, "gpu-symdiff-inc");
    let fresh_target = offscreen_copy_dst(&gpu, size, "gpu-symdiff-fresh");
    let mut damage = Damage::default();
    let ga = GlyphAtlas::of(&atlas);

    let build = |x0: f32, radii: [f32; 4], btn_hot: bool| -> Vec<Instance> {
        let btn_color = if btn_hot { [0.85, 0.35, 0.25, 1.0] } else { [0.25, 0.45, 0.80, 1.0] };
        vec![
            rect(0.0, 0.0, 400.0, 240.0, [0.0; 4], clear, NO_CLIP),
            rect(x0, 16.0, 392.0 - x0, 208.0, radii, [0.15, 0.16, 0.20, 1.0], NO_CLIP),
            rect(220.0, 96.0, 64.0, 32.0, [6.0; 4], btn_color, NO_CLIP),
        ]
    };

    // Prime & allocate on circular corners (0..=2), live Partial slides (3..=4), switch radii to
    // Apple continuous (5: fails closed to All -> Behind), catch up on continuous corners (6: Part
    // + Whole catch-up), then live Partial slide on continuous corners (7).
    let steps = [
        (96.0f32, [10.0; 4], false),
        (92.0, [10.0; 4], false),
        (88.0, [10.0; 4], false),
        (76.0, [10.0; 4], true),
        (64.0, [10.0; 4], false),
        (64.0, [-12.0; 4], false),
        (52.0, [-12.0; 4], true),
        (40.0, [-12.0; 4], false),
    ];

    for (idx, &(x0, radii, hot)) in steps.iter().enumerate() {
        let instances = build(x0, radii, hot);
        renderer.next_instances(idx as u64 + 1, None, &instances);
        let plan = damage.plan_with(renderer.last_instances(), &instances, size, clear, 1, ga, [0.0; 2], true, false);
        renderer.set_fade_stops([0.0; 2]);
        if let Plan::Part { draw, .. } = &plan {
            renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, draw, clear, size, OFFSCREEN_FORMAT, true);
        }
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, clear);
        let drawn = renderer.damage_drawn();
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = target.read(&gpu.device);
        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(got, want, "sym-diff GPU step {idx} (x0={x0}, radii={radii:?}) mismatch");
        match idx {
            3 | 4 | 7 => {
                assert!(matches!(plan, Plan::Part { .. }), "step {idx} must stay on Plan::Part: {plan:?}");
                assert_eq!(drawn, Ok(KeptDraw::Partial), "step {idx} must draw Partial");
            }
            6 => {
                assert!(matches!(plan, Plan::Part { .. }), "step 6 must stay on Plan::Part: {plan:?}");
                assert_eq!(drawn, Ok(KeptDraw::Whole), "step 6 catches up retained after radii switch");
            }
            _ => {}
        }
    }
}

#[test]
fn gpu_scroll_blit_photo_grid_with_dirty_tile_matches_whole_render_byte_for_byte() {
    use crate::pixels::{ImageAtlas, Pixels};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320u32, 240u32);
    let clear = [0.05, 0.06, 0.08, 1.0];

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut fresh_atlas = Atlas::new();
    let target = offscreen_copy_dst(&gpu, size, "gpu-scroll-photo-inc");
    let fresh_target = offscreen_copy_dst(&gpu, size, "gpu-scroll-photo-fresh");
    let mut damage = Damage::default();
    let ga = GlyphAtlas::of(&atlas);

    // 48 distinct 16x16 thumbnails (4 cols x 12 rows), all packed on page 0.
    let tiles: Vec<Pixels> = (0..48usize)
        .map(|i| {
            let r = 40u8.wrapping_add((i as u8).wrapping_mul(29));
            let g = 60u8.wrapping_add((i as u8).wrapping_mul(47));
            let b = 80u8.wrapping_add((i as u8).wrapping_mul(61));
            Pixels::from_rgba(16, 16, [r, g, b, 255].repeat(16 * 16))
        })
        .collect();
    let mut images = ImageAtlas::default();
    let mut fresh_images = ImageAtlas::default();
    let mut placements = Vec::with_capacity(tiles.len());
    for px in &tiles {
        let p = images.place(px, [72.0, 40.0]).expect("place photo tile");
        let fp = fresh_images.place(px, [72.0, 40.0]).expect("place fresh photo tile");
        assert_eq!(p, fp, "mirror atlases must place identically");
        placements.push(p);
    }
    images.end_frame();
    fresh_images.end_frame();

    let build_grid = |scroll_y: f32| -> Vec<Instance> {
        let vp_clip = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let mut out = Vec::new();
        for row in 0..12usize {
            let y = row as f32 * 44.0 - scroll_y;
            if y + 44.0 <= 0.0 || y >= size.1 as f32 {
                continue;
            }
            for col in 0..4usize {
                let idx = row * 4 + col;
                let p = placements[idx];
                out.push(Instance {
                    rect: [8.0 + col as f32 * 78.0, y + 2.0, 72.0, 40.0],
                    fill: [1.0, 1.0, 1.0, 1.0],
                    params: [p.page as f32, crate::render::KIND_IMAGE, 0.0, 0.0],
                    uv: p.rect.map(|v| v as f32),
                    clip: vp_clip,
                    ..Instance::zeroed()
                });
            }
        }
        out
    };

    // Steps 0..=3 scroll the pure image grid to prime and run live GPU `ScrollBlit`; step 4
    // scrolls again while simultaneously replacing thumbnail `(row=3, col=1)` inside `dst_rect`.
    let offsets = [0.0f32, 16.0, 32.0, 48.0, 64.0];
    let target_tile_idx = 3 * 4 + 1;
    let mut verified_dirty_scroll_blit = false;

    for (step, &scroll_y) in offsets.iter().enumerate() {
        if step == 4 {
            tiles[target_tile_idx].set(16, 16, [250, 240, 20, 255].repeat(16 * 16));
            assert!(images.try_refresh_shown_in_place().is_some());
            assert!(fresh_images.try_refresh_shown_in_place().is_some());
        }
        let dirty = images.dirty_images();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
        fresh.upload_images(&gpu.device, &gpu.queue, &mut fresh_images);

        let instances = build_grid(scroll_y);
        renderer.next_instances(step as u64 + 1, None, &instances);
        let planned = damage.plan_with_images_and_whole(
            renderer.last_instances(),
            &instances,
            size,
            clear,
            1,
            ga,
            [0.0; 2],
            !dirty.is_whole(),
            false,
            dirty.as_rects(),
        );
        renderer.set_fade_stops([0.0; 2]);
        let mut armed_scroll = None;
        match planned.plan {
            Plan::ScrollBlit { blit, draw, .. } => {
                if step == 4 {
                    // Row 3 col 1 at `scroll_y = 64.0`: `x = 86..158`, `y = 70..110`.
                    let tile_rect = [86u32, 70, 158, 110];
                    assert!(
                        blit.dst_x <= tile_rect[0]
                            && blit.dst_y <= tile_rect[1]
                            && blit.dst_x + blit.width >= tile_rect[2]
                            && blit.dst_y + blit.height >= tile_rect[3],
                        "updated tile {tile_rect:?} must lie inside blit dst_rect {blit:?}",
                    );
                    assert!(
                        draw.iter().any(|&[x, y, w, h]| {
                            x <= tile_rect[0]
                                && y <= tile_rect[1]
                                && x + w >= tile_rect[2]
                                && y + h >= tile_rect[3]
                        }),
                        "updated tile {tile_rect:?} must be covered by scroll draw={draw:?}",
                    );
                }
                assert!(
                    renderer.arm_damage_scroll_culled(
                        &gpu.device,
                        &gpu.queue,
                        &instances,
                        blit,
                        &draw,
                        clear,
                        size,
                        OFFSCREEN_FORMAT,
                        true,
                    ),
                    "step {step}: expected arm_damage_scroll_culled to succeed",
                );
                armed_scroll = Some(blit);
            }
            Plan::Part { draw, .. } => {
                renderer.arm_damage_culled(
                    &gpu.device,
                    &gpu.queue,
                    &instances,
                    &draw,
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    true,
                );
            }
            Plan::All(_) => {
                assert_eq!(step, 0, "only initial frame should plan All");
            }
        }
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, clear);
        let ran_blit = lock(&renderer.damage).last_scroll_blit.get();
        let drawn = renderer.damage_drawn();
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let got = target.read(&gpu.device);

        let want = render_whole(&gpu, &mut fresh, &mut fresh_atlas, &fresh_target, &instances, clear);
        assert_eq!(
            got, want,
            "step {step} (scroll_y={scroll_y}, drawn={drawn:?}, blit={ran_blit:?}) photo grid must match whole render byte-for-byte",
        );

        if step == 4 {
            assert_eq!(drawn, Ok(KeptDraw::Partial), "step 4 dirty-tile scroll must draw Partial");
            let blit = ran_blit.expect("step 4 must execute GPU ScrollBlit");
            assert_eq!(Some(blit), armed_scroll);
            assert_eq!(blit.delta(), (0, -16));
            verified_dirty_scroll_blit = true;
        }
    }
    assert!(verified_dirty_scroll_blit);
}

#[allow(clippy::too_many_arguments)]
fn step_scroll_view(
    gpu: &Gpu, ren: &mut Renderer, dmg: &mut Damage, atlas: &mut Atlas,
    tex: &rune_gpu::Texture, view: &rune_gpu::TextureView, rb: &rune_staging::Readback,
    insts: &[Instance], step: u64, size: (u32, u32), clear: [f32; 4],
    tex_fmt: rune_gpu::TextureFormat, copy_dst: bool, arm: bool,
) -> (Vec<u8>, Drawn, Option<ScrollBlit>, Option<ScrollBlit>, Option<ScrollBlitPath>, Option<restore::RestorePath>) {
    let ga = GlyphAtlas::of(atlas);
    ren.next_instances(step, None, insts);
    ren.set_fade_stops([0.0; 2]);
    let mut armed_scroll = None;
    let plan = dmg.plan_with(ren.last_instances(), insts, size, clear, 1, ga, [0.0; 2], arm, false);
    if arm {
        match plan {
            Plan::ScrollBlit { blit, draw, .. } => {
                assert!(ren.arm_damage_scroll_culled(
                    &gpu.device, &gpu.queue, insts, blit, &draw, clear, size, tex_fmt, copy_dst,
                ));
                armed_scroll = Some(blit);
            }
            Plan::Part { draw, .. } => {
                ren.arm_damage_culled(&gpu.device, &gpu.queue, insts, &draw, clear, size, tex_fmt, copy_dst);
            }
            Plan::All(_) => {}
        }
    }
    ren.prepare_ui(&gpu.device, &gpu.queue, atlas, insts, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    ren.draw(&mut enc, view, clear);
    let (blit, path, restore) = {
        let d = lock(&ren.damage);
        (d.last_scroll_blit.get(), d.last_scroll_blit.path(), d.last_restore.get())
    };
    let drawn = ren.damage_drawn();
    rb.copy_from(&mut enc, tex);
    ren.submit(&gpu.queue, enc);
    (rb.read(&gpu.device), drawn, armed_scroll, blit, path, restore)
}

fn make_no_copy_dst_target(
    gpu: &Gpu, size: (u32, u32), tex_fmt: rune_gpu::TextureFormat, view_fmt: rune_gpu::TextureFormat, label: &str,
) -> (rune_gpu::Texture, rune_gpu::TextureView, rune_staging::Readback) {
    let view_formats = if view_fmt != tex_fmt { &[view_fmt][..] } else { &[] };
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
        format: tex_fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats,
    });
    let view = tex.create_view(&rune_gpu::TextureViewDescriptor {
        format: (view_fmt != tex_fmt).then_some(view_fmt), ..Default::default()
    });
    let rb = rune_staging::Readback::new(&gpu.device, "scroll-rp-rb", size.0, size.1, 4);
    (tex, view, rb)
}

#[test]
fn gpu_scroll_blit_render_pass_matches_copy_and_whole_across_scroll_overlays_and_catchup() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (size, clear) = ((320u32, 240u32), [0.07, 0.08, 0.10, 1.0]);
    let (mut rp_ren, mut cp_ren, mut fresh) = (
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
        Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
    );
    rp_ren.attach_gpu(&gpu);
    rp_ren.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
    cp_ren.attach_gpu(&gpu);
    cp_ren.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
    assert!(rp_ren.supports_first_instance());

    let (mut rp_a, mut cp_a, mut fr_a) = (Atlas::new(), Atlas::new(), Atlas::new());
    let (rp_tex, rp_view, rp_rb) = make_no_copy_dst_target(&gpu, size, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, "rp-tgt");
    let cp_tgt = offscreen_copy_dst(&gpu, size, "cp-tgt");
    let fr_tgt = offscreen_copy_dst(&gpu, size, "fr-tgt");
    let cp_rb = rune_staging::Readback::new(&gpu.device, "cp-rb", size.0, size.1, 4);
    let (mut rp_dmg, mut cp_dmg) = (Damage::default(), Damage::default());

    // Sticky top/bottom chrome, scrolling rows, and a stationary floating overlay pill inside
    // the scroll viewport so exposed strips and stationary overlays are both verified.
    let build = |sy: f32| -> Vec<Instance> {
        let mut out = build_vertical_gpu_scene(sy, size);
        out.push(bordered_rect(
            184.0, 96.0, 112.0, 32.0, [8.0; 4],
            [0.18, 0.24, 0.34, 0.92], [0.55, 0.72, 0.95, 1.0], NO_CLIP,
        ));
        out
    };
    // Up 5 steps, reverse 2 steps, unarmed whole draw (Behind), armed catch-up Whole, live resume.
    let steps: &[(f32, bool)] = &[
        (0.0, true), (16.0, true), (32.0, true), (48.0, true), (64.0, true),
        (80.0, true), (64.0, true), (48.0, true), (48.0, false), (32.0, true), (16.0, true),
    ];
    let mut live_rp_blits = 0usize;

    for (idx, &(sy, arm)) in steps.iter().enumerate() {
        let insts = build(sy);
        let (rp_px, rp_d, rp_arm, rp_b, rp_p, rp_r) = step_scroll_view(
            &gpu, &mut rp_ren, &mut rp_dmg, &mut rp_a, &rp_tex, &rp_view, &rp_rb,
            &insts, idx as u64 + 1, size, clear, OFFSCREEN_FORMAT, false, arm,
        );
        let (cp_px, cp_d, _, cp_b, cp_p, cp_r) = step_scroll_view(
            &gpu, &mut cp_ren, &mut cp_dmg, &mut cp_a, cp_tgt.view.texture(), &cp_tgt.view, &cp_rb,
            &insts, idx as u64 + 1, size, clear, OFFSCREEN_FORMAT, true, arm,
        );
        let want = render_whole(&gpu, &mut fresh, &mut fr_a, &fr_tgt, &insts, clear);
        assert_eq!(rp_px, want, "step {idx} (sy={sy}): render-pass != whole");
        assert_eq!(rp_px, cp_px, "step {idx} (sy={sy}): render-pass != copy-path");
        match idx {
            3..=7 | 10 => {
                assert_eq!((rp_d, cp_d), (Ok(KeptDraw::Partial), Ok(KeptDraw::Partial)));
                assert_eq!((rp_b, cp_b), (rp_arm, rp_arm));
                assert_eq!((rp_p, rp_r), (Some(ScrollBlitPath::RenderPass), Some(restore::RestorePath::Blit)));
                assert_eq!((cp_p, cp_r), (Some(ScrollBlitPath::Copy), Some(restore::RestorePath::Copy)));
                live_rp_blits += 1;
            }
            8 => assert_eq!(rp_d, Err("not armed")),
            9 => {
                assert_eq!((rp_d, rp_r), (Ok(KeptDraw::Whole), Some(restore::RestorePath::Blit)));
            }
            _ => {}
        }
    }
    assert_eq!(live_rp_blits, 6);
}

#[test]
fn gpu_scroll_blit_render_pass_horizontal_slide_and_mixed_srgb_unorm_view_formats() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 1. Horizontal pane slide (dx != 0, both directions) on copy_dst = false.
    let (size, clear) = ((400u32, 240u32), [0.05, 0.06, 0.08, 1.0]);
    let build_h = |sw: f32| -> Vec<Instance> {
        let mut out = vec![
            rect(0.0, 0.0, 400.0, 240.0, [0.0; 4], clear, NO_CLIP),
            rect(0.0, 16.0, sw, 208.0, [0.0; 4], [0.09, 0.10, 0.13, 1.0], NO_CLIP),
            rect(sw, 16.0, 392.0 - sw, 208.0, [8.0; 4], [0.12, 0.14, 0.18, 1.0], NO_CLIP),
        ];
        let pane_clip = [sw + 8.0, 24.0, 384.0, 216.0];
        for row in 0..8usize {
            for col in 0..5usize {
                out.push(rect(
                    sw + 12.0 + col as f32 * 44.0, 28.0 + row as f32 * 22.0, 36.0, 16.0, [3.0; 4],
                    [0.2 + row as f32 * 0.08, 0.25 + col as f32 * 0.12, 0.55, 1.0], pane_clip,
                ));
            }
        }
        out
    };
    let (mut ren, mut fresh) = (Renderer::new(&gpu.device, OFFSCREEN_FORMAT), Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    ren.attach_gpu(&gpu);
    ren.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
    let (mut atlas, mut fr_a, mut dmg) = (Atlas::new(), Atlas::new(), Damage::default());
    let (h_tex, h_view, h_rb) = make_no_copy_dst_target(&gpu, size, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, "h-rp");
    let fr_tgt = offscreen_copy_dst(&gpu, size, "h-fresh");
    let mut h_blits = 0usize;
    for (step, &sw) in [80.0f32, 96.0, 112.0, 128.0, 112.0, 96.0].iter().enumerate() {
        let insts = build_h(sw);
        let (got, drawn, _, _, path, restore) = step_scroll_view(
            &gpu, &mut ren, &mut dmg, &mut atlas, &h_tex, &h_view, &h_rb,
            &insts, step as u64 + 1, size, clear, OFFSCREEN_FORMAT, false, true,
        );
        let want = render_whole(&gpu, &mut fresh, &mut fr_a, &fr_tgt, &insts, clear);
        assert_eq!(got, want, "horizontal slide step {step} mismatch");
        if step >= 3 {
            assert_eq!((drawn, path, restore), (Ok(KeptDraw::Partial), Some(ScrollBlitPath::RenderPass), Some(restore::RestorePath::Blit)));
            h_blits += 1;
        }
    }
    assert_eq!(h_blits, 3);

    // 2. Mixed *Srgb texture / *Unorm view and *Unorm texture / *Srgb view byte-for-byte parity.
    let msize = (256u32, 192u32);
    for (tex_fmt, view_fmt) in [
        (OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT),
        (OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR),
    ] {
        let (inc_tex, inc_view, inc_rb) = make_no_copy_dst_target(&gpu, msize, tex_fmt, view_fmt, "mix-inc");
        let (ref_tex, ref_view, ref_rb) = make_no_copy_dst_target(&gpu, msize, tex_fmt, view_fmt, "mix-ref");
        let (mut inc_ren, mut ref_ren) = (Renderer::new(&gpu.device, view_fmt), Renderer::new(&gpu.device, view_fmt));
        inc_ren.attach_gpu(&gpu);
        inc_ren.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
        let (mut a1, mut a2, mut mdmg) = (Atlas::new(), Atlas::new(), Damage::default());
        let mut mixed_blits = 0usize;
        for (step, &sy) in [0.0f32, 16.0, 32.0, 48.0, 32.0].iter().enumerate() {
            let insts = build_vertical_gpu_scene(sy, msize);
            let (got, drawn, _, _, path, restore) = step_scroll_view(
                &gpu, &mut inc_ren, &mut mdmg, &mut a1, &inc_tex, &inc_view, &inc_rb,
                &insts, step as u64 + 1, msize, clear, tex_fmt, false, true,
            );
            ref_ren.set_fade_stops([0.0; 2]);
            ref_ren.prepare_ui(&gpu.device, &gpu.queue, &mut a2, &insts, msize);
            let mut renc = gpu.device.create_command_encoder(&Default::default());
            ref_ren.draw(&mut renc, &ref_view, clear);
            ref_rb.copy_from(&mut renc, &ref_tex);
            ref_ren.submit(&gpu.queue, renc);
            assert_eq!(got, ref_rb.read(&gpu.device), "mixed ({tex_fmt:?}/{view_fmt:?}) step {step} mismatch");
            if step >= 3 {
                assert_eq!((drawn, path, restore), (Ok(KeptDraw::Partial), Some(ScrollBlitPath::RenderPass), Some(restore::RestorePath::Blit)));
                mixed_blits += 1;
            }
        }
        assert_eq!(mixed_blits, 2);
    }
}
