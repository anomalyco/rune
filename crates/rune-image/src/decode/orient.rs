#![forbid(unsafe_code)]
//! Pure-Rust EXIF orientation parsing and dihedral (`D4`) RGBA8 transforms.

use crate::ImageError;

/// EXIF orientation (`0x0112` tag values 1..=8), matching `image::metadata::Orientation`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub(crate) enum Orientation {
    #[default]
    NoTransforms,
    Rotate90,
    Rotate180,
    Rotate270,
    FlipHorizontal,
    FlipVertical,
    Rotate90FlipH,
    Rotate270FlipH,
}

#[allow(dead_code)]
impl Orientation {
    #[inline]
    pub(crate) const fn from_exif(exif_orientation: u8) -> Option<Self> {
        match exif_orientation {
            1 => Some(Self::NoTransforms),
            2 => Some(Self::FlipHorizontal),
            3 => Some(Self::Rotate180),
            4 => Some(Self::FlipVertical),
            5 => Some(Self::Rotate90FlipH),
            6 => Some(Self::Rotate90),
            7 => Some(Self::Rotate270FlipH),
            8 => Some(Self::Rotate270),
            0 | 9.. => None,
        }
    }

    /// Extracts EXIF orientation from a raw TIFF header (`II*\0` or `MM\0*`).
    /// Accepts an optional leading `Exif\0\0` prefix.
    pub(crate) fn from_exif_chunk(chunk: &[u8]) -> Option<Self> {
        let tiff = chunk.strip_prefix(b"Exif\0\0").unwrap_or(chunk);
        let le = match tiff.get(..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let read_u16 = |off: usize| -> Option<u16> {
            let b: [u8; 2] = tiff.get(off..off.checked_add(2)?)?.try_into().ok()?;
            Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
        };
        let read_u32 = |off: usize| -> Option<u32> {
            let b: [u8; 4] = tiff.get(off..off.checked_add(4)?)?.try_into().ok()?;
            Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
        };
        let ifd = usize::try_from(read_u32(4)?).ok()?;
        let entries = usize::from(read_u16(ifd)?);
        for idx in 0..entries.min(4_096) {
            let entry = ifd.checked_add(2)?.checked_add(idx.checked_mul(12)?)?;
            if entry.checked_add(12).is_none_or(|end| end > tiff.len()) {
                return None;
            }
            let tag = read_u16(entry)?;
            let format = read_u16(entry.checked_add(2)?)?;
            let count = read_u32(entry.checked_add(4)?)?;
            if tag == 0x0112 && format == 3 && count == 1 {
                let value = read_u16(entry.checked_add(8)?)?;
                return Self::from_exif(value.min(255) as u8);
            }
        }
        None
    }

    const TILE: usize = 32;

    /// Applies this orientation transform to a straight-alpha RGBA8 buffer in pure Rust.
    ///
    /// Shape-preserving transforms (`Rotate180`, flips, and square axis swaps) mutate `rgba`
    /// in place with zero extra allocation; non-square 90°/270° transforms use a `32 × 32`
    /// cache-tiled transpose into a single fallibly reserved output buffer.
    pub(crate) fn apply_rgba(
        self,
        w: u32,
        h: u32,
        mut rgba: Vec<u8>,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        if self == Self::NoTransforms {
            return Ok((w, h, rgba));
        }
        let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if expected != Some(rgba.len()) {
            return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
        }
        let (wu, hu) = (w as usize, h as usize);
        let (dw, dh) = match self {
            Self::Rotate90 | Self::Rotate270 | Self::Rotate90FlipH | Self::Rotate270FlipH => (h, w),
            Self::NoTransforms | Self::Rotate180 | Self::FlipHorizontal | Self::FlipVertical => (w, h),
        };
        if wu == 0 || hu == 0 {
            return Ok((dw, dh, rgba));
        }
        let (flip_x, flip_y) = match self {
            Self::NoTransforms => return Ok((dw, dh, rgba)),
            Self::Rotate180 => {
                rgba.as_chunks_mut::<4>().0.reverse();
                return Ok((dw, dh, rgba));
            }
            Self::FlipHorizontal => {
                Self::flip_horizontal(rgba.as_chunks_mut::<4>().0, wu);
                return Ok((dw, dh, rgba));
            }
            Self::FlipVertical => {
                Self::flip_vertical(rgba.as_chunks_mut::<4>().0, wu, hu);
                return Ok((dw, dh, rgba));
            }
            Self::Rotate90FlipH => (false, false),
            Self::Rotate90 => (true, false),
            Self::Rotate270 => (false, true),
            Self::Rotate270FlipH => (true, true),
        };
        if wu == hu {
            let pixels = rgba.as_chunks_mut::<4>().0;
            Self::transpose_square(pixels, wu);
            match (flip_x, flip_y) {
                (false, false) => {}
                (true, false) => Self::flip_horizontal(pixels, wu),
                (false, true) => Self::flip_vertical(pixels, wu, hu),
                (true, true) => pixels.reverse(),
            }
            return Ok((dw, dh, rgba));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(rgba.len()).map_err(|_| super::over_budget())?;
        out.resize(rgba.len(), 0);
        Self::transpose_tiled(
            rgba.as_chunks::<4>().0,
            out.as_chunks_mut::<4>().0,
            wu,
            hu,
            flip_x,
            flip_y,
        );
        Ok((dw, dh, out))
    }

    fn flip_horizontal(pixels: &mut [[u8; 4]], w: usize) {
        for row in pixels.chunks_exact_mut(w) {
            row.reverse();
        }
    }

    fn flip_vertical(pixels: &mut [[u8; 4]], w: usize, h: usize) {
        let (top, bottom) = pixels.split_at_mut((h / 2) * w);
        for (t, b) in top.chunks_exact_mut(w).zip(bottom.chunks_exact_mut(w).rev()) {
            t.swap_with_slice(b);
        }
    }

    fn transpose_square(pixels: &mut [[u8; 4]], n: usize) {
        for ty in (0..n).step_by(Self::TILE) {
            let y_end = (ty + Self::TILE).min(n);
            for y in ty..y_end {
                let row = y * n;
                for x in (y + 1)..y_end {
                    pixels.swap(row + x, x * n + y);
                }
            }
            for tx in (y_end..n).step_by(Self::TILE) {
                let x_end = (tx + Self::TILE).min(n);
                for y in ty..y_end {
                    let row = y * n;
                    for x in tx..x_end {
                        pixels.swap(row + x, x * n + y);
                    }
                }
            }
        }
    }

    /// Transposes `w × h` into `h × w` through a `32 × 32` (`4 KiB`) L1-resident tile so both
    /// source reads and destination writes stay contiguous without power-of-two stride aliasing.
    fn transpose_tiled(
        src: &[[u8; 4]],
        dst: &mut [[u8; 4]],
        w: usize,
        h: usize,
        flip_x: bool,
        flip_y: bool,
    ) {
        let mut tile = [[[0u8; 4]; Self::TILE]; Self::TILE];
        for ty in (0..h).step_by(Self::TILE) {
            let th = (h - ty).min(Self::TILE);
            let dx_base = if flip_x { h - ty - th } else { ty };
            for tx in (0..w).step_by(Self::TILE) {
                let tw = (w - tx).min(Self::TILE);
                for ly in 0..th {
                    let src_start = (ty + ly) * w + tx;
                    let dlx = if flip_x { th - 1 - ly } else { ly };
                    for (lx, &px) in src[src_start..src_start + tw].iter().enumerate() {
                        tile[lx][dlx] = px;
                    }
                }
                for (lx, tile_row) in tile[..tw].iter().enumerate() {
                    let dy = if flip_y { w - 1 - (tx + lx) } else { tx + lx };
                    let dst_start = dy * h + dx_base;
                    dst[dst_start..dst_start + th].copy_from_slice(&tile_row[..th]);
                }
            }
        }
    }
}