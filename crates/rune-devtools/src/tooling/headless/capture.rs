//! Offscreen readback sink, dynamic capture-target rebinding, and end-of-run summaries for
//! non-`--desktop` headless runs.

use std::io::Write;

use rune_json::json;

use crate::tooling::{Args, Ev, Trace};
use crate::tooling::record::DecodedFrame;

use super::frame::{FrameShot, HeadlessLoop};
use super::windows::{HostedWindow, WindowPool};
use super::{Timeline, dims_px, paint_traffic_lights, publish_run};

/// Receives finished offscreen readbacks in frame order and owns the PNG/video writer and strip
/// crops so the capture target can rebind cleanly when a dynamic `--window KEY` opens mid-run.
#[doc(hidden)] pub struct OutputSink<'a> {
    #[doc(hidden)] pub args: &'a Args,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub start_frame: usize,
    #[doc(hidden)] pub gap: u32,
    #[doc(hidden)] pub writer: crate::tooling::record::Writer,
    #[doc(hidden)] pub pending_sink: Option<Box<dyn crate::tooling::FrameSink>>,
    #[doc(hidden)] pub strip: Vec<Vec<u8>>,
    #[doc(hidden)] pub strip_size: Option<(u32, u32)>,
    #[doc(hidden)] pub video_size: Option<(u32, u32)>,
    #[doc(hidden)] pub crops_px: Vec<[u32; 4]>,
    #[doc(hidden)] pub frames_written: usize,
    #[doc(hidden)] pub clip_crop: &'a std::cell::Cell<Option<[u32; 4]>>,
    #[doc(hidden)] pub snap_crop: &'a std::cell::Cell<Option<[u32; 4]>>,
    #[doc(hidden)] pub cpu_boot: &'a std::cell::RefCell<Option<crate::render::cpu_boot::tool::Tool>>,
}

impl OutputSink<'_> {
    #[doc(hidden)] pub fn has_sink(&self) -> bool {
        self.pending_sink.is_some() || self.writer.has_sink()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn deliver(&mut self, shot: FrameShot, px: Vec<u8>) -> Result<(), String> {
        self.deliver_frame(shot, DecodedFrame::rgba8_only(px))
    }

    #[doc(hidden)] pub fn deliver_frame(&mut self, shot: FrameShot, frame: DecodedFrame) -> Result<(), String> {
        let FrameShot { shot, chrome, size, wp, hp, time_s } = shot;
        let DecodedFrame { mut rgba8, mut rgba16le, color } = frame;
        if shot.snap
            && let Some(px) = rgba8.as_deref()
            && let Some(tool) = self.cpu_boot.borrow_mut().as_mut()
        {
            tool.gpu(px, (wp, hp));
        }
        if let Some(chrome) = chrome
            && let Some(lights) = chrome.traffic_light_rects_in(size.0, crate::labels::rtl())
        {
            if let Some(px) = rgba8.as_mut() {
                paint_traffic_lights(px, wp, hp, self.scale, &lights);
            }
            if let Some(px16) = rgba16le.as_mut() {
                super::chrome::paint_traffic_lights_rgba64le(px16, wp, hp, self.scale, &lights);
            }
        }
        if shot.snap {
            if let Some(px) = rgba8.as_mut() {
                rune_host::app::headless_run::composite_headless_popups_rgba8(px, wp, hp, self.scale);
            }
            let px = rgba8.as_deref().expect("snap frame requires RGBA8 pixels");
            if let (Some(path), Some(r)) = (&self.args.snap, self.snap_crop.get()) {
                let cropped = (r != [0, 0, wp, hp]).then(|| crate::tooling::crop::crop(px, wp, r));
                crate::render::write_png(path, r[2], r[3], cropped.as_deref().unwrap_or(px))
                    .map_err(|e| crate::tooling::path_error(path, &e))?;
            } else if let Some(path) = &self.args.snap && !shot.dump && !shot.video && !shot.sink {
                crate::render::write_png(path, wp, hp, px)
                    .map_err(|e| crate::tooling::path_error(path, &e))?;
            } else {
                self.writer.set_size((wp, hp));
                self.writer.png(self.args.snap.clone().unwrap(), px.to_vec())?;
            }
        }
        let (wp, hp) = if let Some(r) = self.clip_crop.get() {
            if let Some(px) = rgba8.as_mut() {
                *px = crate::tooling::crop::padded(px, (wp, hp), r);
            }
            if let Some(px16) = rgba16le.as_mut() {
                *px16 = crate::tooling::crop::padded_bpp(px16, (wp, hp), r, 8);
            }
            (r[2], r[3])
        } else { (wp, hp) };
        if shot.dump {
            if self.args.strip.is_some() {
                let px = rgba8.as_deref().expect("strip frame requires RGBA8 pixels");
                let (sw, sh) = *self.strip_size.get_or_insert((wp, hp));
                if self.strip.is_empty() {
                    self.crops_px = crate::tooling::strip::crops_px(&self.args.crops, self.scale, (sw, sh))?;
                }
                let strip_px = fit_frame_size(px, (wp, hp), (sw, sh));
                self.strip.push(crate::tooling::tile(&strip_px, sw, sh, &self.crops_px, self.gap));
            }
            if let Some(dir) = &self.args.out {
                self.writer.set_size((wp, hp));
                let out_path = dir.join(format!("frame_{:04}.png", shot.k - self.start_frame));
                if rgba16le.is_some() {
                    let png_px = if shot.video {
                        rgba16le.as_ref().unwrap().clone()
                    } else {
                        rgba16le.take().unwrap()
                    };
                    self.writer.png16(out_path, png_px, color)?;
                } else if let Some(px) = rgba8.as_ref() {
                    self.writer.png(out_path, px.clone())?;
                }
            }
        }
        if shot.dump || shot.video || shot.sink { self.frames_written += 1; }
        if shot.sink {
            if let Some(sink) = self.pending_sink.take() {
                self.writer.attach_sink(sink)?;
            }
            let rgba = if shot.video && rgba16le.is_none() {
                rgba8.as_ref().expect("FrameSink requires RGBA8 pixels").clone()
            } else {
                rgba8.take().expect("FrameSink requires RGBA8 pixels")
            };
            self.writer.sink_frame(crate::tooling::CapturedFrame {
                width: wp,
                height: hp,
                scale: self.scale,
                index: shot.k - self.start_frame,
                time_s,
                rgba,
            })?;
        }
        if shot.video {
            let (vw, vh) = *self.video_size.get_or_insert((wp, hp));
            if !self.writer.has_video() && let Some(path) = &self.args.video {
                self.writer.set_size((vw, vh));
                let cfg = crate::tooling::record::VideoConfig::from_args(self.args, rgba16le.is_some(), color);
                self.writer.video(path, self.args.video_rate(), &cfg)?;
            }
            let (src, bpp) = if self.writer.video_is_high_depth() {
                let px16 = rgba16le.unwrap_or_else(|| {
                    crate::tooling::record::expand_rgba8_to_rgba64le(
                        rgba8.as_deref().expect("video frame requires pixels"),
                    )
                });
                (px16, 8)
            } else {
                let px8 = rgba8.unwrap_or_else(|| {
                    crate::tooling::record::rgba16le_to_rgba8(
                        rgba16le.as_deref().expect("video frame requires pixels"),
                    )
                });
                (px8, 4)
            };
            let frame_px = if (wp, hp) == (vw, vh) {
                src
            } else {
                crate::tooling::crop::padded_bpp(&src, (wp, hp), [0, 0, vw, vh], bpp)
            };
            self.writer.frame(frame_px)?;
        }
        Ok(())
    }

    #[doc(hidden)] pub fn rebind(&mut self, px: (u32, u32)) -> Result<bool, String> {
        if self.strip_size.is_none() {
            self.crops_px = crate::tooling::strip::crops_px(&self.args.crops, self.scale, px)?;
        }
        self.writer.set_size(px);
        Ok(self.args.video.is_some())
    }
}

/// Readback ring slot count for `args`: single-frame runs (`--frames 1`, bare `--first-pixels`,
/// or `--snap` without a multi-frame capture range or output) allocate `1` staging slot instead
/// of [`crate::tooling::record::DEPTH`] (`3`), saving 2 full-frame DMA buffers (`31.25 MiB` at
/// 2560×1600 RGBA8).
#[doc(hidden)] pub fn readback_depth_for(args: &Args) -> usize {
    if args.frames == Some(1)
        || ((args.first_pixels || args.snap.is_some())
            && args.frames.is_none()
            && args.duration.is_none()
            && args.video.is_none()
            && args.out.is_none()
            && args.strip.is_none())
    {
        1
    } else {
        crate::tooling::record::DEPTH
    }
}

/// Whether any output sink (`--snap`, `--out`, `--strip`, `--video`, or `FrameSink`) consumes
/// decoded CPU pixels for `shot`. Bare `--first-pixels` runs need no CPU un-premultiply decode.
#[inline]
#[doc(hidden)] pub const fn shot_needs_decoded_pixels(shot: crate::tooling::Shot) -> bool {
    shot.snap || shot.dump || shot.video || shot.sink
}

/// Computes physical pixel dimensions for `size` at `scale`, clamped to `1..=max_dim`.
#[doc(hidden)] pub fn clamped_dims_px(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let max = max_dim.max(1);
    let (w, h) = dims_px(size, scale);
    (w.min(max), h.min(max))
}

/// Returns `true` when `format` holds RGBA8 bytes that
/// [`crate::tooling::record::decode_readback_to_srgb_rgba8`] returns unchanged.
#[inline]
pub(super) const fn is_passthrough_rgba8(format: rune_gpu::TextureFormat) -> bool {
    matches!(
        format,
        rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Rgba8UnormSrgb
    )
}

/// Copies the clamped `[x, y, w, h]` rectangle from a row-padded RGBA8 buffer
/// (`width × height`, `padded_row` bytes per row) into a tightly packed `Vec<u8>`.
///
/// Returns `None` if allocation fails, the byte count overflows `usize`, or `data` does not hold
/// the full clamped rectangle.
#[doc(hidden)] pub fn crop_strided_rgba8(
    data: &[u8],
    width: u32,
    height: u32,
    padded_row: u32,
    [x, y, cw, ch]: [u32; 4],
) -> Option<Vec<u8>> {
    let x0 = x.min(width);
    let y0 = y.min(height);
    let rw = cw.min(width - x0) as usize;
    let rh = ch.min(height - y0) as usize;
    if rw == 0 || rh == 0 {
        return Some(Vec::new());
    }
    let copy_bytes = rw.checked_mul(4)?;
    let x_off = (x0 as usize).checked_mul(4)?;
    let stride = padded_row as usize;
    let cap = rh.checked_mul(copy_bytes)?;
    let mut out = Vec::new();
    out.try_reserve_exact(cap).ok()?;
    for r in 0..rh {
        let start = (y0 as usize).checked_add(r)?.checked_mul(stride)?.checked_add(x_off)?;
        let end = start.checked_add(copy_bytes)?;
        out.extend_from_slice(data.get(start..end)?);
    }
    Some(out)
}

/// Writes `rect` from a mapped passthrough RGBA8 readback directly to `path`, skipping any
/// heap copy when `rect` spans an unpadded frame and copying only the cropped/unpadded rectangle
/// otherwise.
pub(super) fn write_mapped_rgba8_snap(
    path: &std::path::Path,
    wp: u32,
    hp: u32,
    mapped: &crate::tooling::record::MappedReadback<'_>,
    rect: [u32; 4],
) -> Result<(), String> {
    if rect == [0, 0, wp, hp]
        && (wp as usize).checked_mul(4) == Some(mapped.row_bytes)
        && mapped.padded_row as usize == mapped.row_bytes
        && mapped.height == hp
        && let Some(total) = mapped.row_bytes.checked_mul(hp as usize)
        && let Some(slice) = mapped.data.get(..total)
    {
        return crate::render::write_png(path, wp, hp, slice)
            .map_err(|e| crate::tooling::path_error(path, &e));
    }
    let out_w = rect[2].min(wp.saturating_sub(rect[0]));
    let out_h = rect[3].min(hp.saturating_sub(rect[1]));
    let pixels = crop_strided_rgba8(mapped.data, wp, hp, mapped.padded_row, rect)
        .ok_or_else(|| "failed to extract GPU readback snapshot rectangle".to_owned())?;
    crate::render::write_png(path, out_w, out_h, &pixels)
        .map_err(|e| crate::tooling::path_error(path, &e))
}

struct MappedDecodeCtx<'a> {
    args: &'a Args,
    snap_crop: &'a std::cell::Cell<Option<[u32; 4]>>,
    cpu_boot: &'a std::cell::RefCell<Option<crate::render::cpu_boot::tool::Tool>>,
    format: rune_gpu::TextureFormat,
    premultiplied: bool,
    high_depth: bool,
    srgb_blend: bool,
    encode: crate::tooling::CaptureEncode,
}

fn try_deliver_mapped_snap(
    ctx: &MappedDecodeCtx<'_>,
    shot: FrameShot,
    mapped: &crate::tooling::record::MappedReadback<'_>,
) -> Option<Result<(), String>> {
    let path = ctx.args.snap.as_deref()?;
    if !shot.shot.snap || shot.shot.dump || shot.shot.video || shot.shot.sink
        || !is_passthrough_rgba8(ctx.format)
        || mapped.height != shot.hp
        || (shot.wp as usize).checked_mul(4) != Some(mapped.row_bytes)
        || ctx.cpu_boot.borrow().is_some()
        || rune_host::app::headless_run::has_headless_popup_snapshots()
        || shot.chrome.is_some_and(|c| c.traffic_light_rects_in(shot.size.0, crate::labels::rtl()).is_some())
    {
        return None;
    }
    let rect = ctx.snap_crop.get().unwrap_or([0, 0, shot.wp, shot.hp]);
    Some(write_mapped_rgba8_snap(path, shot.wp, shot.hp, mapped, rect))
}

fn deliver_mapped_or_raw(
    ctx: &MappedDecodeCtx<'_>,
    shot: FrameShot,
    mapped: &crate::tooling::record::MappedReadback<'_>,
    first_err: &mut Option<String>,
    deliver: &mut impl FnMut(FrameShot, DecodedFrame) -> Result<(), String>,
) {
    if first_err.is_some() { return; }
    let res = try_deliver_mapped_snap(ctx, shot, mapped).unwrap_or_else(|| {
        let Some(raw) = rune_staging::try_unpad_rows(mapped.data, mapped.row_bytes, mapped.height, mapped.padded_row) else {
            return Err("failed to allocate GPU readback pixel buffer".to_owned());
        };
        let need_rgba16 = ctx.high_depth && (shot.shot.video || (shot.shot.dump && ctx.args.out.is_some()));
        let need_rgba8 = !need_rgba16 || shot.shot.snap || shot.shot.sink || (shot.shot.dump && ctx.args.strip.is_some());
        deliver(shot, DecodedFrame::decode_raw(raw, ctx.format, ctx.premultiplied, ctx.srgb_blend, ctx.encode, need_rgba8, need_rgba16))
    });
    if let Err(err) = res { *first_err = Some(err); }
}

/// Keeps fixed-dimension sinks (`--strip` tiles and `--video` frames) aligned after a mid-run
/// resize by cropping overflow and zero-padding shortfall from the top-left corner.
#[doc(hidden)] pub fn fit_frame_size<'a>(
    px: &'a [u8],
    actual: (u32, u32),
    fixed: (u32, u32),
) -> std::borrow::Cow<'a, [u8]> {
    if actual == fixed {
        std::borrow::Cow::Borrowed(px)
    } else {
        std::borrow::Cow::Owned(crate::tooling::crop::padded(px, actual, [0, 0, fixed.0, fixed.1]))
    }
}

impl HeadlessLoop<'_> {
    #[doc(hidden)] pub fn frame_pixel_needs(&self, shot: crate::tooling::Shot) -> (bool, bool) {
        let high_depth = self.gpu.as_ref().is_some_and(|g| crate::tooling::record::is_high_depth_format(g.target_format));
        let need_rgba16 = high_depth && (shot.video || (shot.dump && self.args.out.is_some()));
        let need_rgba8 = !need_rgba16
            || shot.snap
            || shot.sink
            || (shot.dump && self.args.strip.is_some());
        (need_rgba8, need_rgba16)
    }

    #[doc(hidden)] pub fn decode_readback_frame(
        &self,
        shot: FrameShot,
        raw: Vec<u8>,
        format: rune_gpu::TextureFormat,
        premultiplied: bool,
    ) -> DecodedFrame {
        let (need_rgba8, need_rgba16) = self.frame_pixel_needs(shot.shot);
        let srgb_blend = self.gpu.as_ref().is_none_or(|g| g.renderer.srgb_blend());
        DecodedFrame::decode_raw(
            raw,
            format,
            premultiplied,
            srgb_blend,
            self.gpu_encode(),
            need_rgba8,
            need_rgba16,
        )
    }

    fn drain_readbacks(
        &mut self,
        wait: bool,
        deliver: &mut impl FnMut(FrameShot, DecodedFrame) -> Result<(), String>,
    ) -> Result<(), String> {
        let encode = self.gpu_encode();
        let (args, snap_crop, cpu_boot) = (self.args, self.snap_crop, self.cpu_boot);
        let single_shot = !self.has_video && !self.has_sink && args.out.is_none() && args.strip.is_none();
        let Some(g) = self.gpu.as_deref_mut() else { return Ok(()) };
        let (high_depth, srgb_blend) = (
            crate::tooling::record::is_high_depth_format(g.target_format),
            g.renderer.srgb_blend(),
        );
        let mut first_err: Option<String> = None;
        let poll_res = {
            let Some(rb) = g.readback.as_mut() else { return Ok(()) };
            let ctx = MappedDecodeCtx {
                args, snap_crop, cpu_boot, format: rb.format(), premultiplied: rb.premultiplied(),
                high_depth, srgb_blend, encode,
            };
            if wait {
                rb.try_finish_mapped_with(&g.gpu.device, |shot, mapped| {
                    deliver_mapped_or_raw(&ctx, shot, &mapped, &mut first_err, deliver);
                    Ok(())
                })
            } else {
                rb.try_ready_mapped_with(&g.gpu.device, |shot, mapped| {
                    deliver_mapped_or_raw(&ctx, shot, &mapped, &mut first_err, deliver);
                    Ok(())
                })
            }
        };
        if single_shot && g.readback.as_ref().is_some_and(|rb| rb.pending.is_empty()) {
            g.readback = None;
        }
        if let Some(err) = first_err { return Err(err); }
        poll_res
    }

    #[doc(hidden)] pub fn finish_readbacks(&mut self, sink: &mut OutputSink<'_>) -> Result<(), String> {
        self.drain_readbacks(true, &mut |shot, frame| sink.deliver_frame(shot, frame))
    }

    #[doc(hidden)] pub fn make_readback_room(
        &mut self,
        deliver: &mut impl FnMut(FrameShot, DecodedFrame) -> Result<(), String>,
    ) {
        let res = {
            let Some(g) = self.gpu.as_mut() else { return };
            let (wp, hp, fmt, premul) = (self.wp, self.hp, g.target_format, g.alpha.is_none());
            // `Args` cannot observe a programmatic `FrameSink`; keep `DEPTH` when a sink captures
            // multiple frames, and allocate 1 slot when no multi-frame output (`--video`, `--out`,
            // `--strip`, or `FrameSink`) is active.
            let depth = if self.has_sink && self.frames > 1 {
                crate::tooling::record::DEPTH
            } else if self.args.video.is_none()
                && self.args.out.is_none()
                && self.args.strip.is_none()
            {
                1
            } else {
                readback_depth_for(self.args)
            };
            let rb = g.readback.get_or_insert_with(|| {
                crate::tooling::record::Readback::with_format(
                    &g.gpu.device,
                    wp,
                    hp,
                    fmt,
                    premul,
                    depth,
                )
            });
            let (rb_fmt, rb_premul) = (rb.format(), rb.premultiplied());
            rb.try_make_room_raw(&g.gpu.device).map(|done| (done, rb_fmt, rb_premul))
        };
        match res {
            Ok((done, rb_fmt, rb_premul)) => {
                for (shot, raw) in done {
                    let frame = self.decode_readback_frame(shot, raw, rb_fmt, rb_premul);
                    if let Err(err) = deliver(shot, frame) { self.record_error(err); }
                }
            }
            Err(err) => self.record_error(err),
        }
    }

    #[doc(hidden)] pub fn finish_first_pixels_readback(
        &mut self,
        frame_cpu_ms: f64,
        deliver: &mut impl FnMut(FrameShot, DecodedFrame) -> Result<(), String>,
    ) {
        if self.gpu.as_ref().is_none_or(|g| g.readback.is_none()) { return; }
        let wait = crate::time::now();
        let res = {
            let g = self.gpu.as_mut().unwrap();
            let rb = g.readback.as_mut().unwrap();
            let (rb_fmt, rb_premul) = (rb.format(), rb.premultiplied());
            rb.try_finish_raw(&g.gpu.device).map(|done| (done, rb_fmt, rb_premul))
        };
        match res {
            Ok((done, rb_fmt, rb_premul)) => {
                if let Some(g) = self.gpu.as_mut() { g.in_flight.clear(); }
                let mut pixel_bytes = 0usize;
                let mut decoded = Vec::new();
                for (shot, raw) in done {
                    if shot_needs_decoded_pixels(shot.shot) {
                        let frame = self.decode_readback_frame(shot, raw, rb_fmt, rb_premul);
                        pixel_bytes = frame.byte_len();
                        decoded.push((shot, frame));
                    } else {
                        pixel_bytes = raw.len();
                    }
                }
                let marker = json!({
                    "headless_ms": self.launched.elapsed().as_secs_f64() * 1000.0,
                    "state_ms": self.state_ms, "runtime_ms": self.runtime_ms, "gpu_init_ms": self.init_ms,
                    "frame_cpu_ms": frame_cpu_ms, "readback_ms": wait.elapsed().as_secs_f64() * 1000.0,
                    "pixel_bytes": pixel_bytes,
                });
                println!("rune-first-pixels {marker}");
                std::io::stdout().flush().unwrap();
                for (shot, frame) in decoded {
                    if let Err(err) = deliver(shot, frame) { self.error.get_or_insert(err); }
                }
            }
            Err(err) => { self.error.get_or_insert(err); }
        }
    }

    #[doc(hidden)] pub fn poll_ready_readbacks(
        &mut self,
        deliver: &mut impl FnMut(FrameShot, DecodedFrame) -> Result<(), String>,
    ) {
        if let Err(err) = self.drain_readbacks(false, deliver) {
            self.error.get_or_insert(err);
        }
    }
}

/// Resizes offscreen GPU capture resources when the capture window changes size from a script
/// `resize` event, draining in-flight readbacks at the previous dimensions first.
#[doc(hidden)] pub fn resize_capture_target(
    state: &mut HeadlessLoop<'_>,
    sink: &mut OutputSink<'_>,
    win: &HostedWindow,
    scale: f32,
) -> Result<(), String> {
    let max_dim = state.gpu.as_ref().map_or(u32::MAX, |g| g.gpu.device.limits().max_texture_dimension_2d);
    let (new_wp, new_hp) = clamped_dims_px(win.size, scale, max_dim);
    state.size = win.size;
    if (new_wp, new_hp) == (state.wp, state.hp) {
        return Ok(());
    }
    state.finish_readbacks(sink)?;
    state.wp = new_wp;
    state.hp = new_hp;
    state.target_rendered_frame = None;
    state.shutter_accum.clear();
    let args = state.args;
    if let Some(g) = state.gpu.as_mut() {
        if let Some(driver) = g.gpu_sink.as_mut() {
            driver.finish_in_flight(&g.gpu.device)?;
        }
        g.target = g.new_target(args, new_wp, new_hp);
        g.readback = None;
        g.alpha = win.transparent.then(|| {
            crate::render::surface_alpha::AlphaSurface::new(&g.gpu.device, g.target_format, (new_wp, new_hp))
        });
    } else if let Some(c) = state.cpu.as_mut() {
        c.resize(win.size, scale, new_wp, new_hp, args)?;
    }
    Ok(())
}

/// Rebinds offscreen GPU capture resources to `win` when a dynamically opened `--window KEY`
/// becomes the capture target mid-run (or reopens after closing).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn rebind_capture_target(
    state: &mut HeadlessLoop<'_>,
    sink: &mut OutputSink<'_>,
    win: &mut HostedWindow,
    args: &Args,
    script: &[Ev],
    timeline: &Timeline,
    scale: f32,
    fps: f64,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    gate_out: Option<&std::path::PathBuf>,
) -> Result<(), String> {
    let new_gpu_sink = if state.gpu.as_ref().is_none_or(|g| g.gpu_sink.is_none()) {
        win.gpu_frame_sink
            .take()
            .map(|gs| super::gpu_sink::GpuSinkDriver::try_new(gs, crate::tooling::record::DEPTH))
            .transpose()?
    } else {
        None
    };
    let new_initial_gpu = win.initial_gpu.take();
    if !sink.has_sink() && let Some(s) = win.frame_sink.take() {
        sink.pending_sink = Some(s);
    }
    let has_comp = win.app.has_compositor();
    state.size = win.size;
    state.transparent = win.transparent;
    state.cpu_first = win.effective_cpu_first();
    state.target_rendered_frame = None;
    state.limits = win.limits;
    state.frame_anim = win.frame_anim;
    state.idle = win.idle;
    state.has_comp = has_comp;
    state.placed.clone_from(&win.placed);
    if let Some(p) = win.early_place.take() { state.early_place = Some(p); }
    state.reports = crate::frame::encoded::FrameReports::with_observability(
        win.on_frame_encoded.take(),
        win.observability.wants_stages(),
        win.observability.observation_slot(),
        Some(&win.key),
    );
    state.reports.set_refresh(Some(fps));
    let need_hard_gpu = new_gpu_sink.is_some()
        || has_comp
        || new_initial_gpu.is_some()
        || args.cpu_boot.is_some();
    let gpu_has_sink = state.gpu.as_ref().is_some_and(|g| g.gpu_sink.is_some());
    if state.gpu.is_none()
        && (need_hard_gpu || (state.cpu.is_some() && state.cpu_first == crate::CpuFirst::Off))
    {
        state.cpu = None;
        state
            .ensure_gpu_with_policy(win.app.as_mut(), new_initial_gpu, new_gpu_sink, true)
            .map_err(super::frame::HeadlessGpuInitError::into_message)?;
        if let Some(g) = state.gpu.as_mut() {
            g.renderer.disarm_damage();
        }
        {
            let rt = win.app.rt_mut();
            rt.set_renderer_kind(crate::RendererKind::Gpu);
            rt.text.atlas.resident_caches.clear();
            rt.text.atlas.resident_cache_tiles.clear();
            rt.invalidate();
        }
        let _ = win.app.frame(0.0);
    } else if cfg!(feature = "cpu-boot")
        && state.gpu.is_some()
        && !need_hard_gpu
        && !gpu_has_sink
        && state.cpu_first == crate::CpuFirst::Only
    {
        state.finish_readbacks(sink)?;
        state.gpu = None;
        let t0 = crate::time::now();
        let (cpu, (new_wp, new_hp)) = super::frame::HeadlessCpu::try_new(win.size, scale, args)?;
        state.wp = new_wp;
        state.hp = new_hp;
        cpu.attach_runtime(win.app.rt_mut());
        let _ = win.app.frame(0.0);
        state.init_ms += t0.elapsed().as_secs_f64() * 1000.0;
        state.cpu = Some(cpu);
    } else if state.gpu.is_none() && state.cpu.is_none() && sink.has_sink() {
        state.ensure_pixel_backend(win.app.as_mut())?;
    } else if let Some(c) = state.cpu.as_mut() {
        let (new_wp, new_hp) = dims_px(win.size, scale);
        state.wp = new_wp;
        state.hp = new_hp;
        c.resize(win.size, scale, new_wp, new_hp, args)?;
        c.forget();
        c.attach_runtime(win.app.rt_mut());
    } else if state.gpu.is_some() {
        state.finish_readbacks(sink)?;
        let (new_wp, new_hp) = {
            let g = state.gpu.as_mut().unwrap();
            if let Some(driver) = g.gpu_sink.as_mut() {
                driver.finish_in_flight(&g.gpu.device)?;
            } else if let Some(driver) = new_gpu_sink {
                g.gpu_sink = Some(driver);
            }
            let max_dim = g.gpu.device.limits().max_texture_dimension_2d;
            clamped_dims_px(win.size, scale, max_dim)
        };
        let plan = super::gpu_sink::resolve_capture_plan(
            state.requested_gpu_format(),
            state.gpu_encode(),
            win.app.rt().srgb_blend(),
        );
        let (new_format, new_srgb) = (plan.render_format, plan.srgb_blend);
        {
            let g = state.gpu.as_ref().unwrap();
            let rt = win.app.rt_mut();
            g.publish_runtime_adapter(rt);
            rt.set_srgb_blend(new_srgb);
        }
        state.wp = new_wp;
        state.hp = new_hp;
        let g = state.gpu.as_mut().unwrap();
        if g.target_format != new_format {
            g.target_format = new_format;
            crate::window::rebuild_renderer_core(&g.gpu.device, &mut g.renderer, new_format, win.app.rt_mut());
        } else {
            g.renderer.attach_text(&mut win.app.rt_mut().text.atlas);
        }
        g.renderer.set_srgb_blend(new_srgb);
        g.target = g.new_target(args, new_wp, new_hp);
        g.readback = None;
        g.alpha = win.transparent.then(|| {
            crate::render::surface_alpha::AlphaSurface::new(&g.gpu.device, new_format, (new_wp, new_hp))
        });
        if let Some((ov, ui)) = g.overlay.as_mut() {
            *ov = crate::input::keycaps::Overlay::try_new(win.size, scale, args.keys, args.keys_theme, args.pointer)?;
            ov.set_srgb_blend(new_srgb);
            ui.set_format(&g.gpu.device, new_format);
        }
    } else {
        let (new_wp, new_hp) = dims_px(win.size, scale);
        state.wp = new_wp;
        state.hp = new_hp;
    }
    state.shutter_accum.clear();
    state.has_video = sink.rebind((state.wp, state.hp))?;
    state.has_sink = sink.has_sink();
    if state.trace.is_none() && let Some(p) = &args.trace {
        let mut tr = Trace::try_open(p, win.size, fps, scale)?;
        tr.all = args.trace_all;
        win.app.rt_mut().frame.enable_trace_channels(true);
        win.app.rt_mut().scene.store_mut().audit_retargets(true);
        state.trace = Some(Box::new(tr));
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    if state.gate.is_none() && gate_out.is_some() {
        state.gate = Some(Box::new(win.app.new_gate(fps)));
    }
    publish_run(args, script, timeline, scale, win.size);
    Ok(())
}

/// Prints the end-of-run frame timing summary, compositor summary, and unexecuted open_url /
/// open_path requests across all hosted windows.
#[doc(hidden)] pub fn report_run_summary(
    state: &mut HeadlessLoop<'_>,
    pool: &mut WindowPool,
    fps: f64,
    frames: usize,
    last_frame: usize,
    wall: crate::time::Instant,
) -> Result<(), String> {
    if frames > 0 {
        let wall = wall.elapsed().as_secs_f64();
        eprintln!("rune: {} frames in {wall:.2} s wall ({:.1} frames/s)", last_frame + 1, (last_frame + 1) as f64 / wall);
    }
    if let Some(line) = state.settle_summary.timeout_summary_line() {
        eprintln!("{line}");
    }
    let loop_checked = state.loop_check.report();
    let q = |v: &mut Vec<f64>, p: f64| {
        // `total_cmp` ties are bit-identical, so the unstable sort yields the same order.
        rune_core::sort::small_sort_unstable_by(v, |a, b| a.total_cmp(b).is_lt());
        if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * p).round() as usize] }
    };
    if !state.cpu_ms.is_empty() {
        let mut sorted = state.cpu_ms.clone();
        #[cfg(feature = "frame-profile")]
        state.profile.report();
        let steady: Vec<f64> = state.cpu_ms.iter().skip(1).copied().collect();
        let mean = if steady.is_empty() { state.cpu_ms[0] } else { steady.iter().sum::<f64>() / steady.len() as f64 };
        let cap = &pool.windows[pool.capture.unwrap()];
        eprintln!(
            "rune: {} frames at {fps} fps, gpu init {:.1} ms, first frame {:.2} ms, frame cpu mean {mean:.3} ms p50 {:.3} p95 {:.3} max {:.3}, {} instances",
            state.cpu_ms.len(),
            state.init_ms,
            state.cpu_ms[0],
            q(&mut sorted, 0.5),
            q(&mut sorted, 0.95),
            q(&mut sorted, 1.0),
            cap.app.rt().instances.len()
        );
        let budget_ms = 1000.0 / fps;
        eprintln!(
            "rune: frame cpu p99 {:.3} ms, over budget {} of {} frames after the first ({budget_ms:.2} ms a frame at {fps} fps)",
            q(&mut sorted, 0.99),
            steady.iter().filter(|ms| **ms > budget_ms).count(),
            steady.len()
        );
        let (a50, a95) = (q(&mut state.anim_ms, 0.5), q(&mut state.anim_ms, 0.95));
        let (r50, r95) = (q(&mut state.rest_ms, 0.5), q(&mut state.rest_ms, 0.95));
        eprintln!(
            "rune: animating frames {} (cpu p50 {a50:.3} p95 {a95:.3} ms), at-rest frames {} (the window draws none; forced cpu p50 {r50:.3} p95 {r95:.3} ms), layout nodes {}, glyphs {}",
            state.anim_ms.len(),
            state.rest_ms.len(),
            cap.app.rt().stats.layout_nodes,
            cap.app.rt().stats.glyphs
        );
    }
    for w in &mut pool.windows {
        if let Some(g) = state.gpu.as_ref() && let Some(s) = w.app.compositor_summary(&g.gpu.device) {
            eprintln!("{s}");
        }
        for url in w.app.rt_mut().host.take_url_requests() {
            eprintln!("rune: open_url {url} (headless: not opened)");
        }
        for req in w.app.rt_mut().host.take_path_requests() {
            eprintln!("rune: {} {} (headless: not opened)", req.action.verb(), req.path.display());
        }
        for path in w.app.rt_mut().host.take_quick_look_requests() {
            eprintln!("rune: quick_look_path {} (headless: not previewed)", path.display());
        }
        for req in w.app.rt_mut().host.take_open_with_requests() {
            let paths: Vec<_> = req.paths.iter().map(|p| p.display().to_string()).collect();
            eprintln!(
                "rune: open_paths_with {} [{}] (headless: not opened)",
                req.application.display(),
                paths.join(", "),
            );
        }
    }
    loop_checked
}
