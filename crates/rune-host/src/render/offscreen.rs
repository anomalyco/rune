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

    /// Releases resting GPU pools via `give_back`, prunes evicted `resident_cache_tiles` entries,
    /// and invalidates retained paint output when an out-of-sight (`all`) rest evicts any resident
    /// `El::cache` layer so the next visible frame re-emits previously elided primitives.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn give_back_runtime(&mut self, rt: &mut crate::runtime::RuntimeCore, all: bool) -> bool {
        let caches_before = rt.text.atlas.resident_caches.len();
        let tiles_before = rt.text.atlas.resident_cache_tiles.len();
        let released_damage = self.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        let evicted = {
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
            atlas.resident_caches.len() != caches_before
                || atlas.resident_cache_tiles.len() != tiles_before
        };
        if all && evicted {
            rt.invalidate_rendered_text();
        }
        released_damage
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
        self.set_dither(rt.dither());
        self.set_element_shaders(rt.element_shaders());
        self.set_layer_masks(rt.layer_masks());
        self.set_layer_motion_blurs(rt.layer_motion_blurs());
        self.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        self.set_layer_drop_shadows(rt.layer_drop_shadows());
        self.set_layer_render_effects(rt.layer_render_effects());
        self.set_backdrop_filters(rt.backdrop_filters());
        self.set_backdrop_blur_batching(rt.backdrop_blur_batching());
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
        self.capture_subtree_paint_pixels(
            device,
            queue,
            &mut core.images,
            &mut core.text.atlas,
            &capture,
        )
    }
}

/// Per-frame timing summary returned by [`super::Renderer::render_instances_to_offscreen_timed`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffscreenFrameReport {
    /// Rendered target width in device pixels.
    pub width: u32,
    /// Rendered target height in device pixels.
    pub height: u32,
    /// CPU time spent preparing instances, encoding the command buffer, and submitting it, in
    /// milliseconds.
    pub cpu_record_ms: f64,
    /// GPU duration measured via timestamp queries, in milliseconds, or `None` when no timer was
    /// supplied, the adapter lacks `TIMESTAMP_QUERY`, or the resolved tick pair was invalid.
    pub gpu_ms: Option<f64>,
}

/// Readback pixels and timing report from a single window-free offscreen frame.
#[derive(Clone, Debug, PartialEq)]
pub struct OffscreenFrame {
    /// Tightly packed pixel bytes (`width * height * bytes_per_pixel`) when the target has a
    /// readback buffer ([`Offscreen::has_readback`]), or empty otherwise.
    pub pixels: Vec<u8>,
    /// Per-frame CPU record and GPU timestamp query timings.
    pub report: OffscreenFrameReport,
}

/// Converts a resolved `[begin, end]` GPU timestamp tick pair into milliseconds, returning `None`
/// when ticks are reversed, both zero, equal to the `u64::MAX` error sentinel, or `period_ns` is
/// not finite and positive.
#[doc(hidden)]
#[inline]
pub fn decode_offscreen_timestamp_ms(begin: u64, end: u64, period_ns: f32) -> Option<f64> {
    if end >= begin
        && (begin != 0 || end != 0)
        && begin != u64::MAX
        && end != u64::MAX
        && period_ns.is_finite()
        && period_ns > 0.0
    {
        let ms = (end - begin) as f64 * f64::from(period_ns) / 1e6;
        (ms.is_finite() && ms >= 0.0).then_some(ms)
    } else {
        None
    }
}

/// Reusable 2-slot GPU timestamp query helper for window-free offscreen rendering.
///
/// On Metal, query resolution is deferred to a follow-up command buffer after the render
/// submission finishes so Apple Silicon counter resolves cannot race the final fragment sample.
#[cfg(not(target_arch = "wasm32"))]
pub struct OffscreenTimer {
    queries: rune_gpu::QuerySet,
    resolve: rune_gpu::Buffer,
    read: rune_gpu::Buffer,
    period_ns: f32,
    inside_encoders: bool,
    deferred_resolve: bool,
}

#[cfg(not(target_arch = "wasm32"))]
fn create_offscreen_timer_read_buffer(device: &rune_gpu::Device) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("rune-offscreen-timestamps-read"),
        size: 16,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

#[cfg(not(target_arch = "wasm32"))]
impl OffscreenTimer {
    /// Allocates a 2-slot timestamp query set and staging buffers when `device` supports
    /// `Features::TIMESTAMP_QUERY` and `queue` reports a finite positive timestamp period.
    pub fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Option<Self> {
        let features = device.features();
        if !features.contains(rune_gpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let period_ns = queue.get_timestamp_period();
        if !period_ns.is_finite() || period_ns <= 0.0 {
            return None;
        }
        let inside_encoders = features.contains(rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let deferred_resolve = device.adapter_info().backend == rune_gpu::Backend::Metal;
        let queries = device.create_query_set(&rune_gpu::QuerySetDescriptor {
            label: Some("rune-offscreen-timestamps"),
            ty: rune_gpu::QueryType::Timestamp,
            count: 2,
        });
        let resolve = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("rune-offscreen-timestamps-resolve"),
            size: 16,
            usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = create_offscreen_timer_read_buffer(device);
        Some(Self {
            queries,
            resolve,
            read,
            period_ns,
            inside_encoders,
            deferred_resolve,
        })
    }

    /// Returns `true` when this timer brackets the full frame with encoder-level timestamps
    /// (`Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`), capturing offscreen layer passes as well as
    /// the final pass.
    #[inline]
    pub fn supports_inside_encoders(&self) -> bool {
        self.inside_encoders
    }

    /// Returns `true` when query resolution is deferred until after the render submission
    /// completes (Metal).
    #[inline]
    pub fn needs_deferred_resolve(&self) -> bool {
        self.deferred_resolve
    }

    fn pass_writes(&self) -> rune_gpu::RenderPassTimestampWrites<'_> {
        rune_gpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    fn resolve_into(&self, encoder: &mut rune_gpu::CommandEncoder) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
    }

    fn resolve_and_read_ms(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
    ) -> Option<f64> {
        if self.deferred_resolve {
            if rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).is_err() {
                return None;
            }
            let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                label: Some("rune-offscreen-timestamps-resolve"),
            });
            self.resolve_into(&mut encoder);
            queue.submit([encoder.finish()]);
        }
        let map_status = std::sync::Arc::new(std::sync::Mutex::new(None));
        let map_slot = std::sync::Arc::clone(&map_status);
        let slice = self.read.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, move |res| {
            *crate::sync::lock_unpoisoned(&map_slot) = Some(res);
        });
        let poll_ok =
            rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).is_ok();
        let map_result = crate::sync::lock_unpoisoned(&map_status).take();
        let is_mapped = matches!(map_result, Some(Ok(())));
        let should_read = poll_ok && is_mapped;
        let ticks = if should_read {
            slice.get_mapped_range().ok().and_then(|data| {
                let bytes: &[u8] = &data;
                let begin: [u8; 8] = bytes.get(0..8)?.try_into().ok()?;
                let end: [u8; 8] = bytes.get(8..16)?.try_into().ok()?;
                Some([u64::from_le_bytes(begin), u64::from_le_bytes(end)])
            })
        } else {
            None
        };
        if is_mapped {
            self.read.unmap();
        }
        if !should_read {
            self.read = create_offscreen_timer_read_buffer(device);
        }
        let [begin, end] = ticks?;
        decode_offscreen_timestamp_ms(begin, end, self.period_ns)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl super::Renderer {
    /// Renders a raw [`super::Instance`] slice directly into `target` without an `App` or
    /// `Runtime`, records CPU encode/submit time and optional GPU timestamp query duration, and
    /// reads back tightly packed pixels when `target` owns a readback buffer.
    ///
    /// Upload any referenced images and configure per-frame layer sidecars on `self` before
    /// calling this method.
    #[allow(clippy::too_many_arguments)]
    pub fn render_instances_to_offscreen_timed(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
        atlas: &mut crate::text::Atlas,
        instances: &[super::Instance],
        clear: [f32; 4],
        timer: Option<&mut OffscreenTimer>,
    ) -> OffscreenFrame {
        let size = (target.width, target.height);
        let record_start = crate::time::now();
        self.core
            .prepare_offscreen_instances(device, queue, atlas, instances, size);
        let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("rune-offscreen-timed"),
        });
        if let Some(t) = timer.as_deref()
            && t.supports_inside_encoders()
        {
            encoder.write_timestamp(&t.queries, 0);
            self.draw(&mut encoder, &target.view, clear);
            encoder.write_timestamp(&t.queries, 1);
        } else {
            let timestamps = timer.as_deref().map(OffscreenTimer::pass_writes);
            self.draw_timed(&mut encoder, &target.view, clear, timestamps);
        }
        target.copy(&mut encoder);
        if let Some(t) = timer.as_deref()
            && !t.needs_deferred_resolve()
        {
            t.resolve_into(&mut encoder);
        }
        let _ = self.submit(queue, encoder);
        self.sync_confirmed_tiled_residency(atlas);
        let elapsed_ms = record_start.elapsed().as_secs_f64() * 1000.0;
        let cpu_record_ms = if elapsed_ms.is_finite() && elapsed_ms >= 0.0 {
            elapsed_ms
        } else {
            0.0
        };
        let gpu_ms = timer.and_then(|t| t.resolve_and_read_ms(device, queue));
        let pixels = if target.has_readback() {
            target.read(device)
        } else {
            Vec::new()
        };
        OffscreenFrame {
            pixels,
            report: OffscreenFrameReport {
                width: size.0,
                height: size.1,
                cpu_record_ms,
                gpu_ms,
            },
        }
    }
}

/// Maximum device-pixel dimension per side for a synchronously rendered `DragImage::el` picture.
/// Matches the strictest desktop drag-icon cap (X11's 2048 px / 16 MiB RGBA).
#[cfg(not(target_arch = "wasm32"))]
const MAX_DRAG_EL_DIM: u32 = 2048;

/// Resolves a deferred `DragImage::el` into a raster PNG `DragImage` using `rt`'s fonts, `Env`,
/// and `scale`, rendering on `gpu` when available and falling back to the CPU painter otherwise.
///
/// Already-raster images are cloned unchanged. Returns `None` if a deferred element is missing,
/// lays out to zero size, or cannot be rendered (so callers fall back to the element snapshot).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn resolve_drag_image(
    image: &rune_transfer::drag_out::DragImage,
    rt: &mut crate::runtime::RuntimeCore,
    source_bounds: [f32; 4],
    scale: f32,
    gpu: Option<(&super::Gpu, &mut super::Renderer)>,
) -> Option<rune_transfer::drag_out::DragImage> {
    let Some(handle) = image.deferred() else {
        return Some(image.clone());
    };
    let root = rune_el::drag_image::take_or_clone(handle)?;
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { rt.env.scale };
    let max_dim = gpu
        .as_ref()
        .map_or(MAX_DRAG_EL_DIM, |(_, r)| r.max_texture_dim().min(MAX_DRAG_EL_DIM));
    crate::el::used::mark_subtree_capture();
    let capture = rt
        .prepare_detached_drag_capture(
            root,
            image.points(),
            [source_bounds[2], source_bounds[3]],
            scale,
            max_dim,
        )
        .ok()?;
    let gpu_pixels = gpu.and_then(|(gpu, renderer)| {
        renderer
            .capture_subtree_paint_pixels(
                &gpu.device,
                &gpu.queue,
                &mut rt.images,
                &mut rt.text.atlas,
                &capture,
            )
            .ok()
    });
    let pixels = match gpu_pixels {
        Some(px) => px,
        None => crate::runtime::host_hooks::paint_prepared_subtree_pixels(
            &capture,
            "drag_image",
            &mut rt.text.atlas,
            &rt.images,
        )
        .ok()?,
    };
    let (w, h, png) = pixels.with_rgba(|w, h, rgba| {
        rune_transfer::drag_out::encode_png(w, h, rgba).map(|png| (w, h, png))
    })??;
    Some(image.with_rendered_png(png, (w as f32 / scale, h as f32 / scale)))
}

/// Takes a queued `Tx::set_drag_image` replacement and resolves any deferred `DragImage::el` into
/// a raster PNG `DragImage`. Leaves the request queued while an armed `drag_out_request` has not
/// yet started its OS session so `start_pending_drag_out` applies it after creating the session.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn take_resolved_drag_image(
    rt: &mut crate::runtime::RuntimeCore,
    scale: f32,
    gpu: Option<(&super::Gpu, &mut super::Renderer)>,
) -> Option<rune_transfer::drag_out::DragImage> {
    if rt.pointer.drag_out_request.is_some() {
        return None;
    }
    let (image, bounds) = rt.take_drag_image_request()?;
    resolve_drag_image(&image, rt, bounds, scale, gpu)
}

/// Resolves a deferred `DragImage::el` attached to `item` in place, clearing it if rendering
/// yields `None` (such as a zero-sized `El`) so the host falls back to the element snapshot.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn resolve_drag_item_image(
    item: &mut rune_transfer::drag_out::DragItem,
    rt: &mut crate::runtime::RuntimeCore,
    source_bounds: [f32; 4],
    scale: f32,
    gpu: Option<(&super::Gpu, &mut super::Renderer)>,
) {
    if !item.drag_image().is_some_and(rune_transfer::drag_out::DragImage::is_deferred) {
        return;
    }
    let resolved = item
        .drag_image()
        .and_then(|img| resolve_drag_image(img, rt, source_bounds, scale, gpu));
    item.set_image(resolved);
}
