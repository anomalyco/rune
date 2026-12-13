//! Ending the frame pass mid-frame to copy its target into a pooled backdrop, then re-opening it.

use super::*;

/// Why [`ActivePass::split`] could not copy the active render target into a pooled backdrop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitFailure {
    /// No pooled [`Backdrop`] exists for the pass's `format`.
    NoPooledBackdrop,
    /// The pass is caller-owned (`ActivePass::Borrowed`) and carries no command encoder.
    BorrowedPass,
    /// The pass is transiently parked (`ActivePass::Parked`) with no active render pass.
    ParkedPass,
    /// The source texture exposes neither a usable render-pass blit nor `TextureUsages::COPY_SRC`.
    UnsupportedCopyPath {
        src_format: wgpu::TextureFormat,
        src_usage: wgpu::TextureUsages,
        prefer_blit: bool,
    },
    /// Render-pass blit offsets exceeded packable bounds and `TextureUsages::COPY_SRC` was absent.
    UnpackableBlitOffset {
        src_format: wgpu::TextureFormat,
        src_usage: wgpu::TextureUsages,
    },
}

impl SplitFailure {
    /// Formats a single-line diagnostic summary describing why `ActivePass::split` returned `None`.
    pub fn describe(
        self,
        format: wgpu::TextureFormat,
        in_layer: bool,
        pool_formats: &[wgpu::TextureFormat],
    ) -> String {
        match self {
            Self::NoPooledBackdrop => format!(
                "no pooled backdrop for {format:?} (in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::BorrowedPass => format!(
                "borrowed pass cannot split (format={format:?}, in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::ParkedPass => format!(
                "parked pass cannot split (format={format:?}, in_layer={in_layer}, pool={pool_formats:?})"
            ),
            Self::UnsupportedCopyPath { src_format, src_usage, prefer_blit } => format!(
                "no supported copy path (target_format={format:?}, in_layer={in_layer}, src_format={src_format:?}, src_usage={src_usage:?}, prefer_blit={prefer_blit}, pool={pool_formats:?})"
            ),
            Self::UnpackableBlitOffset { src_format, src_usage } => format!(
                "unpackable blit offset without COPY_SRC (target_format={format:?}, in_layer={in_layer}, src_format={src_format:?}, src_usage={src_usage:?}, pool={pool_formats:?})"
            ),
        }
    }
}

/// Computes the scissor rect `finish_split` applies to the freshly re-opened render pass
/// (and seeds into its fresh [`PassRenderState`]), or `None` when `src_size` is empty.
#[inline]
pub(super) fn reopen_scissor(scissor: Option<[u32; 4]>, src_size: [u32; 2]) -> Option<[u32; 4]> {
    let [vw, vh] = src_size;
    (vw > 0 && vh > 0).then(|| scissor.unwrap_or([0, 0, vw, vh]))
}

struct SplitPlan<'r, 'c> {
    bd: &'r Backdrop,
    bd_size: [u32; 2],
    src_size: [u32; 2],
    size: [u32; 2],
    plan: blit::CopyPlan<'c>,
    path: blit::BackdropCopyPath,
}

#[cold]
#[inline(never)]
fn log_split_fallback(
    err: SplitFailure,
    format: wgpu::TextureFormat,
    in_layer: bool,
    backdrops: &[Backdrop],
) {
    crate::gpu_log_fallback_once(("ActivePass::split", err, format, in_layer), || {
        let pool: Vec<wgpu::TextureFormat> = backdrops.iter().map(|b| b.format).collect();
        format!("rune: ActivePass::split skipped: {}", err.describe(format, in_layer, &pool))
    });
}

impl<'a, 'p> ActivePass<'a, 'p> {
    #[allow(clippy::too_many_arguments)]
    pub fn split_for_backdrop<'r>(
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
                mark: crate::effect_mark(instance),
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
    pub fn split<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut wgpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        if let Some(bd) = self.split_raw(renderer, format, origin, size, in_layer, copy, then) {
            return Some(bd);
        }
        if crate::gpu_log_enabled() {
            let err = self.diagnose_split_failure(renderer, format, origin, size, copy);
            log_split_fallback(err, format, in_layer, &renderer.backdrops);
        }
        None
    }

    /// Like [`Self::split`], returning the structured [`SplitFailure`] when the pass cannot be
    /// split so callers can inspect or log the exact reason.
    #[allow(clippy::too_many_arguments)]
    pub fn split_checked<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut wgpu::CommandEncoder, &'r Backdrop),
    ) -> Result<&'r Backdrop, SplitFailure> {
        if let Some(bd) = self.split_raw(renderer, format, origin, size, in_layer, copy, then) {
            return Ok(bd);
        }
        Err(self.diagnose_split_failure(renderer, format, origin, size, copy))
    }

    /// Fast path for [`Self::split`] that avoids collecting [`SplitFailure`] diagnostic metadata
    /// unless a caller explicitly requests it (e.g. under `RUNE_GPU_LOG=1`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn split_raw<'r>(
        &mut self,
        renderer: &'r Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        in_layer: bool,
        copy: Option<&[[f32; 4]]>,
        then: impl FnOnce(&mut wgpu::CommandEncoder, &'r Backdrop),
    ) -> Option<&'r Backdrop> {
        let split = self.try_plan_split(renderer, format, origin, size, copy)?;
        let open = self.take()?;
        Some(self.finish_split(renderer, split, open, origin, in_layer, then))
    }

    fn try_plan_split<'r, 'c>(
        &self,
        renderer: &'r Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        copy: Option<&'c [[f32; 4]]>,
    ) -> Option<SplitPlan<'r, 'c>> {
        let bd = renderer.backdrops.iter().find(|b| b.format == format)?;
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
        Some(SplitPlan { bd, bd_size, src_size, size, plan, path })
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn diagnose_split_failure(
        &self,
        renderer: &Renderer,
        format: wgpu::TextureFormat,
        origin: [f32; 2],
        size: [u32; 2],
        copy: Option<&[[f32; 4]]>,
    ) -> SplitFailure {
        let Some(bd) = renderer.backdrops.iter().find(|b| b.format == format) else {
            return SplitFailure::NoPooledBackdrop;
        };
        let ActivePass::Owned(owned) = self else {
            return match self {
                ActivePass::Borrowed { .. } => SplitFailure::BorrowedPass,
                ActivePass::Parked => SplitFailure::ParkedPass,
                ActivePass::Owned(_) => unreachable!(),
            };
        };
        let src_tex = owned.view.texture();
        let bd_size = [bd.texture.width(), bd.texture.height()];
        let src_size = [size[0].min(src_tex.width()), size[1].min(src_tex.height())];
        let plan = blit::plan_copy(copy, origin, src_size, bd.origin, bd_size);
        let Some(path) = bd.select_copy_path(src_tex) else {
            return SplitFailure::UnsupportedCopyPath {
                src_format: src_tex.format(),
                src_usage: src_tex.usage(),
                prefer_blit: matches!(bd.copy, blit::BackdropCopyMode::PreferBlit(_)),
            };
        };
        if path == blit::BackdropCopyPath::RenderPassBlit
            && !plan.all_offsets_packable(origin, src_size, bd.origin, bd_size)
            && !src_tex.usage().contains(wgpu::TextureUsages::COPY_SRC)
        {
            return SplitFailure::UnpackableBlitOffset {
                src_format: src_tex.format(),
                src_usage: src_tex.usage(),
            };
        }
        SplitFailure::ParkedPass
    }

    fn finish_split<'r>(
        &mut self,
        renderer: &'r Renderer,
        split: SplitPlan<'r, '_>,
        open: OpenPass<'a, 'p>,
        origin: [f32; 2],
        in_layer: bool,
        then: impl FnOnce(&mut wgpu::CommandEncoder, &'r Backdrop),
    ) -> &'r Backdrop {
        let SplitPlan { bd, bd_size, src_size, size, plan, path } = split;
        let OpenPass {
            pass,
            encoder,
            view,
            scissor,
            timestamps,
            opaque,
            unscaled_viewport,
            blur_batch: _,
            cached_blur_epoch: _,
            root_clear_bits: _,
            reused_blur,
            render_state: _,
        } = open;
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
        renderer.frame_draw_counters.add_pass();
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
        let mut render_state = PassRenderState::default();
        if let Some(applied) = reopen_scissor(scissor, src_size) {
            next.set_viewport(0.0, 0.0, vw as f32, vh as f32, 0.0, 1.0);
            next.set_scissor_rect(applied[0], applied[1], applied[2], applied[3]);
            render_state.set_scissor(applied);
        }
        let unscaled_viewport = unscaled_viewport && src_size == size && size[0] > 0 && size[1] > 0;
        *self = ActivePass::Owned(OpenPass {
            pass: next,
            encoder,
            view,
            scissor,
            timestamps,
            opaque,
            unscaled_viewport,
            blur_batch: None,
            cached_blur_epoch: None,
            root_clear_bits: None,
            reused_blur,
            render_state,
        });
        bd
    }
}
