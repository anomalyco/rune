//! Clearing a window's four rounded corners on the GPU: what stays, and what goes.

use super::CsdCorners;
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};

/// A target of opaque red, its corners faded at `radius` device pixels.
fn cleared(gpu: &Gpu, size: (u32, u32), radius: f32) -> Vec<u8> {
    cleared_with(gpu, size, radius, OFFSCREEN_FORMAT)
}

/// [`cleared`] into a target of `format`.
fn cleared_with(gpu: &Gpu, size: (u32, u32), radius: f32, format: rune_gpu::TextureFormat) -> Vec<u8> {
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let mut pass = CsdCorners::new(&gpu.device, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let _clear = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::RED),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    pass.prepare(&gpu.queue, (size.0, size.1), radius);
    pass.draw(&mut enc, &target.view);
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    target.read(&gpu.device)
}

/// The target's pixel at `(x, y)`, as RGBA.
fn at(pixels: &[u8], width: u32, (x, y): (u32, u32)) -> [u8; 4] {
    let start = ((y * width + x) * 4) as usize;
    pixels[start..start + 4].try_into().expect("four channels")
}

#[test]
fn all_four_corners_clear_and_nothing_else() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (width, height) = (40, 30);
    let radius = 6.;
    let pixels = cleared(&gpu, (width, height), radius);
    assert_eq!(at(&pixels, width, (0, 0))[3], 0, "the top left corner clears");
    assert_eq!(at(&pixels, width, (width - 1, 0))[3], 0, "the top right corner clears");
    assert_eq!(at(&pixels, width, (0, height - 1))[3], 0, "the bottom left corner clears");
    assert_eq!(at(&pixels, width, (width - 1, height - 1))[3], 0, "the bottom right corner clears");
    // Along both top and bottom edges, the arc is gone only past where it meets the window's edge.
    // Pixels a pixel in from the arc's boundary stay fully opaque.
    assert_eq!(at(&pixels, width, (radius as u32, 1))[3], 255, "inside top-left arc stays");
    assert_eq!(at(&pixels, width, (width - 1 - radius as u32, 1))[3], 255, "inside top-right arc stays");
    assert_eq!(at(&pixels, width, (radius as u32, height - 2))[3], 255, "inside bottom-left arc stays");
    assert_eq!(at(&pixels, width, (width - 1 - radius as u32, height - 2))[3], 255, "inside bottom-right arc stays");
    // Between the top and bottom corner squares, both edges and the interior stay untouched.
    assert_eq!(at(&pixels, width, (0, radius as u32))[3], 255, "below top-left arc centre stays");
    assert_eq!(at(&pixels, width, (width - 1, radius as u32))[3], 255, "below top-right arc centre stays");
    assert_eq!(at(&pixels, width, (0, height - 1 - radius as u32))[3], 255, "above bottom-left arc centre stays");
    assert_eq!(at(&pixels, width, (width - 1, height - 1 - radius as u32))[3], 255, "above bottom-right arc centre stays");
    assert_eq!(at(&pixels, width, (width / 2, 0))[3], 255, "top edge midpoint stays");
    assert_eq!(at(&pixels, width, (width / 2, height - 1))[3], 255, "bottom edge midpoint stays");
}

/// The arcs follow the radius: a wider one takes more of the corner.
#[test]
fn a_wider_radius_clears_more_of_the_corner() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (40, 30);
    let narrow = cleared(&gpu, size, 4.);
    let wide = cleared(&gpu, size, 9.);
    // A pixel above the bottom left, on the window's edge: outside a radius-9 arc (9.9 from its
    // centre) but above a radius-4 one's corner square altogether, which only starts four in from
    // the foot.
    for corner in [(0, 4), (0, 25)] {
        assert_eq!(at(&narrow, size.0, corner)[3], 255, "outside the narrow corner's square: {corner:?}");
        assert_eq!(at(&wide, size.0, corner)[3], 0, "outside the wide corner's arc: {corner:?}");
    }
}

/// A square window (maximized, tiled or fullscreen) draws nothing: nothing is prepared for a
/// radius of zero, and the pass draws nothing when nothing was prepared for it. `Host::draw` skips
/// it outright for that radius (`window::tests`).
#[test]
fn a_square_window_draws_nothing() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (40, 30);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let _clear = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::RED), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let mut pass = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    pass.prepare(&gpu.queue, size, 0.);
    assert!(!pass.is_prepared_for(size, 0.), "a square window prepares no pass");
    // And the pass draws nothing when nothing was prepared for it.
    pass.draw(&mut enc, &target.view);
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    let pixels = target.read(&gpu.device);
    for y in 0..size.1 {
        for x in 0..size.0 {
            assert_eq!(at(&pixels, size.0, (x, y))[3], 255, "({x}, {y}) faded with no radius");
        }
    }
}

/// The fade holds in both views the renderer makes: the sRGB one `srgb_blend(false)` draws into and
/// the linear one it makes for `srgb_blend(true)`, which the frame is drawn through in either case.
#[test]
fn both_target_views_fade_the_corners() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (40, 30);
    for format in [OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR] {
        let pixels = cleared_with(&gpu, size, 6., format);
        assert_eq!(at(&pixels, size.0, (0, 0))[3], 0, "{format:?}: the top left corner fades");
        assert_eq!(at(&pixels, size.0, (size.0 - 1, 0))[3], 0, "{format:?}: the top right corner fades");
        assert_eq!(at(&pixels, size.0, (0, size.1 - 1))[3], 0, "{format:?}: the bottom left corner fades");
        assert_eq!(at(&pixels, size.0, (size.0 - 1, size.1 - 1))[3], 0, "{format:?}: the bottom right corner fades");
        assert_eq!(at(&pixels, size.0, (size.0 / 2, size.1 / 2))[3], 255, "{format:?}: interior stays");
        assert_eq!(at(&pixels, size.0, (6, 27))[3], 255, "{format:?}: inside the arc stays");
        // A pixel the arc crosses keeps part of its colour and of its alpha alike: the fade is a
        // multiply in linear light, so the red the target was cleared to scales with the coverage
        // (encoded, on an sRGB view).
        for sample in [(1, 1), (1, 28)] {
            let across = at(&pixels, size.0, sample);
            assert!(across[3] > 0 && across[3] < 255, "{format:?}: {sample:?} arc edge fades ({across:?})");
        }
        let across = at(&pixels, size.0, (1, 28));
        let coverage = across[3] as f32 / 255.;
        let want = if format.is_srgb() { (crate::color::srgb_encode(coverage) * 255.).round() as u8 } else { across[3] };
        assert!(
            across[0].abs_diff(want) <= 2,
            "{format:?}: the faded red is {} where the coverage says {want}",
            across[0],
        );
    }
}
