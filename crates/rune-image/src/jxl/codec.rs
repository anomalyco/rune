//! Pure-Rust native JPEG XL decoder built on `jxl-oxide` and Rune's first-party ICC engine.
//!
//! Handles bare codestreams (`FF 0A`) and ISO-BMFF containers (`00 00 00 0C 4A 58 4C 20 ...`):
//! - Orientation is applied once inside `jxl-oxide`'s `Render::stream()`, never a second time
//!   from EXIF metadata.
//! - `ImageLimits` (`max_side`, `max_pixels`, `max_alloc`) are enforced in header preflight,
//!   right after `ImageHeader` initialization, and before allocating the final RGBA8 buffer, while
//!   `jxl-oxide`'s `AllocTracker` receives a working-plane budget sized for the validated pixel
//!   count so multi-megapixel photos (e.g. 12 MP under 256 MiB RGBA8) decode cleanly.
//! - Wide-gamut, linear, HDR, CMYK, and embedded-ICC images convert to sRGB in floating point via
//!   `jxl-oxide` + Rune's ICC engine; already-sRGB and sRGB-grey images take the fast path.
//! - Associated (premultiplied) alpha is unpremultiplied in f32 into straight-alpha sRGB RGBA8.
//! - Animated JPEG XL stops feeding once keyframe 0 is loaded and renders frame 0 (matching web).
#![forbid(unsafe_code)]

use jxl_oxide::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
use jxl_oxide::{
    AllocTracker, EnumColourEncoding, ImageStream, InitializeResult, JxlImage, JxlThreadPool,
    RenderingIntent,
};

use crate::icc::MAX_PROFILE_BYTES;
use crate::{ImageError, ImageLimits};

/// Chunk size fed to `jxl-oxide` while locating the header and keyframe 0.
const FEED_CHUNK: usize = 64 * 1024;
/// Scratch buffer length (divisible by 1, 2, 3, and 4) for streaming decoded pixels without
/// allocating an extra full-frame intermediate buffer or pre-zeroing the RGBA8 output.
pub(super) const STREAM_SCRATCH_SAMPLES: usize = 3072;

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError {
    ImageError(format!("JPEG XL: {msg}"))
}

#[cold]
#[inline(never)]
fn too_large() -> ImageError {
    ImageError("JPEG XL image exceeds pixel budget".into())
}

#[cold]
#[inline(never)]
fn jxl_err(e: Box<dyn std::error::Error + Send + Sync + 'static>) -> ImageError {
    ImageError(format!("JPEG XL: {e}"))
}

/// Decodes a JPEG XL image (or keyframe 0 of an animated JPEG XL) into straight-alpha sRGB RGBA8.
pub(super) fn decode_jxl(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    // 1. Preflight bare codestream / ISO-BMFF container dimensions against `limits`.
    let (header_w, header_h) = super::dimensions_with_limits(bytes, limits)?;
    let tracker = AllocTracker::with_limit(super::working_memory_budget(header_w, header_h));

    // 2. Parse the codestream header in chunks so oversized or invalid headers fail early without
    //    copying the full payload.
    let mut uninit = JxlImage::builder()
        .pool(JxlThreadPool::none())
        .alloc_tracker(tracker)
        .build_uninit();
    let mut pos = 0usize;
    let mut window = FEED_CHUNK;
    let mut image = loop {
        if pos >= bytes.len() {
            return Err(invalid("unexpected EOF before image header"));
        }
        let end = pos.saturating_add(window).min(bytes.len());
        let consumed = uninit.feed_bytes(&bytes[pos..end]).map_err(jxl_err)?;
        pos += consumed;
        match uninit.try_init().map_err(jxl_err)? {
            InitializeResult::NeedMoreData(next) => {
                uninit = next;
                if consumed == 0 {
                    if end >= bytes.len() {
                        return Err(invalid("unexpected EOF before image header"));
                    }
                    window = window.saturating_mul(2);
                }
            }
            InitializeResult::Initialized(img) => break img,
        }
    };

    // Re-check oriented dimensions declared in `ImageHeader` before feeding frame payloads.
    if !limits.fits(image.width(), image.height(), 4) {
        return Err(too_large());
    }
    image.set_cms(RuneCms);

    // 3. Configure output colour encoding to sRGB while keeping already-sRGB / sRGB-grey fast.
    let orig_has_black = image.pixel_format().has_black();
    let xyb_encoded = image.image_header().metadata.xyb_encoded;
    let is_icc_source = matches!(
        image.image_header().metadata.colour_encoding,
        ColourEncoding::IccProfile(_)
    );
    let mut fallback_icc: Option<Vec<u8>> = None;

    if is_icc_source {
        let icc_bytes = image.original_icc();
        let oversized_icc = icc_bytes.is_some_and(|icc| icc.len() > MAX_PROFILE_BYTES);
        if orig_has_black || xyb_encoded || !oversized_icc {
            if !orig_has_black && !xyb_encoded {
                fallback_icc = icc_bytes.map(|b| b.to_vec());
            }
            image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
        }
    } else if !is_already_srgb(&image.image_header().metadata.colour_encoding) {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    }

    // 4. Feed only until keyframe 0 is loaded (skips remaining frames of animated JPEG XL).
    window = FEED_CHUNK;
    while image.num_loaded_keyframes() == 0 && !image.is_loading_done() && pos < bytes.len() {
        let end = pos.saturating_add(window).min(bytes.len());
        let consumed = image.feed_bytes(&bytes[pos..end]).map_err(jxl_err)?;
        pos += consumed;
        if consumed == 0 {
            if end >= bytes.len() {
                break;
            }
            window = window.saturating_mul(2);
        }
    }
    if image.num_loaded_keyframes() == 0 {
        return Err(invalid("no complete frame decoded"));
    }

    // 5. Render keyframe 0 (orientation is applied inside `Render::stream()`).
    let render = match image.render_frame(0) {
        Ok(r) => r,
        Err(first_err) => {
            // If ICC conversion rejected a malformed embedded RGB/grey ICC profile on a non-XYB,
            // non-CMYK image, fall back to the untagged pixel values (matching `crate::icc`).
            if let Some(icc) = fallback_icc.as_deref()
                && image.request_icc(icc).is_ok()
            {
                image.render_frame(0).map_err(jxl_err)?
            } else {
                return Err(jxl_err(first_err));
            }
        }
    };

    let alpha_associated = image
        .image_header()
        .metadata
        .ec_info
        .iter()
        .find(|ec| ec.is_alpha())
        .and_then(|ec| ec.alpha_associated())
        .unwrap_or(false);

    let stream = render.stream();
    stream_to_rgba8(stream, alpha_associated, limits)
}

fn is_already_srgb(encoding: &ColourEncoding) -> bool {
    matches!(
        encoding,
        ColourEncoding::Enum(e)
            if e.white_point == WhitePoint::D65
                && e.tf == TransferFunction::Srgb
                && (e.colour_space == ColourSpace::Grey
                    || (e.colour_space == ColourSpace::Rgb && e.primaries == Primaries::Srgb))
    )
}

fn checked_rgba_bytes(w: u32, h: u32, limits: ImageLimits) -> Result<usize, ImageError> {
    if !limits.fits(w, h, 4) {
        return Err(too_large());
    }
    u64::from(w)
        .checked_mul(u64::from(h))
        .and_then(|px| px.checked_mul(4))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(too_large)
}

fn stream_to_rgba8(
    mut stream: ImageStream<'_>,
    alpha_associated: bool,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (w, h) = (stream.width(), stream.height());
    let channels = stream.channels();
    let rgba_len = checked_rgba_bytes(w, h, limits)?;

    let mut pixels = Vec::new();
    pixels.try_reserve_exact(rgba_len).map_err(|_| too_large())?;

    if alpha_associated && matches!(channels, 2 | 4) {
        let mut scratch = [0.0f32; STREAM_SCRATCH_SAMPLES];
        loop {
            let n = stream.write_to_buffer(&mut scratch);
            if n == 0 {
                break;
            }
            match channels {
                2 => {
                    for px in scratch[..n].as_chunks::<2>().0 {
                        let g = unpremultiply_sample(px[0], px[1]);
                        let a = f32_to_u8(px[1]);
                        pixels.extend_from_slice(&[g, g, g, a]);
                    }
                }
                4 => {
                    for px in scratch[..n].as_chunks::<4>().0 {
                        let a_f = px[3];
                        pixels.extend_from_slice(&[
                            unpremultiply_sample(px[0], a_f),
                            unpremultiply_sample(px[1], a_f),
                            unpremultiply_sample(px[2], a_f),
                            f32_to_u8(a_f),
                        ]);
                    }
                }
                _ => unreachable!(),
            }
        }
    } else {
        match channels {
            4 => read_rgba_stream(&mut pixels, rgba_len, |buf| stream.write_to_buffer(buf))?,
            3 => {
                let mut scratch = [0u8; STREAM_SCRATCH_SAMPLES];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for px in scratch[..n].as_chunks::<3>().0 {
                        pixels.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
            }
            2 => {
                let mut scratch = [0u8; STREAM_SCRATCH_SAMPLES];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for px in scratch[..n].as_chunks::<2>().0 {
                        pixels.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                    }
                }
            }
            1 => {
                let mut scratch = [0u8; STREAM_SCRATCH_SAMPLES];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for &g in &scratch[..n] {
                        pixels.extend_from_slice(&[g, g, g, 255]);
                    }
                }
            }
            _ => return Err(invalid("unsupported JPEG XL channel count")),
        }
    }

    if pixels.len() != rgba_len {
        return Err(invalid("incomplete pixel stream"));
    }
    Ok((w, h, pixels))
}

/// Streams an exact `rgba_len`-byte 4-channel RGBA8 frame into pre-reserved `pixels` via a fixed
/// stack scratch buffer so `pixels` is never pre-zeroed before filling.
pub(super) fn read_rgba_stream(
    pixels: &mut Vec<u8>,
    rgba_len: usize,
    mut write_chunk: impl FnMut(&mut [u8]) -> usize,
) -> Result<(), ImageError> {
    let mut scratch = [0u8; STREAM_SCRATCH_SAMPLES];
    while pixels.len() < rgba_len {
        let rem = (rgba_len - pixels.len()).min(scratch.len());
        let n = write_chunk(&mut scratch[..rem]);
        if n == 0 || n > rem {
            break;
        }
        pixels.extend_from_slice(&scratch[..n]);
    }
    if pixels.len() != rgba_len || write_chunk(&mut [0u8; 4]) != 0 {
        return Err(invalid("incomplete RGBA pixel stream"));
    }
    Ok(())
}

#[inline]
fn f32_to_u8(v: f32) -> u8 {
    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[inline]
fn unpremultiply_sample(c: f32, a: f32) -> u8 {
    if a <= 0.0 {
        0
    } else if a >= 1.0 {
        f32_to_u8(c)
    } else {
        f32_to_u8(c / a)
    }
}

struct RuneCms;

struct RuneJxlTransform(crate::icc::transform::F32Transform);

impl jxl_oxide::ColorManagementSystem for RuneCms {
    fn prepare_transform(
        &self,
        from_icc: &[u8],
        to_icc: &[u8],
        intent: RenderingIntent,
    ) -> Result<
        Box<dyn jxl_oxide::PreparedTransform>,
        Box<dyn std::error::Error + Send + Sync + 'static>,
    > {
        let mapped = match intent {
            RenderingIntent::Perceptual => crate::icc::parse::Intent::Perceptual,
            RenderingIntent::Relative => crate::icc::parse::Intent::RelativeColorimetric,
            RenderingIntent::Saturation => crate::icc::parse::Intent::Saturation,
            RenderingIntent::Absolute => crate::icc::parse::Intent::AbsoluteColorimetric,
        };
        let compiled = crate::icc::compile_f32_transform(from_icc, to_icc, mapped)
            .ok_or_else(|| ImageError("unsupported or malformed ICC profile".into()))?;
        Ok(Box::new(RuneJxlTransform(compiled)))
    }
}

impl jxl_oxide::PreparedTransform for RuneJxlTransform {
    fn num_input_channels(&self) -> usize {
        self.0.num_input_channels()
    }

    fn num_output_channels(&self) -> usize {
        self.0.num_output_channels()
    }

    fn transform(
        &self,
        channels: &mut [&mut [f32]],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        self.0.transform_planar(channels);
        Ok(())
    }
}
