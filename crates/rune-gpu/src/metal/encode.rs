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
use objc2_metal::{MTLBlitCommandEncoder, MTLBlitOption, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLEvent, MTLLoadAction, MTLOrigin, MTLRegion, MTLRenderPassDescriptor, MTLResourceOptions, MTLSize, MTLStoreAction, MTLTexture};
use rune_core::machine::Effects;
use objc2::runtime::ProtocolObject;
use parking_lot::Mutex;
use wgpu::custom::*;

use crate::lazy_init::{Effect, Event, SubresourceRange};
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
    /// Events set once the buffer's work finished (`super::signal_event_on_finish`).
    signals: Vec<(Obj<dyn MTLEvent>, u64)>,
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
        self.signals.clear();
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

    fn blit(&mut self) -> Option<&ProtocolObject<dyn MTLBlitCommandEncoder>> {
        if !matches!(self.open, Open::Blit(..)) {
            self.cb()?;
            let Open::Buffer(cb) = &self.open else { return None };
            let Some(blit) = self.shared.blit_encoder(cb) else {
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
                signals: Vec::new(),
                dispatch_lost: false,
                #[cfg(debug_assertions)]
                label: label.map(Box::from),
            })),
        }
    }

    fn with_rec<R>(&self, f: impl FnOnce(&mut Rec) -> R) -> R {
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
            rec.keep([Arc::new(KeptEvent(event)) as _]);
        });
    }

    /// Once all this encoder's work finished, the GPU sets `event` to `value`.
    pub(super) fn signal_on_finish(&self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        self.rec.lock().signals.push((retain(event), value));
    }
}

fn retain(event: &ProtocolObject<dyn MTLEvent>) -> Obj<dyn MTLEvent> {
    objc2::Message::retain(event)
}

impl MetalCommandBuffer {
    pub(super) fn take(&self) -> Option<Recorded> { self.0.lock().take() }
}

impl Recorded {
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
const ZEROS: usize = 256 << 10;

/// A buffer of `ZEROS` zeroed bytes, outside the live buffer count.
#[derive(Debug)]
pub(super) struct Zeros(Obj<dyn MTLBuffer>);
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

/// Zeroes every mip and layer of a new texture, which wgpu promises reads as zero until written.
pub(super) fn zero_texture(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, zeros: &Zeros, texture: &TextureRaw) {
    if texture.sample_count > 1 { return }
    let Some(raw) = &texture.raw else { return };
    let Some(block) = texture.format.block_copy_size(None) else { return };
    let (bw, bh) = texture.format.block_dimensions();
    let three = texture.dimension == wgpu::TextureDimension::D3;
    for mip in 0..texture.mips as usize {
        let (w, h) = ((raw.width() >> mip).max(1), (raw.height() >> mip).max(1));
        let row = w.div_ceil(bw as usize) * block as usize;
        let strip = (ZEROS / row).max(1) * bh as usize;
        let slices = if three { (raw.depth() >> mip).max(1) } else { texture.layers as usize };
        for s in 0..slices {
            let (slice, z) = if three { (0, s) } else { (s, 0) };
            for y in (0..h).step_by(strip) {
                // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        &zeros.0, 0, row, 0, MTLSize { width: w, height: strip.min(h - y), depth: 1 },
                        raw, slice, mip, MTLOrigin { x: 0, y, z })
                }
            }
        }
    }
}

/// Zeroes every mip and layer of a new `MTLStorageMode::Shared` texture on the CPU, avoiding a
/// `zero_texture` blit encoder.
pub(super) fn zero_shared_texture(texture: &TextureRaw) {
    static ZERO_BYTES: [u8; ZEROS] = [0; ZEROS];
    let Some(raw) = &texture.raw else { return };
    let Some(block) = texture.format.block_copy_size(None) else { return };
    let (bw, bh) = texture.format.block_dimensions();
    let three = texture.dimension == wgpu::TextureDimension::D3;
    let one_d = texture.dimension == wgpu::TextureDimension::D1;
    for mip in 0..texture.mips as usize {
        let (w, h) = ((raw.width() >> mip).max(1), (raw.height() >> mip).max(1));
        let row = w.div_ceil(bw as usize) * block as usize;
        let strip = (ZEROS / row).max(1) * bh as usize;
        let slices = if three { (raw.depth() >> mip).max(1) } else { texture.layers as usize };
        for s in 0..slices {
            let (slice, z) = if three { (0, s) } else { (s, 0) };
            for y in (0..h).step_by(strip) {
                let rows = strip.min(h - y);
                let region = MTLRegion {
                    origin: MTLOrigin { x: 0, y, z },
                    size: MTLSize { width: w, height: rows, depth: 1 },
                };
                let bpr = if one_d { 0 } else { row };
                let bpi = if three { row * rows.div_ceil(bh as usize) } else { 0 };
                // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes.
                unsafe {
                    raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                        region, mip, slice, NonNull::from(&ZERO_BYTES[0]).cast(), bpr, bpi,
                    );
                }
            }
        }
    }
}

/// Writes a tightly packed `width × height` rectangle of an idle shared texture at `(x, y)`.
/// False, writing nothing, for a format without a block size, an empty rectangle, `data` too
/// short, or a rectangle past the texture's mip 0.
pub(super) fn replace_texture_rect(texture: &TextureRaw, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> bool {
    let Some(raw) = &texture.raw else { return false };
    let Some(block) = texture.format.block_copy_size(None) else { return false };
    if width == 0 || height == 0 { return false }
    let row = width as usize * block as usize;
    let Some(need) = row.checked_mul(height as usize) else { return false };
    if data.len() < need { return false }
    if (x as usize).checked_add(width as usize).is_none_or(|end| end > raw.width())
        || (y as usize).checked_add(height as usize).is_none_or(|end| end > raw.height())
    {
        return false;
    }
    let region = MTLRegion {
        origin: MTLOrigin { x: x as usize, y: y as usize, z: 0 },
        size: MTLSize { width: width as usize, height: height as usize, depth: 1 },
    };
    let bpr = if texture.dimension == wgpu::TextureDimension::D1 { 0 } else { row };
    // SAFETY: `data` holds `width * height` tightly packed texels within mip 0, checked above.
    unsafe {
        raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
            region, 0, 0, NonNull::from(&data[0]).cast(), bpr, 0,
        );
    }
    true
}

/// Writes an arbitrary region of an idle shared texture on the CPU (`Queue::write_texture`).
/// `span` is what `check_write` returned for this write of `data` into `texture`.
pub(super) fn replace_texture(
    texture: &TextureRaw,
    mip: u32,
    at: wgpu::Origin3d,
    data: &[u8],
    span: Span,
    size: wgpu::Extent3d,
) {
    let Some(raw) = &texture.raw else { return };
    let data = &data[span.bytes()];
    let one_d = texture.dimension == wgpu::TextureDimension::D1;
    for (slice, z, depth, i) in layers(texture, at, size) {
        let offset = span.image() * i;
        let region = MTLRegion { origin: origin(at, z), size: extent(size.width, size.height, depth) };
        let bpr = if one_d { 0 } else { span.row() };
        let bpi = if depth > 1 { span.image() } else { 0 };
        // SAFETY: `check_write` bounded `at`, `size`, and `mip` by `texture`, and the bytes the
        // region reads at `span`'s strides by `data`, sliced to `span` above.
        unsafe {
            raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                region, mip as usize, slice, NonNull::from(&data[offset]).cast(), bpr, bpi,
            );
        }
    }
}

/// Whether a 2D copy at `(at, size)` covers every texel of mip `mip` of `texture`.
pub(super) fn is_full_mip(texture: &TextureRaw, mip: u32, at: wgpu::Origin3d, size: wgpu::Extent3d) -> bool {
    let w = texture.size.width.checked_shr(mip).unwrap_or(0).max(1);
    let h = texture.size.height.checked_shr(mip).unwrap_or(0).max(1);
    at.x == 0 && at.y == 0 && size.width >= w && size.height >= h
}

fn copy_range(mip: u32, at: wgpu::Origin3d, size: wgpu::Extent3d) -> SubresourceRange {
    SubresourceRange { base_mip: mip, mips: 1, base_layer: at.z, layers: size.depth_or_array_layers }
}

/// Clears one `(mip, layer)` of a Private render-attachment texture (color, depth, stencil, or
/// combined depth-stencil; single-sample or multisampled) to zero via a clear-only render pass,
/// opening no blit encoder. Returns `false` when Metal returned `nil` for the render encoder.
pub(super) fn clear_subresource(
    shared: &Shared,
    cb: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &TextureRaw,
    mip: u32,
    layer: u32,
) -> bool {
    let Some(raw) = &texture.raw else { return true };
    let d = MTLRenderPassDescriptor::new();
    if texture.format.is_depth_stencil_format() {
        if texture.format.has_depth_aspect() {
            let depth = d.depthAttachment();
            depth.setTexture(Some(raw));
            depth.setLevel(mip as usize);
            depth.setSlice(layer as usize);
            depth.setLoadAction(MTLLoadAction::Clear);
            depth.setClearDepth(0.0);
            depth.setStoreAction(MTLStoreAction::Store);
        }
        if texture.format.has_stencil_aspect() {
            let stencil = d.stencilAttachment();
            stencil.setTexture(Some(raw));
            stencil.setLevel(mip as usize);
            stencil.setSlice(layer as usize);
            stencil.setLoadAction(MTLLoadAction::Clear);
            stencil.setClearStencil(0);
            stencil.setStoreAction(MTLStoreAction::Store);
        }
    } else {
        // SAFETY: color attachment 0 always exists on a newly created render pass descriptor.
        let color = unsafe { d.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(raw));
        color.setLevel(mip as usize);
        color.setSlice(layer as usize);
        color.setLoadAction(MTLLoadAction::Clear);
        color.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 });
        color.setStoreAction(MTLStoreAction::Store);
    }
    let Some(pass) = shared.clear_encoder(cb, &d) else { return false };
    #[cfg(debug_assertions)]
    pass.setLabel(Some(&NSString::from_str("rune metal lazy clear")));
    pass.endEncoding();
    true
}

/// Executes any lazy-clear effects for `texture` directly on `rec.pass_buffer()` before a copy.
/// Returns `false` if the command buffer or clear render encoder returned `nil`.
fn clear_on_encoder(rec: &mut Rec, texture: &Arc<TextureRaw>, effects: Effects<Effect>) -> bool {
    if effects.is_empty() { return true }
    let shared = rec.shared_arc();
    let Some(cb) = rec.pass_buffer() else { return false };
    for effect in effects {
        if let Effect::ClearSubresource(sub) = effect
            && !clear_subresource(&shared, cb, texture, sub.mip, sub.layer)
        {
            rec.poison("Metal could not create a clear render encoder");
            return false;
        }
    }
    rec.keep.push(texture.clone());
    true
}

pub(super) struct TextureCopy<'a> {
    pub(super) texture: &'a TextureRaw,
    pub(super) aspect: wgpu::TextureAspect,
    pub(super) mip: u32,
    pub(super) origin: wgpu::Origin3d,
}

/// Copies `size` of `buffer` at `span`'s offset and strides into `dst`. `span` is what
/// `check_write` or `check_texel_copy` returned for this copy, rebased if the bytes moved.
pub(super) fn buffer_to_texture(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, buffer: &ProtocolObject<dyn MTLBuffer>,
    span: Span, dst: TextureCopy<'_>, size: wgpu::Extent3d) {
    let Some(dst_raw) = &dst.texture.raw else { return };
    let (row, image) = (span.row(), span.image());
    // Metal expects virtual (unrounded) mip extents for buffer-texture copies.
    let (copy_w, copy_h) = crate::features::clamp_copy_size_to_mip_virtual(dst.texture.size, dst.mip, dst.origin, size);
    let options = blit_option(dst.texture.format, dst.aspect);
    for (slice, z, depth, i) in layers(dst.texture, dst.origin, size) {
        let per_image = if depth > 1 { image } else { 0 };
        // SAFETY: the check that made `span` bounded the region by `dst` and the bytes it reads
        // at these strides by `buffer`; `(copy_w, copy_h)` clamps tail compressed blocks to the mip's virtual edge.
        unsafe {
            blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin_options(
                buffer, span.offset() + image * i, row, per_image, extent(copy_w, copy_h, depth),
                dst_raw, slice, dst.mip as usize, origin(dst.origin, z), options)
        }
    }
}

/// Copies `size` of `src` into `buffer` at `span`'s offset and strides, which
/// `check_texel_copy` returned for this copy.
fn texture_to_buffer(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, src: TextureCopy<'_>,
    buffer: &ProtocolObject<dyn MTLBuffer>, span: Span, size: wgpu::Extent3d) {
    let Some(src_raw) = &src.texture.raw else { return };
    let (row, image) = (span.row(), span.image());
    // Metal expects virtual (unrounded) mip extents for texture-buffer copies.
    let (copy_w, copy_h) = crate::features::clamp_copy_size_to_mip_virtual(src.texture.size, src.mip, src.origin, size);
    let options = blit_option(src.texture.format, src.aspect);
    for (slice, z, depth, i) in layers(src.texture, src.origin, size) {
        let per_image = if depth > 1 { image } else { 0 };
        // SAFETY: `check_texel_copy` bounded the region by `src` and the bytes it writes at
        // these strides by `buffer`; `(copy_w, copy_h)` clamps tail compressed blocks to the mip's virtual edge.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage_options(
                src_raw, slice, src.mip as usize, origin(src.origin, z), extent(copy_w, copy_h, depth),
                buffer, span.offset() + image * i, row, per_image, options)
        }
    }
}

fn texture(info: &wgpu::TexelCopyTextureInfo<'_>) -> Arc<TextureRaw> {
    info.texture.as_custom::<MetalTexture>().expect("a Metal texture").raw.clone()
}

fn buffer(buffer: &DispatchBuffer) -> &MetalBuffer { buffer.as_custom::<MetalBuffer>().expect("a Metal buffer") }

pub(super) fn place(info: &wgpu::TexelCopyTextureInfo<'_>, texture: &TextureRaw) -> Place {
    Place { target: Target::of(texture), usage: info.texture.usage(), mip: info.mip_level, aspect: info.aspect, origin: info.origin }
}

fn buffer_side(info: &wgpu::TexelCopyBufferInfo<'_>) -> BufferSide { BufferSide { size: info.buffer.size(), usage: info.buffer.usage() } }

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
        let side = |b: &MetalBuffer| BufferSide { size: b.store.size(), usage: b.usage };
        let size = match check_buffer_copy(side(source), from, side(destination), to, size, std::ptr::eq(source, destination)) {
            Ok(0) => return,
            Ok(size) => size,
            Err(err) => return refuse(&self.rec, "copy_buffer_to_buffer", "copy", err),
        };
        self.with_rec(|rec| {
            if rec.cb().is_none() { return }
            let (Some(src), Some(dst)) = (source.raw(), destination.store.gpu_write()) else { return };
            let Some(blit) = rec.blit() else { return };
            // SAFETY: `check_buffer_copy` bounded both ranges by their buffers' sizes.
            unsafe { blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&src.raw, from as usize, &dst.raw, to as usize, size as usize) };
            rec.keep([src as _, dst as _]);
        });
    }
    fn copy_buffer_to_texture(&self, source: wgpu::TexelCopyBufferInfo<'_>, destination: wgpu::TexelCopyTextureInfo<'_>, size: wgpu::Extent3d) {
        let dst = texture(&destination);
        let src_buf = source.buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        if !dst.is_valid() || !src_buf.store.is_valid() { return }
        let span = match check_texel_copy(place(&destination, &dst), Direction::BufferToTexture, buffer_side(&source), source.layout, size) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => return refuse(&self.rec, "copy_buffer_to_texture", "copy", err),
        };
        self.with_rec(|rec| {
            if rec.cb().is_none() { return }
            let Some(src) = src_buf.raw() else { return };
            if let Some(lazy) = &dst.lazy_init && lazy.has_uninit() {
                let range = copy_range(destination.mip_level, destination.origin, size);
                let event = if is_full_mip(&dst, destination.mip_level, destination.origin, size) {
                    Event::WriteFull(range)
                } else {
                    Event::WritePartial(range)
                };
                if !clear_on_encoder(rec, &dst, lazy.step(event)) { return }
            }
            let Some(blit) = rec.blit() else { return };
            buffer_to_texture(blit, &src.raw, span, TextureCopy { texture: &dst, aspect: destination.aspect, mip: destination.mip_level, origin: destination.origin }, size);
            rec.drawable |= dst.drawable;
            if let Some(uses) = &dst.uses { rec.keep.use_texture(uses); }
            rec.keep([src as _, dst as _]);
        });
    }
    fn copy_texture_to_buffer(&self, source: wgpu::TexelCopyTextureInfo<'_>, destination: wgpu::TexelCopyBufferInfo<'_>, size: wgpu::Extent3d) {
        let src = texture(&source);
        let dst_buf = destination.buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        if !src.is_valid() || !dst_buf.store.is_valid() { return }
        let span = match check_texel_copy(place(&source, &src), Direction::TextureToBuffer, buffer_side(&destination), destination.layout, size) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => return refuse(&self.rec, "copy_texture_to_buffer", "copy", err),
        };
        let Some(dst) = dst_buf.store.gpu_write() else { return };
        self.with_rec(|rec| {
            if let Some(lazy) = &src.lazy_init && lazy.has_uninit() {
                let effects = lazy.step(Event::Read(copy_range(source.mip_level, source.origin, size)));
                if !clear_on_encoder(rec, &src, effects) { return }
            }
            let Some(blit) = rec.blit() else { return };
            texture_to_buffer(blit, TextureCopy { texture: &src, aspect: source.aspect, mip: source.mip_level, origin: source.origin }, &dst.raw, span, size);
            if let Some(uses) = &src.uses { rec.keep.use_texture(uses); }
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
            if let Some(lazy) = &src.lazy_init && lazy.has_uninit() {
                let effects = lazy.step(Event::Read(copy_range(source.mip_level, source.origin, size)));
                if !clear_on_encoder(rec, &src, effects) { return }
            }
            if let Some(lazy) = &dst.lazy_init && lazy.has_uninit() {
                let range = copy_range(destination.mip_level, destination.origin, size);
                let event = if is_full_mip(&dst, destination.mip_level, destination.origin, size) {
                    Event::WriteFull(range)
                } else {
                    Event::WritePartial(range)
                };
                if !clear_on_encoder(rec, &dst, lazy.step(event)) { return }
            }
            let Some(blit) = rec.blit() else { return };
            for ((from_slice, from_z), (to_slice, to_z), depth) in slice_pairs(&src, source.origin, &dst, destination.origin, size) {
                // SAFETY: `check_texture_copy` bounded the region by both textures.
                unsafe {
                    blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        src_raw, from_slice, source.mip_level as usize, origin(source.origin, from_z), extent(size.width, size.height, depth),
                        dst_raw, to_slice, destination.mip_level as usize, origin(destination.origin, to_z))
                }
            }
            rec.drawable |= dst.drawable;
            if let Some(uses) = &src.uses { rec.keep.use_texture(uses); }
            if let Some(uses) = &dst.uses { rec.keep.use_texture(uses); }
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
                for (event, value) in signals {
                    cb.encodeSignalEvent_value(&event, value);
                    rec.keep([Arc::new(KeptEvent(event)) as _]);
                }
                Recorded { cb, keep: std::mem::take(&mut rec.keep), drawable: rec.drawable, shared: rec.shared.clone() }
            })
        });
        DispatchCommandBuffer::custom(MetalCommandBuffer(Mutex::new(recorded)))
    }
    fn clear_texture(&self, _: &DispatchTexture, _: &wgpu::ImageSubresourceRange) {
        super::unsupported_call!(self.rec.lock().shared_arc(), "CommandEncoder::clear_texture")
    }
    fn clear_buffer(&self, target: &DispatchBuffer, offset: wgpu::BufferAddress, size: Option<wgpu::BufferAddress>) {
        let target = buffer(target);
        if !target.store.is_valid() { return }
        let size = match check_clear_buffer(BufferSide { size: target.store.size(), usage: target.usage }, offset, size) {
            Ok(size) => size,
            Err(err) => return refuse(&self.rec, "clear_buffer", "clear", err),
        };
        let Some(raw) = target.store.gpu_write() else { return };
        if size == 0 { return }
        self.with_rec(|rec| {
            let Some(blit) = rec.blit() else { return };
            blit.fillBuffer_range_value(&raw.raw, NSRange::new(offset as usize, size as usize), 0);
            rec.keep([raw as _]);
        });
    }
    fn insert_debug_marker(&self, _: &str) {}
    fn push_debug_group(&self, _: &str) {}
    fn pop_debug_group(&self) {}
    fn write_timestamp(&self, _: &DispatchQuerySet, _: u32) { super::unsupported_call!(self.rec.lock().shared_arc(), "timestamps between passes") }
    fn resolve_query_set(&self, set: &DispatchQuerySet, first: u32, count: u32, destination: &DispatchBuffer, offset: wgpu::BufferAddress) {
        let set = set.as_custom::<QuerySet>().expect("a Metal query set");
        let destination = buffer(destination);
        if set.raw.0.is_none() || !destination.store.is_valid() { return }
        let side = BufferSide { size: destination.store.size(), usage: destination.usage };
        if let Err(err) = check_resolve_query_set(set.count, first, count, side, offset) {
            return refuse(&self.rec, "resolve_query_set", "resolve", err);
        }
        if count == 0 { return }
        let set = set.raw.clone();
        let Some(dst) = destination.store.gpu_write() else { return };
        self.with_rec(|rec| {
            let Some(sample_buf) = &set.0 else { return };
            let Some(blit) = rec.blit() else { return };
            // SAFETY: `check_resolve_query_set` bounded the range by the set and its bytes by the
            // destination.
            unsafe { blit.resolveCounters_inRange_destinationBuffer_destinationOffset(sample_buf, NSRange::new(first as usize, count as usize), &dst.raw, offset as usize) };
            rec.keep([set as _, dst as _]);
        });
    }
    fn mark_acceleration_structures_built<'a>(&self, _: &mut dyn Iterator<Item = &'a wgpu::Blas>, _: &mut dyn Iterator<Item = &'a wgpu::Tlas>) {
        super::unsupported_call!(self.rec.lock().shared_arc(), "ray tracing")
    }
    fn build_acceleration_structures<'a>(&self, _: &mut dyn Iterator<Item = &'a wgpu::BlasBuildEntry<'a>>, _: &mut dyn Iterator<Item = &'a wgpu::Tlas>) {
        super::unsupported_call!(self.rec.lock().shared_arc(), "ray tracing")
    }
    fn transition_resources<'a>(&mut self, _: &mut dyn Iterator<Item = wgpu::wgt::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = wgpu::wgt::TextureTransition<&'a DispatchTexture>>) {}
}

impl CommandBufferInterface for MetalCommandBuffer {}
