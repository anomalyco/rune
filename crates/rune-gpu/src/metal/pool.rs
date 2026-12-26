//! Bounded device-level recycling pool for native Metal steady-frame submission.
//!
//! Eliminates steady-state per-frame heap and Objective-C descriptor allocations across command
//! encoding, render pass setup, drawable/view wrapping, and shared-texture submit slots while
//! strictly releasing every Objective-C object before parking and draining completely on idle trim
//! or device drop.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::metal::{
    MTLCounterDontSample, MTLLoadAction, MTLPixelFormat, MTLRenderPassDescriptor, MTLStoreAction,
    MTLTexture, MTLTextureType,
};
use rune_objc::{Retained, autoreleasepool};
use rune_core::sync::Mutex;

use crate::lazy_init::{Subresource, SubresourceRange};

use super::compute::PassBindings;
use super::encode::Rec;
use super::resource::{TextureRaw, ViewRaw};
use super::submit::SLOT_PENDING;
use super::{Obj, Shared, send_sync};

/// Inline capacity for per-`Keep` unsubmitted encoder slot cells before spilling to heap.
/// Up to four merged passes/encoders stay completely allocation-free.
pub(super) const INLINE_SUBMIT_SLOTS: usize = 4;

const MAX_POOLED_SUBMIT_SLOTS: usize = 16;
const MAX_POOLED_RECS: usize = 4;
const MAX_POOLED_PASS_DESCS: usize = 4;
const MAX_POOLED_PASS_BINDINGS: usize = 4;
const MAX_POOLED_DRAWABLE_TEXTURES: usize = 4;
const MAX_POOLED_VIEWS: usize = 8;
const MAX_POOLED_PENDING_VECS: usize = 4;
const PENDING_VEC_TRIM_CAP: usize = 256;
const ARC_HEADER_BYTES: usize = 2 * std::mem::size_of::<usize>();

/// Rust-heap breakdown gauge tracking pooled native Metal steady-frame submission scratch
/// (`SubmitSlot`, `Rec`, `PassBindings`, `TextureRaw`, `ViewRaw`, and pending-op vector capacity).
pub(super) static METAL_POOL_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.gpu.metal.pool");

fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}

/// Small-buffer-optimized storage for `Keep::submit_slots`.
#[derive(Debug, Default)]
pub(super) struct SubmitSlots {
    inline: [Option<crate::SubmitSlot>; INLINE_SUBMIT_SLOTS],
    inline_len: u8,
    overflow: Vec<crate::SubmitSlot>,
}

impl SubmitSlots {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.inline_len == 0 && self.overflow.is_empty()
    }

    #[inline]
    pub(super) fn first(&self) -> Option<&crate::SubmitSlot> {
        if self.inline_len > 0 {
            self.inline[0].as_ref()
        } else {
            self.overflow.first()
        }
    }

    #[inline]
    pub(super) fn push(&mut self, slot: crate::SubmitSlot) {
        let n = usize::from(self.inline_len);
        if n < INLINE_SUBMIT_SLOTS {
            self.inline[n] = Some(slot);
            self.inline_len = (n + 1) as u8;
        } else {
            self.overflow.push(slot);
        }
    }

    pub(super) fn store_all(&self, value: u64) {
        for slot in self.inline[..usize::from(self.inline_len)].iter().flatten() {
            slot.store(value, Ordering::Release);
        }
        for slot in &self.overflow {
            slot.store(value, Ordering::Release);
        }
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        let n = usize::from(other.inline_len);
        for slot in &mut other.inline[..n] {
            if let Some(s) = slot.take() {
                self.push(s);
            }
        }
        other.inline_len = 0;
        for slot in other.overflow.drain(..) {
            self.push(slot);
        }
    }

    pub(super) fn drain_each(&mut self, mut f: impl FnMut(crate::SubmitSlot)) {
        let n = usize::from(self.inline_len);
        for slot in &mut self.inline[..n] {
            if let Some(s) = slot.take() {
                f(s);
            }
        }
        self.inline_len = 0;
        for slot in self.overflow.drain(..) {
            f(slot);
        }
    }

    pub(super) fn trim_overflow(&mut self) {
        if self.overflow.capacity() > 16 {
            self.overflow.shrink_to(0);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        usize::from(self.inline_len) + self.overflow.len()
    }

    #[cfg(test)]
    pub(super) fn overflow_capacity(&self) -> usize {
        self.overflow.capacity()
    }
}

/// Reusable `MTLRenderPassDescriptor` paired with a dirty mask of every attachment touched during
/// the active render pass setup so `reset` clears all Obj-C object references before parking.
pub(super) struct PooledRenderPassDesc {
    desc: Retained<MTLRenderPassDescriptor>,
    color_mask: u8,
    depth: bool,
    stencil: bool,
    timestamps: bool,
    occlusion: bool,
}
send_sync!(PooledRenderPassDesc);

impl std::fmt::Debug for PooledRenderPassDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledRenderPassDesc")
            .field("color_mask", &self.color_mask)
            .field("depth", &self.depth)
            .field("stencil", &self.stencil)
            .field("timestamps", &self.timestamps)
            .field("occlusion", &self.occlusion)
            .finish()
    }
}

impl PooledRenderPassDesc {
    fn new() -> Self {
        let desc = autoreleasepool(|| MTLRenderPassDescriptor::new());
        Self {
            desc,
            color_mask: 0,
            depth: false,
            stencil: false,
            timestamps: false,
            occlusion: false,
        }
    }

    /// Resets every touched attachment to fresh-descriptor defaults and releases all retained
    /// `MTLTexture`, `MTLBuffer`, and `MTLCounterSampleBuffer` references immediately.
    fn reset(&mut self) {
        if self.color_mask == 0
            && !self.depth
            && !self.stencil
            && !self.timestamps
            && !self.occlusion
        {
            return;
        }
        autoreleasepool(|| {
            let mut mask = self.color_mask;
            if mask != 0 {
                let colors = self.desc.color_attachments();
                while mask != 0 {
                    let idx = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    // SAFETY: `color_mask` only records indices `< 8` (Metal's max color slots).
                    let color = unsafe { colors.object_at_indexed_subscript(idx) };
                    color.set_texture(None);
                    color.set_resolve_texture(None);
                    color.set_depth_plane(0);
                    color.set_level(0);
                    color.set_slice(0);
                    color.set_load_action(MTLLoadAction::DontCare);
                    color.set_store_action(MTLStoreAction::DontCare);
                }
            }
            if self.depth {
                let depth = self.desc.depth_attachment();
                depth.set_texture(None);
                depth.set_level(0);
                depth.set_slice(0);
                depth.set_load_action(MTLLoadAction::DontCare);
                depth.set_store_action(MTLStoreAction::DontCare);
            }
            if self.stencil {
                let stencil = self.desc.stencil_attachment();
                stencil.set_texture(None);
                stencil.set_level(0);
                stencil.set_slice(0);
                stencil.set_load_action(MTLLoadAction::DontCare);
                stencil.set_store_action(MTLStoreAction::DontCare);
            }
            if self.timestamps {
                // SAFETY: attachment 0 exists on every `MTLRenderPassDescriptor`, and `timestamps`
                // is only set after `query::attach_render_timestamps` succeeded with hardware
                // counter-sampling support.
                unsafe {
                    let att = self.desc.sample_buffer_attachments().object_at_indexed_subscript(0);
                    att.set_sample_buffer(None);
                    att.set_start_of_vertex_sample_index(MTLCounterDontSample);
                    att.set_end_of_vertex_sample_index(MTLCounterDontSample);
                    att.set_start_of_fragment_sample_index(MTLCounterDontSample);
                    att.set_end_of_fragment_sample_index(MTLCounterDontSample);
                }
            }
            if self.occlusion {
                self.desc.set_visibility_result_buffer(None);
            }
        });
        self.color_mask = 0;
        self.depth = false;
        self.stencil = false;
        self.timestamps = false;
        self.occlusion = false;
    }
}

/// RAII lease over a pooled `MTLRenderPassDescriptor` that resets and returns it on drop,
/// including across early validation returns and unwinds.
pub(super) struct RenderPassDescLease<'a> {
    pool: &'a SubmitPool,
    inner: Option<PooledRenderPassDesc>,
}

impl RenderPassDescLease<'_> {
    #[inline]
    pub(super) fn raw(&self) -> &MTLRenderPassDescriptor {
        &self.inner.as_ref().expect("RenderPassDescLease active").desc
    }

    #[inline]
    pub(super) fn mark_color(&mut self, index: usize) {
        if index < 8 {
            self.inner.as_mut().expect("RenderPassDescLease active").color_mask |= 1u8 << index;
        }
    }

    #[inline]
    pub(super) fn mark_depth(&mut self) {
        self.inner.as_mut().expect("RenderPassDescLease active").depth = true;
    }

    #[inline]
    pub(super) fn mark_stencil(&mut self) {
        self.inner.as_mut().expect("RenderPassDescLease active").stencil = true;
    }

    #[inline]
    pub(super) fn mark_timestamps(&mut self) {
        self.inner.as_mut().expect("RenderPassDescLease active").timestamps = true;
    }

    #[inline]
    pub(super) fn mark_occlusion(&mut self) {
        self.inner.as_mut().expect("RenderPassDescLease active").occlusion = true;
    }
}

impl Drop for RenderPassDescLease<'_> {
    fn drop(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            inner.reset();
            self.pool.recycle_render_pass_desc(inner);
        }
    }
}

struct PoolInner {
    submit_slots: Vec<crate::SubmitSlot>,
    recs: Vec<Arc<Mutex<Rec>>>,
    render_pass_descs: Vec<PooledRenderPassDesc>,
    pass_bindings: Vec<PassBindings>,
    drawable_textures: Vec<Arc<TextureRaw>>,
    views: Vec<Arc<ViewRaw>>,
    pending_inits: Vec<Vec<(Arc<TextureRaw>, SubresourceRange)>>,
    pending_cpu_zeroes: Vec<Vec<(Arc<TextureRaw>, SubresourceRange)>>,
    pending_discards: Vec<Vec<(Arc<TextureRaw>, Subresource)>>,
    lease: procwatch::Lease,
}

impl Default for PoolInner {
    fn default() -> Self {
        Self {
            submit_slots: Vec::new(),
            recs: Vec::new(),
            render_pass_descs: Vec::new(),
            pass_bindings: Vec::new(),
            drawable_textures: Vec::new(),
            views: Vec::new(),
            pending_inits: Vec::new(),
            pending_cpu_zeroes: Vec::new(),
            pending_discards: Vec::new(),
            lease: procwatch::Lease::empty(&METAL_POOL_GAUGE),
        }
    }
}

impl PoolInner {
    fn estimated_bytes(&self) -> usize {
        let mut bytes = vec_bytes(&self.submit_slots)
            + self.submit_slots.len() * (ARC_HEADER_BYTES + std::mem::size_of::<AtomicU64>())
            + vec_bytes(&self.recs)
            + self.recs.len() * (ARC_HEADER_BYTES + std::mem::size_of::<Mutex<Rec>>())
            + vec_bytes(&self.render_pass_descs)
            + vec_bytes(&self.pass_bindings)
            + vec_bytes(&self.drawable_textures)
            + self.drawable_textures.len() * (ARC_HEADER_BYTES + std::mem::size_of::<TextureRaw>())
            + vec_bytes(&self.views)
            + self.views.len() * (ARC_HEADER_BYTES + std::mem::size_of::<ViewRaw>())
            + vec_bytes(&self.pending_inits)
            + vec_bytes(&self.pending_cpu_zeroes)
            + vec_bytes(&self.pending_discards);
        for rec in &self.recs {
            if let Some(guard) = rec.try_lock() {
                bytes += guard.heap_bytes();
            }
        }
        for v in &self.pending_inits {
            bytes += vec_bytes(v);
        }
        for v in &self.pending_cpu_zeroes {
            bytes += vec_bytes(v);
        }
        for v in &self.pending_discards {
            bytes += vec_bytes(v);
        }
        bytes
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let bytes = self.estimated_bytes();
        self.lease.set(bytes);
    }
}

/// Snapshot of pooled object counts for unit tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PoolStats {
    pub(super) submit_slots: usize,
    pub(super) recs: usize,
    pub(super) render_pass_descs: usize,
    pub(super) pass_bindings: usize,
    pub(super) drawable_textures: usize,
    pub(super) views: usize,
    pub(super) pending_inits: usize,
    pub(super) pending_cpu_zeroes: usize,
    pub(super) pending_discards: usize,
}

/// Bounded device-level leaf pool. Never acquires any other lock and never drops Objective-C
/// objects while holding its mutex.
#[derive(Default)]
pub(super) struct SubmitPool {
    inner: Mutex<PoolInner>,
}

impl std::fmt::Debug for SubmitPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.lock();
        f.debug_struct("SubmitPool")
            .field("submit_slots", &inner.submit_slots.len())
            .field("recs", &inner.recs.len())
            .field("render_pass_descs", &inner.render_pass_descs.len())
            .field("pass_bindings", &inner.pass_bindings.len())
            .field("drawable_textures", &inner.drawable_textures.len())
            .field("views", &inner.views.len())
            .finish_non_exhaustive()
    }
}

fn prepare_pending_vec<T>(mut vec: Vec<T>) -> Option<Vec<T>> {
    if !vec.is_empty() {
        autoreleasepool(|| vec.clear());
    }
    let cap = vec.capacity();
    if cap == 0 || cap > PENDING_VEC_TRIM_CAP {
        return None;
    }
    Some(vec)
}

impl SubmitPool {
    pub(super) fn take_submit_slot(&self) -> Option<crate::SubmitSlot> {
        let mut inner = self.inner.lock();
        let slot = inner.submit_slots.pop();
        if slot.is_some() {
            inner.sync_gauge();
        }
        slot
    }

    /// Reclaims `slot` into the free-list only when uniquely owned (`Arc::get_mut` succeeds),
    /// guaranteeing no `SharedTextureFence::PendingEncode` or `TextureUses::open_slots` entry can
    /// observe a recycled cell.
    pub(super) fn recycle_submit_slot(&self, mut slot: crate::SubmitSlot) {
        let Some(atomic) = Arc::get_mut(&mut slot) else {
            return;
        };
        *atomic.get_mut() = SLOT_PENDING;
        let mut inner = self.inner.lock();
        if inner.submit_slots.len() < MAX_POOLED_SUBMIT_SLOTS {
            inner.submit_slots.push(slot);
            inner.sync_gauge();
        }
    }

    pub(super) fn take_rec(&self) -> Option<Arc<Mutex<Rec>>> {
        let mut inner = self.inner.lock();
        let rec = inner.recs.pop();
        if rec.is_some() {
            inner.sync_gauge();
        }
        rec
    }

    pub(super) fn recycle_rec(&self, mut rec: Arc<Mutex<Rec>>) {
        let Some(mutex) = Arc::get_mut(&mut rec) else {
            return;
        };
        if !mutex.get_mut().is_parked_empty() {
            debug_assert!(false, "pooled Rec must hold no Shared, MTLCommandBuffer, or pending entries");
            return;
        }
        let mut inner = self.inner.lock();
        if inner.recs.len() < MAX_POOLED_RECS {
            inner.recs.push(rec);
            inner.sync_gauge();
        }
    }

    pub(super) fn lease_render_pass_desc(&self) -> RenderPassDescLease<'_> {
        // Release the pool mutex before allocating a fresh Objective-C descriptor.
        let pooled = {
            let mut inner = self.inner.lock();
            let desc = inner.render_pass_descs.pop();
            if desc.is_some() {
                inner.sync_gauge();
            }
            desc
        };
        let desc = pooled.unwrap_or_else(PooledRenderPassDesc::new);
        RenderPassDescLease {
            pool: self,
            inner: Some(desc),
        }
    }

    fn recycle_render_pass_desc(&self, desc: PooledRenderPassDesc) {
        let mut inner = self.inner.lock();
        if inner.render_pass_descs.len() < MAX_POOLED_PASS_DESCS {
            inner.render_pass_descs.push(desc);
            inner.sync_gauge();
        } else {
            drop(inner);
            autoreleasepool(|| drop(desc));
        }
    }

    pub(super) fn take_pass_bindings(&self) -> PassBindings {
        // Release the pool mutex before synchronizing buffer-swap state or constructing fresh bindings.
        let pooled = {
            let mut inner = self.inner.lock();
            let bindings = inner.pass_bindings.pop();
            if bindings.is_some() {
                inner.sync_gauge();
            }
            bindings
        };
        match pooled {
            Some(mut bindings) => {
                bindings.sync_swaps();
                bindings
            }
            None => PassBindings::new(),
        }
    }

    pub(super) fn recycle_pass_bindings(&self, mut bindings: PassBindings) {
        bindings.reset();
        let mut inner = self.inner.lock();
        if inner.pass_bindings.len() < MAX_POOLED_PASS_BINDINGS {
            inner.pass_bindings.push(bindings);
            inner.sync_gauge();
        }
    }

    pub(super) fn make_drawable_texture(
        &self,
        raw: Obj<MTLTexture>,
        format: crate::types::TextureFormat,
        usage: crate::types::TextureUsages,
        view_formats: Option<Arc<[crate::types::TextureFormat]>>,
    ) -> Arc<TextureRaw> {
        let fresh = TextureRaw::drawable(raw, format, usage, view_formats);
        let recycled = {
            let mut inner = self.inner.lock();
            let slot = inner.drawable_textures.pop();
            if slot.is_some() {
                inner.sync_gauge();
            }
            slot
        };
        if let Some(mut slot) = recycled
            && let Some(inner) = Arc::get_mut(&mut slot)
        {
            *inner = fresh;
            return slot;
        }
        Arc::new(fresh)
    }

    pub(super) fn recycle_drawable_texture(&self, mut raw: Arc<TextureRaw>) {
        let Some(inner) = Arc::get_mut(&mut raw) else {
            return;
        };
        // Release the Metal texture BEFORE dropping `owner` so external backing memory stays
        // valid for the full Objective-C lifetime of the texture.
        let mtl = inner.raw.take();
        if mtl.is_some() {
            autoreleasepool(|| drop(mtl));
        }
        let owner = inner.owner.take();
        inner.uses = None;
        inner.lazy_init = None;
        inner.live = None;
        inner.view_formats = None;
        inner.drawable = false;
        drop(owner);
        let mut pool = self.inner.lock();
        if pool.drawable_textures.len() < MAX_POOLED_DRAWABLE_TEXTURES {
            pool.drawable_textures.push(raw);
            pool.sync_gauge();
        }
    }

    pub(super) fn make_view_raw(&self, fresh: ViewRaw) -> Arc<ViewRaw> {
        let recycled = {
            let mut inner = self.inner.lock();
            let slot = inner.views.pop();
            if slot.is_some() {
                inner.sync_gauge();
            }
            slot
        };
        if let Some(mut slot) = recycled
            && let Some(inner) = Arc::get_mut(&mut slot)
        {
            *inner = fresh;
            return slot;
        }
        Arc::new(fresh)
    }

    pub(super) fn recycle_view_raw(&self, mut view: Arc<ViewRaw>) {
        let Some(inner) = Arc::get_mut(&mut view) else {
            return;
        };
        // Release the Metal texture BEFORE dropping `owner` or parent `texture` so CoreVideo /
        // external backing owners are never reclaimed while Metal still holds the texture.
        let mtl = inner.raw.take();
        if mtl.is_some() {
            autoreleasepool(|| drop(mtl));
        }
        let texture = inner.texture.take();
        let owner = inner.owner.take();
        inner.uses = None;
        inner.drawable = false;
        drop(texture);
        drop(owner);
        let mut pool = self.inner.lock();
        if pool.views.len() < MAX_POOLED_VIEWS {
            pool.views.push(view);
            pool.sync_gauge();
        }
    }

    pub(super) fn take_pending_inits(&self) -> Vec<(Arc<TextureRaw>, SubresourceRange)> {
        let pooled = {
            let mut inner = self.inner.lock();
            let v = inner.pending_inits.pop();
            if v.is_some() {
                inner.sync_gauge();
            }
            v
        };
        pooled.unwrap_or_default()
    }

    pub(super) fn recycle_pending_inits(&self, vec: Vec<(Arc<TextureRaw>, SubresourceRange)>) {
        if let Some(vec) = prepare_pending_vec(vec) {
            let mut inner = self.inner.lock();
            if inner.pending_inits.len() < MAX_POOLED_PENDING_VECS {
                inner.pending_inits.push(vec);
                inner.sync_gauge();
            }
        }
    }

    pub(super) fn take_pending_cpu_zeroes(&self) -> Vec<(Arc<TextureRaw>, SubresourceRange)> {
        let pooled = {
            let mut inner = self.inner.lock();
            let v = inner.pending_cpu_zeroes.pop();
            if v.is_some() {
                inner.sync_gauge();
            }
            v
        };
        pooled.unwrap_or_default()
    }

    pub(super) fn recycle_pending_cpu_zeroes(
        &self,
        vec: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    ) {
        if let Some(vec) = prepare_pending_vec(vec) {
            let mut inner = self.inner.lock();
            if inner.pending_cpu_zeroes.len() < MAX_POOLED_PENDING_VECS {
                inner.pending_cpu_zeroes.push(vec);
                inner.sync_gauge();
            }
        }
    }

    pub(super) fn take_pending_discards(&self) -> Vec<(Arc<TextureRaw>, Subresource)> {
        let pooled = {
            let mut inner = self.inner.lock();
            let v = inner.pending_discards.pop();
            if v.is_some() {
                inner.sync_gauge();
            }
            v
        };
        pooled.unwrap_or_default()
    }

    pub(super) fn recycle_pending_discards(&self, vec: Vec<(Arc<TextureRaw>, Subresource)>) {
        if let Some(vec) = prepare_pending_vec(vec) {
            let mut inner = self.inner.lock();
            if inner.pending_discards.len() < MAX_POOLED_PENDING_VECS {
                inner.pending_discards.push(vec);
                inner.sync_gauge();
            }
        }
    }

    /// Releases every cached shell and descriptor outside the pool lock so idle periods and
    /// device teardown retain zero pool memory and zero Objective-C objects.
    pub(super) fn trim(&self) {
        let drained = {
            let mut inner = self.inner.lock();
            inner.lease.set(0);
            std::mem::take(&mut *inner)
        };
        autoreleasepool(|| drop(drained));
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.inner.lock().lease.bytes()
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> PoolStats {
        let inner = self.inner.lock();
        PoolStats {
            submit_slots: inner.submit_slots.len(),
            recs: inner.recs.len(),
            render_pass_descs: inner.render_pass_descs.len(),
            pass_bindings: inner.pass_bindings.len(),
            drawable_textures: inner.drawable_textures.len(),
            views: inner.views.len(),
            pending_inits: inner.pending_inits.len(),
            pending_cpu_zeroes: inner.pending_cpu_zeroes.len(),
            pending_discards: inner.pending_discards.len(),
        }
    }
}

fn empty_texture_raw() -> Arc<TextureRaw> {
    static EMPTY: OnceLock<Arc<TextureRaw>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| {
        Arc::new(TextureRaw {
            raw: None,
            size: crate::types::Extent3d::default(),
            format: crate::types::TextureFormat::Rgba8Unorm,
            mtl_format: MTLPixelFormat::Invalid,
            view_formats: None,
            dimension: crate::types::TextureDimension::D2,
            raw_type: MTLTextureType::Type2D,
            sample_count: 1,
            layers: 1,
            mips: 1,
            usage: crate::types::TextureUsages::empty(),
            drawable: false,
            shared_storage: false,
            uses: None,
            lazy_init: None,
            zero_count: AtomicU64::new(0),
            owner: None,
            live: None,
        })
    }))
}

fn empty_view_raw() -> Arc<ViewRaw> {
    static EMPTY: OnceLock<Arc<ViewRaw>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| {
        Arc::new(ViewRaw {
            raw: None,
            extent: (0, 0),
            format: crate::types::TextureFormat::Rgba8Unorm,
            mtl_format: MTLPixelFormat::Invalid,
            aspect: crate::types::TextureAspect::All,
            dimension: crate::types::TextureViewDimension::D2,
            sample_count: 1,
            usage: crate::types::TextureUsages::empty(),
            device_id: None,
            drawable: false,
            uses: None,
            texture: None,
            range: SubresourceRange {
                base_mip: 0,
                mips: 1,
                base_layer: 0,
                layers: 1,
            },
            mip_extent: crate::types::Extent3d::default(),
            owner: None,
        })
    }))
}

pub(super) fn drop_drawable_texture(raw: &mut Arc<TextureRaw>, shared: &mut Option<Arc<Shared>>) {
    if !raw.drawable {
        return;
    }
    let Some(shared) = shared.take() else {
        return;
    };
    if Arc::strong_count(raw) != 1 || Arc::weak_count(raw) != 0 {
        return;
    }
    let owned = std::mem::replace(raw, empty_texture_raw());
    shared.pool.recycle_drawable_texture(owned);
}

pub(super) fn make_view_raw(shared: Option<&Shared>, fresh: ViewRaw) -> Arc<ViewRaw> {
    match shared {
        Some(s) => s.pool.make_view_raw(fresh),
        None => Arc::new(fresh),
    }
}

pub(super) fn drop_view(raw: &mut Arc<ViewRaw>, shared: &mut Option<Arc<Shared>>) {
    let Some(shared) = shared.take() else {
        return;
    };
    if Arc::strong_count(raw) != 1 || Arc::weak_count(raw) != 0 {
        return;
    }
    let owned = std::mem::replace(raw, empty_view_raw());
    shared.pool.recycle_view_raw(owned);
}
