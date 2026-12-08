//! Pull-based GPU-resident capture driver for headless runs ([`crate::tooling::GpuFrameSink`]).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
use crate::tooling::{CapturedGpuFrame, GpuFrameRequest, GpuFrameSink};

/// Formats accepted by [`GpuFrameSink::format`].
pub(super) const fn is_supported_format(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgba8UnormSrgb
            | wgpu::TextureFormat::Bgra8Unorm
            | wgpu::TextureFormat::Bgra8UnormSrgb
            | wgpu::TextureFormat::Rgb10a2Unorm
            | wgpu::TextureFormat::Rgba16Float
    )
}

/// Validates an explicit [`GpuFrameSink::format`] declaration.
pub(super) fn validate_format(format: wgpu::TextureFormat) -> Result<(), String> {
    if is_supported_format(format) {
        Ok(())
    } else {
        Err(format!(
            "unsupported GpuFrameSink texture format {format:?}; expected Rgba8Unorm, \
             Rgba8UnormSrgb, Bgra8Unorm, Bgra8UnormSrgb, Rgb10a2Unorm, or Rgba16Float"
        ))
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
    requested: Option<wgpu::TextureFormat>,
    rt_srgb_blend: bool,
) -> (wgpu::TextureFormat, bool) {
    match requested {
        None => (
            if rt_srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR },
            rt_srgb_blend,
        ),
        Some(format) => (
            format,
            matches!(format, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm),
        ),
    }
}

/// Verifies a texture lent by [`GpuFrameSink::acquire`] matches `request`.
pub(super) fn validate_texture(
    texture: &wgpu::Texture,
    request: &GpuFrameRequest,
) -> Result<(), String> {
    if texture.dimension() != wgpu::TextureDimension::D2 {
        return Err(format!(
            "GpuFrameSink::acquire returned a {:?} texture for frame {}; expected 2D",
            texture.dimension(),
            request.index,
        ));
    }
    let size = texture.size();
    if (size.width, size.height) != (request.width, request.height) {
        return Err(format!(
            "GpuFrameSink::acquire returned {}x{} texture for frame {}; expected {}x{}",
            size.width, size.height, request.index, request.width, request.height,
        ));
    }
    if texture.format() != request.format {
        return Err(format!(
            "GpuFrameSink::acquire returned format {:?} for frame {}; expected {:?}",
            texture.format(),
            request.index,
            request.format,
        ));
    }
    let missing = request.required_usage.difference(texture.usage());
    if !missing.is_empty() {
        return Err(format!(
            "GpuFrameSink::acquire texture for frame {} is missing required usage {:?} \
             (required {:?}, got {:?})",
            request.index,
            missing,
            request.required_usage,
            texture.usage(),
        ));
    }
    Ok(())
}

/// Allocates the headless fallback/warmup offscreen target, skipping the single-frame staging
/// readback buffer unless `with_readback` is needed (for `--snap` early-stop fallback).
pub(super) fn make_headless_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    with_copy_dst: bool,
    with_readback: bool,
) -> Offscreen {
    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    if with_copy_dst {
        usage |= wgpu::TextureUsages::COPY_DST;
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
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
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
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
    requested_format: Option<wgpu::TextureFormat>,
    depth: usize,
    pending: VecDeque<PendingGpuFrame>,
    used: bool,
}

impl GpuSinkDriver {
    pub(super) fn try_new(sink: Box<dyn GpuFrameSink>, depth: usize) -> Result<Self, String> {
        let requested_format = sink.format();
        if let Some(format) = requested_format {
            validate_format(format)?;
        }
        Ok(Self {
            sink,
            requested_format,
            depth: depth.max(1),
            pending: VecDeque::with_capacity(depth.max(1)),
            used: false,
        })
    }

    #[inline]
    pub(super) fn requested_format(&self) -> Option<wgpu::TextureFormat> {
        self.requested_format
    }

    /// Reclaims any already-completed textures (and waits on the oldest when `depth` frames are in
    /// flight), then borrows and validates a texture for `request`.
    pub(super) fn acquire(
        &mut self,
        device: &wgpu::Device,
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
        encoder: &mut wgpu::CommandEncoder,
        request: &GpuFrameRequest,
    ) -> Result<(), String> {
        self.sink.before_submit(encoder, request)
    }

    /// Registers an `on_submitted_work_done` completion flag for `acquired` after `queue.submit`.
    pub(super) fn submitted(&mut self, queue: &wgpu::Queue, acquired: AcquiredGpuFrame) {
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
    pub(super) fn try_ready(&mut self, device: &wgpu::Device) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        drop(rune_gpu::health::poll(device, wgpu::PollType::Poll));
        while self.pop_one(device, false)? {}
        Ok(())
    }

    /// Waits for and delivers every in-flight frame in strict submission order without calling
    /// [`GpuFrameSink::finish`] (used ahead of resize, rebind, or format change).
    pub(super) fn finish_in_flight(&mut self, device: &wgpu::Device) -> Result<(), String> {
        while self.pop_one(device, true)? {}
        Ok(())
    }

    /// Waits for all in-flight frames and calls [`GpuFrameSink::finish`] once if at least one
    /// frame was acquired.
    pub(super) fn finish_all(mut self, device: &wgpu::Device) -> Result<(), String> {
        self.finish_in_flight(device)?;
        if self.used {
            self.sink.finish()?;
        }
        Ok(())
    }

    fn pop_one(&mut self, device: &wgpu::Device, wait: bool) -> Result<bool, String> {
        let Some(front) = self.pending.front() else {
            return Ok(false);
        };
        if !front.ready.load(Ordering::Acquire) {
            if !wait {
                return Ok(false);
            }
            let ready = Arc::clone(&front.ready);
            while !ready.load(Ordering::Acquire) {
                match rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()) {
                    Err(error) => {
                        return Err(format!("{error} while waiting for a GPU sink frame"));
                    }
                    Ok(wgpu::PollStatus::QueueEmpty) if !ready.load(Ordering::Acquire) => {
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
impl super::frame::HeadlessLoop<'_> {
    #[inline]
    pub(super) fn requested_gpu_format(&self) -> Option<wgpu::TextureFormat> {
        self.gpu_sink.as_ref().and_then(GpuSinkDriver::requested_format)
    }

    #[inline]
    pub(super) fn new_target(&self, width: u32, height: u32) -> Offscreen {
        let wants_snap = self.args.snap.is_some();
        let copy_dst = wants_snap && self.args.until_idle.is_some() && self.args.at.is_none() && self.args.at_mark.is_none();
        make_headless_target(&self.gpu.device, width, height, self.target_format, copy_dst, wants_snap)
    }

    pub(super) fn acquire_gpu_frame(
        &mut self,
        k: usize,
        time_s: f64,
        want_pixels: bool,
    ) -> (Option<AcquiredGpuFrame>, bool) {
        let in_range = k >= self.start_frame && k < self.start_frame.saturating_add(self.frames);
        let copy_for_implicit_snap = in_range
            && self.gpu_sink.is_some()
            && self.args.snap.is_some()
            && self.args.until_idle.is_some()
            && k < self.snap_frame
            && self.args.at.is_none()
            && self.args.at_mark.is_none();
        if !in_range || self.error.is_some() {
            return (None, copy_for_implicit_snap);
        }
        let mut required_usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if want_pixels || copy_for_implicit_snap {
            required_usage |= wgpu::TextureUsages::COPY_SRC;
        }
        let request = GpuFrameRequest {
            width: self.wp,
            height: self.hp,
            scale: self.scale,
            index: k - self.start_frame,
            time_s,
            format: self.target_format,
            color: crate::tooling::capture_color_info(self.target_format, self.renderer.srgb_blend()),
            required_usage,
        };
        let frame = match self.gpu_sink.as_mut() {
            Some(driver) => match driver.acquire(&self.gpu.device, request) {
                Ok(frame) => Some(frame),
                Err(err) => {
                    self.error.get_or_insert(err);
                    None
                }
            },
            None => None,
        };
        (frame, copy_for_implicit_snap)
    }

    pub(super) fn reblend_offscreen(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        let (new_format, new_srgb) = resolve_capture_format(self.requested_gpu_format(), rt.srgb_blend());
        rt.set_srgb_blend(new_srgb);
        if self.target_format == new_format && self.renderer.srgb_blend() == new_srgb {
            return;
        }
        if let Some(driver) = self.gpu_sink.as_mut()
            && let Err(err) = driver.finish_in_flight(&self.gpu.device)
        {
            self.error.get_or_insert(err);
        }
        self.target_format = new_format;
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, self.target_format, rt);
        self.renderer.set_srgb_blend(new_srgb);
        self.target = self.new_target(self.wp, self.hp);
        if self.alpha.is_some() {
            self.alpha = Some(crate::render::surface_alpha::AlphaSurface::new(&self.gpu.device, self.target_format, (self.wp, self.hp)));
        }
        if let Some((ov, ui)) = self.overlay.as_mut() {
            ov.set_srgb_blend(new_srgb);
            ui.set_format(&self.gpu.device, self.target_format);
        }
    }

    pub(super) fn run_gpu_before_submit(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        gpu_frame: Option<&AcquiredGpuFrame>,
    ) {
        if self.error.is_none()
            && let Some(g) = gpu_frame
            && let Some(driver) = self.gpu_sink.as_mut()
            && let Err(err) = driver.before_submit(encoder, &g.request)
        {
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
            if let Some(driver) = self.gpu_sink.as_mut() {
                driver.submitted(&self.gpu.queue, frame);
            }
        }
    }

    pub(super) fn poll_gpu_sink(&mut self) {
        if self.error.is_none()
            && let Some(driver) = self.gpu_sink.as_mut()
            && let Err(err) = driver.try_ready(&self.gpu.device)
        {
            self.error.get_or_insert(err);
        }
    }
}
