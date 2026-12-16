//! Lightweight `Pixels` stub and pure-Rust RGBA byte-format helpers compiled when `runtime` is off.

use std::sync::{Arc, OnceLock};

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

fn empty_source() -> Arc<rune_core::live::Source> {
    static SOURCE: OnceLock<Arc<rune_core::live::Source>> = OnceLock::new();
    Arc::clone(SOURCE.get_or_init(|| rune_core::live::Source::new(0)))
}

#[derive(Clone)]
pub struct Pixels {
    #[doc(hidden)]
    pub source: Arc<rune_core::live::Source>,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pixels(0, 0x0, gen 0)")
    }
}

impl Default for Pixels {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Pixels {
    #[inline]
    pub fn new() -> Pixels {
        Pixels {
            source: empty_source(),
        }
    }

    #[inline]
    pub fn from_rgba(_width: u32, _height: u32, _rgba: Vec<u8>) -> Pixels {
        Self::new()
    }

    #[inline]
    pub fn from_rgba_gpu_only(_width: u32, _height: u32, _rgba: Vec<u8>) -> Pixels {
        Self::new()
    }

    #[inline]
    pub fn from_shared(_width: u32, _height: u32, _rgba: Arc<[u8]>) -> Pixels {
        Self::new()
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
    pub fn with_animation_control(&self, _control: &AnimationControl) -> Pixels {
        self.clone()
    }

    #[inline]
    pub fn source_url(&self) -> Option<&str> {
        None
    }

    #[inline]
    pub fn source_set(&self) -> Option<&str> {
        None
    }

    #[inline]
    pub fn with_rgba<R>(&self, _f: impl FnOnce(u32, u32, &[u8]) -> R) -> Option<R> {
        None
    }

    #[inline]
    pub fn to_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        None
    }

    #[inline]
    pub fn with_copy_pixels<R>(&self, _f: impl FnOnce(CopyPixels<'_>) -> R) -> Option<R> {
        None
    }

    #[inline]
    pub fn size(&self) -> (u32, u32) {
        (0, 0)
    }

    #[inline]
    pub fn gamut(&self) -> ColorGamut {
        ColorGamut::Srgb
    }

    #[inline]
    pub fn signature(&self) -> (u64, u64) {
        (0, 0)
    }

    #[inline]
    pub fn rgba(&self) -> Vec<u8> {
        Vec::new()
    }

    #[inline]
    pub fn set(&self, _width: u32, _height: u32, _rgba: Vec<u8>) {}

    #[inline]
    pub fn set_gamut(&self, _width: u32, _height: u32, _rgba: Vec<u8>, _gamut: ColorGamut) {}

    #[inline]
    pub fn set_shared(&self, _width: u32, _height: u32, _rgba: Arc<[u8]>) {}

    #[inline]
    pub fn set_shared_gamut(
        &self,
        _width: u32,
        _height: u32,
        _rgba: Arc<[u8]>,
        _gamut: ColorGamut,
    ) {
    }

    #[inline]
    pub fn set_gpu_only(&self, _width: u32, _height: u32, _rgba: Vec<u8>) {}

    #[inline]
    pub fn set_gpu_only_gamut(
        &self,
        _width: u32,
        _height: u32,
        _rgba: Vec<u8>,
        _gamut: ColorGamut,
    ) {
    }

    #[inline]
    pub fn set_shared_gpu_only(&self, _width: u32, _height: u32, _rgba: Arc<[u8]>) {}

    #[inline]
    pub fn set_shared_gpu_only_gamut(
        &self,
        _width: u32,
        _height: u32,
        _rgba: Arc<[u8]>,
        _gamut: ColorGamut,
    ) {
    }

    #[inline]
    pub fn replace(&self, _width: u32, _height: u32, _rgba: Vec<u8>) -> Vec<u8> {
        Vec::new()
    }

    #[inline]
    pub fn replace_gamut(
        &self,
        _width: u32,
        _height: u32,
        _rgba: Vec<u8>,
        _gamut: ColorGamut,
    ) -> Vec<u8> {
        Vec::new()
    }

    #[inline]
    pub fn update_rects(&self, _width: u32, _height: u32, _src: &[u8], _rects: &[[u32; 4]]) {}
}
