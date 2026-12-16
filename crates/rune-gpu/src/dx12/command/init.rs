//! DX12 per-subresource lazy zero-initialization and explicit buffer/texture clear commands.
//!
//! Owned `RENDER_ATTACHMENT` textures start with every `(mip, layer)` marked uninitialized in
//! [`LazyInit`]. Before any copy destination write (including full-extent copies, so D3D12
//! render-target DCC metadata on GPUs such as AMD Vega is initialized prior to
//! `RENDER_TARGET -> COPY_DEST` decompression), copy source read, or SRV/UAV bind, uninitialized
//! subresources are transitioned through the encoder's state tracker and cleared via
//! `ClearRenderTargetView` / `ClearDepthStencilView`. Per-encoder outcomes stay local until
//! `Dx12Queue::submit` so abandoned encoders never mark unsubmitted clears initialized.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView};
use crate::dx12::{Dx12Error, map_texture_format};
use crate::lazy_init::{
    Effect, Event, LazyInit, LoadKind, Shape, State, StoreKind, Subresource, SubresourceRange,
};
use crate::types;
use crate::win_com::d3d12::*;

use super::{Dx12CommandEncoder, RetainedResources};

/// Deferred per-subresource lazy-init updates recorded on a single encoder or upload batch.
///
/// Retains a strong [`Arc<LazyInit>`] so the pointer-derived map key cannot be recycled before
/// commit, and applies updates to the shared [`LazyInit`] only inside `Dx12Queue::submit`.
pub(crate) struct PendingLazyInit {
    lazy: Arc<LazyInit>,
    mips: u32,
    /// Indexed by `layer * mips + mip`: `Some(true)` = initialized, `Some(false)` = discarded.
    ops: Vec<Option<bool>>,
}

impl PendingLazyInit {
    fn new(lazy: Arc<LazyInit>, mips: u32, layers: u32) -> Self {
        let mips = mips.max(1);
        let count = (mips as usize).saturating_mul(layers.max(1) as usize);
        Self { lazy, mips, ops: vec![None; count] }
    }

    #[inline]
    fn index(&self, mip: u32, layer: u32) -> Option<usize> {
        (layer as usize)
            .checked_mul(self.mips as usize)
            .and_then(|v| v.checked_add(mip as usize))
            .filter(|&i| i < self.ops.len())
    }

    /// Commits every recorded per-subresource init or discard outcome to the shared tracker.
    pub(crate) fn commit(self) {
        let mips = self.mips as usize;
        for (idx, state) in self.ops.into_iter().enumerate() {
            let Some(initialized) = state else { continue };
            let sub = Subresource { mip: (idx % mips) as u32, layer: (idx / mips) as u32 };
            if initialized {
                let effects = self.lazy.step(Event::WriteFull(SubresourceRange::single(sub.mip, sub.layer)));
                debug_assert!(effects.is_empty());
            } else {
                self.lazy.mark_discarded(sub);
            }
        }
    }
}

fn record_local_state(
    map: &mut HashMap<usize, PendingLazyInit>,
    lazy: &Arc<LazyInit>,
    mips: u32,
    layers: u32,
    mip: u32,
    layer: u32,
    initialized: bool,
) {
    let id = Arc::as_ptr(lazy).addr();
    let entry = map.entry(id).or_insert_with(|| PendingLazyInit::new(Arc::clone(lazy), mips, layers));
    if let Some(idx) = entry.index(mip, layer) {
        entry.ops[idx] = Some(initialized);
    }
}

#[inline]
fn is_array_view(texture: &Dx12Texture, view_dim: types::TextureViewDimension, base_layer: u32) -> bool {
    texture.array_layer_count > 1
        || base_layer > 0
        || matches!(
            view_dim,
            types::TextureViewDimension::D2Array
                | types::TextureViewDimension::Cube
                | types::TextureViewDimension::CubeArray
        )
}

/// Builds a `D3D12_RENDER_TARGET_VIEW_DESC` targeting the exact mip and array/depth slice.
pub(crate) fn build_rtv_desc(
    texture: &Dx12Texture,
    format: types::TextureFormat,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    base_layer: u32,
    layer_count: u32,
) -> D3D12_RENDER_TARGET_VIEW_DESC {
    let mut desc = D3D12_RENDER_TARGET_VIEW_DESC {
        Format: map_texture_format(format),
        ..Default::default()
    };
    let is_array = is_array_view(texture, view_dim, base_layer);
    if texture.dimension == types::TextureDimension::D3 {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
        desc.Anonymous.Texture3D = D3D12_TEX3D_RTV {
            MipSlice: base_mip,
            FirstWSlice: 0,
            WSize: (texture.size.depth_or_array_layers >> base_mip).max(1),
        };
    } else if texture.sample_count > 1 {
        if is_array {
            desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMSARRAY;
            desc.Anonymous.Texture2DMSArray = D3D12_TEX2DMS_ARRAY_RTV {
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
            };
        } else {
            desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMS;
        }
    } else if is_array {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
        desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_RTV {
            MipSlice: base_mip,
            FirstArraySlice: base_layer,
            ArraySize: layer_count,
            PlaneSlice: 0,
        };
    } else {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
        desc.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: base_mip, PlaneSlice: 0 };
    }
    desc
}

/// Builds a `D3D12_DEPTH_STENCIL_VIEW_DESC` targeting the exact mip and array slice.
pub(crate) fn build_dsv_desc(
    texture: &Dx12Texture,
    format: types::TextureFormat,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    base_layer: u32,
    layer_count: u32,
) -> D3D12_DEPTH_STENCIL_VIEW_DESC {
    let mut desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: map_texture_format(format),
        Flags: D3D12_DSV_FLAG_NONE,
        ..Default::default()
    };
    let is_array = is_array_view(texture, view_dim, base_layer);
    if texture.sample_count > 1 {
        if is_array {
            desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY;
            desc.Anonymous.Texture2DMSArray = D3D12_TEX2DMS_ARRAY_DSV {
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
            };
        } else {
            desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMS;
        }
    } else if is_array {
        desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DARRAY;
        desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_DSV {
            MipSlice: base_mip,
            FirstArraySlice: base_layer,
            ArraySize: layer_count,
        };
    } else {
        desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
        desc.Anonymous.Texture2D = D3D12_TEX2D_DSV { MipSlice: base_mip };
    }
    desc
}

#[inline]
fn dsv_clear_flags_for_aspect(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> D3D12_CLEAR_FLAGS {
    let mut flags = D3D12_CLEAR_FLAGS(0);
    let want_depth = matches!(aspect, types::TextureAspect::All | types::TextureAspect::DepthOnly);
    let want_stencil = matches!(aspect, types::TextureAspect::All | types::TextureAspect::StencilOnly);
    if want_depth && (format.has_depth_aspect() || format == types::TextureFormat::Stencil8) {
        flags |= D3D12_CLEAR_FLAG_DEPTH;
    }
    if want_stencil && format.has_stencil_aspect() {
        flags |= D3D12_CLEAR_FLAG_STENCIL;
    }
    flags
}

#[inline]
fn dsv_clear_flags(format: types::TextureFormat) -> D3D12_CLEAR_FLAGS {
    dsv_clear_flags_for_aspect(format, types::TextureAspect::All)
}

#[inline]
fn to_load_kind<V>(op: types::LoadOp<V>) -> LoadKind {
    match op {
        types::LoadOp::Clear(_) => LoadKind::Clear,
        types::LoadOp::Load => LoadKind::Load,
        types::LoadOp::DontCare(_) => LoadKind::DontCare,
    }
}

#[inline]
fn should_promote_attach(uninit: bool, load: LoadKind, store: StoreKind) -> bool {
    let mut state = if uninit { State::new(Shape::new(1, 1)) } else { State::Initialized };
    crate::lazy_init::step(&mut state, Event::Attach { sub: Subresource { mip: 0, layer: 0 }, load, store })
        .into_iter()
        .any(|e| matches!(e, Effect::PromoteLoadToClear))
}

/// Clears `(mip, layer)` directly on `list` when uninitialized, before a staged upload copy.
///
/// Records the pending init entry in `local` for commit when `Dx12Queue::submit` executes `list`.
pub(crate) fn ensure_subresource_initialized_direct(
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    mip: u32,
    layer: u32,
    local: &mut HashMap<usize, PendingLazyInit>,
    retained: &mut RetainedResources,
) -> Result<(), Dx12Error> {
    let Some(lazy) = &texture.lazy_init else { return Ok(()) };
    if local.is_empty() && !lazy.has_uninit() {
        return Ok(());
    }
    let id = Arc::as_ptr(lazy).addr();
    let local_val = local.get(&id).and_then(|e| e.index(mip, layer).and_then(|i| e.ops[i]));
    let uninit = match local_val {
        Some(initialized) => !initialized,
        None => lazy.has_uninit() && !lazy.uninit_in(SubresourceRange::single(mip, layer)).is_empty(),
    };
    if !uninit {
        return Ok(());
    }
    if let Some(view) = texture.create_clear_view(mip, layer)? {
        let sub = texture.calc_subresource(mip, layer);
        if let Some(rtv) = view.rtv() {
            texture.transition_subresource_on(list, sub, D3D12_RESOURCE_STATE_RENDER_TARGET);
            // SAFETY: `rtv` is a live CPU descriptor on `texture` in `RENDER_TARGET` state, kept
            // in `retained.views` until this submission's fence completes.
            unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
        } else if let Some(dsv) = view.dsv() {
            let flags = dsv_clear_flags(texture.format);
            if flags.0 != 0 {
                texture.transition_subresource_on(list, sub, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                // SAFETY: `dsv` is a live CPU descriptor on `texture` in `DEPTH_WRITE` state, kept
                // in `retained.views` until this submission's fence completes.
                unsafe { list.ClearDepthStencilView(dsv, flags, 0.0, 0, None) };
            }
        }
        retained.views.push(view);
        retained.textures.push(texture.clone());
    }
    record_local_state(local, lazy, texture.mip_level_count, texture.array_layer_count, mip, layer, true);
    Ok(())
}

impl Dx12CommandEncoder {
    fn is_subresource_uninit(&self, texture: &Dx12Texture, mip: u32, layer: u32) -> bool {
        let Some(lazy) = &texture.lazy_init else { return false };
        let id = Arc::as_ptr(lazy).addr();
        if let Some(entry) = self.local_lazy_init.get(&id)
            && let Some(idx) = entry.index(mip, layer)
            && let Some(initialized) = entry.ops[idx]
        {
            return !initialized;
        }
        if !lazy.has_uninit() {
            return false;
        }
        if self.device.sync.upload_ring.is_subresource_staged_for_init(id, mip, layer) {
            return false;
        }
        !lazy.uninit_in(SubresourceRange::single(mip, layer)).is_empty()
    }

    pub(super) fn ensure_subresource_initialized(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
    ) -> Result<(), Dx12Error> {
        let Some(lazy) = &texture.lazy_init else { return Ok(()) };
        if !self.is_subresource_uninit(texture, mip, layer) {
            return Ok(());
        }
        if let Some(view) = texture.create_clear_view(mip, layer)? {
            let sub = texture.calc_subresource(mip, layer);
            if let Some(rtv) = view.rtv() {
                self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_RENDER_TARGET);
                self.retained.views.push(view);
                self.retained.textures.push(texture.clone());
                let list = self.ensure_list()?;
                // SAFETY: `rtv` is retained through fence completion and transitioned to `RENDER_TARGET`.
                unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
                self.stats.commands += 1;
            } else if let Some(dsv) = view.dsv() {
                let flags = dsv_clear_flags(texture.format);
                if flags.0 != 0 {
                    self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                    self.retained.views.push(view);
                    self.retained.textures.push(texture.clone());
                    let list = self.ensure_list()?;
                    // SAFETY: `dsv` is retained through fence completion and transitioned to `DEPTH_WRITE`.
                    unsafe { list.ClearDepthStencilView(dsv, flags, 0.0, 0, None) };
                    self.stats.commands += 1;
                }
            }
        }
        record_local_state(
            &mut self.local_lazy_init,
            lazy,
            texture.mip_level_count,
            texture.array_layer_count,
            mip,
            layer,
            true,
        );
        Ok(())
    }

    pub(super) fn ensure_view_initialized(&mut self, view: &Dx12TextureView) -> Result<(), Dx12Error> {
        let Some(lazy) = &view.texture.lazy_init else { return Ok(()) };
        if self.local_lazy_init.is_empty() && !lazy.has_uninit() {
            return Ok(());
        }
        for layer in view.base_layer..view.base_layer.saturating_add(view.layer_count) {
            for mip in view.base_mip..view.base_mip.saturating_add(view.mip_count) {
                self.ensure_subresource_initialized(&view.texture, mip, layer)?;
            }
        }
        Ok(())
    }

    pub(super) fn resolve_color_attachment_lazy_init(
        &mut self,
        view: &Dx12TextureView,
        ops: types::Operations<types::Color>,
    ) -> types::LoadOp<types::Color> {
        let Some(lazy) = &view.texture.lazy_init else { return ops.load };
        let next_init = ops.store == types::StoreOp::Store;
        if next_init && self.local_lazy_init.is_empty() && !lazy.has_uninit() {
            return ops.load;
        }
        let load_kind = to_load_kind(ops.load);
        let store_kind = if next_init { StoreKind::Store } else { StoreKind::Discard };
        let mut promote = false;
        for layer in view.base_layer..view.base_layer.saturating_add(view.layer_count) {
            let uninit = self.is_subresource_uninit(&view.texture, view.base_mip, layer);
            promote |= should_promote_attach(uninit, load_kind, store_kind);
            record_local_state(
                &mut self.local_lazy_init,
                lazy,
                view.texture.mip_level_count,
                view.texture.array_layer_count,
                view.base_mip,
                layer,
                next_init,
            );
        }
        if promote { types::LoadOp::Clear(types::Color::TRANSPARENT) } else { ops.load }
    }

    pub(super) fn resolve_depth_stencil_lazy_init(
        &mut self,
        view: &Dx12TextureView,
        depth_ops: Option<types::Operations<f32>>,
        stencil_ops: Option<types::Operations<u32>>,
    ) -> (Option<types::Operations<f32>>, Option<types::Operations<u32>>) {
        let Some(lazy) = &view.texture.lazy_init else { return (depth_ops, stencil_ops) };
        let has_depth = view.texture.format.has_depth_aspect()
            || view.texture.format == types::TextureFormat::Stencil8;
        let has_stencil = view.texture.format.has_stencil_aspect();
        let next_init = (!has_depth || depth_ops.is_none_or(|o| o.store == types::StoreOp::Store))
            && (!has_stencil || stencil_ops.is_none_or(|o| o.store == types::StoreOp::Store));
        if next_init && self.local_lazy_init.is_empty() && !lazy.has_uninit() {
            return (depth_ops, stencil_ops);
        }
        let store_kind = if next_init { StoreKind::Store } else { StoreKind::Discard };
        let mut promote_depth = false;
        let mut promote_stencil = false;
        for layer in view.base_layer..view.base_layer.saturating_add(view.layer_count) {
            let uninit = self.is_subresource_uninit(&view.texture, view.base_mip, layer);
            if has_depth {
                let load = depth_ops.map_or(LoadKind::Load, |o| to_load_kind(o.load));
                promote_depth |= should_promote_attach(uninit, load, store_kind);
            }
            if has_stencil {
                let load = stencil_ops.map_or(LoadKind::Load, |o| to_load_kind(o.load));
                promote_stencil |= should_promote_attach(uninit, load, store_kind);
            }
            record_local_state(
                &mut self.local_lazy_init,
                lazy,
                view.texture.mip_level_count,
                view.texture.array_layer_count,
                view.base_mip,
                layer,
                next_init,
            );
        }
        let out_depth = if promote_depth {
            Some(types::Operations {
                load: types::LoadOp::Clear(0.0),
                store: depth_ops.map_or(types::StoreOp::Store, |o| o.store),
            })
        } else {
            depth_ops
        };
        let out_stencil = if promote_stencil {
            Some(types::Operations {
                load: types::LoadOp::Clear(0),
                store: stencil_ops.map_or(types::StoreOp::Store, |o| o.store),
            })
        } else {
            stencil_ops
        };
        (out_depth, out_stencil)
    }

    /// Zero-fills a subrange of `buffer` via the device upload ring.
    pub fn clear_buffer(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), Dx12Error> {
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        if len == 0 {
            return Ok(());
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Dx12Error::InvalidArgument("clear_buffer range overflow".into()))?;
        if end > buffer.size() {
            return Err(Dx12Error::InvalidArgument("clear_buffer range out of bounds".into()));
        }
        let mut slice = self
            .device
            .sync
            .upload_ring
            .alloc_upload_slice(&self.device.raw, len, 4)?;
        slice.as_mut_slice().fill(0);
        let src_res = slice.upload_ref.resource.clone();
        let src_offset = slice.upload_ref.offset;
        // Retain `slice` (keeping its upload slab lease pinned) until GPU fence completion.
        self.retained.upload_slices.push(slice);
        self.queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained.buffers.push(buffer.clone());
        let list = self.ensure_list()?;
        // SAFETY: validated zero-filled upload slice retained through submit completion.
        unsafe {
            list.CopyBufferRegion(&buffer.resource, offset, &src_res, src_offset, len);
        }
        self.stats.commands += 1;
        Ok(())
    }

    /// Zero-clears subresources of `texture` (RTV/DSV clear when supported), targeting each
    /// exact `(mip, layer)` slice.
    pub fn clear_texture(
        &mut self,
        texture: &Dx12Texture,
        range: &types::ImageSubresourceRange,
    ) -> Result<(), Dx12Error> {
        let raw_mips = range.mip_range(texture.mip_level_count);
        let raw_layers = range.layer_range(texture.array_layer_count);
        let mips = raw_mips.start..raw_mips.end.min(texture.mip_level_count);
        let layers = raw_layers.start..raw_layers.end.min(texture.array_layer_count);
        for layer in layers {
            for mip in mips.clone() {
                if let Ok(Some(view)) = texture.create_clear_view(mip, layer) {
                    if let Some(rtv) = view.rtv() {
                        self.queue_texture_view(&view, D3D12_RESOURCE_STATE_RENDER_TARGET);
                        self.retained.views.push(view);
                        self.retained.textures.push(texture.clone());
                        let list = self.ensure_list()?;
                        // SAFETY: valid RTV handle in `RENDER_TARGET` state.
                        unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
                        self.stats.commands += 1;
                        if let Some(lazy) = &texture.lazy_init {
                            record_local_state(
                                &mut self.local_lazy_init,
                                lazy,
                                texture.mip_level_count,
                                texture.array_layer_count,
                                mip,
                                layer,
                                true,
                            );
                        }
                    } else if let Some(dsv) = view.dsv() {
                        let flags = dsv_clear_flags_for_aspect(texture.format, range.aspect);
                        if flags.0 != 0 {
                            self.queue_texture_view(&view, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                            self.retained.views.push(view);
                            self.retained.textures.push(texture.clone());
                            let list = self.ensure_list()?;
                            // SAFETY: valid DSV handle in `DEPTH_WRITE` state.
                            unsafe { list.ClearDepthStencilView(dsv, flags, 0.0, 0, None) };
                            self.stats.commands += 1;
                            let all_flags = dsv_clear_flags(texture.format);
                            if (flags.0 & all_flags.0) == all_flags.0
                                && let Some(lazy) = &texture.lazy_init
                            {
                                record_local_state(
                                    &mut self.local_lazy_init,
                                    lazy,
                                    texture.mip_level_count,
                                    texture.array_layer_count,
                                    mip,
                                    layer,
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, not(feature = "test-gpu-noop")))]
#[path = "init_tests.rs"]
mod tests;
