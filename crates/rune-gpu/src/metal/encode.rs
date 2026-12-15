//! The command encoder: one `MTLCommandBuffer` with unretained references, blit copies between
//! passes, and the list of what it used, which the queue keeps alive until the buffer completes.

#![allow(unsafe_code)]

mod direct;
mod shared;

use std::any::Any;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ENCODER_ID: AtomicU64 = AtomicU64::new(1);

use objc2_foundation::NSRange;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::MTLResource;
use objc2_metal::{MTLBlitCommandEncoder, MTLBlitOption, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLEvent, MTLOrigin, MTLResourceOptions, MTLSize, MTLTexture};
use objc2::runtime::ProtocolObject;
use rune_core::sync::Mutex;
use wgpu::custom::*;

use crate::lazy_init::{Event, Subresource, SubresourceRange};
pub(super) use shared::{copy_range, is_full_mip, replace_texture, replace_texture_rect, zero_shared_subresource, zero_texture};
use super::clear::lazy_prepare_subresources;
use super::compute::MetalComputePass;
use super::pass::MetalPass;
use super::query::QuerySet;
use super::resource::{MetalBuffer, MetalTexture, TextureRaw};
use super::submit::Keep;
use super::write_check::{
    BufferSide, Direction, Place, Span, Target, WriteError, check_buffer_copy, check_clear_buffer, check_resolve_query_set, check_texel_copy,
    check_texture_copy,
};
use super::{Obj, Shared, send_sync};

const REC_SCRATCH_TRIM_CAP: usize = 256;

fn trim_scratch_vec<T>(vec: &mut Vec<T>) {
    vec.clear();
    if vec.capacity() > REC_SCRATCH_TRIM_CAP {
        vec.shrink_to(0);
    }
}

/// What an encoder has recorded so far. Its passes share it, so a pass's resources join it.
#[derive(Debug)]
pub(super) struct Rec {
    shared: Option<Arc<Shared>>,
    open: Open,
    pub(super) keep: Keep,
    /// Whether a pass drew into a drawable, so the buffer waits for its present.
    pub(super) drawable: bool,
    /// Whether this encoder encoded an external `MTLEvent` wait (`encodeWaitForEvent`).
    pub(super) has_external_wait: bool,
    /// Events set once the buffer's work finished (`super::signal_event_on_finish`).
    signals: Vec<(Obj<dyn MTLEvent>, u64)>,
    /// Deduplicated BLAS allocations referenced indirectly by TLAS builds/passes on macOS 15+.
    #[cfg(feature = "metal-ray-query")]
    rt_dependencies: Vec<Arc<super::ray_query::BlasRaw>>,
    /// Deferred `WriteFull` lazy-init transitions committed on `Queue::submit` (dropped if unsubmitted).
    pub(super) pending_inits: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    /// Deferred shared-texture reads/loads checked and CPU-zeroed at `Queue::submit` if still uninit.
    pub(super) pending_cpu_zeroes: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    /// Deferred shared-texture `StoreOp::Discard` transitions committed on `Queue::submit`.
    pub(super) pending_discards: Vec<(Arc<TextureRaw>, Subresource)>,
    /// Set when `poison` recorded the first device loss so callers dispatch outside `Rec`.
    dispatch_lost: bool,
    #[cfg(debug_assertions)]
    label: Option<Box<str>>,
}

/// An event a command buffer waits for or signals, kept until the buffer completes (it doesn't
/// retain what it uses).
struct KeptEvent(#[allow(dead_code)] Obj<dyn MTLEvent>);
send_sync!(KeptEvent);

/// The command buffer as recorded so far.
#[derive(Debug, Default)]
enum Open {
    /// Nothing recorded yet.
    #[default]
    Empty,
    Buffer(Obj<dyn MTLCommandBuffer>),
    /// A blit encoder is open for copies, until a pass or `finish` ends it.
    Blit(Obj<dyn MTLCommandBuffer>, Obj<dyn MTLBlitCommandEncoder>),
    /// Command-buffer or encoder creation returned `nil`; `recording` is already balanced.
    Poisoned,
}

impl Open {
    /// The buffer, ending an open blit encoder.
    fn close(self) -> Option<Obj<dyn MTLCommandBuffer>> {
        match self {
            Open::Empty | Open::Poisoned => None,
            Open::Buffer(cb) => Some(cb),
            Open::Blit(cb, blit) => {
                blit.endEncoding();
                Some(cb)
            }
        }
    }
}

pub(crate) struct MetalEncoder {
    id: u64,
    rec: Option<Arc<Mutex<Rec>>>,
}

/// A finished encoder's buffer, until a submit takes it.
pub(crate) struct MetalCommandBuffer(Mutex<Option<Recorded>>);
super::shader::debug_stub!(MetalEncoder, MetalCommandBuffer);

#[derive(Debug)]
pub(super) struct Recorded {
    pub(super) cb: Obj<dyn MTLCommandBuffer>,
    pub(super) keep: Keep,
    pub(super) drawable: bool,
    pub(super) has_external_wait: bool,
    pending_inits: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    pending_cpu_zeroes: Vec<(Arc<TextureRaw>, SubresourceRange)>,
    pending_discards: Vec<(Arc<TextureRaw>, Subresource)>,
    pub(super) shared: Arc<Shared>,
}

send_sync!(Rec, Recorded);

impl Rec {
    fn new(shared: Arc<Shared>, keep: Keep, label: Option<&str>) -> Self {
        #[cfg(not(debug_assertions))]
        let _ = label;
        Self {
            shared: Some(shared),
            open: Open::Empty,
            keep,
            drawable: false,
            has_external_wait: false,
            signals: Vec::new(),
            #[cfg(feature = "metal-ray-query")]
            rt_dependencies: Vec::new(),
            pending_inits: Vec::new(),
            pending_cpu_zeroes: Vec::new(),
            pending_discards: Vec::new(),
            dispatch_lost: false,
            #[cfg(debug_assertions)]
            label: label.map(Box::from),
        }
    }

    fn reset_for_reuse(&mut self, shared: Arc<Shared>, keep: Keep, label: Option<&str>) {
        #[cfg(not(debug_assertions))]
        let _ = label;
        debug_assert!(self.is_parked_empty());
        self.shared = Some(shared);
        self.open = Open::Empty;
        self.keep = keep;
        self.drawable = false;
        self.has_external_wait = false;
        self.dispatch_lost = false;
        #[cfg(debug_assertions)]
        {
            self.label = label.map(Box::from);
        }
    }

    fn clear_scratch_for_pool(&mut self) {
        self.drawable = false;
        self.has_external_wait = false;
        self.dispatch_lost = false;
        trim_scratch_vec(&mut self.signals);
        #[cfg(feature = "metal-ray-query")]
        trim_scratch_vec(&mut self.rt_dependencies);
        trim_scratch_vec(&mut self.pending_inits);
        trim_scratch_vec(&mut self.pending_cpu_zeroes);
        trim_scratch_vec(&mut self.pending_discards);
        #[cfg(debug_assertions)]
        {
            self.label = None;
        }
    }

    pub(super) fn is_parked_empty(&self) -> bool {
        self.shared.is_none()
            && matches!(self.open, Open::Empty)
            && self.signals.is_empty()
            && {
                #[cfg(feature = "metal-ray-query")]
                {
                    self.rt_dependencies.is_empty()
                }
                #[cfg(not(feature = "metal-ray-query"))]
                {
                    true
                }
            }
            && self.pending_inits.is_empty()
            && self.pending_cpu_zeroes.is_empty()
            && self.pending_discards.is_empty()
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.signals.capacity() * std::mem::size_of::<(Obj<dyn MTLEvent>, u64)>()
            + {
                #[cfg(feature = "metal-ray-query")]
                {
                    self.rt_dependencies.capacity() * std::mem::size_of::<Arc<super::ray_query::BlasRaw>>()
                }
                #[cfg(not(feature = "metal-ray-query"))]
                {
                    0
                }
            }
            + self.pending_inits.capacity() * std::mem::size_of::<(Arc<TextureRaw>, SubresourceRange)>()
            + self.pending_cpu_zeroes.capacity() * std::mem::size_of::<(Arc<TextureRaw>, SubresourceRange)>()
            + self.pending_discards.capacity() * std::mem::size_of::<(Arc<TextureRaw>, Subresource)>()
    }

    pub(super) fn is_poisoned(&self) -> bool { matches!(self.open, Open::Poisoned) }

    /// Poisons the encoder after a `nil` command buffer or encoder, balancing `Shared::recording`
    /// and recording device loss for dispatch once the caller drops the `Rec` lock.
    pub(super) fn poison(&mut self, message: &str) {
        let prev = std::mem::replace(&mut self.open, Open::Poisoned);
        if let Some(cb) = prev.close() {
            drop(cb);
            self.shared().recording.fetch_sub(1, Ordering::AcqRel);
        }
        self.keep.clear();
        self.drawable = false;
        self.has_external_wait = false;
        self.signals.clear();
        #[cfg(feature = "metal-ray-query")]
        self.rt_dependencies.clear();
        self.pending_inits.clear();
        self.pending_cpu_zeroes.clear();
        self.pending_discards.clear();
        let lost = {
            let shared = self.shared();
            let mut st = shared.state.lock();
            shared.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, message.to_owned())
        };
        if lost {
            self.dispatch_lost = true;
        }
    }

    pub(super) fn take_dispatch_lost(&mut self) -> Option<Arc<Shared>> {
        std::mem::take(&mut self.dispatch_lost).then(|| self.shared_arc())
    }

    /// The buffer, made on the first command: from then until it is submitted or dropped, the
    /// encoder counts in `Shared::recording`, so read buffer storage only after this.
    pub(super) fn cb(&mut self) -> Option<&ProtocolObject<dyn MTLCommandBuffer>> {
        if let Open::Empty = self.open {
            let Some(cb) = self.shared().command_buffer() else {
                self.poison("Metal could not create a command buffer");
                return None;
            };
            self.shared().recording.fetch_add(1, Ordering::AcqRel);
            #[cfg(debug_assertions)]
            {
                let label = self.label.as_deref().unwrap_or("rune metal encoder");
                cb.setLabel(Some(&NSString::from_str(label)));
            }
            self.open = Open::Buffer(cb);
        }
        match &self.open {
            Open::Buffer(cb) | Open::Blit(cb, _) => Some(cb),
            Open::Empty | Open::Poisoned => None,
        }
    }

    /// The buffer for a render or compute pass: an open blit encoder ends first, as Metal
    /// allows one encoder at a time.
    pub(super) fn pass_buffer(&mut self) -> Option<&ProtocolObject<dyn MTLCommandBuffer>> {
        if let Open::Blit(..) = self.open
            && let Some(cb) = std::mem::take(&mut self.open).close()
        {
            self.open = Open::Buffer(cb);
        }
        self.cb()
    }

    pub(super) fn blit(&mut self, reason: &'static str) -> Option<&ProtocolObject<dyn MTLBlitCommandEncoder>> {
        if !matches!(self.open, Open::Blit(..)) {
            self.cb()?;
            let Open::Buffer(cb) = &self.open else { return None };
            let Some(blit) = self.shared().blit_encoder(cb, reason) else {
                self.poison("Metal could not create a blit command encoder");
                return None;
            };
            #[cfg(debug_assertions)]
            blit.setLabel(Some(&NSString::from_str("rune metal blit")));
            let Open::Buffer(cb) = std::mem::take(&mut self.open) else { unreachable!("checked above") };
            self.open = Open::Blit(cb, blit);
        }
        match &self.open {
            Open::Blit(_, blit) => Some(blit),
            _ => None,
        }
    }

    pub(super) fn keep(&mut self, items: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>) { self.keep.extend(items); }
    fn use_texture(&mut self, tex: &TextureRaw) { if let Some(uses) = &tex.uses { self.keep.use_texture(uses); } }

    #[cfg(feature = "metal-ray-query")]
    pub(super) fn add_rt_dependencies(&mut self, deps: &[Arc<super::ray_query::BlasRaw>]) {
        for dep in deps {
            if !self.rt_dependencies.iter().any(|existing| Arc::ptr_eq(existing, dep)) {
                self.rt_dependencies.push(dep.clone());
            }
        }
    }

    pub(super) fn shared(&self) -> &Shared { self.shared.as_deref().expect("active Rec holds Shared") }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.shared.as_ref().expect("active Rec holds Shared").clone() }
}

impl Drop for Rec {
    /// An encoder dropped unfinished. Metal ends a buffer's open encoders when it frees the
    /// buffer, reading their attachments, so the buffer goes before what it used.
    fn drop(&mut self) {
        let Some(shared) = self.shared.take() else {
            debug_assert!(matches!(self.open, Open::Empty));
            return;
        };
        if std::mem::take(&mut self.open).close().is_some() { shared.recording.fetch_sub(1, Ordering::AcqRel); }
        shared.recycle(std::mem::take(&mut self.keep));
    }
}

impl MetalEncoder {
    pub(crate) fn new(shared: Arc<Shared>, label: Option<&str>) -> Self {
        let keep = shared.keep_list();
        let rec = match shared.pool.take_rec() {
            Some(mut rec_arc) => {
                if let Some(mutex) = Arc::get_mut(&mut rec_arc) {
                    mutex.get_mut().reset_for_reuse(shared, keep, label);
                    rec_arc
                } else {
                    Arc::new(Mutex::new(Rec::new(shared, keep, label)))
                }
            }
            None => Arc::new(Mutex::new(Rec::new(shared, keep, label))),
        };
        MetalEncoder {
            id: NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed),
            rec: Some(rec),
        }
    }

    #[inline]
    pub(super) fn rec(&self) -> &Arc<Mutex<Rec>> {
        self.rec.as_ref().expect("MetalEncoder not dropped")
    }

    #[inline]
    pub(super) fn id(&self) -> u64 { self.id }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.rec().lock().shared_arc() }

    pub(super) fn with_rec<R>(&self, f: impl FnOnce(&mut Rec) -> R) -> R {
        let (out, dispatch) = {
            let mut rec = self.rec().lock();
            let out = f(&mut rec);
            (out, rec.take_dispatch_lost())
        };
        if let Some(shared) = dispatch {
            shared.dispatch();
        }
        out
    }

    /// Before what this encoder records next, the GPU waits until `event` reaches `value`.
    pub(super) fn wait_for_event(&self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        let event = retain(event);
        self.with_rec(|rec| {
            let Some(cb) = rec.pass_buffer() else { return };
            cb.encodeWaitForEvent_value(&event, value);
            rec.has_external_wait = true;
            rec.keep([Arc::new(KeptEvent(event)) as _]);
        });
    }

    /// Once all this encoder's work finished, the GPU sets `event` to `value`.
    pub(super) fn signal_on_finish(&self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        self.rec().lock().signals.push((retain(event), value));
    }

    pub(super) fn finish_direct(&mut self) -> MetalCommandBuffer {
        let recorded = self.with_rec(|rec| {
            if !rec.signals.is_empty() && rec.cb().is_none() {
                return None;
            }
            std::mem::take(&mut rec.open).close().and_then(|cb| {
                let shared = rec.shared_arc();
                #[cfg(feature = "metal-ray-query")]
                if !rec.rt_dependencies.is_empty() && shared.use_residency_set() {
                    if !super::ray_query::attach_residency_set(&shared, &cb, &mut rec.rt_dependencies, &mut rec.keep) {
                        drop(cb);
                        shared.recording.fetch_sub(1, Ordering::AcqRel);
                        rec.keep.clear();
                        rec.drawable = false;
                        rec.has_external_wait = false;
                        rec.signals.clear();
                        rec.pending_inits.clear();
                        rec.pending_cpu_zeroes.clear();
                        rec.pending_discards.clear();
                        return None;
                    }
                } else {
                    rec.rt_dependencies.clear();
                }
                for (event, value) in rec.signals.drain(..) {
                    cb.encodeSignalEvent_value(&event, value);
                    rec.keep.push(Arc::new(KeptEvent(event)) as _);
                }
                let pending_inits = if rec.pending_inits.is_empty() {
                    Vec::new()
                } else {
                    std::mem::replace(&mut rec.pending_inits, shared.pool.take_pending_inits())
                };
                let pending_cpu_zeroes = if rec.pending_cpu_zeroes.is_empty() {
                    Vec::new()
                } else {
                    std::mem::replace(&mut rec.pending_cpu_zeroes, shared.pool.take_pending_cpu_zeroes())
                };
                let pending_discards = if rec.pending_discards.is_empty() {
                    Vec::new()
                } else {
                    std::mem::replace(&mut rec.pending_discards, shared.pool.take_pending_discards())
                };
                Some(Recorded {
                    cb,
                    keep: std::mem::take(&mut rec.keep),
                    drawable: rec.drawable,
                    has_external_wait: rec.has_external_wait,
                    pending_inits,
                    pending_cpu_zeroes,
                    pending_discards,
                    shared,
                })
            })
        });
        MetalCommandBuffer(Mutex::new(recorded))
    }

    #[track_caller]
    fn prepare_texel_copy<'a>(&self, tex_info: &wgpu::TexelCopyTextureInfo<'_>, buf_info: &'a wgpu::TexelCopyBufferInfo<'_>, dir: Direction, call: &str, size: wgpu::Extent3d) -> Option<(Arc<TextureRaw>, &'a MetalBuffer, Span)> {
        let tex = texture(tex_info);
        let buf = buf_info.buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        if !tex.is_valid() || !buf.store.is_valid() { return None }
        match check_texel_copy(place(tex_info, &tex), dir, buffer_side(buf_info), buf_info.layout, size) {
            Ok(Some(span)) => Some((tex, buf, span)),
            Ok(None) => None,
            Err(err) => { refuse(self.rec(), call, "copy", err); None }
        }
    }
}

impl Drop for MetalEncoder {
    fn drop(&mut self) {
        let Some(mut rec_arc) = self.rec.take() else {
            return;
        };
        let Some(mutex) = Arc::get_mut(&mut rec_arc) else {
            return;
        };
        let rec = mutex.get_mut();
        let Some(shared) = rec.shared.take() else {
            return;
        };
        // Drop any unfinished buffer before recycling `keep` so Metal never reads freed attachments.
        if std::mem::take(&mut rec.open).close().is_some() {
            shared.recording.fetch_sub(1, Ordering::AcqRel);
        }
        let keep = std::mem::take(&mut rec.keep);
        rec.clear_scratch_for_pool();
        shared.recycle(keep);
        shared.pool.recycle_rec(rec_arc);
    }
}

fn retain(event: &ProtocolObject<dyn MTLEvent>) -> Obj<dyn MTLEvent> {
    objc2::Message::retain(event)
}

impl MetalCommandBuffer {
    pub(super) fn take(&self) -> Option<Recorded> { self.0.lock().take() }
}

impl Recorded {
    pub(super) fn has_pending_cpu_zeroes(&self) -> bool {
        !self.pending_cpu_zeroes.is_empty()
    }

    /// Drains deferred shared-texture CPU-zero checks while preserving vector capacity for pooling.
    pub(super) fn drain_pending_cpu_zeroes(
        &mut self,
    ) -> std::vec::Drain<'_, (Arc<TextureRaw>, SubresourceRange)> {
        self.pending_cpu_zeroes.drain(..)
    }

    /// Publishes deferred `WriteFull` lazy-init transitions once `Queue::submit` commits this buffer.
    pub(super) fn commit_pending_inits(&mut self) {
        for (tex, range) in self.pending_inits.drain(..) {
            if let Some(lazy) = &tex.lazy_init && lazy.has_uninit() {
                let effects = lazy.step(Event::WriteFull(range));
                debug_assert!(effects.is_empty());
            }
        }
    }

    /// Publishes deferred shared-texture `StoreOp::Discard` transitions once `Queue::submit` commits this buffer.
    pub(super) fn commit_pending_discards(&mut self) {
        for (tex, sub) in self.pending_discards.drain(..) {
            if let Some(lazy) = &tex.lazy_init {
                lazy.mark_discarded(sub);
            }
        }
    }

    /// No longer recording: submitted, or dropped unsubmitted.
    pub(super) fn close(self) -> (Obj<dyn MTLCommandBuffer>, Keep) {
        self.shared.recording.fetch_sub(1, Ordering::AcqRel);
        self.shared.pool.recycle_pending_inits(self.pending_inits);
        self.shared.pool.recycle_pending_cpu_zeroes(self.pending_cpu_zeroes);
        self.shared.pool.recycle_pending_discards(self.pending_discards);
        (self.cb, self.keep)
    }
}

impl Drop for MetalCommandBuffer {
    fn drop(&mut self) {
        if let Some(recorded) = self.0.get_mut().take() {
            let shared = recorded.shared.clone();
            let (cb, keep) = recorded.close();
            drop(cb);
            shared.recycle(keep);
        }
    }
}

fn origin(o: wgpu::Origin3d, z: u32) -> MTLOrigin { MTLOrigin { x: o.x as usize, y: o.y as usize, z: z as usize } }

fn extent(width: u32, height: u32, depth: u32) -> MTLSize { MTLSize { width: width as usize, height: height as usize, depth: depth as usize } }

fn blit_option(format: wgpu::TextureFormat, aspect: wgpu::TextureAspect) -> MTLBlitOption {
    if !format.is_combined_depth_stencil_format() { return MTLBlitOption::None }
    match aspect {
        wgpu::TextureAspect::DepthOnly => MTLBlitOption::DepthFromDepthStencil,
        wgpu::TextureAspect::StencilOnly => MTLBlitOption::StencilFromDepthStencil,
        _ => MTLBlitOption::None,
    }
}

/// The copies a texture region splits into: one per array layer, or one for a 3D texture.
/// Yields (slice, z, depth, image index).
fn layers(t: &TextureRaw, at: wgpu::Origin3d, size: wgpu::Extent3d) -> impl Iterator<Item = (usize, u32, u32, usize)> {
    let three = t.dimension == wgpu::TextureDimension::D3;
    let count = if three { 1 } else { size.depth_or_array_layers };
    (0..count).map(move |i| if three { (0, at.z, size.depth_or_array_layers, 0) } else { ((at.z + i) as usize, 0, 1, i as usize) })
}

/// Bytes of zeros a texture's first clear copies from: the widest row, 16384 texels of 16 bytes.
pub(super) const ZEROS: usize = 256 << 10;

/// Lazily allocated `ZEROS`-byte slice of zeros for CPU `replaceRegion` clears.
///
/// Kept off `static [u8; ZEROS] = [0; ZEROS]` so Mach-O/PE/ELF do not emit 256 KiB of literal
/// zero bytes per call site into file-backed `__TEXT,__const`, and so apps pay zero RAM until
/// their first shared-texture zero fill.
pub(super) fn zero_page() -> &'static [u8] {
    static ZERO_BYTES: OnceLock<Box<[u8]>> = OnceLock::new();
    ZERO_BYTES.get_or_init(|| vec![0u8; ZEROS].into_boxed_slice())
}

/// A buffer of `ZEROS` zeroed bytes, outside the live buffer count.
#[derive(Debug)]
pub(super) struct Zeros(pub(super) Obj<dyn MTLBuffer>);
send_sync!(Zeros);

impl Zeros {
    pub(super) fn new(shared: &Shared) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::ZEROS) { return None }
        let raw = shared.device.newBufferWithLength_options(ZEROS, MTLResourceOptions::StorageModeShared)?;
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str("rune metal zeros")));
        Some(Zeros(raw))
    }
}

pub(super) fn texture_block_copy_size(texture: &TextureRaw) -> Option<u32> {
    if super::format::compact_format_of_mtl(texture.mtl_format).is_some() {
        Some(4)
    } else {
        texture.format.block_copy_size(None)
    }
}

/// Clears one `(mip, layer)` of a Private render-attachment texture to zero via a clear-only render
/// pass, opening no blit encoder. Returns `false` when Metal returned `nil` for the render encoder.
pub(super) fn clear_subresource(shared: &Shared, cb: &ProtocolObject<dyn MTLCommandBuffer>, texture: &TextureRaw, mip: u32, layer: u32) -> bool {
    super::clear::clear_subresource_aspect(shared, cb, texture, mip, layer, crate::texture_clear::ClearAspect::for_format_all(texture.format))
}

pub(super) struct TextureCopy<'a> {
    pub(super) texture: &'a TextureRaw,
    pub(super) aspect: wgpu::TextureAspect,
    pub(super) mip: u32,
    pub(super) origin: wgpu::Origin3d,
}

impl<'a> TextureCopy<'a> {
    fn from_info(texture: &'a TextureRaw, info: &wgpu::TexelCopyTextureInfo<'_>) -> Self {
        Self { texture, aspect: info.aspect, mip: info.mip_level, origin: info.origin }
    }
}

fn for_each_texel_slice(
    copy: &TextureCopy<'_>, span: Span, size: wgpu::Extent3d,
    mut f: impl FnMut(&ProtocolObject<dyn MTLTexture>, usize, MTLOrigin, MTLSize, usize, usize, usize, MTLBlitOption),
) {
    let Some(raw) = &copy.texture.raw else { return };
    let (row, image) = (span.row(), span.image());
    // Metal expects virtual (unrounded) mip extents for buffer-texture copies.
    let (copy_w, copy_h) = crate::features::clamp_copy_size_to_mip_virtual(copy.texture.size, copy.mip, copy.origin, size);
    let options = blit_option(copy.texture.format, copy.aspect);
    for (slice, z, depth, i) in layers(copy.texture, copy.origin, size) {
        f(raw, slice, origin(copy.origin, z), extent(copy_w, copy_h, depth), span.offset() + image * i, row, if depth > 1 { image } else { 0 }, options);
    }
}

/// Copies `size` of `buffer` at `span`'s offset and strides into `dst`. `span` is what
/// `check_write` or `check_texel_copy` returned for this copy, rebased if the bytes moved.
pub(super) fn buffer_to_texture(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, buffer: &ProtocolObject<dyn MTLBuffer>, span: Span, dst: TextureCopy<'_>, size: wgpu::Extent3d) {
    for_each_texel_slice(&dst, span, size, |dst_raw, slice, at, ext, offset, row, per_image, options| {
        // SAFETY: the check that made `span` bounded the region by `dst` and the bytes it reads
        // at these strides by `buffer`; `ext` clamps tail compressed blocks to the mip's virtual edge.
        unsafe { blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin_options(buffer, offset, row, per_image, ext, dst_raw, slice, dst.mip as usize, at, options) }
    });
}

/// Copies `size` of `src` into `buffer` at `span`'s offset and strides, from `check_texel_copy`.
fn texture_to_buffer(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, src: TextureCopy<'_>, buffer: &ProtocolObject<dyn MTLBuffer>, span: Span, size: wgpu::Extent3d) {
    for_each_texel_slice(&src, span, size, |src_raw, slice, at, ext, offset, row, per_image, options| {
        // SAFETY: `check_texel_copy` bounded the region by `src` and the bytes it writes at
        // these strides by `buffer`; `ext` clamps tail compressed blocks to the mip's virtual edge.
        unsafe { blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage_options(src_raw, slice, src.mip as usize, at, ext, buffer, offset, row, per_image, options) }
    });
}

fn texture(info: &wgpu::TexelCopyTextureInfo<'_>) -> Arc<TextureRaw> {
    info.texture.as_custom::<MetalTexture>().expect("a Metal texture").raw.clone()
}

fn buffer(buffer: &DispatchBuffer) -> &MetalBuffer { buffer.as_custom::<MetalBuffer>().expect("a Metal buffer") }

pub(super) fn place(info: &wgpu::TexelCopyTextureInfo<'_>, texture: &TextureRaw) -> Place {
    Place { target: Target::of(texture), usage: info.texture.usage(), mip: info.mip_level, aspect: info.aspect, origin: info.origin }
}

fn buffer_side(info: &wgpu::TexelCopyBufferInfo<'_>) -> BufferSide { BufferSide { size: info.buffer.size(), usage: info.buffer.usage() } }
fn metal_buffer_side(b: &MetalBuffer) -> BufferSide { BufferSide { size: b.store.size(), usage: b.usage } }

/// Reports an encoder copy, clear or resolve (`what`) wgpu-core's validation would refuse via
/// `Shared::report` (capturing into active error scopes or `on_uncaptured_error`, and panicking
/// by default when neither is installed). Must be called without holding `Rec`.
#[track_caller]
fn refuse(rec: &Mutex<Rec>, call: &str, what: &str, err: WriteError) {
    let shared = rec.lock().shared_arc();
    shared.report(
        wgpu::ErrorFilter::Validation,
        format!("CommandEncoder::{call}: invalid {what} ({err:?}), which wgpu reports as a validation error"),
    );
}

/// The `(slice, z)` of each side and the depth of the blits a texture-to-texture copy splits
/// into: one for two 3D textures, else one per array layer or depth slice.
fn slice_pairs(src: &TextureRaw, from: wgpu::Origin3d, dst: &TextureRaw, to: wgpu::Origin3d, size: wgpu::Extent3d)
    -> impl Iterator<Item = ((usize, u32), (usize, u32), u32)> {
    let three = |t: &TextureRaw| t.dimension == wgpu::TextureDimension::D3;
    let both = three(src) && three(dst);
    let (count, depth) = if both { (1, size.depth_or_array_layers) } else { (size.depth_or_array_layers, 1) };
    let side = |is_3d: bool, at: wgpu::Origin3d, i: u32| if is_3d { (0, at.z + i) } else { ((at.z + i) as usize, 0) };
    let (src_3d, dst_3d) = (three(src), three(dst));
    (0..count).map(move |i| (side(src_3d, from, i), side(dst_3d, to, i), depth))
}

impl CommandEncoderInterface for MetalEncoder {
    fn copy_buffer_to_buffer(&self, source: &DispatchBuffer, from: wgpu::BufferAddress, destination: &DispatchBuffer,
        to: wgpu::BufferAddress, size: Option<wgpu::BufferAddress>) {
        let (source, destination) = (buffer(source), buffer(destination));
        if !source.store.is_valid() || !destination.store.is_valid() { return }
        let size = match check_buffer_copy(metal_buffer_side(source), from, metal_buffer_side(destination), to, size, std::ptr::eq(source, destination)) {
            Ok(0) => return,
            Ok(size) => size,
            Err(err) => return refuse(self.rec(), "copy_buffer_to_buffer", "copy", err),
        };
        self.with_rec(|rec| {
            if rec.cb().is_none() { return }
            let (Some(src), Some(dst)) = (source.raw(), destination.store.gpu_write()) else { return };
            let Some(blit) = rec.blit("copy_buffer_to_buffer") else { return };
            // SAFETY: `check_buffer_copy` bounded both ranges by their buffers' sizes.
            unsafe { blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&src.raw, from as usize, &dst.raw, to as usize, size as usize) };
            rec.keep([src as _, dst as _]);
        });
    }
    fn copy_buffer_to_texture(&self, source: wgpu::TexelCopyBufferInfo<'_>, destination: wgpu::TexelCopyTextureInfo<'_>, size: wgpu::Extent3d) {
        let Some((dst, src_buf, span)) = self.prepare_texel_copy(&destination, &source, Direction::BufferToTexture, "copy_buffer_to_texture", size) else { return };
        self.with_rec(|rec| {
            if rec.cb().is_none() { return }
            let Some(src) = src_buf.raw() else { return };
            let range = copy_range(&dst, destination.mip_level, destination.origin, size);
            let full = is_full_mip(&dst, destination.mip_level, destination.origin, size);
            if !full && !lazy_prepare_subresources(rec, &dst, range, true) { return }
            let Some(blit) = rec.blit("copy_buffer_to_texture") else { return };
            buffer_to_texture(blit, &src.raw, span, TextureCopy::from_info(&dst, &destination), size);
            if full { rec.record_pending_init(&dst, range); }
            rec.drawable |= dst.drawable;
            rec.use_texture(&dst);
            rec.keep([src as _, dst as _]);
        });
    }
    fn copy_texture_to_buffer(&self, source: wgpu::TexelCopyTextureInfo<'_>, destination: wgpu::TexelCopyBufferInfo<'_>, size: wgpu::Extent3d) {
        let Some((src, dst_buf, span)) = self.prepare_texel_copy(&source, &destination, Direction::TextureToBuffer, "copy_texture_to_buffer", size) else { return };
        let Some(dst) = dst_buf.store.gpu_write() else { return };
        self.with_rec(|rec| {
            if !lazy_prepare_subresources(rec, &src, copy_range(&src, source.mip_level, source.origin, size), true) { return }
            let Some(blit) = rec.blit("copy_texture_to_buffer") else { return };
            texture_to_buffer(blit, TextureCopy::from_info(&src, &source), &dst.raw, span, size);
            rec.use_texture(&src);
            rec.keep([src as _, dst as _]);
        });
    }
    fn copy_texture_to_texture(&self, source: wgpu::TexelCopyTextureInfo<'_>, destination: wgpu::TexelCopyTextureInfo<'_>, size: wgpu::Extent3d) {
        let (src, dst) = (texture(&source), texture(&destination));
        let (Some(src_raw), Some(dst_raw)) = (src.raw.as_ref(), dst.raw.as_ref()) else { return };
        match check_texture_copy(place(&source, &src), place(&destination, &dst), Arc::ptr_eq(&src, &dst), size) {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => return refuse(self.rec(), "copy_texture_to_texture", "copy", err),
        }
        self.with_rec(|rec| {
            if !lazy_prepare_subresources(rec, &src, copy_range(&src, source.mip_level, source.origin, size), true) { return }
            let dst_range = copy_range(&dst, destination.mip_level, destination.origin, size);
            let full = is_full_mip(&dst, destination.mip_level, destination.origin, size);
            if !full && !lazy_prepare_subresources(rec, &dst, dst_range, true) { return }
            let Some(blit) = rec.blit("copy_texture_to_texture") else { return };
            for ((from_slice, from_z), (to_slice, to_z), depth) in slice_pairs(&src, source.origin, &dst, destination.origin, size) {
                // SAFETY: `check_texture_copy` bounded the region by both textures.
                unsafe {
                    blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        src_raw, from_slice, source.mip_level as usize, origin(source.origin, from_z), extent(size.width, size.height, depth),
                        dst_raw, to_slice, destination.mip_level as usize, origin(destination.origin, to_z))
                }
            }
            if full { rec.record_pending_init(&dst, dst_range); }
            rec.drawable |= dst.drawable;
            rec.use_texture(&src);
            rec.use_texture(&dst);
            rec.keep([src.clone() as _, dst.clone() as _]);
        });
    }
    fn begin_compute_pass(&self, desc: &wgpu::ComputePassDescriptor<'_>) -> DispatchComputePass {
        DispatchComputePass::custom(MetalComputePass::begin(self.rec().clone(), desc))
    }
    fn begin_render_pass(&self, desc: &wgpu::RenderPassDescriptor<'_>) -> DispatchRenderPass {
        DispatchRenderPass::custom(MetalPass::begin(self.rec().clone(), desc))
    }
    fn finish(&mut self) -> DispatchCommandBuffer {
        DispatchCommandBuffer::custom(self.finish_direct())
    }
    fn clear_texture(&self, target: &DispatchTexture, range: &wgpu::ImageSubresourceRange) {
        super::clear::encode_clear_texture(self, target, range);
    }
    fn clear_buffer(&self, target: &DispatchBuffer, offset: wgpu::BufferAddress, size: Option<wgpu::BufferAddress>) {
        let target = buffer(target);
        if !target.store.is_valid() { return }
        let size = match check_clear_buffer(metal_buffer_side(target), offset, size) {
            Ok(size) => size,
            Err(err) => return refuse(self.rec(), "clear_buffer", "clear", err),
        };
        let Some(raw) = target.store.gpu_write() else { return };
        if size == 0 { return }
        self.with_rec(|rec| {
            let Some(blit) = rec.blit("clear_buffer") else { return };
            blit.fillBuffer_range_value(&raw.raw, NSRange::new(offset as usize, size as usize), 0);
            rec.keep([raw as _]);
        });
    }
    fn insert_debug_marker(&self, _: &str) {}
    fn push_debug_group(&self, _: &str) {}
    fn pop_debug_group(&self) {}
    fn write_timestamp(&self, set: &DispatchQuerySet, query_index: u32) {
        super::query::encode_write_timestamp(self, set, query_index);
    }
    fn resolve_query_set(&self, set: &DispatchQuerySet, first: u32, count: u32, destination: &DispatchBuffer, offset: wgpu::BufferAddress) {
        let Some(set) = set.as_custom::<QuerySet>() else { return };
        let destination = buffer(destination);
        if !set.raw.is_valid() || !destination.store.is_valid() { return }
        if let Err(err) = check_resolve_query_set(set.count, first, count, metal_buffer_side(destination), offset) {
            return refuse(self.rec(), "resolve_query_set", "resolve", err);
        }
        if count == 0 { return }
        let set = set.raw.clone();
        let Some(dst) = destination.store.gpu_write() else { return };
        self.with_rec(|rec| {
            let Some(blit) = rec.blit("resolve_query_set") else { return };
            super::query::resolve_on_blit(blit, &set, first, count, &dst.raw, offset);
            rec.keep([set as _, dst as _]);
        });
    }
    fn mark_acceleration_structures_built<'a>(&self, blas: &mut dyn Iterator<Item = &'a wgpu::Blas>, tlas: &mut dyn Iterator<Item = &'a wgpu::Tlas>) {
        #[cfg(feature = "metal-ray-query")]
        {
            super::ray_query::mark_built(self, blas, tlas);
        }
        #[cfg(not(feature = "metal-ray-query"))]
        {
            let _ = (blas, tlas);
            let shared = self.rec().lock().shared_arc();
            shared.report(
                wgpu::ErrorFilter::Validation,
                "mark_acceleration_structures_built: requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)".into(),
            );
        }
    }
    fn build_acceleration_structures<'a>(&self, blas: &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>, tlas: &mut dyn Iterator<Item = &'a wgpu::Tlas>) {
        #[cfg(feature = "metal-ray-query")]
        {
            super::ray_query::encode_build(self, blas, tlas);
        }
        #[cfg(not(feature = "metal-ray-query"))]
        {
            let _ = (blas, tlas);
            let shared = self.rec().lock().shared_arc();
            shared.report(
                wgpu::ErrorFilter::Validation,
                "build_acceleration_structures: requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)".into(),
            );
        }
    }
    fn transition_resources<'a>(&mut self, _: &mut dyn Iterator<Item = wgpu::wgt::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = wgpu::wgt::TextureTransition<&'a DispatchTexture>>) {}
}

impl CommandBufferInterface for MetalCommandBuffer {}
