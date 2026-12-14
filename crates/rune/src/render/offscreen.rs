//! Offscreen render targets (`rune-render`), runtime-to-offscreen submission, and PNG writing.

pub use rune_render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};

impl super::Renderer {
    #[inline(always)]
    pub fn render_runtime_to_offscreen<S: 'static>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) {
        let _ = self.render_runtime_core_to_offscreen(device, queue, target, rt.core_mut(), |_| {});
    }

    /// Arms and draws the single-layer GPU pose fast path into `target` through the reconciled
    /// default UI pass (`StagedPoseOp::ArmAndDraw`).
    #[doc(hidden)]
    pub fn arm_retained_pose_to_offscreen<S: 'static>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        let size = (target.width, target.height);
        let core = rt.core_mut();
        self.upload_images(device, queue, &mut core.images);
        #[cfg(feature = "media")]
        crate::runtime::hooks::prepare_gpu_surfaces(self, device, queue, core, size);
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let (plan, base_stream_rev) = {
            let bridge = core
                .paint
                .present
                .as_deref()
                .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?;
            let frame = bridge
                .latest_frame()
                .ok_or(crate::present::PoseRejectReason::NoArmedLayer)?;
            let (_, plan) = bridge.plan_arm_single_layer(
                &frame,
                [size.0, size.1],
                atlas_epoch,
                binding_epoch,
            )?;
            (plan, bridge.base_stream_rev())
        };
        self.stage_pose_op(
            device,
            super::pose::StagedPoseOp::ArmAndDraw {
                plan,
                base_stream_rev,
            },
        );
        let clear = core.clear_color_for([size.0 as f32, size.1 as f32]);
        let mut encoder = device.create_command_encoder(&Default::default());
        crate::compose::draw_default_ui(
            self,
            device,
            queue,
            &mut encoder,
            &target.view,
            core,
            size,
            clear,
        );
        target.copy(&mut encoder);
        let _ = self.submit(queue, encoder);
        if !self.is_pose_armed() {
            return Err(crate::present::PoseRejectReason::SubmitFailed);
        }
        Ok(plan)
    }

    /// Steps one `PoseOnly` runtime frame, encodes its 16-byte content projection + bounded
    /// scroll-chrome instance writes into `target`, submits, and settles telemetry.
    #[doc(hidden)]
    pub fn step_retained_pose_to_offscreen<S: 'static>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) -> Result<
        (crate::present::PosePlan, crate::present::PoseSubmit),
        crate::present::PoseRejectReason,
    > {
        rt.core().can_pose_only_frame()?;
        let size = (target.width, target.height);
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let plan =
            rt.core_mut()
                .step_retained_pose_only([size.0, size.1], atlas_epoch, binding_epoch)?;
        let clear = rt.core().clear_color_for([size.0 as f32, size.1 as f32]);
        let mut encoder = device.create_command_encoder(&Default::default());
        let Some(submit) =
            self.draw_pose_only_with_stats(device, queue, &mut encoder, &target.view, clear, plan)
        else {
            self.disarm_pose();
            rt.core_mut().retire_and_reconcile_failed_pose(
                plan.encoded_frame_id,
                crate::present::PoseRejectReason::SubmitFailed,
            );
            return Err(crate::present::PoseRejectReason::SubmitFailed);
        };
        target.copy(&mut encoder);
        let _ = self.submit(queue, encoder);
        if let Some(bridge) = rt.core_mut().paint.present.as_deref_mut() {
            bridge.note_pose_submit_succeeded_with_stats(plan.encoded_frame_id, submit);
        }
        Ok((plan, submit))
    }

    #[inline(always)]
    pub fn render_runtime_to_offscreen_with<S: 'static>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
        before_submit: impl FnOnce(&mut wgpu::CommandEncoder),
    ) -> wgpu::SubmissionIndex {
        self.render_runtime_core_to_offscreen(device, queue, target, rt.core_mut(), before_submit)
    }

    fn render_runtime_core_to_offscreen(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &Offscreen,
        rt: &mut crate::runtime::RuntimeCore,
        before_submit: impl FnOnce(&mut wgpu::CommandEncoder),
    ) -> wgpu::SubmissionIndex {
        let size = (target.width, target.height);
        self.upload_images(device, queue, &mut rt.images);
        #[cfg(feature = "media")]
        crate::runtime::hooks::prepare_gpu_surfaces(self, device, queue, rt, size);
        self.set_fade_stops(rt.fade_stops());
        self.set_element_shaders(rt.element_shaders());
        self.set_layer_masks(rt.layer_masks());
        self.set_layer_motion_blurs(rt.layer_motion_blurs());
        self.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        self.set_layer_drop_shadows(rt.layer_drop_shadows());
        self.set_backdrop_filters(rt.backdrop_filters());
        self.set_presence_blur_cohort(rt.presence_blur_cohort());
        self.core.prepare_offscreen_instances(
            device,
            queue,
            &mut rt.text.atlas,
            &rt.instances,
            size,
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        self.draw(&mut encoder, &target.view, rt.clear_color_for([size.0 as f32, size.1 as f32]));
        target.copy(&mut encoder);
        let captures = rt.take_frame_captures();
        let can_copy = target
            .texture()
            .usage()
            .contains(wgpu::TextureUsages::COPY_SRC);
        let capture_batch = crate::frame::capture::encode_gpu_captures(
            device,
            &mut encoder,
            target.texture(),
            can_copy,
            self.format(),
            self.srgb_blend(),
            size,
            rt.env.scale,
            captures,
            &mut |id, res| rt.answer_frame_capture(id, res),
        );
        before_submit(&mut encoder);
        let submission = self.submit(queue, encoder);
        if let Some(batch) = capture_batch {
            for (id, res) in batch.finish_blocking(device) {
                rt.answer_frame_capture(id, res);
            }
        }
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        submission
    }
}

pub fn write_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> std::io::Result<()> {
    #[cfg(feature = "png")]
    {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut w = enc.write_header().map_err(std::io::Error::other)?;
        w.write_image_data(rgba).map_err(std::io::Error::other)?;
        Ok(())
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "png")))]
    {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = rune_transfer::drag_out::encode_png_stored(width, height, rgba).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid PNG dimensions or RGBA buffer",
            )
        })?;
        std::fs::write(path, bytes)
    }
    #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
    {
        let _ = (path, width, height, rgba);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "write_png is unsupported on wasm32 without the `png` feature",
        ))
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use crate::render::{Gpu, Renderer};
    use crate::{Color, Env, Runtime, el};

    fn make_texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-from-texture-test"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    #[test]
    fn from_texture_skips_readback_across_capture_formats_and_runs_before_submit() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let formats = [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Rgb10a2Unorm,
            wgpu::TextureFormat::Rgba16Float,
        ];
        for format in formats {
            let tex = make_texture(
                &gpu.device,
                16,
                12,
                format,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            );
            let target = Offscreen::from_texture(tex);
            assert!(
                !target.has_readback(),
                "{format:?} must not allocate readback"
            );
            assert_eq!(target.format(), format);
            assert_eq!((target.width, target.height), (16, 12));

            let mut renderer = Renderer::new(&gpu.device, format);
            let mut rt = Runtime::new(
                (),
                |_: &(), _| {
                    el().w_full().h_full().fill(Color {
                        r: 1.0,
                        g: 0.25,
                        b: 0.125,
                        a: 1.0,
                    })
                },
                (16.0, 12.0),
                Env::new(true, 1.0),
            );
            rt.set_srgb_blend(renderer.srgb_blend());
            rt.frame(0.0);

            let mut hooked = false;
            let _sub = renderer.render_runtime_to_offscreen_with(
                &gpu.device,
                &gpu.queue,
                &target,
                &mut rt,
                |encoder| {
                    encoder.insert_debug_marker("before-submit-hook");
                    hooked = true;
                },
            );
            assert!(
                hooked,
                "before_submit must run before queue.submit for {format:?}"
            );
            // Reuse the same GPU target across a second frame without readback.
            rt.frame(1.0 / 60.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).unwrap();
            let returned = target.into_texture();
            assert_eq!(returned.format(), format);
        }
    }

    #[test]
    fn from_texture_with_readback_reads_rendered_pixels_including_10bit_and_f16() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;

        // Rgba8Unorm (sRGB-encoded blending by default)
        let tex8 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgba8Unorm, usage);
        let target8 = Offscreen::from_texture(tex8).with_readback(&gpu.device);
        assert!(target8.has_readback());
        let mut r8 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let mut rt8 = Runtime::new(
            (),
            |_: &(), _| {
                el().w_full().h_full().fill(Color {
                    r: 1.0,
                    g: 0.25,
                    b: 0.0,
                    a: 1.0,
                })
            },
            (8.0, 8.0),
            Env::new(true, 1.0),
        );
        rt8.frame(0.0);
        r8.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target8, &mut rt8);
        let px8 = target8.read(&gpu.device);
        assert_eq!(px8.len(), 8 * 8 * 4);
        let want_g = (crate::color::srgb_encode(0.25) * 255.0).round() as i32;
        assert_eq!(px8[0], 255);
        assert!(
            (px8[1] as i32 - want_g).abs() <= 2,
            "got {}, want ~{want_g}",
            px8[1]
        );
        assert_eq!(px8[2], 0);
        assert_eq!(px8[3], 255);

        // Rgb10a2Unorm (linear light blending by default)
        let tex10 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgb10a2Unorm, usage);
        let target10 = Offscreen::from_texture(tex10).with_readback(&gpu.device);
        let mut r10 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgb10a2Unorm);
        assert!(
            !r10.srgb_blend(),
            "Rgb10a2Unorm defaults to linear-light blending"
        );
        let mut rt10 = Runtime::new(
            (),
            |_: &(), _| {
                el().w_full().h_full().fill(Color {
                    r: 1.0,
                    g: 0.0,
                    b: 0.25,
                    a: 1.0,
                })
            },
            (8.0, 8.0),
            Env::new(true, 1.0),
        );
        rt10.set_srgb_blend(false);
        rt10.frame(0.0);
        r10.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target10, &mut rt10);
        let px10 = target10.read(&gpu.device);
        assert_eq!(px10.len(), 8 * 8 * 4);
        let packed = u32::from_le_bytes([px10[0], px10[1], px10[2], px10[3]]);
        assert_eq!(packed & 0x3ff, 1023, "red channel full scale");
        assert_eq!((packed >> 10) & 0x3ff, 0, "green channel zero");
        let b_lin = ((packed >> 20) & 0x3ff) as f32 / 1023.0;
        assert!(
            (b_lin - 0.25).abs() < 0.01,
            "expected linear blue ~0.25, got {b_lin}"
        );
        assert_eq!((packed >> 30) & 0x3, 3, "alpha full scale");

        // Rgba16Float (8 bytes per pixel, linear extended sRGB preserving wide-gamut P3 red)
        let tex16 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgba16Float, usage);
        let target16 = Offscreen::from_texture(tex16).with_readback(&gpu.device);
        let mut r16 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgba16Float);
        assert!(
            !r16.srgb_blend(),
            "Rgba16Float defaults to linear-light blending"
        );
        let p3_red = Color::p3(1.0, 0.0, 0.0);
        let mut rt16 = Runtime::new(
            p3_red,
            |c: &Color, _| el().w_full().h_full().fill(*c),
            (8.0, 8.0),
            Env::new(true, 1.0),
        );
        rt16.set_srgb_blend(false);
        rt16.frame(0.0);
        r16.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target16, &mut rt16);
        let px16 = target16.read(&gpu.device);
        assert_eq!(px16.len(), 8 * 8 * 8);
        let r_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[0], px16[1]]));
        let g_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[2], px16[3]]));
        let a_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[6], px16[7]]));
        assert!(r_f > 1.1, "expected extended-range P3 red > 1.1, got {r_f}");
        assert!(
            g_f < -0.02,
            "expected negative extended-range P3 green, got {g_f}"
        );
        assert!((a_f - 1.0).abs() < 0.01);
    }

    #[test]
    fn from_texture_without_readback_panics_cleanly_on_read() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let tex = make_texture(
            &gpu.device,
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let target = Offscreen::from_texture(tex);
        let err =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| target.read(&gpu.device)));
        assert!(
            err.is_err(),
            "read() must panic when no staging readback buffer is allocated"
        );
    }

    #[test]
    fn from_texture_rejects_missing_render_attachment_usage() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let tex = make_texture(
            &gpu.device,
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_SRC,
        );
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Offscreen::from_texture(tex)
        }));
        assert!(
            err.is_err(),
            "from_texture must reject textures without RENDER_ATTACHMENT"
        );
    }

    #[test]
    fn from_texture_without_copy_src_rejects_frame_capture_without_wgpu_error() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let tex = make_texture(
            &gpu.device,
            16,
            16,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let target = Offscreen::from_texture(tex);
        let mut renderer = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let mut rt = Runtime::new(
            None::<bool>,
            |_: &Option<bool>, _| el().w_full().h_full().fill(Color::WHITE),
            (16.0, 16.0),
            Env::new(true, 1.0),
        );
        rt.update(|_, tx| {
            tx.capture_frame(|s: &mut Option<bool>, res, _| {
                *s = Some(res.is_err());
            });
        });
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state, Some(true));
    }
}
