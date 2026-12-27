//! Buffers, textures, views and samplers.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};

use rune_objc::NSRange;
#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::metal::{
    MTLBuffer, MTLCompareFunction, MTLPixelFormat, MTLPurgeableState, MTLResourceOptions,
    MTLSamplerAddressMode, MTLSamplerBorderColor, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerMipFilter, MTLSamplerState, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    MTLTextureType, MTLTextureUsage,
};

use crate::lazy_init::{LazyInit, SubresourceRange};
use super::format::{compact_pixel_format, try_pixel_format, try_view_pixel_format};
use super::shader::debug_stub;
use super::store::Store;
use super::submit::TextureUses;
use super::{Obj, Owner, Shared, send_sync};

/// A buffer's storage, which its CPU pointer stays valid with.
#[derive(Debug)]
pub(crate) struct BufferRaw {
    pub(super) raw: Obj<MTLBuffer>,
    contents: NonNull<u8>,
    pub(super) size: u64,
    live: Arc<AtomicIsize>,
}

pub(crate) struct MetalBuffer {
    pub(super) store: Arc<Store>,
    pub(super) shared: Arc<Shared>,
    pub(super) usage: crate::types::BufferUsages,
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
    /// failed (`crate::types::MapRangeError` has no public constructor for custom backends).
    Invalid(Box<[u8]>),
}

#[derive(Debug)]
pub(crate) struct TextureRaw {
    /// `None` when `newTextureWithDescriptor` returned `nil` inside an error scope.
    pub(super) raw: Option<Obj<MTLTexture>>,
    /// Mip-0 extent (`depth_or_array_layers` is depth for 3D textures, else array layers).
    pub(super) size: crate::types::Extent3d,
    pub(super) format: crate::types::TextureFormat,
    /// Actual Metal pixel format backing `raw` (differs from `try_pixel_format(format)` for
    /// 4-byte extended-range `BGR10_XR` / `BGR10_XR_sRGB` drawables and compact targets).
    pub(super) mtl_format: MTLPixelFormat,
    pub(super) view_formats: Option<Arc<[crate::types::TextureFormat]>>,
    pub(super) dimension: crate::types::TextureDimension,
    pub(super) raw_type: MTLTextureType,
    pub(super) sample_count: u32,
    pub(super) layers: u32,
    pub(super) mips: u32,
    pub(super) usage: crate::types::TextureUsages,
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
    pub(super) raw: Option<Obj<MTLTexture>>,
    /// 2D extent `(width, height)` of this view's base mip level.
    pub(super) extent: (u32, u32),
    pub(super) format: crate::types::TextureFormat,
    pub(super) mtl_format: MTLPixelFormat,
    pub(super) aspect: crate::types::TextureAspect,
    pub(super) dimension: crate::types::TextureViewDimension,
    pub(super) sample_count: u32,
    pub(super) usage: crate::types::TextureUsages,
    /// Logical `MetalDevice` identity (`Shared::device_id`), or `None` for device-less `from_raw` / drawable.
    pub(super) device_id: Option<usize>,
    pub(super) drawable: bool,
    /// Its texture's in-flight usage counter, when the texture uses `MTLStorageMode::Shared`.
    pub(super) uses: Option<Arc<TextureUses>>,
    /// Parent texture when it uses lazy render-pass zeroing; `None` for Shared/eager textures.
    pub(super) texture: Option<Arc<TextureRaw>>,
    /// Mip and array-layer subresources exposed by this view.
    pub(super) range: SubresourceRange,
    /// Extent at `range.base_mip` (`depth_or_array_layers` is mip depth for 3D views, else 1).
    pub(super) mip_extent: crate::types::Extent3d,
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
    pub(super) raw: Option<Obj<MTLSamplerState>>,
    pub(super) device_id: usize,
    pub(super) supports_argument_buffers: bool,
}

#[derive(Clone)]
pub(crate) struct MetalSampler {
    pub(super) raw: Arc<SamplerRaw>,
}

/// Marks an owned Metal texture `MTLPurgeableState::Empty` before final `objc_release` once all
/// `TextureRaw`/`ViewRaw`/`GroupRaw`/retired-`Keep` owners drop and `uses` confirms zero GPU work.
struct OwnedTexturePurgeGuard { raw: Obj<MTLTexture>, uses: Option<Arc<TextureUses>> }
impl Drop for OwnedTexturePurgeGuard {
    fn drop(&mut self) {
        if self.uses.as_ref().is_none_or(|u| u.active() == 0) {
            let _ = self.raw.set_purgeable_state(MTLPurgeableState::Empty);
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
        let _ = self.raw.set_purgeable_state(MTLPurgeableState::Empty);
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

impl BufferRaw {
    fn from(shared: &Shared, raw: Obj<MTLBuffer>, size: u64) -> Self {
        shared.buffers.fetch_add(1, Ordering::Relaxed);
        let contents = NonNull::new(raw.contents().cast()).expect("MTLBuffer.contents returned NULL");
        BufferRaw { raw, contents, size, live: shared.buffers.clone() }
    }

    /// A shared buffer of `size` zeroed bytes, or `None` if Metal refuses allocation.
    pub(super) fn new(shared: &Shared, size: u64, label: Option<&str>) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::BUFFER) {
            return None;
        }
        let len = usize::try_from(size.max(4)).ok()?;
        let raw = shared.device.new_buffer_with_length(len, MTLResourceOptions::StorageModeShared)?;
        #[cfg(debug_assertions)]
        if let Some(label) = label { raw.set_label(Some(&NSString::from_str(label))); }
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
            shared.device.new_buffer_with_bytes(data.as_ptr().cast(), data.len(), MTLResourceOptions::StorageModeShared)
        }?;
        #[cfg(debug_assertions)]
        if let Some(label) = label { raw.set_label(Some(&NSString::from_str(label))); }
        #[cfg(not(debug_assertions))]
        let _ = label;
        Some(Self::from(shared, raw, data.len() as u64))
    }

    /// Whether `len` bytes at `offset` lie within the buffer, without overflowing.
    pub(super) fn fits(&self, offset: u64, len: usize) -> bool {
        offset.checked_add(len as u64).is_some_and(|end| end <= self.size)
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
    pub(crate) fn invalid(shared: &Arc<Shared>, size: u64, usage: crate::types::BufferUsages) -> Self {
        Self { store: Arc::new(Store::invalid(size)), shared: shared.clone(), usage }
    }

    pub(crate) fn new(shared: &Arc<Shared>, size: u64, usage: crate::types::BufferUsages, label: Option<&str>) -> Self {
        use crate::types::{BufferUsages, ErrorFilter};
        let reason = if usage.is_empty() {
            Some("buffer usage must not be empty")
        } else if !BufferUsages::all().contains(usage) {
            Some("buffer usage contains unknown flags")
        } else if usage.contains(BufferUsages::MAP_READ | BufferUsages::MAP_WRITE) {
            Some("buffer usage must not combine MAP_READ and MAP_WRITE")
        } else {
            None
        };
        if let Some(reason) = reason {
            shared.report(ErrorFilter::Validation, format!("{}: {reason}", label.unwrap_or("buffer")));
            return Self::invalid(shared, size, usage);
        }
        let store = match BufferRaw::new(shared, size, label) {
            Some(raw) => Store::new(raw),
            None => {
                let name = label.unwrap_or("buffer");
                shared.report(crate::types::ErrorFilter::OutOfMemory, format!("{name}: Metal could not allocate {size}-byte buffer"));
                Store::invalid(size)
            }
        };
        MetalBuffer { store: Arc::new(store), shared: shared.clone(), usage }
    }

    /// The storage commands recorded now read, or `None` if allocation failed.
    pub(super) fn raw(&self) -> Option<Arc<BufferRaw>> { self.store.current() }
}


pub(super) fn copy_view_formats(formats: &[crate::types::TextureFormat]) -> Option<Arc<[crate::types::TextureFormat]>> {
    (!formats.is_empty()).then(|| Arc::from(formats))
}

/// Actual `(mipmap_level_count, slice_count)` of a Metal texture; `TypeCube*` reports whole cubes
/// in `arrayLength`, whereas `newTextureViewWithPixelFormat` slices index individual faces.
fn mtl_texture_bounds(raw: &Obj<MTLTexture>) -> (usize, usize) {
    let slices = match raw.texture_type() {
        MTLTextureType::TypeCube | MTLTextureType::TypeCubeArray => raw.array_length().saturating_mul(6),
        MTLTextureType::Type3D => 1,
        _ => raw.array_length(),
    };
    (raw.mipmap_level_count(), slices)
}

fn try_texture_type(dimension: crate::types::TextureViewDimension, sample_count: u32) -> Option<MTLTextureType> {
    use crate::types::TextureViewDimension as D;
    if sample_count > 1 {
        return match dimension {
            D::D2 => Some(MTLTextureType::Type2DMultisample),
            D::D2Array => Some(MTLTextureType::Type2DMultisampleArray),
            _ => None,
        };
    }
    Some(match dimension {
        D::D1 => MTLTextureType::Type1D,
        D::D2 => MTLTextureType::Type2D,
        D::D2Array => MTLTextureType::Type2DArray,
        D::Cube => MTLTextureType::TypeCube,
        D::CubeArray => MTLTextureType::TypeCubeArray,
        D::D3 => MTLTextureType::Type3D,
    })
}

fn valid_view_dimension(t: &TextureRaw, dimension: crate::types::TextureViewDimension, mips: u32, layers: u32) -> bool {
    use crate::types::{TextureDimension as TD, TextureViewDimension as VD};
    if t.sample_count > 1 {
        return t.dimension == TD::D2 && dimension == VD::D2 && layers == 1 && mips == 1;
    }
    match (t.dimension, dimension) {
        (TD::D1, VD::D1) | (TD::D3, VD::D3) | (TD::D2, VD::D2) => layers == 1,
        (TD::D2, VD::D2Array) => true,
        (TD::D2, VD::Cube) => layers == 6 && t.size.width == t.size.height,
        (TD::D2, VD::CubeArray) => layers > 0 && layers % 6 == 0 && t.size.width == t.size.height,
        _ => false,
    }
}

fn descriptor_texture_type(dimension: crate::types::TextureDimension, layers: u32, sample_count: u32) -> MTLTextureType {
    match dimension {
        crate::types::TextureDimension::D1 => MTLTextureType::Type1D,
        crate::types::TextureDimension::D2 if sample_count > 1 && layers > 1 => MTLTextureType::Type2DMultisampleArray,
        crate::types::TextureDimension::D2 if sample_count > 1 => MTLTextureType::Type2DMultisample,
        crate::types::TextureDimension::D2 if layers > 1 => MTLTextureType::Type2DArray,
        crate::types::TextureDimension::D2 => MTLTextureType::Type2D,
        crate::types::TextureDimension::D3 => MTLTextureType::Type3D,
    }
}

fn texture_extent(raw: &Obj<MTLTexture>, dimension: crate::types::TextureDimension, layers: u32) -> crate::types::Extent3d {
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    crate::types::Extent3d {
        width: clamp(raw.width()),
        height: clamp(raw.height()),
        depth_or_array_layers: if dimension == crate::types::TextureDimension::D3 { clamp(raw.depth()) } else { layers },
    }
}

impl TextureRaw {
    /// A drawable's texture, which a surface hands out for one frame.
    pub(super) fn drawable(raw: Obj<MTLTexture>, format: crate::types::TextureFormat, usage: crate::types::TextureUsages, view_formats: Option<Arc<[crate::types::TextureFormat]>>) -> Self {
        let size = texture_extent(&raw, crate::types::TextureDimension::D2, 1);
        let mtl_format = raw.pixel_format();
        TextureRaw { raw: Some(raw), size, format, mtl_format, view_formats, dimension: crate::types::TextureDimension::D2, raw_type: MTLTextureType::Type2D, sample_count: 1,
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
            l.has_uninit() || self.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT)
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

    pub(super) fn view_dimension(&self) -> crate::types::TextureViewDimension {
        match self.dimension {
            crate::types::TextureDimension::D1 => crate::types::TextureViewDimension::D1,
            crate::types::TextureDimension::D2 if self.layers > 1 => crate::types::TextureViewDimension::D2Array,
            crate::types::TextureDimension::D2 => crate::types::TextureViewDimension::D2,
            crate::types::TextureDimension::D3 => crate::types::TextureViewDimension::D3,
        }
    }
}

impl MetalTexture {
    pub(crate) fn new(shared: &Arc<Shared>, device_features: crate::types::Features, limits: &crate::types::Limits, desc: &crate::TextureDescriptor<'_>) -> Self {
        if let Err(message) = crate::features::validate_compressed_texture(desc, device_features) {
            shared.report(crate::types::ErrorFilter::Validation, message);
            return Self::invalid(shared, desc);
        }
        let Some(mtl_format) = try_pixel_format(desc.format) else {
            shared.report(
                crate::types::ErrorFilter::Validation,
                super::unsupported_message(format_args!("texture format {:?}", desc.format)),
            );
            return Self::invalid(shared, desc);
        };
        if let Some(&bad_view) = desc.view_formats.iter().find(|&&vf| try_view_pixel_format(desc.format, Some(vf), crate::types::TextureAspect::All).is_none()) {
            shared.report(
                crate::types::ErrorFilter::Validation,
                super::unsupported_message(format_args!("texture view format {bad_view:?}")),
            );
            return Self::invalid(shared, desc);
        }
        let sample_count = match super::resource_check::validate_texture_descriptor(desc, limits, |n| shared.device.supports_texture_sample_count(n)) {
            Ok(n) => n,
            Err(message) => {
                shared.report(crate::types::ErrorFilter::Validation, message);
                return Self::invalid(shared, desc);
            }
        };
        let layers = if desc.dimension == crate::types::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, sample_count);
        let Some((mtl, is_shared)) = device_texture(shared, desc, mtl_format, layers, raw_type, sample_count) else {
            let name = desc.label.unwrap_or("texture");
            shared.report(crate::types::ErrorFilter::OutOfMemory, format!(
                "{name}: Metal could not allocate {}x{}x{} {:?} texture",
                desc.size.width, desc.size.height, desc.size.depth_or_array_layers, desc.format,
            ));
            return Self::invalid(shared, desc);
        };
        Self::owned(shared, mtl, is_shared, desc, mtl_format, layers, raw_type, sample_count)
    }

    #[allow(clippy::too_many_arguments)]
    fn owned(
        shared: &Arc<Shared>, mtl: Obj<MTLTexture>, is_shared: bool, desc: &crate::TextureDescriptor<'_>,
        mtl_format: MTLPixelFormat, layers: u32, raw_type: MTLTextureType, sample_count: u32,
    ) -> Self {
        let size = texture_extent(&mtl, desc.dimension, layers);
        let uses = (is_shared && desc.usage.contains(crate::types::TextureUsages::COPY_DST)).then(|| Arc::new(TextureUses::new()));
        let lazy_init = (is_shared || lazy_clear_texture(desc, is_shared)).then(|| LazyInit::new(desc.mip_level_count, layers));
        let owner: Owner = Arc::new(OwnedTexturePurgeGuard { raw: mtl.clone(), uses: uses.clone() });
        let raw = TextureRaw { raw: Some(mtl), size, format: desc.format, mtl_format, view_formats: copy_view_formats(desc.view_formats), dimension: desc.dimension, raw_type, sample_count, layers,
            mips: desc.mip_level_count, usage: desc.usage, drawable: false, shared_storage: is_shared, uses, lazy_init,
            zero_count: AtomicU64::new(0),
            owner: Some(owner), live: Some(Live::new(&shared.textures)) };
        MetalTexture { raw: Arc::new(raw), shared: Some(shared.clone()) }
    }

    /// Allocates a 2D single-sample 4-byte `BGR10_XR` / `BGR10_XR_sRGB` texture on `Apple3+`
    /// devices matching `desc` (`desc.format` must be `Rgba16Float`).
    pub(crate) fn new_compact(
        shared: &Arc<Shared>,
        limits: &crate::types::Limits,
        desc: &crate::TextureDescriptor<'_>,
        compact: crate::CompactWideColorFormat,
    ) -> Option<Self> {
        if !shared.supports_bgr10_xr
            || desc.format != crate::types::TextureFormat::Rgba16Float
            || desc.dimension != crate::types::TextureDimension::D2
            || desc.sample_count != 1
            || super::resource_check::validate_texture_descriptor(desc, limits, |_| false).is_err()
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
    pub(super) fn invalid(shared: &Arc<Shared>, desc: &crate::TextureDescriptor<'_>) -> Self {
        let sample_count = desc.sample_count.max(1);
        let layers = if desc.dimension == crate::types::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let raw_type = descriptor_texture_type(desc.dimension, layers, sample_count);
        let mtl_format = try_pixel_format(desc.format).unwrap_or(MTLPixelFormat::Invalid);
        let raw = TextureRaw {
            raw: None, size: desc.size, format: desc.format, mtl_format, view_formats: None, dimension: desc.dimension, raw_type, sample_count, layers,
            mips: desc.mip_level_count, usage: desc.usage, drawable: false, shared_storage: false, uses: None, lazy_init: None,
            zero_count: AtomicU64::new(0),
            owner: None, live: None,
        };
        MetalTexture { raw: Arc::new(raw), shared: Some(shared.clone()) }
    }

    /// Over `raw`, a texture made elsewhere that matches `desc`, kept valid by `owner`.
    pub(crate) fn from_raw(raw: Obj<MTLTexture>, desc: &crate::TextureDescriptor<'_>, owner: Owner, shared: Option<Arc<Shared>>) -> Self {
        let sample_count = desc.sample_count.max(1);
        let (raw_mips, raw_slices) = mtl_texture_bounds(&raw);
        let max_mips = u32::try_from(raw_mips).unwrap_or(u32::MAX);
        let max_slices = u32::try_from(raw_slices).unwrap_or(u32::MAX);
        let layers = if desc.dimension == crate::types::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers.max(1).min(max_slices) };
        let mips = desc.mip_level_count.max(1).min(max_mips);
        let raw_type = raw.texture_type();
        let size = texture_extent(&raw, desc.dimension, layers);
        let mtl_format = raw.pixel_format();
        let raw = TextureRaw { raw: Some(raw), size, format: desc.format, mtl_format, view_formats: copy_view_formats(desc.view_formats),
            dimension: desc.dimension, raw_type, sample_count, layers, mips, usage: desc.usage,
            drawable: false, shared_storage: false, uses: None, lazy_init: None, zero_count: AtomicU64::new(0), owner: Some(owner), live: None };
        MetalTexture { raw: Arc::new(raw), shared }
    }

    /// Creates a Metal texture view, validating usage/bounds/format and reusing the backing
    /// `MTLTexture` when the view covers the entire texture with matching format and type.
    pub(crate) fn create_view(
        &self,
        desc: &crate::types::TextureViewDescriptor<crate::types::Label<'_>>,
    ) -> MetalView {
        use crate::types::ErrorFilter;

        let t = &self.raw;
        let format = desc.format.unwrap_or(t.format);
        let dimension = desc.dimension.unwrap_or_else(|| t.view_dimension());
        let aspect = desc.aspect;
        let usage = desc.usage.unwrap_or(t.usage);
        let device_id = (!t.drawable).then(|| self.shared.as_deref().map(Shared::device_id)).flatten();
        let mip_size = t.size.mip_level_size(desc.base_mip_level, t.dimension);
        let extent = (mip_size.width, mip_size.height);
        let make = |raw, view_mtl_format, mips, layers| {
            let texture = t.needs_lazy_view().then(|| self.raw.clone());
            let range = SubresourceRange { base_mip: desc.base_mip_level, mips, base_layer: desc.base_array_layer, layers };
            let mut mip_extent = mip_size;
            if t.dimension != crate::types::TextureDimension::D3 { mip_extent.depth_or_array_layers = 1; }
            MetalView {
                raw: super::pool::make_view_raw(self.shared.as_deref(), ViewRaw {
                    raw, extent, format, mtl_format: view_mtl_format, aspect, dimension, sample_count: t.sample_count,
                    usage, device_id, drawable: t.drawable, uses: t.uses.clone(), texture, range, mip_extent, owner: t.owner.clone(),
                }),
                shared: self.shared.clone(),
            }
        };
        let raw_mips = desc.mip_level_count.unwrap_or_else(|| t.mips.saturating_sub(desc.base_mip_level));
        let raw_layers = desc.array_layer_count.unwrap_or_else(|| match dimension {
            crate::types::TextureViewDimension::D1 | crate::types::TextureViewDimension::D2 | crate::types::TextureViewDimension::D3 => 1,
            crate::types::TextureViewDimension::Cube => 6,
            crate::types::TextureViewDimension::D2Array | crate::types::TextureViewDimension::CubeArray => t.layers.saturating_sub(desc.base_array_layer),
        });
        let (safe_mips, safe_layers) = (raw_mips.max(1), raw_layers.max(1));
        let Some(tex) = &t.raw else {
            return make(None, t.mtl_format, safe_mips, safe_layers);
        };
        let report = |filter, msg: String| {
            if let Some(shared) = &self.shared {
                shared.report(filter, format!("{}: {msg}", desc.label.unwrap_or("texture view")));
            }
        };
        if !desc.usage.is_none_or(|u| !u.is_empty() && t.usage.contains(u)) {
            report(ErrorFilter::Validation, format!("texture view usage {usage:?} must be a non-empty subset of {:?}", t.usage));
            return make(None, t.mtl_format, safe_mips, safe_layers);
        }
        if desc.mip_level_count == Some(0) || desc.array_layer_count == Some(0) {
            report(ErrorFilter::Validation, "texture view mip_level_count and array_layer_count must be nonzero".to_owned());
            return make(None, t.mtl_format, safe_mips, safe_layers);
        }
        let in_bounds = desc.base_mip_level < t.mips
            && desc.base_array_layer < t.layers
            && desc.base_mip_level.checked_add(raw_mips).is_some_and(|e| e <= t.mips)
            && desc.base_array_layer.checked_add(raw_layers).is_some_and(|e| e <= t.layers);
        if !in_bounds {
            report(ErrorFilter::Validation, format!(
                "texture view range (mips {}..+{raw_mips}, layers {}..+{raw_layers}) out of bounds for {} mips, {} layers",
                desc.base_mip_level, desc.base_array_layer, t.mips, t.layers,
            ));
            return make(None, t.mtl_format, safe_mips, safe_layers);
        }
        let (mips, layers) = (raw_mips, raw_layers);
        if !valid_view_dimension(t, dimension, mips, layers) {
            report(ErrorFilter::Validation, format!(
                "texture view dimension {dimension:?} (mips {mips}, layers {layers}) is incompatible with {:?} texture ({}x{}, sample_count {})",
                t.dimension, t.size.width, t.size.height, t.sample_count,
            ));
            return make(None, t.mtl_format, mips, layers);
        }
        let Some(raw_type) = try_texture_type(dimension, t.sample_count) else {
            report(ErrorFilter::Validation, super::unsupported_message(format_args!("multisampled {dimension:?} texture view")));
            return make(None, t.mtl_format, mips, layers);
        };
        let aspect_ok = match aspect {
            crate::types::TextureAspect::All => true,
            crate::types::TextureAspect::DepthOnly => t.format.has_depth_aspect(),
            crate::types::TextureAspect::StencilOnly => t.format.has_stencil_aspect(),
            _ => t.format.aspect_specific_format(aspect).is_some(),
        };
        if !aspect_ok {
            report(ErrorFilter::Validation, format!("texture view aspect {aspect:?} is invalid for format {:?}", t.format));
            return make(None, t.mtl_format, mips, layers);
        }
        // Preserve compact wide-color (`BGR10_XR*`) and planar (`NV12`/`P010`) backing formats.
        let view_format = if aspect == crate::types::TextureAspect::All
            && !t.format.is_combined_depth_stencil_format()
            && (desc.format.is_none() || desc.format == Some(t.format))
        {
            Some(t.mtl_format)
        } else {
            try_view_pixel_format(t.format, desc.format, aspect)
        };
        let Some(view_mtl_format) = view_format else {
            report(ErrorFilter::Validation, super::unsupported_message(format_args!("texture view format {format:?} (aspect {aspect:?})")));
            return make(None, t.mtl_format, mips, layers);
        };
        let needs_declared = aspect == crate::types::TextureAspect::All
            && !t.format.is_depth_stencil_format()
            && desc.format.is_some_and(|req| req != t.format);
        if needs_declared && !t.view_formats.as_deref().is_some_and(|vfs| vfs.contains(&format)) {
            report(ErrorFilter::Validation, format!("texture view format {format:?} was not declared in view_formats"));
            return make(None, t.mtl_format, mips, layers);
        }
        let (base_mip, mip_len) = (desc.base_mip_level as usize, mips as usize);
        let (base_slice, slice_len) = (desc.base_array_layer as usize, layers as usize);
        let (backing_mips, backing_slices) = mtl_texture_bounds(tex);
        let whole = view_mtl_format == t.mtl_format && raw_type == t.raw_type
            && base_mip == 0 && mips == t.mips && mip_len == backing_mips
            && base_slice == 0 && layers == t.layers && slice_len == backing_slices;
        let raw = if whole {
            Some(tex.clone())
        } else if view_mtl_format != t.mtl_format && !tex.usage().contains(MTLTextureUsage::PixelFormatView) {
            report(ErrorFilter::Validation, format!("cannot create {format:?} texture view without PixelFormatView usage"));
            None
        } else {
            let (raw_mips, raw_slices) = (backing_mips, backing_slices);
            if base_mip.checked_add(mip_len).is_none_or(|e| e > raw_mips)
                || base_slice.checked_add(slice_len).is_none_or(|e| e > raw_slices)
            {
                report(ErrorFilter::Validation, format!(
                    "texture view range (mips {base_mip}..+{mip_len}, layers {base_slice}..+{slice_len}) exceeds backing MTLTexture ({raw_mips} mips, {raw_slices} slices)",
                ));
                None
            } else {
                #[cfg(test)]
                let injected = self.shared.as_ref().is_some_and(|s| s.take_fault(super::device::fault::TEXTURE_VIEW));
                #[cfg(not(test))]
                let injected = false;
                let (levels, slices) = (NSRange::new(base_mip, mip_len), NSRange::new(base_slice, slice_len));
                // SAFETY: `in_bounds` and `mtl_texture_bounds(tex)` verified `levels` and `slices`
                // lie within `tex`, and `PixelFormatView` is verified whenever `view_mtl_format != t.mtl_format`.
                let view = (!injected)
                    .then(|| unsafe { tex.new_texture_view(view_mtl_format, raw_type, levels, slices) })
                    .flatten();
                match view {
                    Some(view) => {
                        #[cfg(debug_assertions)]
                        if let Some(label) = desc.label {
                            view.set_label(Some(&NSString::from_str(label)));
                        } else if let Some(label) = tex.label() {
                            view.set_label(Some(&label));
                        }
                        Some(view)
                    }
                    None => {
                        report(ErrorFilter::OutOfMemory, format!("Metal could not create {format:?} texture view"));
                        None
                    }
                }
            }
        };
        make(raw, view_mtl_format, mips, layers)
    }
}

/// Single-aspect 2D `Private` textures with `RENDER_ATTACHMENT` (single-sample or multisampled,
/// color, depth-only, or stencil-only) skip eager `zero_texture` blits and clear lazily via
/// render-pass load actions or clear-only passes. Combined depth-stencil formats clear eagerly
/// via a clear-only render pass so depth and stencil can have independent store ops.
fn lazy_clear_texture(desc: &crate::TextureDescriptor<'_>, is_shared: bool) -> bool {
    !is_shared
        && desc.dimension == crate::types::TextureDimension::D2
        && !desc.format.is_combined_depth_stencil_format()
        && desc.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT)
}

fn device_texture(
    shared: &Shared,
    desc: &crate::TextureDescriptor<'_>,
    mtl_format: MTLPixelFormat,
    layers: u32,
    kind: MTLTextureType,
    sample_count: u32,
) -> Option<(Obj<MTLTexture>, bool)> {
    use crate::types::TextureUsages as U;
    #[cfg(test)]
    if shared.take_fault(super::device::fault::TEXTURE) {
        return None;
    }
    let d = MTLTextureDescriptor::new();
    d.set_texture_type(kind);
    d.set_pixel_format(mtl_format);
    // SAFETY: nonzero sizes and validated sample count, within the device's limits.
    unsafe {
        d.set_width(usize::try_from(desc.size.width.max(1)).ok()?);
        d.set_height(usize::try_from(desc.size.height.max(1)).ok()?);
        d.set_depth(if kind == MTLTextureType::Type3D { usize::try_from(desc.size.depth_or_array_layers.max(1)).ok()? } else { 1 });
        d.set_array_length(usize::try_from(layers.max(1)).ok()?);
        d.set_mipmap_level_count(usize::try_from(desc.mip_level_count.max(1)).ok()?);
        if sample_count > 1 {
            d.set_sample_count(usize::try_from(sample_count).ok()?);
        }
    }
    let mut usage = MTLTextureUsage::Unknown;
    if desc.usage.intersects(U::TEXTURE_BINDING | U::STORAGE_BINDING) { usage |= MTLTextureUsage::ShaderRead; }
    if desc.usage.contains(U::STORAGE_BINDING) { usage |= MTLTextureUsage::ShaderWrite; }
    if desc.usage.contains(U::RENDER_ATTACHMENT) || desc.format.is_depth_stencil_format() { usage |= MTLTextureUsage::RenderTarget; }
    if desc.view_formats.iter().any(|f| *f != desc.format) || desc.format.is_combined_depth_stencil_format() {
        usage |= MTLTextureUsage::PixelFormatView;
    }
    d.set_usage(usage);
    let is_shared = crate::shared_texture::use_shared_texture(shared.shared_textures(), desc);
    d.set_storage_mode(if is_shared { MTLStorageMode::Shared } else { MTLStorageMode::Private });
    // SAFETY: `d` is populated above with validated format, texture type, dimensions,
    // mip/sample counts, usage, and storage mode for `shared.device`.
    let raw = unsafe { shared.device.new_texture_with_descriptor(&d) }?;
    #[cfg(debug_assertions)]
    if let Some(label) = desc.label { raw.set_label(Some(&NSString::from_str(label))); }
    Some((raw, is_shared))
}

fn address(mode: crate::types::AddressMode) -> MTLSamplerAddressMode {
    match mode {
        crate::types::AddressMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        crate::types::AddressMode::Repeat => MTLSamplerAddressMode::Repeat,
        crate::types::AddressMode::MirrorRepeat => MTLSamplerAddressMode::MirrorRepeat,
        crate::types::AddressMode::ClampToBorder => MTLSamplerAddressMode::ClampToBorderColor,
    }
}

fn min_mag(mode: crate::types::FilterMode) -> MTLSamplerMinMagFilter {
    match mode {
        crate::types::FilterMode::Nearest => MTLSamplerMinMagFilter::Nearest,
        crate::types::FilterMode::Linear => MTLSamplerMinMagFilter::Linear,
    }
}

pub(super) fn compare(function: crate::types::CompareFunction) -> MTLCompareFunction {
    use crate::types::CompareFunction as C;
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
    pub(crate) fn new(shared: &Shared, desc: &crate::types::SamplerDescriptor<crate::types::Label<'_>>) -> Self {
        let d = MTLSamplerDescriptor::new();
        d.set_s_address_mode(address(desc.address_mode_u));
        d.set_t_address_mode(address(desc.address_mode_v));
        d.set_r_address_mode(address(desc.address_mode_w));
        d.set_min_filter(min_mag(desc.min_filter));
        d.set_mag_filter(min_mag(desc.mag_filter));
        d.set_mip_filter(match desc.mipmap_filter {
            crate::types::MipmapFilterMode::Nearest => MTLSamplerMipFilter::Nearest,
            crate::types::MipmapFilterMode::Linear => MTLSamplerMipFilter::Linear,
        });
        d.set_lod_min_clamp(desc.lod_min_clamp);
        d.set_lod_max_clamp(desc.lod_max_clamp);
        d.set_max_anisotropy(usize::from(desc.anisotropy_clamp.max(1)));
        if let Some(function) = desc.compare { d.set_compare_function(compare(function)); }
        d.set_border_color(match desc.border_color {
            Some(crate::types::SamplerBorderColor::OpaqueBlack) => MTLSamplerBorderColor::OpaqueBlack,
            Some(crate::types::SamplerBorderColor::OpaqueWhite) => MTLSamplerBorderColor::OpaqueWhite,
            _ => MTLSamplerBorderColor::TransparentBlack,
        });
        let supports_argument_buffers = false;
        if supports_argument_buffers {
            d.set_support_argument_buffers(true);
        }
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.set_label(Some(&NSString::from_str(label))); }
        #[cfg(test)]
        let injected = shared.take_fault(super::device::fault::SAMPLER);
        #[cfg(not(test))]
        let injected = false;
        let raw = (!injected).then(|| shared.device.new_sampler_state(&d)).flatten();
        if raw.is_none() {
            let name = desc.label.unwrap_or("sampler");
            shared.report(crate::types::ErrorFilter::OutOfMemory, format!("{name}: Metal could not create sampler state"));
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
