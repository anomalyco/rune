//! CoreVideo ownership boundary. Decoder output must be complete and immutable before handoff
//! unless a producer acquire fence (`PixelBuffer::ready_after` / `GpuFrame::with_producer_fence`)
//! is attached.

#![allow(unsafe_code)]

pub use objc2_core_foundation::CFRetained;
pub use objc2_core_video::CVPixelBuffer;
pub use objc2_io_surface::IOSurfaceRef;

use super::*;
use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFString, CFType};
use objc2_core_video::*;
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
use std::ptr::{NonNull, null_mut};

/// FourCC for 8-bit packed RGBA (`'RGBA'`, `0x52474241`), which CoreVideo rejects in
/// `CVPixelBufferCreateWithIOSurface` (`-6680`) but Metal and QuartzCore import zero-copy.
const IOSURFACE_FORMAT_RGBA: u32 = u32::from_be_bytes(*b"RGBA");

#[derive(Clone)]
enum Buffer {
    CoreVideo(CFRetained<CVPixelBuffer>),
    IoSurface(CFRetained<IOSurfaceRef>),
}

/// A retained, immutable macOS video frame, backed by either an IOSurface-backed
/// `CVPixelBuffer` (from VideoToolbox, AVFoundation, or CoreVideo-supported IOSurfaces) or a
/// direct `'RGBA'` `IOSurfaceRef` wrapped zero-copy into Metal.
///
/// Construct safely without `unsafe` via [`Self::new`], [`Self::new_with_color`], or
/// [`Self::from_io_surface`] (supporting `RGBA`, `BGRA`, `64RGBAHalf`, `420v`/`420f` NV12, and
/// `x420`/`xf20` P010), or from raw pointers via [`Self::from_raw`] / [`Self::from_iosurface`].
///
/// Attach [`Self::on_release`] when recycling pooled buffers (for example `IOSurface` rings) to be
/// notified once Rune's host slot, every clone derived from the handle, and every GPU command
/// buffer referencing it have finished reading the frame.
#[derive(Clone)]
pub struct PixelBuffer {
    // Field order matters: `buffer` and `fence` release CoreVideo/Metal retains before `release`
    // notifies the producer that it may overwrite or recycle the underlying surface.
    buffer: Buffer,
    fence: Option<fence::MetalFence>,
    color: Option<ColorInfo>,
    hdr_peak_nits: Option<f32>,
    release: Option<Arc<release::ReleaseGuard>>,
}
// SAFETY: CoreVideo retain/release and read-only buffer access are thread-safe, and `ReleaseGuard`
// is `Send + Sync`. Construction requires the caller to prohibit mutations, including through
// aliases, until the last owner is released.
unsafe impl Send for PixelBuffer {}
// SAFETY: CoreVideo retain/release and read-only pixel/attachment access are thread-safe while
// immutable, and `ReleaseGuard` is `Send + Sync`.
unsafe impl Sync for PixelBuffer {}
impl PixelBuffer {
    fn from_retained(buffer: CFRetained<CVPixelBuffer>) -> Self {
        Self { buffer: Buffer::CoreVideo(buffer), fence: None, color: None, hdr_peak_nits: None, release: None }
    }
    fn from_retained_iosurface(surface: CFRetained<IOSurfaceRef>, color: ColorInfo) -> Self {
        Self {
            buffer: Buffer::IoSurface(surface),
            fence: None,
            color: Some(color),
            hdr_peak_nits: None,
            release: None,
        }
    }
    /// Safe zero-copy constructor taking ownership of an IOSurface-backed `CVPixelBuffer` (for
    /// example from VideoToolbox or GStreamer `vtdec`/`applemedia`).
    ///
    /// Validates immediately that `buffer` is backed by an `IOSurface`, uses a supported format
    /// (`BGRA`, `64RGBAHalf`, `420v`/`420f` NV12, or `x420`/`xf20` P010), has valid dimensions
    /// (`1..=16384`, even with 2 planes for NV12/P010), and carries supported CoreVideo color
    /// attachments. Never mutates `buffer`'s attachments; HDR10 `MaxCLL` and mastering display
    /// peak luminance are read lazily from CoreVideo attachments (or overridden via
    /// [`Self::with_hdr_peak_nits`]).
    ///
    /// **Producer contract:** GPU writes to the backing `IOSurface` must complete before pushing
    /// unless a [`ProducerFence`] is attached ([`Self::with_producer_fence`]), and the surface
    /// must not be overwritten until [`Self::on_release`] fires.
    pub fn new(buffer: CFRetained<CVPixelBuffer>) -> Result<Self, String> {
        if CVPixelBufferGetIOSurface(Some(&buffer)).is_none() {
            return Err("CVPixelBuffer must be IOSurface-backed for zero-copy import".into());
        }
        let pb = Self::from_retained(buffer);
        pb.info()?;
        Ok(pb)
    }
    /// Like [`Self::new`], supplying explicit [`ColorInfo`] without reading or mutating
    /// `buffer`'s CoreVideo color attachments.
    ///
    /// Useful when container or decoder metadata (such as GStreamer caps) provides authoritative
    /// matrix/transfer/gamut values or when `buffer` carries untagged/custom attachments.
    pub fn new_with_color(buffer: CFRetained<CVPixelBuffer>, color: ColorInfo) -> Result<Self, String> {
        if CVPixelBufferGetIOSurface(Some(&buffer)).is_none() {
            return Err("CVPixelBuffer must be IOSurface-backed for zero-copy import".into());
        }
        let pb = Self::from_retained(buffer).with_color(color);
        pb.info()?;
        Ok(pb)
    }
    /// Safe zero-copy constructor wrapping a typed [`IOSurfaceRef`] in a new retained
    /// `CVPixelBuffer` without copying pixels, tagged with `color` and validated immediately for
    /// format (`BGRA`, `64RGBAHalf`, `420v`/`420f` NV12, `x420`/`xf20` P010) and dimensions.
    ///
    /// **Producer contract:** GPU writes to `surface` must complete before pushing unless a
    /// [`ProducerFence`] is attached, and `surface` must not be overwritten until
    /// [`Self::on_release`] fires.
    pub fn from_io_surface(surface: &IOSurfaceRef, color: ColorInfo) -> Result<Self, String> {
        if surface.pixel_format() == IOSURFACE_FORMAT_RGBA {
            // SAFETY: `surface` is a live `&IOSurfaceRef`; `retain` increments its CF retain count.
            let retained = unsafe { CFRetained::retain(NonNull::from(surface)) };
            let buffer = Self::from_retained_iosurface(retained, color);
            buffer.info()?;
            return Ok(buffer);
        }
        let mut out = null_mut();
        check(
            // SAFETY: `surface` is a live typed `&IOSurfaceRef` and `out` is a valid out-pointer.
            unsafe { CVPixelBufferCreateWithIOSurface(None, surface, None, NonNull::from(&mut out)) },
            "CVPixelBufferCreateWithIOSurface",
        )?;
        // SAFETY: `CVPixelBufferCreateWithIOSurface` succeeded and transferred ownership of a
        // uniquely owned retained `CVPixelBuffer` in `out`.
        let buffer = Self::from_retained(unsafe {
            CFRetained::from_raw(NonNull::new(out).ok_or("null pixel buffer")?)
        });
        buffer.set_color(color);
        buffer.info()?;
        Ok(buffer)
    }
    /// Retained backing `IOSurfaceRef` for zero-copy Metal or Core Animation composition.
    pub fn io_surface(&self) -> Option<CFRetained<IOSurfaceRef>> {
        match &self.buffer {
            Buffer::IoSurface(s) => Some(s.clone()),
            Buffer::CoreVideo(cv) => CVPixelBufferGetIOSurface(Some(cv)),
        }
    }
    /// Whether this buffer is backed by an `IOSurface`.
    #[doc(hidden)]
    pub fn has_io_surface(&self) -> bool {
        self.io_surface().is_some()
    }
    /// Raw `IOSurfaceRef` pointer valid while this `PixelBuffer` is kept alive.
    #[doc(hidden)]
    pub fn io_surface_ptr(&self) -> Option<*const std::ffi::c_void> {
        let s = self.io_surface()?;
        Some(CFRetained::as_ptr(&s).as_ptr().cast())
    }
    /// Whether WindowServer / Core Animation still holds a read reference to the backing `IOSurface`.
    #[doc(hidden)]
    pub fn io_surface_is_in_use(&self) -> bool {
        self.io_surface().is_some_and(|s| s.is_in_use())
    }
    /// Tags the backing `IOSurface` with `kCGColorSpaceSRGB` so Core Animation matches `CAMetalLayer`.
    #[doc(hidden)]
    /// Returns the kernel `IOSurfaceID` backing this buffer, if any.
    pub fn io_surface_id(&self) -> Option<u32> {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceGetID(buffer: &IOSurfaceRef) -> u32;
        }
        let s = self.io_surface()?;
        // SAFETY: `s` is a live retained `IOSurfaceRef`.
        Some(unsafe { IOSurfaceGetID(&s) })
    }

    pub fn tag_io_surface_srgb(&self) {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            static kIOSurfaceColorSpace: &'static objc2_core_foundation::CFString;
            fn IOSurfaceSetValue(
                buffer: &IOSurfaceRef,
                key: &objc2_core_foundation::CFString,
                value: &objc2_core_foundation::CFType,
            );
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            static kCGColorSpaceSRGB: &'static objc2_core_foundation::CFString;
        }
        if let Some(s) = self.io_surface() {
            // SAFETY: `s` is a live retained `IOSurfaceRef`; keys/values are static CF constants.
            unsafe {
                IOSurfaceSetValue(&s, kIOSurfaceColorSpace, kCGColorSpaceSRGB.as_ref());
            }
        }
    }
    /// Retain a borrowed CVPixelBufferRef (does not consume the caller's retain).
    ///
    /// # Safety
    /// `raw` must be a live CVPixelBufferRef. Decoding/writes must be finished, and its pixels
    /// and attachments must not be modified until every clone and GPU use has been released.
    pub unsafe fn from_raw(raw: *mut std::ffi::c_void) -> Result<Self, String> {
        let ptr = NonNull::new(raw.cast::<CVPixelBuffer>()).ok_or("null CVPixelBuffer")?;
        // SAFETY: caller guarantees `raw` is a live, immutable `CVPixelBufferRef`; `retain` takes an owned reference.
        Ok(Self::from_retained(unsafe { CFRetained::retain(ptr) }))
    }
    /// Wrap an IOSurface without copying. The new CVPixelBuffer retains the surface.
    ///
    /// # Safety
    /// `raw` must be a live IOSurfaceRef containing complete BGRA/64RGBAHalf/420v/420f/x420/xf20 pixels. It must
    /// remain immutable through all GPU uses, including through aliases in other processes.
    pub unsafe fn from_iosurface(raw: *mut std::ffi::c_void, color: ColorInfo) -> Result<Self, String> {
        if raw.is_null() {
            return Err("null IOSurface".into());
        }
        // SAFETY: caller guarantees `raw` is a non-null live `IOSurfaceRef`.
        let surface = unsafe { &*raw.cast::<IOSurfaceRef>() };
        Self::from_io_surface(surface, color)
    }
    /// Overrides the frame's [`ColorInfo`] (matrix, transfer, gamut) without mutating the
    /// underlying `CVPixelBuffer`'s CoreVideo attachments.
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = Some(color);
        self
    }
    /// Overrides declared HDR content peak luminance in `cd/m²` (nits) for BT.2390 tone mapping
    /// when the effective transfer is [`Transfer::Pq`] or [`Transfer::Hlg`], without mutating the
    /// underlying `CVPixelBuffer`.
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }
    /// Validated buffer dimensions `[width, height]` in pixels.
    pub fn size(&self) -> Result<[u32; 2], String> {
        self.info().map(|(size, _, _)| size)
    }
    /// Validated pixel format and YCbCr quantization range.
    pub fn format(&self) -> Result<Format, String> {
        self.info().map(|(_, format, _)| format)
    }
    /// Effective color metadata (explicit [`Self::with_color`] override or CoreVideo attachments).
    pub fn color(&self) -> Result<ColorInfo, String> {
        self.info().map(|(_, _, color)| color)
    }
    #[cfg(test)]
    pub(crate) fn cv_pixel_buffer(&self) -> &CVPixelBuffer {
        match &self.buffer {
            Buffer::CoreVideo(cv) => cv,
            Buffer::IoSurface(_) => panic!("expected CoreVideo CVPixelBuffer"),
        }
    }
    /// Runs `f` once after this handle, every clone made after this call, CoreVideo's metal
    /// texture mapping, and every GPU command buffer referencing them have been released —
    /// including when the frame is dropped, fails validation, or is replaced before ever being
    /// drawn, or when [`NativeSurface`] / [`SurfaceRenderer`] is dropped.
    ///
    /// Replaces any callback previously attached to this handle: when no other clone shares the
    /// prior callback, it is dropped outside internal locks without running. To recycle a pooled
    /// surface across pushes, either wrap the `IOSurface` fresh per frame or clone an unattached
    /// base `PixelBuffer` and attach `on_release` to each pushed handle.
    ///
    /// `f` may run synchronously on the caller's thread (for example on a superseding
    /// [`NativeSurface::push`], [`NativeSurface::clear`], or [`SurfaceRenderer::prepare`]) or on
    /// Rune's GPU completion thread once the last command buffer sampling the buffer retires. It
    /// is never invoked while holding `NativeSurface`'s internal lock, and any panic inside `f`
    /// is caught so it cannot unwind across a GPU completion callback or abort during teardown.
    ///
    /// ```no_run
    /// # #[allow(unsafe_code)]
    /// # fn demo(surface: &rune_media::NativeSurface, iosurface: *mut std::ffi::c_void, seq: u64) -> Result<(), String> {
    /// use rune_media::native_surface::{ColorInfo, macos::PixelBuffer};
    /// // SAFETY: `iosurface` is a live, immutable BGRA IOSurfaceRef until `on_release` fires.
    /// let buffer = unsafe { PixelBuffer::from_iosurface(iosurface, ColorInfo::default()) }?
    ///     .on_release(move || eprintln!("frame {seq} released"));
    /// surface.push(buffer, seq)
    /// # }
    /// ```
    /// Waits for the borrowed `id<MTLSharedEvent>` to reach at least `value` before Rune samples
    /// this buffer, so an out-of-process or off-queue producer does not need to block on the CPU
    /// before pushing. Does not consume the caller's retain.
    ///
    /// Uses [`FenceWaitMode::GpuOrDefer`] by default. For off-UI-thread waiting (for example when
    /// an out-of-process producer may exit without signaling), build a [`ProducerFence`] with
    /// [`ProducerFence::with_wait_mode`] and pass it to [`Self::with_producer_fence`].
    ///
    /// # Safety
    /// `shared_event` must satisfy [`ProducerFence::from_metal_shared_event`].
    pub unsafe fn ready_after(
        mut self,
        shared_event: *mut std::ffi::c_void,
        value: u64,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `ProducerFence::from_metal_shared_event`'s preconditions.
        let fence = unsafe { ProducerFence::from_metal_shared_event(shared_event, value) }?;
        self.fence = Some(fence.into_metal());
        Ok(self)
    }
    /// Attaches a [`ProducerFence`] (`MTLSharedEvent` + target value) that must signal before Rune
    /// samples this buffer, replacing any previously attached fence.
    pub fn with_producer_fence(mut self, fence: ProducerFence) -> Self {
        self.fence = Some(fence.into_metal());
        self
    }
    /// Whether this buffer carries a producer acquire fence.
    pub fn has_producer_fence(&self) -> bool {
        self.fence.is_some()
    }
    pub(crate) fn needs_gpu_wait(&self) -> bool {
        self.fence.as_ref().is_some_and(fence::MetalFence::needs_gpu_wait)
    }
    pub(crate) fn encode_native_wait(&self, encoder: &mut wgpu::CommandEncoder) -> bool {
        self.fence.as_ref().is_some_and(|f| f.encode_native_wait(encoder))
    }
    pub(crate) fn stage_wgpu_wait(&self, queue: &wgpu::Queue) -> bool {
        self.fence.as_ref().is_some_and(|f| f.stage_wgpu_wait(queue))
    }
    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        release::replace(&mut self.release, f);
        self
    }
    pub(crate) fn has_release(&self) -> bool {
        self.release.is_some()
    }
    pub(crate) fn release_probe(&self) -> Option<release::ReleaseProbe> {
        self.release.as_ref().map(release::ReleaseProbe::new)
    }
    fn set_color(&self, color: ColorInfo) {
        let Buffer::CoreVideo(cv) = &self.buffer else {
            return;
        };
        // SAFETY: `cv` is a live owned `CVPixelBuffer` and the CoreVideo attachment keys and values are static `CFString` constants.
        unsafe {
            cv.set_attachment(
                kCVImageBufferYCbCrMatrixKey,
                match color.matrix {
                    Matrix::Bt601 => kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                    Matrix::Bt709 => kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                    Matrix::Bt2020 => kCVImageBufferYCbCrMatrix_ITU_R_2020,
                }
                .as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
            cv.set_attachment(
                kCVImageBufferTransferFunctionKey,
                match color.transfer {
                    Transfer::Srgb => kCVImageBufferTransferFunction_sRGB,
                    Transfer::Bt709 => kCVImageBufferTransferFunction_ITU_R_709_2,
                    Transfer::Linear => kCVImageBufferTransferFunction_Linear,
                    Transfer::Pq => kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ,
                    Transfer::Hlg => kCVImageBufferTransferFunction_ITU_R_2100_HLG,
                }
                .as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
            cv.set_attachment(
                kCVImageBufferColorPrimariesKey,
                match color.gamut {
                    ColorGamut::DisplayP3 => kCVImageBufferColorPrimaries_P3_D65,
                    ColorGamut::Bt2020 => kCVImageBufferColorPrimaries_ITU_R_2020,
                    _ => kCVImageBufferColorPrimaries_ITU_R_709_2,
                }
                .as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
        }
    }
    #[allow(non_upper_case_globals)] // CoreVideo's public fourcc names.
    pub(crate) fn info(&self) -> Result<([u32; 2], Format, ColorInfo), String> {
        if let Buffer::IoSurface(s) = &self.buffer {
            if s.pixel_format() != IOSURFACE_FORMAT_RGBA {
                return Err(format!(
                    "unsupported direct IOSurface format {:#x}; expected RGBA",
                    s.pixel_format()
                ));
            }
            let size = [s.width() as u32, s.height() as u32];
            if size.contains(&0) || size.iter().any(|v| *v > 16384) {
                return Err("invalid video dimensions".into());
            }
            return Ok((size, Format::Bgra, self.color.unwrap_or_default()));
        }
        let Buffer::CoreVideo(b) = &self.buffer else {
            unreachable!();
        };
        let format = match CVPixelBufferGetPixelFormatType(b) {
            kCVPixelFormatType_32BGRA => Format::Bgra,
            kCVPixelFormatType_64RGBAHalf => Format::Rgba16Float,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange => Format::Nv12Video,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange => Format::Nv12Full,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange => Format::P010Video,
            kCVPixelFormatType_420YpCbCr10BiPlanarFullRange => Format::P010Full,
            other => {
                return Err(format!(
                    "unsupported CVPixelBuffer format {other:#x}; use BGRA, RGhA, 420v, 420f, x420 or xf20"
                ));
            }
        };
        let size = [CVPixelBufferGetWidth(b) as u32, CVPixelBufferGetHeight(b) as u32];
        if size.contains(&0) || size.iter().any(|v| *v > 16384) {
            return Err("invalid video dimensions".into());
        }
        if format.biplanar_bpc().is_some()
            && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2) || CVPixelBufferGetPlaneCount(b) != 2)
        {
            return Err("NV12/P010 requires two planes and even dimensions".into());
        }
        if let Some(color) = self.color {
            return Ok((size, format, color));
        }
        // An absent matrix follows the common SD/HD convention; explicit unsupported colour
        // metadata is rejected instead of silently treating unknown tags as SDR/709.
        // SAFETY: `b` is a live `CVPixelBuffer` and `kCVImageBufferYCbCrMatrixKey` is a static `CFString` constant.
        let matrix = unsafe { b.attachment(kCVImageBufferYCbCrMatrixKey, null_mut()) };
        let matrix = match matrix {
            None => {
                if size[1] <= 576 {
                    Matrix::Bt601
                } else {
                    Matrix::Bt709
                }
            }
            // SAFETY: `kCVImageBufferYCbCrMatrix_ITU_R_601_4` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferYCbCrMatrix_ITU_R_601_4) } => Matrix::Bt601,
            // SAFETY: `kCVImageBufferYCbCrMatrix_ITU_R_709_2` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferYCbCrMatrix_ITU_R_709_2) } => Matrix::Bt709,
            // SAFETY: `kCVImageBufferYCbCrMatrix_ITU_R_2020` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferYCbCrMatrix_ITU_R_2020) } => Matrix::Bt2020,
            // ITU-T H.264 Table E-5 and ITU-T H.273 Table 4 define matrix_coefficients 5
            // (BT.470BG / BT.601-7 625) as functionally the same as 6 (SMPTE 170M /
            // BT.601-7 525), both using Kr = 0.299 and Kb = 0.114 (BT.601). CoreVideo has no
            // named constant for code 5 and attaches "YCbCrMatrix#5" (and "YCbCrMatrix#6" if
            // code 6 is not normalised to `kCVImageBufferYCbCrMatrix_ITU_R_601_4`). Code 9 is
            // BT.2020 non-constant luminance (code 10 constant luminance stays rejected).
            Some(v)
                if cf_equal(&v, &CFString::from_str("YCbCrMatrix#5"))
                    || cf_equal(&v, &CFString::from_str("YCbCrMatrix#6")) =>
            {
                Matrix::Bt601
            }
            Some(v) if cf_equal(&v, &CFString::from_str("YCbCrMatrix#9")) => Matrix::Bt2020,
            _ => return Err("unsupported YCbCr matrix; use BT.601, BT.709 or BT.2020".into()),
        };
        // SAFETY: `b` is a live `CVPixelBuffer` and `kCVImageBufferTransferFunctionKey` is a static `CFString` constant.
        let transfer = unsafe { b.attachment(kCVImageBufferTransferFunctionKey, null_mut()) };
        let transfer = match transfer {
            None => match format {
                Format::Bgra => Transfer::Srgb,
                Format::Rgba16Float => Transfer::Linear,
                Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => Transfer::Bt709,
            },
            // SAFETY: `kCVImageBufferTransferFunction_sRGB` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferTransferFunction_sRGB) } => Transfer::Srgb,
            // ITU-R BT.2020-2 Table 4 / H.273 transfer code 14 shares the BT.709 10-bit SDR OETF.
            // SAFETY: these `kCVImageBufferTransferFunction_*` statics are immutable `CFString` constants.
            Some(v)
                if unsafe {
                    cf_equal(&v, kCVImageBufferTransferFunction_ITU_R_709_2)
                        || cf_equal(&v, kCVImageBufferTransferFunction_ITU_R_2020)
                } =>
            {
                Transfer::Bt709
            }
            // SAFETY: `kCVImageBufferTransferFunction_Linear` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferTransferFunction_Linear) } => Transfer::Linear,
            // SMPTE ST 2084 (PQ) / H.273 transfer code 16.
            // SAFETY: `kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ` is an immutable static `CFString` constant.
            Some(v)
                if unsafe { cf_equal(&v, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ) }
                    || cf_equal(&v, &CFString::from_str("TransferFunction#16")) =>
            {
                Transfer::Pq
            }
            // ARIB STD-B67 / ITU-R BT.2100 (HLG) / H.273 transfer code 18.
            // SAFETY: `kCVImageBufferTransferFunction_ITU_R_2100_HLG` is an immutable static `CFString` constant.
            Some(v)
                if unsafe { cf_equal(&v, kCVImageBufferTransferFunction_ITU_R_2100_HLG) }
                    || cf_equal(&v, &CFString::from_str("TransferFunction#18")) =>
            {
                Transfer::Hlg
            }
            _ => return Err("unsupported transfer function; use sRGB, BT.709, BT.2020, Linear, PQ or HLG".into()),
        };
        // SAFETY: `b` is a live `CVPixelBuffer` and `kCVImageBufferColorPrimariesKey` is a static `CFString` constant.
        let primaries = unsafe { b.attachment(kCVImageBufferColorPrimariesKey, null_mut()) };
        let gamut = match primaries {
            None => ColorGamut::Srgb,
            // SAFETY: `kCVImageBufferColorPrimaries_P3_D65` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferColorPrimaries_P3_D65) } => ColorGamut::DisplayP3,
            // SAFETY: `kCVImageBufferColorPrimaries_ITU_R_2020` is an immutable static `CFString` constant.
            Some(v) if unsafe { cf_equal(&v, kCVImageBufferColorPrimaries_ITU_R_2020) } => ColorGamut::Bt2020,
            // SAFETY: these `kCVImageBufferColorPrimaries_*` statics are immutable `CFString` constants.
            Some(v)
                if unsafe {
                    cf_equal(&v, kCVImageBufferColorPrimaries_ITU_R_709_2)
                        || cf_equal(&v, kCVImageBufferColorPrimaries_SMPTE_C)
                        || cf_equal(&v, kCVImageBufferColorPrimaries_EBU_3213)
                } =>
            {
                ColorGamut::Srgb
            }
            _ => {
                return Err(
                    "unsupported color primaries; use BT.709, SMPTE-C, EBU-3213, Display P3 or BT.2020"
                        .into(),
                );
            }
        };
        Ok((size, format, ColorInfo { matrix, transfer, gamut }))
    }
    /// Reads declared HDR content peak luminance in `cd/m²` (nits) from CoreVideo HDR10
    /// attachments: non-zero `MaxCLL` (`kCVImageBufferContentLightLevelInfoKey`) takes priority,
    /// falling back to `max_display_mastering_luminance`
    /// (`kCVImageBufferMasteringDisplayColorVolumeKey`). Returns `None` when absent or zero.
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        if let Some(nits) = self.hdr_peak_nits {
            return Some(nits);
        }
        let Buffer::CoreVideo(b) = &self.buffer else {
            return None;
        };
        // SAFETY: `b` is a live `CVPixelBuffer` and `kCVImageBufferContentLightLevelInfoKey` is an
        // immutable static `CFString` constant.
        let max_cll = unsafe { b.attachment(kCVImageBufferContentLightLevelInfoKey, null_mut()) }
            .and_then(|v| v.downcast_ref::<CFData>().map(CFData::to_vec))
            .and_then(|bytes| hdr::parse_content_light_level_info(&bytes));
        if max_cll.is_some() {
            return max_cll;
        }
        // SAFETY: `b` is a live `CVPixelBuffer` and
        // `kCVImageBufferMasteringDisplayColorVolumeKey` is an immutable static `CFString` constant.
        unsafe { b.attachment(kCVImageBufferMasteringDisplayColorVolumeKey, null_mut()) }
            .and_then(|v| v.downcast_ref::<CFData>().map(CFData::to_vec))
            .and_then(|bytes| hdr::parse_mastering_display_max_nits(&bytes))
    }
    /// Test source only: create a Metal-compatible IOSurface and fill it before publishing.
    /// The production decoder path never locks, reads or copies pixel memory.
    pub fn from_bytes(frame: &ByteFrame) -> Result<Self, String> {
        // Reuse portable validation before touching an unsafe plane pointer.
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err("invalid dimensions".into());
        }
        let packed_bpp = frame.format.packed_bpp();
        let biplanar_bpc = frame.format.biplanar_bpc();
        let biplanar = biplanar_bpc.is_some();
        if biplanar && (!w.is_multiple_of(2) || !h.is_multiple_of(2)) {
            return Err("odd NV12/P010 dimensions".into());
        }
        let expected = frame.format.plane_byte_sizes(w, h);
        if frame.planes[0].len() != expected[0] || frame.planes[1].len() != expected[1] {
            return Err("invalid plane length".into());
        }
        let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        // SAFETY: `kCVPixelBufferIOSurfacePropertiesKey` and `kCVPixelBufferMetalCompatibilityKey` are immutable static `CFString` constants.
        let attrs = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
                &[AsRef::<CFType>::as_ref(&*empty), CFBoolean::new(true).as_ref()],
            )
        };
        let format = match frame.format {
            Format::Bgra => kCVPixelFormatType_32BGRA,
            Format::Rgba16Float => kCVPixelFormatType_64RGBAHalf,
            Format::Nv12Video => kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            Format::Nv12Full => kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            Format::P010Video => kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            Format::P010Full => kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        };
        let mut raw = null_mut();
        // SAFETY: `w`, `h`, and `attrs` are valid, and `raw` is a valid aligned out-pointer.
        let status = unsafe { CVPixelBufferCreate(None, w, h, format, Some(attrs.as_opaque()), NonNull::from(&mut raw)) };
        check(status, "CVPixelBufferCreate")?;
        // SAFETY: `CVPixelBufferCreate` returned 0 and transferred ownership of a retained `CVPixelBuffer` in `raw`.
        let cv = unsafe { CFRetained::from_raw(NonNull::new(raw).ok_or("null created pixel buffer")?) };
        // SAFETY: `cv` is uniquely owned and locked for CPU writes; `frame.planes` lengths match `w`/`h` (checked above)
        // and each plane's non-null base address and stride >= row_bytes are verified before copying.
        unsafe {
            check(CVPixelBufferLockBaseAddress(&cv, CVPixelBufferLockFlags(0)), "lock synthetic buffer")?;
            let mut copy_err = None;
            for plane in 0..if biplanar { 2 } else { 1 } {
                let (ptr, stride) = if biplanar {
                    (
                        CVPixelBufferGetBaseAddressOfPlane(&cv, plane),
                        CVPixelBufferGetBytesPerRowOfPlane(&cv, plane),
                    )
                } else {
                    (CVPixelBufferGetBaseAddress(&cv), CVPixelBufferGetBytesPerRow(&cv))
                };
                // For 4:2:0 biplanar formats both planes share row width `w * bpc`:
                // plane 0 is `w` luma samples of `bpc` bytes; plane 1 is `w / 2` CbCr pairs of `2 * bpc` bytes.
                let row_bytes = w * packed_bpp.or(biplanar_bpc).unwrap_or(1);
                if ptr.is_null() || stride < row_bytes {
                    copy_err = Some("invalid CVPixelBuffer plane mapping".to_string());
                    break;
                }
                let rows = if plane == 1 { h / 2 } else { h };
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        frame.planes[plane].as_ptr().add(row * row_bytes),
                        ptr.cast::<u8>().add(row * stride),
                        row_bytes,
                    );
                }
            }
            CVPixelBufferUnlockBaseAddress(&cv, CVPixelBufferLockFlags(0));
            if let Some(err) = copy_err {
                return Err(err);
            }
        }
        let buffer = Self::from_retained(cv);
        buffer.set_color(frame.color);
        Ok(buffer)
    }
}

pub(crate) struct Importer {
    cache: CFRetained<CVMetalTextureCache>,
    device: wgpu::Device,
    /// Whether `device` is Rune's native Metal backend's rather than wgpu-hal's.
    #[cfg_attr(not(feature = "metal-backend"), allow(dead_code))]
    native: bool,
    pending_wake: std::sync::atomic::AtomicBool,
    evicted: Vec<release::ReleaseProbe>,
    #[cfg(test)]
    pub(super) live_planes: Arc<std::sync::atomic::AtomicUsize>,
}
// CVMetalTexture retains the IOSurface mapping. wgpu's drop guard, or on the native Metal
// backend the texture's owner, keeps it for as long as any bind group or submitted command uses
// that plane, rather than merely retaining MTLTexture.
struct PlaneOwner {
    // Field order matters: `Drop::drop` releases `texture` and flushes `cache` (when an
    // `on_release` callback is attached) before `_buffer` drops and invokes `on_release`.
    texture: Option<CFRetained<CVMetalTexture>>,
    cache: Option<CFRetained<CVMetalTextureCache>>,
    _buffer: PixelBuffer,
    #[cfg(test)]
    live_planes: Arc<std::sync::atomic::AtomicUsize>,
}
// SAFETY: `CVMetalTexture`, `CVMetalTextureCache::flush`, and `PixelBuffer` retain/release are
// thread-safe and the backing pixels are immutable.
unsafe impl Send for PlaneOwner {}
// SAFETY: `PlaneOwner` holds only thread-safe CoreVideo handles, immutable `PixelBuffer`, and an
// atomic test counter.
unsafe impl Sync for PlaneOwner {}
impl Drop for PlaneOwner {
    fn drop(&mut self) {
        let texture = self.texture.take();
        let cache = self.cache.take();
        if let Some(cache) = cache {
            // Worker/completion threads may lack an Objective-C autorelease pool.
            objc2::rc::autoreleasepool(|_| {
                drop(texture);
                cache.flush(0);
            });
        } else {
            drop(texture);
        }
        #[cfg(test)]
        self.live_planes.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
impl Importer {
    pub fn new(device: &wgpu::Device) -> Result<Self, String> {
        let mut raw = null_mut();
        let mut create = |metal: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLDevice>| {
            // SAFETY: `metal` is a live `MTLDevice` and `raw` is a valid out-pointer.
            check(unsafe { CVMetalTextureCache::create(None, None, metal, None, NonNull::from(&mut raw)) }, "CVMetalTextureCacheCreate")
        };
        // SAFETY: only borrows the underlying `MTLDevice` to create the `CVMetalTextureCache`; no HAL state is mutated.
        let native = if let Some(metal) = unsafe { device.as_hal::<wgpu::hal::api::Metal>() } {
            create(metal.raw_device())?;
            false
        } else {
            #[cfg(feature = "metal-backend")]
            let Some(metal) = rune_gpu::metal::raw_device(device) else {
                return Err("NativeSurface needs a Metal device".into());
            };
            #[cfg(not(feature = "metal-backend"))]
            return Err("NativeSurface needs wgpu's Metal backend".into());
            #[cfg(feature = "metal-backend")]
            {
                create(metal)?;
                true
            }
        };
        // SAFETY: `CVMetalTextureCache::create` returned 0 and transferred ownership of a retained `CVMetalTextureCache` in `raw`.
        let cache = unsafe { CFRetained::from_raw(NonNull::new(raw).ok_or("null texture cache")?) };
        Ok(Self {
            cache,
            device: device.clone(),
            native,
            pending_wake: std::sync::atomic::AtomicBool::new(false),
            evicted: Vec::new(),
            #[cfg(test)]
            live_planes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }
    pub fn mark_wake(&self) {
        self.pending_wake.store(true, Ordering::Release);
    }
    pub fn has_pending_wake(&self) -> bool {
        self.pending_wake.load(Ordering::Acquire)
    }
    pub fn take_wake(&self) -> bool {
        self.pending_wake.swap(false, Ordering::AcqRel)
    }
    pub fn note_evicted(&mut self, source: &Source) {
        if let Source::PixelBuffer(b) = source && let Some(p) = b.release_probe() {
            self.evicted.push(p);
        }
    }
    /// Flushes retired CoreVideo textures and reports whether any evicted `PixelBuffer` release
    /// callback is still awaiting GPU completion.
    pub fn flush(&mut self) -> bool {
        self.cache.flush(0);
        self.evicted.drain(..).any(|p| p.is_pending())
    }
    pub fn import(
        &self,
        queue: &wgpu::Queue,
        buffer: &PixelBuffer,
        format: Format,
        size: [u32; 2],
    ) -> Result<fence::ImportStep<[wgpu::Texture; 2]>, String> {
        if let Some(acq) = &buffer.fence {
            match acq.strategy() {
                fence::WaitStrategy::ReadyNow => {}
                fence::WaitStrategy::DeferOffThread => {
                    return Ok(fence::ImportStep::Deferred(acq.make_wait_step()));
                }
                fence::WaitStrategy::GpuWait if !self.native => {
                    fence::MetalFence::ensure_wgpu_strict_sync(queue)?;
                }
                fence::WaitStrategy::GpuWait => {}
            }
        }
        if let Buffer::IoSurface(iosurface) = &buffer.buffer {
            let wrap_raw = |metal: &objc2::runtime::ProtocolObject<dyn MTLDevice>| -> Result<wgpu::Texture, String> {
                // SAFETY: `size` is validated 1..=16384 in `PixelBuffer::info`.
                let descriptor = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                        MTLPixelFormat::RGBA8Unorm,
                        size[0] as usize,
                        size[1] as usize,
                        false,
                    )
                };
                descriptor.setUsage(MTLTextureUsage::ShaderRead);
                let texture = metal
                    .newTextureWithDescriptor_iosurface_plane(&descriptor, iosurface, 0)
                    .ok_or("Metal could not wrap IOSurface as RGBA8Unorm texture")?;
                let owner = PlaneOwner {
                    texture: None,
                    cache: None,
                    _buffer: buffer.clone(),
                    #[cfg(test)]
                    live_planes: self.live_planes.clone(),
                };
                #[cfg(test)]
                self.live_planes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let desc = pipeline::descriptor(size[0], size[1], wgpu::TextureFormat::Rgba8Unorm);
                #[cfg(feature = "metal-backend")]
                if self.native {
                    return Ok(rune_gpu::metal::texture_from_raw(texture, &desc, std::sync::Arc::new(owner)));
                }
                // SAFETY: `texture` was created on this Metal device over `iosurface` matching `desc`,
                // and `owner` keeps `PixelBuffer` (and its `IOSurfaceRef` + `on_release`) alive until dropped.
                let hal = unsafe {
                    wgpu::hal::metal::Device::texture_from_raw(
                        texture,
                        wgpu::TextureFormat::Rgba8Unorm,
                        MTLTextureType::Type2D,
                        1,
                        1,
                        wgpu::hal::CopyExtent { width: size[0], height: size[1], depth: 1 },
                        Some(Box::new(move || drop(owner))),
                    )
                };
                // SAFETY: the raw texture comes from this device and exactly matches `desc`.
                Ok(unsafe {
                    self.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal, &desc, wgpu::TextureUses::RESOURCE)
                })
            };
            let tex = if self.native {
                #[cfg(feature = "metal-backend")]
                {
                    let metal = rune_gpu::metal::raw_device(&self.device)
                        .ok_or("NativeSurface needs a native Metal device")?;
                    wrap_raw(metal)?
                }
                #[cfg(not(feature = "metal-backend"))]
                return Err("NativeSurface needs Metal backend".into());
            } else {
                // SAFETY: borrows the underlying `MTLDevice` without mutating HAL state.
                let metal = unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }
                    .ok_or("NativeSurface needs a Metal device")?;
                wrap_raw(metal.raw_device())?
            };
            return Ok(fence::ImportStep::Ready([tex.clone(), tex]));
        }
        let Buffer::CoreVideo(cv_buf) = &buffer.buffer else {
            unreachable!();
        };
        let plane = |index: usize, width: u32, height: u32, metal_format, format| -> Result<wgpu::Texture, String> {
            let mut raw = null_mut();
            check(
                // SAFETY: `self.cache` and `cv_buf` are live, `width`/`height`/`index` match `buffer.info()`, and `raw` is a valid out-pointer.
                unsafe {
                    CVMetalTextureCache::create_texture_from_image(
                        None,
                        &self.cache,
                        cv_buf,
                        None,
                        metal_format,
                        width as usize,
                        height as usize,
                        index,
                        NonNull::from(&mut raw),
                    )
                },
                "CVMetalTextureCacheCreateTextureFromImage (buffer must be IOSurface-backed)",
            )?;
            // SAFETY: `create_texture_from_image` returned 0 and transferred ownership of a retained `CVMetalTexture` in `raw`.
            let cv = unsafe { CFRetained::from_raw(NonNull::new(raw).ok_or("null CVMetalTexture")?) };
            let texture = CVMetalTextureGetTexture(&cv).ok_or("null MTLTexture")?;
            let owner = PlaneOwner {
                texture: Some(cv),
                cache: buffer.has_release().then(|| self.cache.clone()),
                _buffer: buffer.clone(),
                #[cfg(test)]
                live_planes: self.live_planes.clone(),
            };
            #[cfg(test)]
            self.live_planes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let desc = pipeline::descriptor(width, height, format);
            #[cfg(feature = "metal-backend")]
            if self.native {
                return Ok(rune_gpu::metal::texture_from_raw(texture, &desc, std::sync::Arc::new(owner)));
            }
            // SAFETY: `texture` comes from this Metal device's `CVMetalTextureCache` with matching format/dimensions,
            // and `owner` keeps the `CVMetalTexture` and `PixelBuffer` alive until dropped.
            let hal = unsafe {
                wgpu::hal::metal::Device::texture_from_raw(
                    texture,
                    format,
                    MTLTextureType::Type2D,
                    1,
                    1,
                    wgpu::hal::CopyExtent { width, height, depth: 1 },
                    Some(Box::new(move || drop(owner))),
                )
            };
            // SAFETY: the raw texture comes from this device's CV cache and exactly matches `desc`.
            Ok(unsafe {
                self.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal, &desc, wgpu::TextureUses::RESOURCE)
            })
        };
        let textures = match format {
            Format::Bgra => {
                let a = plane(0, size[0], size[1], MTLPixelFormat::BGRA8Unorm, wgpu::TextureFormat::Bgra8Unorm)?;
                [a.clone(), a]
            }
            Format::Rgba16Float => {
                let a = plane(0, size[0], size[1], MTLPixelFormat::RGBA16Float, wgpu::TextureFormat::Rgba16Float)?;
                [a.clone(), a]
            }
            Format::Nv12Video | Format::Nv12Full => [
                plane(0, size[0], size[1], MTLPixelFormat::R8Unorm, wgpu::TextureFormat::R8Unorm)?,
                plane(1, size[0] / 2, size[1] / 2, MTLPixelFormat::RG8Unorm, wgpu::TextureFormat::Rg8Unorm)?,
            ],
            Format::P010Video | Format::P010Full => {
                if !self.native && !self.device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
                    return Err(
                        "10-bit P010 import requires wgpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices".into(),
                    );
                }
                [
                    plane(0, size[0], size[1], MTLPixelFormat::R16Unorm, wgpu::TextureFormat::R16Unorm)?,
                    plane(1, size[0] / 2, size[1] / 2, MTLPixelFormat::RG16Unorm, wgpu::TextureFormat::Rg16Unorm)?,
                ]
            }
        };
        Ok(fence::ImportStep::Ready(textures))
    }
}
fn check(status: i32, operation: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("{operation}: CoreVideo status {status}")) }
}
fn cf_equal(value: &CFType, string: &CFString) -> bool {
    value == AsRef::<CFType>::as_ref(string)
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "macos_release_tests.rs"]
mod release_tests;
