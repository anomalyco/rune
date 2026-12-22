//! Offscreen render targets (`rune-render`), runtime-to-offscreen submission, and PNG writing.

pub use rune_render_core::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};

impl super::Renderer {
    /// Publishes newly confirmed tiled `El::cache` residency into `atlas` immediately after
    /// submitting a frame that encoded dirty tiles, without advertising unsubmitted tiles during
    /// `prepare`.
    #[inline]
    #[doc(hidden)] pub fn sync_confirmed_tiled_residency(&mut self, atlas: &mut crate::text::Atlas) {
        if self.core.has_pending_tile_renders() {
            self.core.sync_resident_caches(&mut atlas.resident_caches);
            self.core.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
        }
    }

    #[inline(always)]
    pub fn render_runtime_to_offscreen<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) {
        let _ = self.render_runtime_core_to_offscreen(device, queue, target, rt.core_mut(), &mut |_| {});
    }

    #[inline(always)]
    pub fn render_runtime_to_offscreen_with<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
        before_submit: impl FnOnce(&mut rune_gpu::CommandEncoder),
    ) -> rune_gpu::SubmissionIndex {
        let mut before_submit = Some(before_submit);
        self.render_runtime_core_to_offscreen(device, queue, target, rt.core_mut(), &mut |enc| {
            if let Some(f) = before_submit.take() {
                f(enc);
            }
        })
    }

    #[inline(never)]
    fn render_runtime_core_to_offscreen(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        rt: &mut crate::runtime::RuntimeCore,
        before_submit: &mut dyn FnMut(&mut rune_gpu::CommandEncoder),
    ) -> rune_gpu::SubmissionIndex {
        let size = (target.width, target.height);
        self.upload_images(device, queue, &mut rt.images);
        #[cfg(feature = "native-surface")]
        super::runtime_hooks::prepare_gpu_surfaces(self, device, queue, rt, size);
        self.set_fade_stops(rt.fade_stops());
        self.set_element_shaders(rt.element_shaders());
        self.set_layer_masks(rt.layer_masks());
        self.set_layer_motion_blurs(rt.layer_motion_blurs());
        self.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        self.set_layer_drop_shadows(rt.layer_drop_shadows());
        self.set_backdrop_filters(rt.backdrop_filters());
        self.set_presence_blur_cohort(rt.presence_blur_cohort());
        self.set_effect_backdrops(rt.effect_backdrops());
        self.set_spatial_nodes(rt.spatial_nodes());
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
        let capture_batch = if !captures.is_empty() {
            let can_copy = target
                .texture()
                .usage()
                .contains(rune_gpu::TextureUsages::COPY_SRC);
            crate::frame::capture::encode_gpu_captures(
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
            )
        } else {
            None
        };
        before_submit(&mut encoder);
        let submission = self.submit(queue, encoder);
        self.sync_confirmed_tiled_residency(&mut rt.text.atlas);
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
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
    {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let opts = rune_codecs::png::EncodeOptions {
            srgb: Some(rune_codecs::png::SrgbIntent::Perceptual),
            ..rune_codecs::png::EncodeOptions::default()
        };
        let bytes = rune_codecs::png::encode_rgba8_with_options(width, height, rgba, &opts)
            .map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)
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
    #[cfg(all(target_arch = "wasm32", any(target_os = "unknown", not(feature = "png"))))]
    {
        let _ = (path, width, height, rgba);
        #[cfg(target_os = "unknown")]
        let message = "write_png is unsupported on browser wasm32";
        #[cfg(not(target_os = "unknown"))]
        let message = "write_png is unsupported on wasm32 without the `png` feature";
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            message,
        ))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl super::Renderer {
    /// Synchronously captures the isolated element subtree named `key` from `rt` on the GPU into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at `rt`'s physical scale.
    ///
    /// Supports all GPU-only features (layer blur, arbitrary rotation, linear blending). Call
    /// [`Runtime::frame`](crate::Runtime::frame) before capturing. For live windowed apps, prefer
    /// [`Tx::capture_subtree`](crate::Tx::capture_subtree) which reads back asynchronously without
    /// blocking the UI thread.
    #[inline(always)]
    pub fn capture_subtree_pixels<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        rt: &mut crate::Runtime<S>,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        self.capture_subtree_core_pixels(device, queue, rt.core_mut(), key)
    }

    #[inline(never)]
    fn capture_subtree_core_pixels(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        core: &mut crate::runtime::RuntimeCore,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        crate::el::used::mark_subtree_capture();
        let capture = core.prepare_subtree_capture_bounded(key, self.max_texture_dim())?;
        self.capture_prepared_subtree_pixels(
            device,
            queue,
            &mut core.images,
            &mut core.text.atlas,
            &capture,
        )
    }
}
