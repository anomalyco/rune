//! Sequential headless/virtual-clock video decoding on macOS via `AVAssetReader`.
//!
//! Keeps one `AVAssetReader` + `AVAssetReaderTrackOutput` positioned at the virtual clock so
//! frame-by-frame playback decodes a single frame forward instead of re-decoding from the
//! preceding keyframe on every frame. Decodes at the surface's grow-only drawn pixel size into an
//! IOSurface-backed `CVPixelBuffer` (zero-copy into Metal), falling back cleanly to a
//! drawn-size-capped `AVAssetImageGenerator` for non-local URLs or assets `AVAssetReader` cannot
//! read.

#![allow(unsafe_code)]

use super::asset;
use super::stream::{StreamAsset, StreamHandle};
use crate::native_surface::macos::PixelBuffer;
use crate::native_surface::{ByteFrame, ColorInfo, Format, Orient};
use crate::video::virtual_plan::{DrawnCap, SampleStream, SequentialDecoder, TimedSample};
use crate::video::{MediaSource, VirtualFrameRequest, VirtualPicture};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAssetImageGenerator, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput,
    AVAssetTrack, AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_core_media::CMTimeRange;
#[cfg(target_os = "macos")]
use objc2_core_video::CVImageBufferGetColorSpace;
use objc2_core_video::{
    CVAttachmentMode, CVImageBufferCreateColorSpaceFromAttachments,
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetIOSurface, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSDictionary, NSString};

/// Frame payload cached inside [`SequentialDecoder`] (a zero-copy `PixelBuffer` on the fast path,
/// or CPU BGRA bytes if CoreVideo returned a non-IOSurface buffer).
#[derive(Clone)]
enum ReaderFrame {
    PixelBuffer(PixelBuffer),
    Bytes(SharedBytes),
}

#[derive(Clone)]
struct SharedBytes {
    width: u32,
    height: u32,
    format: Format,
    color: ColorInfo,
    planes: [Vec<u8>; 2],
}

impl SharedBytes {
    fn from_byte_frame(frame: ByteFrame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            format: frame.format,
            color: frame.color,
            planes: frame.planes,
        }
    }

    fn into_byte_frame(self) -> ByteFrame {
        ByteFrame {
            width: self.width,
            height: self.height,
            format: self.format,
            color: self.color,
            planes: self.planes,
        }
    }
}

/// Active `AVAssetReader` + `AVAssetReaderTrackOutput` pair for sequential forward reads.
struct AvReaderStream {
    /// Drops before `reader` so no output outlives its reader.
    output: Retained<AVAssetReaderTrackOutput>,
    reader: Retained<AVAssetReader>,
}

impl Drop for AvReaderStream {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            // SAFETY: `self.reader` is uniquely owned here and no `copyNextSampleBuffer` is running.
            unsafe { self.reader.cancelReading() };
        });
    }
}

impl AvReaderStream {
    fn open(
        asset: &AVURLAsset,
        track: &AVAssetTrack,
        start: f64,
        scale_to: Option<(u32, u32)>,
    ) -> Result<Self, String> {
        autoreleasepool(|_| {
            // SAFETY: `asset` is a live `AVURLAsset` (subclass of `AVAsset`).
            let reader = unsafe { AVAssetReader::assetReaderWithAsset_error(asset) }
                .map_err(|e| e.localizedDescription().to_string())?;
            if start > 0.0 {
                // SAFETY: `cm(start)` and `positive_infinity()` are valid epoch-0 `CMTime` values.
                let range = unsafe { CMTimeRange::new(asset::cm(start), asset::positive_infinity()) };
                // SAFETY: `reader` is in `AVAssetReaderStatus::Unknown` prior to `startReading`.
                unsafe { reader.setTimeRange(range) };
            }
            let settings_cf = build_output_settings(scale_to);
            // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference
            // does not outlive `settings_cf`.
            let settings = unsafe {
                &*(CFRetained::as_ptr(&settings_cf).as_ptr()
                    as *const NSDictionary<NSString, AnyObject>)
            };
            // SAFETY: `track` belongs to `asset` and `settings` is a valid pixel-buffer dictionary.
            let output = unsafe {
                AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                    track,
                    Some(settings),
                )
            };
            // SAFETY: `output` is not yet attached to a started reader; we never mutate samples in place.
            unsafe { output.setAlwaysCopiesSampleData(false) };
            // SAFETY: `reader` is in `AVAssetReaderStatus::Unknown` and `output` reads `asset`'s track.
            if !unsafe { reader.canAddOutput(&output) } {
                return Err("AVAssetReader cannot add video track output".into());
            }
            // SAFETY: verified by `canAddOutput` above before `startReading`.
            unsafe { reader.addOutput(&output) };
            // SAFETY: `reader` is configured with `output` and has not started yet.
            if !unsafe { reader.startReading() } {
                // SAFETY: `reader` is live after `startReading` returned false.
                let msg = unsafe { reader.error() }.map_or_else(
                    || "AVAssetReader failed to start reading".into(),
                    |e| e.localizedDescription().to_string(),
                );
                return Err(msg);
            }
            Ok(Self { output, reader })
        })
    }
}

impl SampleStream<ReaderFrame> for AvReaderStream {
    fn next_sample(&mut self) -> Result<Option<TimedSample<ReaderFrame>>, String> {
        autoreleasepool(|_| loop {
            // SAFETY: `self.output` is attached to the started `self.reader` under `shared.native`.
            let Some(sample) = (unsafe { self.output.copyNextSampleBuffer() }) else {
                // SAFETY: `self.reader` is live.
                let status = unsafe { self.reader.status() };
                if status == AVAssetReaderStatus::Failed {
                    // SAFETY: `self.reader` is live in `Failed` status.
                    let msg = unsafe { self.reader.error() }.map_or_else(
                        || "AVAssetReader failed".into(),
                        |e| e.localizedDescription().to_string(),
                    );
                    return Err(msg);
                }
                return Ok(None);
            };
            // Skip marker-only buffers (`num_samples == 0`) or buffers without a decoded image.
            // SAFETY: `sample` is a live `CMSampleBuffer`.
            if unsafe { sample.num_samples() } == 0 {
                continue;
            }
            // SAFETY: `sample` is a live `CMSampleBuffer`; `image_buffer` retains the `CVPixelBuffer`.
            let Some(cv_buf) = (unsafe { sample.image_buffer() }) else {
                continue;
            };
            // SAFETY: `sample` is a live `CMSampleBuffer`.
            let pts_cm = unsafe { sample.presentation_time_stamp() };
            let pts = if asset::is_numeric(pts_cm) {
                asset::seconds(pts_cm).max(0.0)
            } else {
                0.0
            };
            // SAFETY: `sample` is a live `CMSampleBuffer`.
            let dur_cm = unsafe { sample.duration() };
            let end = asset::is_numeric(dur_cm)
                .then(|| asset::seconds(dur_cm))
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(|d| pts + d);
            let frame = cv_buffer_to_frame(cv_buf)?;
            return Ok(Some(TimedSample { pts, end, frame }));
        })
    }
}

/// Headless/virtual-clock macOS video decoder session held on `Native`.
///
/// Field drop order is deliberate: `sequential` and `generator` release before `track` and `asset`,
/// and `_stream` drops last so an in-memory `AVAssetResourceLoader` delegate stays alive for the
/// entire life of `asset`.
pub(super) struct VirtualReader {
    sequential: SequentialDecoder<ReaderFrame, AvReaderStream>,
    generator: Option<Retained<AVAssetImageGenerator>>,
    track: Retained<AVAssetTrack>,
    asset: Retained<AVURLAsset>,
    natural_raw: (u32, u32),
    orient: Orient,
    reader_unsupported: bool,
    fallback_cap: DrawnCap,
    _stream: Option<StreamHandle>,
}

impl VirtualReader {
    #[allow(deprecated)] // Synchronous track query matches `asset::meta` on headless runs.
    pub(super) fn new(stream_asset: StreamAsset, source: &MediaSource) -> Result<Self, String> {
        autoreleasepool(|_| {
            let (asset, stream) = stream_asset.into_parts();
            // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation string constant.
            let video = unsafe { AVMediaTypeVideo }.ok_or("AVMediaTypeVideo unavailable")?;
            // SAFETY: `asset` is a live `AVURLAsset` and `video` is the static video media type.
            let track = unsafe { asset.tracksWithMediaType(video) }
                .firstObject()
                .ok_or("no playable video track")?;
            // SAFETY: `track` is a live `AVAssetTrack` retained from `tracksWithMediaType`.
            let raw = unsafe { track.naturalSize() };
            // SAFETY: `track` is a live `AVAssetTrack` retained from `tracksWithMediaType`.
            let t = unsafe { track.preferredTransform() };
            let raw_w = raw.width.abs().round();
            let raw_h = raw.height.abs().round();
            if raw_w < 1.0 || raw_h < 1.0 {
                return Err("video track has no size".into());
            }
            let orient = Orient::from_transform(t.a, t.b, t.c, t.d);
            // `AVAssetReader` only reads locally backed assets; skip straight to the drawn-size
            // generator for remote HTTP/HTTPS URLs.
            let reader_unsupported = matches!(source, MediaSource::Url(u) if !is_file_url(u));
            Ok(Self {
                sequential: SequentialDecoder::new(),
                generator: None,
                track,
                asset,
                natural_raw: (raw_w as u32, raw_h as u32),
                orient,
                reader_unsupported,
                fallback_cap: DrawnCap::default(),
                _stream: stream,
            })
        })
    }

    #[cfg(test)]
    pub(super) fn uses_sequential(&self) -> bool {
        !self.reader_unsupported && self.generator.is_none()
    }

    pub(super) fn decode(
        &mut self,
        req: VirtualFrameRequest,
    ) -> Result<(VirtualPicture, f64), String> {
        autoreleasepool(|_| {
            if !self.reader_unsupported {
                match self.decode_with_reader(req) {
                    Ok(decoded) => return Ok(decoded),
                    Err(_) => {
                        self.sequential.reset_stream();
                        self.reader_unsupported = true;
                    }
                }
            }
            self.decode_with_generator(req.at, req.drawn_px)
        })
    }

    fn decode_with_reader(
        &mut self,
        req: VirtualFrameRequest,
    ) -> Result<(VirtualPicture, f64), String> {
        let natural = self.natural_raw;
        let asset = &self.asset;
        let track = &self.track;
        let orient = self.orient;
        let (frame, pts) = self.sequential.decode(
            natural,
            req.at,
            req.frame_step,
            req.drawn_px,
            |start, target_size| {
                let scale_to = (target_size != natural).then_some(target_size);
                AvReaderStream::open(asset, track, start, scale_to)
            },
        )?;
        let picture = match frame {
            ReaderFrame::PixelBuffer(buffer) => VirtualPicture::PixelBuffer { buffer, orient },
            ReaderFrame::Bytes(bytes) => VirtualPicture::Bytes {
                frame: bytes.into_byte_frame(),
                orient,
            },
        };
        Ok((picture, pts))
    }

    fn decode_with_generator(
        &mut self,
        at: f64,
        drawn_px: Option<(u32, u32)>,
    ) -> Result<(VirtualPicture, f64), String> {
        let (_, reconfigured) = self.fallback_cap.resolve(self.natural_raw, drawn_px);
        if self.generator.is_none() || reconfigured {
            let natural_max = self.natural_raw.0.max(self.natural_raw.1);
            let max_opt = self
                .fallback_cap
                .max_side()
                .filter(|&m| m < natural_max)
                .map(f64::from);
            self.generator = Some(asset::generator(&self.asset, max_opt));
        }
        let generator = self.generator.as_ref().unwrap();
        let (frame, pts) = asset::image(generator, at)?;
        Ok((VirtualPicture::Bytes { frame, orient: Orient::UP }, pts))
    }
}

fn is_file_url(url: &str) -> bool {
    url.as_bytes()
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"file:"))
}

fn build_output_settings(scale_to: Option<(u32, u32)>) -> CFRetained<CFDictionary<CFString, CFType>> {
    let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let format = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
    let metal = CFBoolean::new(true);
    match scale_to {
        Some((w, h)) => {
            let width = CFNumber::new_i32(w as i32);
            let height = CFNumber::new_i32(h as i32);
            // SAFETY: all `kCVPixelBuffer*` keys are immutable static `CFString` constants and
            // all values are live `CFType` objects for the duration of `from_slices`.
            unsafe {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCVPixelBufferPixelFormatTypeKey,
                        kCVPixelBufferWidthKey,
                        kCVPixelBufferHeightKey,
                        kCVPixelBufferIOSurfacePropertiesKey,
                        kCVPixelBufferMetalCompatibilityKey,
                    ],
                    &[
                        format.as_ref(),
                        width.as_ref(),
                        height.as_ref(),
                        AsRef::<CFType>::as_ref(&*empty),
                        metal.as_ref(),
                    ],
                )
            }
        }
        None => {
            // SAFETY: all `kCVPixelBuffer*` keys are immutable static `CFString` constants and
            // all values are live `CFType` objects for the duration of `from_slices`.
            unsafe {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCVPixelBufferPixelFormatTypeKey,
                        kCVPixelBufferIOSurfacePropertiesKey,
                        kCVPixelBufferMetalCompatibilityKey,
                    ],
                    &[
                        format.as_ref(),
                        AsRef::<CFType>::as_ref(&*empty),
                        metal.as_ref(),
                    ],
                )
            }
        }
    }
}

fn cv_buffer_to_frame(cv_buf: CFRetained<CVPixelBuffer>) -> Result<ReaderFrame, String> {
    if CVPixelBufferGetIOSurface(Some(&cv_buf)).is_some() {
        return PixelBuffer::new(cv_buf).map(ReaderFrame::PixelBuffer);
    }
    copy_bgra_bytes(&cv_buf).map(ReaderFrame::Bytes)
}

struct ReadOnlyPixelLock<'a>(&'a CVPixelBuffer);

impl Drop for ReadOnlyPixelLock<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.0` was successfully locked with `ReadOnly` when `ReadOnlyPixelLock` was built.
        unsafe {
            CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly);
        }
    }
}

fn copy_bgra_bytes(buf: &CVPixelBuffer) -> Result<SharedBytes, String> {
    // SAFETY: `buf` is a live `CVPixelBuffer`; read-only lock is balanced by `ReadOnlyPixelLock`.
    let status = unsafe { CVPixelBufferLockBaseAddress(buf, CVPixelBufferLockFlags::ReadOnly) };
    if status != 0 {
        return Err(format!("CVPixelBufferLockBaseAddress failed ({status})"));
    }
    let lock = ReadOnlyPixelLock(buf);
    let w = CVPixelBufferGetWidth(buf);
    let h = CVPixelBufferGetHeight(buf);
    let stride = CVPixelBufferGetBytesPerRow(buf);
    let base = CVPixelBufferGetBaseAddress(buf);
    let row_bytes = w.checked_mul(4).ok_or("BGRA row width overflow")?;
    if w == 0 || h == 0 || base.is_null() || stride < row_bytes {
        return Err("decoded an empty or invalid CVPixelBuffer".into());
    }
    let total = row_bytes.checked_mul(h).ok_or("BGRA buffer size overflow")?;
    let mut out = vec![0u8; total];
    // SAFETY: `buf` is locked read-only for `h` rows of `stride >= row_bytes` bytes starting at `base`.
    let src = unsafe { std::slice::from_raw_parts(base.cast::<u8>(), stride * h) };
    if stride == row_bytes {
        out.copy_from_slice(&src[..total]);
    } else {
        for y in 0..h {
            out[y * row_bytes..(y + 1) * row_bytes]
                .copy_from_slice(&src[y * stride..y * stride + row_bytes]);
        }
    }
    drop(lock);
    if let Some(src_space) = buffer_color_space(buf)
        && !is_srgb_space(&src_space)
    {
        return convert_bgra_with_color_space(w, h, row_bytes, &out, &src_space)
            .map(SharedBytes::from_byte_frame);
    }
    Ok(SharedBytes {
        width: w as u32,
        height: h as u32,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [out, Vec::new()],
    })
}

fn buffer_color_space(buf: &CVPixelBuffer) -> Option<CFRetained<CGColorSpace>> {
    #[cfg(target_os = "macos")]
    if let Some(space) = CVImageBufferGetColorSpace(buf) {
        return Some(space);
    }
    let attachments = buf.attachments(CVAttachmentMode::ShouldPropagate)?;
    // SAFETY: `attachments` was obtained directly from `CVBufferCopyAttachments` on `buf`.
    unsafe { CVImageBufferCreateColorSpaceFromAttachments(&attachments) }
}

fn is_srgb_space(space: &CGColorSpace) -> bool {
    // SAFETY: `kCGColorSpaceSRGB` is an immutable static CoreGraphics `CFString` constant.
    let srgb_name = unsafe { kCGColorSpaceSRGB };
    CGColorSpace::name(Some(space))
        .is_some_and(|name| AsRef::<CFType>::as_ref(&*name) == AsRef::<CFType>::as_ref(srgb_name))
}

fn convert_bgra_with_color_space(
    w: usize,
    h: usize,
    row_bytes: usize,
    raw: &[u8],
    src_space: &CGColorSpace,
) -> Result<ByteFrame, String> {
    let len = isize::try_from(raw.len()).map_err(|_| "BGRA buffer length overflow")?;
    // SAFETY: `raw` is valid for `len` bytes; `CFData::new` copies them into an owned `CFData`.
    let cf_data = unsafe { CFData::new(None, raw.as_ptr(), len) }
        .ok_or("CFDataCreate failed for BGRA frame")?;
    let provider = CGDataProvider::with_cf_data(Some(&cf_data))
        .ok_or("CGDataProviderCreateWithCFData failed")?;
    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );
    // SAFETY: `provider` owns `cf_data` of size `row_bytes * h`; `decode` is null for default decoding.
    let cg = unsafe {
        CGImage::new(
            w,
            h,
            8,
            32,
            row_bytes,
            Some(src_space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or("CGImageCreate failed for BGRA frame")?;
    asset::bgra(&cg)
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
