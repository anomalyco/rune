use super::super::*;
#[cfg(not(target_arch = "wasm32"))]
use super::TimingPool;
use super::damage::TrackedSurfaceDraw;
use super::{Prepared, SurfaceRenderer};
use bytemuck::{Pod, Zeroable};
use rune_core::Blend;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    viewport: [f32; 4],
    node: [f32; 4],
    image: [f32; 4],
    radii: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
    // format (0 RGB [BGRA/Rgba16Float], 1 NV12 video, 2 NV12 full, 3 P010 video, 4 P010 full),
    // matrix+gamut+invert flags (bit 0 BT.709, bit 1 Display P3, bit 2 BT.2020 matrix, bit 3 BT.2020 gamut, bit 6 Smart Invert),
    // transfer (0/1 lin sRGB/BT.709, 2/3 srgb_blend sRGB/BT.709, 4/5 lin/srgb Linear, 6/7 lin/srgb PQ, 8/9 lin/srgb HLG),
    // alpha.
    color: [f32; 4],
    // Exact mapping flag, source dimensions, horizontal mirror flag.
    sampling: [f32; 4],
    // `Orient`: centred upright to centred buffer coordinates.
    orient: [f32; 4],
    // [content_edr, target_edr, src_max_pq, dst_max_pq] for PQ/HLG BT.2390 EETF tone mapping.
    hdr: [f32; 4],
    // Clean-aperture crop rectangle [x, y, width, height] in coded buffer pixels.
    crop: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Uniforms>() == 176);
    assert!(std::mem::offset_of!(Uniforms, viewport) == 0);
    assert!(std::mem::offset_of!(Uniforms, node) == 16);
    assert!(std::mem::offset_of!(Uniforms, image) == 32);
    assert!(std::mem::offset_of!(Uniforms, radii) == 48);
    assert!(std::mem::offset_of!(Uniforms, clip) == 64);
    assert!(std::mem::offset_of!(Uniforms, fade) == 80);
    assert!(std::mem::offset_of!(Uniforms, color) == 96);
    assert!(std::mem::offset_of!(Uniforms, sampling) == 112);
    assert!(std::mem::offset_of!(Uniforms, orient) == 128);
    assert!(std::mem::offset_of!(Uniforms, hdr) == 144);
    assert!(std::mem::offset_of!(Uniforms, crop) == 160);
};

pub(super) const UNIFORM_BYTES: usize = std::mem::size_of::<Uniforms>();

#[inline]
fn is_float_target(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgba32Float
    )
}

pub(super) fn color_uniform(
    format: Format,
    color: ColorInfo,
    srgb_blend: bool,
    opacity: f32,
) -> [f32; 4] {
    let invert = if opacity.is_sign_negative() {
        SURFACE_FLAG_INVERT as f32
    } else {
        0.0
    };
    [
        match format {
            Format::Bgra | Format::Rgba16Float => 0.0,
            Format::Nv12Video => 1.0,
            Format::Nv12Full => 2.0,
            Format::P010Video => 3.0,
            Format::P010Full => 4.0,
        },
        match color.matrix {
            Matrix::Bt601 => 0.0,
            Matrix::Bt709 => 1.0,
            Matrix::Bt2020 => 4.0,
        } + match color.gamut {
            ColorGamut::DisplayP3 => 2.0,
            ColorGamut::Bt2020 => 8.0,
            _ => 0.0,
        } + invert,
        match (srgb_blend, color.transfer) {
            (false, Transfer::Srgb) => 0.0,
            (false, Transfer::Bt709) => 1.0,
            (true, Transfer::Srgb) => 2.0,
            (true, Transfer::Bt709) => 3.0,
            (false, Transfer::Linear) => 4.0,
            (true, Transfer::Linear) => 5.0,
            (false, Transfer::Pq) => 6.0,
            (true, Transfer::Pq) => 7.0,
            (false, Transfer::Hlg) => 8.0,
            (true, Transfer::Hlg) => 9.0,
        },
        opacity.abs(),
    ]
}

/// Tracks the uniform bytes last uploaded to `Prepared::uniform` alongside the
/// `Staging::lost()` counter at upload time so identical frames skip redundant GPU writes
/// while staying coherent with `SurfaceRenderer::target` viewport updates and dropped staging
/// encoders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UniformCache {
    bytes: Option<[u8; UNIFORM_BYTES]>,
    staging_lost: u64,
}

impl UniformCache {
    pub(super) const fn initialized(bytes: [u8; UNIFORM_BYTES], staging_lost: u64) -> Self {
        Self {
            bytes: Some(bytes),
            staging_lost,
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.bytes = None;
    }

    /// Returns `true` when `next` must be written to the GPU uniform buffer.
    pub(super) fn update_full(&mut self, next: [u8; UNIFORM_BYTES], staging_lost: u64) -> bool {
        if self.bytes.as_ref() == Some(&next) && self.staging_lost == staging_lost {
            return false;
        }
        self.bytes = Some(next);
        self.staging_lost = staging_lost;
        true
    }

    /// Updates the leading 16-byte `viewport` slice written by `SurfaceRenderer::target`,
    /// returning `true` when those bytes must be uploaded. When `staging_lost` grew since the
    /// last full upload, keeps the prior `staging_lost` so the next `update_full` still resends
    /// bytes `16..UNIFORM_BYTES`.
    pub(super) fn update_viewport(&mut self, viewport: [u8; 16], staging_lost: u64) -> bool {
        let Some(bytes) = &mut self.bytes else {
            return true;
        };
        if self.staging_lost == staging_lost && bytes[..16] == viewport {
            return false;
        }
        bytes[..16].copy_from_slice(&viewport);
        true
    }
}

/// Bind groups a draw keeps for textures it may show again (a video decoder's ring).
const KEPT_BINDS: usize = 8;

fn write_uniform(
    staging: Option<&rune_staging::Staging>,
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    data: &[u8],
    #[cfg(test)] writes: &std::sync::atomic::AtomicUsize,
) {
    #[cfg(test)]
    writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match staging {
        Some(s) => s.write_buffer(buffer, 0, data),
        None => queue.write_buffer(buffer, 0, data),
    }
}

/// One white pixel for the hole a picture on a layer of its own shows through (macOS): the hole
/// takes the picture's place, and importing the picture too would keep its frame from its producer.
fn stand_in(device: &wgpu::Device, queue: &wgpu::Queue) -> Arc<super::Imported> {
    let descriptor = wgpu::TextureDescriptor {
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        ..super::descriptor(1, 1, wgpu::TextureFormat::Rgba8Unorm)
    };
    let texture = device.create_texture(&descriptor);
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None };
    queue.write_texture(texture.as_image_copy(), &[255; 4], layout, texture.size());
    let (format, color) = (Format::Bgra, ColorInfo::default());
    let white = Source::Bytes(ByteFrame::new(1, 1, format, color, [vec![255; 4], Vec::new()]));
    let cpu = crate::frame::FrameStorageKind::Cpu;
    Arc::new(super::Imported {
        frame: Arc::new(Frame::from_source(0, white, [1, 1], format, color, None, Orient::UP, cpu)),
        textures: [texture.clone(), texture],
        reusable: false,
        _lease: None,
        #[cfg(target_arch = "wasm32")]
        owned: None,
    })
}

impl SurfaceRenderer {
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: &[SurfaceDraw],
        viewport: (u32, u32),
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            *self.queries_used.get_mut() = false;
            // Release an unsubmitted preparation before acquiring its replacement. Submitted
            // slots stay leased by their completion callbacks, including the deferred resolve.
            self.queries = None;
            // GPU times only for a surface someone watches: resolving them costs a submission a frame.
            if draws.iter().any(|d| d.surface.observed()) {
                self.queries = self.timing_pool.as_ref().and_then(TimingPool::take);
            }
        }
        self.importer.prepare_retain(draws);
        let extras = self.staging.get_or_insert_with(Default::default);
        extras.byte_rings.retain(|key| {
            draws.iter().any(|d| d.surface.key() == key) || self.importer.has_cached_key(key)
        });
        // Keep uniforms/bindings on unchanged frames. The source is latched here, after scene build.
        let staging_lost = extras
            .staging
            .as_ref()
            .map_or(0, rune_staging::Staging::lost);
        let mut tracked = Vec::with_capacity(draws.len());
        let mut count = 0;
        for d in draws {
            let Some((frame, mirrored, revision, byte_delta)) = d.surface.latest_draw_snapshot()
            else {
                let key = d.surface.key();
                self.importer.remove_for_draw(key);
                self.staging
                    .as_deref_mut()
                    .expect("initialized")
                    .byte_rings
                    .remove(key);
                continue;
            };
            if d.rect[2] <= 0.0 || d.rect[3] <= 0.0 {
                continue;
            }
            let key = d.surface.key();
            let punched = self.punched.contains(&key) && self.punch.iter().any(|(f, _)| *f == self.punch_format);
            // On Windows the clip's frame is the decoder's either way.
            let hole = (punched && cfg!(target_os = "macos")).then(|| frame.meta.display.display_size());
            let imported = if hole.is_some() {
                self.importer.remove_for_draw(key);
                let imported = self.stand_in.get_or_insert_with(|| stand_in(device, queue));
                Ok(Some((Arc::clone(imported), revision, None)))
            } else {
                let ex = self.staging.as_deref_mut().expect("initialized");
                self.importer.import_for_draw_with_pool(
                    queue,
                    ex.staging.as_ref(),
                    &mut ex.byte_rings,
                    &d.surface,
                    frame,
                    revision,
                    byte_delta.as_ref(),
                )
            };
            let Ok(Some((imported, imported_revision, retired_tex))) = imported else {
                continue;
            };
            if let Some(retired) = &retired_tex {
                for p in &mut self.draws {
                    p.binds.retain(|(tex, _, _)| &tex[0] != retired);
                }
            }
            let f = &imported.frame;
            let display = f.meta.display;
            let upright = hole.unwrap_or_else(|| display.display_size());
            let crop = display.crop();
            let image = super::super::place::image_rect(d.rect, upright, d.fit, d.place);
            let filter = d.filter;
            let sampler = match filter {
                ImageFilter::Linear => &self.sampler,
                ImageFilter::Nearest => &self.sampler_nearest,
            };
            let exact = display.sample_aspect().is_square()
                && (image[2] - upright[0] as f32).abs() < 0.001
                && (image[3] - upright[1] as f32).abs() < 0.001
                && (image[0] - image[0].round()).abs() < 0.001
                && (image[1] - image[1].round()).abs() < 0.001;
            // Under Nearest, zero source dimensions keep `video.wgsl`'s tap count at 1x1 so
            // downscaling also point-samples once at mip level 0 instead of averaging taps.
            let sampling_dims = match filter {
                ImageFilter::Linear => [crop.width as f32, crop.height as f32],
                ImageFilter::Nearest => [0.0, 0.0],
            };
            let u = Uniforms {
                viewport: [viewport.0 as f32, viewport.1 as f32, 0.0, 0.0],
                node: d.rect,
                image,
                radii: d.radii,
                clip: d.clip,
                fade: d.fade,
                color: color_uniform(f.format, f.color, self.srgb_blend, d.opacity),
                sampling: [
                    if exact { 1.0 } else { 0.0 },
                    sampling_dims[0],
                    sampling_dims[1],
                    if mirrored { 1.0 } else { 0.0 },
                ],
                orient: f.orient.0.map(f32::from),
                hdr: hdr::hdr_uniform(
                    f.color.transfer,
                    f.hdr_peak_nits,
                    if !self.srgb_blend && is_float_target(self.format) {
                        self.edr_headroom
                    } else {
                        1.0
                    },
                ),
                crop: display.crop_pixel_rect(),
            };
            let uniform_bytes: [u8; UNIFORM_BYTES] = bytemuck::cast(u);
            // The same draw with a new picture keeps its uniform buffer, and its bind group too
            // when the picture is in textures it bound before with the same filter.
            if let Some(p) = self.draws.get_mut(count).filter(|p| {
                p.surface.key() == d.surface.key() || Arc::ptr_eq(&p.imported, &imported)
            }) {
                *p.drawn.get_mut() = false;
                #[cfg(target_os = "macos")]
                {
                    *p.wait_encoded.get_mut() = false;
                }
                let staging_ref = self.staging.as_deref().and_then(|e| e.staging.as_ref());
                if p.uniform_cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .update_full(uniform_bytes, staging_lost)
                {
                    write_uniform(
                        staging_ref,
                        queue,
                        &p.uniform,
                        &uniform_bytes,
                        #[cfg(test)]
                        &self.uniform_writes,
                    );
                }
                let prev_filter = p.filter;
                let textures_changed = !Arc::ptr_eq(&p.imported, &imported)
                    && p.imported.textures != imported.textures;
                if prev_filter != filter || textures_changed {
                    let same_stream = p.imported.frame.size == imported.frame.size
                        && p.imported.frame.format == imported.frame.format
                        && std::mem::discriminant(&p.imported.frame.source)
                            == std::mem::discriminant(&imported.frame.source);
                    if !same_stream {
                        p.binds.clear();
                    }
                    let next_bind = if same_stream && imported.reusable {
                        p.binds
                            .iter()
                            .position(|(t, flt, _)| *flt == filter && *t == imported.textures)
                            .and_then(|i| p.binds.remove(i))
                            .map(|entry| entry.2)
                            .unwrap_or_else(|| {
                                bind_group(
                                    device,
                                    &self.layout,
                                    sampler,
                                    &p.uniform,
                                    &imported.textures,
                                )
                            })
                    } else {
                        bind_group(
                            device,
                            &self.layout,
                            sampler,
                            &p.uniform,
                            &imported.textures,
                        )
                    };
                    let prev_exported = self
                        .staging
                        .as_deref()
                        .is_some_and(|e| e.byte_rings.is_exported(key, &p.imported.textures[0]));
                    let old = std::mem::replace(&mut p.bind, next_bind);
                    if same_stream && p.imported.reusable && !prev_exported {
                        p.binds
                            .push_back((p.imported.textures.clone(), prev_filter, old));
                        if p.binds.len() > KEPT_BINDS {
                            p.binds.pop_front();
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                if !Arc::ptr_eq(&p.imported, &imported) {
                    if p.surface.key() == key
                        && *p.submitted.get_mut()
                        && let Source::PixelBuffer(b) = &p.imported.frame.source
                        && let Some(guard) = b.release_guard()
                    {
                        self.importer.defer_evicted(&guard);
                        p.superseded
                            .get_mut()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(guard);
                    }
                    *p.submitted.get_mut() = false;
                }
                p.imported = imported;
                p.before = d.before_instance;
                p.surface = d.surface.clone();
                p.filter = filter;
            } else {
                let uniform = rune_staging::OwnedBuffer::from(device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("video node"),
                    contents: &uniform_bytes,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                }));
                let bind = bind_group(device, &self.layout, sampler, &uniform, &imported.textures);
                let p = Prepared {
                    drawn: std::sync::atomic::AtomicBool::new(false),
                    #[cfg(target_os = "macos")]
                    wait_encoded: std::sync::atomic::AtomicBool::new(false),
                    #[cfg(target_os = "macos")]
                    submitted: std::sync::atomic::AtomicBool::new(false),
                    #[cfg(target_os = "macos")]
                    superseded: std::sync::Mutex::new(Vec::new()),
                    before: d.before_instance,
                    bind,
                    uniform,
                    uniform_cache: std::sync::Mutex::new(UniformCache::initialized(
                        uniform_bytes,
                        staging_lost,
                    )),
                    imported,
                    surface: d.surface.clone(),
                    filter,
                    binds: std::collections::VecDeque::new(),
                    punch: false,
                    isolated: std::sync::atomic::AtomicBool::new(false),
                };
                if count < self.draws.len() {
                    let old = std::mem::replace(&mut self.draws[count], p);
                    #[cfg(target_os = "macos")]
                    release_superseded(&mut self.importer, old);
                    #[cfg(not(target_os = "macos"))]
                    drop(old);
                } else {
                    self.draws.push(p);
                }
            }
            let p = &mut self.draws[count];
            p.punch = punched;
            *p.isolated.get_mut() = false;
            let effective_delta = (imported_revision == revision)
                .then_some(byte_delta)
                .flatten();
            tracked.push(TrackedSurfaceDraw::from_prepared(
                key,
                count,
                d,
                &p.imported.frame,
                imported_revision,
                mirrored,
                punched,
                image,
                exact,
                viewport,
                effective_delta,
            ));
            count += 1;
        }
        #[cfg(target_os = "macos")]
        for old in self.draws.drain(count..) {
            release_superseded(&mut self.importer, old);
        }
        #[cfg(not(target_os = "macos"))]
        self.draws.truncate(count);
        #[cfg(not(target_arch = "wasm32"))]
        for (key, err) in self
            .importer
            .finish_prepare(Some(queue), Some(&self.completion))
        {
            if let Some(d) = draws.iter().find(|d| d.surface.key() == key) {
                d.surface.set_error(Some(err));
            }
            self.importer.remove_for_draw(key);
            if let Some(ex) = self.staging.as_deref_mut() {
                ex.byte_rings.remove(key);
            }
            self.draws.retain(|p| p.surface.key() != key);
            tracked.retain(|t| t.key != key);
        }
        let should_trim = {
            let ex = self.staging.get_or_insert_with(Default::default);
            let quiet = ex
                .damage
                .update(tracked, self.srgb_blend, self.edr_headroom, viewport);
            if quiet && !self.draws.is_empty() {
                ex.quiet_prepares = ex.quiet_prepares.saturating_add(1);
                ex.quiet_prepares == 180
            } else {
                ex.quiet_prepares = 0;
                false
            }
        };
        if should_trim {
            self.trim_unused();
        }
    }

    /// Encodes producer acquire-fence waits onto `encoder` ahead of the first pass sampling any
    /// prepared or direct-imported frame (Rune's native Metal backend on macOS; idempotent per
    /// frame, no-op when no fence is attached or on queue-wait backends).
    pub fn encode_waits(&self, encoder: &mut wgpu::CommandEncoder) {
        #[cfg(target_os = "macos")]
        {
            let mut seen: Vec<usize> = Vec::new();
            for p in &self.draws {
                if p.wait_encoded.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                let ptr = Arc::as_ptr(&p.imported.frame).addr();
                if seen.contains(&ptr) {
                    p.wait_encoded
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                if let Source::PixelBuffer(b) = &p.imported.frame.source
                    && b.encode_native_wait(encoder)
                {
                    p.wait_encoded
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    seen.push(ptr);
                }
            }
        }
        self.importer.encode_waits(encoder);
    }

    pub fn len(&self) -> usize {
        self.draws.len()
    }
    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }
    #[doc(hidden)]
    pub fn draws_nothing(&self) -> bool {
        self.draws.is_empty() && !self.importer.has_pending_submit()
    }

    /// Include this in the containing render pass for hardware GPU timing.
    /// Submit that encoder through [`Self::submit`] before the next [`Self::prepare`].
    /// Plain `Queue::submit` does not retain the timing slot and may let it be reused
    /// while the recorded pass is still in flight.
    pub fn timestamp_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.draws.is_empty() {
                return None;
            }
            self.queries.as_ref().map(|slot| {
                self.queries_used
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                wgpu::RenderPassTimestampWrites {
                    query_set: &slot.pool.queries,
                    beginning_of_pass_write_index: Some(slot.start),
                    end_of_pass_write_index: Some(slot.start + 1),
                }
            })
        }
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    /// Whether the last frame drew surface `key` inside an isolated layer, where a punch
    /// can't reach the window; None when it didn't draw it.
    pub fn drew_isolated(&self, key: usize) -> Option<bool> {
        self.draws
            .iter()
            .find(|d| d.surface.key() == key)
            .map(|d| d.isolated.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Draws `index` in the window's own pass: punched out when asked, else as any other.
    #[doc(hidden)]
    pub fn draw_main(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        index: usize,
        format: wgpu::TextureFormat,
        blend: Blend,
    ) {
        let punch = self.draws[index]
            .punch
            .then(|| self.punch.iter().find(|(f, _)| *f == format).map(|(_, p)| p))
            .flatten();
        match punch {
            Some(punch) => {
                self.draws[index]
                    .drawn
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                pass.set_pipeline(punch);
                pass.set_bind_group(0, &self.draws[index].bind, &[]);
                pass.draw(0..4, 0..1);
            }
            None => self.draw_blended(pass, index, format, blend),
        }
    }

    /// Draws `index` inside an isolated layer.
    #[doc(hidden)]
    pub fn draw_isolated(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        index: usize,
        format: wgpu::TextureFormat,
        blend: Blend,
    ) {
        self.draws[index]
            .isolated
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.draw_blended(pass, index, format, blend);
    }

    pub fn before_instance(&self, index: usize) -> u32 {
        self.draws[index].before
    }
    /// Reproject one draw into a bounded layer without moving its screen-space clip or UVs.
    #[doc(hidden)]
    pub fn target(&self, queue: &wgpu::Queue, index: usize, bounds: [f32; 4]) {
        let viewport: [u8; 16] = bytemuck::cast([bounds[2], bounds[3], bounds[0], bounds[1]]);
        let staging_ref = self.staging_handle();
        let staging_lost = staging_ref.map_or(0, rune_staging::Staging::lost);
        let p = &self.draws[index];
        if p.uniform_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update_viewport(viewport, staging_lost)
        {
            write_uniform(
                staging_ref,
                queue,
                &p.uniform,
                &viewport,
                #[cfg(test)]
                &self.uniform_writes,
            );
        }
    }
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, index: usize) {
        self.draw_format(pass, index, self.format);
    }
    #[doc(hidden)]
    pub fn draw_format(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        index: usize,
        format: wgpu::TextureFormat,
    ) {
        self.draw_blended(pass, index, format, Blend::SourceOver);
    }
    #[doc(hidden)]
    pub fn draw_blended(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        index: usize,
        format: wgpu::TextureFormat,
        blend: Blend,
    ) {
        self.draws[index]
            .drawn
            .store(true, std::sync::atomic::Ordering::Relaxed);
        pass.set_pipeline(if blend == Blend::PlusLighter {
            let (f, pipeline) = self.additive.as_ref().expect("prepared dissolve surface");
            assert_eq!(*f, format);
            pipeline
        } else if format == self.format {
            &self.pipeline
        } else {
            &self
                .extra
                .iter()
                .find(|(f, _)| *f == format)
                .expect("SurfaceRenderer::add_format first")
                .1
        });
        pass.set_bind_group(0, &self.draws[index].bind, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(target_os = "macos")]
fn release_superseded(importer: &mut super::SurfaceImporter, mut old: Prepared) {
    let guards = std::mem::take(old.superseded.get_mut().unwrap_or_else(|e| e.into_inner()));
    for guard in &guards {
        importer.note_evicted_guard(guard);
    }
    drop(guards);
    drop(old);
}

fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    uniform: &wgpu::Buffer,
    textures: &[wgpu::Texture; 2],
) -> wgpu::BindGroup {
    let view0 = textures[0].create_view(&Default::default());
    let view1 = (textures[0] != textures[1]).then(|| textures[1].create_view(&Default::default()));
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("video frame"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view0),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(view1.as_ref().unwrap_or(&view0)),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod abi_tests {
    use super::Uniforms;

    #[test]
    fn wgsl_video_uniforms_layout_matches_rust() {
        use wgpu::naga::{
            TypeInner,
            front::wgsl,
            proc::Layouter,
            valid::{Capabilities, ValidationFlags, Validator},
        };

        let source = include_str!("../video.wgsl");
        let module =
            wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .expect("validate video.wgsl");
        let mut layouter = Layouter::default();
        layouter.update(module.to_ctx()).expect("layout video.wgsl");

        let (handle, ty) = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("Uniforms"))
            .expect("WGSL struct Uniforms not found");
        assert_eq!(
            layouter[handle].size as usize,
            std::mem::size_of::<Uniforms>()
        );
        let TypeInner::Struct { members, span } = &ty.inner else {
            panic!("Uniforms is not a struct")
        };
        assert_eq!(*span as usize, std::mem::size_of::<Uniforms>());
        let expected: &[(&str, usize)] = &[
            ("viewport", std::mem::offset_of!(Uniforms, viewport)),
            ("node", std::mem::offset_of!(Uniforms, node)),
            ("image", std::mem::offset_of!(Uniforms, image)),
            ("radii", std::mem::offset_of!(Uniforms, radii)),
            ("clip", std::mem::offset_of!(Uniforms, clip)),
            ("fade", std::mem::offset_of!(Uniforms, fade)),
            ("color", std::mem::offset_of!(Uniforms, color)),
            ("sampling", std::mem::offset_of!(Uniforms, sampling)),
            ("orient", std::mem::offset_of!(Uniforms, orient)),
            ("hdr", std::mem::offset_of!(Uniforms, hdr)),
            ("crop", std::mem::offset_of!(Uniforms, crop)),
        ];
        assert_eq!(members.len(), expected.len());
        for (member, &(field, offset)) in members.iter().zip(expected) {
            assert_eq!(member.name.as_deref(), Some(field), "Uniforms.{field} name");
            assert_eq!(member.offset as usize, offset, "Uniforms.{field} offset");
        }
    }
}
