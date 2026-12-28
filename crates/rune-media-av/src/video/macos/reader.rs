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
use crate::video::virtual_plan::{
    DrawnCap, SampleStream, SequentialDecoder, TimedSample, copy_strided_bgra,
};
use crate::video::{MediaSource, VirtualFrameRequest, VirtualPicture};
use rune_objc::av_foundation::{
    AVAssetImageGenerator, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput,
    AVAssetTrack, AVMediaTypeVideo, AVURLAsset,
};
use rune_objc::cf::{CFBoolean, CFData, CFDictionary, CFEqual, CFNumber, CfRef};
use rune_objc::core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use rune_objc::core_media::CMTimeRange;
use rune_objc::core_video::{
    CVAttachmentMode, CVImageBuffer, CVPixelBuffer, CVPixelBufferLockFlags,
    kCVImageBufferAlphaChannelMode_PremultipliedAlpha, kCVImageBufferAlphaChannelModeKey,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_32BGRA,
};
use rune_objc::foundation::NSDictionary;
use rune_objc::{Retained, autoreleasepool};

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
        autoreleasepool(|| {
            self.reader.cancel_reading();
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
        autoreleasepool(|| {
            let reader = AVAssetReader::with_asset(asset).map_err(|e| {
                e.map_or_else(|| "AVAssetReader failed".to_owned(), |e| e.localized_description().to_string())
            })?;
            if start > 0.0 {
                let range = CMTimeRange::new(asset::cm(start), asset::positive_infinity());
                // SAFETY: `reader` is in `AVAssetReaderStatus::Unknown` prior to `start_reading`.
                unsafe { reader.set_time_range(range) };
            }
            let settings_cf = build_output_settings(scale_to);
            // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference
            // does not outlive `settings_cf`.
            let settings = unsafe { &*settings_cf.as_ptr().cast::<NSDictionary>() };
            // SAFETY: `track` belongs to `asset` and `settings` is a valid pixel-buffer dictionary.
            let output = unsafe {
                AVAssetReaderTrackOutput::with_track_output_settings(track, Some(settings))
            };
            // SAFETY: `output` is not yet attached to a started reader; we never mutate samples in place.
            unsafe { output.set_always_copies_sample_data(false) };
            if !reader.can_add_output(&output) {
                return Err("AVAssetReader cannot add video track output".into());
            }
            // SAFETY: verified by `can_add_output` above before `start_reading`.
            unsafe { reader.add_output(&output) };
            // SAFETY: `reader` is configured with `output` and has not started yet.
            if !unsafe { reader.start_reading() } {
                let msg = reader.error().map_or_else(
                    || "AVAssetReader failed to start reading".into(),
                    |e| e.localized_description().to_string(),
                );
                return Err(msg);
            }
            Ok(Self { output, reader })
        })
    }
}

impl SampleStream<ReaderFrame> for AvReaderStream {
    fn next_sample(&mut self) -> Result<Option<TimedSample<ReaderFrame>>, String> {
        autoreleasepool(|| loop {
            // SAFETY: `self.output` is attached to the started `self.reader` under `shared.native`.
            let Some(sample) = (unsafe { self.output.copy_next_sample_buffer() }) else {
                if self.reader.status() == AVAssetReaderStatus::Failed {
                    let msg = self.reader.error().map_or_else(
                        || "AVAssetReader failed".into(),
                        |e| e.localized_description().to_string(),
                    );
                    return Err(msg);
                }
                return Ok(None);
            };
            // Skip marker-only buffers (`num_samples == 0`) or buffers without a decoded pixel buffer.
            if sample.num_samples() == 0 {
                continue;
            }
            let Some(cv_buf) = sample.pixel_buffer() else {
                continue;
            };
            let pts_cm = sample.presentation_time_stamp();
            let pts = if asset::is_numeric(pts_cm) {
                asset::seconds(pts_cm).max(0.0)
            } else {
                0.0
            };
            let dur_cm = sample.duration();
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
    pub(super) fn new(stream_asset: StreamAsset, source: &MediaSource) -> Result<Self, String> {
        autoreleasepool(|| {
            let (asset, stream) = stream_asset.into_parts();
            // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
            let video = unsafe { AVMediaTypeVideo };
            if video.is_null() {
                return Err("AVMediaTypeVideo unavailable".into());
            }
            // SAFETY: `asset` is a live `AVURLAsset` and `video` is the non-null static video media type.
            let track = unsafe { asset::first_track(&asset, video) }
                .ok_or("no playable video track")?;
            let raw = track.natural_size();
            let t = track.preferred_transform();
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
        autoreleasepool(|| {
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

fn build_output_settings(scale_to: Option<(u32, u32)>) -> CfRef<CFDictionary> {
    // SAFETY: empty key/value slices contain no invalid CoreFoundation pointers.
    let empty = unsafe { CFDictionary::from_pairs(&[], &[]) };
    let format = CFNumber::from_i32(kCVPixelFormatType_32BGRA as i32);
    let metal = CFBoolean::from_bool(true);
    match scale_to {
        Some((w, h)) => {
            let width = CFNumber::from_i32(w as i32);
            let height = CFNumber::from_i32(h as i32);
            // SAFETY: all `kCVPixelBuffer*` keys are immutable static `CFStringRef` constants and
            // all values are live CF objects for the duration of `from_pairs`.
            unsafe {
                CFDictionary::from_pairs(
                    &[
                        kCVPixelBufferPixelFormatTypeKey.cast(),
                        kCVPixelBufferWidthKey.cast(),
                        kCVPixelBufferHeightKey.cast(),
                        kCVPixelBufferIOSurfacePropertiesKey.cast(),
                        kCVPixelBufferMetalCompatibilityKey.cast(),
                    ],
                    &[
                        format.as_type_ref(),
                        width.as_type_ref(),
                        height.as_type_ref(),
                        empty.as_type_ref(),
                        metal.as_type_ref(),
                    ],
                )
            }
        }
        None => {
            // SAFETY: all `kCVPixelBuffer*` keys are immutable static `CFStringRef` constants and
            // all values are live CF objects for the duration of `from_pairs`.
            unsafe {
                CFDictionary::from_pairs(
                    &[
                        kCVPixelBufferPixelFormatTypeKey.cast(),
                        kCVPixelBufferIOSurfacePropertiesKey.cast(),
                        kCVPixelBufferMetalCompatibilityKey.cast(),
                    ],
                    &[
                        format.as_type_ref(),
                        empty.as_type_ref(),
                        metal.as_type_ref(),
                    ],
                )
            }
        }
    }
}

fn cv_buffer_to_frame(cv_buf: CfRef<CVPixelBuffer>) -> Result<ReaderFrame, String> {
    if cv_buf.iosurface().is_some() {
        return PixelBuffer::new(cv_buf).map(ReaderFrame::PixelBuffer);
    }
    copy_bgra_bytes(&cv_buf).map(ReaderFrame::Bytes)
}

struct ReadOnlyPixelLock<'a>(&'a CVPixelBuffer);

impl Drop for ReadOnlyPixelLock<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.0` was successfully locked with `ReadOnly` when `ReadOnlyPixelLock` was built.
        unsafe {
            let _ = self.0.unlock_base_address(CVPixelBufferLockFlags::ReadOnly);
        }
    }
}

fn copy_bgra_bytes(buf: &CVPixelBuffer) -> Result<SharedBytes, String> {
    // SAFETY: `buf` is a live `CVPixelBuffer`; read-only lock is balanced by `ReadOnlyPixelLock`.
    let status = unsafe { buf.lock_base_address(CVPixelBufferLockFlags::ReadOnly) };
    if status != 0 {
        return Err(format!("CVPixelBufferLockBaseAddress failed ({status})"));
    }
    let lock = ReadOnlyPixelLock(buf);
    let w = buf.width();
    let h = buf.height();
    let stride = buf.bytes_per_row();
    // SAFETY: `buf` is currently locked via `lock_base_address` until `drop(lock)`.
    let base = unsafe { buf.base_address() };
    // SAFETY: `buf` stays locked read-only until `drop(lock)`; CoreVideo guarantees active BGRA
    // pixel bytes `[y * stride .. y * stride + w * 4]` are initialized and readable for `0..h`.
    let (layout, mut out) = unsafe { copy_strided_bgra(base.cast::<u8>().cast_const(), w, h, stride) }?;
    drop(lock);
    if let Some(src_space) = buffer_color_space(buf)
        && !is_srgb_space(&src_space)
    {
        return convert_bgra_with_color_space(w, h, layout.row_bytes, &out, &src_space)
            .map(SharedBytes::from_byte_frame);
    }
    if is_premultiplied_alpha(buf) {
        asset::unpremultiply_bgra(&mut out);
    }
    Ok(SharedBytes {
        width: layout.width,
        height: layout.height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [out, Vec::new()],
    })
}

fn is_premultiplied_alpha(buf: &CVPixelBuffer) -> bool {
    // SAFETY: `buf` is a live `CVPixelBuffer`, and `kCVImageBufferAlphaChannelModeKey` and
    // `kCVImageBufferAlphaChannelMode_PremultipliedAlpha` are immutable static `CFStringRef`s.
    unsafe {
        let premul = kCVImageBufferAlphaChannelMode_PremultipliedAlpha;
        !premul.is_null()
            && buf
                .copy_attachment(kCVImageBufferAlphaChannelModeKey, None)
                .is_some_and(|v| CFEqual(std::ptr::from_ref(&*v).cast(), premul.cast()) != 0)
    }
}

fn buffer_color_space(buf: &CVPixelBuffer) -> Option<CfRef<CGColorSpace>> {
    #[cfg(target_os = "macos")]
    if let Some(space) = buf.color_space() {
        return Some(space);
    }
    let attachments = buf.copy_attachments(CVAttachmentMode::ShouldPropagate)?;
    // SAFETY: `attachments` was obtained directly from `CVBufferCopyAttachments` on `buf`.
    unsafe { CVImageBuffer::create_color_space_from_attachments(&attachments) }
}

fn is_srgb_space(space: &CGColorSpace) -> bool {
    // SAFETY: `kCGColorSpaceSRGB` is an immutable static CoreGraphics `CFStringRef` constant.
    let srgb_name = unsafe { kCGColorSpaceSRGB };
    !srgb_name.is_null()
        && space.name().is_some_and(|name| {
            // SAFETY: both `name` and non-null `srgb_name` are valid `CFString` objects.
            unsafe { CFEqual(name.as_type_ref(), srgb_name.cast()) != 0 }
        })
}

fn convert_bgra_with_color_space(
    w: usize,
    h: usize,
    row_bytes: usize,
    raw: &[u8],
    src_space: &CGColorSpace,
) -> Result<ByteFrame, String> {
    if isize::try_from(raw.len()).is_err() {
        return Err("BGRA buffer length overflow".into());
    }
    let cf_data = CFData::from_bytes(raw);
    let provider = CGDataProvider::with_cf_data(&cf_data)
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
