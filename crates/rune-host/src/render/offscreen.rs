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

    /// Arms and draws the single-layer GPU pose fast path into `target` through the reconciled
    /// default UI pass (`StagedPoseOp::ArmAndDraw`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn arm_retained_pose_to_offscreen<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        self.arm_retained_pose_core_to_offscreen(device, queue, target, rt.core_mut())
    }

    #[inline(never)]
    fn arm_retained_pose_core_to_offscreen(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        core: &mut crate::runtime::RuntimeCore,
    ) -> Result<crate::present::PosePlan, crate::present::PoseRejectReason> {
        let size = (target.width, target.height);
        self.upload_images(device, queue, &mut core.images);
        #[cfg(feature = "native-surface")]
        super::runtime_hooks::prepare_gpu_surfaces(self, device, queue, core, size);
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
        self.stage_pose_op_if_latched(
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
        self.sync_confirmed_tiled_residency(&mut core.text.atlas);
        if !self.is_pose_armed() {
            return Err(crate::present::PoseRejectReason::SubmitFailed);
        }
        Ok(plan)
    }

    /// Steps one `PoseOnly` runtime frame, encodes its 16-byte content projection + bounded
    /// scroll-chrome instance writes into `target`, submits, and settles telemetry.
    #[inline(always)]
    #[doc(hidden)]
    pub fn step_retained_pose_to_offscreen<S: 'static>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        rt: &mut crate::Runtime<S>,
    ) -> Result<
        (crate::present::PosePlan, crate::present::PoseSubmit),
        crate::present::PoseRejectReason,
    > {
        self.step_retained_pose_core_to_offscreen(device, queue, target, rt.core_mut())
    }

    #[inline(never)]
    fn step_retained_pose_core_to_offscreen(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        core: &mut crate::runtime::RuntimeCore,
    ) -> Result<
        (crate::present::PosePlan, crate::present::PoseSubmit),
        crate::present::PoseRejectReason,
    > {
        core.can_pose_only_frame()?;
        let size = (target.width, target.height);
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let plan = core.step_retained_pose_only([size.0, size.1], atlas_epoch, binding_epoch)?;
        let clear = core.clear_color_for([size.0 as f32, size.1 as f32]);
        let mut encoder = device.create_command_encoder(&Default::default());
        let Some(submit) =
            self.draw_pose_only_with_stats(device, queue, &mut encoder, &target.view, clear, plan)
        else {
            self.disarm_pose();
            core.retire_and_reconcile_failed_pose(
                plan.encoded_frame_id,
                crate::present::PoseRejectReason::SubmitFailed,
            );
            for id in core.take_after_presented() {
                core.answer_after_presented(id, crate::PresentedOutcome::Discarded);
            }
            return Err(crate::present::PoseRejectReason::SubmitFailed);
        };
        target.copy(&mut encoder);
        let _ = self.submit(queue, encoder);
        if let Some(bridge) = core.paint.present.as_deref_mut() {
            bridge.note_pose_submit_succeeded_with_stats(plan.encoded_frame_id, submit);
        }
        for id in core.take_after_presented() {
            core.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        Ok((plan, submit))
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
    #[cfg(feature = "png")]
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
    #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
    {
        let _ = (path, width, height, rgba);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "write_png is unsupported on wasm32 without the `png` feature",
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
