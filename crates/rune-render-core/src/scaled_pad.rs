//! Reusable padded offscreen texture, blit descriptor buffers, and bind-group cache for
//! `Renderer::draw_scaled_target_range_with` when `backdrop_pad != [0; 4]`.

use std::sync::Arc;

use crate::layers_core::encode_tracker::TargetEncodeSync;
use crate::{Globals, Instance};

const GLOBALS_BYTES: usize = std::mem::size_of::<Globals>();
const INSTANCE_BYTES: usize = std::mem::size_of::<Instance>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScaledPadKey {
    pub padded_w: u32,
    pub padded_h: u32,
    pub format: rune_gpu::TextureFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScaledPadBindKey {
    pub bind_gen: u64,
    pub layer_bindings: u64,
}

/// Host-hook health snapshot matching `DescriptorCtx::from_renderer`: absent hooks or a lost
/// device yield `None` so cached GPU handles are neither reused nor retained without observability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScaledPadHealth {
    pub error_gen: u64,
}

#[inline]
pub(super) fn scaled_pad_health(error_gen: u64, device_lost: bool) -> Option<ScaledPadHealth> {
    if device_lost {
        return None;
    }
    Some(ScaledPadHealth { error_gen })
}

#[inline]
pub(super) fn scaled_pad_reusable(cached_error_gen: u64, health: Option<ScaledPadHealth>) -> bool {
    health.is_some_and(|h| h.error_gen == cached_error_gen)
}

/// Removes the cached entry from `slot` (preventing re-entrant aliasing) and returns it only when
/// `keep` approves; rejected entries drop immediately so invalid GPU handles are not retained.
#[inline]
pub(super) fn take_reusable_slot<T>(slot: &mut Option<T>, keep: impl FnOnce(&T) -> bool) -> Option<T> {
    let item = slot.take()?;
    if keep(&item) {
        return Some(item);
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScaledPadBufferPlan {
    pub recreate_buffers: bool,
    pub write_globals: bool,
    pub write_fallback: bool,
    pub write_quad: bool,
}

pub(super) fn plan_scaled_pad_buffers(
    size_mismatch: bool,
    has_unsubmitted_readers: bool,
    globals_dirty: bool,
    fallback_dirty: bool,
    quad_dirty: bool,
) -> ScaledPadBufferPlan {
    if size_mismatch || (has_unsubmitted_readers && (globals_dirty || fallback_dirty || quad_dirty)) {
        return ScaledPadBufferPlan {
            recreate_buffers: true,
            write_globals: true,
            write_fallback: true,
            write_quad: true,
        };
    }
    ScaledPadBufferPlan {
        recreate_buffers: false,
        write_globals: globals_dirty,
        write_fallback: fallback_dirty,
        write_quad: quad_dirty,
    }
}

/// Two-step active-trim helper: keeps the scratch warm while used, clears the latch, and returns
/// `true` to drop on the next trim cycle if no padded scaled draw ran in between.
#[inline]
pub(super) fn step_scaled_pad_trim(used_since_trim: &mut bool) -> bool {
    if *used_since_trim {
        *used_since_trim = false;
        return false;
    }
    true
}

/// Reusable padded offscreen texture, blit descriptor buffers, and bind group for padded scaled
/// draws.
#[doc(hidden)]
pub struct ScaledPadScratch {
    tex_key: ScaledPadKey,
    pub(super) pad_tex: rune_staging::OwnedTexture,
    pub(super) pad_view: rune_gpu::TextureView,
    pub(super) blit_globals: rune_staging::OwnedBuffer,
    pub(super) quad_buf: rune_staging::OwnedBuffer,
    pub(super) buf_sync: Arc<TargetEncodeSync>,
    last_globals: Option<[u8; GLOBALS_BYTES]>,
    last_quad: Option<[u8; INSTANCE_BYTES]>,
    fallback_zeroed: bool,
    error_gen: u64,
    pub(super) bind_group: Option<rune_gpu::BindGroup>,
    pub(super) bind_key: ScaledPadBindKey,
    pub(super) used_since_trim: bool,
}

fn alloc_texture(
    device: &rune_gpu::Device,
    key: ScaledPadKey,
) -> (rune_staging::OwnedTexture, rune_gpu::TextureView) {
    let tex = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("scaled backdrop pad"),
        size: rune_gpu::Extent3d { width: key.padded_w, height: key.padded_h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: key.format,
        view_formats: &[],
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
    }));
    let view = tex.create_view(&rune_gpu::TextureViewDescriptor::default());
    (tex, view)
}

fn alloc_buffers(
    device: &rune_gpu::Device,
    globals_size: u64,
) -> (rune_staging::OwnedBuffer, rune_staging::OwnedBuffer) {
    // Match `Renderer::globals` sizing (`globals_target_offset + 16`) so
    // `Self::bind_group(..., None)` binds the trailing 16-byte fallback slot at
    // `blit_globals.size() - 16` with proper uniform-buffer offset alignment.
    let blit_globals = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("scaled backdrop blit globals"),
        size: globals_size,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let quad_buf = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("scaled backdrop blit quad"),
        size: INSTANCE_BYTES as u64,
        usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    (blit_globals, quad_buf)
}

impl ScaledPadScratch {
    pub(super) fn new(
        device: &rune_gpu::Device,
        tex_key: ScaledPadKey,
        globals_size: u64,
        error_gen: u64,
    ) -> Self {
        let (pad_tex, pad_view) = alloc_texture(device, tex_key);
        let (blit_globals, quad_buf) = alloc_buffers(device, globals_size);
        Self {
            tex_key,
            pad_tex,
            pad_view,
            blit_globals,
            quad_buf,
            buf_sync: Arc::new(TargetEncodeSync::default()),
            last_globals: None,
            last_quad: None,
            fallback_zeroed: false,
            error_gen,
            bind_group: None,
            bind_key: ScaledPadBindKey { bind_gen: 0, layer_bindings: 0 },
            used_since_trim: true,
        }
    }

    #[inline]
    pub(super) fn is_healthy_for(&self, health: Option<ScaledPadHealth>) -> bool {
        scaled_pad_reusable(self.error_gen, health)
    }

    /// Logical GPU `(texture_bytes, uniform_bytes, vertex_bytes)` owned by this cached scratch.
    #[inline]
    pub(crate) fn residency_bytes(&self) -> (u64, u64, u64) {
        (
            crate::residency::texture_logical_bytes(&self.pad_tex),
            self.blit_globals.size(),
            self.quad_buf.size(),
        )
    }

    #[inline]
    pub(crate) fn is_used_since_trim(&self) -> bool {
        self.used_since_trim
    }

    pub(super) fn ensure_texture(&mut self, device: &rune_gpu::Device, tex_key: ScaledPadKey) {
        if self.tex_key == tex_key {
            return;
        }
        (self.pad_tex, self.pad_view) = alloc_texture(device, tex_key);
        self.tex_key = tex_key;
        self.bind_group = None;
    }

    pub(super) fn sync_buffers(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        globals_size: u64,
        globals_bytes: &[u8],
        quad_bytes: &[u8],
        force_recreate: bool,
    ) {
        let plan = plan_scaled_pad_buffers(
            force_recreate || self.blit_globals.size() != globals_size,
            self.buf_sync.has_unsubmitted_readers(),
            self.last_globals.as_ref().is_none_or(|b| b.as_slice() != globals_bytes),
            !self.fallback_zeroed,
            self.last_quad.as_ref().is_none_or(|b| b.as_slice() != quad_bytes),
        );
        if plan.recreate_buffers {
            (self.blit_globals, self.quad_buf) = alloc_buffers(device, globals_size);
            self.buf_sync = Arc::new(TargetEncodeSync::default());
            self.last_globals = None;
            self.last_quad = None;
            self.fallback_zeroed = false;
            self.bind_group = None;
        }
        if plan.write_globals {
            queue.write_buffer(&self.blit_globals, 0, globals_bytes);
            self.last_globals.get_or_insert([0u8; GLOBALS_BYTES]).copy_from_slice(globals_bytes);
        }
        if plan.write_fallback {
            let off = crate::upload::globals_fallback_offset(self.blit_globals.size());
            queue.write_buffer(&self.blit_globals, off, &crate::upload::ZERO_PROJECTION);
            self.fallback_zeroed = true;
        }
        if plan.write_quad {
            queue.write_buffer(&self.quad_buf, 0, quad_bytes);
            self.last_quad.get_or_insert([0u8; INSTANCE_BYTES]).copy_from_slice(quad_bytes);
        }
    }
}
