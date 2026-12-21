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

mod cold;

use rune_alloc::{SmallBuf, SmallVec};
use rune_core::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::Dx12Error;
use crate::dx12::sync::{Dx12SyncState, PendingPreamble};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView, UploadRing};
use crate::lazy_init::{LazyInit, SubresourceRange};
use crate::types;
use crate::win_com::d3d12::*;

#[cfg(all(test, not(feature = "test-gpu-noop")))]
use super::clear::{d3d12_plane_count, dsv_clear_flags_for_aspect, dsv_clear_planes};
use super::clear::{view_layer_range, view_mip_range};
use super::{Dx12CommandBuffer, Dx12CommandEncoder, EncoderRecorder, RetainedResources};

/// Summary of one encoder's operations on a single `(mip, layer, plane)` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RecordedSlot {
    /// `true` when the encoder's first use depends on the slot already being initialized
    /// (requiring a submit-time preamble zero-clear if still uninitialized).
    pub(super) first_use_needs_clear: bool,
    /// `true` when the slot leaves this encoder initialized, `false` after `StoreOp::Discard`.
    pub(super) final_init: bool,
}

const INLINE_RECORDED_SLOTS: usize = 4;

/// Inline storage for up to 4 `(mip, layer, plane)` lazy-init slots, avoiding a heap allocation
/// for single-mip UI textures, combined depth-stencil targets, and small mip/array textures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordedSlots {
    Inline { len: u8, slots: [Option<RecordedSlot>; INLINE_RECORDED_SLOTS] },
    Heap(Vec<Option<RecordedSlot>>),
}

impl RecordedSlots {
    #[inline]
    pub(super) fn new(count: usize) -> Self {
        if count <= INLINE_RECORDED_SLOTS {
            Self::Inline { len: count as u8, slots: [None; INLINE_RECORDED_SLOTS] }
        } else {
            Self::Heap(vec![None; count])
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Heap(slots) => slots.len(),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Option<RecordedSlot>] {
        match self {
            Self::Inline { len, slots } => &slots[..usize::from(*len)],
            Self::Heap(slots) => slots.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [Option<RecordedSlot>] {
        match self {
            Self::Inline { len, slots } => &mut slots[..usize::from(*len)],
            Self::Heap(slots) => slots.as_mut_slice(),
        }
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> Option<RecordedSlot> {
        self.as_slice().get(idx).copied().flatten()
    }

    #[inline]
    pub(super) fn record(&mut self, idx: usize, needs_clear: bool, next_init: bool) {
        let Some(dst) = self.as_mut_slice().get_mut(idx) else {
            return;
        };
        match dst {
            Some(slot) => slot.final_init = next_init,
            None => {
                *dst = Some(RecordedSlot {
                    first_use_needs_clear: needs_clear,
                    final_init: next_init,
                });
            }
        }
    }
}

/// Returns `texture`'s [`LazyInit`] tracker when recording still needs to track it.
///
/// Non-`RENDER_ATTACHMENT` textures (recycled placed allocations) initialize monotonically because
/// they can never undergo `StoreOp::Discard`, so once `!lazy.has_uninit()` they are skipped
/// lock-free at record time. `RENDER_ATTACHMENT` textures remain tracked so a concurrently recorded
/// `StoreOp::Discard` encoder ordered earlier at `Queue::submit` still triggers a preamble clear.
#[inline]
fn active_lazy_init(texture: &Dx12Texture) -> Option<&Arc<LazyInit>> {
    let lazy = texture.lazy_init.as_ref()?;
    if !texture.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) && !lazy.has_uninit() {
        return None;
    }
    Some(lazy)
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
    slots: RecordedSlots,
}

impl RecordedLazyInit {
    fn new(texture: &Dx12Texture, lazy: &Arc<LazyInit>, planes: u32) -> Self {
        let (mips, layers, planes) = (texture.mip_level_count.max(1), texture.array_layer_count.max(1), planes.max(1));
        let count = (mips as usize).saturating_mul(layers as usize).saturating_mul(planes as usize);
        Self { texture: texture.clone(), lazy: Arc::clone(lazy), mips, layers, planes, slots: RecordedSlots::new(count) }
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
        self.index(mip, layer, plane).and_then(|i| self.slots.get(i))
    }

    #[inline]
    fn record(&mut self, mip: u32, layer: u32, plane: u32, needs_clear: bool, next_init: bool) {
        if let Some(idx) = self.index(mip, layer, plane) {
            self.slots.record(idx, needs_clear, next_init);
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

type SavedTexStates = (Dx12Texture, SmallVec<D3D12_RESOURCE_STATES, 1>);
type SavedBufState = (Dx12Buffer, D3D12_RESOURCE_STATES);

/// Reusable per-submission overlay of `LazyInit` transitions and saved resource states.
///
/// Borrow via [`Self::begin`] for each submission so hash-table allocations are retained across
/// frames (bounded by `SCRATCH_MAP_RETAIN_CAP`). No shared `LazyInit` is mutated until
/// [`LazyInitShadowGuard::commit`] runs after `ExecuteCommandLists` succeeds; dropping the guard
/// (or an owned `LazyInitShadow`) uncommitted restores all saved texture and buffer states so
/// future barrier preambles match actual GPU state.
#[derive(Default)]
pub(crate) struct LazyInitShadow {
    entries: FxHashMap<usize, ShadowEntry>,
    buf_zeroed: FxHashMap<usize, Dx12Buffer>,
    saved_tex_states: FxHashMap<usize, SavedTexStates>,
    saved_buf_states: FxHashMap<usize, SavedBufState>,
    pending_zero_init: Option<Arc<AtomicBool>>,
}

/// RAII borrow of a reusable [`LazyInitShadow`] scoped to a single submission.
pub(crate) struct LazyInitShadowGuard<'a> {
    shadow: &'a mut LazyInitShadow,
    committed: bool,
}

impl LazyInitShadowGuard<'_> {
    /// Commits every overlaid init/discard outcome to the shared [`LazyInit`] trackers after
    /// `ExecuteCommandLists` has succeeded, clearing and capping map capacities while disarming
    /// rollback. Returns the committed shared zero-buffer `needs_init` flag when this submission
    /// recorded the one-time zero-fill.
    pub(crate) fn commit(mut self) -> Option<Arc<AtomicBool>> {
        self.committed = true;
        self.shadow.commit_in_place()
    }
}

impl core::ops::Deref for LazyInitShadowGuard<'_> {
    type Target = LazyInitShadow;

    #[inline]
    fn deref(&self) -> &Self::Target { self.shadow }
}

impl core::ops::DerefMut for LazyInitShadowGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target { self.shadow }
}

impl Drop for LazyInitShadowGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.shadow.rollback();
        }
    }
}

impl LazyInitShadow {
    /// Starts a scoped submission overlay that rolls back saved states and clears maps on drop
    /// unless [`LazyInitShadowGuard::commit`] is called.
    #[inline]
    pub(crate) fn begin(&mut self) -> LazyInitShadowGuard<'_> {
        debug_assert!(
            self.entries.is_empty()
                && self.buf_zeroed.is_empty()
                && self.saved_tex_states.is_empty()
                && self.saved_buf_states.is_empty()
                && self.pending_zero_init.is_none()
        );
        LazyInitShadowGuard { shadow: self, committed: false }
    }

    #[inline]
    fn has_entry(&self, lazy_id: usize) -> bool { self.entries.contains_key(&lazy_id) }

    #[inline]
    pub(crate) fn buffer_needs_zero(&self, buffer: &Dx12Buffer) -> bool {
        buffer.needs_zero_init.load(Ordering::Acquire)
            && !self.buf_zeroed.contains_key(&buffer.identity())
    }

    #[inline]
    pub(crate) fn mark_buffer_zeroed(&mut self, buffer: &Dx12Buffer) {
        self.buf_zeroed.entry(buffer.identity()).or_insert_with(|| buffer.clone());
    }

    #[inline]
    pub(crate) fn has_pending_zero_init(&self, flag: &Arc<AtomicBool>) -> bool {
        self.pending_zero_init.as_ref().is_some_and(|pending| Arc::ptr_eq(pending, flag))
    }

    #[inline]
    pub(crate) fn mark_zero_buffer_initialized(&mut self, flag: Arc<AtomicBool>) {
        self.pending_zero_init = Some(flag);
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
        self.saved_tex_states.entry(texture.identity()).or_insert_with(|| {
            let cur = texture.subresource_states.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (texture.clone(), cur)
        });
    }

    /// Snapshots a pre-locked `texture.subresource_states` slice on its first mutation within this
    /// submission without re-locking `texture.subresource_states`.
    #[inline]
    pub(crate) fn save_tex_state_snapshot(
        &mut self,
        texture: &Dx12Texture,
        cur: &SmallVec<D3D12_RESOURCE_STATES, 1>,
    ) {
        self.saved_tex_states
            .entry(texture.identity())
            .or_insert_with(|| (texture.clone(), cur.clone()));
    }

    /// Snapshots `buffer.state` on its first mutation within this submission.
    pub(crate) fn save_buf_state(&mut self, buffer: &Dx12Buffer) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        self.saved_buf_states.entry(buffer.identity()).or_insert_with(|| {
            let cur = *buffer.state.lock().unwrap_or_else(|e| e.into_inner());
            (buffer.clone(), cur)
        });
    }

    /// Snapshots a pre-locked `buffer.state` value on its first mutation within this submission
    /// without re-locking `buffer.state`.
    #[inline]
    pub(crate) fn save_buf_state_snapshot(
        &mut self,
        buffer: &Dx12Buffer,
        cur: D3D12_RESOURCE_STATES,
    ) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        self.saved_buf_states.entry(buffer.identity()).or_insert_with(|| (buffer.clone(), cur));
    }
}

impl Drop for LazyInitShadow {
    fn drop(&mut self) {
        self.rollback();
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

/// Evaluates `cb`'s lazy-init summaries and recycled placed buffers against `shadow` + shared
/// [`LazyInit`] at submit time, recording transitions and zero-clears into `preamble` for every
/// still-uninitialized subresource/plane and buffer needed by `cb`.
///
/// Updates `shadow` once preamble recording succeeds; on error `shadow` rolls back saved states.
#[inline]
pub(crate) fn build_lazy_init_preamble(
    sync: &Dx12SyncState, cb: &Dx12CommandBuffer,
    preamble: &mut PendingPreamble<'_>, shadow: &mut LazyInitShadow,
) -> Result<(), Dx12Error> {
    if cb.scratch.lazy_init_ops.is_empty() && cb.scratch.initial_buf_states.is_empty() { return Ok(()); }
    cold::build_lazy_init_preamble_cold(sync, cb, preamble, shadow)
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
) -> Result<u32, Dx12Error> {
    let Some(lazy) = &texture.lazy_init else { return Ok(0) };
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    if mip >= texture.mip_level_count || layer >= texture.array_layer_count {
        return Ok(0);
    }
    let id = Arc::as_ptr(lazy).addr();
    if !lazy.has_uninit() && !shadow.has_entry(id) {
        return Ok(0);
    }
    let target = cold::DirectInitTarget { texture, lazy, mip, layer, skip_clear };
    cold::finish_subresource_init_direct(device, ring, list, target, shadow, retained)
}

/// Buffered per-subresource lazy-init update staged during validation before mutating an encoder.
pub(super) struct PendingLazyInit<'a> {
    texture: &'a Dx12Texture,
    mip: u32,
    layer: u32,
    planes: [(u32, bool, bool); 2],
    len: usize,
}

/// Inline storage for up to 8 color attachments plus 1 depth-stencil attachment before spilling.
pub(super) type PendingLazyBuf<'a> = SmallBuf<PendingLazyInit<'a>, 9>;

/// Pre-allocated inline discard->load clear view ready to emit infallibly once validation passes.
pub(super) struct PreparedInlineClear {
    texture: Dx12Texture,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    view: Dx12TextureView,
}

/// Inline storage for up to 4 discard-then-load inline clears before spilling.
pub(super) type PreparedInlineClears = SmallBuf<PreparedInlineClear, 4>;

pub(super) fn push_subresource_lazy_init<'a>(
    out: &mut PendingLazyBuf<'a>,
    texture: &'a Dx12Texture,
    mip: u32,
    layer: u32,
) {
    if active_lazy_init(texture).is_none() {
        return;
    }
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    let len = if lazy_init_plane_count(texture.format) == 2 { 2 } else { 1 };
    out.push(PendingLazyInit { texture, mip, layer, planes: [(0, true, true), (1, true, true)], len });
}

pub(super) fn push_color_attachment_lazy_init<'a>(
    out: &mut PendingLazyBuf<'a>,
    view: &'a Dx12TextureView,
    ops: types::Operations<types::Color>,
) {
    if active_lazy_init(&view.texture).is_none() {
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
    out: &mut PendingLazyBuf<'a>,
    view: &'a Dx12TextureView,
    depth_included: bool,
    stencil_included: bool,
    depth_ops: Option<types::Operations<f32>>,
    stencil_ops: Option<types::Operations<u32>>,
) {
    if active_lazy_init(&view.texture).is_none() { return; }
    let (planes, len) = depth_stencil_lazy_init_planes(
        view.texture.format, depth_included, stencil_included, depth_ops, stencil_ops,
    );
    if len == 0 { return; }
    for layer in view_layer_range(view) {
        out.push(PendingLazyInit { texture: &view.texture, mip: view.base_mip, layer, planes, len });
    }
}

impl EncoderRecorder<'_> {
    #[inline]
    pub(super) fn prepare_inline_clears(&self, ops: &PendingLazyBuf<'_>) -> Result<PreparedInlineClears, Dx12Error> {
        if ops.is_empty() || self.scratch().local_lazy_init.is_empty() { return Ok(PreparedInlineClears::new()); }
        self.prepare_inline_clears_cold(ops)
    }

    pub(super) fn commit_prepared_lazy_init(
        &mut self,
        clears: PreparedInlineClears,
        ops: &PendingLazyBuf<'_>,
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
        let Some(lazy) = active_lazy_init(texture) else { return };
        if mip >= texture.mip_level_count || layer >= texture.array_layer_count || plane_ops.is_empty() {
            return;
        }
        let id = Arc::as_ptr(lazy).addr();
        let planes = lazy_init_plane_count(texture.format);
        let entry = self
            .scratch_mut()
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
        if active_lazy_init(texture).is_none() {
            return Ok(());
        }
        let mut planes = [(0u32, false, false); 2];
        let len = plane_ops.len().min(2);
        planes[..len].copy_from_slice(&plane_ops[..len]);
        let mut ops = PendingLazyBuf::new();
        ops.push(PendingLazyInit { texture, mip, layer, planes, len });
        let clears = self.prepare_inline_clears(&ops)?;
        if !clears.is_empty() {
            self.ensure_list()?;
        }
        self.commit_prepared_lazy_init(clears, &ops);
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
        if active_lazy_init(texture).is_none() {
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
        if active_lazy_init(&view.texture).is_none() {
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

impl Dx12CommandEncoder {
    pub(super) fn record_full_color_clear(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
    ) -> Result<(), Dx12Error> {
        self.recorder().record_full_color_clear(texture, mip, layer)
    }

    pub(super) fn record_dsv_clear_planes(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
        flags: D3D12_CLEAR_FLAGS,
    ) -> Result<(), Dx12Error> {
        self.recorder().record_dsv_clear_planes(texture, mip, layer, flags)
    }

    pub(super) fn record_subresource_use(
        &mut self,
        texture: &Dx12Texture,
        mip: u32,
        layer: u32,
    ) -> Result<(), Dx12Error> {
        self.recorder().record_subresource_use(texture, mip, layer)
    }
}

#[cfg(all(test, not(feature = "test-gpu-noop")))]
#[path = "init_tests.rs"]
mod tests;
