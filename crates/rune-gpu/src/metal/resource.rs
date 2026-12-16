//! Buffers, textures, views and samplers.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};

use objc2_foundation::NSRange;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBuffer, MTLCompareFunction, MTLDevice, MTLPixelFormat, MTLPurgeableState, MTLResource, MTLResourceOptions, MTLSamplerAddressMode,
    MTLSamplerBorderColor, MTLSamplerDescriptor, MTLSamplerMinMagFilter, MTLSamplerMipFilter, MTLSamplerState, MTLStorageMode, MTLTexture,
    MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};
use wgpu::custom::*;

use crate::lazy_init::{LazyInit, SubresourceRange};
use super::format::{compact_pixel_format, try_pixel_format, try_view_pixel_format};
use super::shader::debug_stub;
use super::store::Store;
use super::submit::TextureUses;
use super::{Obj, Owner, Shared, send_sync};

/// A buffer's storage, which its CPU pointer stays valid with.
#[derive(Debug)]
pub(crate) struct BufferRaw {
    pub(super) raw: Obj<dyn MTLBuffer>,
    contents: NonNull<u8>,
    pub(super) size: u64,
    live: Arc<AtomicIsize>,
}

pub(crate) struct MetalBuffer {
    pub(super) store: Arc<Store>,
    pub(super) shared: Arc<Shared>,
    pub(super) usage: wgpu::BufferUsages,
}

pub(crate) enum MappedRange {
    Live {
        at: NonNull<u8>,
        len: usize,
        /// The storage `at` points into, held so it outlives the mapping and so its store sees it
        /// in use: no in-place write lands in it and it is never taken as a spare while mapped.
        _raw: Arc<BufferRaw>,
    },
    /// Fallback when `get_mapped_range` is called on an invalid buffer whose Metal allocation
    /// failed (`wgpu::MapRangeError` has no public constructor for custom backends).
    Invalid(Box<[u8]>),
}

#[derive(Debug)]
pub(crate) struct TextureRaw {
    /// `None` when `newTextureWithDescriptor` returned `nil` inside an error scope.
    pub(super) raw: Option<Obj<dyn MTLTexture>>,
    /// Mip-0 extent (`depth_or_array_layers` is depth for 3D textures, else array layers).
    pub(super) size: wgpu::Extent3d,
    pub(super) format: wgpu::TextureFormat,
    /// Actual Metal pixel format backing `raw` (differs from `try_pixel_format(format)` for
    /// 4-byte extended-range `BGR10_XR` / `BGR10_XR_sRGB` drawables and compact targets).
    pub(super) mtl_format: MTLPixelFormat,
    pub(super) dimension: wgpu::TextureDimension,
    pub(super) raw_type: MTLTextureType,
    pub(super) sample_count: u32,
    pub(super) layers: u32,
    pub(super) mips: u32,
    pub(super) usage: wgpu::TextureUsages,
    pub(super) drawable: bool,
    /// Allocated with `MTLStorageMode::Shared` (lazily CPU-zeroed per subresource, never blit-zeroed).
    pub(super) shared_storage: bool,
    /// Active encoders and in-flight command buffers referencing this texture; `Some` iff
    /// allocated as `MTLStorageMode::Shared` with `COPY_DST` for CPU `replaceRegion` uploads.
    pub(super) uses: Option<Arc<TextureUses>>,
    /// Per-(mip, layer) lazy zero-init state for Private `RENDER_ATTACHMENT` and `Shared` textures.
    pub(super) lazy_init: Option<LazyInit>,
    /// Per-subresource CPU zeroing invocations on this texture (test hook).
    pub(super) zero_count: AtomicU64,
    /// What keeps a texture this backend didn't make valid (`texture_from_raw`).
    pub(super) owner: Option<Owner>,
    #[allow(dead_code, reason = "held, never read")]
    pub(super) live: Option<Live>,
}

pub(crate) struct MetalTexture {
    pub(super) raw: Arc<TextureRaw>,
    pub(super) shared: Option<Arc<Shared>>,
}
impl Drop for MetalTexture { fn drop(&mut self) { super::pool::drop_drawable_texture(&mut self.raw, &mut self.shared); } }

#[derive(Debug)]
pub(crate) struct ViewRaw {
    /// `None` when the parent texture failed to allocate or `newTextureView` returned `nil`.
    pub(super) raw: Option<Obj<dyn MTLTexture>>,
    pub(super) format: wgpu::TextureFormat,
    pub(super) mtl_format: MTLPixelFormat,
    pub(super) aspect: wgpu::TextureAspect,
    pub(super) dimension: wgpu::TextureViewDimension,
    pub(super) sample_count: u32,
    pub(super) usage: wgpu::TextureUsages,
    /// Logical `MetalDevice` identity (`Shared::device_id`), or `None` for `from_raw` / drawable.
    pub(super) device_id: Option<usize>,
    pub(super) drawable: bool,
    /// Its texture's in-flight usage counter, when the texture uses `MTLStorageMode::Shared`.
    pub(super) uses: Option<Arc<TextureUses>>,
    /// Parent texture when it uses lazy render-pass zeroing; `None` for Shared/eager textures.
    pub(super) texture: Option<Arc<TextureRaw>>,
    /// Mip and array-layer subresources exposed by this view.
    pub(super) range: SubresourceRange,
    /// Its texture's owner, which bind groups and passes that use the view keep.
    pub(super) owner: Option<Owner>,
}

pub(crate) struct MetalView {
    pub(super) raw: Arc<ViewRaw>,
    pub(super) shared: Option<Arc<Shared>>,
}
impl Drop for MetalView { fn drop(&mut self) { super::pool::drop_view(&mut self.raw, &mut self.shared); } }

#[derive(Debug)]
pub(crate) struct SamplerRaw {
    pub(super) raw: Option<Obj<dyn MTLSamplerState>>,
    pub(super) device_id: usize,
    pub(super) supports_argument_buffers: bool,
}

pub(crate) struct MetalSampler {
    pub(super) raw: Arc<SamplerRaw>,
}

/// Marks an owned Metal texture `MTLPurgeableState::Empty` before final `objc_release` once all
/// `TextureRaw`/`ViewRaw`/`GroupRaw`/retired-`Keep` owners drop and `uses` confirms zero GPU work.
struct OwnedTexturePurgeGuard { raw: Obj<dyn MTLTexture>, uses: Option<Arc<TextureUses>> }
impl Drop for OwnedTexturePurgeGuard {
    fn drop(&mut self) {
        if self.uses.as_ref().is_none_or(|u| u.active() == 0) {
            let _ = MTLResource::setPurgeableState(&*self.raw, MTLPurgeableState::Empty);
        }
    }
}

send_sync!(BufferRaw, MappedRange, TextureRaw, ViewRaw, SamplerRaw, OwnedTexturePurgeGuard);
debug_stub!(MetalBuffer, MappedRange, MetalTexture, MetalView, MetalSampler);

/// Counts one live resource of a kind, for `Device::get_internal_counters`, until dropped.
#[derive(Debug)]
pub(crate) struct Live(Arc<AtomicIsize>);

impl Live {
    pub(super) fn new(count: &Arc<AtomicIsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Live(count.clone())
    }
}

impl Drop for Live {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::Relaxed); }
}

impl Drop for BufferRaw {
    fn drop(&mut self) {
        let _ = MTLResource::setPurgeableState(&*self.raw, MTLPurgeableState::Empty);
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

impl BufferRaw {
    fn from(shared: &Shared, raw: Obj<dyn MTLBuffer>, size: u64) -> Self {
        shared.buffers.fetch_add(1, Ordering::Relaxed);
        let contents = raw.contents().cast();
        BufferRaw { raw, contents, size, live: shared.buffers.clone() }
    }

    /// A shared buffer of `size` zeroed bytes, or `None` if Metal refuses allocation.
    pub(super) fn new(shared: &Shared, size: u64, label: Option<&str>) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::BUFFER) {
            return None;
        }
        let len = usize::try_from(size.max(4)).ok()?;
        let raw = shared.device.newBufferWithLength_options(len, MTLResourceOptions::StorageModeShared)?;
        #[cfg(debug_assertions)]
        if let Some(label) = label { raw.setLabel(Some(&NSString::from_str(label))); }
        #[cfg(not(debug_assertions))]
        let _ = label;
        Some(Self::from(shared, raw, size))
    }

    /// A shared buffer holding a copy of `data` (non-empty), or `None` if Metal refuses allocation.
    pub(super) fn with_bytes(shared: &Shared, data: &[u8], label: Option<&str>) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::BUFFER_BYTES) {
            return None;
        }
        // SAFETY: `data` is valid for its length, which is nonzero.
        let raw = unsafe {
            shared.device.newBufferWithBytes_length_options(NonNull::from(data).cast(), data.len(), MTLResourceOptions::StorageModeShared)
        }?;
        #[cfg(debug_assertions)]
        if let Some(label) = label { raw.setLabel(Some(&NSString::from_str(label))); }
        #[cfg(not(debug_assertions))]
        let _ = label;
        Some(Self::from(shared, raw, data.len() as u64))
    }

    /// Whether `len` bytes at `offset` lie within the buffer, without overflowing.
    pub(super) fn fits(&self, offset: u64, len: usize) -> bool {
        offset.checked_add(len as u64).is_some_and(|end| end <= self.size)
    }

    /// Reads a native-endian `u32` at `offset` from shared storage after GPU completion.
    #[cfg(feature = "metal-ray-query")]
    pub(super) fn read_u32(&self, offset: u64) -> u32 {
        assert!(self.fits(offset, 4), "a read past the end of a buffer");
        let mut bytes = [0u8; 4];
        // SAFETY: 4 bytes at `offset` are in bounds of storage that lives as long as `raw`.
        unsafe { std::ptr::copy_nonoverlapping(self.contents.as_ptr().add(offset as usize), bytes.as_mut_ptr(), 4) };
        u32::from_ne_bytes(bytes)
    }

    /// Writes `data` at `offset` from the CPU, which the GPU must not be reading then.
    pub(super) fn write(&self, offset: u64, data: &[u8]) {
        assert!(self.fits(offset, data.len()), "a write past the end of a buffer");
        // SAFETY: in bounds, checked above, of storage that lives as long as `raw`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.contents.as_ptr().add(offset as usize), data.len()) };
    }

    /// Copies `range` of `other`, a buffer of the same size, into the same range here.
    pub(super) fn copy_from(&self, other: &BufferRaw, range: Range<u64>) {
        if range.is_empty() { return }
        assert!(range.end <= self.size && range.end <= other.size, "a copy past the end of a buffer");
        // SAFETY: in bounds of both, checked above; distinct allocations.
        unsafe {
            std::ptr::copy_nonoverlapping(other.contents.as_ptr().add(range.start as usize), self.contents.as_ptr().add(range.start as usize),
                (range.end - range.start) as usize)
        };
    }

    pub(super) fn range(self: Arc<Self>, range: Range<u64>) -> MappedRange {
        assert!(range.start <= range.end && range.end <= self.size, "a mapped range past the end of a buffer");
        // SAFETY: in bounds, checked above.
        let at = unsafe { self.contents.add(range.start as usize) };
        MappedRange::Live { at, len: (range.end - range.start) as usize, _raw: self }
    }
}

impl MetalBuffer {
    pub(crate) fn new(shared: &Arc<Shared>, size: u64, usage: wgpu::BufferUsages, label: Option<&str>) -> Self {
        if usage.is_empty() {
            let name = label.unwrap_or("buffer");
            shared.report(wgpu::ErrorFilter::Validation, format!("{name}: buffer usage must not be empty"));
            return MetalBuffer { store: Arc::new(Store::invalid(size)), shared: shared.clone(), usage };
        }
        let store = match BufferRaw::new(shared, size, label) {
            Some(raw) => Store::new(raw),
            None => {
                let name = label.unwrap_or("buffer");
                shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{name}: Metal could not allocate {size}-byte buffer"));
                Store::invalid(size)
            }
        };
        MetalBuffer { store: Arc::new(store), shared: shared.clone(), usage }
    }

    /// The storage commands recorded now read, or `None` if allocation failed.
    pub(super) fn raw(&self) -> Option<Arc<BufferRaw>> { self.store.current() }
}

impl BufferInterface for MetalBuffer {
    fn map_async(&self, _: wgpu::MapMode, _: Range<wgpu::BufferAddress>, callback: BufferMapCallback) {
        if !self.store.is_valid() {
            callback(Err(wgpu::BufferAsyncError));
            return;
        }
        self.shared.map_after_work(callback);
    }
    fn get_mapped_range(&self, range: Range<wgpu::BufferAddress>) -> Result<DispatchBufferMappedRange, wgpu::MapRangeError> {
        let Some(raw) = self.store.current() else {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                "Buffer::get_mapped_range: buffer allocation failed".to_owned(),
            );
            return Ok(DispatchBufferMappedRange::custom(MappedRange::Invalid(Box::default())));
        };
        Ok(DispatchBufferMappedRange::custom(raw.range(range)))
    }
    fn unmap(&self) {}
    fn destroy(&self) {}
}

impl BufferMappedRangeInterface for MappedRange {
    fn len(&self) -> usize {
        match self {
            Self::Live { len, .. } => *len,
            Self::Invalid(bytes) => bytes.len(),
        }
    }
    unsafe fn read_slice(&self) -> &[u8] {
        match self {
            // SAFETY: `at..at + len` was bounds-checked in `BufferRaw::range` against the
            // storage `_raw` keeps alive, and the caller guarantees no concurrent writes.
            Self::Live { at, len, .. } => unsafe { std::slice::from_raw_parts(at.as_ptr(), *len) },
            Self::Invalid(bytes) => bytes,
        }
    }
    unsafe fn write_slice(&mut self) -> wgpu::WriteOnly<'_, [u8]> {
        match self {
            // SAFETY: `at..at + len` was bounds-checked in `BufferRaw::range` against the
            // storage `_raw` keeps alive, and the caller guarantees exclusive access while mapped.
            Self::Live { at, len, .. } => unsafe { std::slice::from_raw_parts_mut(at.as_ptr(), *len) }.into(),
            Self::Invalid(bytes) => bytes.as_mut().into(),
        }
    }
}

fn texture_type(dimension: wgpu::TextureViewDimension, sample_count: u32) -> MTLTextureType {
    use wgpu::TextureViewDimension as D;
    if sample_count > 1 {
        return match dimension {
            D::D2 => MTLTextureType::Type2DMultisample,
            D::D2Array => MTLTextureType::Type2DMultisampleArray,
            other => super::unsupported!("multisampled {other:?} texture view"),
        };
    }
    match dimension {
        D::D1 => MTLTextureType::Type1D,
        D::D2 => MTLTextureType::Type2D,
        D::D2Array => MTLTextureType::Type2DArray,
        D::Cube => MTLTextureType::TypeCube,
        D::CubeArray => MTLTextureType::TypeCubeArray,
        D::D3 => MTLTextureType::Type3D,
    }
}

fn descriptor_texture_type(dimension: wgpu::TextureDimension, layers: u32, sample_count: u32) -> MTLTextureType {
    match dimension {
        wgpu::TextureDimension::D1 => MTLTextureType::Type1D,
        wgpu::TextureDimension::D2 if sample_count > 1 && layers > 1 => MTLTextureType::Type2DMultisampleArray,
        wgpu::TextureDimension::D2 if sample_count > 1 => MTLTextureType::Type2DMultisample,
        wgpu::TextureDimension::D2 if layers > 1 => MTLTextureType::Type2DArray,
        wgpu::TextureDimension::D2 => MTLTextureType::Type2D,
        wgpu::TextureDimension::D3 => MTLTextureType::Type3D,
    }
}

fn texture_extent(raw: &Obj<dyn MTLTexture>, dimension: wgpu::TextureDimension, layers: u32) -> wgpu::Extent3d {
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    wgpu::Extent3d {
        width: clamp(raw.width()),
        height: clamp(raw.height()),
        depth_or_array_layers: if dimension == wgpu::TextureDimension::D3 { clamp(raw.depth()) } else { layers },
    }
}

impl TextureRaw {
    /// A drawable's texture, which a surface hands out for one frame.
    pub(super) fn drawable(raw: Obj<dyn MTLTexture>, format: wgpu::TextureFormat, usage: wgpu::TextureUsages) -> Self {
        let size = texture_extent(&raw, wgpu::TextureDimension::D2, 1);
        let mtl_format = raw.pixelFormat();
        TextureRaw { raw: Some(raw), size, format, mtl_format, dimension: wgpu::TextureDimension::D2, raw_type: MTLTextureType::Type2D, sample_count: 1,
            layers: 1, mips: 1, usage, drawable: true, shared_storage: false, uses: None, lazy_init: None,
            zero_count: AtomicU64::new(0),
            owner: None, live: None }
    }

    pub(super) fn is_valid(&self) -> bool { self.raw.is_some() }

    pub(super) fn is_shared(&self) -> bool { self.shared_storage }

    pub(super) fn is_lazy(&self) -> bool { !self.shared_storage && self.lazy_init.is_some() }

    /// Whether a view or bind group referencing this texture needs lazy-init tracking.
    /// Non-render-attachment textures initialize monotonically, so once fully initialized they
    /// never need `ViewRaw::texture` or `GroupRaw::lazy_views` tracking.
    pub(super) fn needs_lazy_view(&self) -> bool {
        self.lazy_init.as_ref().is_some_and(|l| {
            l.has_uninit() || self.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        })
    }

    #[inline]
    pub(super) fn note_zeroed(&self) {
        self.zero_count.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn zero_count(&self) -> u64 {
        self.zero_count.load(Ordering::Relaxed)
    }

    /// Waits for committed GPU work referencing this shared texture to complete so CPU
    /// `replaceRegion` can update it in place without a `MTLBlitCommandEncoder` fallback.
    ///
    /// Returns `false` immediately when this is not a `COPY_DST` shared texture or when an
    /// unsubmitted encoder, finished command buffer, or queued upload still references it.
    /// Never runs user callbacks, since callers may hold locks a callback acquires.
    pub(super) fn wait_idle(&self, shared: &Shared) -> bool {
        let Some(uses) = &self.uses else { return false };
        shared.wait_texture_idle(uses)
    }

    pub(super) fn view_dimension(&self) -> wgpu::TextureViewDimension {
        match self.dimension {
            wgpu::TextureDimension::D1 => wgpu::TextureViewDimension::D1,
            wgpu::TextureDimension::D2 if self.layers > 1 => wgpu::TextureViewDimension::D2Array,
            wgpu::TextureDimension::D2 => wgpu::TextureViewDimension::D2,
            wgpu::TextureDimension::D3 => wgpu::TextureViewDimension::D3,
        }
    }
}

impl MetalTexture {
    pub(crate) fn new(shared: &Arc<Shared>, device_features: wgpu::Features, desc: &wgpu::TextureDescriptor<'_>) -> Self {
        if let Err(message) = crate::features::validate_compressed_texture(desc, device_features) {
            shared.report(wgpu::ErrorFilter::Validation, message);
            return Self::invalid(shared, desc);
        }
        let Some(mtl_format) = try_pixel_format(desc.format) else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                super::unsupported_message(format_args!("texture format {:?}", desc.format)),
            );
            return Self::invalid(shared, desc);
        };
        if let Some(&bad_view) = desc.view_formats.iter().find(|&&vf| try_pixel_format(vf).is_none()) {
            shared.report(
                wgpu::ErrorFilter::Validation,
                super::unsupported_message(format_args!("texture view format {bad_view:?}")),
            );
            return Self::invalid(shared, desc);
        }
        let sample_count = desc.sample_count.max(1);
        if sample_count > 1 {
            if desc.dimension != wgpu::TextureDimension::D2 {
                super::unsupported!("multisampled {:?} textures", desc.dimension);
            }
            if !shared.device.supportsTextureSampleCount(sample_count as usize) {
                super::unsupported!("sample count {sample_count}");
            }
        }
        let layers = if desc.dimension == wgpu::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, sample_count);
        let Some((mtl, is_shared)) = device_texture(shared, desc, mtl_format, layers, raw_type, sample_count) else {
            let name = desc.label.unwrap_or("texture");
            shared.report(wgpu::ErrorFilter::OutOfMemory, format!(
                "{name}: Metal could not allocate {}x{}x{} {:?} texture",
                desc.size.width, desc.size.height, desc.size.depth_or_array_layers, desc.format,
            ));
            return Self::invalid(shared, desc);
        };
        Self::owned(shared, mtl, is_shared, desc, mtl_format, layers, raw_type, sample_count)
    }

    #[allow(clippy::too_many_arguments)]
    fn owned(
        shared: &Arc<Shared>, mtl: Obj<dyn MTLTexture>, is_shared: bool, desc: &wgpu::TextureDescriptor<'_>,
        mtl_format: MTLPixelFormat, layers: u32, raw_type: MTLTextureType, sample_count: u32,
    ) -> Self {
        let size = texture_extent(&mtl, desc.dimension, layers);
        let uses = (is_shared && desc.usage.contains(wgpu::TextureUsages::COPY_DST)).then(|| Arc::new(TextureUses::new()));
        let lazy_init = (is_shared || lazy_clear_texture(desc, is_shared)).then(|| LazyInit::new(desc.mip_level_count, layers));
        let owner: Owner = Arc::new(OwnedTexturePurgeGuard { raw: mtl.clone(), uses: uses.clone() });
        let raw = TextureRaw { raw: Some(mtl), size, format: desc.format, mtl_format, dimension: desc.dimension, raw_type, sample_count, layers,
            mips: desc.mip_level_count, usage: desc.usage, drawable: false, shared_storage: is_shared, uses, lazy_init,
            zero_count: AtomicU64::new(0),
            owner: Some(owner), live: Some(Live::new(&shared.textures)) };
        MetalTexture { raw: Arc::new(raw), shared: Some(shared.clone()) }
    }

    /// Allocates a 2D single-sample 4-byte `BGR10_XR` / `BGR10_XR_sRGB` texture on `Apple3+`
    /// devices matching `desc` (`desc.format` must be `Rgba16Float`).
    pub(crate) fn new_compact(
        shared: &Arc<Shared>,
        desc: &wgpu::TextureDescriptor<'_>,
        compact: crate::CompactWideColorFormat,
    ) -> Option<Self> {
        if !shared.supports_bgr10_xr
            || desc.format != wgpu::TextureFormat::Rgba16Float
            || desc.dimension != wgpu::TextureDimension::D2
            || desc.sample_count.max(1) != 1
        {
            return None;
        }
        let mtl_format = compact_pixel_format(compact);
        let layers = desc.size.depth_or_array_layers.max(1);
        let raw_type = descriptor_texture_type(desc.dimension, layers, 1);
        let (mtl, is_shared) = device_texture(shared, desc, mtl_format, layers, raw_type, 1)?;
        Some(Self::owned(shared, mtl, is_shared, desc, mtl_format, layers, raw_type, 1))
    }

    /// An invalid texture placeholder when Metal refused allocation (or zero-fill buffer creation).
    pub(super) fn invalid(shared: &Arc<Shared>, desc: &wgpu::TextureDescriptor<'_>) -> Self {
        let sample_count = desc.sample_count.max(1);
        let layers = if desc.dimension == wgpu::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, sample_count);
        let mtl_format = try_pixel_format(desc.format).unwrap_or(MTLPixelFormat::Invalid);
        let raw = TextureRaw {
            raw: None, size: desc.size, format: desc.format, mtl_format, dimension: desc.dimension, raw_type, sample_count, layers,
            mips: desc.mip_level_count, usage: desc.usage, drawable: false, shared_storage: false, uses: None, lazy_init: None,
            zero_count: AtomicU64::new(0),
            owner: None, live: None,
        };
        MetalTexture { raw: Arc::new(raw), shared: Some(shared.clone()) }
    }

    /// Over `raw`, a texture made elsewhere that matches `desc`, kept valid by `owner`.
    pub(crate) fn from_raw(raw: Obj<dyn MTLTexture>, desc: &wgpu::TextureDescriptor<'_>, owner: Owner) -> Self {
        let sample_count = desc.sample_count.max(1);
        let layers = if desc.dimension == wgpu::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, sample_count);
        let stored_layers = desc.size.depth_or_array_layers.max(1);
        let size = texture_extent(&raw, desc.dimension, stored_layers);
        let mtl_format = raw.pixelFormat();
        // At least one of each, as Metal's textures have: views count down from these.
        let raw = TextureRaw { raw: Some(raw), size, format: desc.format, mtl_format, dimension: desc.dimension, raw_type, sample_count,
            layers: stored_layers, mips: desc.mip_level_count.max(1), usage: desc.usage, drawable: false, shared_storage: false,
            uses: None, lazy_init: None,
            zero_count: AtomicU64::new(0),
            owner: Some(owner), live: None };
        MetalTexture { raw: Arc::new(raw), shared: None }
    }

    /// Allocates an uninitialized `MTLStorageMode::Shared` texture with arbitrary `desc.usage`
    /// (including `COPY_SRC`) to test `copy_texture_to_buffer` lazy CPU zeroing directly.
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn new_shared_for_test(shared: &Arc<Shared>, desc: &wgpu::TextureDescriptor<'_>) -> wgpu::Texture {
        let mtl_format = try_pixel_format(desc.format).expect("supported test texture format");
        let layers = if desc.dimension == wgpu::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, 1);
        let d = MTLTextureDescriptor::new();
        d.setTextureType(raw_type);
        d.setPixelFormat(mtl_format);
        // SAFETY: tests pass nonzero sizes within device limits.
        unsafe {
            d.setWidth(desc.size.width.max(1) as usize);
            d.setHeight(desc.size.height.max(1) as usize);
            d.setDepth(if raw_type == MTLTextureType::Type3D { desc.size.depth_or_array_layers.max(1) as usize } else { 1 });
            d.setArrayLength(layers.max(1) as usize);
            d.setMipmapLevelCount(desc.mip_level_count.max(1) as usize);
        }
        let mut usage = MTLTextureUsage::Unknown;
        if desc.usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) { usage |= MTLTextureUsage::ShaderRead; }
        if desc.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) { usage |= MTLTextureUsage::RenderTarget; }
        d.setUsage(usage);
        d.setStorageMode(MTLStorageMode::Shared);
        let mtl = shared.device.newTextureWithDescriptor(&d).expect("shared test texture");
        let size = texture_extent(&mtl, desc.dimension, layers);
        let uses = desc.usage.contains(wgpu::TextureUsages::COPY_DST).then(|| Arc::new(TextureUses::new()));
        let owner: Owner = Arc::new(OwnedTexturePurgeGuard { raw: mtl.clone(), uses: uses.clone() });
        let raw = TextureRaw {
            raw: Some(mtl), size, format: desc.format, mtl_format, dimension: desc.dimension, raw_type, sample_count: 1, layers,
            mips: desc.mip_level_count, usage: desc.usage, drawable: false, shared_storage: true, uses,
            lazy_init: Some(LazyInit::new(desc.mip_level_count, layers)), zero_count: AtomicU64::new(0),
            owner: Some(owner), live: Some(Live::new(&shared.textures)),
        };
        wgpu::Texture::from_custom(MetalTexture { raw: Arc::new(raw), shared: Some(shared.clone()) }, desc)
    }
}

/// Single-aspect 2D `Private` textures with `RENDER_ATTACHMENT` (single-sample or multisampled,
/// color, depth-only, or stencil-only) skip eager `zero_texture` blits and clear lazily via
/// render-pass load actions or clear-only passes. Combined depth-stencil formats clear eagerly
/// via a clear-only render pass so depth and stencil can have independent store ops.
fn lazy_clear_texture(desc: &wgpu::TextureDescriptor<'_>, is_shared: bool) -> bool {
    !is_shared
        && desc.dimension == wgpu::TextureDimension::D2
        && !desc.format.is_combined_depth_stencil_format()
        && desc.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
}

fn device_texture(
    shared: &Shared,
    desc: &wgpu::TextureDescriptor<'_>,
    mtl_format: MTLPixelFormat,
    layers: u32,
    kind: MTLTextureType,
    sample_count: u32,
) -> Option<(Obj<dyn MTLTexture>, bool)> {
    use wgpu::TextureUsages as U;
    #[cfg(test)]
    if shared.take_fault(super::device::fault::TEXTURE) {
        return None;
    }
    let d = MTLTextureDescriptor::new();
    d.setTextureType(kind);
    d.setPixelFormat(mtl_format);
    // SAFETY: nonzero sizes and validated sample count, within the device's limits.
    unsafe {
        d.setWidth(usize::try_from(desc.size.width.max(1)).ok()?);
        d.setHeight(usize::try_from(desc.size.height.max(1)).ok()?);
        d.setDepth(if kind == MTLTextureType::Type3D { usize::try_from(desc.size.depth_or_array_layers.max(1)).ok()? } else { 1 });
        d.setArrayLength(usize::try_from(layers.max(1)).ok()?);
        d.setMipmapLevelCount(usize::try_from(desc.mip_level_count.max(1)).ok()?);
        if sample_count > 1 {
            d.setSampleCount(usize::try_from(sample_count).ok()?);
        }
    }
    let mut usage = MTLTextureUsage::Unknown;
    if desc.usage.intersects(U::TEXTURE_BINDING | U::STORAGE_BINDING) { usage |= MTLTextureUsage::ShaderRead; }
    if desc.usage.contains(U::STORAGE_BINDING) { usage |= MTLTextureUsage::ShaderWrite; }
    if desc.usage.contains(U::RENDER_ATTACHMENT) || desc.format.is_depth_stencil_format() { usage |= MTLTextureUsage::RenderTarget; }
    if desc.view_formats.iter().any(|f| *f != desc.format) || desc.format.is_combined_depth_stencil_format() {
        usage |= MTLTextureUsage::PixelFormatView;
    }
    d.setUsage(usage);
    let is_shared = crate::shared_texture::use_shared_texture(shared.shared_textures(), desc);
    d.setStorageMode(if is_shared { MTLStorageMode::Shared } else { MTLStorageMode::Private });
    let raw = shared.device.newTextureWithDescriptor(&d)?;
    #[cfg(debug_assertions)]
    if let Some(label) = desc.label { raw.setLabel(Some(&NSString::from_str(label))); }
    Some((raw, is_shared))
}

impl TextureInterface for MetalTexture {
    fn create_view(&self, desc: &wgpu::TextureViewDescriptor<'_>) -> DispatchTextureView {
        let t = &self.raw;
        let format = desc.format.unwrap_or(t.format);
        let dimension = desc.dimension.unwrap_or_else(|| t.view_dimension());
        let mips = desc.mip_level_count.unwrap_or_else(|| t.mips.saturating_sub(desc.base_mip_level)).max(1);
        let layers = desc.array_layer_count.unwrap_or_else(|| t.layers.saturating_sub(desc.base_array_layer)).max(1);
        let mut view_mtl_format = t.mtl_format;
        let raw = match &t.raw {
            None => None,
            Some(tex) => {
                let base_format = Some(t.mtl_format);
                let view_format = if !t.format.is_combined_depth_stencil_format()
                    && (desc.format.is_none() || desc.format == Some(t.format))
                {
                    Some(t.mtl_format)
                } else {
                    try_view_pixel_format(t.format, desc.format, desc.aspect)
                };
                let (Some(base_format), Some(raw_format)) = (base_format, view_format) else {
                    if let Some(shared) = &self.shared {
                        let name = desc.label.unwrap_or("texture view");
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            format!(
                                "{name}: {}",
                                super::unsupported_message(format_args!("texture view format {format:?} (aspect {:?})", desc.aspect)),
                            ),
                        );
                    }
                    let texture = t.needs_lazy_view().then(|| self.raw.clone());
                    let range = SubresourceRange { base_mip: desc.base_mip_level, mips, base_layer: desc.base_array_layer, layers };
                    let device_id = (!t.drawable).then(|| self.shared.as_deref().map(Shared::device_id)).flatten();
                    return DispatchTextureView::custom(MetalView { raw: super::pool::make_view_raw(self.shared.as_deref(), ViewRaw {
                        raw: None, format, mtl_format: t.mtl_format, aspect: desc.aspect, dimension, sample_count: t.sample_count, usage: t.usage, device_id,
                        drawable: t.drawable, uses: t.uses.clone(), texture, range, owner: t.owner.clone(),
                    }), shared: self.shared.clone() });
                };
                view_mtl_format = raw_format;
                let raw_type = texture_type(dimension, t.sample_count);
                let whole = raw_format == base_format && raw_type == t.raw_type && desc.base_mip_level == 0 && mips == t.mips
                    && desc.base_array_layer == 0 && layers == t.layers;
                if whole {
                    Some(tex.clone())
                } else {
                    let in_bounds = desc.base_mip_level.checked_add(mips).is_some_and(|e| e <= t.mips)
                        && desc.base_array_layer.checked_add(layers).is_some_and(|e| e <= t.layers);
                    if !in_bounds {
                        if let Some(shared) = &self.shared {
                            let name = desc.label.unwrap_or("texture view");
                            shared.report(wgpu::ErrorFilter::Validation, format!("{name}: texture view range out of bounds"));
                        }
                        None
                    } else {
                        #[cfg(test)]
                        let injected = self.shared.as_ref().is_some_and(|s| s.take_fault(super::device::fault::TEXTURE_VIEW));
                        #[cfg(not(test))]
                        let injected = false;
                        let levels = NSRange::new(desc.base_mip_level as usize, mips as usize);
                        let slices = NSRange::new(desc.base_array_layer as usize, layers as usize);
                        // SAFETY: `in_bounds` verified the mip and slice ranges lie within `tex`.
                        let view = (!injected)
                            .then(|| unsafe { tex.newTextureViewWithPixelFormat_textureType_levels_slices(raw_format, raw_type, levels, slices) })
                            .flatten();
                        match view {
                            Some(view) => {
                                #[cfg(debug_assertions)]
                                if let Some(label) = desc.label {
                                    view.setLabel(Some(&NSString::from_str(label)));
                                } else if let Some(label) = tex.label() {
                                    view.setLabel(Some(&label));
                                }
                                Some(view)
                            }
                            None => {
                                if let Some(shared) = &self.shared {
                                    let name = desc.label.unwrap_or("texture view");
                                    let undeclared = raw_format != base_format
                                        && !tex.usage().contains(MTLTextureUsage::PixelFormatView);
                                    let filter = if undeclared { wgpu::ErrorFilter::Validation } else { wgpu::ErrorFilter::OutOfMemory };
                                    shared.report(filter, format!("{name}: Metal could not create {format:?} texture view"));
                                }
                                None
                            }
                        }
                    }
                }
            }
        };
        let texture = t.needs_lazy_view().then(|| self.raw.clone());
        let range = SubresourceRange { base_mip: desc.base_mip_level, mips, base_layer: desc.base_array_layer, layers };
        let device_id = (!t.drawable).then(|| self.shared.as_deref().map(Shared::device_id)).flatten();
        DispatchTextureView::custom(MetalView { raw: super::pool::make_view_raw(self.shared.as_deref(), ViewRaw {
            raw, format, mtl_format: view_mtl_format, aspect: desc.aspect, dimension, sample_count: t.sample_count, usage: t.usage, device_id,
            drawable: t.drawable, uses: t.uses.clone(), texture, range, owner: t.owner.clone(),
        }), shared: self.shared.clone() })
    }
    fn destroy(&self) {}
}

impl TextureViewInterface for MetalView {}

fn address(mode: wgpu::AddressMode) -> MTLSamplerAddressMode {
    match mode {
        wgpu::AddressMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        wgpu::AddressMode::Repeat => MTLSamplerAddressMode::Repeat,
        wgpu::AddressMode::MirrorRepeat => MTLSamplerAddressMode::MirrorRepeat,
        wgpu::AddressMode::ClampToBorder => MTLSamplerAddressMode::ClampToBorderColor,
    }
}

fn min_mag(mode: wgpu::FilterMode) -> MTLSamplerMinMagFilter {
    match mode {
        wgpu::FilterMode::Nearest => MTLSamplerMinMagFilter::Nearest,
        wgpu::FilterMode::Linear => MTLSamplerMinMagFilter::Linear,
    }
}

pub(super) fn compare(function: wgpu::CompareFunction) -> MTLCompareFunction {
    use wgpu::CompareFunction as C;
    match function {
        C::Never => MTLCompareFunction::Never,
        C::Less => MTLCompareFunction::Less,
        C::Equal => MTLCompareFunction::Equal,
        C::LessEqual => MTLCompareFunction::LessEqual,
        C::Greater => MTLCompareFunction::Greater,
        C::NotEqual => MTLCompareFunction::NotEqual,
        C::GreaterEqual => MTLCompareFunction::GreaterEqual,
        C::Always => MTLCompareFunction::Always,
    }
}

impl MetalSampler {
    pub(crate) fn new(shared: &Shared, desc: &wgpu::SamplerDescriptor<'_>) -> Self {
        let d = MTLSamplerDescriptor::new();
        d.setSAddressMode(address(desc.address_mode_u));
        d.setTAddressMode(address(desc.address_mode_v));
        d.setRAddressMode(address(desc.address_mode_w));
        d.setMinFilter(min_mag(desc.min_filter));
        d.setMagFilter(min_mag(desc.mag_filter));
        d.setMipFilter(match desc.mipmap_filter {
            wgpu::MipmapFilterMode::Nearest => MTLSamplerMipFilter::Nearest,
            wgpu::MipmapFilterMode::Linear => MTLSamplerMipFilter::Linear,
        });
        d.setLodMinClamp(desc.lod_min_clamp);
        d.setLodMaxClamp(desc.lod_max_clamp);
        d.setMaxAnisotropy(usize::from(desc.anisotropy_clamp.max(1)));
        if let Some(function) = desc.compare { d.setCompareFunction(compare(function)); }
        d.setBorderColor(match desc.border_color {
            Some(wgpu::SamplerBorderColor::OpaqueBlack) => MTLSamplerBorderColor::OpaqueBlack,
            Some(wgpu::SamplerBorderColor::OpaqueWhite) => MTLSamplerBorderColor::OpaqueWhite,
            _ => MTLSamplerBorderColor::TransparentBlack,
        });
        let supports_argument_buffers = shared.device_features.contains(wgpu::Features::TEXTURE_BINDING_ARRAY);
        if supports_argument_buffers {
            d.setSupportArgumentBuffers(true);
        }
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
        #[cfg(test)]
        let injected = shared.take_fault(super::device::fault::SAMPLER);
        #[cfg(not(test))]
        let injected = false;
        let raw = (!injected).then(|| shared.device.newSamplerStateWithDescriptor(&d)).flatten();
        if raw.is_none() {
            let name = desc.label.unwrap_or("sampler");
            shared.report(wgpu::ErrorFilter::OutOfMemory, format!("{name}: Metal could not create sampler state"));
        }
        MetalSampler {
            raw: Arc::new(SamplerRaw {
                raw,
                device_id: shared.device_id(),
                supports_argument_buffers,
            }),
        }
    }
}

impl SamplerInterface for MetalSampler {}
