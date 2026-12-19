use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::{CpuPainter, Scene, Target};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Color, Cx, El, Env, Runtime, el};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const YELLOW: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };

fn wheel_stops() -> [(f32, Color); 5] {
    [(0.0, RED), (0.25, GREEN), (0.5, BLUE), (0.75, YELLOW), (1.0, RED)]
}

fn paint_cpu(rt: &Runtime<f32>, size: (u32, u32)) -> Vec<u8> {
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut painter = CpuPainter::new(1);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, rt.clear_color());
    assert_eq!(scene.needs_gpu(), None, "conic gradient must paint on CpuPainter");
    painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).expect("CpuPainter paints conic");
    buf
}

fn bgra_pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [buf[at + 2], buf[at + 1], buf[at], buf[at + 3]]
}

fn rgba_pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
}

fn render_gpu_srgb(gpu: &Gpu, rt: &mut Runtime<f32>, size: (u32, u32)) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, rt.clear_color());
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn conic_wheel_view(angle: &f32, _: &mut Cx<f32>) -> El {
    el().size(121.0, 121.0)
        .radius(20.0)
        .conic_gradient([0.5, 0.5], *angle, wheel_stops())
}

#[test]
fn conic_gradient_cpu_quadrants_and_rotation() {
    let size = (121u32, 121u32);
    let mut rt = Runtime::new(0.0f32, conic_wheel_view, (121.0, 121.0), Env::new(true, 1.0));
    rt.transparent = true;
    rt.frame(0.0);

    let px0 = paint_cpu(&rt, size);
    // Corner outside the 20pt radius is clipped transparent.
    assert_eq!(bgra_pixel(&px0, 121, 1, 1)[3], 0);
    // Cardinal directions at from_angle = 0: 12 o'clock (0) = red, 3 o'clock (PI/2) = green,
    // 6 o'clock (PI) = blue, 9 o'clock (3*PI/2) = yellow.
    let top = bgra_pixel(&px0, 121, 60, 10);
    let right = bgra_pixel(&px0, 121, 110, 60);
    let bottom = bgra_pixel(&px0, 121, 60, 110);
    let left = bgra_pixel(&px0, 121, 10, 60);
    assert!(top[0] >= 250 && top[1] <= 5 && top[2] <= 5 && top[3] == 255, "12 o'clock: {top:?}");
    assert!(right[0] <= 5 && right[1] >= 250 && right[2] <= 5 && right[3] == 255, "3 o'clock: {right:?}");
    assert!(bottom[0] <= 5 && bottom[1] <= 5 && bottom[2] >= 250 && bottom[3] == 255, "6 o'clock: {bottom:?}");
    assert!(left[0] >= 250 && left[1] >= 250 && left[2] <= 5 && left[3] == 255, "9 o'clock: {left:?}");
    // Centre pixel (q == 0) resolves cleanly without NaN or transparent hole.
    assert_eq!(bgra_pixel(&px0, 121, 60, 60)[3], 255);
    // 1:30 diagonal (t = 0.125) blends red and green.
    let ne = bgra_pixel(&px0, 121, 95, 25);
    assert!(ne[0] > 100 && ne[1] > 100 && ne[2] < 10 && ne[3] == 255, "1:30 blend: {ne:?}");

    // Rotating by +PI/2 shifts every stop 90 degrees clockwise:
    // 3 o'clock = red, 6 o'clock = green, 9 o'clock = blue, 12 o'clock = yellow.
    for rotated in [FRAC_PI_2, TAU + FRAC_PI_2, -3.0 * FRAC_PI_2] {
        rt.update(|a, _| *a = rotated);
        rt.frame(0.016);
        let px = paint_cpu(&rt, size);
        let top = bgra_pixel(&px, 121, 60, 10);
        let right = bgra_pixel(&px, 121, 110, 60);
        let bottom = bgra_pixel(&px, 121, 60, 110);
        let left = bgra_pixel(&px, 121, 10, 60);
        assert!(right[0] >= 250 && right[1] <= 5 && right[2] <= 5, "rot {rotated} @ 3h: {right:?}");
        assert!(bottom[0] <= 5 && bottom[1] >= 250 && bottom[2] <= 5, "rot {rotated} @ 6h: {bottom:?}");
        assert!(left[0] <= 5 && left[1] <= 5 && left[2] >= 250, "rot {rotated} @ 9h: {left:?}");
        assert!(top[0] >= 250 && top[1] >= 250 && top[2] <= 5, "rot {rotated} @ 12h: {top:?}");
    }

    // Rotating by PI puts red at 6 o'clock and blue at 12 o'clock.
    rt.update(|a, _| *a = PI);
    rt.frame(0.032);
    let px_pi = paint_cpu(&rt, size);
    let top_pi = bgra_pixel(&px_pi, 121, 60, 10);
    let bot_pi = bgra_pixel(&px_pi, 121, 60, 110);
    assert!(top_pi[2] >= 250 && top_pi[0] <= 5, "rot PI @ 12h: {top_pi:?}");
    assert!(bot_pi[0] >= 250 && bot_pi[2] <= 5, "rot PI @ 6h: {bot_pi:?}");
}

#[test]
fn conic_gradient_validation_stop_cap_and_direct_angle() {
    fn edge_view(_: &(), _: &mut Cx<()>) -> El {
        let many: Vec<(f32, Color)> = (0..18).map(|i| (i as f32 / 17.0, RED)).collect();
        el().size(100.0, 100.0)
            .child(el().size(20.0, 20.0).conic_gradient([f32::NAN, 0.5], 0.0, wheel_stops()))
            .child(el().size(20.0, 20.0).conic_gradient([0.5, 0.5], f32::INFINITY, wheel_stops()))
            .child(el().size(20.0, 20.0).conic_gradient([0.5, 0.5], 0.0, []))
            .child(el().size(20.0, 20.0).conic_gradient([0.5, 0.5], 0.25, many))
    }
    let mut rt = Runtime::new((), edge_view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let radials: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Radial)).collect();
    assert_eq!(radials.len(), 15, "18 stops capped at 16 stops (15 segments), invalid specs dropped");
    assert!(radials.iter().all(|i| i.uv[2] < 0.0 && (i.uv[3] - 0.25).abs() < 1e-6));

    // Wrapping from_angle past TAU applies directly with no spring animation.
    let mut rot_rt = Runtime::new(6.2f32, conic_wheel_view, (121.0, 121.0), Env::new(true, 1.0));
    rot_rt.frame(0.0);
    rot_rt.update(|a, _| *a = 0.1);
    rot_rt.frame(0.016);
    assert!(!rot_rt.animating, "changing conic from_angle must not start a spring");
    let first = rot_rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Radial)).unwrap();
    assert!((first.uv[3] - 0.1).abs() < 1e-6, "from_angle landed directly: {}", first.uv[3]);
}

#[test]
fn conic_gradient_gpu_matches_cpu_and_rotates() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (121u32, 121u32);
    let mut rt = Runtime::new(0.0f32, conic_wheel_view, (121.0, 121.0), Env::new(true, 1.0));
    rt.transparent = true;
    rt.set_srgb_blend(true);

    for (frame_t, angle) in [(0.0, 0.0f32), (0.016, FRAC_PI_2)] {
        rt.update(|a, _| *a = angle);
        rt.frame(frame_t);
        let cpu = paint_cpu(&rt, size);
        let gpu_px = render_gpu_srgb(&gpu, &mut rt, size);

        // Verify GPU quadrant colors directly.
        let top = rgba_pixel(&gpu_px, 121, 60, 10);
        let right = rgba_pixel(&gpu_px, 121, 110, 60);
        let bottom = rgba_pixel(&gpu_px, 121, 60, 110);
        let left = rgba_pixel(&gpu_px, 121, 10, 60);
        if angle == 0.0 {
            assert!(top[0] >= 250 && top[1] <= 5 && top[2] <= 5, "GPU 0 @ 12h: {top:?}");
            assert!(right[1] >= 250 && right[0] <= 5 && right[2] <= 5, "GPU 0 @ 3h: {right:?}");
            assert!(bottom[2] >= 250 && bottom[0] <= 5 && bottom[1] <= 5, "GPU 0 @ 6h: {bottom:?}");
            assert!(left[0] >= 250 && left[1] >= 250 && left[2] <= 5, "GPU 0 @ 9h: {left:?}");
        } else {
            assert!(right[0] >= 250 && right[1] <= 5 && right[2] <= 5, "GPU PI/2 @ 3h: {right:?}");
            assert!(bottom[1] >= 250 && bottom[0] <= 5 && bottom[2] <= 5, "GPU PI/2 @ 6h: {bottom:?}");
            assert!(left[2] >= 250 && left[0] <= 5 && left[1] <= 5, "GPU PI/2 @ 9h: {left:?}");
            assert!(top[0] >= 250 && top[1] >= 250 && top[2] <= 5, "GPU PI/2 @ 12h: {top:?}");
        }
        assert_eq!(rgba_pixel(&gpu_px, 121, 1, 1)[3], 0, "GPU clips rounded corner");

        // Compare GPU against CpuPainter across interior and corner pixels (allow small atan2 ULP
        // difference near the 0/1 seam only at the exact center pixel).
        let mut mismatches = 0usize;
        for y in 0..size.1 {
            for x in 0..size.0 {
                if x == 60 && y == 60 {
                    continue;
                }
                let c = bgra_pixel(&cpu, size.0, x, y);
                let g = rgba_pixel(&gpu_px, size.0, x, y);
                if (0..4).any(|ch| c[ch].abs_diff(g[ch]) > 2) {
                    mismatches += 1;
                }
            }
        }
        assert_eq!(mismatches, 0, "GPU and CpuPainter differed for angle={angle}");
    }
}