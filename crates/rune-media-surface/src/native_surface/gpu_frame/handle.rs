//! Conversions and queries for a frame’s platform-native backing handle.

use super::*;

impl std::fmt::Debug for GpuFrameHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        )))]
        {
            let _ = f;
            match *self {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        ))]
        match self {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            Self::PixelBuffer(_) => f.write_str("PixelBuffer(..)"),
            #[cfg(target_os = "linux")]
            Self::Dmabuf(dmabuf) => f.debug_tuple("Dmabuf").field(dmabuf).finish(),
            #[cfg(target_os = "windows")]
            Self::SharedTexture(shared) => f.debug_tuple("SharedTexture").field(shared).finish(),
            #[cfg(target_os = "android")]
            Self::HardwareBuffer(ahb) => f.debug_tuple("HardwareBuffer").field(ahb).finish(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            Self::WebExternalImage(image) => f.debug_tuple("WebExternalImage").field(image).finish(),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl From<macos::PixelBuffer> for GpuFrameHandle {
    fn from(buffer: macos::PixelBuffer) -> Self {
        Self::PixelBuffer(buffer)
    }
}

#[cfg(target_os = "linux")]
impl From<linux::Dmabuf> for GpuFrameHandle {
    fn from(dmabuf: linux::Dmabuf) -> Self {
        Self::Dmabuf(dmabuf)
    }
}

#[cfg(target_os = "windows")]
impl From<windows::SharedTexture> for GpuFrameHandle {
    fn from(texture: windows::SharedTexture) -> Self {
        Self::SharedTexture(texture)
    }
}

#[cfg(target_os = "android")]
impl From<android::HardwareBuffer> for GpuFrameHandle {
    fn from(buffer: android::HardwareBuffer) -> Self {
        Self::HardwareBuffer(buffer)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl From<web::WebExternalImage> for GpuFrameHandle {
    fn from(image: web::WebExternalImage) -> Self {
        Self::WebExternalImage(image)
    }
}

impl From<GpuFrameHandle> for GpuFrame {
    fn from(handle: GpuFrameHandle) -> Self {
        Self::new(handle)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl From<macos::PixelBuffer> for GpuFrame {
    fn from(buffer: macos::PixelBuffer) -> Self {
        Self::from_pixel_buffer(buffer)
    }
}

#[cfg(target_os = "linux")]
impl From<linux::Dmabuf> for GpuFrame {
    fn from(dmabuf: linux::Dmabuf) -> Self {
        Self::from_dmabuf(dmabuf)
    }
}

#[cfg(target_os = "windows")]
impl From<windows::SharedTexture> for GpuFrame {
    fn from(texture: windows::SharedTexture) -> Self {
        Self::from_shared_texture(texture)
    }
}

#[cfg(target_os = "android")]
impl From<android::HardwareBuffer> for GpuFrame {
    fn from(buffer: android::HardwareBuffer) -> Self {
        Self::from_hardware_buffer(buffer)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl From<web::WebExternalImage> for GpuFrame {
    fn from(image: web::WebExternalImage) -> Self {
        Self::from_web_external_image(image)
    }
}

impl GpuFrame {
    /// True if a producer acquire fence is attached either via [`Self::with_producer_fence`] or
    /// directly on the wrapped platform handle.
    pub fn has_producer_fence(&self) -> bool {
        if self.fence.is_some() {
            return true;
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        )))]
        match self.handle {}
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        ))]
        match &self.handle {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            GpuFrameHandle::PixelBuffer(buffer) => buffer.has_producer_fence(),
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => dmabuf.has_producer_fence(),
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => texture.has_producer_fence(),
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => buffer.has_producer_fence(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            GpuFrameHandle::WebExternalImage(_) => false,
        }
    }

    /// Buffer dimensions `[width, height]` in pixels before applying [`Self::orient`]. Returns
    /// `None` on macOS if the underlying `CVPixelBuffer` fails format or dimension inspection
    /// (which [`NativeSurface::push_gpu_frame`] will also reject).
    pub fn size(&self) -> Option<[u32; 2]> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        )))]
        match self.handle {}
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        ))]
        match &self.handle {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            GpuFrameHandle::PixelBuffer(buffer) => buffer.info().ok().map(|(size, _, _)| size),
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => Some(dmabuf.size()),
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => Some(texture.size()),
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => Some(buffer.size()),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            GpuFrameHandle::WebExternalImage(image) => Some(image.size()),
        }
    }

    /// Upright dimensions `[width, height]` in pixels after applying [`Self::orient`].
    pub fn upright_size(&self) -> Option<[u32; 2]> {
        self.size().map(|size| self.orient.upright(size))
    }

    /// Borrows the wrapped platform-native handle.
    pub const fn handle(&self) -> &GpuFrameHandle {
        &self.handle
    }
}
