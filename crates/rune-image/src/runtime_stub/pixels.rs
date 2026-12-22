//! Lightweight in-memory `Pixels` handle and pure-Rust RGBA byte-format helpers compiled when
//! `runtime` is off (zero codecs, sRGB LUTs, mipchains, or background workers).

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::animated::AnimationControl;
pub use super::atlas::*;
#[doc(hidden)]
pub use crate::place::{fit, fit_in, fit_in_exact};
use crate::{ColorGamut, CopyPixels};

pub mod convert {
    pub fn premultiply(rgba: &[u8], out: &mut [u8]) {
        for (dst, src) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
        {
            let a = u32::from(src[3]);
            dst[0] = ((u32::from(src[0]) * a + 127) / 255) as u8;
            dst[1] = ((u32::from(src[1]) * a + 127) / 255) as u8;
            dst[2] = ((u32::from(src[2]) * a + 127) / 255) as u8;
            dst[3] = src[3];
        }
    }

    pub fn over_white(px: [u8; 4]) -> [u8; 3] {
        match px[3] {
            255 => [px[0], px[1], px[2]],
            0 => [255, 255, 255],
            a => {
                let alpha = u16::from(a);
                let inv = 255 - alpha;
                [
                    ((u16::from(px[0]) * alpha + 255 * inv + 127) / 255) as u8,
                    ((u16::from(px[1]) * alpha + 255 * inv + 127) / 255) as u8,
                    ((u16::from(px[2]) * alpha + 255 * inv + 127) / 255) as u8,
                ]
            }
        }
    }

    pub fn to_bgra_premul(rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rgba.len());
        for px in rgba.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let r = ((u16::from(px[0]) * a + 127) / 255) as u8;
            let g = ((u16::from(px[1]) * a + 127) / 255) as u8;
            let b = ((u16::from(px[2]) * a + 127) / 255) as u8;
            out.extend_from_slice(&[b, g, r, px[3]]);
        }
        out
    }

    pub fn to_argb8888_premul(rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rgba.len());
        for px in rgba.as_chunks::<4>().0 {
            let a = u32::from(px[3]);
            let r = ((u32::from(px[0]) * a + 127) / 255) & 0xff;
            let g = ((u32::from(px[1]) * a + 127) / 255) & 0xff;
            let b = ((u32::from(px[2]) * a + 127) / 255) & 0xff;
            out.extend_from_slice(&((a << 24) | (r << 16) | (g << 8) | b).to_ne_bytes());
        }
        out
    }

    pub fn to_bgrx_on_white(rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rgba.len());
        for px in rgba.as_chunks::<4>().0 {
            let [r, g, b] = over_white(*px);
            out.extend_from_slice(&[b, g, r, 0xff]);
        }
        out
    }
}

pub use convert::*;

fn next_pixels_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn rgba_byte_len(width: u32, height: u32) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

fn copy_clipped_rects(dst: &mut [u8], src: &[u8], width: u32, height: u32, rects: &[[u32; 4]]) {
    let stride = (width as usize) * 4;
    for &[rx, ry, rw, rh] in rects {
        let x0 = rx.min(width) as usize;
        let y0 = ry.min(height) as usize;
        let x1 = rx.saturating_add(rw).min(width) as usize;
        let y1 = ry.saturating_add(rh).min(height) as usize;
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let row_off = x0 * 4;
        let row_len = (x1 - x0) * 4;
        for y in y0..y1 {
            let start = y * stride + row_off;
            dst[start..start + row_len].copy_from_slice(&src[start..start + row_len]);
        }
    }
}

#[derive(Clone)]
enum StubBytes {
    Empty,
    Owned(Arc<Vec<u8>>, ColorGamut),
    Shared(Arc<[u8]>, ColorGamut),
}

impl StubBytes {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Owned(bytes, _) => bytes.as_slice(),
            Self::Shared(bytes, _) => bytes.as_ref(),
        }
    }

    #[inline]
    fn gamut(&self) -> ColorGamut {
        match self {
            Self::Empty => ColorGamut::Srgb,
            Self::Owned(_, gamut) | Self::Shared(_, gamut) => *gamut,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

struct StubFrame {
    width: u32,
    height: u32,
    generation: u64,
    bytes: StubBytes,
}

#[derive(Clone)]
pub struct Pixels {
    id: u64,
    inner: Arc<Mutex<StubFrame>>,
    #[doc(hidden)]
    pub source: Arc<rune_core::live::Source>,
    url: Option<Arc<str>>,
    srcset: Option<Arc<str>>,
}

impl fmt::Debug for Pixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height, generation) = {
            let frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.generation)
        };
        write!(
            f,
            "Pixels({}, {}x{}, gen {})",
            self.id, width, height, generation
        )
    }
}

impl Default for Pixels {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Pixels {
    fn with_frame(frame: StubFrame) -> Pixels {
        Pixels {
            id: next_pixels_id(),
            inner: Arc::new(Mutex::new(frame)),
            source: rune_core::live::Source::new(0),
            url: None,
            srcset: None,
        }
    }

    pub fn new() -> Pixels {
        Self::with_frame(StubFrame {
            width: 0,
            height: 0,
            generation: 0,
            bytes: StubBytes::Empty,
        })
    }

    pub(crate) fn from_url(url: Option<Arc<str>>, srcset: Option<Arc<str>>) -> Pixels {
        Pixels {
            url,
            srcset,
            ..Self::new()
        }
    }

    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
        if Some(rgba.len()) != rgba_byte_len(width, height) || rgba.is_empty() {
            return Self::new();
        }
        Self::with_frame(StubFrame {
            width,
            height,
            generation: 1,
            bytes: StubBytes::Owned(Arc::new(rgba), ColorGamut::Srgb),
        })
    }

    pub fn from_rgba_gpu_only(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
        Self::from_rgba(width, height, rgba)
    }

    pub fn from_shared(width: u32, height: u32, rgba: Arc<[u8]>) -> Pixels {
        if Some(rgba.len()) != rgba_byte_len(width, height) || rgba.is_empty() {
            return Self::new();
        }
        Self::with_frame(StubFrame {
            width,
            height,
            generation: 1,
            bytes: StubBytes::Shared(rgba, ColorGamut::Srgb),
        })
    }

    #[inline]
    pub fn on_reload(&self, _cb: impl Fn(&Pixels) + Send + Sync + 'static) {}

    #[inline]
    pub fn needs_reload(&self) -> bool {
        false
    }

    #[inline]
    pub fn take_reload_requested(&self) -> bool {
        false
    }

    #[inline]
    pub fn rearm_gpu_only_reload(&self) {}

    #[inline]
    pub fn with_animation_control(&self, _control: &AnimationControl) -> Pixels {
        self.clone()
    }

    #[inline]
    pub fn source_url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    #[inline]
    pub fn source_set(&self) -> Option<&str> {
        self.srcset.as_deref()
    }

    pub fn with_rgba<R>(&self, f: impl FnOnce(u32, u32, &[u8]) -> R) -> Option<R> {
        let (width, height, bytes) = {
            let frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if frame.bytes.is_empty() || frame.width == 0 || frame.height == 0 {
                return None;
            }
            (frame.width, frame.height, frame.bytes.clone())
        };
        Some(f(width, height, bytes.as_slice()))
    }

    pub fn to_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.with_rgba(|w, h, bytes| (w, h, bytes.to_vec()))
    }

    pub fn to_png(&self) -> Result<Vec<u8>, crate::ImageError> {
        match self.with_rgba(|w, h, bytes| crate::encode_png_rgba8(w, h, bytes)) {
            Some(res) => res,
            None => Err(crate::ImageError("cannot encode empty pixels as PNG".into())),
        }
    }

    pub async fn to_png_async(&self) -> Result<Vec<u8>, crate::ImageError> {
        match self.to_rgba() {
            Some((w, h, rgba)) => crate::to_png(w, h, rgba).await,
            None => Err(crate::ImageError("cannot encode empty pixels as PNG".into())),
        }
    }

    #[doc(hidden)]
    pub fn with_copy_pixels<R>(&self, f: impl FnOnce(CopyPixels<'_>) -> R) -> Option<R> {
        self.with_rgba(|width, height, bytes| {
            f(CopyPixels::Straight {
                width,
                height,
                bytes: Cow::Borrowed(bytes),
            })
        })
    }

    pub fn size(&self) -> (u32, u32) {
        let frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (frame.width, frame.height)
    }

    pub fn gamut(&self) -> ColorGamut {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
            .gamut()
    }

    /// Stub handles only carry empty or unscanned raw RGBA buffers, so they report `false`.
    #[doc(hidden)]
    pub fn is_opaque(&self) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    #[doc(hidden)]
    #[inline]
    pub fn cache_signature(&self) -> Option<(u64, u64)> {
        Some(self.signature())
    }

    #[doc(hidden)]
    pub fn signature(&self) -> (u64, u64) {
        let frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (self.id, frame.generation)
    }

    #[doc(hidden)]
    pub fn rgba(&self) -> Vec<u8> {
        let bytes = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
            .clone();
        bytes.as_slice().to_vec()
    }

    pub fn set(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    pub fn set_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) {
        drop(self.replace_gamut(width, height, rgba, gamut));
    }

    pub fn set_shared(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        self.set_shared_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    pub fn set_shared_gamut(&self, width: u32, height: u32, rgba: Arc<[u8]>, gamut: ColorGamut) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let next = if rgba.is_empty() {
            StubBytes::Empty
        } else {
            StubBytes::Shared(rgba, gamut)
        };
        let replaced = {
            let mut frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            frame.width = width;
            frame.height = height;
            frame.generation = frame.generation.wrapping_add(1);
            std::mem::replace(&mut frame.bytes, next)
        };
        drop(replaced);
        self.source.notify();
    }

    pub fn set_gpu_only(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    pub fn restore_gpu_only(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    #[doc(hidden)]
    #[inline]
    pub fn restore_gpu_only_if_generation(
        &self,
        _expected_generation: u64,
        _width: u32,
        _height: u32,
        _rgba: Vec<u8>,
    ) -> bool {
        false
    }

    pub fn set_gpu_only_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) {
        self.set_gamut(width, height, rgba, gamut);
    }

    pub fn set_shared_gpu_only(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        self.set_shared_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    pub fn set_shared_gpu_only_gamut(
        &self,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
        gamut: ColorGamut,
    ) {
        self.set_shared_gamut(width, height, rgba, gamut);
    }

    pub fn replace(&self, width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
        self.replace_gamut(width, height, rgba, ColorGamut::Srgb)
    }

    pub fn replace_gamut(
        &self,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        gamut: ColorGamut,
    ) -> Vec<u8> {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return Vec::new();
        }
        let (replaced, old_vec) = {
            let mut frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            frame.width = width;
            frame.height = height;
            frame.generation = frame.generation.wrapping_add(1);
            if rgba.is_empty() {
                (
                    std::mem::replace(&mut frame.bytes, StubBytes::Empty),
                    Vec::new(),
                )
            } else if let StubBytes::Owned(arc, stored_gamut) = &mut frame.bytes
                && let Some(slot) = Arc::get_mut(arc)
            {
                *stored_gamut = gamut;
                (StubBytes::Empty, std::mem::replace(slot, rgba))
            } else {
                (
                    std::mem::replace(&mut frame.bytes, StubBytes::Owned(Arc::new(rgba), gamut)),
                    Vec::new(),
                )
            }
        };
        let recycled = if old_vec.is_empty() {
            match replaced {
                StubBytes::Owned(arc, _) => Arc::try_unwrap(arc).unwrap_or_default(),
                StubBytes::Empty | StubBytes::Shared(..) => Vec::new(),
            }
        } else {
            drop(replaced);
            old_vec
        };
        self.source.notify();
        recycled
    }

    pub fn update_rects(&self, width: u32, height: u32, src: &[u8], rects: &[[u32; 4]]) {
        let Some(need) = rgba_byte_len(width, height) else {
            return;
        };
        if src.len() != need {
            return;
        }
        if need == 0 {
            self.set(width, height, Vec::new());
            return;
        }
        let replaced = {
            let mut frame = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if frame.width != width || frame.height != height || frame.bytes.is_empty() {
                drop(frame);
                self.set(width, height, src.to_vec());
                return;
            }
            let any = rects
                .iter()
                .any(|&[rx, ry, rw, rh]| rx < width && ry < height && rw > 0 && rh > 0);
            if !any {
                return;
            }
            let gamut = frame.bytes.gamut();
            let old = if let StubBytes::Owned(arc, _) = &mut frame.bytes
                && let Some(dst) = Arc::get_mut(arc)
            {
                copy_clipped_rects(dst, src, width, height, rects);
                StubBytes::Empty
            } else {
                let mut next = frame.bytes.as_slice().to_vec();
                copy_clipped_rects(&mut next, src, width, height, rects);
                std::mem::replace(&mut frame.bytes, StubBytes::Owned(Arc::new(next), gamut))
            };
            frame.generation = frame.generation.wrapping_add(1);
            old
        };
        drop(replaced);
        self.source.notify();
    }
}
