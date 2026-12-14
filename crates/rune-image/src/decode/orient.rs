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

    /// Applies this orientation transform to a straight-alpha RGBA8 buffer in pure Rust.
    pub(crate) fn apply_rgba(
        self,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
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
        let dwu = dw as usize;
        let mut out = vec![0u8; rgba.len()];
        for y in 0..hu {
            for x in 0..wu {
                let (dx, dy) = match self {
                    Self::NoTransforms => (x, y),
                    Self::Rotate90 => (hu - 1 - y, x),
                    Self::Rotate180 => (wu - 1 - x, hu - 1 - y),
                    Self::Rotate270 => (y, wu - 1 - x),
                    Self::FlipHorizontal => (wu - 1 - x, y),
                    Self::FlipVertical => (x, hu - 1 - y),
                    Self::Rotate90FlipH => (y, x),
                    Self::Rotate270FlipH => (hu - 1 - y, wu - 1 - x),
                };
                let src = (y * wu + x) * 4;
                let dst = (dy * dwu + dx) * 4;
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
        Ok((dw, dh, out))
    }
}