//! The command encoder: one `MTLCommandBuffer` with unretained references, blit copies between
//! passes, and the list of what it used, which the queue keeps alive until the buffer completes.

#![allow(unsafe_code)]

use std::any::Any;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use objc2_foundation::NSRange;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::MTLResource;
use objc2_metal::{MTLBlitCommandEncoder, MTLBlitOption, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLEvent, MTLOrigin, MTLRegion, MTLResourceOptions, MTLSize, MTLTexture};
use objc2::runtime::ProtocolObject;
use parking_lot::Mutex;
use wgpu::custom::*;

use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};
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

/// What an encoder has recorded so far. Its passes share it, so a pass's resources join it.
#[derive(Debug)]
pub(super) struct Rec {
    shared: Arc<Shared>,
    open: Open,
    pub(super) keep: Keep,
    /// Whether a pass drew into a drawable, so the buffer waits for its present.
    pub(super) drawable: bool,
    /// Whether this encoder encoded an external `MTLEvent` wait (`encodeWaitForEvent`).
    pub(super) has_external_wait: bool,
    /// Events set once the buffer's work finished (`super::signal_event_on_finish`).
    signals: Vec<(Obj<dyn MTLEvent>, u64)>,
    /// Deduplicated BLAS allocations referenced indirectly by TLAS builds/passes on macOS 15+.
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

#[derive(Debug)]
pub(crate) struct MetalEncoder {
    rec: Arc<Mutex<Rec>>,
}

/// A finished encoder's buffer, until a submit takes it.
#[derive(Debug)]
pub(crate) struct MetalCommandBuffer(Mutex<Option<Recorded>>);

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
    pub(super) fn is_poisoned(&self) -> bool { matches!(self.open, Open::Poisoned) }

    /// Poisons the encoder after a `nil` command buffer or encoder, balancing `Shared::recording`
    /// and recording device loss for dispatch once the caller drops the `Rec` lock.
    pub(super) fn poison(&mut self, message: &str) {
        let prev = std::mem::replace(&mut self.open, Open::Poisoned);
        if let Some(cb) = prev.close() {
            drop(cb);
            self.shared.recording.fetch_sub(1, Ordering::AcqRel);
        }
        self.keep.clear();
        self.drawable = false;
        self.has_external_wait = false;
        self.signals.clear();
        self.rt_dependencies.clear();
        self.pending_inits.clear();
        self.pending_cpu_zeroes.clear();
        self.pending_discards.clear();
        let mut st = self.shared.state.lock();
        if self.shared.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, message.to_owned()) {
            self.dispatch_lost = true;
        }
    }

    pub(super) fn take_dispatch_lost(&mut self) -> Option<Arc<Shared>> {
        std::mem::take(&mut self.dispatch_lost).then(|| self.shared.clone())
    }

    /// The buffer, made on the first command: from then until it is submitted or dropped, the
    /// encoder counts in `Shared::recording`, so read buffer storage only after this.
    fn cb(&mut self) -> Option<&ProtocolObject<dyn MTLCommandBuffer>> {
        if let Open::Empty = self.open {
            let Some(cb) = self.shared.command_buffer() else {
                self.poison("Metal could not create a command buffer");
                return None;
            };
            self.shared.recording.fetch_add(1, Ordering::AcqRel);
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
            let Some(blit) = self.shared.blit_encoder(cb, reason) else {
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

    fn keep(&mut self, items: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>) { self.keep.extend(items); }
    fn use_texture(&mut self, tex: &TextureRaw) { if let Some(uses) = &tex.uses { self.keep.use_texture(uses); } }

    pub(super) fn add_rt_dependencies(&mut self, deps: &[Arc<super::ray_query::BlasRaw>]) {
        for dep in deps {
            if !self.rt_dependencies.iter().any(|existing| Arc::ptr_eq(existing, dep)) {
                self.rt_dependencies.push(dep.clone());
            }
        }
    }

    pub(super) fn shared(&self) -> &Shared { &self.shared }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.shared.clone() }
}

impl Drop for Rec {
    /// An encoder dropped unfinished. Metal ends a buffer's open encoders when it frees the
    /// buffer, reading their attachments, so the buffer goes before what it used.
    fn drop(&mut self) {
        if std::mem::take(&mut self.open).close().is_some() { self.shared.recording.fetch_sub(1, Ordering::AcqRel); }
        self.shared.recycle(std::mem::take(&mut self.keep));
    }
}

impl MetalEncoder {
    pub(crate) fn new(shared: Arc<Shared>, label: Option<&str>) -> Self {
        let keep = shared.keep_list();
        #[cfg(not(debug_assertions))]
        let _ = label;
        MetalEncoder {
            rec: Arc::new(Mutex::new(Rec {
                shared,
                open: Open::Empty,
                keep,
                drawable: false,
                has_external_wait: false,
                signals: Vec::new(),
                rt_dependencies: Vec::new(),
                pending_inits: Vec::new(),
                pending_cpu_zeroes: Vec::new(),
                pending_discards: Vec::new(),
                dispatch_lost: false,
                #[cfg(debug_assertions)]
                label: label.map(Box::from),
            })),
        }
    }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.rec.lock().shared_arc() }

    pub(super) fn with_rec<R>(&self, f: impl FnOnce(&mut Rec) -> R) -> R {
        let (out, dispatch) = {
            let mut rec = self.rec.lock();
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
        self.rec.lock().signals.push((retain(event), value));
    }

    #[track_caller]
    fn prepare_texel_copy<'a>(&self, tex_info: &wgpu::TexelCopyTextureInfo<'_>, buf_info: &'a wgpu::TexelCopyBufferInfo<'_>, dir: Direction, call: &str, size: wgpu::Extent3d) -> Option<(Arc<TextureRaw>, &'a MetalBuffer, Span)> {
        let tex = texture(tex_info);
        let buf = buf_info.buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        if !tex.is_valid() || !buf.store.is_valid() { return None }
        match check_texel_copy(place(tex_info, &tex), dir, buffer_side(buf_info), buf_info.layout, size) {
            Ok(Some(span)) => Some((tex, buf, span)),
            Ok(None) => None,
            Err(err) => { refuse(&self.rec, call, "copy", err); None }
        }
    }
}

fn retain(event: &ProtocolObject<dyn MTLEvent>) -> Obj<dyn MTLEvent> {
    objc2::Message::retain(event)
}

impl MetalCommandBuffer {
    pub(super) fn take(&self) -> Option<Recorded> { self.0.lock().take() }
}

impl Recorded {
    /// Takes deferred shared-texture CPU-zero checks to run before `Queue::submit` commits this buffer.
    pub(super) fn take_pending_cpu_zeroes(&mut self) -> Vec<(Arc<TextureRaw>, SubresourceRange)> {
        std::mem::take(&mut self.pending_cpu_zeroes)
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

/// Walks every `(slice, z, y)` strip of one `(mip, layer)` subresource that fits in `ZEROS` bytes.
fn for_each_zero_strip_subresource(
    texture: &TextureRaw,
    mip: u32,
    layer: u32,
    mut f: impl FnMut(&ProtocolObject<dyn MTLTexture>, usize, usize, usize, usize, usize, usize, usize, usize, bool),
) {
    let (Some(raw), Some(block)) = (&texture.raw, texture_block_copy_size(texture)) else { return };
    if mip >= texture.mips || layer >= texture.layers { return }
    let (bw, bh) = texture.format.block_dimensions();
    let three = texture.dimension == wgpu::TextureDimension::D3;
    let mip_us = mip as usize;
    let (w, h) = ((raw.width() >> mip_us).max(1), (raw.height() >> mip_us).max(1));
    let row = w.div_ceil(bw as usize) * block as usize;
    let strip = (ZEROS / row).max(1) * bh as usize;
    if three {
        let depth = (raw.depth() >> mip_us).max(1);
        for z in 0..depth {
            for y in (0..h).step_by(strip) {
                f(raw, mip_us, 0, z, y, w, strip.min(h - y), row, bh as usize, true);
            }
        }
    } else {
        let slice = layer as usize;
        for y in (0..h).step_by(strip) {
            f(raw, mip_us, slice, 0, y, w, strip.min(h - y), row, bh as usize, false);
        }
    }
}

/// Zeroes every mip and layer of a new texture, which wgpu promises reads as zero until written.
pub(super) fn zero_texture(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, zeros: &Zeros, texture: &TextureRaw) {
    if texture.sample_count > 1 { return }
    for mip in 0..texture.mips {
        for layer in 0..texture.layers {
            for_each_zero_strip_subresource(texture, mip, layer, |raw, mip, slice, z, y, w, rows, row, _, _| {
                // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        &zeros.0, 0, row, 0, MTLSize { width: w, height: rows, depth: 1 }, raw, slice, mip, MTLOrigin { x: 0, y, z })
                }
            });
        }
    }
}

/// Zeroes one `(mip, layer)` subresource of an `MTLStorageMode::Shared` texture on the CPU via
/// `replaceRegion`, never opening a blit command encoder (#3806, #6101).
pub(super) fn zero_shared_subresource(shared: &Shared, texture: &TextureRaw, sub: Subresource) {
    static ZERO_BYTES: [u8; ZEROS] = [0; ZEROS];
    if texture.raw.is_none() || sub.mip >= texture.mips || sub.layer >= texture.layers { return }
    shared.note_shared_texture_zero();
    texture.note_zeroed();
    let one_d = texture.dimension == wgpu::TextureDimension::D1;
    let zero_ptr = NonNull::new(ZERO_BYTES.as_slice().as_ptr().cast_mut())
        .expect("static slice pointer is non-null")
        .cast::<core::ffi::c_void>();
    for_each_zero_strip_subresource(texture, sub.mip, sub.layer, |raw, mip, slice, z, y, w, rows, row, bh, three| {
        let region = MTLRegion { origin: MTLOrigin { x: 0, y, z }, size: MTLSize { width: w, height: rows, depth: 1 } };
        let (bpr, bpi) = (if one_d { 0 } else { row }, if three { row * rows.div_ceil(bh) } else { 0 });
        // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes; `zero_ptr` carries
        // shared read provenance over the entire `ZERO_BYTES` slice.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip, slice, zero_ptr, bpr, bpi); }
    });
}

/// Writes a tightly packed `width × height` rectangle of an idle shared texture at `(x, y)`.
/// False, writing nothing, for a format without a block size, an empty rectangle, `data` too
/// short, or a rectangle past the texture's mip 0.
pub(super) fn replace_texture_rect(shared: &Shared, texture: &TextureRaw, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> bool {
    let Some(raw) = &texture.raw else { return false };
    let Some(block) = texture_block_copy_size(texture) else { return false };
    if width == 0 || height == 0 { return false }
    let row = width as usize * block as usize;
    let Some(need) = row.checked_mul(height as usize) else { return false };
    if data.len() < need { return false }
    if (x as usize).checked_add(width as usize).is_none_or(|end| end > raw.width())
        || (y as usize).checked_add(height as usize).is_none_or(|end| end > raw.height())
    {
        return false;
    }
    let write_rect = || {
        let region = MTLRegion {
            origin: MTLOrigin { x: x as usize, y: y as usize, z: 0 },
            size: MTLSize { width: width as usize, height: height as usize, depth: 1 },
        };
        let bpr = if texture.dimension == wgpu::TextureDimension::D1 { 0 } else { row };
        let bytes_ptr = NonNull::new(data.as_ptr().cast_mut())
            .expect("slice pointer is non-null")
            .cast::<core::ffi::c_void>();
        // SAFETY: `data` holds `width * height` tightly packed texels within mip 0, checked above,
        // and `bytes_ptr` carries shared read provenance over the entire `data` slice.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, 0, 0, bytes_ptr, bpr, 0); }
    };
    if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
        let at = wgpu::Origin3d { x, y, z: 0 };
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let range = SubresourceRange::single(0, 0);
        let event = if is_full_mip(texture, 0, at, size) { Event::WriteFull(range) } else { Event::WritePartial(range) };
        lazy.step_with(event, |effects| {
            for effect in effects {
                if let Effect::ClearSubresource(sub) = effect { zero_shared_subresource(shared, texture, sub); }
            }
            write_rect();
        });
    } else {
        write_rect();
    }
    true
}

/// Writes an arbitrary region of an idle or disjoint shared texture on the CPU
/// (`Queue::write_texture` and `write_shared_texture_disjoint`), supporting both uncompressed
/// and block-compressed (`ASTC` / `BC` / `ETC2`) formats without opening an
/// `MTLBlitCommandEncoder`.
/// `span` is what `check_write` returned for this write of `data` into `texture`.
pub(super) fn replace_texture(texture: &TextureRaw, mip: u32, at: wgpu::Origin3d, data: &[u8], span: Span, size: wgpu::Extent3d) {
    let Some(raw) = &texture.raw else { return };
    let data = &data[span.bytes()];
    let mut span = span.rebased();
    let packed_buf;
    let data = if texture.format.is_compressed() {
        let block = texture.format.block_copy_size(None).unwrap_or(1) as usize;
        let (bw, bh) = texture.format.block_dimensions();
        if size.height.div_ceil(bh) == 1 && size.depth_or_array_layers == 1 {
            let row_bytes = size.width.div_ceil(bw) as usize * block;
            span = Span::packed(data.len(), row_bytes, row_bytes);
            data
        } else if let Some((packed, row_bytes, image_bytes)) =
            crate::features::pack_block_rows(data, texture.format, size, span.row(), span.image())
        {
            span = Span::packed(packed.len(), row_bytes, image_bytes);
            packed_buf = packed;
            packed_buf.as_slice()
        } else {
            data
        }
    } else {
        data
    };
    let (copy_w, copy_h) = crate::features::clamp_copy_size_to_mip_virtual(texture.size, mip, at, size);
    let one_d = texture.dimension == wgpu::TextureDimension::D1;
    for (slice, z, depth, i) in layers(texture, at, size) {
        let region = MTLRegion { origin: origin(at, z), size: extent(copy_w, copy_h, depth) };
        let (bpr, bpi) = (if one_d { 0 } else { span.row() }, if depth > 1 { span.image() } else { 0 });
        let layer_bytes = &data[span.image() * i..];
        let bytes_ptr = NonNull::new(layer_bytes.as_ptr().cast_mut())
            .expect("slice pointer is non-null")
            .cast::<core::ffi::c_void>();
        // SAFETY: `check_write` bounded `at`, `size`, and `mip` by `texture`; `copy_w` / `copy_h`
        // clamp compressed tail blocks to Metal's virtual mip extent; `bpr` is block-aligned for
        // compressed formats; and `layer_bytes` carries shared read provenance over the slice tail.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip as usize, slice, bytes_ptr, bpr, bpi); }
    }
}

/// Whether a copy at `(at, size)` covers every texel of mip `mip` of `texture` (for every
/// target array layer in 2D/2DArray, or the full mip depth in 3D).
pub(super) fn is_full_mip(texture: &TextureRaw, mip: u32, at: wgpu::Origin3d, size: wgpu::Extent3d) -> bool {
    let w = texture.size.width.checked_shr(mip).unwrap_or(0).max(1);
    let h = texture.size.height.checked_shr(mip).unwrap_or(0).max(1);
    let d_ok = if texture.dimension == wgpu::TextureDimension::D3 {
        let d = texture.size.depth_or_array_layers.checked_shr(mip).unwrap_or(0).max(1);
        at.z == 0 && size.depth_or_array_layers >= d
    } else {
        true
    };
    at.x == 0 && at.y == 0 && size.width >= w && size.height >= h && d_ok
}

pub(super) fn copy_range(texture: &TextureRaw, mip: u32, at: wgpu::Origin3d, size: wgpu::Extent3d) -> SubresourceRange {
    if texture.dimension == wgpu::TextureDimension::D3 {
        SubresourceRange { base_mip: mip, mips: 1, base_layer: 0, layers: 1 }
    } else {
        SubresourceRange { base_mip: mip, mips: 1, base_layer: at.z, layers: size.depth_or_array_layers }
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
            Err(err) => return refuse(&self.rec, "copy_buffer_to_buffer", "copy", err),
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
            Err(err) => return refuse(&self.rec, "copy_texture_to_texture", "copy", err),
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
        DispatchComputePass::custom(MetalComputePass::begin(self.rec.clone(), desc))
    }
    fn begin_render_pass(&self, desc: &wgpu::RenderPassDescriptor<'_>) -> DispatchRenderPass {
        DispatchRenderPass::custom(MetalPass::begin(self.rec.clone(), desc))
    }
    fn finish(&mut self) -> DispatchCommandBuffer {
        let recorded = self.with_rec(|rec| {
            let signals = std::mem::take(&mut rec.signals);
            if !signals.is_empty() && rec.cb().is_none() {
                return None;
            }
            std::mem::take(&mut rec.open).close().map(|cb| {
                if !rec.rt_dependencies.is_empty() && rec.shared.use_residency_set() {
                    let mut deps = std::mem::take(&mut rec.rt_dependencies);
                    super::ray_query::attach_residency_set(&rec.shared, &cb, &mut deps, &mut rec.keep);
                } else {
                    rec.rt_dependencies.clear();
                }
                for (event, value) in signals {
                    cb.encodeSignalEvent_value(&event, value);
                    rec.keep([Arc::new(KeptEvent(event)) as _]);
                }
                Recorded {
                    cb,
                    keep: std::mem::take(&mut rec.keep),
                    drawable: rec.drawable,
                    has_external_wait: rec.has_external_wait,
                    pending_inits: std::mem::take(&mut rec.pending_inits),
                    pending_cpu_zeroes: std::mem::take(&mut rec.pending_cpu_zeroes),
                    pending_discards: std::mem::take(&mut rec.pending_discards),
                    shared: rec.shared.clone(),
                }
            })
        });
        DispatchCommandBuffer::custom(MetalCommandBuffer(Mutex::new(recorded)))
    }
    fn clear_texture(&self, target: &DispatchTexture, range: &wgpu::ImageSubresourceRange) {
        super::clear::encode_clear_texture(self, target, range);
    }
    fn clear_buffer(&self, target: &DispatchBuffer, offset: wgpu::BufferAddress, size: Option<wgpu::BufferAddress>) {
        let target = buffer(target);
        if !target.store.is_valid() { return }
        let size = match check_clear_buffer(metal_buffer_side(target), offset, size) {
            Ok(size) => size,
            Err(err) => return refuse(&self.rec, "clear_buffer", "clear", err),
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
            return refuse(&self.rec, "resolve_query_set", "resolve", err);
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
        super::ray_query::mark_built(self, blas, tlas);
    }
    fn build_acceleration_structures<'a>(&self, blas: &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>, tlas: &mut dyn Iterator<Item = &'a wgpu::Tlas>) {
        super::ray_query::encode_build(self, blas, tlas);
    }
    fn transition_resources<'a>(&mut self, _: &mut dyn Iterator<Item = wgpu::wgt::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = wgpu::wgt::TextureTransition<&'a DispatchTexture>>) {}
}

impl CommandBufferInterface for MetalCommandBuffer {}
