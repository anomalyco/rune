//! Headless loop adapters for [`GpuSinkDriver`] plus re-exports of the shared GPU sink driver in
//! [`crate::app::headless_stepper::gpu_sink`].

use crate::render::Offscreen;
use crate::tooling::{CaptureEncode, GpuFrameRequest};

#[doc(hidden)] pub use crate::app::headless_stepper::gpu_sink::{
    AcquiredGpuFrame, GpuSinkDriver, make_headless_target_with_binding, make_initial_target,
    resolve_capture_plan, resolve_driver_plan,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use crate::app::headless_stepper::gpu_sink::{
    make_headless_target, resolve_capture_format,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use crate::app::headless_stepper::gpu_sink::{
    CapturePlan, is_hdr_encode_format, is_supported_format, validate_format,
    validate_format_and_encode,
};

impl super::frame::HeadlessGpu {
    #[inline]
    #[doc(hidden)] pub fn new_target(&self, args: &crate::tooling::Args, width: u32, height: u32) -> Offscreen {
        let wants_snap = args.snap.is_some();
        let shutter_active = args.shutter.is_some_and(super::shutter::Shutter::is_active);
        let implicit_early_snap = wants_snap
            && args.until_idle.is_some()
            && args.at.is_none()
            && args.at_mark.is_none();
        let hdr_encode = self.gpu_sink.as_ref().is_some_and(|d| d.encode().is_hdr());
        let copy_dst = (implicit_early_snap && !hdr_encode) || (shutter_active && hdr_encode);
        make_headless_target_with_binding(
            &self.gpu.device,
            width,
            height,
            self.target_format,
            copy_dst,
            shutter_active || implicit_early_snap,
            hdr_encode,
        )
    }
}

impl super::frame::HeadlessLoop<'_> {
    #[inline]
    #[doc(hidden)] pub fn has_gpu_sink(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.gpu_sink.is_some())
    }

    #[inline]
    #[doc(hidden)] pub fn requested_gpu_format(&self) -> Option<rune_gpu::TextureFormat> {
        self.gpu.as_ref().and_then(|g| g.gpu_sink.as_ref()).and_then(GpuSinkDriver::requested_format)
    }

    #[inline]
    #[doc(hidden)] pub fn gpu_encode(&self) -> CaptureEncode {
        self.gpu.as_ref().and_then(|g| g.gpu_sink.as_ref()).map_or(CaptureEncode::Native, GpuSinkDriver::encode)
    }

    #[inline]
    #[doc(hidden)] pub fn has_hdr_gpu_encode(&self) -> bool {
        self.gpu_encode().is_hdr()
    }

    #[inline]
    #[doc(hidden)] pub fn sink_gpu_format(&self) -> rune_gpu::TextureFormat {
        let srgb_blend = self.gpu.as_ref().is_none_or(|g| g.renderer.srgb_blend());
        resolve_capture_plan(self.requested_gpu_format(), self.gpu_encode(), srgb_blend).sink_format
    }

    #[doc(hidden)] pub fn acquire_gpu_frame_for_shutter(
        &mut self,
        k: usize,
        time_s: f64,
    ) -> Option<AcquiredGpuFrame> {
        let in_range = k >= self.start_frame && k < self.start_frame.saturating_add(self.frames);
        if !in_range || self.error.is_some() || !self.has_gpu_sink() {
            return None;
        }
        let hdr_encode = self.has_hdr_gpu_encode();
        let encode = self.gpu_encode();
        let format = self.sink_gpu_format();
        let srgb_blend = self.gpu.as_ref().is_none_or(|g| g.renderer.srgb_blend());
        let required_usage = if hdr_encode {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST
        };
        let request = GpuFrameRequest {
            width: self.wp,
            height: self.hp,
            scale: self.scale,
            index: k - self.start_frame,
            time_s,
            format,
            color: encode.color_info(format, srgb_blend),
            required_usage,
        };
        let acquired = {
            let g = self.gpu.as_mut()?;
            let driver = g.gpu_sink.as_mut()?;
            driver.acquire(&g.gpu.device, request)
        };
        match acquired {
            Ok(frame) => Some(frame),
            Err(err) => {
                self.error.get_or_insert(err);
                None
            }
        }
    }

    #[doc(hidden)] pub fn acquire_gpu_frame(
        &mut self,
        k: usize,
        time_s: f64,
        want_pixels: bool,
    ) -> (Option<AcquiredGpuFrame>, bool) {
        let in_range = k >= self.start_frame && k < self.start_frame.saturating_add(self.frames);
        let hdr_encode = self.has_hdr_gpu_encode();
        let copy_for_implicit_snap = in_range
            && !hdr_encode
            && self.has_gpu_sink()
            && self.args.snap.is_some()
            && self.args.until_idle.is_some()
            && k < self.snap_frame
            && self.args.at.is_none()
            && self.args.at_mark.is_none();
        if !in_range || self.error.is_some() || !self.has_gpu_sink() {
            return (None, copy_for_implicit_snap);
        }
        let mut required_usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
        if !hdr_encode && (want_pixels || copy_for_implicit_snap) {
            required_usage |= rune_gpu::TextureUsages::COPY_SRC;
        }
        let encode = self.gpu_encode();
        let format = self.sink_gpu_format();
        let srgb_blend = self.gpu.as_ref().is_none_or(|g| g.renderer.srgb_blend());
        let request = GpuFrameRequest {
            width: self.wp,
            height: self.hp,
            scale: self.scale,
            index: k - self.start_frame,
            time_s,
            format,
            color: encode.color_info(format, srgb_blend),
            required_usage,
        };
        let acquired = {
            let Some(g) = self.gpu.as_mut() else { return (None, copy_for_implicit_snap) };
            let Some(driver) = g.gpu_sink.as_mut() else { return (None, copy_for_implicit_snap) };
            driver.acquire(&g.gpu.device, request)
        };
        let frame = match acquired {
            Ok(frame) => Some(frame),
            Err(err) => {
                self.error.get_or_insert(err);
                None
            }
        };
        (frame, copy_for_implicit_snap)
    }

    #[doc(hidden)] pub fn reblend_offscreen(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        if self.gpu.is_none() {
            return;
        }
        let plan = resolve_capture_plan(self.requested_gpu_format(), self.gpu_encode(), rt.srgb_blend());
        let (new_format, new_srgb) = (plan.render_format, plan.srgb_blend);
        rt.set_srgb_blend(new_srgb);
        let (args, wp, hp) = (self.args, self.wp, self.hp);
        let mut sink_err = None;
        if let Some(g) = self.gpu.as_mut() {
            if g.target_format == new_format && g.renderer.srgb_blend() == new_srgb {
                return;
            }
            if let Some(driver) = g.gpu_sink.as_mut()
                && let Err(err) = driver.finish_in_flight(&g.gpu.device)
            {
                sink_err = Some(err);
            }
            g.target_format = new_format;
            crate::window::rebuild_renderer_core(&g.gpu.device, &mut g.renderer, g.target_format, rt);
            g.renderer.set_srgb_blend(new_srgb);
            g.target = g.new_target(args, wp, hp);
            if g.alpha.is_some() {
                g.alpha = Some(crate::render::surface_alpha::AlphaSurface::new(&g.gpu.device, g.target_format, (wp, hp)));
            }
            if let Some((ov, ui)) = g.overlay.as_mut() {
                ov.set_srgb_blend(new_srgb);
                ui.set_format(&g.gpu.device, g.target_format);
            }
        }
        if let Some(err) = sink_err {
            self.error.get_or_insert(err);
        }
    }

    #[doc(hidden)] pub fn run_gpu_before_submit(
        &mut self,
        encoder: &mut rune_gpu::CommandEncoder,
        gpu_frame: Option<&AcquiredGpuFrame>,
    ) {
        let mut sink_err = None;
        if self.error.is_none()
            && let Some(gf) = gpu_frame
            && let Some(g) = self.gpu.as_mut()
            && let Some(driver) = g.gpu_sink.as_mut()
        {
            driver.encode_hdr_frame(&g.gpu.device, &g.gpu.queue, encoder, &g.target.view, gf);
            if let Err(err) = driver.before_submit(encoder, &gf.request) {
                sink_err = Some(err);
            }
        }
        if let Some(err) = sink_err {
            self.error.get_or_insert(err);
        }
    }

    #[doc(hidden)] pub fn finish_gpu_submit(
        &mut self,
        gpu_frame: Option<AcquiredGpuFrame>,
        shot: crate::tooling::Shot,
    ) {
        if let Some(frame) = gpu_frame {
            if !shot.dump && !shot.video && !shot.sink {
                self.gpu_only_frames += 1;
            }
            if let Some(g) = self.gpu.as_mut()
                && let Some(driver) = g.gpu_sink.as_mut()
            {
                driver.submitted(&g.gpu.queue, frame);
            }
        }
    }

    #[doc(hidden)] pub fn poll_gpu_sink(&mut self) {
        let mut sink_err = None;
        if self.error.is_none()
            && let Some(g) = self.gpu.as_mut()
            && let Some(driver) = g.gpu_sink.as_mut()
            && let Err(err) = driver.try_ready(&g.gpu.device)
        {
            sink_err = Some(err);
        }
        if let Some(err) = sink_err {
            self.error.get_or_insert(err);
        }
    }
}
