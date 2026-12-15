//! Transfer producer synchronization to the handle and submit the frame to a native surface.

use super::*;

impl GpuFrame {
    /// Consumes this frame and returns the wrapped platform-native handle, transferring any
    /// attached [`Self::with_producer_fence`] and [`Self::on_release`] callback onto the handle so
    /// the callback does not fire prematurely. Metadata overrides (`orient`, `color`,
    /// `hdr_peak_nits`) are discarded.
    pub fn into_handle(self) -> GpuFrameHandle {
        attach_sync(self.handle, self.fence, self.release)
    }

    pub(crate) fn into_frame(
        self,
        frame_id: u64,
        orient: Orient,
    ) -> Result<Frame, crate::frame::FrameError> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        )))]
        {
            let _ = (frame_id, orient);
            match self.handle {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        ))]
        {
        let GpuFrame { handle, fence, orient: _, color, hdr_peak_nits, release } = self;
        let handle = attach_sync(handle, fence, release);
        if !orient.is_valid() {
            return Err(crate::frame::FrameError::InvalidOrient(orient));
        }
        match handle {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            GpuFrameHandle::PixelBuffer(buffer) => {
                let (size, format, detected_color) =
                    buffer.info().map_err(crate::frame::FrameError::HandleInspectionFailed)?;
                let color = color.unwrap_or(detected_color);
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || buffer.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::PixelBuffer(buffer), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(mut dmabuf) => {
                let size = dmabuf.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                if let Some(color) = color {
                    dmabuf = dmabuf.with_color(color);
                }
                let (format, color) = (dmabuf.format(), dmabuf.color());
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || dmabuf.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::Dmabuf(dmabuf), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => {
                let size = texture.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                let format = texture.format();
                if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2)) {
                    return Err(crate::frame::FrameError::OddBiplanarDimensions { format, size });
                }
                let color = color.unwrap_or_else(|| texture.color());
                let hdr_peak_nits = resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || {
                    texture.hdr_peak_nits()
                });
                Ok(Frame::from_source(frame_id, Source::Shared(texture), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(mut buffer) => {
                let size = buffer.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                if let Some(color) = color {
                    buffer = buffer.with_color(color);
                }
                let (format, color) = (buffer.format(), buffer.color());
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || buffer.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::HardwareBuffer(buffer), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            GpuFrameHandle::WebExternalImage(mut image) => {
                let size = image.size();
                if web::validate_web_external_size(size).is_err() {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                if let Some(color) = color {
                    image = image.with_color(color);
                }
                let (format, color) = (image.format(), image.color());
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || image.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::WebExternal(image), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
        }
        }
    }
}

fn attach_sync(
    handle: GpuFrameHandle,
    fence: Option<ProducerFence>,
    release: Option<Arc<release::ReleaseGuard>>,
) -> GpuFrameHandle {
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "windows",
        target_os = "android",
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
    )))]
    {
        drop(fence);
        drop(release);
        match handle {}
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "windows",
        target_os = "android",
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
    ))]
    {
        let handle = match fence {
            None => handle,
            Some(fence) => match handle {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                GpuFrameHandle::PixelBuffer(b) => {
                    GpuFrameHandle::PixelBuffer(b.with_producer_fence(fence))
                }
                #[cfg(target_os = "linux")]
                GpuFrameHandle::Dmabuf(d) => GpuFrameHandle::Dmabuf(d.with_producer_fence(fence)),
                #[cfg(target_os = "windows")]
                GpuFrameHandle::SharedTexture(t) => {
                    GpuFrameHandle::SharedTexture(t.with_producer_fence(fence))
                }
                #[cfg(target_os = "android")]
                GpuFrameHandle::HardwareBuffer(b) => {
                    GpuFrameHandle::HardwareBuffer(b.with_producer_fence(fence))
                }
                #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
                GpuFrameHandle::WebExternalImage(image) => {
                    drop(fence);
                    GpuFrameHandle::WebExternalImage(image)
                }
            },
        };
        let Some(guard) = release else {
            return handle;
        };
        match handle {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            GpuFrameHandle::PixelBuffer(buffer) => {
                GpuFrameHandle::PixelBuffer(buffer.on_release(move || drop(guard)))
            }
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => {
                GpuFrameHandle::Dmabuf(dmabuf.on_read(move |_result| drop(guard)))
            }
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(mut texture) => {
                texture.set_release_guard(guard);
                GpuFrameHandle::SharedTexture(texture)
            }
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => {
                buffer.set_release_guard(guard);
                GpuFrameHandle::HardwareBuffer(buffer)
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            GpuFrameHandle::WebExternalImage(mut image) => {
                image.set_release_guard(guard);
                GpuFrameHandle::WebExternalImage(image)
            }
        }
    }
}

impl NativeSurface {
    /// Shows a completed frame from an external GPU producer ([`GpuFrame`]), using its configured
    /// [`GpuFrame::orient`], color metadata, HDR peak luminance, and release callback.
    ///
    /// Existing platform-specific methods (`push` / `push_oriented` on macOS, `push_dmabuf` /
    /// `push_dmabuf_oriented` on Linux, `push_shared` / `push_shared_oriented` on Windows) remain
    /// available and share the same validation and import paths.
    pub fn push_gpu_frame(&self, frame: GpuFrame, frame_id: u64) -> Result<(), String> {
        let orient = frame.orient;
        self.push_gpu_frame_oriented(frame, frame_id, orient)
    }

    /// Like [`Self::push_gpu_frame`], overriding the frame's orientation with `orient`.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    pub fn push_gpu_frame_oriented(
        &self,
        frame: GpuFrame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        let frame = frame.into_frame(frame_id, orient).map_err(String::from)?;
        self.replace(frame);
        Ok(())
    }
}
