//! Ending the frame pass mid-frame to copy its target into a pooled backdrop, then re-opening it.

use super::*;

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
