//! Animated GIF, WebP and PNG (APNG): every frame composited onto the canvas and given a mip
//! chain on the cache worker, with the time each one ends. A paint picks the frame for its
//! clock (`Motion::at`) and wakes for the next only while the image is drawn, so an animation
//! off screen or in a hidden window costs nothing.
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
use std::io::Cursor;

#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
use image::{AnimationDecoder, ImageDecoder};

use super::{Decoded, ImageError, ImageLimits, Mip};
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
use super::{icc, mip_chain};

/// Decoded pixels the frames of one animation may take, mips included; a larger one shows its
/// first frame still.
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
const BUDGET: usize = 256 << 20;

/// The frames after the first (which is [`Decoded::mips`]) and when each frame ends.
pub(crate) struct Motion {
    /// Frames 1.. as mip chains.
    pub frames: Vec<Vec<Mip>>,
    /// Seconds from the start of a play to the end of each frame, frame 0's first; the last is
    /// the length of a play.
    pub ends: Vec<f64>,
    /// How many times it plays; `None` loops forever.
    pub plays: Option<u32>,
}

impl Motion {
    /// CPU bytes retained for the animation's frames after frame 0.
    pub(crate) fn decoded_bytes(&self) -> usize {
        self.frames.iter().flatten().map(|m| m.pixels.len()).sum()
    }

    /// The frame `t` seconds after the animation started, and when (on the same clock) the
    /// next one shows; `None` once its last play has ended and it rests on its last frame.
    pub(crate) fn at(&self, t: f64) -> (usize, Option<f64>) {
        let last = self.ends.len() - 1;
        let period = self.ends[last];
        let play = (t.max(0.0) / period).floor();
        if self.plays.is_some_and(|n| play >= f64::from(n)) { return (last, None); }
        let within = t.max(0.0) - play * period;
        let i = self.ends.partition_point(|&end| end <= within).min(last);
        (i, Some(play * period + self.ends[i]))
    }

    /// Frame `i`'s mips, given frame 0's.
    pub(crate) fn frame<'a>(&'a self, first: &'a [Mip], i: usize) -> &'a [Mip] {
        if i == 0 { first } else { &self.frames[i - 1] }
    }

    /// Checked variant of [`Self::frame`] for out-of-band slot reconstruction.
    pub(crate) fn frame_checked<'a>(&'a self, first: &'a [Mip], i: usize) -> Option<&'a [Mip]> {
        if i == 0 { Some(first) } else { self.frames.get(i - 1).map(Vec::as_slice) }
    }
}

/// Outcome of attempting an animated decode.
pub(crate) enum AnimatedDecode {
    /// Bytes are not an animated format (or have only one frame in the header); decode as still.
    NotAnimated,
    /// Nobody holds the image handle anymore; stop without falling back or waking.
    Cancelled,
    /// Animation decoding finished (either animated or fell back to frame 0 still, or failed).
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "png")), allow(dead_code))]
    Done(Result<Decoded, ImageError>),
}

/// Without the `png` feature on `wasm32`, animated formats decode their first frame in the
/// browser (`createImageBitmap`).
#[cfg(all(target_arch = "wasm32", not(feature = "png")))]
pub(super) fn decode_with_limits(
    _bytes: &[u8],
    _limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { AnimatedDecode::Cancelled } else { AnimatedDecode::NotAnimated }
}

/// Which animated format `bytes` sniff as. A web build hands GIF and WebP to the browser,
/// which decodes their first frame.
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
#[derive(Clone, Copy)]
enum Kind {
    #[cfg(not(target_arch = "wasm32"))]
    Gif,
    #[cfg(not(target_arch = "wasm32"))]
    WebP,
    Png,
}

#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
fn sniff(bytes: &[u8]) -> Option<Kind> {
    #[cfg(not(target_arch = "wasm32"))]
    if bytes.starts_with(b"GIF8") { return Some(Kind::Gif); }
    #[cfg(not(target_arch = "wasm32"))]
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { return Some(Kind::WebP); }
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(Kind::Png)
}

/// Decodes an animation of more than one frame, returns [`AnimatedDecode::NotAnimated`] for a
/// still or non-animated format, or returns [`AnimatedDecode::Cancelled`] if `alive` turns false
/// before or between frames.
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
pub(super) fn decode_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> AnimatedDecode {
    if !alive() { return AnimatedDecode::Cancelled; }
    let Some(kind) = sniff(bytes) else { return AnimatedDecode::NotAnimated; };
    let error = |e: image::ImageError| ImageError(e.to_string());
    let cursor = Cursor::new(bytes);
    // Each format's own loop count: a GIF's says how often it repeats after its first play, a
    // WebP's and an APNG's how often it plays (as browsers count them).
    let (size, icc_profile, mut frames, plays) = match kind {
        #[cfg(not(target_arch = "wasm32"))]
        Kind::Gif => {
            let Ok(mut decoder) = image::codecs::gif::GifDecoder::new(cursor) else {
                return AnimatedDecode::NotAnimated;
            };
            let icc_profile = decoder.icc_profile().ok().flatten();
            let plays = finite(decoder.loop_count()).map(|n| n.saturating_add(1));
            (decoder.dimensions(), icc_profile, decoder.into_frames(), plays)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Kind::WebP => {
            let Ok(mut decoder) = image::codecs::webp::WebPDecoder::new(cursor) else {
                return AnimatedDecode::NotAnimated;
            };
            if !decoder.has_animation() { return AnimatedDecode::NotAnimated; }
            let icc_profile = decoder.icc_profile().ok().flatten();
            // Browsers composite on transparency, whatever background the file names.
            if decoder.set_background_color(image::Rgba([0, 0, 0, 0])).is_err() {
                return AnimatedDecode::NotAnimated;
            }
            let plays = finite(decoder.loop_count());
            (decoder.dimensions(), icc_profile, decoder.into_frames(), plays)
        }
        Kind::Png => {
            let Ok(mut decoder) = image::codecs::png::PngDecoder::new(cursor) else {
                return AnimatedDecode::NotAnimated;
            };
            if !decoder.is_apng().ok().unwrap_or(false) { return AnimatedDecode::NotAnimated; }
            let size = decoder.dimensions();
            let icc_profile = decoder.icc_profile().ok().flatten();
            let Ok(decoder) = decoder.apng() else { return AnimatedDecode::NotAnimated; };
            let plays = finite(decoder.loop_count());
            (size, icc_profile, decoder.into_frames(), plays)
        }
    };
    let (w, h) = size;
    if !limits.fits(w, h, 4) { return AnimatedDecode::Done(Err(ImageError("animation is too large".into()))); }
    let transform = icc_profile.as_deref().and_then(icc::Transform::to_srgb);
    let per_frame = w as usize * h as usize * 16 / 3;
    let budget = BUDGET.min(usize::try_from(limits.max_alloc()).unwrap_or(BUDGET));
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
            Err(e) => return AnimatedDecode::Done(Err(error(e))),
        };
        if !chains.is_empty() && (chains.len() + 1) * per_frame > budget {
            return AnimatedDecode::Done(still(chains));
        }
        let (numer, denom) = frame.delay().numer_denom_ms();
        let ms = f64::from(numer) / f64::from(denom.max(1));
        // Browsers show a frame of 10 ms or less for 100 ms: such files mean "as fast as you
        // can", which would otherwise spin.
        elapsed += if ms <= 10.0 { 0.1 } else { ms / 1000.0 };
        let mut buffer = frame.into_buffer();
        if let Some(transform) = &transform {
            transform.apply_rgba(&mut buffer);
        }
        match mip_chain(buffer.width(), buffer.height(), buffer.as_raw()) {
            Ok(decoded) => chains.push(decoded.mips),
            Err(e) => return AnimatedDecode::Done(Err(e)),
        }
        ends.push(elapsed);
    }
    if chains.len() < 2 {
        return if chains.is_empty() {
            AnimatedDecode::NotAnimated
        } else {
            AnimatedDecode::Done(still(chains))
        };
    }
    let mut chains = chains.into_iter();
    let first = chains.next().expect("two frames or more");
    AnimatedDecode::Done(Ok(Decoded {
        mips: first,
        motion: Some(Box::new(Motion { frames: chains.collect(), ends, plays })),
        intrinsic: None,
    }))
}

/// The first frame alone, for an animation too large to hold.
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
fn still(chains: Vec<Vec<Mip>>) -> Result<Decoded, ImageError> {
    let first = chains.into_iter().next().ok_or_else(|| ImageError("animation has no frames".into()))?;
    Ok(Decoded { mips: first, motion: None, intrinsic: None })
}

#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
fn finite(count: image::metadata::LoopCount) -> Option<u32> {
    match count {
        image::metadata::LoopCount::Infinite => None,
        image::metadata::LoopCount::Finite(n) => Some(n.get()),
    }
}
