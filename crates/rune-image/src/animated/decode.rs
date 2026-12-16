//! Rust decoding of animated GIF, WebP and PNG (APNG) into eager frames, or frame 0 plus a
//! streamed `StreamMotion` on native, using first-party format crates (`rune-codecs`, `rune-webp`)
//! without `dep:image`.

use std::sync::Arc;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::StreamMotion;
use super::frames::{CodecFrames, RawAnimFrame};
use super::{AnimatedDecode, BUDGET, Kind, Motion, eager_frame_bytes, fits_eager_budget, scan};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::Mip;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::mips::{build_mip0_owned_alive, mip_chain_eager};
use crate::mips::{maybe_downsample_rgba_with_max_source, mip_chain_from_owned_alive};
use crate::{ColorGamut, Decoded, ImageError, ImageLimits, MipChain, icc, scaled_dimensions};

fn sniff(bytes: &[u8]) -> Option<Kind> {
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
    if bytes.starts_with(b"GIF8") {
        return Some(Kind::Gif);
    }
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(Kind::WebP);
    }
    #[cfg(feature = "png")]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(Kind::Png);
    }
    None
}

/// Opens a fresh [`CodecFrames`] decoder over shared encoded bytes, returning the canvas size.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn open_frames(
    kind: Kind,
    bytes: Arc<[u8]>,
    limits: ImageLimits,
    scaled: bool,
) -> Result<(CodecFrames, (u32, u32)), ImageError> {
    #[allow(unreachable_patterns)]
    match kind {
        #[cfg(feature = "gif")]
        Kind::Gif => {
            let (frames, size, _, _) = super::frames::GifFrames::open(bytes, limits, scaled)?;
            Ok((CodecFrames::Gif(frames), size))
        }
        #[cfg(feature = "webp")]
        Kind::WebP => {
            let Some((frames, size, _, _, _)) = super::frames::WebPFrames::open(bytes, limits, scaled)? else {
                return Err(ImageError("WebP image is not animated".into()));
            };
            Ok((CodecFrames::WebP(frames), size))
        }
        #[cfg(feature = "png")]
        Kind::Png => {
            let Some((frames, size, _, _, _)) = super::frames::ApngFrames::open(bytes, limits, scaled)? else {
                return Err(ImageError("PNG image is not animated".into()));
            };
            Ok((CodecFrames::Apng(frames), size))
        }
        _ => {
            let _ = (bytes, limits, scaled);
            Err(ImageError("animated image codec is disabled".into()))
        }
    }
}

/// Converts ICC, optionally downsamples to `max_px`, and builds a linear-premultiplied mip chain.
fn decode_frame_chain(
    mut frame: RawAnimFrame,
    transform: Option<&icc::Transform>,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<MipChain, ImageError> {
    if let Some(transform) = transform {
        transform.apply_rgba(&mut frame.rgba);
    }
    let max_source_side = if max_px.is_some() { limits.max_source_side() } else { limits.max_side() };
    let (w, h, raw) = maybe_downsample_rgba_with_max_source(
        frame.width,
        frame.height,
        frame.rgba,
        max_px,
        max_source_side,
    )?;
    Ok(mip_chain_from_owned_alive(w, h, raw, None, ColorGamut::Srgb, limits.mips(), &|| true).expect("always alive")?.mips)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn decode_frame_mips(
    mut frame: RawAnimFrame,
    transform: Option<&icc::Transform>,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<Vec<Mip>, ImageError> {
    if let Some(transform) = transform {
        transform.apply_rgba(&mut frame.rgba);
    }
    let max_source_side = if max_px.is_some() { limits.max_source_side() } else { limits.max_side() };
    let (w, h, raw) = maybe_downsample_rgba_with_max_source(
        frame.width,
        frame.height,
        frame.rgba,
        max_px,
        max_source_side,
    )?;
    if !limits.mips() {
        let (mip0, _) = build_mip0_owned_alive(w, h, raw, &|| true).expect("always alive")?;
        return Ok(vec![mip0]);
    }
    mip_chain_eager(w, h, &raw)
}

/// Outcome of attempting to decode only frame 0 of an animated image as straight-alpha RGBA8.
pub(crate) enum AnimatedFirstFrame {
    /// Bytes are not an animated format (or are a still WebP / non-APNG PNG); decode as still.
    NotAnimated,
    /// Decoded composited frame 0 as straight-alpha RGBA8 with its preserved [`ColorGamut`],
    /// or failed with a definitive budget/codec error.
    Done(Result<(u32, u32, Vec<u8>, ColorGamut), ImageError>),
}

/// Decodes only composited frame 0 of an animated GIF, animated WebP, or APNG into straight-alpha
/// RGBA8 without building a premultiplied mip chain or decoding later frames.
pub(crate) fn decode_first_frame_rgba(bytes: &[u8], limits: ImageLimits) -> AnimatedFirstFrame {
    let Some(kind) = sniff(bytes) else { return AnimatedFirstFrame::NotAnimated; };
    let shared: Arc<[u8]> = Arc::from(bytes);
    #[allow(unreachable_patterns)]
    let (size, icc_profile, orientation, mut frames) = match kind {
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
        Kind::Gif => match super::frames::GifFrames::open(shared, limits, true) {
            Ok((f, size, icc, _)) => (size, icc, crate::decode::orient::Orientation::NoTransforms, CodecFrames::Gif(f)),
            Err(_) => return AnimatedFirstFrame::NotAnimated,
        },
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
        Kind::WebP => match super::frames::WebPFrames::open(shared, limits, true) {
            Ok(Some((f, size, icc, orient, _))) => (size, icc, orient, CodecFrames::WebP(f)),
            Ok(None) | Err(_) => return AnimatedFirstFrame::NotAnimated,
        },
        #[cfg(feature = "png")]
        Kind::Png => match super::frames::ApngFrames::open(shared, limits, true) {
            Ok(Some((f, size, icc, orient, _))) => (size, icc, orient, CodecFrames::Apng(f)),
            Ok(None) | Err(_) => return AnimatedFirstFrame::NotAnimated,
        },
        _ => return AnimatedFirstFrame::NotAnimated,
    };
    let (w, h) = size;
    if !limits.source_fits_alloc(w, h, 4) {
        return AnimatedFirstFrame::Done(Err(too_large()));
    }
    let first = match frames.next() {
        Some(Ok(frame)) => frame,
        Some(Err(e)) => return AnimatedFirstFrame::Done(Err(e)),
        None => return AnimatedFirstFrame::NotAnimated,
    };
    let (fw, fh) = (first.width, first.height);
    if !limits.source_fits_alloc(fw, fh, 4) {
        return AnimatedFirstFrame::Done(Err(too_large()));
    }
    let mut raw = first.rgba;
    let cicp = if kind == Kind::Png { icc::png_cicp_gamut(bytes) } else { None };
    let gamut = icc::apply_rgba(icc_profile.as_deref(), cicp, &mut raw);
    let (fw, fh, raw) = match orientation.apply_rgba(fw, fh, raw) {
        Ok(v) => v,
        Err(e) => return AnimatedFirstFrame::Done(Err(e)),
    };
    if !limits.source_fits_alloc(fw, fh, 4) {
        return AnimatedFirstFrame::Done(Err(too_large()));
    }
    AnimatedFirstFrame::Done(Ok((fw, fh, raw, gamut)))
}

/// The size refusal [`decode_with_limits`] returns, outlined off it.
#[cold]
#[inline(never)]
fn too_large() -> ImageError {
    ImageError("animation is too large".into())
}

/// Decodes an animation of more than one frame, returns [`AnimatedDecode::NotAnimated`] for a
/// still or non-animated format, or returns [`AnimatedDecode::Cancelled`] if `alive` turns false
/// before or between frames.
pub(crate) fn decode_with_limits(
    bytes: &Arc<[u8]>,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { return AnimatedDecode::Cancelled; }
    let Some(kind) = sniff(bytes) else { return AnimatedDecode::NotAnimated; };
    let scaled = max_px.is_some();
    #[allow(unreachable_patterns)]
    let (size, icc_profile, mut frames, plays) = match kind {
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
        Kind::Gif => match super::frames::GifFrames::open(Arc::clone(bytes), limits, scaled) {
            Ok((f, size, icc, plays)) => (size, icc, CodecFrames::Gif(f), plays),
            Err(_) => return AnimatedDecode::NotAnimated,
        },
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
        Kind::WebP => match super::frames::WebPFrames::open(Arc::clone(bytes), limits, scaled) {
            Ok(Some((f, size, icc, _, plays))) => (size, icc, CodecFrames::WebP(f), plays),
            Ok(None) | Err(_) => return AnimatedDecode::NotAnimated,
        },
        #[cfg(feature = "png")]
        Kind::Png => match super::frames::ApngFrames::open(Arc::clone(bytes), limits, scaled) {
            Ok(Some((f, size, icc, _, plays))) => (size, icc, CodecFrames::Apng(f), plays),
            Ok(None) | Err(_) => return AnimatedDecode::NotAnimated,
        },
        _ => return AnimatedDecode::NotAnimated,
    };
    let (w, h) = size;
    let (out_w, out_h) = match max_px {
        Some(m) => {
            if !limits.source_fits_alloc(w, h, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            let (ow, oh) = scaled_dimensions(w, h, m);
            if !limits.fits(ow, oh, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            (ow, oh)
        }
        None => {
            if !limits.fits(w, h, 4) {
                return AnimatedDecode::Done(Err(too_large()));
            }
            (w, h)
        }
    };
    let cicp = if kind == Kind::Png { icc::png_cicp_gamut(bytes) } else { None };
    let (gamut, transform) = match icc::classify_rgba(icc_profile.as_deref(), cicp) {
        icc::RgbaColorAction::Keep(gamut) => (gamut, None),
        icc::RgbaColorAction::Convert(t) => (crate::ColorGamut::Srgb, Some(t)),
    };
    if limits.first_frame_only() {
        if !alive() { return AnimatedDecode::Cancelled; }
        let first = match frames.next() {
            Some(Ok(frame)) => {
                if !alive() { return AnimatedDecode::Cancelled; }
                match decode_frame_chain(frame, transform.as_ref(), max_px, limits) {
                    Ok(mips) => mips,
                    Err(e) => return AnimatedDecode::Done(Err(e)),
                }
            }
            Some(Err(e)) => return AnimatedDecode::Done(Err(e)),
            None => return AnimatedDecode::NotAnimated,
        };
        return AnimatedDecode::Done(Ok(Decoded {
            mips: first,
            blocks: None,
            motion: None,
            intrinsic: None,
            gamut,
            opaque: false,
        }));
    }
    let per_frame = eager_frame_bytes(out_w, out_h);
    let cap = BUDGET.min(limits.max_alloc());
    let stream_threshold = limits.stream_animations_over().map(|t| t.min(cap));

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if let Some(threshold) = stream_threshold {
        if !alive() { return AnimatedDecode::Cancelled; }
        #[allow(unreachable_patterns)]
        let scanned_ends = match kind {
            #[cfg(feature = "gif")]
            Kind::Gif => scan::scan_gif_ends(bytes),
            #[cfg(feature = "webp")]
            Kind::WebP => scan::scan_webp_ends(bytes),
            #[cfg(feature = "png")]
            Kind::Png => scan::scan_apng_ends(bytes),
            _ => None,
        };
        if let Some(ends) = scanned_ends
            && ends.len() >= 2
            && (ends.len() as u64).saturating_mul(per_frame) > threshold
        {
            if !alive() { return AnimatedDecode::Cancelled; }
            let first = match frames.next() {
                Some(Ok(frame)) => {
                    if !alive() { return AnimatedDecode::Cancelled; }
                    match decode_frame_chain(frame, transform.as_ref(), max_px, limits) {
                        Ok(mips) => mips,
                        Err(e) => return AnimatedDecode::Done(Err(e)),
                    }
                }
                Some(Err(e)) => return AnimatedDecode::Done(Err(e)),
                None => return AnimatedDecode::Done(Err(ImageError("animation has no frames".into()))),
            };
            let stream = StreamMotion::new(kind, Arc::clone(bytes), max_px, limits, transform, ends, plays);
            return AnimatedDecode::Done(Ok(Decoded {
                mips: first,
                blocks: None,
                motion: Some(Box::new(Motion::Stream(stream))),
                intrinsic: None,
                gamut,
                opaque: false,
            }));
        }
    }

    let eager_budget = stream_threshold.unwrap_or(cap);
    let mut chains = Vec::new();
    let mut ends = Vec::new();
    let mut elapsed = 0.0;
    loop {
        if !alive() { return AnimatedDecode::Cancelled; }
        let Some(frame) = frames.next() else { break; };
        if !alive() { return AnimatedDecode::Cancelled; }
        let frame = match frame {
            Ok(frame) => frame,
            // A truncated file plays the frames it has, as browsers do.
            Err(_) if !chains.is_empty() => break,
            Err(e) => return AnimatedDecode::Done(Err(e)),
        };
        if !chains.is_empty() && !fits_eager_budget(chains.len() + 1, per_frame, eager_budget) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            if stream_threshold.is_some() {
                elapsed += scan::frame_duration_secs(frame.delay_ms);
                ends.push(elapsed);
                for rem in frames {
                    if !alive() { return AnimatedDecode::Cancelled; }
                    let Ok(rem) = rem else { break };
                    elapsed += scan::frame_duration_secs(rem.delay_ms);
                    ends.push(elapsed);
                }
                let first = chains.into_iter().next().expect("non-empty chains");
                let stream = StreamMotion::new(kind, Arc::clone(bytes), max_px, limits, transform, ends, plays);
                return AnimatedDecode::Done(Ok(Decoded {
                    mips: first,
                    blocks: None,
                    motion: Some(Box::new(Motion::Stream(stream))),
                    intrinsic: None,
                    gamut,
                    opaque: false,
                }));
            }
            return AnimatedDecode::Done(still(chains, gamut));
        }
        elapsed += scan::frame_duration_secs(frame.delay_ms);
        match decode_frame_chain(frame, transform.as_ref(), max_px, limits) {
            Ok(mips) => chains.push(mips),
            Err(e) => return AnimatedDecode::Done(Err(e)),
        }
        ends.push(elapsed);
    }
    if chains.len() < 2 {
        return if chains.is_empty() {
            AnimatedDecode::NotAnimated
        } else {
            AnimatedDecode::Done(still(chains, gamut))
        };
    }
    let mut chains = chains.into_iter();
    let first = chains.next().expect("two frames or more");
    AnimatedDecode::Done(Ok(Decoded {
        mips: first,
        blocks: None,
        motion: Some(Box::new(Motion::eager(chains.collect(), ends, plays))),
        intrinsic: None,
        gamut,
        opaque: false,
    }))
}

/// The first frame alone, for an animation too large to hold.
fn still(chains: Vec<MipChain>, gamut: crate::ColorGamut) -> Result<Decoded, ImageError> {
    let first = chains.into_iter().next().ok_or_else(|| ImageError("animation has no frames".into()))?;
    Ok(Decoded { mips: first, blocks: None, motion: None, intrinsic: None, gamut, opaque: false })
}