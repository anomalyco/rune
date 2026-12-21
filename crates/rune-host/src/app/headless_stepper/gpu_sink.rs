//! Pull-based GPU-resident capture driver for headless runs ([`GpuFrameSink`]).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
use crate::app::{CaptureEncode, CapturedGpuFrame, GpuFrameRequest, GpuFrameSink};

use super::HdrEncoder;

/// Formats accepted by [`GpuFrameSink::format`].
#[doc(hidden)] pub const fn is_supported_format(format: rune_gpu::TextureFormat) -> bool {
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
#[doc(hidden)] pub const fn is_hdr_encode_format(format: rune_gpu::TextureFormat) -> bool {
    matches!(format, rune_gpu::TextureFormat::Rgb10a2Unorm | rune_gpu::TextureFormat::Rgba16Float)
}

/// Validates an explicit [`GpuFrameSink::format`] declaration.
#[doc(hidden)] pub fn validate_format(format: rune_gpu::TextureFormat) -> Result<(), String> {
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
#[doc(hidden)] pub fn validate_format_and_encode(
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
#[doc(hidden)] pub const fn resolve_capture_format(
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
#[doc(hidden)] pub struct CapturePlan {
    /// Format `Renderer`, `Offscreen`, `AlphaSurface`, and companion `Readback` render into.
    #[doc(hidden)] pub render_format: rune_gpu::TextureFormat,
    /// Format expected on textures lent by [`GpuFrameSink::acquire`].
    #[doc(hidden)] pub sink_format: rune_gpu::TextureFormat,
    /// Whether `Renderer` blends in sRGB space (`false` for linear / wide-color / HDR).
    #[doc(hidden)] pub srgb_blend: bool,
    /// Whether the BT.2020 PQ/HLG encode pass converts `render_format` (`Rgba16Float`) into
    /// `sink_format`.
    #[doc(hidden)] pub needs_hdr_pass: bool,
}

/// Resolves the render target format, sink texture format, blend space, and whether the HDR
/// encode pass is active.
#[doc(hidden)] pub const fn resolve_capture_plan(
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
#[doc(hidden)] pub fn resolve_driver_plan(driver: Option<&GpuSinkDriver>, rt_srgb_blend: bool) -> CapturePlan {
    let requested = driver.and_then(GpuSinkDriver::requested_format);
    let encode = driver.map_or(CaptureEncode::Native, GpuSinkDriver::encode);
    resolve_capture_plan(requested, encode, rt_srgb_blend)
}

/// Allocates the initial headless offscreen target for `plan` and CLI `args`, skipping the
/// single-frame staging readback buffer unless `--shutter` or an implicit `--until-idle`
/// early-stop `--snap` needs it upfront.
#[doc(hidden)] pub fn make_initial_target(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    plan: CapturePlan,
    args: &crate::app::Args,
) -> Offscreen {
    let wants_snap = args.snap.is_some();
    let shutter_active = args.shutter.is_some_and(crate::app::args::Shutter::is_active);
    let implicit_early_snap = wants_snap
        && args.until_idle.is_some()
        && args.at.is_none()
        && args.at_mark.is_none();
    let copy_dst = (implicit_early_snap && !plan.needs_hdr_pass)
        || (shutter_active && plan.needs_hdr_pass);
    make_headless_target_with_binding(
        device,
        width,
        height,
        plan.render_format,
        copy_dst,
        shutter_active || implicit_early_snap,
        plan.needs_hdr_pass,
    )
}

/// Verifies a texture lent by [`GpuFrameSink::acquire`] matches `request`.
#[doc(hidden)] pub fn validate_texture(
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
#[doc(hidden)] pub fn make_headless_target(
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
#[doc(hidden)] pub fn make_headless_target_with_binding(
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
#[doc(hidden)] pub struct AcquiredGpuFrame {
    #[doc(hidden)] pub request: GpuFrameRequest,
    #[doc(hidden)] pub texture: rune_gpu::Texture,
    #[doc(hidden)] pub view: rune_gpu::TextureView,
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

#[doc(hidden)] pub struct PendingGpuFrame {
    frame: CapturedGpuFrame,
    ready: Arc<AtomicBool>,
}

/// Drives pipelined pull-based capture for a [`GpuFrameSink`] with bounded in-flight depth and
/// strict submission-order `on_complete` delivery.
#[doc(hidden)] pub struct GpuSinkDriver {
    sink: Box<dyn GpuFrameSink>,
    requested_format: Option<rune_gpu::TextureFormat>,
    encode: CaptureEncode,
    hdr_pass: Option<Box<dyn HdrEncoder>>,
    depth: usize,
    pending: VecDeque<PendingGpuFrame>,
    used: bool,
}

impl GpuSinkDriver {
    #[doc(hidden)] pub fn try_new(sink: Box<dyn GpuFrameSink>, depth: usize) -> Result<Self, String> {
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
    #[doc(hidden)] pub fn requested_format(&self) -> Option<rune_gpu::TextureFormat> {
        self.requested_format
    }

    #[inline]
    #[doc(hidden)] pub fn encode(&self) -> CaptureEncode {
        self.encode
    }

    /// Runs the BT.2020 PQ/HLG fullscreen encode pass from `source_view` (`Rgba16Float` linear
    /// extended sRGB) into `acquired.view` (`Rgb10a2Unorm` or `Rgba16Float`). No-op for
    /// [`CaptureEncode::Native`].
    #[doc(hidden)] pub fn encode_hdr_frame(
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
        if self.hdr_pass.is_none() {
            self.hdr_pass = crate::app::tooling_hooks::make_hdr_encoder(
                device,
                queue,
                acquired.request.format,
                self.encode,
            );
        }
        if let Some(pass) = self.hdr_pass.as_ref() {
            pass.encode(device, encoder, source_view, &acquired.view);
        }
    }

    /// Reclaims any already-completed textures (and waits on the oldest when `depth` frames are in
    /// flight), then borrows and validates a texture for `request`.
    #[doc(hidden)] pub fn acquire(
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

    #[doc(hidden)] pub fn before_submit(
        &mut self,
        encoder: &mut rune_gpu::CommandEncoder,
        request: &GpuFrameRequest,
    ) -> Result<(), String> {
        self.sink.before_submit(encoder, request)
    }

    /// Registers an `on_submitted_work_done` completion flag for `acquired` after `queue.submit`.
    #[doc(hidden)] pub fn submitted(&mut self, queue: &rune_gpu::Queue, acquired: AcquiredGpuFrame) {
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
    #[doc(hidden)] pub fn try_ready(&mut self, device: &rune_gpu::Device) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        drop(rune_gpu::health::poll(device, rune_gpu::PollType::Poll));
        while self.pop_one(device, false)? {}
        Ok(())
    }

    /// Waits for and delivers every in-flight frame in strict submission order without calling
    /// [`GpuFrameSink::finish`] (used ahead of resize, rebind, or format change).
    #[doc(hidden)] pub fn finish_in_flight(&mut self, device: &rune_gpu::Device) -> Result<(), String> {
        while self.pop_one(device, true)? {}
        Ok(())
    }

    /// Waits for all in-flight frames and calls [`GpuFrameSink::finish`] once if at least one
    /// frame was acquired.
    #[doc(hidden)] pub fn finish_all(mut self, device: &rune_gpu::Device) -> Result<(), String> {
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
