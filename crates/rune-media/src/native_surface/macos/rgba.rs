//! Direct packed 8-bit (`'RGBA'` and `'BGRA'`) `IOSurface` import with a bounded per-device
//! `MTLTexture` cache, and what Core Animation needs of any `IOSurface`.
//!
//! Metal and Core Animation read `'RGBA'` in place while CoreVideo rejects it
//! (`CVPixelBufferCreateWithIOSurface`: -6680).

use std::sync::OnceLock;
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_io_surface::kIOSurfaceColorSpace;
use objc2_metal::{MTLDevice, MTLTexture, MTLTextureDescriptor, MTLTextureUsage};

use super::*;

/// FourCC of 8-bit packed RGBA.
pub(super) const RGBA: u32 = u32::from_be_bytes(*b"RGBA");

/// Maximum cached `(IOSurfaceRef, MTLTexture)` wrappers per `Importer`. Small enough that retired
/// swap rings never stay pinned, large enough for a 4-5 slot preview ring.
const TEXTURE_CACHE_CAP: usize = 8;
/// Idle lifetime for cached `IOSurface` `MTLTexture` wrappers.
const TEXTURE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Maximum recently sRGB-tagged `IOSurfaceRef`s retained to skip 60 Hz `IOSurfaceCopyValue` IPC.
const TAGGED_CACHE_CAP: usize = 16;
/// Idle lifetime for entries in `TAGGED_SRGB`.
const TAGGED_CACHE_TTL: Duration = Duration::from_secs(2);

/// Cache key combining the **retained** `IOSurfaceRef` pointer (never `IOSurfaceID`, which macOS
/// reuses immediately once a surface is freed) with the Metal texture view parameters.
#[derive(Clone, Copy, PartialEq, Eq)]
struct TextureKey {
    surface: usize,
    width: u32,
    height: u32,
    format: MTLPixelFormat,
    plane: usize,
}

struct CachedTexture {
    key: TextureKey,
    // Field order matters: release `MTLTexture` before the retained `IOSurfaceRef`.
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    _surface: CFRetained<IOSurfaceRef>,
    last_used: Instant,
}

/// Bounded LRU of `MTLTexture` wrappers over retained `IOSurfaceRef`s. Never stores
/// `PixelBuffer` or `on_release`, which remain strictly per-frame in `PlaneOwner`.
#[derive(Default)]
pub(super) struct TextureCache {
    /// Ordered least-recently-used first, most-recently-used last.
    entries: Vec<CachedTexture>,
    #[cfg(test)]
    pub(super) misses: usize,
}

impl TextureCache {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn take_expired(&mut self, now: Instant, evicted: &mut Vec<CachedTexture>) {
        let mut i = 0;
        while i < self.entries.len() {
            if now.saturating_duration_since(self.entries[i].last_used) >= TEXTURE_CACHE_TTL {
                evicted.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
    }

    fn get(
        &mut self,
        key: TextureKey,
        now: Instant,
        evicted: &mut Vec<CachedTexture>,
    ) -> Option<Retained<ProtocolObject<dyn MTLTexture>>> {
        self.take_expired(now, evicted);
        let pos = self.entries.iter().position(|e| e.key == key)?;
        let mut entry = self.entries.remove(pos);
        entry.last_used = now;
        let texture = entry.texture.clone();
        self.entries.push(entry);
        Some(texture)
    }

    fn insert(
        &mut self,
        key: TextureKey,
        surface: CFRetained<IOSurfaceRef>,
        texture: Retained<ProtocolObject<dyn MTLTexture>>,
        now: Instant,
        evicted: &mut Vec<CachedTexture>,
    ) {
        self.take_expired(now, evicted);
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            evicted.push(self.entries.remove(pos));
        }
        while self.entries.len() >= TEXTURE_CACHE_CAP {
            evicted.push(self.entries.remove(0));
        }
        self.entries.push(CachedTexture {
            key,
            texture,
            _surface: surface,
            last_used: now,
        });
    }

    pub(super) fn prune(&mut self, now: Instant) {
        let mut evicted = Vec::new();
        self.take_expired(now, &mut evicted);
        if !evicted.is_empty() {
            autoreleasepool(|_| drop(evicted));
        }
    }

    pub(super) fn clear(&mut self) {
        let entries = std::mem::take(&mut self.entries);
        if !entries.is_empty() {
            autoreleasepool(|_| drop(entries));
        }
    }
}

impl Drop for TextureCache {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Validates dimensions and packed non-planar 4-byte-per-pixel layout on an `IOSurfaceRef`.
pub(super) fn validate_packed_4bpp(
    surface: &IOSurfaceRef,
    label: &str,
) -> Result<[u32; 2], String> {
    let size = [surface.width(), surface.height()];
    if size.iter().any(|v| !(1..=16384).contains(v)) {
        return Err("invalid video dimensions".into());
    }
    if surface.plane_count() != 0 {
        return Err(format!("{label} IOSurface must be non-planar"));
    }
    if surface.bytes_per_element() != 4 {
        return Err(format!("{label} IOSurface must have 4 bytes per element"));
    }
    if surface.bytes_per_row() < size[0] * 4 {
        return Err(format!(
            "{label} IOSurface bytes_per_row ({}) is smaller than width * 4 ({})",
            surface.bytes_per_row(),
            size[0] * 4
        ));
    }
    Ok(size.map(|v| v as u32))
}

struct TaggedSurface {
    surface: CFRetained<IOSurfaceRef>,
    last_used: Instant,
}

// SAFETY: `IOSurfaceRef` CF retain/release is thread-safe; only pointer identity is inspected.
unsafe impl Send for TaggedSurface {}

static TAGGED_SRGB: Mutex<Vec<TaggedSurface>> = Mutex::new(Vec::new());

struct SendCf(CFRetained<CFType>);

// SAFETY: `CGColorSpaceCopyPropertyList` returns an immutable CoreFoundation property list.
unsafe impl Send for SendCf {}
// SAFETY: as above; the cached property list is never mutated.
unsafe impl Sync for SendCf {}

fn srgb_property_list() -> &'static CFType {
    static SRGB_PLIST: OnceLock<SendCf> = OnceLock::new();
    &SRGB_PLIST
        .get_or_init(|| {
            // SAFETY: `kCGColorSpaceSRGB` is an immutable static CoreGraphics `CFString`.
            let name = unsafe { kCGColorSpaceSRGB };
            let plist = CGColorSpace::with_name(Some(name))
                .and_then(|cs| cs.property_list())
                .unwrap_or_else(|| {
                    let cf: &CFType = name.as_ref();
                    // SAFETY: `cf` is a live `'static` `CFString` constant.
                    unsafe { CFRetained::retain(NonNull::from(cf)) }
                });
            SendCf(plist)
        })
        .0
}

fn take_expired_tags(entries: &mut Vec<TaggedSurface>, now: Instant, out: &mut Vec<TaggedSurface>) {
    let mut i = 0;
    while i < entries.len() {
        if now.saturating_duration_since(entries[i].last_used) >= TAGGED_CACHE_TTL {
            out.push(entries.remove(i));
        } else {
            i += 1;
        }
    }
}

impl PixelBuffer {
    /// Retained backing `IOSurfaceRef`, for zero-copy Metal or Core Animation composition.
    pub fn io_surface(&self) -> Option<CFRetained<IOSurfaceRef>> {
        match &self.buffer {
            Buffer::IoSurface(s) => Some(s.clone()),
            Buffer::CoreVideo(cv) => CVPixelBufferGetIOSurface(Some(cv)),
        }
    }

    /// Whether its producer may still be drawing it (`ProducerFence`).
    pub(in crate::native_surface) fn is_fenced(&self) -> bool {
        self.fence.is_some()
    }

    /// Whether this buffer does not declare non-opaque / non-default alpha attachments that an
    /// opaque `CALayer` (`setOpaque: YES`) would mis-composite.
    pub(in crate::native_surface) fn is_opaque_for_layer(&self) -> bool {
        #[link(name = "CoreVideo", kind = "framework")]
        unsafe extern "C" {
            static kCVImageBufferAlphaChannelIsOpaque: &'static CFString;
            static kCVImageBufferAlphaChannelModeKey: &'static CFString;
        }
        let Buffer::CoreVideo(cv) = &self.buffer else {
            return true;
        };
        // SAFETY: `cv` is a live `CVPixelBuffer` and both keys are static CoreVideo `CFString`s.
        unsafe {
            if let Some(opaque) = cv.attachment(kCVImageBufferAlphaChannelIsOpaque, null_mut()) {
                return &*opaque == AsRef::<CFType>::as_ref(CFBoolean::new(true));
            }
            cv.attachment(kCVImageBufferAlphaChannelModeKey, null_mut())
                .is_none()
        }
    }

    /// The backing `IOSurfaceRef`, valid while this `PixelBuffer` is kept.
    #[doc(hidden)]
    pub fn io_surface_ptr(&self) -> Option<*const std::ffi::c_void> {
        self.io_surface()
            .map(|s| CFRetained::as_ptr(&s).as_ptr().cast_const().cast())
    }

    /// Whether any process still reads the backing `IOSurface`: the window server does from the
    /// commit that shows it until another frame is on screen.
    #[doc(hidden)]
    pub fn io_surface_is_in_use(&self) -> bool {
        self.io_surface().is_some_and(|s| s.is_in_use())
    }

    /// Tells Core Animation the backing `IOSurface` holds sRGB pixels, using a serialized
    /// `CGColorSpaceCopyPropertyList` value as `kIOSurfaceColorSpace` expects. Recently tagged
    /// surfaces are cached by retained `IOSurfaceRef` pointer to avoid per-frame kernel IPC.
    #[doc(hidden)]
    pub fn tag_io_surface_srgb(&self) {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceSetValue(buffer: &IOSurfaceRef, key: &CFString, value: &CFType);
            fn IOSurfaceCopyValue(buffer: &IOSurfaceRef, key: &CFString)
            -> Option<NonNull<CFType>>;
        }
        let Some(s) = self.io_surface() else {
            return;
        };
        let ptr = CFRetained::as_ptr(&s).as_ptr().addr();
        let now = rune_core::time::now();
        let mut evicted = Vec::new();
        let cached = {
            let mut tags = TAGGED_SRGB.lock().unwrap_or_else(|e| e.into_inner());
            take_expired_tags(&mut tags, now, &mut evicted);
            if let Some(pos) = tags
                .iter()
                .position(|e| CFRetained::as_ptr(&e.surface).as_ptr().addr() == ptr)
            {
                let mut entry = tags.remove(pos);
                entry.last_used = now;
                tags.push(entry);
                true
            } else {
                false
            }
        };
        drop(evicted);
        if cached {
            return;
        }
        let srgb = srgb_property_list();
        // SAFETY: `s` is a live `IOSurfaceRef`, `kIOSurfaceColorSpace` and `kCGColorSpaceSRGB` are
        // static constants, `srgb` is a live immutable property list, and the copied value is ours.
        unsafe {
            let told =
                IOSurfaceCopyValue(&s, kIOSurfaceColorSpace).map(|v| CFRetained::from_raw(v));
            let is_srgb = told
                .as_deref()
                .is_some_and(|v| v == srgb || cf_equal(v, kCGColorSpaceSRGB));
            if !is_srgb {
                IOSurfaceSetValue(&s, kIOSurfaceColorSpace, srgb);
            }
        }
        let mut evicted = Vec::new();
        {
            let mut tags = TAGGED_SRGB.lock().unwrap_or_else(|e| e.into_inner());
            take_expired_tags(&mut tags, now, &mut evicted);
            if let Some(pos) = tags
                .iter()
                .position(|e| CFRetained::as_ptr(&e.surface).as_ptr().addr() == ptr)
            {
                let mut entry = tags.remove(pos);
                entry.last_used = now;
                tags.push(entry);
            } else {
                while tags.len() >= TAGGED_CACHE_CAP {
                    evicted.push(tags.remove(0));
                }
                tags.push(TaggedSurface {
                    surface: s,
                    last_used: now,
                });
            }
        }
        drop(evicted);
    }

    /// Drops retained `IOSurfaceRef`s kept by [`Self::tag_io_surface_srgb`]'s bounded cache.
    #[doc(hidden)]
    pub fn clear_tagged_io_surfaces() {
        let entries = std::mem::take(&mut *TAGGED_SRGB.lock().unwrap_or_else(|e| e.into_inner()));
        drop(entries);
    }
}

impl Importer {
    fn cached_io_texture(
        &self,
        metal: &ProtocolObject<dyn MTLDevice>,
        surface: &IOSurfaceRef,
        [width, height]: [u32; 2],
        mtl_format: MTLPixelFormat,
        plane: usize,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, String> {
        let key = TextureKey {
            surface: NonNull::from(surface).as_ptr().addr(),
            width,
            height,
            format: mtl_format,
            plane,
        };
        let now = rune_core::time::now();
        let mut evicted = Vec::new();
        let hit = self
            .io_textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key, now, &mut evicted);
        drop(evicted);
        if let Some(texture) = hit {
            return Ok(texture);
        }
        // SAFETY: caller validated dimensions within `1..=16384` and packed 4-bpp layout.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                mtl_format,
                width as usize,
                height as usize,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let texture = metal
            .newTextureWithDescriptor_iosurface_plane(&descriptor, surface, plane)
            .ok_or("Metal couldn't read the IOSurface as a texture")?;
        // SAFETY: `surface` is a live `&IOSurfaceRef`; retaining it prevents pointer reuse while
        // `key` stays in `io_textures`.
        let retained = unsafe { CFRetained::retain(NonNull::from(surface)) };
        let mut evicted = Vec::new();
        {
            let mut cache = self.io_textures.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            {
                cache.misses += 1;
            }
            cache.insert(key, retained, texture.clone(), now, &mut evicted);
        }
        drop(evicted);
        Ok(texture)
    }

    /// Wraps `surface` in a zero-copy `wgpu::Texture`, reusing a cached `MTLTexture` per retained
    /// `IOSurfaceRef` while keeping `buffer` (and its `on_release`) strictly per-frame.
    pub(super) fn import_io_surface(
        &self,
        buffer: &PixelBuffer,
        surface: &IOSurfaceRef,
        size: [u32; 2],
        mtl_format: MTLPixelFormat,
        wgpu_format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture, String> {
        let [width, height] = size;
        let desc = pipeline::descriptor(width, height, wgpu_format);
        let make_owner = || {
            #[cfg(test)]
            self.live_planes.fetch_add(1, Ordering::SeqCst);
            PlaneOwner {
                texture: None,
                cache: None,
                _buffer: buffer.clone(),
                #[cfg(test)]
                live_planes: self.live_planes.clone(),
            }
        };
        #[cfg(feature = "metal-backend")]
        if self.native {
            let metal = rune_gpu::metal::raw_device(&self.device)
                .ok_or("NativeSurface needs a Metal device")?;
            let raw = self.cached_io_texture(metal, surface, size, mtl_format, 0)?;
            return Ok(rune_gpu::metal::texture_from_raw(
                raw,
                &desc,
                Arc::new(make_owner()),
            ));
        }
        // SAFETY: borrows the device wgpu made this importer's textures on.
        let metal = unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }
            .ok_or("NativeSurface needs a Metal device")?;
        let raw = self.cached_io_texture(metal.raw_device(), surface, size, mtl_format, 0)?;
        let owner = make_owner();
        // SAFETY: a texture of that device that matches `desc`; `owner` keeps the surface's
        // memory and per-frame release guard until the texture is dropped.
        Ok(unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                raw,
                desc.format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width,
                    height,
                    depth: 1,
                },
                Some(Box::new(move || drop(owner))),
            );
            self.device
                .create_texture_from_hal::<wgpu::hal::api::Metal>(
                    hal,
                    &desc,
                    wgpu::TextureUses::RESOURCE,
                )
        })
    }
}

#[cfg(test)]
#[path = "rgba_tests.rs"]
mod tests;
