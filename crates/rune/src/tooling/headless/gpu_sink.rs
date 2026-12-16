//! Pull-based GPU-resident capture driver for headless runs ([`crate::tooling::GpuFrameSink`]).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
use crate::tooling::{CaptureEncode, CapturedGpuFrame, GpuFrameRequest, GpuFrameSink};

use super::hdr_encode::HdrEncodePass;

/// Formats accepted by [`GpuFrameSink::format`].
pub(super) const fn is_supported_format(format: rune_gpu::TextureFormat) -> bool {
    matches!(
        format,
        rune_gpu::TextureFormat::Rgba8Unorm
            | rune_gpu::TextureFormat::Rgba8UnormSrgb
            | rune_gpu::TextureFormat::Bgra8Unorm
            | rune_gpu::TextureFormat::Bgra8UnormSrgb
            | rune_gpu::TextureFormat::Rgb10a2Unorm
            | rune_gpu::TextureFormat::Rgba16Float
    )
}

/// Formats accepted as targets for BT.2020 PQ / HLG [`CaptureEncode`] passes.
pub(super) const fn is_hdr_encode_format(format: rune_gpu::TextureFormat) -> bool {
    matches!(format, rune_gpu::TextureFormat::Rgb10a2Unorm | rune_gpu::TextureFormat::Rgba16Float)
}

/// Validates an explicit [`GpuFrameSink::format`] declaration.
pub(super) fn validate_format(format: rune_gpu::TextureFormat) -> Result<(), String> {
    if is_supported_format(format) {
        Ok(())
    } else {
        Err(format!(
            "unsupported GpuFrameSink texture format {format:?}; expected Rgba8Unorm, \
             Rgba8UnormSrgb, Bgra8Unorm, Bgra8UnormSrgb, Rgb10a2Unorm, or Rgba16Float"
        ))
    }
}

/// Validates the combination of [`GpuFrameSink::format`] and [`GpuFrameSink::encode`].
pub(super) fn validate_format_and_encode(
    requested: Option<rune_gpu::TextureFormat>,
    encode: CaptureEncode,
) -> Result<(), String> {
    if encode.is_hdr() {
        if let Some(format) = requested
            && !is_hdr_encode_format(format)
        {
            return Err(format!(
                "unsupported GpuFrameSink texture format {format:?} for {encode:?}; \
                 expected Rgb10a2Unorm or Rgba16Float"
            ));
        }
        Ok(())
    } else if let Some(format) = requested {
        validate_format(format)
    } else {
        Ok(())
    }
}

/// Resolves the headless `(target_format, srgb_blend)` pair for an optional explicit GPU sink
/// format and the runtime's `srgb_blend` setting.
///
/// - `None` preserves Rune's default 8-bit headless formats (`OFFSCREEN_FORMAT` /
///   `OFFSCREEN_FORMAT_LINEAR`).
/// - `Rgb10a2Unorm`, `Rgba16Float`, `Rgba8UnormSrgb`, and `Bgra8UnormSrgb` always blend in linear
///   light (`srgb_blend == false`).
/// - `Rgba8Unorm` and `Bgra8Unorm` blend in sRGB space (`srgb_blend == true`).
pub(super) const fn resolve_capture_format(
    requested: Option<rune_gpu::TextureFormat>,
    rt_srgb_blend: bool,
) -> (rune_gpu::TextureFormat, bool) {
    match requested {
        None => (
            if rt_srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR },
            rt_srgb_blend,
        ),
        Some(format) => (
            format,
            matches!(format, rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Bgra8Unorm),
        ),
    }
}

/// Resolved render and sink formats for headless capture with an optional [`CaptureEncode`] pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CapturePlan {
    /// Format `Renderer`, `Offscreen`, `AlphaSurface`, and companion `Readback` render into.
    pub(super) render_format: rune_gpu::TextureFormat,
    /// Format expected on textures lent by [`GpuFrameSink::acquire`].
    pub(super) sink_format: rune_gpu::TextureFormat,
    /// Whether `Renderer` blends in sRGB space (`false` for linear / wide-color / HDR).
    pub(super) srgb_blend: bool,
    /// Whether the BT.2020 PQ/HLG encode pass converts `render_format` (`Rgba16Float`) into
    /// `sink_format`.
    pub(super) needs_hdr_pass: bool,
}

/// Resolves the render target format, sink texture format, blend space, and whether the HDR
/// encode pass is active.
pub(super) const fn resolve_capture_plan(
    requested: Option<rune_gpu::TextureFormat>,
    encode: CaptureEncode,
    rt_srgb_blend: bool,
) -> CapturePlan {
    if encode.is_hdr() {
        let sink_format = match requested {
            Some(fmt) => fmt,
            None => rune_gpu::TextureFormat::Rgb10a2Unorm,
        };
        CapturePlan {
            render_format: rune_gpu::TextureFormat::Rgba16Float,
            sink_format,
            srgb_blend: false,
            needs_hdr_pass: true,
        }
    } else {
        let (format, srgb_blend) = resolve_capture_format(requested, rt_srgb_blend);
        CapturePlan {
            render_format: format,
            sink_format: format,
            srgb_blend,
            needs_hdr_pass: false,
        }
    }
}

/// Resolves the [`CapturePlan`] for an optional initialized [`GpuSinkDriver`].
pub(super) fn resolve_driver_plan(driver: Option<&GpuSinkDriver>, rt_srgb_blend: bool) -> CapturePlan {
    let requested = driver.and_then(GpuSinkDriver::requested_format);
    let encode = driver.map_or(CaptureEncode::Native, GpuSinkDriver::encode);
    resolve_capture_plan(requested, encode, rt_srgb_blend)
}

/// Allocates the initial headless offscreen target for `plan` and CLI `args`.
pub(super) fn make_initial_target(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    plan: CapturePlan,
    args: &crate::tooling::Args,
) -> Offscreen {
    let wants_snap = args.snap.is_some();
    let shutter_active = args.shutter.is_some_and(super::shutter::Shutter::is_active);
    let copy_dst = (wants_snap
        && !plan.needs_hdr_pass
        && args.until_idle.is_some()
        && args.at.is_none()
        && args.at_mark.is_none())
        || (shutter_active && plan.needs_hdr_pass);
    make_headless_target_with_binding(
        device,
        width,
        height,
        plan.render_format,
        copy_dst,
        wants_snap || shutter_active,
        plan.needs_hdr_pass,
    )
}

/// Verifies a texture lent by [`GpuFrameSink::acquire`] matches `request`.
pub(super) fn validate_texture(
    texture: &rune_gpu::Texture,
    request: &GpuFrameRequest,
) -> Result<(), String> {
    if texture.dimension() != rune_gpu::TextureDimension::D2 {
        return Err(texture_dimension_err(texture, request));
    }
    let size = texture.size();
    if (size.width, size.height) != (request.width, request.height) {
        return Err(texture_size_err(size, request));
    }
    if texture.format() != request.format {
        return Err(texture_format_err(texture, request));
    }
    let missing = request.required_usage.difference(texture.usage());
    if !missing.is_empty() {
        return Err(texture_usage_err(texture, request, missing));
    }
    Ok(())
}

// The per-frame `validate_texture` mismatch messages, outlined so the check stays small.
#[cold]
#[inline(never)]
fn texture_dimension_err(texture: &rune_gpu::Texture, request: &GpuFrameRequest) -> String {
    format!(
        "GpuFrameSink::acquire returned a {:?} texture for frame {}; expected 2D",
        texture.dimension(),
        request.index,
    )
}

#[cold]
#[inline(never)]
fn texture_size_err(size: rune_gpu::Extent3d, request: &GpuFrameRequest) -> String {
    format!(
        "GpuFrameSink::acquire returned {}x{} texture for frame {}; expected {}x{}",
        size.width, size.height, request.index, request.width, request.height,
    )
}

#[cold]
#[inline(never)]
fn texture_format_err(texture: &rune_gpu::Texture, request: &GpuFrameRequest) -> String {
    format!(
        "GpuFrameSink::acquire returned format {:?} for frame {}; expected {:?}",
        texture.format(),
        request.index,
        request.format,
    )
}

#[cold]
#[inline(never)]
fn texture_usage_err(
    texture: &rune_gpu::Texture,
    request: &GpuFrameRequest,
    missing: rune_gpu::TextureUsages,
) -> String {
    format!(
        "GpuFrameSink::acquire texture for frame {} is missing required usage {:?} \
         (required {:?}, got {:?})",
        request.index,
        missing,
        request.required_usage,
        texture.usage(),
    )
}

/// Allocates the headless fallback/warmup offscreen target, skipping the single-frame staging
/// readback buffer unless `with_readback` is needed (for `--snap` early-stop fallback).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn make_headless_target(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
    with_copy_dst: bool,
    with_readback: bool,
) -> Offscreen {
    make_headless_target_with_binding(device, width, height, format, with_copy_dst, with_readback, false)
}

/// Allocates the headless offscreen target, optionally adding `TEXTURE_BINDING` so the BT.2020
/// PQ/HLG encode pass can read rendered `Rgba16Float` pixels directly without an extra copy.
pub(super) fn make_headless_target_with_binding(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
    with_copy_dst: bool,
    with_readback: bool,
    with_texture_binding: bool,
) -> Offscreen {
    let mut usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    if with_copy_dst {
        usage |= rune_gpu::TextureUsages::COPY_DST;
    }
    if with_texture_binding {
        usage |= rune_gpu::TextureUsages::TEXTURE_BINDING;
    }
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("offscreen"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    });
    let target = Offscreen::from_texture(texture);
    if with_readback {
        target.with_readback(device)
    } else {
        target
    }
}

/// Texture lent by [`GpuFrameSink::acquire`] for the frame currently being encoded.
pub(super) struct AcquiredGpuFrame {
    pub(super) request: GpuFrameRequest,
    pub(super) texture: rune_gpu::Texture,
    pub(super) view: rune_gpu::TextureView,
}

impl AcquiredGpuFrame {
    fn into_captured(self) -> CapturedGpuFrame {
        CapturedGpuFrame {
            width: self.request.width,
            height: self.request.height,
            scale: self.request.scale,
            index: self.request.index,
            time_s: self.request.time_s,
            format: self.request.format,
            color: self.request.color,
            texture: self.texture,
        }
    }
}

struct PendingGpuFrame {
    frame: CapturedGpuFrame,
    ready: Arc<AtomicBool>,
}

/// Drives pipelined pull-based capture for a [`GpuFrameSink`] with bounded in-flight depth and
/// strict submission-order `on_complete` delivery.
pub(super) struct GpuSinkDriver {
    sink: Box<dyn GpuFrameSink>,
    requested_format: Option<rune_gpu::TextureFormat>,
    encode: CaptureEncode,
    hdr_pass: Option<HdrEncodePass>,
    depth: usize,
    pending: VecDeque<PendingGpuFrame>,
    used: bool,
}

impl GpuSinkDriver {
    pub(super) fn try_new(sink: Box<dyn GpuFrameSink>, depth: usize) -> Result<Self, String> {
        let requested_format = sink.format();
        let encode = sink.encode();
        validate_format_and_encode(requested_format, encode)?;
        Ok(Self {
            sink,
            requested_format,
            encode,
            hdr_pass: None,
            depth: depth.max(1),
            pending: VecDeque::with_capacity(depth.max(1)),
            used: false,
        })
    }

    #[inline]
    pub(super) fn requested_format(&self) -> Option<rune_gpu::TextureFormat> {
        self.requested_format
    }

    #[inline]
    pub(super) fn encode(&self) -> CaptureEncode {
        self.encode
    }

    /// Runs the BT.2020 PQ/HLG fullscreen encode pass from `source_view` (`Rgba16Float` linear
    /// extended sRGB) into `acquired.view` (`Rgb10a2Unorm` or `Rgba16Float`). No-op for
    /// [`CaptureEncode::Native`].
    pub(super) fn encode_hdr_frame(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        source_view: &rune_gpu::TextureView,
        acquired: &AcquiredGpuFrame,
    ) {
        if !self.encode.is_hdr() {
            return;
        }
        let encode = self.encode;
        let pass = self.hdr_pass.get_or_insert_with(|| {
            HdrEncodePass::new(device, queue, acquired.request.format, encode)
        });
        pass.encode(device, encoder, source_view, &acquired.view);
    }

    /// Reclaims any already-completed textures (and waits on the oldest when `depth` frames are in
    /// flight), then borrows and validates a texture for `request`.
    pub(super) fn acquire(
        &mut self,
        device: &rune_gpu::Device,
        request: GpuFrameRequest,
    ) -> Result<AcquiredGpuFrame, String> {
        self.try_ready(device)?;
        while self.pending.len() >= self.depth {
            if !self.pop_one(device, true)? {
                break;
            }
        }
        self.used = true;
        let texture = self.sink.acquire(device, &request)?;
        validate_texture(&texture, &request)?;
        let view = texture.create_view(&Default::default());
        Ok(AcquiredGpuFrame { request, texture, view })
    }

    pub(super) fn before_submit(
        &mut self,
        encoder: &mut rune_gpu::CommandEncoder,
        request: &GpuFrameRequest,
    ) -> Result<(), String> {
        self.sink.before_submit(encoder, request)
    }

    /// Registers an `on_submitted_work_done` completion flag for `acquired` after `queue.submit`.
    pub(super) fn submitted(&mut self, queue: &rune_gpu::Queue, acquired: AcquiredGpuFrame) {
        let ready = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ready);
        queue.on_submitted_work_done(move || {
            flag.store(true, Ordering::Release);
        });
        self.pending.push_back(PendingGpuFrame {
            frame: acquired.into_captured(),
            ready,
        });
    }

    /// Delivers every completed frame at the front of the queue without blocking.
    pub(super) fn try_ready(&mut self, device: &rune_gpu::Device) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        drop(rune_gpu::health::poll(device, rune_gpu::PollType::Poll));
        while self.pop_one(device, false)? {}
        Ok(())
    }

    /// Waits for and delivers every in-flight frame in strict submission order without calling
    /// [`GpuFrameSink::finish`] (used ahead of resize, rebind, or format change).
    pub(super) fn finish_in_flight(&mut self, device: &rune_gpu::Device) -> Result<(), String> {
        while self.pop_one(device, true)? {}
        Ok(())
    }

    /// Waits for all in-flight frames and calls [`GpuFrameSink::finish`] once if at least one
    /// frame was acquired.
    pub(super) fn finish_all(mut self, device: &rune_gpu::Device) -> Result<(), String> {
        self.finish_in_flight(device)?;
        if self.used {
            self.sink.finish()?;
        }
        Ok(())
    }

    fn pop_one(&mut self, device: &rune_gpu::Device, wait: bool) -> Result<bool, String> {
        let Some(front) = self.pending.front() else {
            return Ok(false);
        };
        if !front.ready.load(Ordering::Acquire) {
            if !wait {
                return Ok(false);
            }
            let ready = Arc::clone(&front.ready);
            while !ready.load(Ordering::Acquire) {
                match rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()) {
                    Err(error) => {
                        return Err(format!("{error} while waiting for a GPU sink frame"));
                    }
                    Ok(rune_gpu::PollStatus::QueueEmpty) if !ready.load(Ordering::Acquire) => {
                        return Err("a GPU sink frame failed before signaling completion".into());
                    }
                    Ok(_) => {}
                }
            }
        }
        let Some(item) = self.pending.pop_front() else {
            return Ok(false);
        };
        self.sink.on_complete(item.frame)?;
        Ok(true)
    }
}
impl super::frame::HeadlessGpu {
    #[inline]
    pub(super) fn new_target(&self, args: &crate::tooling::Args, width: u32, height: u32) -> Offscreen {
        let wants_snap = args.snap.is_some();
        let shutter_active = args.shutter.is_some_and(super::shutter::Shutter::is_active);
        let hdr_encode = self.gpu_sink.as_ref().is_some_and(|d| d.encode().is_hdr());
        let copy_dst = (wants_snap
            && !hdr_encode
            && args.until_idle.is_some()
            && args.at.is_none()
            && args.at_mark.is_none())
            || (shutter_active && hdr_encode);
        make_headless_target_with_binding(
            &self.gpu.device,
            width,
            height,
            self.target_format,
            copy_dst,
            wants_snap || shutter_active,
            hdr_encode,
        )
    }
}

impl super::frame::HeadlessLoop<'_> {
    #[inline]
    pub(super) fn has_gpu_sink(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.gpu_sink.is_some())
    }

    #[inline]
    pub(super) fn requested_gpu_format(&self) -> Option<rune_gpu::TextureFormat> {
        self.gpu.as_ref().and_then(|g| g.gpu_sink.as_ref()).and_then(GpuSinkDriver::requested_format)
    }

    #[inline]
    pub(super) fn gpu_encode(&self) -> CaptureEncode {
        self.gpu.as_ref().and_then(|g| g.gpu_sink.as_ref()).map_or(CaptureEncode::Native, GpuSinkDriver::encode)
    }

    #[inline]
    pub(super) fn has_hdr_gpu_encode(&self) -> bool {
        self.gpu_encode().is_hdr()
    }

    #[inline]
    pub(super) fn sink_gpu_format(&self) -> rune_gpu::TextureFormat {
        let srgb_blend = self.gpu.as_ref().is_none_or(|g| g.renderer.srgb_blend());
        resolve_capture_plan(self.requested_gpu_format(), self.gpu_encode(), srgb_blend).sink_format
    }

    pub(super) fn acquire_gpu_frame_for_shutter(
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

    pub(super) fn acquire_gpu_frame(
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

    pub(super) fn reblend_offscreen(&mut self, rt: &mut crate::runtime::RuntimeCore) {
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

    pub(super) fn run_gpu_before_submit(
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

    pub(super) fn finish_gpu_submit(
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

    pub(super) fn poll_gpu_sink(&mut self) {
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
