use crate::el::Visual;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{Gpu, Instance, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use crate::runtime::Node;
use crate::runtime::commit::memo_reuse::same_visual;
use crate::{Color, Cx, El, Env, Runtime, Shadow, col, el};

const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const BLACK_40: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.4 };
const INK: Color = Color { r: 0.1, g: 0.15, b: 0.25, a: 1.0 };

const DROP: Shadow = Shadow {
    x: 0.0,
    y: 8.0,
    blur: 24.0,
    spread: 0.0,
    color: BLACK_40,
    inset: false,
};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [1.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn bgra_to_rgba(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * w + x) * 4) as usize;
    [buf[at + 2], buf[at + 1], buf[at], buf[at + 3]]
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * w + x) * 4) as usize;
    [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
}

fn render_gpu<S: 'static>(gpu: &Gpu, rt: &mut Runtime<S>, size: (u32, u32)) -> Vec<u8> {
    let format = if rt.srgb_blend() { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(rt.srgb_blend());
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [1.0; 4]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

fn sd_circular(px: f32, py: f32, rect: [f32; 4], r: f32) -> f32 {
    let hx = rect[2] * 0.5;
    let hy = rect[3] * 0.5;
    let cx = rect[0] + hx;
    let cy = rect[1] + hy;
    let r = r.min(hx.min(hy));
    let qx = (px - cx).abs() - hx + r;
    let qy = (py - cy).abs() - hy + r;
    qx.max(qy).min(0.0) + (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() - r
}

fn sd_continuous(px: f32, py: f32, rect: [f32; 4], r: f32) -> f32 {
    let hx = rect[2] * 0.5;
    let hy = rect[3] * 0.5;
    let r = r.min(hx.min(hy));
    let e = crate::render::CONTINUOUS_K * r;
    let qx = hx - (px - (rect[0] + hx)).abs();
    let qy = hy - (py - (rect[1] + hy)).abs();
    let vx = e - qx;
    let vy = e - qy;
    if vx <= 0.0 || vy <= 0.0 {
        return (-qx).max(-qy);
    }
    let u = vy.atan2(vx) * (4.0 / std::f32::consts::PI) - 1.0;
    let u2 = u * u;
    let g = 1.1460229 + u2 * (-0.37573161 + u2 * (0.30796609 - 0.07724354 * u2));
    (vx * vx + vy * vy).sqrt() - e * g
}

fn first_shadow(instances: &[Instance]) -> Instance {
    *instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Shadow))
        .expect("expected a KIND_SHADOW instance")
}

#[test]
fn size_invariants_and_cold_allocation() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert_eq!(std::mem::size_of::<Visual>(), 32, "Visual must remain 32 bytes");
    assert!(el().vis.cold.is_empty(), "plain el() must not allocate VisualCold");
    assert!(!el().vis.shadow_outside, "shadow_outside defaults to false");
    assert!(el().shadow_outside().vis.shadow_outside);
}

#[test]
fn same_visual_and_keep_epoch_track_shadow_outside_toggle() {
    let plain = el().size(200.0, 120.0).radius(12.0).box_shadow(DROP);
    let outside_a = el().size(200.0, 120.0).radius(12.0).shadow_outside().box_shadow(DROP);
    let outside_b = el().size(200.0, 120.0).radius(12.0).box_shadow(DROP).shadow_outside();

    assert!(!same_visual(&plain.vis, &outside_a.vis));
    assert!(same_visual(&outside_a.vis, &outside_b.vis));
    assert!(!same_visual(&el().vis, &el().shadow_outside().vis));

    fn view(outside: &bool, _: &mut Cx<bool>) -> El {
        let mut box_el = el().key("frame").absolute(40.0, 40.0).size(200.0, 120.0).radius(12.0).box_shadow(DROP);
        if *outside {
            box_el = box_el.shadow_outside();
        }
        el().size(280.0, 220.0).fill(WHITE).child(box_el)
    }

    let mut rt = Runtime::new(false, view, (280.0, 220.0), Env::new(false, 1.0));
    rt.frame(0.0);
    assert_eq!(first_shadow(&rt.instances).uv, [0.0; 4], "default unfilled box keeps full glow");

    rt.update(|s, tx| {
        *s = true;
        tx.instant();
    });
    rt.frame(0.016);
    let sh = first_shadow(&rt.instances);
    assert_eq!(sh.uv, [0.0, -8.0, 200.0, 120.0], "toggling shadow_outside on punches the hole");
    assert_eq!(sh.radii[3], 12.0);

    rt.update(|s, tx| {
        *s = false;
        tx.instant();
    });
    rt.frame(0.032);
    assert_eq!(first_shadow(&rt.instances).uv, [0.0; 4], "toggling shadow_outside off clears the hole");
}

#[test]
fn builder_order_is_independent_and_scales_to_device_pixels() {
    let build = |before: bool, scale: f32| {
        let mut rt = Runtime::new(
            before,
            |&b, _: &mut Cx<bool>| {
                let mut e = el().absolute(20.0, 20.0).size(100.0, 60.0).radius(10.0);
                e = if b { e.shadow_outside().box_shadow(DROP) } else { e.box_shadow(DROP).shadow_outside() };
                el().size(160.0, 140.0).child(e)
            },
            (160.0, 140.0),
            Env::new(false, scale),
        );
        rt.frame(0.0);
        rt.instances.clone()
    };

    let a = build(true, 1.0);
    let b = build(false, 1.0);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u32>(&a),
        bytemuck::cast_slice::<Instance, u32>(&b),
    );

    let hi = first_shadow(&build(true, 2.0));
    assert_eq!(hi.uv, [0.0, -16.0, 200.0, 120.0]);
    assert_eq!(hi.radii[3], 20.0);
}

#[test]
fn default_unfilled_box_keeps_interior_glow_unchanged() {
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(280.0, 220.0).fill(WHITE).child(
                el().absolute(40.0, 40.0).size(200.0, 120.0).radius(12.0).box_shadow(DROP),
            )
        },
        (280.0, 220.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let sh = first_shadow(&rt.instances);
    assert_eq!(sh.uv, [0.0; 4]);
    let px = render_cpu(&rt, 280, 220);
    let centre = bgra_to_rgba(&px, 280, 140, 100);
    assert!(centre[0] < 220, "without shadow_outside, interior shows the glow: {centre:?}");
}

#[test]
fn unfilled_shadow_outside_keeps_interior_white_and_outer_pixels_identical_cpu_and_gpu() {
    let make_rt = |outside: bool, srgb: bool| {
        let mut rt = Runtime::new(
            outside,
            |&out, _: &mut Cx<bool>| {
                let mut e = el().absolute(40.0, 40.0).size(200.0, 120.0).radius(12.0).box_shadow(DROP);
                if out { e = e.shadow_outside(); }
                el().size(280.0, 220.0).fill(WHITE).child(e)
            },
            (280.0, 220.0),
            Env::new(false, 1.0),
        );
        rt.set_srgb_blend(srgb);
        rt.frame(0.0);
        rt
    };

    let rect = [40.0, 40.0, 200.0, 120.0];
    let check = |label: &str, full: &[u8], cut: &[u8], read: fn(&[u8], u32, u32, u32) -> [u8; 4]| {
        let mut interior_checked = 0usize;
        let mut exterior_shadowed = 0usize;
        for y in 0..220u32 {
            for x in 0..280u32 {
                let d = sd_circular(x as f32 + 0.5, y as f32 + 0.5, rect, 12.0);
                let p_cut = read(cut, 280, x, y);
                let p_full = read(full, 280, x, y);
                if d <= -0.6 {
                    interior_checked += 1;
                    assert!(
                        p_cut[0] >= 254 && p_cut[1] >= 254 && p_cut[2] >= 254 && p_cut[3] == 255,
                        "{label}: interior pixel ({x},{y}) d={d:.2} expected white, got {p_cut:?}",
                    );
                } else if d >= 0.6 {
                    assert_eq!(
                        p_cut, p_full,
                        "{label}: exterior pixel ({x},{y}) d={d:.2} drifted from default shadow",
                    );
                    if p_cut[0] < 245 {
                        exterior_shadowed += 1;
                    }
                }
            }
        }
        assert!(interior_checked > 20_000);
        // Linear-light blending onto `Rgba8UnormSrgb` gamma-lifts faint shadow tails closer to 255,
        // yielding ~4,774 exterior pixels below 245 vs ~8,868 under sRGB blending.
        assert!(exterior_shadowed > 4_000, "{label}: shadow must still render outside the box");
    };

    let mut rt_full = make_rt(false, true);
    let mut rt_cut = make_rt(true, true);
    let cpu_full = render_cpu(&rt_full, 280, 220);
    let cpu_cut = render_cpu(&rt_cut, 280, 220);
    check("cpu_boot", &cpu_full, &cpu_cut, bgra_to_rgba);

    if let Some(gpu) = Gpu::test_headless() {
        let gpu_full_srgb = render_gpu(&gpu, &mut rt_full, (280, 220));
        let gpu_cut_srgb = render_gpu(&gpu, &mut rt_cut, (280, 220));
        check("gpu_srgb", &gpu_full_srgb, &gpu_cut_srgb, rgba_at);

        let mut rt_full_lin = make_rt(false, false);
        let mut rt_cut_lin = make_rt(true, false);
        let gpu_full_lin = render_gpu(&gpu, &mut rt_full_lin, (280, 220));
        let gpu_cut_lin = render_gpu(&gpu, &mut rt_cut_lin, (280, 220));
        check("gpu_linear", &gpu_full_lin, &gpu_cut_lin, rgba_at);
    }
}

#[test]
fn bordered_unfilled_shadow_outside_keeps_inside_white_and_border_unchanged() {
    let build = |with_shadow: bool| {
        let mut rt = Runtime::new(
            with_shadow,
            |&sh, _: &mut Cx<bool>| {
                let mut e = el().absolute(40.0, 40.0).size(200.0, 120.0).radius(12.0).border(1.0, INK);
                if sh {
                    e = e.shadow_outside().box_shadow(DROP);
                }
                el().size(280.0, 220.0).fill(WHITE).child(e)
            },
            (280.0, 220.0),
            Env::new(false, 1.0),
        );
        rt.set_srgb_blend(true);
        rt.frame(0.0);
        rt
    };

    let rect = [40.0, 40.0, 200.0, 120.0];
    let mut rt_border_only = build(false);
    let mut rt_both = build(true);

    let check = |label: &str, only: &[u8], both: &[u8], read: fn(&[u8], u32, u32, u32) -> [u8; 4]| {
        // Every pixel strictly inside the 1 px border ring is pure white.
        for y in 41..159u32 {
            for x in 41..239u32 {
                let d = sd_circular(x as f32 + 0.5, y as f32 + 0.5, rect, 12.0);
                if d <= -1.6 {
                    let p = read(both, 280, x, y);
                    assert!(
                        p[0] >= 254 && p[1] >= 254 && p[2] >= 254 && p[3] == 255,
                        "{label}: interior pixel ({x},{y}) d={d:.2} expected white, got {p:?}",
                    );
                }
            }
        }
        // Straight-edge opaque border pixels match the unshadowed border identically.
        for x in 60..220u32 {
            assert_eq!(read(both, 280, x, 40), read(only, 280, x, 40), "{label}: top border x={x}");
            assert_eq!(read(both, 280, x, 159), read(only, 280, x, 159), "{label}: bottom border x={x}");
        }
        for y in 60..140u32 {
            assert_eq!(read(both, 280, 40, y), read(only, 280, 40, y), "{label}: left border y={y}");
            assert_eq!(read(both, 280, 239, y), read(only, 280, 239, y), "{label}: right border y={y}");
        }
        // Outer shadow below the bottom edge is present.
        assert!(read(both, 280, 140, 162)[0] < 220, "{label}: bottom drop shadow must remain visible");
    };

    check("cpu_boot", &render_cpu(&rt_border_only, 280, 220), &render_cpu(&rt_both, 280, 220), bgra_to_rgba);
    if let Some(gpu) = Gpu::test_headless() {
        let gpu_only = render_gpu(&gpu, &mut rt_border_only, (280, 220));
        let gpu_both = render_gpu(&gpu, &mut rt_both, (280, 220));
        check("gpu_srgb", &gpu_only, &gpu_both, rgba_at);
    }
}

#[test]
fn continuous_corners_hole_follows_continuous_curve_matching_translucent_fill() {
    let build = |fill: Color, outside: bool| {
        let mut rt = Runtime::new(
            (fill, outside),
            |&(c, out), _: &mut Cx<(Color, bool)>| {
                let mut e = el()
                    .absolute(40.0, 40.0)
                    .size(200.0, 120.0)
                    .radius(24.0)
                    .continuous_corners()
                    .fill(c)
                    .box_shadow(DROP);
                if out { e = e.shadow_outside(); }
                el().size(280.0, 220.0).fill(WHITE).child(e)
            },
            (280.0, 220.0),
            Env::new(false, 1.0),
        );
        rt.set_srgb_blend(true);
        rt.frame(0.0);
        rt
    };

    let mut rt_outside = build(Color::TRANSPARENT, true);
    let rt_translucent = build(Color::WHITE.alpha(0.1), false);
    let sh_out = first_shadow(&rt_outside.instances);
    let sh_ref = first_shadow(&rt_translucent.instances);
    assert_eq!(sh_out.radii[3], -24.0, "continuous_corners encodes negative hole radius");
    assert_eq!(
        bytemuck::bytes_of(&sh_out),
        bytemuck::bytes_of(&sh_ref),
        "shadow instance must match the existing translucent continuous-corner hole byte-for-byte",
    );

    let rect = [40.0, 40.0, 200.0, 120.0];
    let check = |label: &str, px: &[u8], read: fn(&[u8], u32, u32, u32) -> [u8; 4]| {
        let mut corner_outside_shadowed = 0usize;
        for y in 40..160u32 {
            for x in 40..240u32 {
                let d = sd_continuous(x as f32 + 0.5, y as f32 + 0.5, rect, 24.0);
                let p = read(px, 280, x, y);
                if d <= -0.6 {
                    assert!(
                        p[0] >= 254 && p[1] >= 254 && p[2] >= 254 && p[3] == 255,
                        "{label}: inside continuous rect ({x},{y}) d={d:.2} expected white, got {p:?}",
                    );
                } else if d >= 1.5 && y > 130 && p[0] < 245 {
                    corner_outside_shadowed += 1;
                }
            }
        }
        assert!(corner_outside_shadowed > 10, "{label}: shadow should fill outside the rounded corner");
    };

    check("cpu_boot", &render_cpu(&rt_outside, 280, 220), bgra_to_rgba);
    if let Some(gpu) = Gpu::test_headless() {
        check("gpu_srgb", &render_gpu(&gpu, &mut rt_outside, (280, 220)), rgba_at);
    }
}

#[test]
fn crisp_offset_inset_gradient_opaque_slant_and_stuck_shadow_edges() {
    // 1. Crisp offset shadow (blur == 0) over shadow_outside promotes to KIND_SHADOW with hole.
    const CRISP: Shadow = Shadow { x: 8.0, y: 8.0, blur: 0.0, spread: 0.0, color: BLACK_40, inset: false };
    let mut rt_crisp = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(180.0, 140.0).fill(WHITE).child(
                el().absolute(30.0, 30.0).size(100.0, 60.0).radius(8.0).shadow_outside().box_shadow(CRISP),
            )
        },
        (180.0, 140.0),
        Env::new(false, 1.0),
    );
    rt_crisp.frame(0.0);
    let sh_crisp = first_shadow(&rt_crisp.instances);
    assert_eq!(sh_crisp.uv, [-8.0, -8.0, 100.0, 60.0]);
    assert_eq!(sh_crisp.radii[3], 8.0);
    let px_crisp = render_cpu(&rt_crisp, 180, 140);
    assert_eq!(bgra_to_rgba(&px_crisp, 180, 80, 60), [255, 255, 255, 255]);
    assert!(bgra_to_rgba(&px_crisp, 180, 80, 94)[0] < 220, "offset crisp shadow shows below box");

    // 2. Inset shadow is unaffected while outer shadow gets its hole.
    const INSET: Shadow = Shadow { x: 0.0, y: 4.0, blur: 8.0, spread: 0.0, color: BLACK_40, inset: true };
    let mut rt_inset = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(180.0, 140.0).fill(WHITE).child(
                el().absolute(30.0, 30.0)
                    .size(100.0, 60.0)
                    .radius(8.0)
                    .shadow_outside()
                    .box_shadow(DROP)
                    .box_shadow(INSET),
            )
        },
        (180.0, 140.0),
        Env::new(false, 1.0),
    );
    rt_inset.frame(0.0);
    assert_eq!(first_shadow(&rt_inset.instances).uv, [0.0, -8.0, 100.0, 60.0]);
    assert!(
        rt_inset.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Inset)),
        "inset shadow must still be emitted",
    );

    // 3. Unfilled translucent vertical gradient with shadow_outside punches the hole.
    let mut rt_grad = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(180.0, 140.0).child(
                el().absolute(30.0, 30.0)
                    .size(100.0, 60.0)
                    .radius(6.0)
                    .gradient(Color::WHITE.alpha(0.2), Color::TRANSPARENT)
                    .shadow_outside()
                    .box_shadow(DROP),
            )
        },
        (180.0, 140.0),
        Env::new(false, 1.0),
    );
    rt_grad.frame(0.0);
    assert_eq!(first_shadow(&rt_grad.instances).uv, [0.0, -8.0, 100.0, 60.0]);

    // 4. Solid opaque fill with shadow_outside stays byte-identical to default opaque fill.
    let solid = |out: bool| {
        let mut rt = Runtime::new(
            out,
            |&o, _: &mut Cx<bool>| {
                let mut e = el().absolute(20.0, 20.0).size(400.0, 260.0).radius(8.0).fill(WHITE).box_shadow(DROP);
                if o { e = e.shadow_outside(); }
                el().size(480.0, 340.0).child(e)
            },
            (480.0, 340.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.instances.clone()
    };
    assert_eq!(
        bytemuck::cast_slice::<Instance, u32>(&solid(false)),
        bytemuck::cast_slice::<Instance, u32>(&solid(true)),
        "opaque fill keeps its banded fast path with shadow_outside",
    );

    // 5. Slanted box never punches an unslanted hole.
    let mut rt_slant = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(180.0, 140.0).child(
                el().absolute(30.0, 30.0).size(100.0, 60.0).slant(0.2).shadow_outside().box_shadow(DROP),
            )
        },
        (180.0, 140.0),
        Env::new(false, 1.0),
    );
    rt_slant.frame(0.0);
    assert_eq!(first_shadow(&rt_slant.instances).uv, [0.0; 4]);

    // 6. Unfilled sticky header with only stuck_shadow and shadow_outside cuts the hole when stuck.
    let mut rt_sticky = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            col().key("sc").size(200.0, 100.0).scroll(crate::ScrollSpec::default()).child(
                col().w_full()
                    .child(el().w_full().h(40.0))
                    .child(
                        el().key("hdr")
                            .w_full()
                            .h(30.0)
                            .sticky_top(0.0)
                            .stuck_shadow(DROP)
                            .shadow_outside(),
                    )
                    .child(el().w_full().h(300.0)),
            )
        },
        (200.0, 100.0),
        Env::new(false, 1.0),
    );
    rt_sticky.frame(0.0);
    rt_sticky.update(|_, tx| tx.scroll_to_instant("sc", 0.0, 80.0));
    for _ in 0..4 {
        rt_sticky.frame(1.0 / 120.0);
    }
    assert_eq!(
        first_shadow(&rt_sticky.instances).uv,
        [0.0, -8.0, 200.0, 30.0],
        "sticky stuck_shadow honors shadow_outside",
    );
}

#[test]
fn opaque_gradient_boxes_emit_banded_outer_shadows() {
    let shadows = |build: fn() -> El| -> Vec<Instance> {
        let mut rt = Runtime::new(
            build,
            |f, _: &mut Cx<fn() -> El>| el().size(480.0, 340.0).child(f()),
            (480.0, 340.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.instances
            .iter()
            .copied()
            .filter(|i| i.kind() == Some(crate::render::Kind::Shadow))
            .collect()
    };

    let vert = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(22.0)
            .continuous_corners()
            .gradient(WHITE, INK)
            .box_shadow(DROP)
    });
    assert!(vert.len() > 1, "opaque vertical gradient must emit shadow bands");
    assert!(vert.iter().all(|s| s.uv[2] < 0.0), "each shadow band marks negative uv.z");

    let vert_outside = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(22.0)
            .continuous_corners()
            .gradient(WHITE, INK)
            .shadow_outside()
            .box_shadow(DROP)
    });
    assert_eq!(
        bytemuck::cast_slice::<Instance, u32>(&vert),
        bytemuck::cast_slice::<Instance, u32>(&vert_outside),
        "opaque gradient keeps its banded fast path with shadow_outside",
    );

    let linear = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(12.0)
            .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, WHITE), (0.5, INK), (1.0, WHITE)])
            .box_shadow(DROP)
    });
    assert!(linear.len() > 1, "opaque multi-stop linear gradient must emit shadow bands");

    let over_solid = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(12.0)
            .fill(WHITE)
            .gradient(INK.alpha(0.3), Color::TRANSPARENT)
            .box_shadow(DROP)
    });
    assert!(over_solid.len() > 1, "translucent gradient over opaque fill must emit shadow bands");

    let translucent = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(12.0)
            .gradient(WHITE, INK.alpha(0.5))
            .box_shadow(DROP)
    });
    assert_eq!(translucent.len(), 1, "translucent gradient without opaque fill stays unbanded");
    assert_eq!(translucent[0].uv, [0.0; 4]);

    let dimmed = shadows(|| {
        el().absolute(20.0, 20.0)
            .size(400.0, 260.0)
            .radius(12.0)
            .gradient(WHITE, INK)
            .opacity(0.5)
            .box_shadow(DROP)
    });
    assert_eq!(dimmed.len(), 4, "large dimmed opaque gradient frames its cutout hole");
    assert!(
        dimmed.iter().all(|s| s.uv == [0.0, -8.0, 400.0, 260.0] && s.radii[3] == 12.0),
        "dimmed opaque gradient keeps its cutout hole instead of opaque uv bands",
    );
}

#[test]
fn backdrop_blur_panel_frames_outer_shadow_around_hole() {
    let (w, h) = (400u32, 300u32);
    for continuous in [false, true] {
        let mut rt = Runtime::new(
            continuous,
            |&cont, _: &mut Cx<bool>| {
                let mut panel = el()
                    .absolute(40.0, 40.0)
                    .size(320.0, 220.0)
                    .radius(20.0)
                    .backdrop_blur(12.0)
                    .fill(WHITE.alpha(0.2))
                    .box_shadow(DROP);
                if cont {
                    panel = panel.continuous_corners();
                }
                el().size(400.0, 300.0).fill(WHITE).child(panel)
            },
            (400.0, 300.0),
            Env::new(false, 1.0),
        );
        rt.set_srgb_blend(true);
        rt.frame(0.0);

        let shadows: Vec<Instance> = rt
            .instances
            .iter()
            .copied()
            .filter(|i| i.kind() == Some(crate::render::Kind::Shadow))
            .collect();
        assert_eq!(shadows.len(), 4, "continuous={continuous}: large backdrop-blur panel emits 4 frame bands");
        let want_r = if continuous { -20.0 } else { 20.0 };
        for s in &shadows {
            assert_eq!(s.uv, [0.0, -8.0, 320.0, 220.0], "continuous={continuous}: hole uv preserved");
            assert_eq!(s.radii[3], want_r, "continuous={continuous}: hole radius preserved");
            let covers_center = s.clip[0] < 200.0 && s.clip[2] > 200.0 && s.clip[1] < 150.0 && s.clip[3] > 150.0;
            assert!(!covers_center, "continuous={continuous}: panel center must be excluded from shadow clip {:?}", s.clip);
        }

        let whole = [Instance { clip: crate::render::NO_CLIP, ..shadows[0] }];
        let paint_cpu = |insts: &[Instance]| {
            let mut px = vec![0u8; (w * h * 4) as usize];
            let scene = Scene::new(insts, &rt.text.atlas, &rt.images, (w, h), [1.0; 4]);
            cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
            px
        };
        assert_eq!(
            paint_cpu(&shadows),
            paint_cpu(&whole),
            "continuous={continuous}: cpu_boot framed shadow must match single quad byte-for-byte",
        );

        if let Some(gpu) = Gpu::test_headless() {
            let mut paint_gpu = |insts: &[Instance]| {
                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                renderer.set_srgb_blend(true);
                let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, insts, (w, h));
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [1.0; 4]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                target.read(&gpu.device)
            };
            assert_eq!(
                paint_gpu(&shadows),
                paint_gpu(&whole),
                "continuous={continuous}: GPU framed shadow must match single quad byte-for-byte",
            );
        }
    }

    // An ancestor rounded clip stamps `fade[3]` against `inst.clip`, so keep a single shadow quad.
    let mut rt_round = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            col().size(400.0, 300.0).clip_rounded(24.0).child(
                el().absolute(40.0, 40.0)
                    .size(320.0, 220.0)
                    .radius(20.0)
                    .backdrop_blur(12.0)
                    .box_shadow(DROP),
            )
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt_round.frame(0.0);
    let round_sh = rt_round.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Shadow)).count();
    assert_eq!(round_sh, 1, "backdrop-blur panel under ancestor rounded clip stays a single shadow quad");

    // A small backdrop-blur panel stays a single shadow quad.
    let mut rt_small = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(200.0, 160.0).child(
                el().absolute(20.0, 20.0)
                    .size(100.0, 80.0)
                    .radius(12.0)
                    .backdrop_blur(12.0)
                    .box_shadow(DROP),
            )
        },
        (200.0, 160.0),
        Env::new(false, 1.0),
    );
    rt_small.frame(0.0);
    let small_sh = rt_small.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Shadow)).count();
    assert_eq!(small_sh, 1, "small backdrop-blur panel stays a single shadow quad");
}