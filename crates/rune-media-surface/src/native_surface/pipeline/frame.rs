use super::super::*;
#[cfg(not(target_arch = "wasm32"))]
use super::TimingPool;
use super::damage::{TrackedSurfaceDraw, insert_draw_slot};
use super::{Prepared, PreparedBinding, SurfaceRenderer};
use rune_core::Blend;
use rune_gpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    viewport: [f32; 4],
    node: [f32; 4],
    image: [f32; 4],
    radii: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
    // format (0 RGB [BGRA/Rgba16Float], 1 NV12 video, 2 NV12 full, 3 P010 video, 4 P010 full),
    // matrix+gamut+alpha+invert flags (bit 0 BT.709, bit 1 Display P3, bit 2 BT.2020 matrix, bit 3 BT.2020 gamut, bit 4 premultiplied alpha, bit 6 Smart Invert),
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

impl Uniforms {
    #[inline]
    const fn to_words(&self) -> [u32; 44] {
        [
            self.viewport[0].to_bits(), self.viewport[1].to_bits(), self.viewport[2].to_bits(), self.viewport[3].to_bits(),
            self.node[0].to_bits(), self.node[1].to_bits(), self.node[2].to_bits(), self.node[3].to_bits(),
            self.image[0].to_bits(), self.image[1].to_bits(), self.image[2].to_bits(), self.image[3].to_bits(),
            self.radii[0].to_bits(), self.radii[1].to_bits(), self.radii[2].to_bits(), self.radii[3].to_bits(),
            self.clip[0].to_bits(), self.clip[1].to_bits(), self.clip[2].to_bits(), self.clip[3].to_bits(),
            self.fade[0], self.fade[1], self.fade[2], self.fade[3],
            self.color[0].to_bits(), self.color[1].to_bits(), self.color[2].to_bits(), self.color[3].to_bits(),
            self.sampling[0].to_bits(), self.sampling[1].to_bits(), self.sampling[2].to_bits(), self.sampling[3].to_bits(),
            self.orient[0].to_bits(), self.orient[1].to_bits(), self.orient[2].to_bits(), self.orient[3].to_bits(),
            self.hdr[0].to_bits(), self.hdr[1].to_bits(), self.hdr[2].to_bits(), self.hdr[3].to_bits(),
            self.crop[0].to_bits(), self.crop[1].to_bits(), self.crop[2].to_bits(), self.crop[3].to_bits(),
        ]
    }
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

/// Whether `rect` (`[x, y, w, h]`), intersected with `clip` (`[x0, y0, x1, y1]`) and `viewport`
/// (`[vx, vy, vw, vh]`), covers a non-empty area (`width > 0` and `height > 0`).
#[inline]
pub(super) fn surface_draw_visible(rect: [f32; 4], clip: [f32; 4], viewport: [f32; 4]) -> bool {
    if !rect.iter().all(|v| v.is_finite())
        || !clip.iter().all(|v| v.is_finite())
        || !viewport.iter().all(|v| v.is_finite())
        || rect[2] <= 0.0
        || rect[3] <= 0.0
        || viewport[2] <= 0.0
        || viewport[3] <= 0.0
    {
        return false;
    }
    let x0 = rect[0].max(clip[0]).max(viewport[0]);
    let y0 = rect[1].max(clip[1]).max(viewport[1]);
    let x1 = (rect[0] + rect[2]).min(clip[2]).min(viewport[0] + viewport[2]);
    let y1 = (rect[1] + rect[3]).min(clip[3]).min(viewport[1] + viewport[3]);
    x1 > x0 && y1 > y0
}

/// Color-flag bit in `video.wgsl` (`u.color.y`) marking RGB frames whose channels are already
/// premultiplied by alpha in their encoded transfer space (e.g. CoreVideo `PremultipliedAlpha`).
pub(super) const COLOR_FLAG_PREMULTIPLIED: u32 = 16;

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
        format.shader_code() as f32,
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
    bytes: [u8; UNIFORM_BYTES],
    dirty: bool,
    staging_lost: u64,
}

impl UniformCache {
    pub(super) const fn initialized(bytes: [u8; UNIFORM_BYTES], staging_lost: u64) -> Self {
        Self { bytes, dirty: false, staging_lost }
    }

    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Returns `true` when `next` must be written to the GPU uniform buffer.
    pub(super) fn update_full(&mut self, next: [u8; UNIFORM_BYTES], staging_lost: u64) -> bool {
        if !self.dirty && self.bytes == next && self.staging_lost == staging_lost {
            return false;
        }
        self.bytes = next;
        self.dirty = false;
        self.staging_lost = staging_lost;
        true
    }

    /// Updates the leading 16-byte `viewport` slice written by `SurfaceRenderer::target`,
    /// returning `true` when those bytes must be uploaded. When `staging_lost` grew since the
    /// last full upload, keeps the prior `staging_lost` so the next `update_full` still resends
    /// bytes `16..UNIFORM_BYTES`.
    pub(super) fn update_viewport(&mut self, viewport: [u8; 16], staging_lost: u64) -> bool {
        if !self.dirty && self.staging_lost == staging_lost && self.bytes[..16] == viewport {
            return false;
        }
        self.bytes[..16].copy_from_slice(&viewport);
        true
    }
}

/// Bind groups a draw keeps for textures it may show again (a video decoder's ring).
const KEPT_BINDS: usize = 8;

fn create_uniform_buffer(device: &rune_gpu::Device, contents: &[u8]) -> rune_staging::OwnedBuffer {
    rune_staging::OwnedBuffer::from(device.create_buffer_init(&rune_gpu::util::BufferInitDescriptor {
        label: Some("video node"),
        contents,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
    }))
}

const UNENCODED_EPOCH: u64 = u64::MAX;

#[inline]
const fn should_replace_uniform(encoded_epoch: u64, submit_epoch: u64, uniform_changed: bool) -> bool {
    encoded_epoch == submit_epoch && uniform_changed
}

fn write_uniform(
    staging: Option<&rune_staging::Staging>,
    queue: &rune_gpu::Queue,
    buffer: &rune_gpu::Buffer,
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

impl SurfaceRenderer {
    #[inline]
    fn current_submit_epoch(&self) -> u64 {
        self.staging.as_deref().map_or(0, |e| e.damage.submit_epoch())
    }

    #[inline]
    fn bind_and_draw(&self, pass: &mut rune_gpu::RenderPass<'_>, index: usize) {
        let p = &self.draws[index];
        let epoch = self.current_submit_epoch();
        p.drawn.store(true, std::sync::atomic::Ordering::Relaxed);
        let binding = p.binding.lock().unwrap_or_else(|e| e.into_inner());
        p.uniform_encoded_epoch.store(epoch, std::sync::atomic::Ordering::Relaxed);
        pass.set_bind_group(0, &binding.bind, &[]);
        drop(binding);
        self.record_sampled_surface(index);
        pass.draw(0..4, 0..1);
    }

    pub fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &[SurfaceDraw],
        viewport: (u32, u32),
    ) {
        self.prepare_with_overrides(device, queue, draws, viewport, None);
    }

    /// Like [`Self::prepare`], optionally substituting a pre-rendered GPU texture per draw.
    #[doc(hidden)]
    pub fn prepare_with_overrides(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &[SurfaceDraw],
        viewport: (u32, u32),
        mut overrides: Option<&mut super::SurfaceOverrideFn<'_>>,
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
        if !draws.is_empty() {
            self.ensure_format(device, self.target_format);
        }
        let effective_headroom =
            hdr::effective_headroom(self.target_format, self.srgb_blend, self.edr_headroom);
        let use_live_keys = draws.len() > super::LIVE_KEY_SET_THRESHOLD;
        let (staging_lost, submit_epoch, mut tracked) = {
            let extras = self.staging.get_or_insert_with(Default::default);
            let live_keys = if use_live_keys {
                extras.live_keys.clear();
                extras.live_keys.extend(draws.iter().map(|d| d.surface.key()));
                Some(&extras.live_keys)
            } else {
                None
            };
            self.importer.prepare_retain(draws, live_keys);
            let importer = &self.importer;
            extras.byte_rings.retain(|key| {
                super::key_in_draws(draws, live_keys, key) || importer.has_cached_key(key)
            });
            // Keep uniforms/bindings on unchanged frames. The source is latched here, after scene build.
            let staging_lost = extras.staging.as_ref().map_or(0, rune_staging::Staging::lost);
            (staging_lost, extras.damage.submit_epoch(), extras.damage.take_scratch(draws.len()))
        };
        let mut slot_index_built = false;
        let mut count = 0;
        for (draw_idx, d) in draws.iter().enumerate() {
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
            let allow_direct_ycbcr = overrides.is_none();
            let imported = {
                let ex = self.staging.as_deref_mut().expect("initialized");
                self.importer.import_for_draw_with_pool(
                    queue,
                    ex.staging.as_ref(),
                    &mut ex.byte_rings,
                    &d.surface,
                    frame,
                    revision,
                    byte_delta.as_ref(),
                    allow_direct_ycbcr,
                )
            };
            let Ok(Some((imported, imported_revision, retired_tex))) = imported else {
                continue;
            };
            if let Some(retired) = &retired_tex {
                for p in &mut self.draws {
                    p.binding.get_mut().unwrap_or_else(|e| e.into_inner()).binds.retain(|(tex, _, _)| &tex[0] != retired);
                }
            }
            let ov = overrides.as_deref_mut().and_then(|cb| {
                cb(&d.surface, &ImportedSurface { imported: imported.clone(), mirrored, revision: imported_revision })
            });
            let meta = super::post::SampledMeta::resolve(&imported.frame, mirrored, ov.as_ref());
            let ov_planes = ov.as_ref().map(|o| [o.texture.clone(), o.texture.clone()]);
            let sample_textures = ov_planes.as_ref().unwrap_or(&imported.textures);
            let ov_tex = ov.map(|o| o.texture);
            let has_override = ov_tex.is_some();
            let upright = meta.upright;
            let image = super::super::place::image_rect(d.rect, upright, d.fit, d.place);
            let filter = d.filter;
            let sampler = match filter { ImageFilter::Linear => &self.sampler, ImageFilter::Nearest => &self.sampler_nearest };
            let exact = meta.square_sar
                && (image[2] - upright[0] as f32).abs() < 0.001
                && (image[3] - upright[1] as f32).abs() < 0.001
                && (image[0] - image[0].round()).abs() < 0.001
                && (image[1] - image[1].round()).abs() < 0.001;
            // Under Nearest, zero source dimensions keep `video.wgsl`'s tap count at 1x1 so
            // downscaling also point-samples once at mip level 0 instead of averaging taps.
            #[cfg(target_os = "android")]
            let active_ycbcr = if has_override { None } else { imported.ycbcr.as_ref() };
            #[cfg(target_os = "android")]
            let ycbcr_layout = match active_ycbcr {
                Some(ycbcr) => {
                    let cache = self.ycbcr_pipelines.get_mut().unwrap_or_else(|e| e.into_inner());
                    let res = cache
                        .layout_for(device, ycbcr)
                        .and_then(|l| cache.pipeline_for(device, ycbcr, self.target_format, Blend::SourceOver).map(|_| l));
                    match res {
                        Ok(l) => Some(l),
                        Err(err) => {
                            d.surface.set_error(Some(err));
                            continue;
                        }
                    }
                }
                None => None,
            };
            #[cfg(not(target_os = "android"))]
            let ycbcr_layout: Option<rune_gpu::BindGroupLayout> = None;
            let sampling_dims = {
                #[cfg(target_os = "android")]
                if active_ycbcr.is_some() {
                    android::abi::ycbcr_sampling_dims(meta.crop_size, filter == ImageFilter::Nearest)
                } else {
                    match filter { ImageFilter::Linear => meta.crop_size, ImageFilter::Nearest => [0.0, 0.0] }
                }
                #[cfg(not(target_os = "android"))]
                match filter {
                    ImageFilter::Linear => meta.crop_size,
                    ImageFilter::Nearest => [0.0, 0.0],
                }
            };
            let crop_uniform = {
                #[cfg(target_os = "android")]
                if active_ycbcr.is_some() {
                    android::abi::normalize_ycbcr_crop(meta.crop_px, imported.frame.size)
                } else {
                    meta.crop_px
                }
                #[cfg(not(target_os = "android"))]
                { meta.crop_px }
            };
            let u = Uniforms {
                viewport: [viewport.0 as f32, viewport.1 as f32, 0.0, 0.0],
                node: d.rect,
                image,
                radii: d.radii,
                clip: d.clip,
                fade: d.fade,
                color: {
                    let mut c = color_uniform(meta.format, meta.color, self.srgb_blend, d.opacity);
                    #[cfg(target_os = "android")]
                    if let Some(ycbcr) = active_ycbcr {
                        c[0] = if ycbcr.opaque_alpha { 1.0 } else { 0.0 };
                    }
                    if meta.premultiplied_alpha {
                        c[1] += COLOR_FLAG_PREMULTIPLIED as f32;
                    }
                    c
                },
                sampling: [
                    if exact { 1.0 } else { 0.0 },
                    sampling_dims[0],
                    sampling_dims[1],
                    if meta.mirrored { 1.0 } else { 0.0 },
                ],
                orient: meta.orient,
                hdr: hdr::hdr_uniform(meta.color.transfer, meta.hdr_peak_nits, effective_headroom),
                crop: crop_uniform,
            };
            let uniform_bytes: [u8; UNIFORM_BYTES] = bytemuck::cast(u.to_words());
            // The same draw with a new picture keeps its uniform buffer, and its bind group too
            // when the picture is in textures it bound before with the same filter.
            let matched = self.staging.as_deref_mut().expect("initialized").slot_index.match_slot(
                &mut slot_index_built,
                &self.draws,
                count,
                (key, Arc::as_ptr(&imported).addr()),
                |p| (p.surface.key(), Arc::as_ptr(&p.imported).addr()),
            );
            if let Some(rel) = matched {
                if rel > 0 {
                    self.draws.swap(count, count + rel);
                    if slot_index_built {
                        self.staging.as_deref_mut().expect("initialized").slot_index.on_swap(count, count + rel);
                    }
                }
                let p = &mut self.draws[count];
                *p.drawn.get_mut() = false;
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                { *p.wait_encoded.get_mut() = false; }
                let binding = p.binding.get_mut().unwrap_or_else(|e| e.into_inner());
                let uniform_changed = binding.uniform_cache.update_full(uniform_bytes, staging_lost);
                if should_replace_uniform(*p.uniform_encoded_epoch.get_mut(), submit_epoch, uniform_changed) {
                    binding.uniform = create_uniform_buffer(device, &uniform_bytes);
                    binding.bind = make_bind_group(device, &self.layout, ycbcr_layout.as_ref(), sampler, &binding.uniform, sample_textures);
                    binding.binds.clear();
                    *p.uniform_encoded_epoch.get_mut() = UNENCODED_EPOCH;
                } else {
                    if uniform_changed {
                        let staging_ref = self.staging.as_deref().and_then(|e| e.staging.as_ref());
                        write_uniform(
                            staging_ref, queue, &binding.uniform, &uniform_bytes,
                            #[cfg(test)] &self.uniform_writes,
                        );
                    }
                    let prev_filter = p.filter;
                    let textures_changed = super::post::textures_changed(&p.imported, p.override_tex.as_ref(), &imported, ov_tex.as_ref());
                    if prev_filter != filter || textures_changed {
                        let same_stream = p.override_tex.is_none()
                            && !has_override
                            && p.imported.frame.size == imported.frame.size
                            && p.imported.frame.format == imported.frame.format
                            && p.imported.ycbcr_id() == imported.ycbcr_id()
                            && std::mem::discriminant(&p.imported.frame.source) == std::mem::discriminant(&imported.frame.source);
                        if !same_stream { binding.binds.clear(); }
                        let next_bind = if same_stream && imported.reusable {
                            binding.binds
                                .iter()
                                .position(|(t, flt, _)| *flt == filter && *t == imported.textures)
                                .and_then(|i| binding.binds.remove(i))
                                .map(|entry| entry.2)
                                .unwrap_or_else(|| make_bind_group(device, &self.layout, ycbcr_layout.as_ref(), sampler, &binding.uniform, sample_textures))
                        } else {
                            make_bind_group(device, &self.layout, ycbcr_layout.as_ref(), sampler, &binding.uniform, sample_textures)
                        };
                        let prev_exported = self.staging.as_deref().is_some_and(|e| e.byte_rings.is_exported(key, &p.imported.textures[0]));
                        let old = std::mem::replace(&mut binding.bind, next_bind);
                        if same_stream && p.imported.reusable && !prev_exported {
                            binding.binds.push_back((p.imported.textures.clone(), prev_filter, old));
                            if binding.binds.len() > KEPT_BINDS { binding.binds.pop_front(); }
                        }
                    }
                }
                if p.surface.key() != d.surface.key() { p.surface_id = d.surface.id(); }
                p.imported = imported;
                p.override_tex = ov_tex;
                p.before = d.before_instance;
                p.surface = d.surface.clone();
                p.filter = filter;
            } else {
                let uniform = create_uniform_buffer(device, &uniform_bytes);
                let bind = make_bind_group(device, &self.layout, ycbcr_layout.as_ref(), sampler, &uniform, sample_textures);
                let p = Prepared {
                    drawn: std::sync::atomic::AtomicBool::new(false),
                    #[cfg(any(target_os = "macos", target_os = "ios"))]
                    wait_encoded: std::sync::atomic::AtomicBool::new(false),
                    before: d.before_instance,
                    binding: std::sync::Mutex::new(PreparedBinding {
                        bind,
                        uniform,
                        uniform_cache: UniformCache::initialized(uniform_bytes, staging_lost),
                        binds: std::collections::VecDeque::new(),
                    }),
                    imported,
                    override_tex: ov_tex,
                    surface: d.surface.clone(),
                    surface_id: d.surface.id(),
                    rect: d.rect,
                    clip: d.clip,
                    visible: std::sync::atomic::AtomicBool::new(false),
                    filter,
                    uniform_encoded_epoch: std::sync::atomic::AtomicU64::new(UNENCODED_EPOCH),
                    punch: false,
                    isolated: std::sync::atomic::AtomicBool::new(false),
                };
                let last = self.draws.len();
                let keep_displaced = count < last && super::key_in_draws(
                    &draws[draw_idx + 1..],
                    self.staging.as_deref().filter(|_| use_live_keys).map(|e| &e.live_keys),
                    self.draws[count].surface.key(),
                );
                insert_draw_slot(&mut self.draws, count, p, keep_displaced);
                if slot_index_built {
                    self.staging.as_deref_mut().expect("initialized").slot_index.on_insert(count, last, keep_displaced);
                }
            }
            let punch = self.punch_for(self.target_format).is_some() && self.punched.contains(&key);
            let p = &mut self.draws[count];
            p.punch = punch;
            *p.isolated.get_mut() = false;
            p.rect = d.rect;
            p.clip = d.clip;
            *p.visible.get_mut() = surface_draw_visible(
                d.rect,
                d.clip,
                [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
            );
            let effective_delta = (!has_override && imported_revision == revision)
                .then_some(byte_delta)
                .flatten();
            tracked.push(TrackedSurfaceDraw::from_prepared(
                key,
                count,
                d,
                &p.imported.frame,
                imported_revision,
                mirrored,
                punch,
                image,
                exact,
                viewport,
                effective_delta,
            ));
            count += 1;
        }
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
        #[cfg(not(target_arch = "wasm32"))]
        if self.draws.is_empty() && !self.importer.has_pending_submit() {
            self.completion.retire_when_idle();
        }
        let should_trim = {
            let ex = self.staging.get_or_insert_with(Default::default);
            let quiet = ex
                .damage
                .update(tracked, self.srgb_blend, effective_headroom, viewport);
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
    pub fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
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
    pub fn timestamp_writes(&self) -> Option<rune_gpu::RenderPassTimestampWrites<'_>> {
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
                rune_gpu::RenderPassTimestampWrites {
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
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    ) {
        match (self.punch_for(format), self.draws[index].punch && format == self.target_format) {
            (Some(punch), true) => {
                pass.set_pipeline(punch);
                self.bind_and_draw(pass, index);
            }
            _ => self.draw_blended(pass, index, format, blend),
        }
    }

    /// Draws `index` inside an isolated layer.
    #[doc(hidden)]
    pub fn draw_isolated(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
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
    pub fn target(&self, queue: &rune_gpu::Queue, index: usize, bounds: [f32; 4]) {
        let viewport: [u8; 16] = bytemuck::cast([bounds[2], bounds[3], bounds[0], bounds[1]]);
        let staging_ref = self.staging_handle();
        let staging_lost = staging_ref.map_or(0, rune_staging::Staging::lost);
        let p = &self.draws[index];
        p.visible.store(
            surface_draw_visible(p.rect, p.clip, bounds),
            std::sync::atomic::Ordering::Relaxed,
        );
        let submit_epoch = self.current_submit_epoch();
        let mut retired = None;
        {
            let mut guard = p.binding.lock().unwrap_or_else(|e| e.into_inner());
            let binding = &mut *guard;
            if binding.uniform_cache.update_viewport(viewport, staging_lost) {
                let encoded = p.uniform_encoded_epoch.load(std::sync::atomic::Ordering::Relaxed);
                if encoded == submit_epoch {
                    let device = self.importer.device();
                    let next_uniform = create_uniform_buffer(device, &binding.uniform_cache.bytes);
                    let sampler = match p.filter { ImageFilter::Linear => &self.sampler, ImageFilter::Nearest => &self.sampler_nearest };
                    let ov_planes = p.override_tex.as_ref().map(|t| [t.clone(), t.clone()]);
                    #[cfg(target_os = "android")]
                    let ycbcr_layout = if p.override_tex.is_none()
                        && let Some(ycbcr) = &p.imported.ycbcr
                    {
                        self.ycbcr_pipelines
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .layout_for(device, ycbcr)
                            .ok()
                    } else {
                        None
                    };
                    #[cfg(not(target_os = "android"))]
                    let ycbcr_layout: Option<rune_gpu::BindGroupLayout> = None;
                    let next_bind = make_bind_group(device, &self.layout, ycbcr_layout.as_ref(), sampler, &next_uniform, ov_planes.as_ref().unwrap_or(&p.imported.textures));
                    retired = Some((
                        std::mem::replace(&mut binding.uniform, next_uniform),
                        std::mem::replace(&mut binding.bind, next_bind),
                        std::mem::take(&mut binding.binds),
                    ));
                    binding.uniform_cache.dirty = false;
                    binding.uniform_cache.staging_lost = staging_lost;
                    p.uniform_encoded_epoch.store(UNENCODED_EPOCH, std::sync::atomic::Ordering::Relaxed);
                } else {
                    write_uniform(
                        staging_ref, queue, &binding.uniform, &viewport,
                        #[cfg(test)] &self.uniform_writes,
                    );
                }
            }
        }
        drop(retired);
    }
    pub fn draw(&self, pass: &mut rune_gpu::RenderPass<'_>, index: usize) {
        self.draw_format(pass, index, self.target_format);
    }
    #[doc(hidden)]
    pub fn draw_format(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
    ) {
        self.draw_blended(pass, index, format, Blend::SourceOver);
    }
    #[doc(hidden)]
    pub fn draw_blended(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        index: usize,
        format: rune_gpu::TextureFormat,
        blend: Blend,
    ) {
        #[cfg(target_os = "android")]
        if self.draws[index].override_tex.is_none()
            && let Some(ycbcr) = &self.draws[index].imported.ycbcr
        {
            let pipe = self
                .ycbcr_pipelines
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pipeline_for(&self.device, ycbcr, format, blend);
            if let Ok(pipe) = pipe {
                pass.set_pipeline(&pipe);
                self.bind_and_draw(pass, index);
            }
            return;
        }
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
        self.bind_and_draw(pass, index);
    }
}

#[inline]
fn make_bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    ycbcr_layout: Option<&rune_gpu::BindGroupLayout>,
    sampler: &rune_gpu::Sampler,
    uniform: &rune_gpu::Buffer,
    textures: &[rune_gpu::Texture; 2],
) -> rune_gpu::BindGroup {
    #[cfg(target_os = "android")]
    if let Some(ycbcr_layout) = ycbcr_layout {
        return android::ycbcr_bind_group(device, ycbcr_layout, uniform, &textures[0]);
    }
    #[cfg(not(target_os = "android"))]
    let _ = ycbcr_layout;
    bind_group(device, layout, sampler, uniform, textures)
}

fn bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    sampler: &rune_gpu::Sampler,
    uniform: &rune_gpu::Buffer,
    textures: &[rune_gpu::Texture; 2],
) -> rune_gpu::BindGroup {
    let views = textures
        .each_ref()
        .map(|t| t.create_view(&Default::default()));
    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("video frame"),
        layout,
        entries: &[
            rune_gpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            rune_gpu::BindGroupEntry {
                binding: 1,
                resource: rune_gpu::BindingResource::TextureView(&views[0]),
            },
            rune_gpu::BindGroupEntry {
                binding: 2,
                resource: rune_gpu::BindingResource::TextureView(&views[1]),
            },
            rune_gpu::BindGroupEntry {
                binding: 3,
                resource: rune_gpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

#[cfg(all(test, feature = "wgsl-compiler", not(target_arch = "wasm32")))]
mod abi_tests {
    use super::Uniforms;

    #[test]
    fn wgsl_video_uniforms_layout_matches_rust() {
        let source = include_str!("../video.wgsl");
        let module = rune_wgsl::parse_and_validate(source).expect("validate video.wgsl");
        let layout = rune_wgsl::struct_layout(&module, "Uniforms")
            .expect("WGSL struct Uniforms not found");
        assert_eq!(layout.size as usize, std::mem::size_of::<Uniforms>());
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
        assert_eq!(layout.fields.len(), expected.len());
        for (member, &(field, offset)) in layout.fields.iter().zip(expected) {
            assert_eq!(member.name.as_str(), field, "Uniforms.{field} name");
            assert_eq!(member.offset as usize, offset, "Uniforms.{field} offset");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{UNENCODED_EPOCH, should_replace_uniform};

    #[test]
    fn should_replace_uniform_matches_current_submit_epoch_and_change() {
        assert!(!should_replace_uniform(UNENCODED_EPOCH, 0, true));
        assert!(!should_replace_uniform(0, 1, true));
        assert!(!should_replace_uniform(1, 1, false));
        assert!(should_replace_uniform(0, 0, true));
        assert!(should_replace_uniform(1, 1, true));
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod gpu_uniform_lifetime_tests {
        use super::super::super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw, pixel};
        use super::super::super::super::{ByteFrame, ColorInfo, Format, NativeSurface};
        use super::super::SurfaceRenderer;

        fn make_surface(bgra: [u8; 4]) -> NativeSurface {
            let s = NativeSurface::new();
            let mut plane = Vec::with_capacity(4 * 4 * 4);
            for _ in 0..16 {
                plane.extend_from_slice(&bgra);
            }
            s.push_bytes(
                ByteFrame {
                    width: 4,
                    height: 4,
                    format: Format::Bgra,
                    color: ColorInfo::default(),
                    planes: [plane, Vec::new()],
                },
                1,
            )
            .unwrap();
            s
        }

        fn encode_one(r: &SurfaceRenderer, enc: &mut rune_gpu::CommandEncoder, target: &Offscreen, idx: usize) {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            r.draw(&mut pass, idx);
        }

        fn uniform_handle(r: &SurfaceRenderer, idx: usize) -> rune_gpu::Buffer {
            r.draws[idx].binding.lock().unwrap_or_else(|e| e.into_inner()).uniform.clone_handle()
        }

        #[test]
        fn shifted_reprepare_before_submit_preserves_unsubmitted_uniforms() {
            let Some(gpu) = Gpu::headless_wgpu() else { return };
            let (a, b) = (make_surface([255, 0, 0, 255]), make_surface([0, 255, 0, 255]));
            let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
            let (t1, t2) = (Offscreen::new(&gpu.device, 16, 16), Offscreen::new(&gpu.device, 16, 16));
            let mut enc = gpu.device.create_command_encoder(&Default::default());

            renderer.prepare(
                &gpu.device, &gpu.queue,
                &[draw(&a, [0.0, 8.0, 8.0, 8.0]), draw(&b, [0.0, 0.0, 8.0, 8.0])],
                (16, 16),
            );
            let b_buf_first = uniform_handle(&renderer, 1);
            encode_one(&renderer, &mut enc, &t1, 1);

            renderer.prepare(&gpu.device, &gpu.queue, &[draw(&b, [8.0, 0.0, 8.0, 8.0])], (16, 16));
            assert_ne!(uniform_handle(&renderer, 0), b_buf_first);
            assert_eq!(renderer.uniform_writes(), 0);
            encode_one(&renderer, &mut enc, &t2, 0);

            t1.copy(&mut enc);
            t2.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            let (p1, p2) = (t1.read(&gpu.device), t2.read(&gpu.device));
            assert_eq!(pixel(&p1, 16, 2, 2), [0, 255, 0, 255]);
            assert_eq!(pixel(&p1, 16, 10, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(&p2, 16, 2, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(&p2, 16, 10, 2), [0, 255, 0, 255]);

            // Post-submit shifts (0 -> 1 and 1 -> 0) reuse B's buffer in place.
            let b_buf_committed = uniform_handle(&renderer, 0);
            renderer.prepare(
                &gpu.device, &gpu.queue,
                &[draw(&a, [0.0, 8.0, 8.0, 8.0]), draw(&b, [8.0, 8.0, 8.0, 8.0])],
                (16, 16),
            );
            assert_eq!(uniform_handle(&renderer, 1), b_buf_committed);
            assert_eq!(renderer.uniform_writes(), 1);

            renderer.note_frame_submitted();
            renderer.prepare(&gpu.device, &gpu.queue, &[draw(&b, [0.0, 0.0, 8.0, 8.0])], (16, 16));
            assert_eq!(uniform_handle(&renderer, 0), b_buf_committed);
            assert_eq!(renderer.uniform_writes(), 2);
        }

        #[test]
        fn redraw_after_submit_without_reprepare_guards_next_reprepare() {
            let Some(gpu) = Gpu::headless_wgpu() else { return };
            let (a, b) = (make_surface([255, 0, 0, 255]), make_surface([0, 255, 0, 255]));
            let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
            let t1 = Offscreen::new(&gpu.device, 16, 16);
            let t2 = Offscreen::new(&gpu.device, 16, 16);
            let t3 = Offscreen::new(&gpu.device, 16, 16);

            renderer.prepare(
                &gpu.device, &gpu.queue,
                &[draw(&a, [0.0, 8.0, 8.0, 8.0]), draw(&b, [0.0, 0.0, 8.0, 8.0])],
                (16, 16),
            );
            let mut enc1 = gpu.device.create_command_encoder(&Default::default());
            encode_one(&renderer, &mut enc1, &t1, 1);
            renderer.submit(&gpu.queue, enc1);

            // Draw B a second time without another prepare; committed_flag is still true, yet
            // the new unsubmitted draw must not be overwritten by the upcoming prepare([B]).
            let mut enc2 = gpu.device.create_command_encoder(&Default::default());
            let b_buf_before = uniform_handle(&renderer, 1);
            encode_one(&renderer, &mut enc2, &t2, 1);

            renderer.prepare(&gpu.device, &gpu.queue, &[draw(&b, [8.0, 0.0, 8.0, 8.0])], (16, 16));
            assert_ne!(uniform_handle(&renderer, 0), b_buf_before);
            assert_eq!(renderer.uniform_writes(), 0);
            encode_one(&renderer, &mut enc2, &t3, 0);

            t2.copy(&mut enc2);
            t3.copy(&mut enc2);
            renderer.submit(&gpu.queue, enc2);
            let (p2, p3) = (t2.read(&gpu.device), t3.read(&gpu.device));
            assert_eq!(pixel(&p2, 16, 2, 2), [0, 255, 0, 255]);
            assert_eq!(pixel(&p2, 16, 10, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(&p3, 16, 2, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(&p3, 16, 10, 2), [0, 255, 0, 255]);
        }

        #[test]
        fn target_viewport_change_before_submit_allocates_fresh_uniform_buffer() {
            let Some(gpu) = Gpu::headless_wgpu() else { return };
            let (a, b) = (make_surface([255, 0, 0, 255]), make_surface([0, 255, 0, 255]));
            let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
            let (t1, t2) = (Offscreen::new(&gpu.device, 16, 16), Offscreen::new(&gpu.device, 16, 16));
            let mut enc = gpu.device.create_command_encoder(&Default::default());

            renderer.prepare(
                &gpu.device, &gpu.queue,
                &[draw(&a, [0.0, 8.0, 8.0, 8.0]), draw(&b, [8.0, 0.0, 8.0, 8.0])],
                (16, 16),
            );
            let b_buf_first = uniform_handle(&renderer, 1);
            encode_one(&renderer, &mut enc, &t1, 1);

            // Identical uniforms keep the encoded buffer; shifting viewport via target() replaces it.
            renderer.prepare(&gpu.device, &gpu.queue, &[draw(&b, [8.0, 0.0, 8.0, 8.0])], (16, 16));
            assert_eq!(uniform_handle(&renderer, 0), b_buf_first);
            renderer.target(&gpu.queue, 0, [8.0, 0.0, 16.0, 16.0]);
            assert_ne!(uniform_handle(&renderer, 0), b_buf_first);
            assert_eq!(renderer.uniform_writes(), 0);
            encode_one(&renderer, &mut enc, &t2, 0);

            t1.copy(&mut enc);
            t2.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            let (p1, p2) = (t1.read(&gpu.device), t2.read(&gpu.device));
            assert_eq!(pixel(&p1, 16, 10, 2), [0, 255, 0, 255]);
            assert_eq!(pixel(&p1, 16, 2, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(&p2, 16, 2, 2), [0, 255, 0, 255]);
            assert_eq!(pixel(&p2, 16, 10, 2), [0, 0, 0, 0]);
        }
    }
}
