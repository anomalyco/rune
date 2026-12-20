#![forbid(unsafe_code)]
//! Pure-Rust ICO / CUR container decoder supporting PNG-embedded and BMP/DIB-embedded entries
//! with 1-bpp AND mask transparency and strict [`ImageLimits`] bounds checks.

use crate::{ColorGamut, ImageError, ImageLimits};

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError {
    ImageError(format!("ICO: {msg}"))
}

#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

#[derive(Clone, Copy)]
struct DirEntry {
    width: u8,
    height: u8,
    bits_per_pixel: u16,
    image_length: usize,
    image_offset: usize,
}

impl DirEntry {
    #[inline]
    fn real_width(self) -> u32 {
        if self.width == 0 { 256 } else { u32::from(self.width) }
    }

    #[inline]
    fn real_height(self) -> u32 {
        if self.height == 0 { 256 } else { u32::from(self.height) }
    }

    #[inline]
    fn score(self) -> (u16, u32) {
        (self.bits_per_pixel, self.real_width() * self.real_height())
    }

    #[inline]
    fn matches_dimensions(self, width: u32, height: u32) -> bool {
        self.real_width() == width.min(256) && self.real_height() == height.min(256)
    }
}

/// Decodes the highest-quality entry (max `(bpp, area)`, matching `image::codecs::ico`) from an
/// ICO or CUR container into straight-alpha RGBA8 plus its [`ColorGamut`].
pub(crate) fn decode_ico(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), ImageError> {
    if bytes.len() < 6
        || bytes[0] != 0
        || bytes[1] != 0
        || !matches!(bytes[2], 1 | 2)
        || bytes[3] != 0
    {
        return Err(invalid("invalid ICO/CUR signature"));
    }
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if count == 0 {
        return Err(invalid("ICO directory contains no images"));
    }
    let dir_end = count
        .checked_mul(16)
        .and_then(|n| n.checked_add(6))
        .ok_or_else(|| invalid("ICO directory size overflow"))?;
    if dir_end > bytes.len() {
        return Err(invalid("ICO directory truncated"));
    }

    let mut best: Option<DirEntry> = None;
    for e in bytes[6..dir_end].as_chunks::<16>().0 {
        let planes = u16::from_le_bytes([e[4], e[5]]);
        let bpp = u16::from_le_bytes([e[6], e[7]]);
        if planes > 256 || bpp > 256 {
            return Err(invalid("ICO entry planes or bpp out of range"));
        }
        let image_length = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let image_offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let entry = DirEntry {
            width: e[0],
            height: e[1],
            bits_per_pixel: bpp,
            image_length,
            image_offset,
        };
        if best.is_none_or(|b| entry.score() > b.score()) {
            best = Some(entry);
        }
    }

    let entry = best.ok_or_else(|| invalid("ICO directory contains no images"))?;
    if entry.image_length == 0 {
        return Err(invalid("ICO entry has zero length"));
    }
    let end = entry
        .image_offset
        .checked_add(entry.image_length)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| invalid("ICO entry payload out of bounds"))?;
    let payload = &bytes[entry.image_offset..end];

    if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
        #[cfg(feature = "png")]
        {
            let (w, h, rgba, gamut) = crate::decode::decode_png_rgba(payload, limits)?;
            if !entry.matches_dimensions(w, h) {
                return Err(invalid("ICO PNG entry dimensions mismatch"));
            }
            if !limits.fits(w, h, 4) {
                return Err(over_budget());
            }
            return Ok((w, h, rgba, gamut));
        }
        #[cfg(not(feature = "png"))]
        {
            return Err(ImageError(
                "PNG-embedded ICO images need rune's `png` feature".into(),
            ));
        }
    }

    let (w, h, mut rgba, consumed) = crate::bmp::decode_ico_dib(payload, limits)?;
    if !entry.matches_dimensions(w, h) {
        return Err(invalid("ICO BMP entry dimensions mismatch"));
    }
    let mask_row_bytes = (w as usize).div_ceil(32).checked_mul(4).ok_or_else(over_budget)?;
    let mask_len = mask_row_bytes.checked_mul(h as usize).ok_or_else(over_budget)?;
    if let Some(mask_end) = consumed.checked_add(mask_len)
        && mask_end <= payload.len()
    {
        let mask = &payload[consumed..mask_end];
        let wu = w as usize;
        for (dst_row, mask_row) in rgba
            .as_chunks_mut::<4>()
            .0
            .chunks_exact_mut(wu)
            .zip(mask.chunks_exact(mask_row_bytes).rev())
        {
            let (octs, rem) = dst_row.as_chunks_mut::<8>();
            let full_bytes = octs.len();
            for (oct, &byte) in octs.iter_mut().zip(&mask_row[..full_bytes]) {
                if byte == 0 {
                    continue;
                }
                if byte == 0xFF {
                    for px in oct {
                        px[3] = 0;
                    }
                    continue;
                }
                let mut b = byte;
                for px in oct {
                    if (b & 0x80) != 0 {
                        px[3] = 0;
                    }
                    b <<= 1;
                }
            }
            if !rem.is_empty() {
                let mut b = mask_row[full_bytes];
                if b != 0 {
                    for px in rem {
                        if (b & 0x80) != 0 {
                            px[3] = 0;
                        }
                        b <<= 1;
                    }
                }
            }
        }
    } else if consumed != payload.len() {
        return Err(invalid("ICO BMP data size mismatch"));
    }

    Ok((w, h, rgba, ColorGamut::Srgb))
}

#[cfg(all(test, feature = "ico"))]
#[path = "ico_tests.rs"]
mod tests;