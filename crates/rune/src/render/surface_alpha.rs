//! Re-exports straight-alpha GPU pass and CPU un-premultiply helpers from [`rune_render`].

#[cfg(all(test, target_os = "windows"))]
pub(crate) use rune_render::surface_alpha::WGSL;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use rune_render::surface_alpha::AlphaSurface;
pub(crate) use rune_render::surface_alpha::premul_to_straight_rgba;
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) use rune_render::surface_alpha::straight_alpha;

#[cfg(test)]
mod tests {
    #[test]
    fn gpu_straight_alpha_matches_cpu_reference() {
        use crate::render::{Gpu, OFFSCREEN_FORMAT_LINEAR, Offscreen};
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let alpha = super::AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR, (4, 4));
        let target = Offscreen::with_format(&gpu.device, 4, 4, OFFSCREEN_FORMAT_LINEAR);
        for color in [
            [0.125_f32, 0.25, 0.375, 0.5],
            [0.0; 4],
            [0.4, 0.6, 0.1, 1.0],
        ] {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            {
                let _pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &alpha.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color {
                                r: color[0] as f64,
                                g: color[1] as f64,
                                b: color[2] as f64,
                                a: color[3] as f64,
                            }),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            alpha.draw(&mut enc, &target.view);
            target.copy(&mut enc);
            gpu.queue.submit([enc.finish()]);
            let pixels = target.read(&gpu.device);
            let mut reference = [0_u8; 4];
            for i in 0..3 {
                reference[i] = (crate::color::srgb_encode(color[i]) * 255.0).round() as u8;
            }
            reference[3] = (color[3] * 255.0).round() as u8;
            crate::tooling::straight_alpha(&mut reference);
            for pixel in pixels.as_chunks::<4>().0 {
                assert!(
                    pixel.iter().zip(reference).all(|(a, b)| a.abs_diff(b) <= 1),
                    "GPU {pixel:?}, CPU {reference:?}"
                );
            }
        }
    }
}
