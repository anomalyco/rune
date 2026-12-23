//! `'RGBA'` IOSurfaces, which Metal and Core Animation read in place but CoreVideo rejects
//! (`CVPixelBufferCreateWithIOSurface`: -6680), and what Core Animation needs of any IOSurface.

use objc2_metal::{MTLDevice, MTLTextureDescriptor, MTLTextureUsage};

use super::*;

/// FourCC of 8-bit packed RGBA.
pub(super) const RGBA: u32 = u32::from_be_bytes(*b"RGBA");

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

    /// The backing `IOSurfaceRef`, valid while this `PixelBuffer` is kept.
    #[doc(hidden)]
    pub fn io_surface_ptr(&self) -> Option<*const std::ffi::c_void> {
        self.io_surface().map(|s| CFRetained::as_ptr(&s).as_ptr().cast_const().cast())
    }

    /// Whether any process still reads the backing `IOSurface`: the window server does from the
    /// commit that shows it until another frame is on screen.
    #[doc(hidden)]
    pub fn io_surface_is_in_use(&self) -> bool {
        self.io_surface().is_some_and(|s| s.is_in_use())
    }

    /// Tells Core Animation the backing `IOSurface` holds sRGB pixels. It reads a new value again
    /// with the next frame, so a surface is only told once.
    #[doc(hidden)]
    pub fn tag_io_surface_srgb(&self) {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            static kIOSurfaceColorSpace: &'static CFString;
            fn IOSurfaceSetValue(buffer: &IOSurfaceRef, key: &CFString, value: &CFType);
            fn IOSurfaceCopyValue(buffer: &IOSurfaceRef, key: &CFString) -> Option<NonNull<CFType>>;
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            static kCGColorSpaceSRGB: &'static CFString;
        }
        if let Some(s) = self.io_surface() {
            // SAFETY: a live `IOSurfaceRef` and static CoreFoundation constants; the copied value
            // is ours to release.
            unsafe {
                let told = IOSurfaceCopyValue(&s, kIOSurfaceColorSpace).map(|v| CFRetained::from_raw(v));
                if told.is_none() {
                    IOSurfaceSetValue(&s, kIOSurfaceColorSpace, kCGColorSpaceSRGB.as_ref());
                }
            }
        }
    }
}

impl Importer {
    /// `surface` as an `Rgba8Unorm` texture of its own memory, which keeps `buffer`.
    pub(super) fn import_rgba(
        &self,
        buffer: &PixelBuffer,
        surface: &IOSurfaceRef,
        [width, height]: [u32; 2],
    ) -> Result<wgpu::Texture, String> {
        // SAFETY: `PixelBuffer::info` found the size to be within 1..=16384.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::RGBA8Unorm,
                width as usize,
                height as usize,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let wrap = |metal: &objc2::runtime::ProtocolObject<dyn MTLDevice>| {
            metal
                .newTextureWithDescriptor_iosurface_plane(&descriptor, surface, 0)
                .ok_or("Metal couldn't read the RGBA IOSurface as a texture")
        };
        #[cfg(test)]
        self.live_planes.fetch_add(1, Ordering::SeqCst);
        let owner = PlaneOwner {
            texture: None,
            cache: None,
            _buffer: buffer.clone(),
            #[cfg(test)]
            live_planes: self.live_planes.clone(),
        };
        let desc = pipeline::descriptor(width, height, wgpu::TextureFormat::Rgba8Unorm);
        #[cfg(feature = "metal-backend")]
        if self.native {
            let metal = rune_gpu::metal::raw_device(&self.device).ok_or("NativeSurface needs a Metal device")?;
            return Ok(rune_gpu::metal::texture_from_raw(wrap(metal)?, &desc, Arc::new(owner)));
        }
        // SAFETY: borrows the device wgpu made this importer's textures on.
        let metal = unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }.ok_or("NativeSurface needs a Metal device")?;
        // SAFETY: a texture of that device that matches `desc`; `owner` keeps the surface's
        // memory until the texture is dropped.
        Ok(unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                wrap(metal.raw_device())?,
                desc.format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                Some(Box::new(move || drop(owner))),
            );
            self.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal, &desc, wgpu::TextureUses::RESOURCE)
        })
    }
}

#[cfg(test)]
#[path = "rgba_tests.rs"]
mod tests;
