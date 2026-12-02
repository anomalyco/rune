//! Non-blocking GPU offscreen rendering and async staging readback for isolated element
//! subtrees (`Tx::capture_subtree`).

use std::sync::{Arc, Mutex};

use super::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};
use crate::runtime::SubtreeCapture;
use crate::runtime::RuntimeCore;

/// One GPU subtree capture awaiting its non-blocking `map_async` readback completion.
struct InFlightCapture {
    id: u64,
    readback: rune_staging::Readback,
    bgra: bool,
    srgb_target: bool,
    status: Arc<Mutex<Option<Result<(), String>>>>,
}

/// Non-blocking queue of in-flight GPU subtree captures owned by a live host (window, overlay, or
/// web GPU canvas).
#[derive(Default)]
pub(crate) struct SubtreeReadbackQueue {
    in_flight: Vec<InFlightCapture>,
}

impl SubtreeReadbackQueue {
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.in_flight.is_empty()
    }

    /// Takes every pending `Tx::capture_subtree` request from `rt`, encodes isolated offscreen
    /// GPU renders and staging copies for each, and arms non-blocking `map_async` callbacks that
    /// call `wake` when ready.
    ///
    /// Returns `true` if any request was resolved immediately (e.g. unmounted key or zero size),
    /// so the caller knows to schedule a redraw right away.
    pub(crate) fn submit(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> bool {
        if !rt.has_pending_subtree_captures() {
            return false;
        }
        let requests = rt.take_subtree_captures();
        let mut resolved_now = false;
        for (id, key) in requests {
            if gpu.is_lost() {
                rt.resolve_subtree_capture(id, Err("GPU device lost".into()));
                resolved_now = true;
                continue;
            }
            let capture = match rt.prepare_subtree_capture(&key) {
                Ok(c) => c,
                Err(err) => {
                    rt.resolve_subtree_capture(id, Err(err));
                    resolved_now = true;
                    continue;
                }
            };
            let (w, h) = capture.size;
            let max_dim = renderer.max_texture_dim.max(1);
            if w > max_dim || h > max_dim {
                rt.resolve_subtree_capture(
                    id,
                    Err(format!("element {key:?} ({w}x{h}) exceeds GPU max texture size {max_dim}")),
                );
                resolved_now = true;
                continue;
            }
            let target_format = renderer.subtree_target_format(capture.srgb_blend);
            let bgra = matches!(
                target_format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
            );
            let srgb_target = target_format.is_srgb();
            let readback = renderer.render_subtree_to_readback(
                &gpu.device,
                &gpu.queue,
                &mut rt.images,
                &mut rt.text.atlas,
                &capture,
                target_format,
            );
            let status: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
            let slot = status.clone();
            let wake_map = wake.clone();
            readback.buffer().slice(..).map_async(wgpu::MapMode::Read, move |res| {
                *crate::sync::lock_unpoisoned(&slot) =
                    Some(res.map_err(|e| format!("GPU readback failed: {e}")));
                wake_map();
            });
            let wake_done = wake.clone();
            gpu.queue.on_submitted_work_done(move || wake_done());
            self.in_flight.push(InFlightCapture { id, readback, bgra, srgb_target, status });
        }
        resolved_now
    }

    /// Non-blockingly polls in-flight GPU subtree readbacks, harvesting every completed buffer
    /// into straight-alpha sRGB [`Pixels`](crate::Pixels) and delivering it to `rt`.
    ///
    /// Returns `true` if at least one capture completed (or failed) so the host requests a redraw.
    pub(crate) fn poll(
        &mut self,
        device: Option<&wgpu::Device>,
        gpu_lost: bool,
        rt: &mut RuntimeCore,
    ) -> bool {
        if self.in_flight.is_empty() {
            return false;
        }
        if gpu_lost
            || device.is_some_and(|device| {
                matches!(
                    rune_gpu::health::poll(device, wgpu::PollType::Poll),
                    Err(rune_gpu::health::PollFailed::Lost)
                )
            })
        {
            for item in self.in_flight.drain(..) {
                rt.resolve_subtree_capture(item.id, Err("GPU device lost".into()));
            }
            return true;
        }
        let mut completed = false;
        let mut i = 0;
        while i < self.in_flight.len() {
            let ready = crate::sync::lock_unpoisoned(&self.in_flight[i].status).take();
            let Some(res) = ready else {
                i += 1;
                continue;
            };
            let item = self.in_flight.remove(i);
            let outcome = match res {
                Ok(()) => match item.readback.try_take_mapped() {
                    Some(mut rgba) => {
                        super::surface_alpha::premul_to_straight_rgba(
                            &mut rgba,
                            item.bgra,
                            item.srgb_target,
                        );
                        let pixels = crate::Pixels::new();
                        pixels.set(item.readback.width(), item.readback.height(), rgba);
                        Ok(pixels)
                    }
                    None => Err("GPU readback buffer was not mapped".into()),
                },
                Err(err) => Err(err),
            };
            rt.resolve_subtree_capture(item.id, outcome);
            completed = true;
        }
        completed
    }

    /// Fails all in-flight captures with `reason` (e.g. device teardown or fallback off GPU).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn fail_all(&mut self, rt: &mut RuntimeCore, reason: &str) {
        for item in self.in_flight.drain(..) {
            rt.resolve_subtree_capture(item.id, Err(reason.to_owned()));
        }
        rt.cancel_pending_subtree_captures(reason);
    }
}

impl Renderer {
    /// Picks an 8-bit render-target format compatible with `srgb_blend`, preferring the renderer's
    /// own format when it already matches so no extra pipeline is compiled.
    pub(crate) fn subtree_target_format(&self, srgb_blend: bool) -> wgpu::TextureFormat {
        if srgb_blend {
            match self.format {
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm => self.format,
                _ => OFFSCREEN_FORMAT,
            }
        } else {
            match self.format {
                wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb => {
                    self.format
                }
                _ => OFFSCREEN_FORMAT_LINEAR,
            }
        }
    }

    /// Renders an isolated `SubtreeCapture` into a fresh transparent `target_format` texture,
    /// copies it into a newly allocated `rune_staging::Readback` buffer, and submits on `queue`.
    ///
    /// Restores the renderer's per-frame settings and invalidates its cached instance diff so the
    /// live window's next frame uploads cleanly without clobbering partial-frame damage state.
    pub(crate) fn render_subtree_to_readback(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        capture: &SubtreeCapture,
        target_format: wgpu::TextureFormat,
    ) -> rune_staging::Readback {
        let (w, h) = capture.size;
        self.add_format(device, target_format);

        let prev_srgb = self.srgb_blend;
        let prev_fade_stops = self.fade_stops;
        let prev_springs = self.springs.take();
        let prev_spring_instances = self.spring_instances;
        let prev_lcd = self.lcd_frame;

        self.set_srgb_blend(capture.srgb_blend);
        self.set_fade_stops(capture.fade_stops);
        self.uploads.forget_instances();
        self.upload_images(device, queue, images);
        let byte_source = capture.srgb_blend
            && matches!(
                target_format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            );
        self.prepare_with_precision(device, queue, atlas, &capture.instances, (w, h), byte_source);
        // Transparent subtree captures always render grayscale text (never subpixel LCD blending).
        self.lcd_frame = false;
        if self.layer_stats().targets > 0 {
            self.add_format(device, target_format);
        }

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("subtree capture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let readback = rune_staging::Readback::new(device, "subtree capture readback", w, h, 4);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("subtree capture"),
        });
        self.encode_layers(&mut encoder);
        self.draw_target_range_with(
            &mut encoder,
            &view,
            target_format,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            0..self.count,
            &mut |_, _| {},
        );
        readback.copy_from(&mut encoder, &texture);
        self.submit(queue, encoder);

        self.set_srgb_blend(prev_srgb);
        self.set_fade_stops(prev_fade_stops);
        self.springs = prev_springs;
        self.spring_instances = prev_spring_instances;
        self.lcd_frame = prev_lcd;
        self.uploads.forget_instances();

        readback
    }

    /// Synchronously captures the isolated element subtree named `key` from `rt` on the GPU into
    /// straight-alpha sRGB [`Pixels`](crate::Pixels) at `rt`'s physical scale.
    ///
    /// Supports all GPU-only features (layer blur, arbitrary rotation, linear blending). Call
    /// [`Runtime::frame`](crate::Runtime::frame) before capturing. For live windowed apps, prefer
    /// [`Tx::capture_subtree`](crate::Tx::capture_subtree) which reads back asynchronously without
    /// blocking the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture_subtree_pixels<S: 'static>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rt: &mut crate::Runtime<S>,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        let core = rt.core_mut();
        let capture = core.prepare_subtree_capture(key)?;
        let (w, h) = capture.size;
        let max_dim = self.max_texture_dim.max(1);
        if w > max_dim || h > max_dim {
            return Err(format!("element {key:?} ({w}x{h}) exceeds GPU max texture size {max_dim}"));
        }
        let target_format = self.subtree_target_format(capture.srgb_blend);
        let bgra = matches!(
            target_format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        let srgb_target = target_format.is_srgb();
        let readback = self.render_subtree_to_readback(
            device,
            queue,
            &mut core.images,
            &mut core.text.atlas,
            &capture,
            target_format,
        );
        let Some(mut rgba) = readback.try_read(device) else {
            return Err("GPU readback failed or device was lost".into());
        };
        super::surface_alpha::premul_to_straight_rgba(&mut rgba, bgra, srgb_target);
        let pixels = crate::Pixels::new();
        pixels.set(w, h, rgba);
        Ok(pixels)
    }
}
