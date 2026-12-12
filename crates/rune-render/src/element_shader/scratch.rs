//! Offscreen input texture, uniform buffer, auxiliary texture bindings, and fragment pass for
//! one active element shader.
use std::mem::size_of;

use super::abi::{MAX_SHADER_TEXTURES, UniformBlock};
use super::{Cache, CompileState, ElementShaderDraw};

impl Cache {
    fn create_bind_group(
        &self,
        device: &wgpu::Device,
        src_view: &wgpu::TextureView,
        uniforms: &wgpu::Buffer,
        tex_views: [&wgpu::TextureView; MAX_SHADER_TEXTURES],
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("element shader bind group"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(tex_views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(tex_views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(tex_views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(tex_views[3]),
                },
            ],
        })
    }

    /// Allocates an offscreen input texture and uniform buffer matching `size` (the owning layer
    /// target's bucket size).
    pub fn scratch(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Scratch {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("element shader input"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("element shader uniforms"),
            size: size_of::<UniformBlock>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let base_bind_group = self.create_bind_group(
            device,
            &view,
            &uniforms,
            [&self.empty_view; MAX_SHADER_TEXTURES],
        );
        Scratch {
            texture,
            view,
            uniforms,
            base_bind_group,
            tex_bind_group: None,
            pipeline_hash: None,
            size: [0.0; 2],
            last_key: None,
            pending_layer_rect: [0.0; 4],
            pending_srgb_blend: false,
            pending_draw_idx: None,
            needed_slots: [None; MAX_SHADER_TEXTURES],
            bound_pages: [None; MAX_SHADER_TEXTURES],
        }
    }

    /// Runs the compiled fragment shader reading `scratch.texture` (`t_src`) and any bound
    /// auxiliary textures (`t_tex0`..`t_tex3`), writing into `destination` (the layer's
    /// composite target).
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &Scratch,
        destination: &wgpu::TextureView,
    ) {
        let Some(hash) = scratch.pipeline_hash else { return };
        let Some(CompileState::Working(pipeline)) =
            self.entries.iter().find(|e| e.hash == hash).map(|e| &e.state)
        else {
            return;
        };
        if scratch.size[0] <= 0.0 || scratch.size[1] <= 0.0 {
            return;
        }
        let bind_group = scratch.tex_bind_group.as_ref().unwrap_or(&scratch.base_bind_group);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("element shader"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, scratch.size[0], scratch.size[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Per-target input texture, uniform buffer, and auxiliary image bindings for an active element
/// shader pass.
pub struct Scratch {
    pub texture: rune_staging::OwnedTexture,
    pub view: wgpu::TextureView,
    pub uniforms: rune_staging::OwnedBuffer,
    pub base_bind_group: wgpu::BindGroup,
    pub tex_bind_group: Option<wgpu::BindGroup>,
    pub pipeline_hash: Option<u64>,
    pub size: [f32; 2],
    pub last_key: Option<(u64, [u32; 4], bool, u8)>,
    pub pending_layer_rect: [f32; 4],
    pub pending_srgb_blend: bool,
    pub pending_draw_idx: Option<usize>,
    pub needed_slots: [Option<(usize, (u64, u64))>; MAX_SHADER_TEXTURES],
    pub bound_pages: [Option<(usize, u64)>; MAX_SHADER_TEXTURES],
}

impl Scratch {
    #[inline]
    pub fn active(&self) -> bool {
        self.pipeline_hash.is_some()
    }

    #[inline]
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width())
            * u64::from(self.texture.height())
            * u64::from(self.texture.format().block_copy_size(None).unwrap())
    }

    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn forget_uniforms(&mut self) {
        self.last_key = None;
    }

    /// Drops any auxiliary texture bind group referencing image atlas pages (used on
    /// `Renderer::clear_images` so freed GPU image textures are never pinned).
    pub fn clear_image_bindings(&mut self) {
        if self.tex_bind_group.take().is_some() || self.bound_pages.iter().any(Option::is_some) {
            self.bound_pages = [None; MAX_SHADER_TEXTURES];
            self.last_key = None;
        }
    }

    /// Drops the auxiliary texture bind group if any bound atlas page was replaced or removed.
    pub fn prune_stale_images(&mut self, image_versions: &[u64]) {
        if self.tex_bind_group.is_none() {
            return;
        }
        let stale = self.bound_pages.iter().any(|slot| {
            let Some((page, ver)) = *slot else { return false };
            ver == 0 || image_versions.get(page).copied() != Some(ver)
        });
        if stale {
            self.clear_image_bindings();
        }
    }

    #[inline]
    fn bound_mask(&self) -> u8 {
        let mut mask = 0u8;
        for (i, slot) in self.bound_pages.iter().enumerate() {
            if slot.is_some() {
                mask |= 1u8 << i;
            }
        }
        mask
    }

    fn sync_textures(
        &mut self,
        device: &wgpu::Device,
        cache: &Cache,
        images: &[Option<(crate::upload::ImageSlotTexture, wgpu::BindGroup)>],
        page_bindings: &crate::layers::bindings::PageBindings,
    ) -> bool {
        let image_versions = page_bindings.image_versions();
        let mut target_bound = [None; MAX_SHADER_TEXTURES];
        let mut any_live = false;
        for i in 0..MAX_SHADER_TEXTURES {
            if let Some((page, content_tag)) = self.needed_slots[i]
                && images.get(page).and_then(Option::as_ref).is_some()
            {
                let ver = image_versions.get(page).copied().unwrap_or(0);
                if ver != 0 && page_bindings.is_image_slot_uploaded(page, content_tag) {
                    target_bound[i] = Some((page, ver));
                    any_live = true;
                }
            }
        }
        if target_bound == self.bound_pages && (any_live == self.tex_bind_group.is_some()) {
            return false;
        }
        if !any_live {
            self.tex_bind_group = None;
            self.bound_pages = [None; MAX_SHADER_TEXTURES];
            return true;
        }
        let owned_views: [Option<wgpu::TextureView>; MAX_SHADER_TEXTURES] =
            std::array::from_fn(|i| {
                let (page, _) = target_bound[i]?;
                let (tex, _) = images.get(page)?.as_ref()?;
                Some(tex.create_view(&Default::default()))
            });
        let tex_views = std::array::from_fn(|i| owned_views[i].as_ref().unwrap_or(&cache.empty_view));
        self.tex_bind_group = Some(cache.create_bind_group(device, &self.view, &self.uniforms, tex_views));
        self.bound_pages = target_bound;
        true
    }

    fn write_uniforms_if_needed(
        &mut self,
        staging: &rune_staging::Staging,
        draw: &ElementShaderDraw,
        layer_rect: [f32; 4],
        srgb_blend: bool,
    ) {
        let bound_mask = self.bound_mask();
        let key = (draw.state_hash, layer_rect.map(f32::to_bits), srgb_blend, bound_mask);
        if self.last_key == Some(key) {
            return;
        }
        let block = draw.uniform_block_with_bound(layer_rect, srgb_blend, bound_mask);
        staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&block));
        self.last_key = Some(key);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        cache: &Cache,
        staging: &rune_staging::Staging,
        draw: &ElementShaderDraw,
        draw_idx: usize,
        pipeline_hash: u64,
        layer_rect: [f32; 4],
        srgb_blend: bool,
        images: &[Option<(crate::upload::ImageSlotTexture, wgpu::BindGroup)>],
        page_bindings: &crate::layers::bindings::PageBindings,
    ) {
        self.pipeline_hash = Some(pipeline_hash);
        self.size = [layer_rect[2], layer_rect[3]];
        self.pending_layer_rect = layer_rect;
        self.pending_srgb_blend = srgb_blend;
        self.pending_draw_idx = Some(draw_idx);
        self.needed_slots = std::array::from_fn(|i| {
            let tex = draw.textures[i];
            tex.page.map(|p| (p as usize, tex.content_tag))
        });
        self.sync_textures(device, cache, images, page_bindings);
        self.write_uniforms_if_needed(staging, draw, layer_rect, srgb_blend);
    }

    /// Re-synchronizes auxiliary texture bindings after `Renderer::upload_images` creates or
    /// replaces atlas pages (handling both normal and prepare-before-upload call orders).
    pub fn sync_image_bindings(
        &mut self,
        device: &wgpu::Device,
        cache: &Cache,
        staging: Option<&rune_staging::Staging>,
        pending_shaders: &[ElementShaderDraw],
        images: &[Option<(crate::upload::ImageSlotTexture, wgpu::BindGroup)>],
        page_bindings: &crate::layers::bindings::PageBindings,
    ) {
        if !self.active()
            || (self.needed_slots.iter().all(Option::is_none)
                && self.bound_pages.iter().all(Option::is_none))
        {
            return;
        }
        let changed = self.sync_textures(device, cache, images, page_bindings);
        if (changed || self.last_key.is_none())
            && let Some(staging) = staging
            && let Some(draw_idx) = self.pending_draw_idx
            && let Some(draw) = pending_shaders.get(draw_idx)
        {
            self.write_uniforms_if_needed(
                staging,
                draw,
                self.pending_layer_rect,
                self.pending_srgb_blend,
            );
        }
    }
}
