//! DX12 per-subresource submit-time lazy zero-initialization.
//!
//! Owned `RENDER_ATTACHMENT` textures start with every `(mip, layer, plane)` marked uninitialized
//! in [`LazyInit`] (combined depth-stencil formats track plane `0` = depth and plane `1` = stencil
//! independently). During command encoding (`Dx12CommandEncoder`), first-use requirements and
//! final init/discard states are recorded locally without consulting shared `LazyInit`, emitting
//! lazy clears, or promoting `LoadOp`s — so concurrently recorded encoders never wipe an earlier
//! encoder's pending writes.
//!
//! At `Dx12Queue::submit` time (under `submit_lock`, in strict submission order after staged
//! uploads), [`build_lazy_init_preamble`] evaluates each command buffer's recorded summary against
//! the live tracker plus a per-submission [`LazyInitShadow`] overlay. Any still-uninitialized
//! subresource/plane needed by the command buffer (including full-extent copy destinations and
//! MSAA resolve targets, so D3D12 DCC metadata on GPUs such as AMD Vega initializes before
//! `RENDER_TARGET -> COPY_DEST` / `RESOLVE_DEST` decompression) is cleared in a preamble command
//! list immediately preceding that command buffer's state preamble and body. Shared `LazyInit` is
//! committed only after `ExecuteCommandLists` succeeds; if `submit` fails earlier, recorded
//! `LazyInit` updates are discarded and saved `subresource_states` / buffer states roll back.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::dx12::Dx12Error;
use crate::dx12::sync::DrainTracker;
use crate::dx12::upload::{
    Dx12Buffer, Dx12Texture, Dx12TextureView, UploadRing, emit_non_rtds_zero_subresource,
    zero_buffers_direct,
};
use crate::lazy_init::{Event, LazyInit, Subresource, SubresourceRange};
use crate::types;
use crate::win_com::{SendCom, d3d12::*};

#[cfg(all(test, not(feature = "test-gpu-noop")))]
use super::clear::{d3d12_plane_count, dsv_clear_flags_for_aspect};
use super::clear::{dsv_clear_planes, view_layer_range, view_mip_range};
use super::{Dx12CommandBuffer, Dx12CommandEncoder, RetainedResources, SubmissionStats};

/// Summary of one encoder's operations on a single `(mip, layer, plane)` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecordedSlot {
    /// `true` when the encoder's first use depends on the slot already being initialized
    /// (requiring a submit-time preamble zero-clear if still uninitialized).
    first_use_needs_clear: bool,
    /// `true` when the slot leaves this encoder initialized, `false` after `StoreOp::Discard`.
    final_init: bool,
}

/// Per-texture lazy-init summary recorded on one encoder for submit-time preamble resolution.
///
/// Retains strong clones of both [`Dx12Texture`] and its [`Arc<LazyInit>`] so neither the GPU
/// resource nor the pointer-derived map key can be recycled before commit.
pub(crate) struct RecordedLazyInit {
    texture: Dx12Texture,
    lazy: Arc<LazyInit>,
    mips: u32,
    layers: u32,
    planes: u32,
    /// Indexed by `(plane * layers + layer) * mips + mip`.
    slots: Vec<Option<RecordedSlot>>,
}

impl RecordedLazyInit {
    fn new(texture: &Dx12Texture, lazy: &Arc<LazyInit>, planes: u32) -> Self {
        let (mips, layers, planes) = (texture.mip_level_count.max(1), texture.array_layer_count.max(1), planes.max(1));
        let count = (mips as usize).saturating_mul(layers as usize).saturating_mul(planes as usize);
        Self { texture: texture.clone(), lazy: Arc::clone(lazy), mips, layers, planes, slots: vec![None; count] }
    }

    #[inline]
    fn index(&self, mip: u32, layer: u32, plane: u32) -> Option<usize> {
        if mip >= self.mips || layer >= self.layers || plane >= self.planes {
            return None;
        }
        (plane as usize)
            .checked_mul(self.layers as usize)
            .and_then(|v| v.checked_add(layer as usize))
            .and_then(|v| v.checked_mul(self.mips as usize))
            .and_then(|v| v.checked_add(mip as usize))
            .filter(|&i| i < self.slots.len())
    }

    #[inline]
    fn slot(&self, mip: u32, layer: u32, plane: u32) -> Option<RecordedSlot> {
        self.index(mip, layer, plane).and_then(|i| self.slots[i])
    }

    #[inline]
    fn record(&mut self, mip: u32, layer: u32, plane: u32, needs_clear: bool, next_init: bool) {
        let Some(idx) = self.index(mip, layer, plane) else {
            return;
        };
        match &mut self.slots[idx] {
            Some(slot) => slot.final_init = next_init,
            dst @ None => {
                *dst = Some(RecordedSlot {
                    first_use_needs_clear: needs_clear,
                    final_init: next_init,
                });
            }
        }
    }
}

struct ShadowEntry {
    lazy: Arc<LazyInit>,
    mips: u32,
    /// Indexed by `lazy_layer * mips + mip` where `lazy_layer = plane * layers + layer`.
    ops: Vec<Option<bool>>,
}

impl ShadowEntry {
    fn new(lazy: Arc<LazyInit>, mips: u32, layers: u32, planes: u32) -> Self {
        let mips = mips.max(1);
        let total_layers = layers.max(1).saturating_mul(planes.max(1));
        let count = (mips as usize).saturating_mul(total_layers as usize);
        Self { lazy, mips, ops: vec![None; count] }
    }

    #[inline]
    fn index(&self, mip: u32, lazy_layer: u32) -> Option<usize> {
        if mip >= self.mips {
            return None;
        }
        (lazy_layer as usize)
            .checked_mul(self.mips as usize)
            .and_then(|v| v.checked_add(mip as usize))
            .filter(|&i| i < self.ops.len())
    }
}

type SavedTexStates = (Arc<Mutex<Vec<D3D12_RESOURCE_STATES>>>, Vec<D3D12_RESOURCE_STATES>);
type SavedBufState = (Arc<Mutex<D3D12_RESOURCE_STATES>>, D3D12_RESOURCE_STATES);

/// Per-submission overlay of `LazyInit` transitions and saved resource states.
///
/// No shared `LazyInit` is mutated until [`Self::commit`] runs after `ExecuteCommandLists`
/// succeeds. If dropped uncommitted on a pre-execute error, all saved texture subresource states
/// and buffer states are restored so future barrier preambles match actual GPU state.
#[derive(Default)]
pub(crate) struct LazyInitShadow {
    entries: HashMap<usize, ShadowEntry>,
    buf_zeroed: HashMap<usize, Arc<AtomicBool>>,
    saved_tex_states: HashMap<usize, SavedTexStates>,
    saved_buf_states: HashMap<usize, SavedBufState>,
    committed: bool,
}

impl LazyInitShadow {
    #[inline]
    fn has_entry(&self, lazy_id: usize) -> bool { self.entries.contains_key(&lazy_id) }

    #[inline]
    pub(crate) fn buffer_needs_zero(&self, buffer: &Dx12Buffer) -> bool {
        buffer.needs_zero_init.load(Ordering::Acquire)
            && !self.buf_zeroed.contains_key(&Arc::as_ptr(&buffer.needs_zero_init).addr())
    }

    #[inline]
    pub(crate) fn mark_buffer_zeroed(&mut self, buffer: &Dx12Buffer) {
        let id = Arc::as_ptr(&buffer.needs_zero_init).addr();
        self.buf_zeroed.entry(id).or_insert_with(|| Arc::clone(&buffer.needs_zero_init));
    }

    fn is_uninit(&self, lazy: &Arc<LazyInit>, layers: u32, mip: u32, layer: u32, plane: u32) -> bool {
        let Some(lazy_layer) = plane.checked_mul(layers).and_then(|v| v.checked_add(layer)) else {
            return false;
        };
        let id = Arc::as_ptr(lazy).addr();
        if let Some(entry) = self.entries.get(&id)
            && let Some(idx) = entry.index(mip, lazy_layer)
            && let Some(initialized) = entry.ops[idx]
        {
            return !initialized;
        }
        lazy.has_uninit() && !lazy.uninit_in(SubresourceRange::single(mip, lazy_layer)).is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    fn set(
        &mut self, lazy: &Arc<LazyInit>, mips: u32, layers: u32, planes: u32,
        mip: u32, layer: u32, plane: u32, initialized: bool,
    ) {
        let Some(lazy_layer) = plane.checked_mul(layers).and_then(|v| v.checked_add(layer)) else {
            return;
        };
        let id = Arc::as_ptr(lazy).addr();
        let entry = self
            .entries
            .entry(id)
            .or_insert_with(|| ShadowEntry::new(Arc::clone(lazy), mips, layers, planes));
        if let Some(idx) = entry.index(mip, lazy_layer) {
            entry.ops[idx] = Some(initialized);
        }
    }

    /// Snapshots `texture.subresource_states` on its first mutation within this submission.
    pub(crate) fn save_tex_state(&mut self, texture: &Dx12Texture) {
        let id = Arc::as_ptr(&texture.subresource_states).addr();
        self.saved_tex_states.entry(id).or_insert_with(|| {
            let cur = texture.subresource_states.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (Arc::clone(&texture.subresource_states), cur)
        });
    }

    /// Snapshots `buffer.state` on its first mutation within this submission.
    pub(crate) fn save_buf_state(&mut self, buffer: &Dx12Buffer) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let id = Arc::as_ptr(&buffer.state).addr();
        self.saved_buf_states.entry(id).or_insert_with(|| {
            let cur = *buffer.state.lock().unwrap_or_else(|e| e.into_inner());
            (Arc::clone(&buffer.state), cur)
        });
    }

    /// Snapshots every texture and buffer state that `build_state_preamble(cb)` will advance.
    pub(crate) fn save_cb_states(&mut self, cb: &Dx12CommandBuffer) {
        for rec in &cb.initial_tex_states {
            self.save_tex_state(&rec.texture);
        }
        for rec in &cb.initial_buf_states {
            self.save_buf_state(&rec.buffer);
        }
    }

    /// Commits every overlaid init/discard outcome to the shared [`LazyInit`] trackers after
    /// `ExecuteCommandLists` has succeeded, disarming state rollback.
    pub(crate) fn commit(mut self) {
        self.committed = true;
        self.saved_tex_states.clear();
        self.saved_buf_states.clear();
        for (_, flag) in self.buf_zeroed.drain() { flag.store(false, Ordering::Release); }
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
    }
}

impl Drop for LazyInitShadow {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for (_, (states, orig)) in self.saved_tex_states.drain() {
            *states.lock().unwrap_or_else(|e| e.into_inner()) = orig;
        }
        for (_, (state, orig)) in self.saved_buf_states.drain() {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = orig;
        }
    }
}

/// Number of independently tracked initialization planes for `format`:
/// `2` for combined depth-stencil (`0` = depth, `1` = stencil), `1` otherwise.
#[inline]
pub(crate) fn lazy_init_plane_count(format: types::TextureFormat) -> u32 {
    if format.has_depth_aspect() && format.has_stencil_aspect() { 2 } else { 1 }
}

#[inline]
fn is_depth_stencil_format(format: types::TextureFormat) -> bool {
    format.has_depth_aspect() || format.has_stencil_aspect()
}

#[inline]
fn plane_dsv_clear_flag(format: types::TextureFormat, plane: u32) -> D3D12_CLEAR_FLAGS {
    match (format.has_depth_aspect(), format.has_stencil_aspect(), plane) {
        (true, _, 0) => D3D12_CLEAR_FLAG_DEPTH,
        (true, true, 1) | (false, true, 0) => D3D12_CLEAR_FLAG_STENCIL,
        _ => D3D12_CLEAR_FLAGS(0),
    }
}

#[cfg(all(test, not(feature = "test-gpu-noop")))]
#[inline]
fn dsv_clear_flags(format: types::TextureFormat) -> D3D12_CLEAR_FLAGS {
    dsv_clear_flags_for_aspect(format, types::TextureAspect::All)
}

fn emit_clear_direct(
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    view: &Dx12TextureView,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    shadow: &mut LazyInitShadow,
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

/// Evaluates `cb`'s lazy-init summaries and recycled placed buffers against `shadow` + shared
/// [`LazyInit`] at submit time, returning an optional preamble command buffer that transitions and
/// zero-clears every still-uninitialized subresource/plane and buffer needed by `cb`.
///
/// Updates `shadow` once preamble recording succeeds; on error `shadow` rolls back saved states.
pub(crate) fn build_lazy_init_preamble(
    device: &ID3D12Device, drain: &DrainTracker, ring: &UploadRing,
    cb: &Dx12CommandBuffer, shadow: &mut LazyInitShadow,
) -> Result<Option<Dx12CommandBuffer>, Dx12Error> {
    let recorded = &cb.lazy_init_ops;
    let bufs: Vec<&Dx12Buffer> =
        cb.initial_buf_states.iter().map(|r| &r.buffer).filter(|b| shadow.buffer_needs_zero(b)).collect();
    if recorded.is_empty() && bufs.is_empty() { return Ok(None); }
    let mut tasks: Vec<ClearTask<'_>> = Vec::new();
    let mut updates: Vec<(usize, u32, u32, u32, bool)> = Vec::new();
    for (rec_idx, rec) in recorded.iter().enumerate() {
        let is_ds = is_depth_stencil_format(rec.texture.format);
        for layer in 0..rec.layers {
            for mip in 0..rec.mips {
                let (mut need_color, mut dsv_flags) = (false, D3D12_CLEAR_FLAGS(0));
                for plane in 0..rec.planes {
                    let Some(slot) = rec.slot(mip, layer, plane) else { continue };
                    if slot.first_use_needs_clear && shadow.is_uninit(&rec.lazy, rec.layers, mip, layer, plane) {
                        if is_ds { dsv_flags |= plane_dsv_clear_flag(rec.texture.format, plane); } else { need_color = true; }
                    }
                    updates.push((rec_idx, mip, layer, plane, slot.final_init));
                }
                if need_color || dsv_flags.0 != 0 {
                    let view = rec.texture.create_clear_view(mip, layer)?;
                    tasks.push(ClearTask { texture: &rec.texture, mip, layer, dsv_flags, view });
                }
            }
        }
    }
    let preamble = if tasks.is_empty() && bufs.is_empty() {
        None
    } else {
        // SAFETY: create direct allocator + list for submit-time lazy-init clears.
        let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
            .map_err(|e| Dx12Error::from_win("CreateCommandAllocator(lazy_init_preamble)", &e))?;
        // SAFETY: create open direct list on `allocator`.
        let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None) }
            .map_err(|e| Dx12Error::from_win("CreateCommandList(lazy_init_preamble)", &e))?;
        let mut retained = RetainedResources::default();
        let record_res = (|| -> Result<(), Dx12Error> {
            zero_buffers_direct(device, ring, &list, &bufs, shadow, &mut retained)?;
            for task in tasks {
                if let Some(view) = task.view {
                    emit_clear_direct(&list, task.texture, &view, task.mip, task.layer, task.dsv_flags, shadow);
                    retained.views.push(view);
                    retained.textures.push(task.texture.clone());
                } else {
                    emit_non_rtds_zero_subresource(device, ring, &list, task.texture, task.mip, task.layer, task.dsv_flags, shadow, &mut retained)?;
                }
            }
            Ok(())
        })();
        if let Err(err) = record_res {
            // SAFETY: close the open preamble list before dropping list then allocator.
            unsafe { list.Close() }.ok();
            return Err(err);
        }
        let drain_marker = drain.record(&list);
        // SAFETY: close lazy-init preamble command list prior to execution.
        unsafe { list.Close() }.map_err(|e| Dx12Error::from_win("Close(lazy_init_preamble)", &e))?;
        Some(Dx12CommandBuffer {
            // SAFETY: preamble allocator is exclusively owned by this command buffer.
            allocator: Some(unsafe { SendCom::from_wrapper(allocator) }),
            trim_state: None,
            stats: SubmissionStats::default(),
            // SAFETY: closed preamble command list is exclusively owned by this command buffer.
            list: Some(unsafe { SendCom::from_wrapper(list) }),
            drain_marker, retained,
            initial_tex_states: Vec::new(), initial_buf_states: Vec::new(), lazy_init_ops: Vec::new(),
            pending_maps: Vec::new(), pending_work_done: Vec::new(),
        })
    };
    for buf in bufs { shadow.mark_buffer_zeroed(buf); }
    for (rec_idx, mip, layer, plane, final_init) in updates {
        let rec = &recorded[rec_idx];
        shadow.set(&rec.lazy, rec.mips, rec.layers, rec.planes, mip, layer, plane, final_init);
    }
    Ok(preamble)
}

/// Clears any uninitialized planes of `(mip, layer)` directly on `list` before a staged upload
/// copy (called at `Dx12Queue::submit` time under `submit_lock`).
///
/// Updates `shadow` so later command buffers in the same submission observe the initialized state,
/// while deferring mutation of the shared [`LazyInit`] until `ExecuteCommandLists` succeeds.
pub(crate) fn ensure_subresource_initialized_direct(
    device: &ID3D12Device, ring: &UploadRing, list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture, mip: u32, layer: u32, skip_clear: bool,
    shadow: &mut LazyInitShadow, retained: &mut RetainedResources,
) -> Result<(), Dx12Error> {
    let Some(lazy) = &texture.lazy_init else { return Ok(()) };
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    if mip >= texture.mip_level_count || layer >= texture.array_layer_count {
        return Ok(());
    }
    let id = Arc::as_ptr(lazy).addr();
    if !lazy.has_uninit() && !shadow.has_entry(id) {
        return Ok(());
    }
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
        return Ok(());
    }
    if !skip_clear {
        if let Some(view) = texture.create_clear_view(mip, layer)? {
            emit_clear_direct(list, texture, &view, mip, layer, dsv_flags, shadow);
            retained.views.push(view);
            retained.textures.push(texture.clone());
        } else {
            emit_non_rtds_zero_subresource(device, ring, list, texture, mip, layer, dsv_flags, shadow, retained)?;
        }
    }
    for plane in 0..planes {
        shadow.set(lazy, texture.mip_level_count, texture.array_layer_count, planes, mip, layer, plane, true);
    }
    Ok(())
}

/// Buffered per-subresource lazy-init update staged during validation before mutating an encoder.
pub(super) struct PendingLazyInit<'a> {
    texture: &'a Dx12Texture,
    mip: u32,
    layer: u32,
    planes: [(u32, bool, bool); 2],
    len: usize,
}

/// Pre-allocated inline discard->load clear view ready to emit infallibly once validation passes.
pub(super) struct PreparedInlineClear {
    texture: Dx12Texture,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    view: Dx12TextureView,
}

pub(super) fn push_subresource_lazy_init<'a>(
    out: &mut Vec<PendingLazyInit<'a>>,
    texture: &'a Dx12Texture,
    mip: u32,
    layer: u32,
) {
    if texture.lazy_init.is_none() {
        return;
    }
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    let len = if lazy_init_plane_count(texture.format) == 2 { 2 } else { 1 };
    out.push(PendingLazyInit { texture, mip, layer, planes: [(0, true, true), (1, true, true)], len });
}

pub(super) fn push_color_attachment_lazy_init<'a>(
    out: &mut Vec<PendingLazyInit<'a>>,
    view: &'a Dx12TextureView,
    ops: types::Operations<types::Color>,
) {
    if view.texture.lazy_init.is_none() {
        return;
    }
    let needs_clear = !matches!(ops.load, types::LoadOp::Clear(_));
    let next_init = ops.store == types::StoreOp::Store;
    for layer in view_layer_range(view) {
        out.push(PendingLazyInit {
            texture: &view.texture,
            mip: view.base_mip,
            layer,
            planes: [(0, needs_clear, next_init), (0, false, false)],
            len: 1,
        });
    }
}

/// Returns `(planes, len)` of `(plane, needs_clear, next_init)` entries for included depth/stencil
/// planes only (omitting excluded planes; keeping included `None`-op planes as `(p, true, true)`).
pub(super) fn depth_stencil_lazy_init_planes(
    texture_format: types::TextureFormat,
    depth_included: bool,
    stencil_included: bool,
    depth_ops: Option<types::Operations<f32>>,
    stencil_ops: Option<types::Operations<u32>>,
) -> ([(u32, bool, bool); 2], usize) {
    let (has_d, has_s) = (texture_format.has_depth_aspect(), texture_format.has_stencil_aspect());
    let (mut planes, mut len) = ([(0u32, false, false); 2], 0usize);
    if has_d && depth_included {
        let needs_clear = depth_ops.is_none_or(|o| !matches!(o.load, types::LoadOp::Clear(_)));
        planes[len] = (0, needs_clear, depth_ops.is_none_or(|o| o.store == types::StoreOp::Store));
        len += 1;
    }
    if has_s && stencil_included {
        let needs_clear = stencil_ops.is_none_or(|o| !matches!(o.load, types::LoadOp::Clear(_)));
        let next_init = stencil_ops.is_none_or(|o| o.store == types::StoreOp::Store);
        planes[len] = (u32::from(has_d), needs_clear, next_init);
        len += 1;
    }
    (planes, len)
}

pub(super) fn push_depth_stencil_lazy_init<'a>(
    out: &mut Vec<PendingLazyInit<'a>>,
    view: &'a Dx12TextureView,
    depth_included: bool,
    stencil_included: bool,
    depth_ops: Option<types::Operations<f32>>,
    stencil_ops: Option<types::Operations<u32>>,
) {
    if view.texture.lazy_init.is_none() { return; }
    let (planes, len) = depth_stencil_lazy_init_planes(
        view.texture.format, depth_included, stencil_included, depth_ops, stencil_ops,
    );
    if len == 0 { return; }
    for layer in view_layer_range(view) {
        out.push(PendingLazyInit { texture: &view.texture, mip: view.base_mip, layer, planes, len });
    }
}

impl Dx12CommandEncoder {
    fn emit_prepared_inline_clear(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
        dsv_flags: D3D12_CLEAR_FLAGS,
        view: Dx12TextureView,
    ) {
        if let Some(rtv) = view.rtv() {
            let sub = texture.calc_subresource(mip, layer);
            self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_RENDER_TARGET);
            self.retained.views.push(view);
            self.retained.textures.push(texture.clone());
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
            self.retained.views.push(view);
            self.retained.textures.push(texture.clone());
            self.flush_pending_barriers();
            let list = self.list.as_deref().expect("list opened before inline clear");
            // SAFETY: `dsv` is retained through fence completion with cleared plane(s) in `DEPTH_WRITE`.
            unsafe { list.ClearDepthStencilView(dsv, dsv_flags, 0.0, 0, None) };
            self.stats.commands += 1;
        }
    }

    pub(super) fn prepare_inline_clears(
        &self,
        ops: &[PendingLazyInit<'_>],
    ) -> Result<Vec<PreparedInlineClear>, Dx12Error> {
        let mut clears = Vec::new();
        let mut seen: Vec<(usize, u32, u32, u32)> = Vec::new();
        for op in ops {
            let Some(lazy) = &op.texture.lazy_init else { continue };
            if op.mip >= op.texture.mip_level_count || op.layer >= op.texture.array_layer_count || op.len == 0 {
                continue;
            }
            let id = Arc::as_ptr(lazy).addr();
            let Some(entry) = self.local_lazy_init.get(&id) else { continue };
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
                    clears.push(PreparedInlineClear {
                        texture: op.texture.clone(),
                        mip: op.mip,
                        layer: op.layer,
                        dsv_flags,
                        view,
                    });
                }
            }
        }
        Ok(clears)
    }

    pub(super) fn commit_prepared_lazy_init(
        &mut self,
        clears: Vec<PreparedInlineClear>,
        ops: &[PendingLazyInit<'_>],
    ) {
        for c in clears {
            self.emit_prepared_inline_clear(&c.texture, c.mip, c.layer, c.dsv_flags, c.view);
        }
        for op in ops {
            self.record_subresource_planes_raw(op.texture, op.mip, op.layer, &op.planes[..op.len]);
        }
    }

    fn record_subresource_planes_raw(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
        plane_ops: &[(u32, bool, bool)],
    ) {
        let Some(lazy) = &texture.lazy_init else { return };
        if mip >= texture.mip_level_count || layer >= texture.array_layer_count || plane_ops.is_empty() {
            return;
        }
        let id = Arc::as_ptr(lazy).addr();
        let planes = lazy_init_plane_count(texture.format);
        let entry = self
            .local_lazy_init
            .entry(id)
            .or_insert_with(|| RecordedLazyInit::new(texture, lazy, planes));
        for &(plane, needs_clear, next_init) in plane_ops {
            entry.record(mip, layer, plane, needs_clear, next_init);
        }
    }

    /// Records `(plane, needs_clear, next_init)` outcomes on `(mip, layer)`, emitting an inline
    /// clear first only when a plane was already discarded earlier inside this same encoder.
    fn record_subresource_planes(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
        plane_ops: &[(u32, bool, bool)],
    ) -> Result<(), Dx12Error> {
        let mut planes = [(0u32, false, false); 2];
        let len = plane_ops.len().min(2);
        planes[..len].copy_from_slice(&plane_ops[..len]);
        let op = PendingLazyInit { texture, mip, layer, planes, len };
        let clears = self.prepare_inline_clears(core::slice::from_ref(&op))?;
        if !clears.is_empty() {
            let _ = self.ensure_list()?;
        }
        self.commit_prepared_lazy_init(clears, core::slice::from_ref(&op));
        Ok(())
    }

    pub(super) fn record_full_color_clear(
        &mut self, texture: &Dx12Texture, mip: u32, layer: u32,
    ) -> Result<(), Dx12Error> {
        self.record_subresource_planes(texture, mip, layer, &[(0, false, true)])
    }

    pub(super) fn record_dsv_clear_planes(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
        flags: D3D12_CLEAR_FLAGS,
    ) -> Result<(), Dx12Error> {
        let has_d = texture.format.has_depth_aspect() && (flags.0 & D3D12_CLEAR_FLAG_DEPTH.0) != 0;
        let has_s =
            texture.format.has_stencil_aspect() && (flags.0 & D3D12_CLEAR_FLAG_STENCIL.0) != 0;
        let combined = texture.format.has_depth_aspect() && texture.format.has_stencil_aspect();
        let mut buf = [(0u32, false, true); 2];
        let mut len = 0usize;
        if has_d {
            buf[len] = (0, false, true);
            len += 1;
        }
        if has_s {
            buf[len] = (u32::from(combined), false, true);
            len += 1;
        }
        self.record_subresource_planes(texture, mip, layer, &buf[..len])
    }

    pub(super) fn record_subresource_use(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
    ) -> Result<(), Dx12Error> {
        if texture.lazy_init.is_none() {
            return Ok(());
        }
        let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
        if lazy_init_plane_count(texture.format) == 2 {
            self.record_subresource_planes(texture, mip, layer, &[(0, true, true), (1, true, true)])
        } else {
            self.record_subresource_planes(texture, mip, layer, &[(0, true, true)])
        }
    }

    pub(super) fn record_view_use(&mut self, view: &Dx12TextureView) -> Result<(), Dx12Error> {
        if view.texture.lazy_init.is_none() {
            return Ok(());
        }
        let mips = view_mip_range(view);
        for layer in view_layer_range(view) {
            for mip in mips.clone() {
                self.record_subresource_use(&view.texture, mip, layer)?;
            }
        }
        Ok(())
    }

}

#[cfg(all(test, not(feature = "test-gpu-noop")))]
#[path = "init_tests.rs"]
mod tests;
