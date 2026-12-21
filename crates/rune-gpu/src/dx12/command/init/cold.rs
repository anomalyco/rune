//! Outlined cold DX12 lazy zero-initialization paths: submit-time preamble clearing,
//! direct upload-target subresource clears, inline discard-to-load clears, and shadow commit/rollback.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_alloc::{SmallBuf, SmallVec};
use rune_core::FxHashMap;

use crate::dx12::Dx12Error;
use crate::dx12::sync::{Dx12SyncState, PendingPreamble};
use crate::dx12::upload::{
    Dx12Texture, Dx12TextureView, UploadRing, emit_non_rtds_zero_subresource,
};
use crate::lazy_init::{Event, LazyInit, Subresource, SubresourceRange};
use crate::win_com::d3d12::{
    D3D12_CLEAR_FLAGS, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_RENDER_TARGET,
    ID3D12Device, ID3D12GraphicsCommandList,
};

use super::super::buf_init;
use super::super::clear::dsv_clear_planes;
use super::super::{Dx12CommandBuffer, EncoderRecorder, RetainedResources};
use super::{
    LazyInitShadow, PendingLazyBuf, PreparedInlineClear, PreparedInlineClears, active_lazy_init,
    is_depth_stencil_format, lazy_init_plane_count, plane_dsv_clear_flag,
};

#[inline]
fn clear_and_cap_shadow_map<K: Eq + core::hash::Hash, V>(map: &mut FxHashMap<K, V>) {
    map.clear();
    if map.capacity() > super::super::scratch::SCRATCH_MAP_RETAIN_CAP {
        map.shrink_to(0);
    }
}

impl LazyInitShadow {
    #[inline(never)]
    pub(super) fn commit_in_place(&mut self) -> Option<Arc<AtomicBool>> {
        clear_and_cap_shadow_map(&mut self.saved_tex_states);
        clear_and_cap_shadow_map(&mut self.saved_buf_states);
        for (_, buf) in self.buf_zeroed.drain() { buf.needs_zero_init.store(false, Ordering::Release); }
        clear_and_cap_shadow_map(&mut self.buf_zeroed);
        for (_, entry) in self.entries.drain() {
            let mips = entry.mips as usize;
            for (idx, state) in entry.ops.into_iter().enumerate() {
                let Some(initialized) = state else { continue };
                let sub = Subresource { mip: (idx % mips) as u32, layer: (idx / mips) as u32 };
                if initialized {
                    let effects = entry
                        .lazy
                        .step(Event::WriteFull(SubresourceRange::single(sub.mip, sub.layer)));
                    debug_assert!(effects.is_empty());
                } else {
                    entry.lazy.mark_discarded(sub);
                }
            }
        }
        clear_and_cap_shadow_map(&mut self.entries);
        let zero_flag = self.pending_zero_init.take();
        if let Some(flag) = &zero_flag {
            flag.store(false, Ordering::Release);
        }
        zero_flag
    }

    #[cold] #[inline(never)]
    pub(super) fn rollback(&mut self) {
        if !self.saved_tex_states.is_empty() {
            for (_, (tex, orig)) in self.saved_tex_states.drain() {
                *tex.subresource_states.lock().unwrap_or_else(|e| e.into_inner()) = orig;
            }
        }
        clear_and_cap_shadow_map(&mut self.saved_tex_states);
        if !self.saved_buf_states.is_empty() {
            for (_, (buf, orig)) in self.saved_buf_states.drain() {
                *buf.state.lock().unwrap_or_else(|e| e.into_inner()) = orig;
            }
        }
        clear_and_cap_shadow_map(&mut self.saved_buf_states);
        clear_and_cap_shadow_map(&mut self.buf_zeroed);
        clear_and_cap_shadow_map(&mut self.entries);
        self.pending_zero_init = None;
    }
}

#[cold] #[inline(never)]
fn emit_clear_direct(
    list: &ID3D12GraphicsCommandList, texture: &Dx12Texture, view: &Dx12TextureView,
    mip: u32, layer: u32, dsv_flags: D3D12_CLEAR_FLAGS, shadow: &mut LazyInitShadow,
) {
    shadow.save_tex_state(texture);
    if let Some(rtv) = view.rtv() {
        let sub = texture.calc_subresource(mip, layer);
        texture.transition_subresource_on(list, sub, D3D12_RESOURCE_STATE_RENDER_TARGET);
        // SAFETY: `rtv` is a live CPU descriptor on `texture` in `RENDER_TARGET` state, kept in
        // `retained.views` by the caller until this submission's fence completes.
        unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
    } else if let Some(dsv) = view.dsv() && dsv_flags.0 != 0 {
        let (planes, len) = dsv_clear_planes(texture.format, dsv_flags);
        for &plane in &planes[..len] {
            let sub = texture.calc_subresource_plane(mip, layer, plane);
            texture.transition_subresource_on(list, sub, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        }
        // SAFETY: `dsv` is a live CPU descriptor on `texture` whose cleared plane(s) are in
        // `DEPTH_WRITE` state, kept in `retained.views` by the caller until fence completion.
        unsafe { list.ClearDepthStencilView(dsv, dsv_flags, 0.0, 0, None) };
    }
}

struct ClearTask<'a> {
    texture: &'a Dx12Texture,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    view: Option<Dx12TextureView>,
}

#[inline(never)]
pub(super) fn build_lazy_init_preamble_cold(
    sync: &Dx12SyncState, cb: &Dx12CommandBuffer,
    preamble: &mut PendingPreamble<'_>, shadow: &mut LazyInitShadow,
) -> Result<(), Dx12Error> {
    let recorded = &cb.scratch.lazy_init_ops;
    let bufs = buf_init::collect_pending_buffer_inits(&cb.scratch.initial_buf_states, shadow);
    if recorded.is_empty() && bufs.entries.is_empty() { return Ok(()); }
    let mut tasks: SmallBuf<ClearTask<'_>, 8> = SmallBuf::new();
    let mut updates: SmallVec<(usize, u32, u32, u32, bool), 16> = SmallVec::new();
    for (rec_idx, rec) in recorded.iter().enumerate() {
        let is_ds = is_depth_stencil_format(rec.texture.format);
        let all_init_and_unshadowed =
            !rec.lazy.has_uninit() && !shadow.has_entry(Arc::as_ptr(&rec.lazy).addr());
        for layer in 0..rec.layers {
            for mip in 0..rec.mips {
                let (mut need_color, mut dsv_flags) = (false, D3D12_CLEAR_FLAGS(0));
                for plane in 0..rec.planes {
                    let Some(slot) = rec.slot(mip, layer, plane) else { continue };
                    if !all_init_and_unshadowed
                        && slot.first_use_needs_clear
                        && shadow.is_uninit(&rec.lazy, rec.layers, mip, layer, plane)
                    {
                        if is_ds { dsv_flags |= plane_dsv_clear_flag(rec.texture.format, plane); } else { need_color = true; }
                    }
                    if !all_init_and_unshadowed || !slot.final_init {
                        updates.push((rec_idx, mip, layer, plane, slot.final_init));
                    }
                }
                if need_color || dsv_flags.0 != 0 {
                    let view = rec.texture.create_clear_view(mip, layer)?;
                    tasks.push(ClearTask { texture: &rec.texture, mip, layer, dsv_flags, view });
                }
            }
        }
    }
    if !tasks.is_empty() || bufs.needs_zero_copy {
        let device = &sync.device;
        let ring = &sync.upload_ring;
        let (list, scratch) = preamble.get_or_open(
            "CreateCommandAllocator(lazy_init_preamble)",
            "CreateCommandList(lazy_init_preamble)",
        )?;
        let mut commands =
            buf_init::zero_pending_buffers(device, ring, list, &bufs, shadow, &mut scratch.retained)?;
        for task in tasks {
            if let Some(view) = task.view {
                emit_clear_direct(list, task.texture, &view, task.mip, task.layer, task.dsv_flags, shadow);
                scratch.retained.views.push(view);
                scratch.retained.textures.push(task.texture.clone());
                commands = commands.saturating_add(1);
            } else {
                commands = commands.saturating_add(emit_non_rtds_zero_subresource(
                    device, ring, list, task.texture, task.mip, task.layer, task.dsv_flags, shadow, &mut scratch.retained,
                )?);
            }
        }
        preamble.add_commands(commands);
    }
    for (buf, _) in bufs.entries { shadow.mark_buffer_zeroed(buf); }
    for (rec_idx, mip, layer, plane, final_init) in updates {
        let rec = &recorded[rec_idx];
        shadow.set(&rec.lazy, rec.mips, rec.layers, rec.planes, mip, layer, plane, final_init);
    }
    Ok(())
}

pub(super) struct DirectInitTarget<'a> {
    pub(super) texture: &'a Dx12Texture,
    pub(super) lazy: &'a Arc<LazyInit>,
    pub(super) mip: u32,
    pub(super) layer: u32,
    pub(super) skip_clear: bool,
}

#[cold] #[inline(never)]
pub(super) fn finish_subresource_init_direct(
    device: &ID3D12Device, ring: &UploadRing, list: &ID3D12GraphicsCommandList,
    target: DirectInitTarget<'_>, shadow: &mut LazyInitShadow, retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    let DirectInitTarget { texture, lazy, mip, layer, skip_clear } = target;
    let planes = lazy_init_plane_count(texture.format);
    let is_ds = is_depth_stencil_format(texture.format);
    let mut need_color = false;
    let mut dsv_flags = D3D12_CLEAR_FLAGS(0);
    for plane in 0..planes {
        if shadow.is_uninit(lazy, texture.array_layer_count, mip, layer, plane) {
            if is_ds {
                dsv_flags |= plane_dsv_clear_flag(texture.format, plane);
            } else {
                need_color = true;
            }
        }
    }
    if !need_color && dsv_flags.0 == 0 {
        return Ok(0);
    }
    let commands = if !skip_clear {
        if let Some(view) = texture.create_clear_view(mip, layer)? {
            emit_clear_direct(list, texture, &view, mip, layer, dsv_flags, shadow);
            retained.views.push(view);
            retained.textures.push(texture.clone());
            1
        } else {
            emit_non_rtds_zero_subresource(device, ring, list, texture, mip, layer, dsv_flags, shadow, retained)?
        }
    } else {
        0
    };
    for plane in 0..planes {
        shadow.set(lazy, texture.mip_level_count, texture.array_layer_count, planes, mip, layer, plane, true);
    }
    Ok(commands)
}

impl EncoderRecorder<'_> {
    #[cold] #[inline(never)]
    pub(super) fn emit_prepared_inline_clear(
        &mut self, texture: &Dx12Texture, mip: u32, layer: u32, dsv_flags: D3D12_CLEAR_FLAGS, view: Dx12TextureView,
    ) {
        if let Some(rtv) = view.rtv() {
            let sub = texture.calc_subresource(mip, layer);
            self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let retained = self.retained_mut();
            retained.views.push(view);
            retained.textures.push(texture.clone());
            self.flush_pending_barriers();
            let list = self.list.as_deref().expect("list opened before inline clear");
            // SAFETY: `rtv` is retained through fence completion and transitioned to `RENDER_TARGET`.
            unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
            self.stats.commands += 1;
        } else if let Some(dsv) = view.dsv() && dsv_flags.0 != 0 {
            let (planes, len) = dsv_clear_planes(texture.format, dsv_flags);
            for &plane in &planes[..len] {
                let sub = texture.calc_subresource_plane(mip, layer, plane);
                self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            }
            let retained = self.retained_mut();
            retained.views.push(view);
            retained.textures.push(texture.clone());
            self.flush_pending_barriers();
            let list = self.list.as_deref().expect("list opened before inline clear");
            // SAFETY: `dsv` is retained through fence completion with cleared plane(s) in `DEPTH_WRITE`.
            unsafe { list.ClearDepthStencilView(dsv, dsv_flags, 0.0, 0, None) };
            self.stats.commands += 1;
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn prepare_inline_clears_cold(&self, ops: &PendingLazyBuf<'_>) -> Result<PreparedInlineClears, Dx12Error> {
        let mut clears = PreparedInlineClears::new();
        let mut seen: SmallVec<(usize, u32, u32, u32), 16> = SmallVec::new();
        for op in ops {
            let Some(lazy) = active_lazy_init(op.texture) else { continue };
            if op.mip >= op.texture.mip_level_count || op.layer >= op.texture.array_layer_count || op.len == 0 {
                continue;
            }
            let id = Arc::as_ptr(lazy).addr();
            let Some(entry) = self.scratch().local_lazy_init.get(&id) else { continue };
            let is_ds = is_depth_stencil_format(op.texture.format);
            let (mut need_color, mut dsv_flags) = (false, D3D12_CLEAR_FLAGS(0));
            for &(plane, needs_clear, _) in &op.planes[..op.len] {
                let key = (id, op.mip, op.layer, plane);
                if seen.contains(&key) {
                    continue;
                }
                if needs_clear && entry.slot(op.mip, op.layer, plane).is_some_and(|s| !s.final_init) {
                    if is_ds {
                        dsv_flags |= plane_dsv_clear_flag(op.texture.format, plane);
                    } else {
                        need_color = true;
                    }
                }
                seen.push(key);
            }
            if need_color || dsv_flags.0 != 0 {
                if let Some(view) = op.texture.create_clear_view(op.mip, op.layer)? {
                    clears.push(PreparedInlineClear { texture: op.texture.clone(), mip: op.mip, layer: op.layer, dsv_flags, view });
                }
            }
        }
        Ok(clears)
    }
}
