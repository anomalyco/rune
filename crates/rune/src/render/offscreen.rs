//! Offscreen render targets with CPU readback and PNG writing.

/// An offscreen render target with optional CPU readback.
///
/// Targets created with [`Offscreen::new`] or [`Offscreen::with_format`] own a GPU texture and a
/// matching staging readback buffer. Targets created with [`Offscreen::from_texture`] wrap a
/// caller-supplied GPU texture (for example an `IOSurface` / `CVPixelBuffer`-backed texture from
/// `rune::render::metal::texture_from_raw`) without allocating a staging buffer or encoding a
/// readback copy unless opted in via [`Offscreen::with_readback`].
pub struct Offscreen {
    texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    readback: Option<rune_staging::Readback>,
    pub width: u32,
    pub height: u32,
}

/// Default offscreen target format (`Rgba8Unorm`), matching Rune's default sRGB-encoded blending
/// on `App` windows, standalone [`Runtime`](crate::Runtime), [`Renderer`](super::Renderer), and
/// [`SurfaceRenderer`](crate::native_surface::SurfaceRenderer).
///
/// Use [`OFFSCREEN_FORMAT_LINEAR`] when opting into linear-light blending (`set_srgb_blend(false)`).
///
/// ```
/// use rune::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};
///
/// assert_eq!(OFFSCREEN_FORMAT, wgpu::TextureFormat::Rgba8Unorm);
/// assert_eq!(OFFSCREEN_FORMAT_LINEAR, wgpu::TextureFormat::Rgba8UnormSrgb);
/// ```
pub const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Linear-light offscreen target format (`Rgba8UnormSrgb`), where the GPU encodes linear
/// premultiplied fragments to sRGB on write.
///
/// Pair with [`Offscreen::with_format`], `Renderer::new(device, OFFSCREEN_FORMAT_LINEAR)`, and
/// `rt.set_srgb_blend(false)` when you explicitly want linear-light blending off screen.
///
/// ```no_run
/// use rune::render::{Gpu, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
/// use rune::{Color, Env, Runtime, el};
///
/// let gpu = Gpu::headless();
/// let mut rt = Runtime::new((), |_: &(), _| el().w_full().h_full().fill(Color::WHITE), (64.0, 64.0), Env::new(true, 1.0));
/// rt.set_srgb_blend(false);
/// let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
/// let target = Offscreen::with_format(&gpu.device, 64, 64, OFFSCREEN_FORMAT_LINEAR);
/// rt.frame(0.0);
/// renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
/// let _rgba = target.read(&gpu.device);
/// ```
pub const OFFSCREEN_FORMAT_LINEAR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

impl Offscreen {
    /// Creates an offscreen target in [`OFFSCREEN_FORMAT`] (`Rgba8Unorm`) for sRGB-encoded blending.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Offscreen {
        Self::with_format(device, width, height, OFFSCREEN_FORMAT)
    }

    /// Creates an offscreen target in `format` (for example [`OFFSCREEN_FORMAT_LINEAR`] for
    /// linear-light blending, or `wgpu::TextureFormat::Bgra8Unorm`).
    pub fn with_format(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat) -> Offscreen {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bytes_per_pixel = format.block_copy_size(None).unwrap_or(4);
        let readback = rune_staging::Readback::new(device, "readback", width, height, bytes_per_pixel);
        Offscreen { texture, view, readback: Some(readback), width, height }
    }

    /// Wraps a caller-supplied 2D [`wgpu::Texture`] as a GPU-resident offscreen target without
    /// allocating a CPU staging buffer or performing a readback copy.
    ///
    /// Pair with [`Renderer::render_runtime_to_offscreen`](super::Renderer::render_runtime_to_offscreen)
    /// or [`Renderer::render_runtime_to_offscreen_with`](super::Renderer::render_runtime_to_offscreen_with)
    /// to render directly into `Rgba8Unorm`, `Rgba8UnormSrgb`, `Bgra8Unorm`, `Bgra8UnormSrgb`,
    /// `Rgb10a2Unorm`, or `Rgba16Float` textures (including Apple `IOSurface` / `CVPixelBuffer`
    /// textures wrapped via `rune::render::metal::texture_from_raw`). Call [`Self::with_readback`]
    /// if CPU readback is also needed.
    ///
    /// # Panics
    ///
    /// Panics if `texture` is not a non-empty 2D texture with
    /// [`wgpu::TextureUsages::RENDER_ATTACHMENT`].
    pub fn from_texture(texture: wgpu::Texture) -> Offscreen {
        assert_eq!(
            texture.dimension(),
            wgpu::TextureDimension::D2,
            "Offscreen::from_texture requires a 2D texture, got {:?}",
            texture.dimension(),
        );
        let size = texture.size();
        assert!(
            size.width > 0 && size.height > 0,
            "Offscreen::from_texture requires non-zero dimensions, got {}x{}",
            size.width,
            size.height,
        );
        assert!(
            texture.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT),
            "Offscreen::from_texture requires TextureUsages::RENDER_ATTACHMENT (got {:?})",
            texture.usage(),
        );
        let view = texture.create_view(&Default::default());
        Offscreen { texture, view, readback: None, width: size.width, height: size.height }
    }

    /// Allocates a CPU staging readback buffer for this target if it does not already have one
    /// (for example after [`Offscreen::from_texture`]).
    ///
    /// # Panics
    ///
    /// Panics if the underlying texture lacks [`wgpu::TextureUsages::COPY_SRC`].
    pub fn with_readback(mut self, device: &wgpu::Device) -> Offscreen {
        if self.readback.is_none() {
            assert!(
                self.texture.usage().contains(wgpu::TextureUsages::COPY_SRC),
                "Offscreen::with_readback requires TextureUsages::COPY_SRC (got {:?})",
                self.texture.usage(),
            );
            let bytes_per_pixel = self.texture.format().block_copy_size(None).unwrap_or(4);
            self.readback = Some(rune_staging::Readback::new(
                device,
                "readback",
                self.width,
                self.height,
                bytes_per_pixel,
            ));
        }
        self
    }

    /// Returns `true` if this target owns a CPU staging readback buffer.
    #[inline]
    pub fn has_readback(&self) -> bool {
        self.readback.is_some()
    }

    /// Texture format this offscreen target was created with.
    ///
    /// ```no_run
    /// use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen};
    ///
    /// let gpu = Gpu::headless();
    /// let target = Offscreen::new(&gpu.device, 64, 64);
    /// assert_eq!(target.format(), OFFSCREEN_FORMAT);
    /// ```
    pub fn format(&self) -> wgpu::TextureFormat {
        self.texture.format()
    }

    /// Encodes a copy from this target's texture into its CPU staging readback buffer when one is
    /// allocated. No-op for [`Offscreen::from_texture`] targets without [`Self::with_readback`].
    pub fn copy(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Some(readback) = &self.readback {
            readback.copy_from(encoder, &self.texture);
        }
    }

    /// Returns a reference to the underlying offscreen [`wgpu::Texture`].
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Consumes this offscreen target and returns ownership of the underlying [`wgpu::Texture`].
    pub fn into_texture(self) -> wgpu::Texture {
        self.texture
    }

    /// Tightly packed pixel bytes (`width * height * bytes_per_pixel`, sRGB RGBA8 for
    /// [`OFFSCREEN_FORMAT`]) after `copy` was submitted.
    ///
    /// # Panics
    ///
    /// Panics if this target was created via [`Offscreen::from_texture`] without calling
    /// [`Self::with_readback`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read(&self, device: &wgpu::Device) -> Vec<u8> {
        let readback = self
            .readback
            .as_ref()
            .expect("Offscreen created via Offscreen::from_texture has no CPU readback buffer; call with_readback(device) first");
        // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
        // then) would abort the process. A failed map shows as `take_mapped`'s panic.
        readback.buffer().slice(..).map_async(wgpu::MapMode::Read, |_| {});
        rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()).expect("poll");
        readback.take_mapped()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn read(&self, _: &wgpu::Device) -> Vec<u8> {
        panic!("blocking GPU readback is unsupported on web")
    }
}

impl super::Renderer {
    /// Uploads `rt`'s images, native surfaces, glyph atlas, fade stops and instances, renders the
    /// frame into `target`, copies it into `target`'s readback buffer, and submits the command
    /// buffer on `queue`.
    ///
    /// Call [`Runtime::frame`](crate::Runtime::frame) before rendering and follow with
    /// [`Offscreen::read`] to read back tightly packed RGBA8 pixels. Create `self` and `target`
    /// with the same texture format: [`OFFSCREEN_FORMAT`] (`Rgba8Unorm`) for Rune's default
    /// sRGB-encoded blending (matching `App` windows), or [`OFFSCREEN_FORMAT_LINEAR`]
    /// (`Rgba8UnormSrgb`) together with `rt.set_srgb_blend(false)` and
    /// `renderer.set_srgb_blend(false)` for linear-light blending.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
    /// use rune::{Color, Cx, El, Env, Runtime, el};
    ///
    /// fn view(_: &(), _: &mut Cx<()>) -> El {
    ///     el().w_full().h_full().fill(Color::WHITE)
    /// }
    ///
    /// let gpu = Gpu::headless();
    /// let (w, h) = (128, 64);
    /// let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    /// let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    /// let target = Offscreen::new(&gpu.device, w, h);
    ///
    /// rt.frame(0.0);
    /// renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    /// let rgba = target.read(&gpu.device);
    /// assert_eq!(rgba.len(), (w * h * 4) as usize);
    /// ```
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

    /// Like [`Self::render_runtime_to_offscreen`], invoking `before_submit` with the recorded
    /// [`wgpu::CommandEncoder`] right before submitting to `queue` (for example to encode
    /// `rune::render::metal::signal_event_on_finish` onto a caller-supplied GPU texture) and
    /// returning the resulting [`wgpu::SubmissionIndex`].
    ///
    /// When `target` was created with [`Offscreen::from_texture`] without
    /// [`Offscreen::with_readback`], no staging buffer copy is recorded.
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
        self.prepare_surfaces(device, queue, &rt.surfaces, size);
        self.set_fade_stops(rt.fade_stops());
        self.set_element_shaders(rt.element_shaders());
        self.set_layer_masks(rt.layer_masks());
        self.set_layer_motion_blurs(rt.layer_motion_blurs());
        self.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        let byte_source = self.srgb_blend && matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        self.uploads.invalidate_ui_baseline();
        let prev_sync = self.layers.sync_element_shaders;
        self.layers.sync_element_shaders = true;
        self.prepare_with_precision(device, queue, &mut rt.text.atlas, &rt.instances, size, byte_source);
        self.layers.sync_element_shaders = prev_sync;
        let mut encoder = device.create_command_encoder(&Default::default());
        self.draw(&mut encoder, &target.view, rt.clear_color());
        target.copy(&mut encoder);
        let captures = rt.take_frame_captures();
        let can_copy = target.texture().usage().contains(wgpu::TextureUsages::COPY_SRC);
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

pub fn write_png(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    #[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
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
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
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
        let Some(gpu) = Gpu::test_headless() else { return };
        let formats = [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Rgb10a2Unorm,
            wgpu::TextureFormat::Rgba16Float,
        ];
        for format in formats {
            let tex = make_texture(&gpu.device, 16, 12, format, wgpu::TextureUsages::RENDER_ATTACHMENT);
            let target = Offscreen::from_texture(tex);
            assert!(!target.has_readback(), "{format:?} must not allocate readback");
            assert_eq!(target.format(), format);
            assert_eq!((target.width, target.height), (16, 12));

            let mut renderer = Renderer::new(&gpu.device, format);
            let mut rt = Runtime::new(
                (),
                |_: &(), _| el().w_full().h_full().fill(Color { r: 1.0, g: 0.25, b: 0.125, a: 1.0 }),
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
            assert!(hooked, "before_submit must run before queue.submit for {format:?}");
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
        let Some(gpu) = Gpu::test_headless() else { return };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;

        // Rgba8Unorm (sRGB-encoded blending by default)
        let tex8 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgba8Unorm, usage);
        let target8 = Offscreen::from_texture(tex8).with_readback(&gpu.device);
        assert!(target8.has_readback());
        let mut r8 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let mut rt8 = Runtime::new(
            (),
            |_: &(), _| el().w_full().h_full().fill(Color { r: 1.0, g: 0.25, b: 0.0, a: 1.0 }),
            (8.0, 8.0),
            Env::new(true, 1.0),
        );
        rt8.frame(0.0);
        r8.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target8, &mut rt8);
        let px8 = target8.read(&gpu.device);
        assert_eq!(px8.len(), 8 * 8 * 4);
        let want_g = (crate::color::srgb_encode(0.25) * 255.0).round() as i32;
        assert_eq!(px8[0], 255);
        assert!((px8[1] as i32 - want_g).abs() <= 2, "got {}, want ~{want_g}", px8[1]);
        assert_eq!(px8[2], 0);
        assert_eq!(px8[3], 255);

        // Rgb10a2Unorm (linear light blending by default)
        let tex10 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgb10a2Unorm, usage);
        let target10 = Offscreen::from_texture(tex10).with_readback(&gpu.device);
        let mut r10 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgb10a2Unorm);
        assert!(!r10.srgb_blend(), "Rgb10a2Unorm defaults to linear-light blending");
        let mut rt10 = Runtime::new(
            (),
            |_: &(), _| el().w_full().h_full().fill(Color { r: 1.0, g: 0.0, b: 0.25, a: 1.0 }),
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
        assert!((b_lin - 0.25).abs() < 0.01, "expected linear blue ~0.25, got {b_lin}");
        assert_eq!((packed >> 30) & 0x3, 3, "alpha full scale");

        // Rgba16Float (8 bytes per pixel, linear extended sRGB preserving wide-gamut P3 red)
        let tex16 = make_texture(&gpu.device, 8, 8, wgpu::TextureFormat::Rgba16Float, usage);
        let target16 = Offscreen::from_texture(tex16).with_readback(&gpu.device);
        let mut r16 = Renderer::new(&gpu.device, wgpu::TextureFormat::Rgba16Float);
        assert!(!r16.srgb_blend(), "Rgba16Float defaults to linear-light blending");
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
        assert!(g_f < -0.02, "expected negative extended-range P3 green, got {g_f}");
        assert!((a_f - 1.0).abs() < 0.01);
    }

    #[test]
    fn from_texture_without_readback_panics_cleanly_on_read() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let tex = make_texture(
            &gpu.device,
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let target = Offscreen::from_texture(tex);
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| target.read(&gpu.device)));
        assert!(err.is_err(), "read() must panic when no staging readback buffer is allocated");
    }

    #[test]
    fn from_texture_rejects_missing_render_attachment_usage() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let tex = make_texture(
            &gpu.device,
            4,
            4,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_SRC,
        );
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Offscreen::from_texture(tex)));
        assert!(err.is_err(), "from_texture must reject textures without RENDER_ATTACHMENT");
    }

    #[test]
    fn from_texture_without_copy_src_rejects_frame_capture_without_wgpu_error() {
        let Some(gpu) = Gpu::test_headless() else { return };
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
