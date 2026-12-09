//! The frame pass a renderer records into, and how it splits at a backdrop slot: the pass
//! ends, its target is copied into a pooled texture (via an exact-texel `textureLoad` render
//! pass on Metal when the target exposes `TEXTURE_BINDING`, otherwise `copy_texture_to_texture`),
//! and a new pass re-opens with `LoadOp::Load`.
mod blit;

#[cfg(test)]
pub(super) use blit::BACKDROP_BLIT_WGSL;
use super::*;

/// Consecutive prepared frames an unused pooled backdrop copy or blur pyramid stays warm before
/// automatic reclamation (~0.5 s at 120 Hz, 1 s at 60 Hz) during continuous drawing.
pub(super) const BACKDROP_IDLE_FRAMES: u32 = 60;

/// Explicit idle-release state machine for pooled backdrop copies and the backdrop-blur pyramid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BackdropRetention {
    /// Used by the most recently prepared frame.
    #[default]
    Active,
    /// Not read by the last `idle_frames` consecutive prepared frames.
    IdleCounting { idle_frames: u32 },
}

/// Events driving [`BackdropRetention`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackdropRetentionEvent {
    Used,
    Unused,
}

/// Effect returned by [`BackdropRetention::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackdropRetentionEffect {
    Keep,
    Release,
}

impl BackdropRetention {
    /// Advances retention by one prepared frame and tells the caller whether to keep or drop the
    /// GPU texture(s).
    pub(super) fn step(&mut self, event: BackdropRetentionEvent) -> BackdropRetentionEffect {
        match (*self, event) {
            (_, BackdropRetentionEvent::Used) => {
                *self = Self::Active;
                BackdropRetentionEffect::Keep
            }
            (Self::Active, BackdropRetentionEvent::Unused) => {
                *self = Self::IdleCounting { idle_frames: 1 };
                BackdropRetentionEffect::Keep
            }
            (Self::IdleCounting { idle_frames }, BackdropRetentionEvent::Unused) => {
                let next = idle_frames.saturating_add(1);
                if next >= BACKDROP_IDLE_FRAMES {
                    *self = Self::Active;
                    BackdropRetentionEffect::Release
                } else {
                    *self = Self::IdleCounting { idle_frames: next };
                    BackdropRetentionEffect::Keep
                }
            }
        }
    }
}

pub(super) struct Backdrop {
    pub(super) format: wgpu::TextureFormat,
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    /// Where its first texel sits in the window, in device pixels: `[0, 0]` for a copy of the
    /// whole target, the corner of the frame's blurred regions for one that holds only those.
    pub(super) origin: [u32; 2],
    /// Tracks whether this format's backdrop copy was needed on recent frames.
    pub(super) retention: BackdropRetention,
    /// Explicit backend copy mode: direct `copy_texture_to_texture` off Metal, or an exact-texel
    /// `textureLoad` render pass on Metal when the source exposes `TEXTURE_BINDING`.
    copy: blit::BackdropCopyMode,
    /// Zero-sized outside tests; records the most recent copy path taken by `ActivePass::split`.
    last_copy: blit::CopyRecord,
}

impl Backdrop {
    fn select_copy_path(&self, src_tex: &wgpu::Texture) -> Option<blit::BackdropCopyPath> {
        match &self.copy {
            blit::BackdropCopyMode::PreferBlit(_) => blit::backdrop_copy_path(
                src_tex.usage(),
                wgpu::Backend::Metal,
                blit::is_sampleable_d2_source(src_tex, self.format),
            ),
            blit::BackdropCopyMode::CopyTexture => {
                src_tex.usage().contains(wgpu::TextureUsages::COPY_SRC).then_some(blit::BackdropCopyPath::CopyTexture)
            }
        }
    }
}

/// A backdrop that holds only blurred regions is sized in these steps, so a region that grows or
/// moves by a few pixels makes no texture.
pub(super) const BACKDROP_STEP: u32 = 64;

/// The pass a frame records into. Only a pass the renderer opened itself can end mid-frame
/// (`split`): the caller's own `draw_range` pass has no encoder to copy its target and re-open it.
#[allow(clippy::large_enum_variant, reason = "one pass per scope, opened and ended in the same frame; boxing would put the pass behind a pointer on the hot path")]
pub(super) enum ActivePass<'a, 'p> {
    /// A pass the caller opened and will end: it carries no encoder.
    Borrowed {
        pass: &'a mut wgpu::RenderPass<'p>,
        /// The scissor a scope set (`None`: the whole target), restored after a nested scope.
        scissor: Option<[u32; 4]>,
        /// What every scissor stays inside: the part of the target a frame redraws
        /// (`Renderer::draw_damaged`).
        bound: Option<[u32; 4]>,
        /// Whether every destination pixel inside `bound` is guaranteed to have `alpha == 1.0`.
        opaque: bool,
        /// Non-zero pyramid epoch that `draw_backdrop_blur` may composite directly inside this
        /// partial-damage pass without splitting (`ActivePass::split`).
        cached_blur_epoch: Option<u64>,
    },
    /// A pass this renderer opened along with its encoder and target.
    Owned(OpenPass<'a, 'p>),
    /// Held only between `split` ending the pass and re-opening it, while the encoder copies the
    /// target and runs the hook.
    Parked,
}

/// An owned pass, with everything a re-opened pass restores.
pub(super) struct OpenPass<'a, 'p> {
    pass: wgpu::RenderPass<'p>,
    encoder: &'a mut wgpu::CommandEncoder,
    view: &'a wgpu::TextureView,
    /// The scissor a scope set (`None`: the whole target), restored when the pass re-opens.
    scissor: Option<[u32; 4]>,
    /// The frame pass's timestamp writes: a re-opened pass writes the end index again.
    timestamps: Option<wgpu::RenderPassTimestampWrites<'a>>,
    /// Whether every destination pixel in `view` is guaranteed to have `alpha == 1.0`.
    opaque: bool,
    /// ID of the `backdrop_blur` batch whose shared pyramid was most recently encoded in this
    /// pass. Cleared whenever the pass splits again (for another blur batch or an effect hook).
    blur_batch: Option<u32>,
}

impl<'a, 'p> ActivePass<'a, 'p> {
    pub(super) fn borrowed(pass: &'a mut wgpu::RenderPass<'p>) -> Self {
        ActivePass::Borrowed { pass, scissor: None, bound: None, opaque: false, cached_blur_epoch: None }
    }

    /// A caller's pass whose scissors all stay inside `bound` (`[x, y, width, height]`).
    pub(super) fn borrowed_within(pass: &'a mut wgpu::RenderPass<'p>, bound: [u32; 4]) -> Self {
        ActivePass::Borrowed { pass, scissor: None, bound: Some(bound), opaque: false, cached_blur_epoch: None }
    }

    pub(super) fn owned(
        pass: wgpu::RenderPass<'p>,
        encoder: &'a mut wgpu::CommandEncoder,
        view: &'a wgpu::TextureView,
    ) -> Self {
        Self::owned_timed(pass, encoder, view, None)
    }

    pub(super) fn owned_timed(
        pass: wgpu::RenderPass<'p>,
        encoder: &'a mut wgpu::CommandEncoder,
        view: &'a wgpu::TextureView,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'a>>,
    ) -> Self {
        ActivePass::Owned(OpenPass { pass, encoder, view, scissor: None, timestamps, opaque: false, blur_batch: None })
    }

    /// ID of the `backdrop_blur` batch currently live in the renderer's shared pyramid for this pass.
    pub(super) fn blur_batch(&self) -> Option<u32> {
        match self {
            ActivePass::Owned(owned) => owned.blur_batch,
            ActivePass::Borrowed { .. } | ActivePass::Parked => None,
        }
    }

    /// Records which `backdrop_blur` batch was just encoded into the renderer's shared pyramid.
    pub(super) fn set_blur_batch(&mut self, batch: Option<u32>) {
        if let ActivePass::Owned(owned) = self { owned.blur_batch = batch; }
    }

    /// Marks whether every destination pixel already in the pass's target has `alpha == 1.0`.
    pub(super) fn with_opaque(mut self, opaque: bool) -> Self {
        match &mut self {
            ActivePass::Owned(owned) => owned.opaque = opaque,
            ActivePass::Borrowed { opaque: o, .. } => *o = opaque,
            ActivePass::Parked => {}
        }
        self
    }

    /// Allows a partial-damage `Borrowed` pass to composite cached `BackdropBlur` tiles matching
    /// `epoch` directly without splitting.
    pub(super) fn with_cached_blur_epoch(mut self, epoch: Option<u64>) -> Self {
        if let ActivePass::Borrowed { cached_blur_epoch, .. } = &mut self { *cached_blur_epoch = epoch; }
        self
    }

    /// Cached `BackdropBlur` pyramid epoch reusable inside this `Borrowed` pass, if any.
    pub(super) fn cached_blur_epoch(&self) -> Option<u64> {
        match self {
            ActivePass::Borrowed { cached_blur_epoch, .. } => *cached_blur_epoch,
            ActivePass::Owned(_) | ActivePass::Parked => None,
        }
    }

    /// Whether every destination pixel in the target is still guaranteed to have `alpha == 1.0`.
    pub(super) fn is_opaque(&self) -> bool {
        match self {
            ActivePass::Owned(owned) => owned.opaque,
            ActivePass::Borrowed { opaque, .. } => *opaque,
            ActivePass::Parked => false,
        }
    }

    /// Clears the opaque guarantee after an external effect hook draws into the target.
    pub(super) fn mark_translucent(&mut self) {
        match self {
            ActivePass::Owned(owned) => owned.opaque = false,
            ActivePass::Borrowed { opaque, .. } => *opaque = false,
            ActivePass::Parked => {}
        }
    }

    /// Sets the scissor to `rect` (`[x, y, width, height]`), or to the whole `size` target.
    pub(super) fn set_scissor(&mut self, rect: Option<[u32; 4]>, size: [u32; 2]) {
        let bound = match self {
            ActivePass::Borrowed { scissor, bound, .. } => { *scissor = rect; *bound }
            ActivePass::Owned(owned) => { owned.scissor = rect; None }
            ActivePass::Parked => None,
        };
        let [x, y, w, h] = rect.unwrap_or([0, 0, size[0], size[1]]);
        let [x, y, w, h] = match bound {
            Some([bx, by, bw, bh]) => {
                let (x0, y0) = (x.max(bx), y.max(by));
                let (x1, y1) = ((x + w).min(bx + bw).max(x0), (y + h).min(by + bh).max(y0));
                [x0, y0, x1 - x0, y1 - y0]
            }
            None => [x, y, w, h],
        };
        self.set_scissor_rect(x, y, w, h);
    }

    /// The rectangle every scissor stays inside (`borrowed_within`), if any.
    pub(super) fn bound(&self) -> Option<[u32; 4]> {
        match self {
            ActivePass::Borrowed { bound, .. } => *bound,
            ActivePass::Owned(_) | ActivePass::Parked => None,
        }
    }

    pub(super) fn scissor(&self) -> Option<[u32; 4]> {
        match self {
            ActivePass::Borrowed { scissor, .. } => *scissor,
            ActivePass::Owned(owned) => owned.scissor,
            ActivePass::Parked => None,
        }
    }

    /// Takes the owned pass out of `self`, leaving it `Parked`; puts a borrowed pass back and
    /// returns `None` for it.
    fn take(&mut self) -> Option<OpenPass<'a, 'p>> {
        match std::mem::replace(self, ActivePass::Parked) {
            ActivePass::Owned(owned) => Some(owned),
            other => {
                *self = other;
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn split_for_backdrop<'r>(
        &mut self,
        renderer: &'r Renderer,
        at: u32,
        instance: &Instance,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        scissor: [u32; 4],
        hook: &mut EffectBackdropHook<'_>,
    ) -> Option<&'r wgpu::TextureView> {
        let bd = self.split(renderer, format, origin, size, in_layer, None, |encoder, bd| {
            let site = EffectSite {
                index: at,
                instance,
                mark: super::effect_mark(instance),
                data: instance.uv,
                scale: instance.params[3],
                opacity: instance.fill[3],
                slant: instance.border[2],
                format,
                origin,
                size,
                scissor,
                in_layer,
                srgb_blend: renderer.srgb_blend,
                backdrop: Some(&bd.view),
                fade_stops: renderer.fade_stops,
            };
            hook(EffectPhase::Backdrop(encoder), &site);
        })?;
        Some(&bd.view)
    }

    /// Ends the pass, copies its target into the pooled backdrop of `format` (all of it, or
    /// only `copy`, window device-pixel rects `[x0, y0, x1, y1]` merged into one union copy when
    /// compact), runs `then` on the encoder, and re-opens the pass with `LoadOp::Load`.
    ///
    /// On `wgpu::Backend::Metal`, targets exposing `TEXTURE_BINDING` copy through an exact-texel
    /// `textureLoad` render pass instead of `copy_texture_to_texture` so no `MTLBlitCommandEncoder`
    /// is opened (avoiding Apple Silicon's AGX blit-encoder driver memory pool, #4136 / #4145).
    /// Returns `None` when the pass is borrowed, no backdrop of `format` is pooled, or the target
    /// exposes neither a usable render-pass blit nor `COPY_SRC`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn split<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut wgpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        let bd = renderer.backdrops.iter().find(|b| b.format == format)?;
        let (bd_size, src_size, plan, path) = {
            let ActivePass::Owned(owned) = self else { return None };
            let src_tex = owned.view.texture();
            let bd_size = [bd.texture.width(), bd.texture.height()];
            let src_size = [size[0].min(src_tex.width()), size[1].min(src_tex.height())];
            let plan = blit::plan_copy(copy, origin, src_size, bd.origin, bd_size);
            let mut path = bd.select_copy_path(src_tex)?;
            if path == blit::BackdropCopyPath::RenderPassBlit
                && !plan.all_offsets_packable(origin, src_size, bd.origin, bd_size)
            {
                if src_tex.usage().contains(wgpu::TextureUsages::COPY_SRC) {
                    path = blit::BackdropCopyPath::CopyTexture;
                } else {
                    return None;
                }
            }
            (bd_size, src_size, plan, path)
        };
        let OpenPass { pass, encoder, view, scissor, timestamps, opaque, blur_batch: _ } = self.take()?;
        // The pass ends here: the encoder is free until it re-opens below.
        drop(pass);
        let src_tex = view.texture();
        match path {
            blit::BackdropCopyPath::RenderPassBlit => {
                if let blit::BackdropCopyMode::PreferBlit(blit) = &bd.copy {
                    blit.encode(encoder, src_tex, bd.format, &bd.view, bd_size, in_layer, plan, origin, src_size, bd.origin);
                }
            }
            blit::BackdropCopyPath::CopyTexture => {
                if in_layer {
                    let _clear = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("backdrop clear"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &bd.view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                plan.for_each_rect(origin, src_size, bd.origin, bd_size, |c| {
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: src_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: c.src_x, y: c.src_y, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: &bd.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: c.dst_x, y: c.dst_y, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::Extent3d { width: c.w, height: c.h, depth_or_array_layers: 1 },
                    );
                });
            }
        }
        bd.last_copy.record(path);
        then(&mut *encoder, bd);
        let mut next = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(if in_layer { "isolated group" } else { "frame" }),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.as_ref().filter(|t| t.end_of_pass_write_index.is_some()).map(|t| wgpu::RenderPassTimestampWrites {
                query_set: t.query_set,
                beginning_of_pass_write_index: None,
                end_of_pass_write_index: t.end_of_pass_write_index,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        }).forget_lifetime();
        let [vw, vh] = src_size;
        if vw > 0 && vh > 0 {
            next.set_viewport(0.0, 0.0, vw as f32, vh as f32, 0.0, 1.0);
            match scissor {
                Some([x, y, w, h]) => next.set_scissor_rect(x, y, w, h),
                None => next.set_scissor_rect(0, 0, vw, vh),
            }
        }
        *self = ActivePass::Owned(OpenPass { pass: next, encoder, view, scissor, timestamps, opaque, blur_batch: None });
        Some(bd)
    }
}

impl<'p> std::ops::Deref for ActivePass<'_, 'p> {
    type Target = wgpu::RenderPass<'p>;
    fn deref(&self) -> &Self::Target {
        match self {
            ActivePass::Borrowed { pass, .. } => pass,
            ActivePass::Owned(owned) => &owned.pass,
            ActivePass::Parked => panic!("no active pass: split ended the pass"),
        }
    }
}

impl<'p> std::ops::DerefMut for ActivePass<'_, 'p> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            ActivePass::Borrowed { pass, .. } => pass,
            ActivePass::Owned(owned) => &mut owned.pass,
            ActivePass::Parked => panic!("no active pass: split ended the pass"),
        }
    }
}

impl Renderer {
    /// Effect slots prepared for this frame (`El::effect`), with each slot's resolved pass
    /// `origin`, `size`, `format`, `in_layer`, `scale`, `mark`, and `data` available after
    /// `prepare` and before opening any render pass (`draw_with` / `encode_layers_with`).
    ///
    /// Use this when a compositor runs compute or offscreen passes before `draw_with` and needs
    /// to know whether a slot sits inside an isolated layer (and that layer's window-pixel
    /// `origin` and `size`) without requesting `El::effect_backdrop(true)`. Slots inside
    /// skipped or cached layers, internal backdrop-blur records, and slots clipped empty are
    /// omitted, matching the slots `encode_layers_with` and `draw_with` will visit.
    /// `EffectSite::backdrop` is always `None` here.
    pub fn effect_sites(&self) -> Vec<EffectSite<'_>> {
        let mut out = Vec::new();
        let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
        for (at, instance) in &self.effects {
            if instance.kind() == Some(Kind::BackdropBlur) {
                continue;
            }
            let Some((target, inline_clip)) = self.effect_target(*at) else { continue };
            let (origin, size) = self.target_frame(target);
            if let Some(ic) = inline_clip {
                let (ix0, iy0) = (edge(ic[0].floor(), origin[0], size[0]), edge(ic[1].floor(), origin[1], size[1]));
                let (ix1, iy1) = (edge(ic[2].ceil(), origin[0], size[0]), edge(ic[3].ceil(), origin[1], size[1]));
                if ix1 <= ix0 || iy1 <= iy0 { continue; }
            }
            let c = instance.clip;
            let (x0, y0) = (edge(c[0].floor(), origin[0], size[0]), edge(c[1].floor(), origin[1], size[1]));
            let (x1, y1) = (edge(c[2].ceil(), origin[0], size[0]), edge(c[3].ceil(), origin[1], size[1]));
            if x1 <= x0 || y1 <= y0 { continue; }
            let format = if target.is_some() { self.layer_format() } else { self.format };
            out.push(EffectSite {
                index: *at,
                instance,
                mark: super::effect_mark(instance),
                data: instance.uv,
                scale: instance.params[3],
                opacity: instance.fill[3],
                slant: instance.border[2],
                format,
                origin,
                size,
                scissor: [x0, y0, x1 - x0, y1 - y0],
                in_layer: target.is_some(),
                srgb_blend: self.srgb_blend,
                backdrop: None,
                fade_stops: self.fade_stops,
            });
        }
        out
    }

    /// The pooled backdrop of `format` sits at `origin` in the window and is `size` device
    /// pixels (`Renderer::backdrop_frame`): kept when it has that size, made again otherwise.
    pub(super) fn ensure_backdrop(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, origin: [u32; 2], size: [u32; 2]) {
        if let Some(b) = self.backdrops.iter_mut().find(|b| b.format == format)
            && [b.texture.width(), b.texture.height()] == size
        {
            b.origin = origin;
            let _ = b.retention.step(BackdropRetentionEvent::Used);
            return;
        }
        let existing_copy = self
            .backdrops
            .iter_mut()
            .find(|b| b.format == format)
            .map(|b| std::mem::replace(&mut b.copy, blit::BackdropCopyMode::CopyTexture));
        let copy = match existing_copy {
            Some(mode @ blit::BackdropCopyMode::PreferBlit(_)) => mode,
            _ if blit::should_prefer_blit(self.gpu_adapter()) && blit::supports_render_pass_blit(format) => {
                blit::BackdropCopyMode::PreferBlit(blit::BackdropBlit::new(device, format))
            }
            _ => blit::BackdropCopyMode::CopyTexture,
        };
        let (width, height) = (size[0].max(1), size[1].max(1));
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("effect backdrop"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        if let Some(blur) = &mut self.backdrop_blur { blur.bind_backdrop(device, format, &view); }
        let entry = Backdrop {
            format,
            texture,
            view,
            origin,
            retention: BackdropRetention::Active,
            copy,
            last_copy: blit::CopyRecord::default(),
        };
        if let Some(b) = self.backdrops.iter_mut().find(|b| b.format == format) {
            *b = entry;
        } else {
            self.backdrops.push(entry);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CopyRect {
    pub(super) src_x: u32,
    pub(super) src_y: u32,
    pub(super) dst_x: u32,
    pub(super) dst_y: u32,
    pub(super) w: u32,
    pub(super) h: u32,
}

impl CopyRect {
    pub(super) fn area(self) -> u64 {
        u64::from(self.w).saturating_mul(u64::from(self.h))
    }

    pub(super) const fn pack_offset(self) -> Option<u32> {
        let Some([dx, dy]) = blit::texel_offset(self) else { return None };
        blit::pack_texel_offset(dx, dy)
    }

    pub(super) fn union(self, other: Self) -> Self {
        let src_x = self.src_x.min(other.src_x);
        let src_y = self.src_y.min(other.src_y);
        let src_x1 = (self.src_x + self.w).max(other.src_x + other.w);
        let src_y1 = (self.src_y + self.h).max(other.src_y + other.h);
        Self {
            src_x,
            src_y,
            dst_x: self.dst_x.min(other.dst_x),
            dst_y: self.dst_y.min(other.dst_y),
            w: src_x1 - src_x,
            h: src_y1 - src_y,
        }
    }
}

/// Clamps window device-pixel rect `r` (`[x0, y0, x1, y1]`) to both the active pass target
/// (at `origin` with size `src_size`) and the pooled backdrop copy (at `bd_origin` with size
/// `bd_size`). Returns `None` when empty.
pub(super) fn clamp_copy_rect(
    r: [f32; 4],
    origin: [f32; 2],
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
) -> Option<CopyRect> {
    let span = |lo: f32, hi: f32, o: f32, src: u32, at: u32, dst: u32| {
        let lo = lo.floor().max(o.ceil()).max(at as f32);
        let hi = hi.ceil().min(o + src as f32).min((at + dst) as f32);
        (lo, (hi - lo).max(0.0) as u32)
    };
    let (x, w) = span(r[0], r[2], origin[0], src_size[0], bd_origin[0], bd_size[0]);
    let (y, h) = span(r[1], r[3], origin[1], src_size[1], bd_origin[1], bd_size[1]);
    if w == 0 || h == 0 { return None; }
    Some(CopyRect {
        src_x: (x - origin[0].ceil()) as u32,
        src_y: (y - origin[1].ceil()) as u32,
        dst_x: x as u32 - bd_origin[0],
        dst_y: y as u32 - bd_origin[1],
        w,
        h,
    })
}

/// Restricts a root render pass to the top-left `viewport` sub-rectangle when rendering into a
/// larger capacited target texture (such as the Windows drag-resize shared texture ring). No-op
/// when the target texture matches `viewport`.
pub(super) fn apply_subrect_viewport(
    pass: &mut wgpu::RenderPass<'_>,
    view: &wgpu::TextureView,
    viewport: [u32; 2],
) {
    let [vw, vh] = viewport;
    let tex = view.texture();
    if vw > 0 && vh > 0 && (vw != tex.width() || vh != tex.height()) {
        let vw = vw.min(tex.width());
        let vh = vh.min(tex.height());
        pass.set_viewport(0.0, 0.0, vw as f32, vh as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, vw, vh);
    }
}
