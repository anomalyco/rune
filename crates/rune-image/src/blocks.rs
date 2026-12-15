//! Block-compressed image formats (`BlockFormat`, `Blocks`) and retained mip-chain storage for
//! ASTC LDR and BC7 images loaded from KTX2 or supplied directly in memory via
//! [`ImageCache::blocks`](crate::ImageCache::blocks).

use std::sync::{Arc, OnceLock};

use crate::place::ImageFilter;
use crate::{ColorGamut, Decoded, IMAGE_CACHES_GAUGE, ImageError, ImageLimits, MAX_ALLOC, MAX_SIDE};

/// Block-compressed texture pixel format supported by Rune's image loader and GPU upload path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockFormat {
    /// ASTC 2D LDR block format with block dimensions `w × h` pixels.
    ///
    /// Valid 2D block sizes are 4×4, 5×4, 5×5, 6×5, 6×6, 8×5, 8×6, 8×8, 10×5, 10×6, 10×8, 10×10,
    /// 12×10, and 12×12.
    Astc { w: u8, h: u8 },
    /// BC7 (BPTC) 4×4 block format.
    Bc7,
}

impl BlockFormat {
    /// Block footprint `(width, height)` in pixels.
    #[inline]
    pub const fn block_dimensions(self) -> (u32, u32) {
        match self {
            Self::Astc { w, h } => (w as u32, h as u32),
            Self::Bc7 => (4, 4),
        }
    }

    /// Bytes per compressed block (`16` for all ASTC 2D LDR sizes and BC7).
    #[inline]
    pub const fn block_bytes(self) -> usize {
        16
    }

    /// Whether `self` is a valid ASTC 2D LDR block footprint or BC7.
    #[inline]
    pub const fn is_valid(self) -> bool {
        match self {
            Self::Bc7 => true,
            Self::Astc { w, h } => matches!(
                (w, h),
                (4, 4)
                    | (5, 4)
                    | (5, 5)
                    | (6, 5)
                    | (6, 6)
                    | (8, 5)
                    | (8, 6)
                    | (8, 8)
                    | (10, 5)
                    | (10, 6)
                    | (10, 8)
                    | (10, 10)
                    | (12, 10)
                    | (12, 12)
            ),
        }
    }

    /// Whether this format is ASTC.
    #[inline]
    pub const fn is_astc(self) -> bool {
        matches!(self, Self::Astc { .. })
    }

    /// Whether this format is BC7.
    #[inline]
    pub const fn is_bc7(self) -> bool {
        matches!(self, Self::Bc7)
    }

    /// Exact byte length of one tightly packed row-major mip level of dimensions `width × height`.
    #[inline]
    pub fn level_byte_len(self, width: u32, height: u32) -> Option<usize> {
        if !self.is_valid() || width == 0 || height == 0 {
            return None;
        }
        let (bw, bh) = self.block_dimensions();
        let bx = usize::try_from(width.div_ceil(bw)).ok()?;
        let by = usize::try_from(height.div_ceil(bh)).ok()?;
        bx.checked_mul(by)?.checked_mul(self.block_bytes())
    }
}

/// Block-compressed mip chain supplied directly in memory to
/// [`ImageCache::blocks`](crate::ImageCache::blocks).
#[derive(Clone, Debug)]
pub struct Blocks {
    /// Block compression format (`BlockFormat::Astc` or `BlockFormat::Bc7`).
    pub format: BlockFormat,
    /// Dimensions `[width, height]` of level 0, in pixels.
    pub size: [u32; 2],
    /// Level 0 first; each level's tightly packed row-major compressed blocks.
    pub levels: Vec<Arc<[u8]>>,
    /// Colour primaries of the compressed texels (`Srgb`, `DisplayP3`, or `Bt2020`).
    pub gamut: ColorGamut,
    /// `true` for `_SRGB` transfer encoding, `false` for linear `_UNORM`.
    pub srgb: bool,
    /// `true` when RGB is premultiplied in linear light (and sRGB-encoded when `srgb` is `true`);
    /// `false` for straight alpha.
    pub premultiplied: bool,
}

/// Immutable block metadata retained by [`crate::GpuOnlyImage`] after CPU block bytes are released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockGpuOnlyMeta {
    pub(crate) format: BlockFormat,
    pub(crate) srgb: bool,
    pub(crate) premultiplied: bool,
    pub(crate) mip_count: usize,
    pub(crate) total_block_bytes: usize,
    pub(crate) max_alloc: u64,
}

impl BlockGpuOnlyMeta {
    #[inline]
    pub(crate) fn pick_level(
        self,
        size: [u32; 2],
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
        pick_block_level(size, self.mip_count, drawn, filter, limit)
    }

    #[inline]
    pub(crate) fn level_byte_len(self, size: [u32; 2], level: usize) -> usize {
        let (mw, mh) = crate::mips::mip_dimensions(size[0], size[1], level);
        self.format.level_byte_len(mw, mh).unwrap_or(0)
    }
}

/// Per-page metadata for a standalone block-compressed [`crate::pixels::ImagePage`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockPageMeta {
    /// Owning `Pixels` identity so sibling mip-level pages share one GPU `wgpu::Texture`.
    pub source_id: u64,
    /// Loaded level-0 pixel dimensions `[width, height]` of the block mip chain.
    pub base_size: [u32; 2],
    /// Mip level within the loaded chain (`0..mip_count`) displayed by this page.
    pub mip_level: u32,
    /// Number of loaded mip levels in the shared block texture (`>= 1`).
    pub mip_count: u32,
    /// Compression format (`Astc` or `Bc7`).
    pub format: BlockFormat,
    /// `true` for `_SRGB` texture format, `false` for `_UNORM`.
    pub srgb: bool,
    /// `true` for linear-light premultiplied RGB, `false` for straight alpha.
    pub premultiplied: bool,
    /// Colour primaries of the texels.
    pub gamut: ColorGamut,
    /// Exact block bytes for `mip_level`.
    pub level_bytes: usize,
    /// Exact sum of block bytes across all `mip_count` levels.
    pub total_block_bytes: usize,
    /// Owning `Pixels` frame generation at placement time.
    pub generation: u64,
    /// Monotonic GPU head allocation identity (`0` when unbudgeted or pre-upload) so cross-window
    /// atlases always detect eviction + same-generation reload.
    pub gpu_alloc_id: u64,
    /// Caller's effective `ImageLimits::max_alloc` cap (clamped to `MAX_ALLOC`).
    pub(crate) max_alloc: u64,
}

/// Returns `width * height * 4` in bytes when non-zero, overflow-free, and within `max_alloc`
/// (clamped to [`MAX_ALLOC`]); otherwise returns a clean pixel-budget error before allocating.
pub(crate) fn checked_rgba_bytes(width: u32, height: u32, max_alloc: u64) -> Result<usize, ImageError> {
    let cap = max_alloc.min(MAX_ALLOC);
    if width == 0 || height == 0 {
        return Err(ImageError("block image has zero dimension".into()));
    }
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ImageError("image exceeds pixel budget".into()))?;
    if bytes > cap {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    usize::try_from(bytes).map_err(|_| ImageError("image exceeds pixel budget".into()))
}

/// Lazy `OnceLock` hook for software ASTC/BC7 block decoding and straight-RGBA readback so
/// binaries that never construct a [`BlockMipChain`] dead-strip `ktx2::astc` / `ktx2::bc7`.
#[allow(clippy::type_complexity)]
struct BlockDecodeHooks {
    decode_raw: fn(BlockFormat, u32, u32, &[u8], bool, u64) -> Result<Vec<u8>, ImageError>,
    decode_straight: fn(&BlockMipChain, usize, ColorGamut, bool) -> Option<(u32, u32, Vec<u8>)>,
}

static BLOCK_DECODE_HOOK: OnceLock<BlockDecodeHooks> = OnceLock::new();

#[inline]
fn register_block_decode_hooks() {
    if BLOCK_DECODE_HOOK.get().is_some() {
        return;
    }
    register_block_decode_hooks_cold();
}

#[cold]
#[inline(never)]
fn register_block_decode_hooks_cold() {
    BLOCK_DECODE_HOOK
        .set(BlockDecodeHooks {
            decode_raw: crate::ktx2::decode_blocks_to_rgba,
            decode_straight: BlockMipChain::decode_level_straight_rgba_impl,
        })
        .ok();
}

/// Retained CPU block-compressed mip chain held inside `Decoded` without expanding to RGBA.
pub(crate) struct BlockMipChain {
    pub(crate) format: BlockFormat,
    pub(crate) size: [u32; 2],
    pub(crate) levels: Box<[Arc<[u8]>]>,
    pub(crate) srgb: bool,
    pub(crate) premultiplied: bool,
    pub(crate) total_bytes: usize,
    pub(crate) max_alloc: u64,
    _lease: procwatch::Lease,
}

impl BlockMipChain {
    /// Validates `blocks` against `limits` and wraps it into a block-backed [`Decoded`] without
    /// expanding any compressed block to RGBA.
    pub(crate) fn from_blocks(blocks: Blocks, limits: ImageLimits) -> Result<Decoded, ImageError> {
        register_block_decode_hooks();
        if !blocks.format.is_valid() {
            return Err(ImageError(format!("unsupported block format: {:?}", blocks.format)));
        }
        let [w, h] = blocks.size;
        if w == 0 || h == 0 {
            return Err(ImageError("block image has zero dimension".into()));
        }
        let max_side = limits.max_side().min(MAX_SIDE);
        if w > max_side || h > max_side {
            return Err(ImageError(format!(
                "block image dimensions {w}x{h} exceed maximum side of {max_side} px"
            )));
        }
        if u64::from(w) * u64::from(h) > limits.max_pixels() {
            return Err(ImageError("image exceeds pixel budget".into()));
        }
        if blocks.levels.is_empty() {
            return Err(ImageError("block image must contain at least one mip level".into()));
        }
        let max_mips = crate::mips::mip_count_for(w, h);
        if blocks.levels.len() > max_mips {
            return Err(ImageError(format!(
                "block image has {} mip levels, exceeding maximum {max_mips} for {w}x{h}",
                blocks.levels.len()
            )));
        }
        let mut total_bytes: usize = 0;
        let max_alloc = limits.max_alloc().min(MAX_ALLOC);
        for (level, bytes) in blocks.levels.iter().enumerate() {
            let (mw, mh) = crate::mips::mip_dimensions(w, h, level);
            let expected = blocks
                .format
                .level_byte_len(mw, mh)
                .ok_or_else(|| ImageError("block mip byte length overflow".into()))?;
            if bytes.len() != expected {
                return Err(ImageError(format!(
                    "block mip level {level} ({mw}x{mh}) has {} bytes, expected {expected}",
                    bytes.len()
                )));
            }
            total_bytes = total_bytes
                .checked_add(expected)
                .ok_or_else(|| ImageError("block image byte length overflow".into()))?;
            if total_bytes as u64 > max_alloc {
                return Err(ImageError("image exceeds pixel budget".into()));
            }
        }
        let lease = IMAGE_CACHES_GAUGE.track(total_bytes);
        let chain = Self {
            format: blocks.format,
            size: blocks.size,
            levels: blocks.levels.into_boxed_slice(),
            srgb: blocks.srgb,
            premultiplied: blocks.premultiplied,
            total_bytes,
            max_alloc,
            _lease: lease,
        };
        Ok(Decoded::from_blocks(chain, blocks.gamut))
    }

    #[inline]
    pub(crate) fn mip_count(&self) -> usize {
        self.levels.len()
    }

    #[inline]
    pub(crate) fn level_dimensions(&self, level: usize) -> Option<(u32, u32)> {
        (level < self.levels.len()).then(|| crate::mips::mip_dimensions(self.size[0], self.size[1], level))
    }

    #[inline]
    pub(crate) fn level_bytes(&self, level: usize) -> Option<&[u8]> {
        self.levels.get(level).map(|b| b.as_ref())
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        if self.levels.is_empty() {
            return None;
        }
        let lv = crate::mips::select_mip_level_for_size(self.size[0], self.size[1], drawn)?;
        Some(lv.min(self.levels.len() - 1))
    }

    #[inline]
    pub(crate) fn pick_level(
        &self,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
        pick_block_level(self.size, self.levels.len(), drawn, filter, limit)
    }

    #[inline]
    pub(crate) fn gpu_only_meta(&self) -> BlockGpuOnlyMeta {
        BlockGpuOnlyMeta {
            format: self.format,
            srgb: self.srgb,
            premultiplied: self.premultiplied,
            mip_count: self.levels.len(),
            total_block_bytes: self.total_bytes,
            max_alloc: self.max_alloc,
        }
    }

    /// Software-decodes `level` into tightly packed `w × h × 4` RGBA8 bytes in the texture's
    /// native encoding, enforcing `self.max_alloc` before allocating the output buffer.
    pub(crate) fn decode_level_raw_rgba_checked(&self, level: usize) -> Result<(u32, u32, Vec<u8>), ImageError> {
        let (w, h) = self
            .level_dimensions(level)
            .ok_or_else(|| ImageError("block mip level out of bounds".into()))?;
        let bytes = self
            .level_bytes(level)
            .ok_or_else(|| ImageError("block mip level out of bounds".into()))?;
        let Some(hooks) = BLOCK_DECODE_HOOK.get() else {
            return Err(ImageError("block decoder hook unregistered".into()));
        };
        let rgba = (hooks.decode_raw)(self.format, w, h, bytes, self.srgb, self.max_alloc)?;
        Ok((w, h, rgba))
    }

    /// Software-decodes `level` into tightly packed `w × h × 4` RGBA8 bytes in the texture's
    /// native encoding (sRGB-encoded when `self.srgb`, linear UNORM when `!self.srgb`; preserving
    /// `self.premultiplied` and native primaries for GPU fallback and CPU rasterization).
    pub(crate) fn decode_level_raw_rgba(&self, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        self.decode_level_raw_rgba_checked(level).ok()
    }

    /// Software-decodes `level` as straight-alpha RGBA8 in the image's native `gamut` (for
    /// `Image::frame_rgba`) or converted to clamped sRGB (when `convert_to_srgb` is true, for
    /// `Image::to_rgba` and `Image::mip_to_rgba`).
    pub(crate) fn decode_level_straight_rgba(
        &self,
        level: usize,
        gamut: ColorGamut,
        convert_to_srgb: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let hooks = BLOCK_DECODE_HOOK.get()?;
        (hooks.decode_straight)(self, level, gamut, convert_to_srgb)
    }

    fn decode_level_straight_rgba_impl(
        &self,
        level: usize,
        gamut: ColorGamut,
        convert_to_srgb: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let (w, h, mut rgba) = self.decode_level_raw_rgba(level)?;
        if self.srgb {
            if self.premultiplied {
                let target_gamut = if convert_to_srgb { gamut } else { ColorGamut::Srgb };
                rgba = crate::mips::straight_rgba_for_gamut(&rgba, target_gamut);
            } else if convert_to_srgb {
                match gamut {
                    ColorGamut::Srgb => {}
                    ColorGamut::DisplayP3 => crate::mips::convert_straight_p3_to_srgb(&mut rgba),
                    ColorGamut::Bt2020 => crate::mips::convert_straight_bt2020_to_srgb(&mut rgba),
                }
            }
        } else {
            // Linear UNORM texels: un-premultiply in linear light if premultiplied, then optionally
            // convert wide gamut to sRGB and encode to sRGB8 for straight-alpha sRGB readback.
            let to_srgb: Option<fn([f32; 3]) -> [f32; 3]> = if convert_to_srgb {
                match gamut {
                    ColorGamut::Srgb => None,
                    ColorGamut::DisplayP3 => Some(rune_core::color::linear_p3_to_srgb),
                    ColorGamut::Bt2020 => Some(rune_core::color::linear_bt2020_to_srgb),
                }
            } else {
                None
            };
            for px in rgba.as_chunks_mut::<4>().0 {
                let a = px[3];
                if a == 0 {
                    *px = [0; 4];
                    continue;
                }
                let af = f32::from(a) / 255.0;
                let mut lin = [
                    f32::from(px[0]) / 255.0,
                    f32::from(px[1]) / 255.0,
                    f32::from(px[2]) / 255.0,
                ];
                if self.premultiplied && a != 255 {
                    lin = [lin[0] / af, lin[1] / af, lin[2] / af];
                }
                if let Some(conv) = to_srgb {
                    lin = conv(lin);
                }
                for (dst, v) in px[..3].iter_mut().zip(lin) {
                    *dst = (rune_core::color::srgb_encode(v.clamp(0.0, 1.0)) * 255.0 + 0.5) as u8;
                }
            }
        }
        Some((w, h, rgba))
    }
}

/// Shared mip-level picker for block-compressed chains using [`crate::mips::pick_mip_level_for_size`]
/// clamped to the loaded level range `0..mip_count`.
#[inline]
pub(crate) fn pick_block_level(
    size: [u32; 2],
    mip_count: usize,
    drawn: [f32; 2],
    filter: ImageFilter,
    limit: u32,
) -> (usize, u32, u32) {
    let max_lv = mip_count.saturating_sub(1);
    let (lv, mw, mh) = crate::mips::pick_mip_level_for_size(size[0], size[1], drawn, filter, limit);
    if lv <= max_lv {
        (lv, mw, mh)
    } else {
        let (cw, ch) = crate::mips::mip_dimensions(size[0], size[1], max_lv);
        (max_lv, cw, ch)
    }
}