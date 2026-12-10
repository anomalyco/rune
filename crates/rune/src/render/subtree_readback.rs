//! Non-blocking GPU offscreen rendering and async staging readback for isolated element
//! subtrees (`Tx::capture_subtree`).
//!
//! Ownership boundary: the runtime owns capture requests, request IDs, key lookup, size-limit
//! validation, completion delivery, and cancellation (`runtime::subtree_capture`). This module
//! accepts only prepared [`SubtreeCapture`] payloads and returns `(request_id, result)` pairs
//! (including device-loss failures) for the host to schedule and deliver.

use std::sync::{Arc, Mutex};

use super::{
    ElementShaderDraw, Gpu, Instance, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR,
    Renderer,
};

/// Isolated paint stream for a single keyed element subtree, translated so its top-left sits at
/// `(0, 0)` in a `size` (device pixels) transparent target.
pub(crate) struct SubtreeCapture {
    pub(crate) instances: Vec<Instance>,
    pub(crate) size: (u32, u32),
    pub(crate) srgb_blend: bool,
    pub(crate) fade_stops: [f32; 2],
    pub(crate) font_smoothing: crate::text::FontSmoothing,
    pub(crate) has_surfaces: bool,
    pub(crate) element_shaders: Vec<ElementShaderDraw>,
    pub(crate) layer_masks: Vec<LayerMaskDraw>,
    pub(crate) layer_motion_blurs: Vec<LayerMotionBlurDraw>,
    pub(crate) layer_scroll_fade_blurs: Vec<LayerScrollFadeBlurDraw>,
}

/// A completed or immediately failed subtree capture paired with its runtime-owned request ID.
pub(crate) type SubtreeReadbackResult = (u64, Result<crate::Pixels, String>);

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
    pub(crate) fn is_empty(&self) -> bool {
        self.in_flight.is_empty()
    }

    /// Encodes isolated offscreen GPU renders and staging copies for each prepared `(id, capture)`
    /// pair, arming non-blocking `map_async` callbacks that call `wake` when ready.
    ///
    /// Returns any immediate `(id, Err(...))` failures (e.g. if the GPU device is lost or a
    /// capture's size violates `renderer.max_texture_dim()`) so the host can resolve them in the
    /// same turn and schedule a redraw right away.
    #[must_use]
    pub(crate) fn submit(
        &mut self,
        gpu: &Gpu,
        renderer: &mut Renderer,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        prepared: &[(u64, SubtreeCapture)],
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Vec<SubtreeReadbackResult> {
        let mut immediate = Vec::new();
        let max_dim = renderer.max_texture_dim();
        for (id, capture) in prepared {
            if gpu.is_lost() {
                immediate.push((*id, Err("GPU device lost".into())));
                continue;
            }
            let (w, h) = capture.size;
            if w == 0 || h == 0 {
                immediate.push((*id, Err("subtree capture has zero size".into())));
                continue;
            }
            if w > max_dim || h > max_dim {
                immediate.push((
                    *id,
                    Err(format!("subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}")),
                ));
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
                images,
                atlas,
                capture,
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
            gpu.queue.on_submitted_work_done(wake_done);
            self.in_flight.push(InFlightCapture { id: *id, readback, bgra, srgb_target, status });
        }
        immediate
    }

    /// Non-blockingly polls in-flight GPU subtree readbacks, harvesting every completed buffer
    /// into straight-alpha sRGB [`Pixels`](crate::Pixels) and returning all finished
    /// `(request_id, result)` pairs (including `"GPU device lost"` failures on device loss).
    #[must_use]
    pub(crate) fn poll(
        &mut self,
        device: Option<&wgpu::Device>,
        gpu_lost: bool,
    ) -> Vec<SubtreeReadbackResult> {
        if self.in_flight.is_empty() {
            return Vec::new();
        }
        if gpu_lost
            || device.is_some_and(|device| {
                matches!(
                    rune_gpu::health::poll(device, wgpu::PollType::Poll),
                    Err(rune_gpu::health::PollFailed::Lost)
                )
            })
        {
            return self
                .in_flight
                .drain(..)
                .map(|item| (item.id, Err("GPU device lost".into())))
                .collect();
        }
        let mut completed = Vec::new();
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
            completed.push((item.id, outcome));
        }
        completed
    }

    /// Drains all in-flight captures as failed `(request_id, Err(reason))` results (e.g. device
    /// teardown or fallback off GPU). Unstarted pending requests remain owned by the runtime and
    /// are cancelled separately by the host.
    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn fail_all(&mut self, reason: &str) -> Vec<SubtreeReadbackResult> {
        self.in_flight
            .drain(..)
            .map(|item| (item.id, Err(reason.to_owned())))
            .collect()
    }
}

impl Renderer {
    /// Maximum supported 2D texture side length in device pixels (clamped to at least 1).
    #[inline]
    pub(crate) fn max_texture_dim(&self) -> u32 {
        self.max_texture_dim.max(1)
    }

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
        let prev_shaders = std::mem::take(&mut self.layers.pending_shaders);
        let prev_masks = std::mem::take(&mut self.layers.pending_masks);
        let prev_motion_blurs = std::mem::take(&mut self.layers.pending_motion_blurs);
        let prev_lcd = self.lcd_frame;
        let prev_sync = self.layers.sync_element_shaders;

        self.layers.sync_element_shaders = true;
        self.set_srgb_blend(capture.srgb_blend);
        self.set_fade_stops(capture.fade_stops);
        self.set_element_shaders(&capture.element_shaders);
        self.set_layer_masks(&capture.layer_masks);
        self.set_layer_motion_blurs(&capture.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&capture.layer_scroll_fade_blurs);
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
        self.layers.pending_shaders = prev_shaders;
        self.layers.pending_masks = prev_masks;
        self.layers.pending_motion_blurs = prev_motion_blurs;
        self.lcd_frame = prev_lcd;
        self.layers.sync_element_shaders = prev_sync;
        self.uploads.forget_instances();

        readback
    }

    /// Synchronously renders a prepared [`SubtreeCapture`] on the GPU into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels). Public runtime entry point: `Renderer::capture_subtree_pixels`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn capture_prepared_subtree_pixels(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut crate::text::Atlas,
        capture: &SubtreeCapture,
    ) -> Result<crate::Pixels, String> {
        let (w, h) = capture.size;
        if w == 0 || h == 0 {
            return Err("subtree capture has zero size".into());
        }
        let max_dim = self.max_texture_dim();
        if w > max_dim || h > max_dim {
            return Err(format!(
                "subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}"
            ));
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
            images,
            atlas,
            capture,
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
