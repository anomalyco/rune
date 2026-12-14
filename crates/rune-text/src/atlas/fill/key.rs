//! Packed 32-byte [`GlyphKey`] bitfield construction and accessors.

use crate::atlas::GlyphKey;

impl GlyphKey {
    pub(crate) const MAX_GLYPH: u32 = (1 << 24) - 1;
    pub(crate) const MAX_SUBPX: u8 = (1 << 6) - 1;
    pub(crate) const MAX_SUBPY: u8 = (1 << 2) - 1;
    pub(crate) const MAX_SKEW: u8 = (1 << 6) - 1;
    const COLOR_BIT: u64 = 1u64 << 63;
    const COLOR_META_MASK: u64 = (1u64 << 40) - 1;

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(in crate::atlas) const fn from_raw(
        font: u64,
        index: u32,
        glyph: u32,
        size: u32,
        coords: u64,
        subpx: u8,
        subpy: u8,
        dilation: u32,
        apple: u8,
        skew: u8,
        bold: bool,
        color: bool,
    ) -> Self {
        let mut meta = (glyph & Self::MAX_GLYPH) as u64;
        meta |= ((index & 0xFFFF) as u64) << 24;
        meta |= ((subpx & Self::MAX_SUBPX) as u64) << 40;
        meta |= ((subpy & Self::MAX_SUBPY) as u64) << 46;
        meta |= (apple as u64) << 48;
        meta |= ((skew & Self::MAX_SKEW) as u64) << 56;
        if bold {
            meta |= 1u64 << 62;
        }
        if color {
            meta |= Self::COLOR_BIT;
        }
        Self {
            font,
            coords,
            size,
            dilation,
            meta,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn new(
        font: u64,
        index: u32,
        glyph: u32,
        size: u32,
        coords: u64,
        subpx: u8,
        subpy: u8,
        dilation: u32,
        apple: u8,
        skew: u8,
        bold: bool,
    ) -> Self {
        debug_assert!(glyph <= Self::MAX_GLYPH && index <= u32::from(u16::MAX));
        debug_assert!(
            subpx <= Self::MAX_SUBPX && subpy <= Self::MAX_SUBPY && skew <= Self::MAX_SKEW
        );
        Self::from_raw(
            font, index, glyph, size, coords, subpx, subpy, dilation, apple, skew, bold, false,
        )
    }

    #[inline]
    pub(crate) const fn for_color(self) -> Self {
        Self {
            dilation: 0,
            meta: self.meta & Self::COLOR_META_MASK,
            ..self
        }
    }

    #[inline]
    pub(in crate::atlas) const fn with_font(self, font: u64, color: bool) -> Self {
        let meta = if color {
            self.meta | Self::COLOR_BIT
        } else {
            self.meta & !Self::COLOR_BIT
        };
        Self { font, meta, ..self }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn with_glyph(self, glyph: u32) -> Self {
        debug_assert!(glyph <= Self::MAX_GLYPH);
        Self {
            meta: (self.meta & !u64::from(Self::MAX_GLYPH)) | u64::from(glyph & Self::MAX_GLYPH),
            ..self
        }
    }

    #[inline]
    pub(crate) const fn glyph(self) -> u32 {
        (self.meta & 0x00FF_FFFF) as u32
    }
    #[inline]
    pub(crate) const fn index(self) -> u32 {
        ((self.meta >> 24) & 0xFFFF) as u32
    }
    #[inline]
    pub(crate) const fn subpx(self) -> u8 {
        ((self.meta >> 40) & 0x3F) as u8
    }
    #[inline]
    pub(crate) const fn subpy(self) -> u8 {
        ((self.meta >> 46) & 0x03) as u8
    }
    #[inline]
    pub(crate) const fn apple(self) -> u8 {
        ((self.meta >> 48) & 0xFF) as u8
    }
    #[inline]
    pub(crate) const fn skew(self) -> u8 {
        ((self.meta >> 56) & 0x3F) as u8
    }
    #[inline]
    pub(crate) const fn bold(self) -> bool {
        (self.meta & (1u64 << 62)) != 0
    }
    #[inline]
    pub(in crate::atlas) const fn color(self) -> bool {
        (self.meta & Self::COLOR_BIT) != 0
    }
}